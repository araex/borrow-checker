//! Bare-repo layout, the adapter-side conditional ref update (Git's lock-file
//! protocol), tree building, and validated snapshot reading for the canonical
//! `events/<type>/<id>.json` layout with the root `borrowchecker.json` dataset
//! manifest.
//!
//! Local refs managed here: `refs/borrow-checker/log` (the local log tip) and
//! `refs/borrow-checker/remote` (the accepted remote tip of the bound remote).
//! The remote branch in use is `refs/heads/main`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use borrowchecker_storage::canonical::CanonicalValue;
use borrowchecker_storage::envelope::Envelope;
use borrowchecker_storage::{DatasetManifest, StorageError};
use git2::{ErrorCode, ObjectType, Reference};

/// The repository type used by the adapter.
pub type Repository = git2::Repository;
/// An object ID in the repository's SHA-1 or SHA-256 object format.
pub type ObjectId = git2::Oid;
/// The repository's object format (hash algorithm).
pub type HashAlgo = git2::ObjectFormat;

/// A file mode in a tree entry. Git uses a small fixed set of values rather
/// than full POSIX modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileMode {
    /// `40000` — a subdirectory (the entry's ID names another tree).
    Tree,
    /// `100644` — a regular, non-executable file.
    Regular,
    /// `100755` — a regular, executable file.
    Executable,
    /// `120000` — a symbolic link (the blob holds the link target).
    Symlink,
    /// `160000` — a gitlink / submodule (the ID is a commit in another repo).
    Gitlink,
}

impl FileMode {
    /// The octal-ASCII form written on the wire (no leading zero).
    pub const fn as_octal(self) -> &'static str {
        match self {
            FileMode::Tree => "40000",
            FileMode::Regular => "100644",
            FileMode::Executable => "100755",
            FileMode::Symlink => "120000",
            FileMode::Gitlink => "160000",
        }
    }
}

impl TryFrom<i32> for FileMode {
    type Error = StorageError;

    fn try_from(mode: i32) -> Result<Self, Self::Error> {
        match mode as u32 {
            0o040000 => Ok(FileMode::Tree),
            0o100644 => Ok(FileMode::Regular),
            0o100755 => Ok(FileMode::Executable),
            0o120000 => Ok(FileMode::Symlink),
            0o160000 => Ok(FileMode::Gitlink),
            other => Err(io_message(format!("tree: unknown file mode {other:o}"))),
        }
    }
}

impl TryFrom<git2::FileMode> for FileMode {
    type Error = StorageError;

    fn try_from(mode: git2::FileMode) -> Result<Self, Self::Error> {
        match mode {
            git2::FileMode::Tree => Ok(FileMode::Tree),
            git2::FileMode::Blob => Ok(FileMode::Regular),
            git2::FileMode::BlobExecutable => Ok(FileMode::Executable),
            git2::FileMode::Link => Ok(FileMode::Symlink),
            git2::FileMode::Commit => Ok(FileMode::Gitlink),
            other => Err(io_message(format!(
                "tree: unsupported git2 file mode {other:?}"
            ))),
        }
    }
}

impl From<FileMode> for i32 {
    fn from(mode: FileMode) -> Self {
        match mode {
            FileMode::Tree => 0o040000,
            FileMode::Regular => 0o100644,
            FileMode::Executable => 0o100755,
            FileMode::Symlink => 0o120000,
            FileMode::Gitlink => 0o160000,
        }
    }
}

impl From<FileMode> for git2::FileMode {
    fn from(mode: FileMode) -> Self {
        match mode {
            FileMode::Tree => git2::FileMode::Tree,
            FileMode::Regular => git2::FileMode::Blob,
            FileMode::Executable => git2::FileMode::BlobExecutable,
            FileMode::Symlink => git2::FileMode::Link,
            FileMode::Gitlink => git2::FileMode::Commit,
        }
    }
}

/// A `name <email> <unix-seconds> <tz>` identity-and-time stamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// Display name (raw bytes).
    pub name: Vec<u8>,
    /// Email address (raw bytes).
    pub email: Vec<u8>,
    /// Seconds since the Unix epoch.
    pub time: i64,
    /// Timezone offset exactly as written, for example `+0000`.
    pub tz: Vec<u8>,
}

/// The owned commit data needed by the storage adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    /// The root tree this commit snapshots.
    pub tree: ObjectId,
    /// Parent commits, in their original order.
    pub parents: Vec<ObjectId>,
}

/// Parses a complete object ID using the repository's object format. Unlike
/// `Oid::from_str_ext` by itself, this rejects abbreviated object ID prefixes.
pub fn parse_oid(format: HashAlgo, hex: &str) -> Result<ObjectId, git2::Error> {
    let expected = match format {
        HashAlgo::Sha1 => 40,
        HashAlgo::Sha256 => 64,
        _ => {
            return Err(git2::Error::from_str(
                "unsupported git object format for object ID parsing",
            ));
        }
    };
    if hex.len() != expected {
        return Err(git2::Error::from_str(&format!(
            "object ID has {} hex digits, expected {expected}",
            hex.len()
        )));
    }
    ObjectId::from_str_ext(hex, format)
}

/// Formats an object ID as lowercase hexadecimal.
pub fn oid_to_hex(id: &ObjectId) -> String {
    id.to_string()
}

/// Returns the all-zero object ID for `format`.
pub fn zero_oid(format: HashAlgo) -> ObjectId {
    match format {
        HashAlgo::Sha1 => ObjectId::ZERO_SHA1,
        HashAlgo::Sha256 => ObjectId::ZERO_SHA256,
        _ => panic!("unsupported git object format {format}"),
    }
}

/// Returns the repository's object format.
pub fn object_format(repo: &Repository) -> HashAlgo {
    repo.object_format()
}

/// The local log tip ref.
pub const LOG_REF: &str = "refs/borrow-checker/log";
/// The accepted remote tip ref of the bound remote.
pub const REMOTE_REF: &str = "refs/borrow-checker/remote";
/// The remote branch in use.
pub const MAIN_REF: &str = "refs/heads/main";
/// The only allowed root directory.
pub const EVENTS_DIR: &str = "events";
/// The reserved root manifest file.
pub const MANIFEST_FILE: &str = "borrowchecker.json";

/// Maps a git error on a local repository path to a storage error.
/// Local ref/object failures are `Io`; absence is handled by the caller.
pub fn local_error(e: impl std::fmt::Display) -> StorageError {
    StorageError::Io(std::io::Error::other(format!("git: {e}")))
}

/// Maps a git error on a transport path to a storage error, recognizing
/// authentication and host-key refusals from the library's error text.
pub fn transport_error(e: impl std::fmt::Display) -> StorageError {
    let text = e.to_string();
    let lower = text.to_lowercase();
    if text.contains("ssh: HostKeyRejected") || lower.contains("host key") {
        StorageError::HostKeyChanged
    } else if lower.contains("auth")
        || lower.contains("permission denied")
        || lower.contains("401")
        || lower.contains("403")
    {
        StorageError::Auth
    } else if text.contains("tls: ") || lower.contains("certificate") {
        // HTTPS certificate validation failure: Network with the cause kept.
        StorageError::Network(text)
    } else {
        StorageError::Network(text)
    }
}

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::InvalidData(message.into())
}

fn io_message(message: impl Into<String>) -> StorageError {
    StorageError::Io(std::io::Error::other(message.into()))
}

/// Reads an object's exact payload bytes from the repository ODB.
fn read_object_bytes(repo: &Repository, id: &ObjectId) -> Result<Vec<u8>, StorageError> {
    let odb = repo.odb().map_err(local_error)?;
    let object = odb.read(*id).map_err(local_error)?;
    Ok(object.data().to_vec())
}

/// Create a bare repository layout at `path` and open it.
pub fn init_bare(path: &Path) -> Result<Repository, StorageError> {
    // Keep the adapter's original minimal bytes and directory set. In
    // particular, Repository::init_bare would add different config defaults.
    for directory in ["objects/pack", "objects/info", "refs/heads", "refs/tags"] {
        std::fs::create_dir_all(path.join(directory)).map_err(local_error)?;
    }
    std::fs::write(
        path.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
    )
    .map_err(local_error)?;
    std::fs::write(path.join("HEAD"), b"ref: refs/heads/main\n").map_err(local_error)?;
    Repository::open_bare(path).map_err(local_error)
}

/// Open the bare repo at `path`, initializing it if empty.
pub fn open_or_init(path: &Path) -> Result<Repository, StorageError> {
    if path.join("HEAD").is_file() && path.join("objects").is_dir() {
        Repository::open_bare(path).map_err(local_error)
    } else {
        std::fs::create_dir_all(path)?;
        init_bare(path)
    }
}

/// Reads a ref. Absence (`NotFound`) is `Ok(None)`; any other failure,
/// including an unreadable ref file or a symbolic ref where a direct one is
/// required, is `Io` — never silently treated as absence.
pub fn read_ref(repo: &Repository, name: &str) -> Result<Option<ObjectId>, StorageError> {
    let reference = match repo.find_reference(name) {
        Ok(reference) => reference,
        Err(e) if e.code() == ErrorCode::NotFound => return Ok(None),
        Err(e) => return Err(local_error(e)),
    };
    if let Some(id) = reference.target() {
        return Ok(Some(id));
    }
    if let Some(target) = reference.symbolic_target_bytes() {
        let target = String::from_utf8_lossy(target);
        return Err(io_message(format!(
            "ref {name:?} is symbolic and points to {target:?}; expected a direct ref"
        )));
    }
    Err(io_message(format!(
        "ref {name:?} is neither direct nor symbolic; expected a direct ref"
    )))
}

/// The result of a conditional ref update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefUpdate {
    /// The ref moved (or was deleted) from exactly the expected value.
    Done,
    /// The ref was not at the expected value; nothing changed.
    NotAtExpected,
}

/// Identity of an exclusively created regular-file lock. The open file is kept
/// alive by the caller so its inode cannot be reused while the identity is
/// checked.
#[derive(Clone, Copy)]
struct LockIdentity {
    dev: u64,
    ino: u64,
    file_type: std::fs::FileType,
}

impl LockIdentity {
    fn capture(file: &File) -> Result<Self, StorageError> {
        let metadata = file.metadata()?;
        Ok(LockIdentity {
            dev: metadata.dev(),
            ino: metadata.ino(),
            file_type: metadata.file_type(),
        })
    }

    /// Returns false when the path is gone. A replacement is an error, never
    /// something the caller may rename over or unlink.
    fn check(&self, path: &Path, description: &str) -> Result<bool, StorageError> {
        match std::fs::symlink_metadata(path) {
            Ok(current)
                if self.file_type.is_file()
                    && current.file_type().is_file()
                    && current.dev() == self.dev
                    && current.ino() == self.ino =>
            {
                Ok(true)
            }
            Ok(_) => Err(io_message(format!(
                "the {description} lock {} changed ownership; the replacement was preserved",
                path.display()
            ))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    fn verify(&self, path: &Path, description: &str) -> Result<(), StorageError> {
        if self.check(path, description)? {
            Ok(())
        } else {
            Err(io_message(format!(
                "the {description} lock {} disappeared; the ref was preserved",
                path.display()
            )))
        }
    }

    /// Releases an armed lock: removes the path only while it is still the
    /// file this process created. A replacement is preserved and reported; a
    /// lock that disappeared while armed is observed tampering.
    fn release(&self, path: &Path, description: &str) -> Result<(), StorageError> {
        if self.check(path, description)? {
            drop_lock(path)
        } else {
            Err(io_message(format!(
                "the {description} lock {} disappeared while it was armed; tampering was detected",
                path.display()
            )))
        }
    }
}

/// Removes a lock file whose identity was just verified. A lock that vanished
/// between the identity check and the unlink is observed tampering.
fn drop_lock(lock: &Path) -> Result<(), StorageError> {
    match std::fs::remove_file(lock) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(io_message(format!(
            "the lock file {} disappeared between its identity check and removal; tampering was detected",
            lock.display()
        ))),
        Err(e) => Err(StorageError::Io(e)),
    }
}

/// An exclusively created `packed-refs.lock`, held for a complete deletion.
struct PackedRefsLock {
    path: PathBuf,
    _file: File,
    identity: LockIdentity,
}

impl PackedRefsLock {
    fn acquire(repo: &Path) -> Result<Self, StorageError> {
        let path = repo.join("packed-refs.lock");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| io_message(format!("cannot lock packed-refs for deletion: {e}")))?;
        let identity = LockIdentity::capture(&file)?;
        Ok(PackedRefsLock {
            path,
            _file: file,
            identity,
        })
    }

    fn release(self) -> Result<(), StorageError> {
        self.identity.release(&self.path, "packed-refs")
    }
}

/// Syncs a file and its parent directory so a rename or unlink survives a
/// power loss where the filesystem supports it.
fn sync_parent(path: &Path) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Moves or deletes a ref only from an expected object ID (expected absence
/// when `expected` is `None`).
///
/// Ref writes deliberately do not go through git2: this is Git's own
/// lock-file protocol, done by the adapter. The lock file is created
/// exclusively, the ref is read while the lock is held, compared, and only
/// then renamed into place or removed. Lock identity (device, inode, regular-
/// file type) is verified immediately before every rename or unlink and again
/// at cleanup;
/// cleanup never unlinks a replacement lock. Deletion additionally holds
/// `packed-refs.lock` from before the ref lookup through the packed check,
/// unlink and directory sync, and fails closed when packed state cannot be
/// locked. Deleting a ref present in packed-refs is unsupported and preserves
/// both packed and loose state.
///
/// These checks protect the cooperating-Git-writer boundary (writers honor
/// lock pathnames and never replace a held lock). Arbitrary non-cooperating
/// pathname swaps cannot be made atomic by check-then-act; post-operation
/// verification reports observed tampering rather than claiming to close that
/// race.
pub fn conditional_ref(
    repo_dir: &Path,
    name: &str,
    new: Option<ObjectId>,
    expected: Option<ObjectId>,
) -> Result<RefUpdate, StorageError> {
    if !Reference::is_valid_name(name) {
        return Err(invalid(format!("invalid ref name {name:?}")));
    }
    let target = repo_dir.join(name);
    let lock = repo_dir.join(format!("{name}.lock"));
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut lock_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&lock)
        .map_err(|e| io_message(format!("cannot lock ref {name:?}: {e}")))?;
    let lock_identity = LockIdentity::capture(&lock_file)?;
    let mut cleanup_armed = true;
    let outcome = (|| {
        // A deletion must not even look up the ref before excluding
        // `git pack-refs`: lookup itself can read packed-refs.
        let packed_lock = if new.is_none() {
            Some(PackedRefsLock::acquire(repo_dir)?)
        } else {
            None
        };
        let outcome = conditional_ref_locked(
            repo_dir,
            name,
            &target,
            &lock,
            &mut lock_file,
            &lock_identity,
            packed_lock.as_ref(),
            new,
            expected,
            &mut cleanup_armed,
        );
        if let Some(lock) = packed_lock {
            lock.release()?;
        }
        outcome
    })();
    if cleanup_armed {
        lock_identity.release(&lock, "loose ref")?;
    }
    outcome
}

/// Checks packed-refs directly while the caller holds `packed-refs.lock`.
/// Malformed object IDs and unreadable state fail closed; comments, blank
/// lines and peeled (`^`) lines do not name refs themselves.
fn packed_ref_contains(
    repo_dir: &Path,
    name: &str,
    format: HashAlgo,
) -> Result<bool, StorageError> {
    let path = repo_dir.join("packed-refs");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(StorageError::Io(e)),
    };
    let hex_len = match format {
        HashAlgo::Sha1 => 40,
        HashAlgo::Sha256 => 64,
        _ => return Err(io_message("unsupported repository object format")),
    };
    let mut found = false;
    for line in bytes.split(|&b| b == b'\n') {
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b"^") {
            continue;
        }
        let Some(space) = line.iter().position(|&b| b == b' ') else {
            return Err(io_message(format!(
                "malformed packed-refs entry in {}",
                path.display()
            )));
        };
        let (hex, ref_name) = line.split_at(space);
        let ref_name = &ref_name[1..];
        if hex.len() != hex_len || !hex.iter().all(|b| b.is_ascii_hexdigit()) || ref_name.is_empty()
        {
            return Err(io_message(format!(
                "malformed packed-refs entry in {}",
                path.display()
            )));
        }
        if ref_name == name.as_bytes() {
            found = true;
        }
    }
    Ok(found)
}

#[allow(clippy::too_many_arguments)]
fn conditional_ref_locked(
    repo_dir: &Path,
    name: &str,
    target: &Path,
    lock: &Path,
    lock_file: &mut File,
    lock_identity: &LockIdentity,
    packed_lock: Option<&PackedRefsLock>,
    new: Option<ObjectId>,
    expected: Option<ObjectId>,
    cleanup_armed: &mut bool,
) -> Result<RefUpdate, StorageError> {
    let store = Repository::open_bare(repo_dir).map_err(local_error)?;
    let actual = read_ref(&store, name)?;
    let matches = match expected {
        Some(expected) => actual.as_ref() == Some(&expected),
        None => actual.is_none(),
    };
    if !matches {
        return Ok(RefUpdate::NotAtExpected);
    }
    match new {
        Some(new) => {
            let mut contents = oid_to_hex(&new).into_bytes();
            contents.push(b'\n');
            lock_file.write_all(&contents)?;
            lock_file.sync_all()?;
            lock_identity.verify(lock, "loose ref")?;
            std::fs::rename(lock, target)?;
            // The rename consumed our lock. Never unlink a new lock another
            // writer may have created at the same path before directory sync.
            *cleanup_armed = false;
            sync_parent(target)?;
        }
        None => {
            if packed_ref_contains(repo_dir, name, object_format(&store))? {
                return Err(io_message(format!(
                    "deleting ref {name:?} present in packed-refs is unsupported; the ref was preserved"
                )));
            }
            let packed_lock = packed_lock.ok_or_else(|| {
                io_message("deletion has no packed-refs lock guard; the ref was preserved")
            })?;
            // These checks must remain immediately before the destructive
            // unlink; release-time checks alone are too late to preserve it.
            lock_identity.verify(lock, "loose ref")?;
            packed_lock
                .identity
                .verify(&packed_lock.path, "packed-refs")?;
            match std::fs::remove_file(target) {
                Ok(()) => sync_parent(target)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // The ref was verified present and both deletion locks
                    // were verified immediately before this unlink. Under the
                    // cooperating-writer boundary nobody else may remove it
                    // while the locks are held, so its disappearance is
                    // observed tampering.
                    return Err(io_message(format!(
                        "the ref {} disappeared after it was verified present; tampering was detected",
                        target.display()
                    )));
                }
                Err(e) => return Err(StorageError::Io(e)),
            }
            // Report tampering visible after the operation.
            lock_identity.verify(lock, "loose ref")?;
            packed_lock
                .identity
                .verify(&packed_lock.path, "packed-refs")?;
        }
    }
    Ok(RefUpdate::Done)
}

/// Parses the commit object at `id`.
pub fn commit_of(repo: &Repository, id: &ObjectId) -> Result<Commit, StorageError> {
    let commit = repo.find_commit(*id).map_err(local_error)?;
    let parents = (0..commit.parent_count())
        .map(|index| commit.parent_id(index).map_err(local_error))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Commit {
        tree: commit.tree_id(),
        parents,
    })
}

/// Whether `ancestor` is an ancestor of `descendant`.
pub fn is_ancestor_of(
    repo: &Repository,
    ancestor: &ObjectId,
    descendant: &ObjectId,
) -> Result<bool, StorageError> {
    // git2 deliberately excludes equality from graph_descendant_of; the
    // adapter's ancestry relation has always included it.
    if ancestor == descendant {
        return Ok(true);
    }
    repo.graph_descendant_of(*descendant, *ancestor)
        .map_err(local_error)
}

/// One entry of a walked tree, directories included.
#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub path: Vec<u8>,
    pub mode: FileMode,
    pub id: ObjectId,
}

/// An owned single-level tree entry, with its name kept as raw bytes.
struct OwnedTreeEntry {
    name: Vec<u8>,
    mode: FileMode,
    id: ObjectId,
}

/// Reads and validates one tree level without losing non-UTF-8 names or
/// normalizing away an unsupported raw mode.
fn read_tree_entries(
    repo: &Repository,
    tree_id: &ObjectId,
) -> Result<Vec<OwnedTreeEntry>, StorageError> {
    let tree = repo.find_tree(*tree_id).map_err(local_error)?;
    tree.iter()
        .map(|entry| {
            let name = entry.name_bytes();
            if name.is_empty() || name.contains(&b'/') || name.contains(&0) {
                return Err(io_message(
                    "tree: entry name is not a single path component",
                ));
            }
            Ok(OwnedTreeEntry {
                name: name.to_vec(),
                mode: FileMode::try_from(entry.filemode_raw())?,
                id: entry.id(),
            })
        })
        .collect()
}

/// Walks a tree recursively, collecting every entry including directories and
/// rejecting duplicate names within one tree level (a repeated path in a Git
/// tree is always `InvalidData`, independent of content equality).
pub fn walk_tree(repo: &Repository, tree_id: &ObjectId) -> Result<Vec<TreeEntry>, StorageError> {
    let mut out = Vec::new();
    walk_into(repo, tree_id, &[], &mut out)?;
    Ok(out)
}

fn walk_into(
    repo: &Repository,
    tree_id: &ObjectId,
    prefix: &[u8],
    out: &mut Vec<TreeEntry>,
) -> Result<(), StorageError> {
    let entries = read_tree_entries(repo, tree_id)?;
    let mut names: BTreeSet<&[u8]> = BTreeSet::new();
    for entry in &entries {
        if !names.insert(&entry.name) {
            let mut path = prefix.to_vec();
            if !path.is_empty() {
                path.push(b'/');
            }
            path.extend_from_slice(&entry.name);
            return Err(invalid(format!(
                "tree contains the path {:?} twice",
                String::from_utf8_lossy(&path)
            )));
        }
        let mut path = prefix.to_vec();
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(&entry.name);
        out.push(TreeEntry {
            path: path.clone(),
            mode: entry.mode,
            id: entry.id,
        });
        if entry.mode == FileMode::Tree {
            walk_into(repo, &entry.id, &path, out)?;
        }
    }
    Ok(())
}

/// A validated snapshot of one commit's tree.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The dataset manifest, when the tree carries a valid one.
    pub manifest: Option<DatasetManifest>,
    /// Every event of the tree, in path order, with exact canonical bytes.
    pub events: Vec<Envelope>,
    /// Allowed root files other than the manifest: (path, blob id). Copied
    /// unchanged into trees the adapter builds.
    pub root_files: Vec<(Vec<u8>, ObjectId)>,
}

/// The wire path of one event file.
pub fn event_path(envelope: &Envelope) -> Vec<u8> {
    format!(
        "{EVENTS_DIR}/{}/{}.json",
        envelope.event_type(),
        envelope.id()
    )
    .into_bytes()
}

/// Reads and fully validates the tree of the commit at `tip`: structure
/// (paths, modes, duplicates), every raw event envelope against its path, and
/// the dataset manifest. Event-bearing trees without a valid manifest are
/// `InvalidData`, not empty.
pub fn read_snapshot(repo: &Repository, tip: &ObjectId) -> Result<Snapshot, StorageError> {
    let commit = commit_of(repo, tip)?;
    let entries = walk_tree(repo, &commit.tree)?;
    validate_tree(repo, &entries)
}

/// Validates walked tree entries and reads the snapshot they describe.
fn validate_tree(repo: &Repository, entries: &[TreeEntry]) -> Result<Snapshot, StorageError> {
    let mut root_files: Vec<(Vec<u8>, ObjectId)> = Vec::new();
    let mut manifest: Option<DatasetManifest> = None;
    let mut events: Vec<Envelope> = Vec::new();
    let mut event_ids: BTreeSet<uuid::Uuid> = BTreeSet::new();

    // Root level: regular files (root files, including the manifest) and at
    // most the `events` directory. Everything else is refused.
    for entry in entries.iter().filter(|e| !e.path.contains(&b'/')) {
        let name = String::from_utf8_lossy(&entry.path).to_string();
        match entry.mode {
            FileMode::Regular => {
                if entry.path == EVENTS_DIR.as_bytes() {
                    return Err(invalid(format!(
                        "root entry {EVENTS_DIR:?} must be a directory, not a regular file"
                    )));
                }
                if entry.path == MANIFEST_FILE.as_bytes() {
                    manifest = Some(parse_manifest(repo, &entry.id)?);
                } else {
                    root_files.push((entry.path.clone(), entry.id));
                }
            }
            FileMode::Tree => {
                if entry.path != EVENTS_DIR.as_bytes() {
                    return Err(invalid(format!(
                        "root directory {name:?} is not allowed; only {EVENTS_DIR:?} may be a directory"
                    )));
                }
            }
            other => {
                return Err(invalid(format!(
                    "root entry {name:?} has refused mode {}",
                    other.as_octal()
                )));
            }
        }
    }

    // The events directory: only type directories (mode 040000, non-empty),
    // each holding only regular event files (mode 100644) one level deep.
    for entry in entries.iter().filter(|e| {
        e.path.len() > EVENTS_DIR.len()
            && e.path.starts_with(EVENTS_DIR.as_bytes())
            && e.path[EVENTS_DIR.len()] == b'/'
    }) {
        let rest = &entry.path[EVENTS_DIR.len() + 1..];
        match rest.iter().position(|&b| b == b'/') {
            None => {
                // A type directory directly under events/.
                if entry.mode != FileMode::Tree {
                    return Err(invalid(format!(
                        "entry {:?} directly under {EVENTS_DIR:?} must be a type directory (mode 040000), found mode {}",
                        String::from_utf8_lossy(&entry.path),
                        entry.mode.as_octal()
                    )));
                }
                let prefix = format!("{}/", String::from_utf8_lossy(&entry.path));
                let has_children = entries
                    .iter()
                    .any(|e| e.path.starts_with(prefix.as_bytes()) && e.path.len() > prefix.len());
                if !has_children {
                    return Err(invalid(format!(
                        "type directory {:?} is empty",
                        String::from_utf8_lossy(&entry.path)
                    )));
                }
            }
            Some(slash) => {
                // An event file under a type directory; exactly one level deep.
                if rest[slash + 1..].contains(&b'/') {
                    return Err(invalid(format!(
                        "path {:?} is nested too deep under {EVENTS_DIR:?}",
                        String::from_utf8_lossy(&entry.path)
                    )));
                }
                if entry.mode != FileMode::Regular {
                    return Err(invalid(format!(
                        "event file {:?} has refused mode {}; expected 100644",
                        String::from_utf8_lossy(&entry.path),
                        entry.mode.as_octal()
                    )));
                }
                let bytes = read_object_bytes(repo, &entry.id)?;
                let envelope = Envelope::from_canonical_bytes(&bytes)?;
                if event_path(&envelope) != entry.path {
                    return Err(invalid(format!(
                        "event file {:?} does not match its envelope type {:?} and id {}",
                        String::from_utf8_lossy(&entry.path),
                        envelope.event_type(),
                        envelope.id()
                    )));
                }
                if !event_ids.insert(envelope.id()) {
                    return Err(invalid(format!(
                        "event ID {} occurs more than once in the tree",
                        envelope.id()
                    )));
                }
                events.push(envelope);
            }
        }
    }

    if !events.is_empty() && manifest.is_none() {
        return Err(invalid(
            "event-bearing tree has no valid dataset manifest (borrowchecker.json)",
        ));
    }

    events.sort_by_key(event_path);
    Ok(Snapshot {
        manifest,
        events,
        root_files,
    })
}

/// Parses and validates the root manifest file's exact canonical bytes.
pub fn parse_manifest(repo: &Repository, blob: &ObjectId) -> Result<DatasetManifest, StorageError> {
    let bytes = read_object_bytes(repo, blob)?;
    parse_manifest_bytes(&bytes)
}

/// Parses and validates manifest bytes (canonical JSON, exact schema).
pub fn parse_manifest_bytes(bytes: &[u8]) -> Result<DatasetManifest, StorageError> {
    let value = CanonicalValue::from_canonical_bytes(bytes)?;
    let object = value
        .view()
        .as_object()
        .ok_or_else(|| invalid("dataset manifest must be an object"))?;
    if object.len() != 3 {
        return Err(invalid(format!(
            "dataset manifest must have exactly 3 keys, found {}",
            object.len()
        )));
    }
    let dataset_id = object
        .get("dataset_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("manifest key \"dataset_id\" must be a string"))?;
    let dataset_id =
        borrowchecker_storage::envelope::parse_uuid(dataset_id, "manifest dataset_id")?;
    let format = object
        .get("format")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("manifest key \"format\" must be a string"))?;
    let version = object
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("manifest key \"version\" must be a string"))?;
    let manifest = DatasetManifest {
        dataset_id,
        format: format.to_string(),
        version: version.to_string(),
    };
    manifest.validate()?;
    Ok(manifest)
}

/// Encodes a manifest as its exact canonical root-file bytes.
pub fn manifest_bytes(manifest: &DatasetManifest) -> Result<Vec<u8>, StorageError> {
    manifest.validate()?;
    let value = CanonicalValue::object([
        (
            "dataset_id",
            CanonicalValue::string(manifest.dataset_id.to_string()),
        ),
        ("format", CanonicalValue::string(manifest.format.clone())),
        ("version", CanonicalValue::string(manifest.version.clone())),
    ])?;
    Ok(value.to_canonical_bytes())
}

/// The commits reachable from `tip` in deterministic topological order:
/// parents before children, ties broken by commit ID hex. Every device
/// computes the identical order from the same commit graph.
pub fn topo_order(repo: &Repository, tip: &ObjectId) -> Result<Vec<ObjectId>, StorageError> {
    // Revwalk enumerates reachability only. Its traversal order is deliberately
    // discarded in favor of the adapter's deterministic sort below.
    let mut revwalk = repo.revwalk().map_err(local_error)?;
    revwalk.push(*tip).map_err(local_error)?;
    let mut commits: Vec<(ObjectId, Commit)> = Vec::new();
    for id in revwalk {
        let id = id.map_err(local_error)?;
        let commit = commit_of(repo, &id)?;
        commits.push((id, commit));
    }
    let by_hex: BTreeMap<String, &(ObjectId, Commit)> = commits
        .iter()
        .map(|entry| (oid_to_hex(&entry.0), entry))
        .collect();
    let mut emitted: BTreeSet<String> = BTreeSet::new();
    let mut order: Vec<ObjectId> = Vec::new();
    while order.len() < commits.len() {
        let mut progressed = false;
        for (hex, (_, commit)) in &by_hex {
            if emitted.contains(hex.as_str()) {
                continue;
            }
            let parents_done = commit.parents.iter().all(|parent| {
                let parent_hex = oid_to_hex(parent);
                emitted.contains(parent_hex.as_str()) || !by_hex.contains_key(&parent_hex)
            });
            if parents_done {
                emitted.insert(hex.clone());
                order.push(commit_id_of(&by_hex, hex));
                progressed = true;
            }
        }
        if !progressed {
            return Err(io_message("commit graph has a cycle"));
        }
    }
    Ok(order)
}

fn commit_id_of(map: &BTreeMap<String, &(ObjectId, Commit)>, hex: &str) -> ObjectId {
    map.get(hex).expect("hex present").0
}

/// Flattens a tree to leaf entries keyed by their raw, `/`-joined byte paths.
fn flatten_leaves(
    repo: &Repository,
    tree_id: &ObjectId,
) -> Result<BTreeMap<Vec<u8>, (FileMode, ObjectId)>, StorageError> {
    let mut out = BTreeMap::new();
    flatten_leaves_into(repo, tree_id, &[], &mut out)?;
    Ok(out)
}

fn flatten_leaves_into(
    repo: &Repository,
    tree_id: &ObjectId,
    prefix: &[u8],
    out: &mut BTreeMap<Vec<u8>, (FileMode, ObjectId)>,
) -> Result<(), StorageError> {
    for entry in read_tree_entries(repo, tree_id)? {
        let mut path = prefix.to_vec();
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(&entry.name);
        if entry.mode == FileMode::Tree {
            flatten_leaves_into(repo, &entry.id, &path, out)?;
        } else {
            out.insert(path, (entry.mode, entry.id));
        }
    }
    Ok(())
}

/// Orders a validated tip snapshot's events by the commit that introduced
/// them (topological order, parents first), then by path within one commit.
/// Deterministic across devices for the same commit graph.
pub fn ordered_events(
    repo: &Repository,
    tip: &ObjectId,
    snapshot: &Snapshot,
) -> Result<Vec<Envelope>, StorageError> {
    if snapshot.events.is_empty() {
        return Ok(Vec::new());
    }
    let order = topo_order(repo, tip)?;
    let mut seen: BTreeSet<Vec<u8>> = BTreeSet::new();
    let mut attributed: Vec<(usize, Vec<u8>)> = Vec::new();
    for (index, commit_id) in order.iter().enumerate() {
        let commit = commit_of(repo, commit_id)?;
        let entries = flatten_leaves(repo, &commit.tree)?;
        for path in entries.keys() {
            if path.starts_with(b"events/") && seen.insert(path.clone()) {
                attributed.push((index, path.clone()));
            }
        }
    }
    let by_path: BTreeMap<Vec<u8>, &Envelope> =
        snapshot.events.iter().map(|e| (event_path(e), e)).collect();
    let mut ordered: Vec<Envelope> = Vec::with_capacity(snapshot.events.len());
    for (_, path) in attributed {
        if let Some(envelope) = by_path.get(&path) {
            ordered.push((*envelope).clone());
        }
    }
    // Any event not attributed (cannot happen for a validated tip, whose own
    // tree is walked last) keeps path order at the end.
    for envelope in &snapshot.events {
        if !ordered.iter().any(|e| e.id() == envelope.id()) {
            ordered.push(envelope.clone());
        }
    }
    Ok(ordered)
}

/// Converts a validated `YYYY-MM-DDTHH:MM:SSZ` timestamp to whole UTC seconds
/// since the epoch for a Git commit time. A pinned leap second (`:60`) is
/// written as the fifty-ninth second, per the protocol.
pub fn git_time(at: &str) -> Result<i64, StorageError> {
    let bytes = at.as_bytes();
    if bytes.len() != 20 {
        return Err(invalid(format!("timestamp {at:?} has the wrong form")));
    }
    let num = |start: usize, width: usize| -> Result<i64, StorageError> {
        let mut value = 0i64;
        for byte in &bytes[start..start + width] {
            if !byte.is_ascii_digit() {
                return Err(invalid(format!("timestamp {at:?} has non-digit fields")));
            }
            value = value * 10 + i64::from(byte - b'0');
        }
        Ok(value)
    };
    let year = num(0, 4)?;
    let month = num(5, 2)?;
    let day = num(8, 2)?;
    let hour = num(11, 2)?;
    let minute = num(14, 2)?;
    let second = num(17, 2)?;
    // Days from civil (Howard Hinnant's algorithm), epoch 1970-01-01.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let second = second.min(59);
    Ok(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// The commit author/committer for a change: the shared `by` actor and the
/// shared `at` time (later of `at` and the epoch), per the protocol.
pub fn change_signature(by: &str, at: &str) -> Result<Signature, StorageError> {
    let time = git_time(at)?.max(0);
    let (name, email) = if by == "unknown" {
        (
            "unknown".to_string(),
            "unknown@events.borrowchecker.invalid".to_string(),
        )
    } else {
        (by.to_string(), format!("{by}@events.borrowchecker.invalid"))
    };
    Ok(Signature {
        name: name.into_bytes(),
        email: email.into_bytes(),
        time,
        tz: b"+0000".to_vec(),
    })
}

/// The author/committer of an integration commit.
pub fn integration_signature(time: i64) -> Signature {
    Signature {
        name: b"BorrowChecker".to_vec(),
        email: b"sync@events.borrowchecker.invalid".to_vec(),
        time,
        tz: b"+0000".to_vec(),
    }
}

/// The author/committer of a dataset metadata (initialization) commit.
pub fn metadata_signature(time: i64) -> Signature {
    Signature {
        name: b"BorrowChecker".to_vec(),
        email: b"dataset@events.borrowchecker.invalid".to_vec(),
        time,
        tz: b"+0000".to_vec(),
    }
}

/// Whole seconds since the epoch for "now" (integration and metadata commits).
pub fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The flattened leaf entries of a commit's tree, for tree building.
pub fn leaf_entries(
    repo: &Repository,
    tip: &ObjectId,
) -> Result<Vec<(Vec<u8>, FileMode, ObjectId)>, StorageError> {
    let commit = commit_of(repo, tip)?;
    Ok(flatten_leaves(repo, &commit.tree)?
        .into_iter()
        .map(|(path, (mode, id))| (path, mode, id))
        .collect())
}

/// Appends the canonical `name <email> seconds tz` signature bytes.
fn write_signature(payload: &mut Vec<u8>, signature: &Signature) {
    payload.extend_from_slice(&signature.name);
    payload.extend_from_slice(b" <");
    payload.extend_from_slice(&signature.email);
    payload.extend_from_slice(b"> ");
    payload.extend_from_slice(signature.time.to_string().as_bytes());
    payload.push(b' ');
    payload.extend_from_slice(&signature.tz);
}

/// Writes one commit object with the given tree, parents, signature and
/// message, and returns its object ID. Objects are written before any ref
/// move, per the durability order.
pub fn write_commit(
    repo: &Repository,
    tree: ObjectId,
    parents: Vec<ObjectId>,
    signature: &Signature,
    message: &[u8],
) -> Result<ObjectId, StorageError> {
    // Serialize directly rather than using repo.commit: the payload, including
    // non-UTF-8 message bytes and the absence of extra headers/ref side effects,
    // is part of the adapter's persistent format.
    let mut payload = Vec::new();
    payload.extend_from_slice(b"tree ");
    payload.extend_from_slice(oid_to_hex(&tree).as_bytes());
    payload.push(b'\n');
    for parent in &parents {
        payload.extend_from_slice(b"parent ");
        payload.extend_from_slice(oid_to_hex(parent).as_bytes());
        payload.push(b'\n');
    }
    payload.extend_from_slice(b"author ");
    write_signature(&mut payload, signature);
    payload.push(b'\n');
    payload.extend_from_slice(b"committer ");
    write_signature(&mut payload, signature);
    payload.push(b'\n');
    payload.push(b'\n');
    payload.extend_from_slice(message);

    let odb = repo.odb().map_err(local_error)?;
    odb.write(ObjectType::Commit, &payload).map_err(local_error)
}

/// One path component in the tree being built. Leaves and children are kept
/// separately so even duplicate or file/directory-conflicting input retains
/// the old builder's fault-injection behavior; validation happens on reads.
#[derive(Default)]
struct TreeNode {
    leaves: Vec<(FileMode, ObjectId)>,
    children: BTreeMap<Vec<u8>, TreeNode>,
}

/// One entry in a serialized tree level.
struct PendingTreeEntry {
    name: Vec<u8>,
    mode: FileMode,
    id: ObjectId,
}

fn insert_tree_node(root: &mut TreeNode, path: &[u8], mode: FileMode, id: ObjectId) {
    let mut current = root;
    for component in path.split(|&b| b == b'/') {
        current = current.children.entry(component.to_vec()).or_default();
    }
    current.leaves.push((mode, id));
}

/// Git's tree ordering compares raw name bytes and treats a directory name as
/// though it had a trailing slash.
fn compare_tree_entries(a: &PendingTreeEntry, b: &PendingTreeEntry) -> Ordering {
    fn effective_name(entry: &PendingTreeEntry) -> impl Iterator<Item = u8> + '_ {
        let slash = (entry.mode == FileMode::Tree).then_some(b'/');
        entry.name.iter().copied().chain(slash)
    }
    effective_name(a).cmp(effective_name(b))
}

/// Writes one directory and its descendants, returning its tree ID.
fn write_tree_node(odb: &git2::Odb<'_>, node: &TreeNode) -> Result<ObjectId, StorageError> {
    let mut entries = Vec::with_capacity(node.children.len());
    for (name, child) in &node.children {
        for &(mode, id) in &child.leaves {
            entries.push(PendingTreeEntry {
                name: name.clone(),
                mode,
                id,
            });
        }
        if !child.children.is_empty() {
            entries.push(PendingTreeEntry {
                name: name.clone(),
                mode: FileMode::Tree,
                id: write_tree_node(odb, child)?,
            });
        }
    }
    entries.sort_by(compare_tree_entries);

    let mut payload = Vec::new();
    for entry in entries {
        payload.extend_from_slice(entry.mode.as_octal().as_bytes());
        payload.push(b' ');
        payload.extend_from_slice(&entry.name);
        payload.push(0);
        payload.extend_from_slice(entry.id.as_bytes());
    }
    odb.write(ObjectType::Tree, &payload).map_err(local_error)
}

/// Builds a tree from leaf entries (paths may be nested; subtrees are
/// written as needed).
pub fn build_tree(
    repo: &Repository,
    mut entries: Vec<(Vec<u8>, FileMode, ObjectId)>,
) -> Result<ObjectId, StorageError> {
    // The old builder accepted entries in any order and sorted full byte paths
    // before nesting them. Keep that behavior, including for malformed inputs
    // used by fault-injection tests.
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut root = TreeNode::default();
    for (path, mode, id) in entries {
        insert_tree_node(&mut root, &path, mode, id);
    }
    let odb = repo.odb().map_err(local_error)?;
    write_tree_node(&odb, &root)
}

/// Writes a blob and returns its object ID.
pub fn write_blob(repo: &Repository, bytes: &[u8]) -> Result<ObjectId, StorageError> {
    let odb = repo.odb().map_err(local_error)?;
    odb.write(ObjectType::Blob, bytes).map_err(local_error)
}
