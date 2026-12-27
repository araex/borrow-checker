//! Implementation of the spike backend on `puregit` 0.0.2.
//!
//! `puregit` is used through its public API only: objects, trees, refs, config,
//! the smart protocol, and its SSH transport (`SshTransport` on `puressh`).
//! Where the library has no primitive for a probe, the backend says so in the
//! evidence instead of hiding the gap. Two things are done by the adapter and
//! reported as such: the conditional ref update (probe 6) and the user key,
//! which `SshTransport::with_key` only accepts as a file path (probe 2).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use base64::Engine;
use puregit::client;
use puregit::error::{Error as GitError, Result as GitResult};
use puregit::object::{Commit, FileMode, ObjectType, Signature};
use puregit::odb::ObjectDatabase as _;
use puregit::pack::PackWriter;
use puregit::protocol::{pktline, PushRequest, RefUpdateCommand, ReportStatus};
use puregit::refs::Reference;
use puregit::transport::ssh::SshTransport;
use puregit::transport::{Service, Transport};
use puregit::tree_builder::write_tree_from_entries;
use puregit::vfs::{StdFs, Vfs as _};
use puregit::walk::{flatten_tree, RevWalk};
use puregit::{HashAlgo, ObjectId, Repository};
use spike_common::*;

/// The ref the spike reads and moves. Not used by this backend for pushing.
pub struct Backend;

impl Backend {
    pub fn new() -> Self {
        Backend
    }
}

trait GitResultExt<T> {
    fn spike(self) -> Result<T>;
}

impl<T> GitResultExt<T> for GitResult<T> {
    fn spike(self) -> Result<T> {
        self.map_err(|e| SpikeError(e.to_string()))
    }
}

fn git_oid(hex: &str) -> Result<ObjectId> {
    ObjectId::from_hex(HashAlgo::Sha1, hex)
        .map_err(|e: GitError| SpikeError(format!("invalid object ID {hex}: {e}")))
}

fn open_repo(repo: &Path) -> Result<Repository> {
    Repository::open(repo).spike()
}

fn fixed_signature() -> Signature {
    Signature {
        name: b"Borrow Checker Spike".to_vec(),
        email: b"spike@localhost".to_vec(),
        time: 1_700_000_000,
        tz: b"+0000".to_vec(),
    }
}

fn path_components(path: &str) -> Result<()> {
    let bad = path.is_empty()
        || path.starts_with('/')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if bad {
        return err(format!("invalid repository path {path:?}"));
    }
    Ok(())
}

fn commit_of(repo: &Repository, id: &ObjectId) -> Result<Commit> {
    let payload = repo.objects().read_typed(id, ObjectType::Commit).spike()?;
    Commit::parse(repo.algo(), &payload).spike()
}

/// The flat tree of a commit: path, mode, object ID.
fn tree_entries(repo: &Repository, commit: &Commit) -> Result<Vec<(Vec<u8>, FileMode, ObjectId)>> {
    Ok(flatten_tree(repo.objects(), &commit.tree)
        .spike()?
        .into_iter()
        .map(|(path, (mode, id))| (path, mode, id))
        .collect())
}

/// `events/` files of a commit by path and object ID.
fn events_at(repo: &Repository, id: &ObjectId) -> Result<BTreeMap<String, ObjectId>> {
    let commit = commit_of(repo, id)?;
    Ok(tree_entries(repo, &commit)?
        .into_iter()
        .filter(|(path, _, _)| path.starts_with(b"events/"))
        .map(|(path, _, id)| (String::from_utf8_lossy(&path).to_string(), id))
        .collect())
}

fn sync_entry(path: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_dir() {
        for entry in std::fs::read_dir(path)? {
            sync_entry(&entry?.path())?;
        }
    }
    File::open(path)?.sync_all()?;
    Ok(())
}

/// Syncs the directory that holds `path`.
fn sync_parent(path: &Path) -> Result<()> {
    let parent = match path.parent() {
        Some(parent) => parent.to_path_buf(),
        None => return Ok(()),
    };
    std::fs::create_dir_all(&parent)?;
    File::open(&parent)?.sync_all()?;
    Ok(())
}

/// Removes a lock file whose identity was just verified. Every failure is
/// reported: a left behind lock blocks every later update of the ref, and a
/// lock that vanished between the identity check and the unlink is observed
/// tampering, not a released lock. A lock consumed by a successful rename is
/// disarmed and never reaches this function.
fn drop_lock(lock: &Path) -> Result<()> {
    match std::fs::remove_file(lock) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(spike_common::control::infrastructure_error(format!(
                "the lock file {} disappeared between its identity check and removal; tampering was detected",
                lock.display()
            )))
        }
        Err(e) => Err(SpikeError(format!(
            "the lock file {} could not be removed: {e}",
            lock.display()
        ))),
    }
}

/// Identity of an exclusively created regular-file lock. The open file is kept
/// alive by the lock guard so its inode cannot be reused while the identity is
/// checked.
#[derive(Clone, Copy)]
struct LockIdentity {
    dev: u64,
    ino: u64,
    file_type: std::fs::FileType,
}

impl LockIdentity {
    fn capture(file: &File) -> Result<Self> {
        let metadata = file.metadata()?;
        Ok(LockIdentity {
            dev: metadata.dev(),
            ino: metadata.ino(),
            file_type: metadata.file_type(),
        })
    }

    /// Returns false when the path is gone. A replacement is an error, never
    /// something the caller may rename over or unlink.
    fn check(&self, path: &Path, description: &str) -> Result<bool> {
        match std::fs::symlink_metadata(path) {
            Ok(current)
                if self.file_type.is_file()
                    && current.file_type().is_file()
                    && current.dev() == self.dev
                    && current.ino() == self.ino
                    && current.file_type() == self.file_type =>
            {
                Ok(true)
            }
            Ok(_) => Err(spike_common::control::infrastructure_error(format!(
                "the {description} lock {} changed ownership; the replacement was preserved",
                path.display()
            ))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(SpikeError(format!(
                "the {description} lock {} could not be checked: {e}",
                path.display()
            ))),
        }
    }

    fn verify(&self, path: &Path, description: &str) -> Result<()> {
        if self.check(path, description)? {
            Ok(())
        } else {
            Err(spike_common::control::infrastructure_error(format!(
                "the {description} lock {} disappeared; the ref was preserved",
                path.display()
            )))
        }
    }

    fn verify_after_operation(&self, path: &Path, description: &str) -> Result<()> {
        if self.check(path, description)? {
            Ok(())
        } else {
            Err(spike_common::control::infrastructure_error(format!(
                "the {description} lock {} disappeared after the ref operation; tampering was detected",
                path.display()
            )))
        }
    }

    /// Releases an armed lock: removes the path only while it is still the
    /// file this process created. A replacement is preserved and reported; a
    /// lock that disappeared while armed is observed tampering, not a
    /// released lock. A lock consumed by a successful rename is disarmed and
    /// never released here.
    fn release(&self, path: &Path, description: &str) -> Result<()> {
        if self.check(path, description)? {
            drop_lock(path)
        } else {
            Err(spike_common::control::infrastructure_error(format!(
                "the {description} lock {} disappeared while it was armed; tampering was detected",
                path.display()
            )))
        }
    }
}

/// An exclusively created `packed-refs.lock`, held for a complete deletion.
struct PackedRefsLock {
    path: PathBuf,
    _file: File,
    identity: LockIdentity,
}

impl PackedRefsLock {
    fn acquire(repo: &Path) -> Result<Self> {
        let path = repo.join("packed-refs.lock");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| SpikeError(format!("cannot lock packed-refs for deletion: {e}")))?;
        let identity = LockIdentity::capture(&file).map_err(|e| {
            SpikeError(format!(
                "cannot identify the packed-refs lock {}: {e}",
                path.display()
            ))
        })?;
        Ok(PackedRefsLock {
            path,
            _file: file,
            identity,
        })
    }

    fn release(self) -> Result<()> {
        // A path can have been replaced while the operation was in progress.
        // Remove it only if it is still the file this process created.
        self.identity.release(&self.path, "packed-refs")
    }
}

/// Verify both locks while their descriptors are still open.
///
/// Git lock files plus descriptor identity are the cooperation boundary for
/// cooperating Git writers: they honor lock pathnames and do not replace a
/// lock held by another writer. Arbitrary non-cooperating pathname swaps
/// cannot be made atomic by check-then-act alone; a swap can still happen
/// after these checks. Post-operation verification reports observed tampering,
/// but neither closes that race nor rolls back an unlink.
fn verify_deletion_locks(
    lock: &Path,
    lock_identity: &LockIdentity,
    packed_lock: &PackedRefsLock,
) -> Result<()> {
    lock_identity.verify(lock, "loose ref")?;
    packed_lock
        .identity
        .verify(&packed_lock.path, "packed-refs")
}

fn verify_deletion_locks_after_operation(
    lock: &Path,
    lock_identity: &LockIdentity,
    packed_lock: &PackedRefsLock,
) -> Result<()> {
    lock_identity.verify_after_operation(lock, "loose ref")?;
    packed_lock
        .identity
        .verify_after_operation(&packed_lock.path, "packed-refs")
}

#[cfg(test)]
thread_local! {
    static AFTER_PACKED_REFS_LOCK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static BEFORE_LOOSE_REF_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static BEFORE_LOOSE_REF_CLEANUP: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static BEFORE_LOOSE_REF_UNLINK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn after_packed_refs_lock() {
    AFTER_PACKED_REFS_LOCK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
}

#[cfg(test)]
fn before_loose_ref_rename() {
    BEFORE_LOOSE_REF_RENAME.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
}

#[cfg(test)]
fn before_loose_ref_cleanup() {
    BEFORE_LOOSE_REF_CLEANUP.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
}

#[cfg(test)]
fn before_loose_ref_unlink() {
    BEFORE_LOOSE_REF_UNLINK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
}

/// Moves or deletes a ref only from an expected commit.
///
/// `puregit` 0.0.2 has no conditional ref update. `RefStore::update` creates
/// `<ref>.lock`, writes and renames, without a comparison. This is Git's own
/// lock file protocol, done by the adapter: the lock file is created
/// exclusively, the ref is read while the lock is held, compared, and only
/// then renamed into place or removed. Deletion also holds packed-refs.lock
/// from before the ref lookup through the packed check, unlink and directory
/// sync. Both lock identities and regular-file types are verified immediately
/// before the loose unlink and again afterward to report observed tampering.
/// Deleting a ref present in packed-refs is unsupported, including when a
/// loose ref shadows the packed value.
fn conditional_ref(
    repo: &Path,
    name: &str,
    new: Option<&Oid>,
    expected: Option<&Oid>,
) -> Result<RefUpdate> {
    if !puregit::refs::is_valid_ref_name(name) {
        return err(format!("invalid ref name {name:?}"));
    }
    let target = repo.join(name);
    let lock = repo.join(format!("{name}.lock"));
    std::fs::create_dir_all(target.parent().unwrap_or(repo))?;
    let mut lock_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|e| SpikeError(format!("cannot lock ref {name:?}: {e}")))?;
    let lock_identity = LockIdentity::capture(&lock_file).map_err(|e| {
        SpikeError(format!(
            "cannot identify the lock for ref {name:?} at {}: {e}",
            lock.display()
        ))
    })?;
    let mut cleanup_armed = true;
    let outcome = (|| {
        // A deletion must not even look up the ref before excluding
        // `git pack-refs`: lookup itself can read packed-refs.
        let packed_lock = if new.is_none() {
            let lock = PackedRefsLock::acquire(repo)?;
            #[cfg(test)]
            after_packed_refs_lock();
            Some(lock)
        } else {
            None
        };
        let outcome = conditional_ref_locked(
            repo,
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
        // This is after the packed check, loose unlink and parent directory
        // sync in conditional_ref_locked. Acquisition failure never constructs
        // a guard, so another writer's lock is never cleaned up here.
        if let Some(lock) = packed_lock {
            lock.release()?;
        }
        outcome
    })();
    finish_conditional_ref(&lock, &lock_identity, cleanup_armed, outcome)
}

fn finish_conditional_ref(
    lock: &Path,
    identity: &LockIdentity,
    cleanup_armed: bool,
    outcome: Result<RefUpdate>,
) -> Result<RefUpdate> {
    if cleanup_armed {
        #[cfg(test)]
        before_loose_ref_cleanup();
        identity.release(lock, "loose ref")?;
    }
    outcome
}

fn conditional_ref_locked(
    repo: &Path,
    name: &str,
    target: &Path,
    lock: &Path,
    lock_file: &mut File,
    lock_identity: &LockIdentity,
    packed_lock: Option<&PackedRefsLock>,
    new: Option<&Oid>,
    expected: Option<&Oid>,
    cleanup_armed: &mut bool,
) -> Result<RefUpdate> {
    let store = open_repo(repo)?;
    let actual = match store.refs().lookup(name) {
        Ok(Reference::Direct(id)) => Some(id),
        Ok(Reference::Symbolic(other)) => {
            return err(format!("ref {name:?} is symbolic and points to {other:?}"))
        }
        Err(GitError::NotFound(_)) => None,
        Err(e) => return Err(SpikeError(e.to_string())),
    };
    let matches = match expected {
        Some(expected) => actual.as_ref() == Some(&git_oid(expected)?),
        None => actual.is_none(),
    };
    if !matches {
        return Ok(RefUpdate::NotAtExpected);
    }
    match new {
        Some(new) => {
            let id = git_oid(new)?;
            let mut contents = id.to_hex().into_bytes();
            contents.push(b'\n');
            lock_file.write_all(&contents)?;
            lock_file.sync_all()?;
            #[cfg(test)]
            before_loose_ref_rename();
            lock_identity.verify(lock, "loose ref")?;
            std::fs::rename(lock, target)?;
            // The rename consumed our lock. Never unlink a new lock another
            // writer may have created at the same path before directory sync.
            *cleanup_armed = false;
            sync_parent(target)?;
        }
        None => {
            if store
                .refs()
                .packed()
                .spike()?
                .iter()
                .any(|entry| entry.name == name)
            {
                return err(format!(
                    "deleting ref {name:?} present in packed-refs is unsupported; the ref was preserved"
                ));
            }
            let packed_lock = packed_lock.ok_or_else(|| {
                SpikeError("deletion has no packed-refs lock guard; the ref was preserved".into())
            })?;
            // These checks must remain immediately before the destructive
            // unlink; release-time checks alone are too late to preserve it.
            verify_deletion_locks(lock, lock_identity, packed_lock)?;
            #[cfg(test)]
            before_loose_ref_unlink();
            match std::fs::remove_file(target) {
                Ok(()) => sync_parent(target)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // The ref was verified present and both deletion locks
                    // were verified immediately before this unlink. Under the
                    // cooperating-writer boundary nobody else may remove it
                    // while the locks are held, so its disappearance is
                    // observed tampering, not a completed deletion.
                    return Err(spike_common::control::infrastructure_error(format!(
                        "the ref {} disappeared after it was verified present; tampering was detected",
                        target.display()
                    )));
                }
                Err(e) => return Err(SpikeError(e.to_string())),
            }
            // Report tampering visible after the operation. Cleanup still
            // checks identity before removing either lock, preserving a
            // replacement rather than deleting it by pathname alone.
            verify_deletion_locks_after_operation(lock, lock_identity, packed_lock)?;
        }
    }
    Ok(RefUpdate::Done)
}

/// Splits `section[.subsection].name`. The first part is the section, the last
/// the name, and everything between the subsection.
fn split_key(key: &str) -> Result<(&str, Option<&str>, &str)> {
    let (first, rest) = key
        .split_once('.')
        .ok_or_else(|| SpikeError(format!("invalid config key {key:?}")))?;
    let (middle, name) = match rest.rsplit_once('.') {
        Some((middle, name)) => (Some(middle), name),
        None => (None, rest),
    };
    if first.is_empty() || name.is_empty() {
        return err(format!("invalid config key {key:?}"));
    }
    // With three or more parts, everything between the first and the last
    // part is the subsection. It may contain dots.
    Ok((first, middle, name))
}

/// Removes one variable from config text. `puregit::Config` has no removal.
fn remove_from_config(text: &str, section: &str, subsection: Option<&str>, name: &str) -> String {
    let mut out = String::new();
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            let header = parse_header(line);
            in_section = header.as_ref().is_some_and(|(s, sub)| {
                s.eq_ignore_ascii_case(section) && sub.as_deref() == subsection
            });
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_section {
            let is_target = trimmed
                .split_once('=')
                .is_some_and(|(left, _)| left.trim().eq_ignore_ascii_case(name))
                || (trimmed.eq_ignore_ascii_case(name) && !trimmed.contains('='));
            if is_target {
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// `[section]` or `[section "subsection"]` of one header line.
fn parse_header(line: &str) -> Option<(String, Option<String>)> {
    let inner = line
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim();
    let (section, subsection) = match inner.split_once(' ') {
        Some((section, rest)) => {
            let rest = rest.trim();
            let quoted = rest.strip_prefix('"').and_then(|r| r.strip_suffix('"'));
            (
                section,
                quoted.map(|s| s.replace("\\\"", "\"").replace("\\\\", "\\")),
            )
        }
        None => (inner, None),
    };
    Some((section.to_ascii_lowercase(), subsection))
}

// ---------- SSH ----------

fn ssh_setup<T>(result: Result<T>) -> Result<T> {
    result.map_err(spike_common::control::infrastructure_error)
}

/// Validates the home directory the runner made for the spike. Both checks use
/// symlink_metadata so neither a HOME symlink nor a marker symlink is followed.
fn validate_spike_home(home: &Path) -> Result<()> {
    ssh_setup((|| {
        if !std::fs::symlink_metadata(home)?.file_type().is_dir() {
            return err(format!("HOME {} is not a real directory", home.display()));
        }
        let marker = home.join(".spike-home");
        match std::fs::symlink_metadata(&marker) {
            Ok(metadata) if metadata.file_type().is_file() => Ok(()),
            Ok(_) => err("the spike home marker is not a regular file".to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => err(format!(
                "the runner did not set a home directory for this process: {} is missing",
                marker.display()
            )),
            Err(e) => Err(e.into()),
        }
    })())
}

fn spike_home_from(home: Option<std::ffi::OsString>) -> Result<PathBuf> {
    let home = home.map(PathBuf::from).ok_or_else(|| {
        spike_common::control::infrastructure_error("SSH setup: the process has no HOME")
    })?;
    validate_spike_home(&home)?;
    Ok(home)
}

/// The home directory the runner made for the spike. It is recognized by its
/// marker file. Without the marker, nothing is written into a home directory.
fn spike_home() -> Result<PathBuf> {
    spike_home_from(std::env::var_os("HOME"))
}

fn decode_public_key(public_key: &str) -> Result<(String, Vec<u8>)> {
    let mut parts = public_key.split_whitespace();
    let kind = parts
        .next()
        .ok_or_else(|| SpikeError("the host key is not a public key line".into()))?;
    let encoded = parts
        .next()
        .ok_or_else(|| SpikeError("the host key is not a public key line".into()))?;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim_end_matches('='))
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded))
        .map_err(|e| SpikeError(format!("invalid public key base64: {e}")))?;
    Ok((kind.to_string(), blob))
}

fn require_real_directory(path: &Path, description: &str) -> Result<()> {
    if std::fs::symlink_metadata(path)?.file_type().is_dir() {
        Ok(())
    } else {
        err(format!(
            "refusing {description} {}: not a real directory",
            path.display()
        ))
    }
}

fn prepare_ssh_directory(home: &Path) -> Result<PathBuf> {
    let path = home.join(".ssh");
    match std::fs::symlink_metadata(&path) {
        Ok(_) => require_real_directory(&path, "the SSH directory")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Unlike create_dir_all, this never follows a preexisting .ssh
            // symlink and fails rather than accepting a racing creator.
            std::fs::create_dir(&path)?;
        }
        Err(e) => return Err(e.into()),
    }
    Ok(path)
}

fn check_known_hosts_path(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => err(format!(
            "refusing known_hosts {}: not a regular file",
            path.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Puts the pinned host key of the endpoint into the file `puregit` reads,
/// `$HOME/.ssh/known_hosts`. Without a pinned key the endpoint has no entry
/// there, and the library refuses the host.
fn pin_host_key(home: &Path, ssh: &Ssh) -> Result<()> {
    validate_spike_home(home)?;
    let ssh_dir = prepare_ssh_directory(home)?;
    let path = ssh_dir.join("known_hosts");
    check_known_hosts_path(&path)?;
    let mut store = puressh::known_hosts::KnownHosts::load(&path)
        .map_err(|e| SpikeError(format!("read {}: {e}", path.display())))?;
    store.remove_exact(&ssh.endpoint.host, ssh.endpoint.port);
    if let Some(pinned) = ssh.pinned_host_key {
        let (kind, blob) = decode_public_key(pinned)?;
        store.add(&ssh.endpoint.host, ssh.endpoint.port, &kind, &blob, false);
    }
    // Recheck both path components before the write. KnownHosts::save
    // exclusively creates a temporary file and renames it over path; it never
    // writes through a known_hosts symlink.
    validate_spike_home(home)?;
    require_real_directory(&ssh_dir, "the SSH directory")?;
    check_known_hosts_path(&path)?;
    store
        .save(&path)
        .map_err(|e| SpikeError(format!("write {}: {e}", path.display())))
}

/// The user key as a file, because `SshTransport::with_key` takes a path.
/// `NamedTempFile` creates a random path exclusively and removes only that
/// owned path when dropped.
struct KeyFile {
    file: tempfile::NamedTempFile,
}

impl KeyFile {
    fn write(home: &Path, ssh: &Ssh) -> Result<Self> {
        let mut file = tempfile::Builder::new()
            .prefix(".spike-key-")
            .permissions(std::fs::Permissions::from_mode(0o600))
            .tempfile_in(home)
            .map_err(|e| {
                spike_common::control::infrastructure_error(format!(
                    "SSH setup: cannot create a temporary key in {}: {e}",
                    home.display()
                ))
            })?;
        file.write_all(ssh.user_private_key).map_err(|e| {
            spike_common::control::infrastructure_error(format!(
                "SSH setup: cannot write temporary key {}: {e}",
                file.path().display()
            ))
        })?;
        Ok(KeyFile { file })
    }

    fn path(&self) -> &Path {
        self.file.path()
    }
}

fn with_ssh<R>(ssh: &Ssh, operation: impl FnOnce(&mut SshTransport) -> Result<R>) -> Result<R> {
    let home = ssh_setup(spike_home())?;
    with_ssh_at(&home, ssh, operation)
}

fn with_ssh_at<R>(
    home: &Path,
    ssh: &Ssh,
    operation: impl FnOnce(&mut SshTransport) -> Result<R>,
) -> Result<R> {
    ssh_setup(pin_host_key(home, ssh))?;
    let key = ssh_setup(KeyFile::write(home, ssh))?;
    // `SshTransport::new` is used, not `from_url`: `from_url` also reads
    // `~/.ssh/config` of the home directory.
    let mut transport = SshTransport::new(
        &ssh.endpoint.user,
        &ssh.endpoint.host,
        ssh.endpoint.port,
        &ssh.endpoint.repo_path,
        HashAlgo::Sha1,
    )
    .with_key(key.path().to_path_buf(), None);
    let result = operation(&mut transport);
    drop(transport);
    result.map_err(|e| {
        if spike_common::control::is_infrastructure(&e) {
            return e;
        }
        let text = e.to_string();
        let lower = text.to_lowercase();
        if text.contains("ssh: HostKeyRejected") {
            SpikeError(format!("HostKeyChanged: {text}"))
        } else if lower.contains("auth") || lower.contains("permission denied") {
            SpikeError(format!("Auth: {text}"))
        } else {
            e
        }
    })
}

/// An SSH failure is one `Error::Io` whose text starts with `ssh: `. The
/// library gives no code for a refused authentication.
fn ssh_failure(e: GitError) -> PushOutcome {
    let text = e.to_string();
    let lower = text.to_lowercase();
    if text.contains("ssh: HostKeyRejected") {
        PushOutcome::HostKeyChanged
    } else if lower.contains("auth") || lower.contains("permission denied") {
        PushOutcome::Auth
    } else {
        PushOutcome::Network
    }
}

fn push_failure(e: SpikeError) -> Result<PushOutcome> {
    if spike_common::control::is_infrastructure(&e) {
        return Err(e);
    }
    let text = e.to_string();
    Ok(if text.contains("ssh: ") {
        ssh_failure(GitError::Io(text))
    } else {
        PushOutcome::Network
    })
}

/// Reads the destination of a push from an advertisement.
fn advertised(advert: &puregit::protocol::RefAdvertisement, destination: &str) -> Option<ObjectId> {
    advert
        .refs
        .iter()
        .find(|r| r.name == destination)
        .map(|r| r.id)
        .filter(|id| !id.is_zero())
}

enum SendUpdateError {
    BeforeSend(GitError),
    AfterSend(GitError),
}

/// Parses exactly the report-status-v1 evidence needed for one requested update.
fn parse_report_status_v1(
    packets: &[pktline::Packet],
    destination: &str,
) -> GitResult<ReportStatus> {
    use puregit::protocol::RefStatus;

    if !matches!(packets.last(), Some(pktline::Packet::Flush)) {
        return Err(GitError::Protocol(
            "report-status: missing final flush".into(),
        ));
    }
    let mut unpack = None;
    let mut ref_result = None;
    for packet in &packets[..packets.len() - 1] {
        let pktline::Packet::Data(data) = packet else {
            return Err(GitError::Protocol(
                "report-status: unexpected control packet".into(),
            ));
        };
        let line = data.strip_suffix(b"\n").unwrap_or(data);
        let text = std::str::from_utf8(line)
            .map_err(|_| GitError::Protocol("report-status: non-utf8".into()))?;
        if text.bytes().any(|b| b == b'\n' || b == b'\r') {
            return Err(GitError::Protocol(
                "report-status: multiple lines in one packet".into(),
            ));
        }
        if let Some(rest) = text.strip_prefix("unpack ") {
            if unpack.is_some() {
                return Err(GitError::Protocol(
                    "report-status: duplicate unpack status".into(),
                ));
            }
            if ref_result.is_some() {
                return Err(GitError::Protocol(
                    "report-status: unpack status after ref status".into(),
                ));
            }
            if rest.is_empty() {
                return Err(GitError::Protocol(
                    "report-status: empty unpack status".into(),
                ));
            }
            unpack = Some(if rest == "ok" {
                Ok(())
            } else {
                Err(rest.to_string())
            });
        } else if let Some(name) = text.strip_prefix("ok ") {
            if name != destination {
                return Err(GitError::Protocol(format!(
                    "report-status: unexpected ref status for {name:?}"
                )));
            }
            if ref_result.is_some() {
                return Err(GitError::Protocol(
                    "report-status: duplicate or contradictory ref status".into(),
                ));
            }
            ref_result = Some(Ok(()));
        } else if let Some(rest) = text.strip_prefix("ng ") {
            let (name, reason) = rest
                .split_once(' ')
                .ok_or_else(|| GitError::Protocol("report-status: malformed ng status".into()))?;
            if name != destination {
                return Err(GitError::Protocol(format!(
                    "report-status: unexpected ref status for {name:?}"
                )));
            }
            if reason.is_empty() {
                return Err(GitError::Protocol("report-status: empty ng reason".into()));
            }
            if ref_result.is_some() {
                return Err(GitError::Protocol(
                    "report-status: duplicate or contradictory ref status".into(),
                ));
            }
            ref_result = Some(Err(reason.to_string()));
        } else {
            return Err(GitError::Protocol(format!(
                "report-status: unknown status line {text:?}"
            )));
        }
    }
    let unpack =
        unpack.ok_or_else(|| GitError::Protocol("report-status: missing unpack status".into()))?;
    let ref_result = ref_result.ok_or_else(|| {
        GitError::Protocol(format!("report-status: missing status for {destination:?}"))
    })?;
    if unpack.is_err() && ref_result.is_ok() {
        return Err(GitError::Protocol(
            "report-status: failed unpack contradicts ok ref status".into(),
        ));
    }
    Ok(ReportStatus {
        unpack,
        refs: vec![RefStatus::new(destination.into(), ref_result)],
    })
}

/// Sends one update on the connection whose advertisement was already read.
///
/// `client::push` reads the advertisement itself and uses the advertised tip
/// as the old value of the update, whatever the caller expected. The pieces it
/// is made of are public, so the update is built here on the connection whose
/// advertisement was compared with `expected`.
fn send_update(
    repo: &Repository,
    transport: &mut dyn Transport,
    advert: &puregit::protocol::RefAdvertisement,
    new: ObjectId,
    destination: &str,
) -> std::result::Result<ReportStatus, SendUpdateError> {
    let old = advert
        .refs
        .iter()
        .find(|r| r.name == destination)
        .map(|r| r.id)
        .unwrap_or_else(|| ObjectId::zero(repo.algo()));
    if !advert.capabilities.has("report-status") {
        return Err(SendUpdateError::BeforeSend(GitError::Protocol(
            "server did not advertise report-status".into(),
        )));
    }
    let bytes = (|| -> GitResult<Vec<u8>> {
        let remote_haves: Vec<ObjectId> = advert
            .refs
            .iter()
            .filter(|r| !r.id.is_zero())
            .map(|r| r.id)
            .collect();
        let to_send = puregit::walk::objects_to_send(repo.objects(), &[new], &remote_haves)?;
        let mut writer = PackWriter::new(repo.algo());
        for id in &to_send {
            let (ty, payload) = repo.objects().read(id)?;
            writer.add(ty, &payload);
        }
        let pack = writer.finish()?;
        let mut request = PushRequest {
            commands: alloc_vec(RefUpdateCommand {
                old,
                new,
                name: destination.into(),
            }),
            ..Default::default()
        };
        request.capabilities = advert
            .capabilities
            .negotiate_flags(&["report-status", "ofs-delta"]);
        request
            .capabilities
            .add_value("object-format", repo.algo().name());
        let mut bytes = request.encode()?;
        bytes.extend_from_slice(&pack.pack);
        Ok(bytes)
    })()
    .map_err(SendUpdateError::BeforeSend)?;

    let response = transport
        .exchange(Service::ReceivePack, &bytes)
        .map_err(SendUpdateError::AfterSend)?;
    let packets = pktline::decode_all_bounded(&response, pktline::MAX_PACKETS)
        .map_err(SendUpdateError::AfterSend)?;
    parse_report_status_v1(&packets, destination).map_err(SendUpdateError::AfterSend)
}

fn alloc_vec<T>(item: T) -> Vec<T> {
    vec![item]
}

/// The refs of an advertisement. A zero ID is a branch without a commit.
fn advertise(advert: &puregit::protocol::RefAdvertisement) -> Vec<(String, Option<Oid>)> {
    advert
        .refs
        .iter()
        .map(|r| {
            (
                r.name.clone(),
                if r.id.is_zero() {
                    None
                } else {
                    Some(r.id.to_hex())
                },
            )
        })
        .collect()
}

fn https_failure(e: GitError) -> HttpsError {
    let message = e.to_string();
    // This validation runs before puregit constructs or sends a request. Other
    // protocol and rsurl errors remain candidate outcomes: puregit collapses
    // request construction and the live exchange into coarse error variants,
    // so only this explicit pre-request validation is unambiguous setup.
    if matches!(&e, GitError::Protocol(detail) if detail.starts_with("http url: ")) {
        return HttpsError::Infrastructure(message);
    }
    // puregit maps rsurl failures to Error::Io, whose text contains rsurl's
    // `tls: {error:?}`. Match a complete error variant, not arbitrary text.
    let certificate = matches!(&e, GitError::Io(_))
        && message.split("tls: ").skip(1).any(|rest| {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            matches!(
                &rest[..end],
                "UnknownIssuer"
                    | "BadCertificate"
                    | "CertificateExpired"
                    | "CertificateRevoked"
                    | "CertificateRejected"
                    | "OcspResponseInvalid"
            )
        });
    if certificate {
        HttpsError::Certificate(message)
    } else {
        HttpsError::Other(message)
    }
}

/// What became of one push, before the tip is read again.
enum Sent {
    /// Nothing was sent: the advertised tip was not the expected one.
    NotSent,
    Confirmed,
    Uncertain(String),
    Refused(String),
    /// Nothing was sent: building or starting the update failed.
    Failed(PushOutcome),
}

impl spike_common::Backend for Backend {
    fn name(&self) -> &'static str {
        "puregit"
    }

    fn init_bare(&self, repo: &Path) -> Result<()> {
        std::fs::create_dir_all(repo)?;
        let fs = StdFs::new(repo);
        fs.create_dir_all("objects/pack").spike()?;
        fs.create_dir_all("objects/info").spike()?;
        fs.create_dir_all("refs/heads").spike()?;
        fs.create_dir_all("refs/tags").spike()?;
        let mut config = puregit::config::Config::new();
        config.set("core", None, "repositoryformatversion", "0");
        config.set("core", None, "bare", "true");
        fs.write("config", config.serialize().as_bytes()).spike()?;
        fs.write("HEAD", b"ref: refs/heads/main\n").spike()?;
        Ok(())
    }

    fn commit(
        &self,
        repo: &Path,
        parents: &[&Oid],
        remove: &[&str],
        files: &BTreeMap<String, Vec<u8>>,
        message: &str,
    ) -> Result<Oid> {
        let repo = open_repo(repo)?;
        let mut parent_ids = Vec::new();
        for hex in parents {
            parent_ids.push(git_oid(hex)?);
        }
        for path in remove {
            path_components(path)?;
        }
        let mut entries = match parent_ids.first() {
            Some(first) => tree_entries(&repo, &commit_of(&repo, first)?)?,
            None => Vec::new(),
        };
        for path in remove {
            entries.retain(|(entry, _, _)| entry != path.as_bytes());
        }
        for (path, contents) in files {
            path_components(path)?;
            let blob = repo.write_object(ObjectType::Blob, contents).spike()?;
            entries.retain(|(entry, _, _)| entry != path.as_bytes());
            entries.push((path.as_bytes().to_vec(), FileMode::Regular, blob));
        }
        let tree = write_tree_from_entries(repo.objects(), entries).spike()?;
        let signature = fixed_signature();
        let commit = Commit {
            tree,
            parents: parent_ids,
            author: signature.clone(),
            committer: signature,
            extra_headers: Vec::new(),
            message: format!("{message}\n").into_bytes(),
        };
        let id = repo
            .write_object(ObjectType::Commit, &commit.serialize())
            .spike()?;
        Ok(id.to_hex())
    }

    fn read_ref(&self, repo: &Path, name: &str) -> Result<Option<Oid>> {
        let repo = open_repo(repo)?;
        match repo.refs().lookup(name) {
            Ok(Reference::Direct(id)) => Ok(Some(id.to_hex())),
            Ok(Reference::Symbolic(target)) => {
                err(format!("ref {name:?} is symbolic and points to {target:?}"))
            }
            Err(GitError::NotFound(_)) => Ok(None),
            Err(e) => Err(SpikeError(e.to_string())),
        }
    }

    fn set_ref(
        &self,
        repo: &Path,
        name: &str,
        new: &Oid,
        expected: Option<&Oid>,
    ) -> Result<RefUpdate> {
        conditional_ref(repo, name, Some(new), expected)
    }

    fn delete_ref(&self, repo: &Path, name: &str, expected: &Oid) -> Result<RefUpdate> {
        conditional_ref(repo, name, None, Some(expected))
    }

    fn set_config(&self, repo: &Path, key: &str, value: Option<&str>) -> Result<()> {
        let repo_path = repo;
        let _repo = open_repo(repo_path)?;
        let path = repo_path.join("config");
        let text = std::fs::read_to_string(&path)?;
        let (section, subsection, name) = split_key(key)?;
        let new_text = match value {
            Some(value) => {
                let mut config = puregit::config::Config::parse(&text).spike()?;
                config.set(section, subsection, name, value);
                config.serialize()
            }
            None => remove_from_config(&text, section, subsection, name),
        };
        std::fs::write(&path, new_text.as_bytes())?;
        Ok(())
    }

    fn sync(&self, repo: &Path, _step: SyncStep) -> Result<SyncMechanism> {
        sync_entry(repo)?;
        Ok(SyncMechanism::AdapterSync)
    }

    fn observe(&self, ssh: &Ssh) -> Result<Vec<(String, Option<Oid>)>> {
        with_ssh(ssh, |transport| {
            let advert = transport.discover(Service::UploadPack).spike()?;
            Ok(advert
                .refs
                .iter()
                .map(|r| {
                    (
                        r.name.clone(),
                        if r.id.is_zero() {
                            None
                        } else {
                            Some(r.id.to_hex())
                        },
                    )
                })
                .collect())
        })
    }

    fn fetch_counts(
        &self,
        repo: &Path,
        ssh: &Ssh,
        branch: &str,
        baseline: Option<&Oid>,
    ) -> Result<FetchCounts> {
        let mut repo = open_repo(repo)?;
        let destination = format!("refs/heads/{branch}");
        let outcome = with_ssh(ssh, |transport| client::fetch(&mut repo, transport).spike())?;
        let Some(tip) = outcome
            .refs
            .iter()
            .find(|r| r.name == destination)
            .map(|r| r.id)
            .filter(|id| !id.is_zero())
        else {
            return Ok(FetchCounts {
                tip: None,
                new_commits: 0,
                new_events: 0,
            });
        };
        let baseline_id = baseline.map(|hex| git_oid(hex)).transpose()?;
        let tip_commits = commit_ids(&repo, &[tip])?;
        let new_commits = match baseline_id {
            Some(baseline) => {
                let old = commit_ids(&repo, &[baseline])?;
                tip_commits.difference(&old).count() as u64
            }
            None => tip_commits.len() as u64,
        };
        let new_events_map = events_at(&repo, &tip)?;
        let old_events_map = match baseline_id {
            Some(baseline) => events_at(&repo, &baseline)?,
            None => BTreeMap::new(),
        };
        let paths: BTreeSet<&String> = new_events_map.keys().chain(old_events_map.keys()).collect();
        let new_events = paths
            .into_iter()
            .filter(|path| new_events_map.get(*path) != old_events_map.get(*path))
            .count() as u64;
        Ok(FetchCounts {
            tip: Some(tip.to_hex()),
            new_commits,
            new_events,
        })
    }

    fn push(
        &self,
        repo: &Path,
        ssh: &Ssh,
        oid: &Oid,
        branch: &str,
        expected: Option<&Oid>,
    ) -> Result<PushOutcome> {
        let repo = open_repo(repo)?;
        let new = git_oid(oid)?;
        commit_of(&repo, &new)?;
        let expected_id = expected.map(|hex| git_oid(hex)).transpose()?;
        let destination = format!("refs/heads/{branch}");
        let sent = with_ssh(ssh, |transport| {
            let advert = transport.discover(Service::ReceivePack).spike()?;
            let actual = advertised(&advert, &destination);
            let at_expected = match expected_id {
                Some(expected) => actual == Some(expected),
                None => actual.is_none(),
            };
            if !at_expected {
                return Ok(Sent::NotSent);
            }
            // The pushed tip must descend from the remote tip. A server refuses
            // an update with a wrong old value, but it applies one that is not
            // a fast-forward unless the repository is set to deny it. The
            // library's client::push makes no such check, so it is made here.
            if let Some(old) = actual {
                let descends = puregit::walk::is_ancestor(repo.objects(), &old, &new).spike()?;
                if !descends {
                    return Ok(Sent::Refused(
                        "the pushed tip does not descend from the remote tip".into(),
                    ));
                }
            }
            let status = match send_update(&repo, transport, &advert, new, &destination) {
                Ok(status) => status,
                Err(SendUpdateError::BeforeSend(e)) => {
                    return Ok(Sent::Failed(ssh_failure(e)));
                }
                Err(SendUpdateError::AfterSend(e)) => {
                    return Ok(Sent::Uncertain(format!(
                        "the update was sent but its outcome is unknown: {e}"
                    )));
                }
            };
            let result = match status.refs.as_slice() {
                [r] if r.name == destination => r.result.clone(),
                _ => {
                    return Ok(Sent::Uncertain(
                        "the server sent no unique status for the requested branch".into(),
                    ));
                }
            };
            Ok(match (status.unpack, result) {
                (Ok(()), Ok(())) => Sent::Confirmed,
                (Err(message), Ok(())) => Sent::Uncertain(format!(
                    "the server reported a failed unpack but an ok ref status: {message}"
                )),
                (_, Err(message)) => Sent::Refused(message),
            })
        });
        // An error here came from setup, the connection or its advertisement,
        // or another step before the update was sent. Post-send errors are
        // converted to Sent::Uncertain above.
        let sent = match sent {
            Ok(sent) => sent,
            Err(e) => return push_failure(e),
        };
        match sent {
            Sent::NotSent => Ok(PushOutcome::Moved),
            Sent::Confirmed => Ok(PushOutcome::Confirmed),
            Sent::Uncertain(message) => Ok(PushOutcome::Uncertain(message)),
            Sent::Failed(outcome) => Ok(outcome),
            Sent::Refused(message) => {
                // The tip is read again on a new connection. A moved tip is
                // told from a rejection by that tip, not by the server's text.
                let after = self
                    .observe(ssh)?
                    .into_iter()
                    .find(|(name, _)| name.as_str() == destination)
                    .and_then(|(_, id)| id)
                    .as_deref()
                    .map(git_oid)
                    .transpose()?;
                let still_at_expected = match expected_id {
                    Some(expected) => after == Some(expected),
                    None => after.is_none(),
                };
                if still_at_expected {
                    Ok(PushOutcome::Rejected(message))
                } else {
                    Ok(PushOutcome::Moved)
                }
            }
        }
    }

    fn https_observe(
        &self,
        url: &str,
        user: Option<&str>,
        token: Option<&str>,
    ) -> std::result::Result<Vec<(String, Option<Oid>)>, spike_common::HttpsError> {
        let mut transport = puregit::transport::http::HttpTransport::new(url, HashAlgo::Sha1);
        if let (Some(user), Some(token)) = (user, token) {
            transport = transport.with_basic_auth(user, token);
        }
        let advert = transport
            .discover(Service::UploadPack)
            .map_err(https_failure)?;
        Ok(advertise(&advert))
    }

    fn key_path(&self) -> &'static str {
        "SshTransport::with_key accepts a file path only. The backend writes the supplied OpenSSH private-key bytes to a randomly named, exclusively created 0600 temporary file in the spike's home directory and removes that owned file after the connection; SshTransport::load_private_key then calls PrivateKey::parse_openssh_pem on the file's text. A path in memory does not exist in puregit 0.0.2."
    }

    fn key_from_memory(&self) -> bool {
        false
    }

    fn config_isolation(&self) -> &'static str {
        "SshTransport::new receives host, port, user and path directly; the library applies no URL rewrite and reads no Git configuration for the transport. The library's only configuration inputs are $HOME/.ssh/known_hosts, which this backend writes with the pinned key, and $HOME/.ssh/config, which SshTransport::from_url would read and which is therefore not used. Whether a rewrite is honored is shown by the run."
    }

    fn conditional_update_api(&self) -> &'static str {
        "No primitive of the library. puregit 0.0.2 RefStore::update locks, writes and renames without a comparison. The adapter implements Git's lock-file protocol itself: it creates <ref>.lock exclusively, reads the ref while the lock is held, compares it with expected, and only then renames the lock into place or removes the ref. Loose lock identity is verified immediately before rename, and both loose and packed cleanup verify device, inode and regular-file type before unlinking. Cleanup is disarmed immediately after a successful rename so it cannot remove another writer's new lock. Deletion additionally creates packed-refs.lock exclusively before lookup and holds it through the packed check, loose unlink and directory sync; both lock identities and regular-file types are verified immediately before and after the loose unlink, contention fails closed, and release removes the path only while its identity matches the file created here. These checks protect the Git lock-file cooperation boundary, but check-then-act cannot make arbitrary non-cooperating pathname swaps atomic; post-operation checks report observed tampering rather than claiming to close that race. Deleting a ref present in packed-refs returns an unsupported error and preserves both packed and loose state, even when the loose ref shadows the packed value."
    }

    fn conditional_update_in_library(&self) -> bool {
        false
    }

    fn push_classification(&self) -> &'static str {
        "The backend reads the advertisement of the push connection and compares the advertised tip with expected before it sends anything; a difference is Moved. The update, including one whose old and new IDs are equal, is then sent on that same connection with the advertised tip as the old value, and Confirmed requires its validated report-status. A per-ref refusal is classified by reading the tip again on a new connection, not by parsing server text. client::push of the library is not used: it takes the old value from its own advertisement and has no parameter for an expected tip."
    }
}

/// The commits reachable from `tips`, as object IDs.
fn commit_ids(repo: &Repository, tips: &[ObjectId]) -> Result<BTreeSet<ObjectId>> {
    let mut ids = BTreeSet::new();
    for entry in RevWalk::new(repo.objects(), tips) {
        ids.insert(entry.spike()?.0);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use puregit::server::LocalTransport;
    use spike_common::Backend as _;
    use std::path::PathBuf;
    use std::process::Output;

    /// An exclusively allocated test directory, removed when dropped. The
    /// guard owns only the directory tempfile allocated; pre-existing data in
    /// the shared temporary directory is never touched.
    struct TestDir {
        path: PathBuf,
        _guard: tempfile::TempDir,
    }

    impl TestDir {
        fn new() -> Self {
            let guard = tempfile::TempDir::new()
                .expect("could not allocate the test directory exclusively");
            let path = guard.path().to_path_buf();
            Self {
                path,
                _guard: guard,
            }
        }
    }

    fn git(repo: &Path, args: &[&str]) -> Output {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn out(repo: &Path, args: &[&str]) -> String {
        String::from_utf8(git(repo, args).stdout).unwrap()
    }

    fn files(items: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
        items
            .iter()
            .map(|(path, contents)| (path.to_string(), contents.as_bytes().to_vec()))
            .collect()
    }

    fn owned_home(path: &Path) {
        std::fs::create_dir(path).unwrap();
        std::fs::write(path.join(".spike-home"), b"owned by the runner\n").unwrap();
    }

    fn test_ssh(endpoint: &Endpoint) -> Ssh<'_> {
        Ssh {
            endpoint,
            user_private_key: b"private key\n",
            user_public_key: "",
            pinned_host_key: None,
            on_host_key_seen: None,
            on_first_contact: None,
        }
    }

    fn test_endpoint() -> Endpoint {
        Endpoint {
            host: "localhost".into(),
            port: 22,
            user: "spike".into(),
            repo_path: "repository".into(),
        }
    }

    fn report_packets(lines: &[&str]) -> Vec<pktline::Packet> {
        let mut packets: Vec<_> = lines
            .iter()
            .map(|line| pktline::Packet::Data(format!("{line}\n").into_bytes()))
            .collect();
        packets.push(pktline::Packet::Flush);
        packets
    }

    struct MoveOnExchange<'a> {
        remote: &'a Repository,
        move_to: ObjectId,
        destination: &'static str,
        inner: LocalTransport<'a>,
        exchanged: bool,
    }

    impl Transport for MoveOnExchange<'_> {
        fn discover(&mut self, service: Service) -> GitResult<puregit::protocol::RefAdvertisement> {
            self.inner.discover(service)
        }

        fn exchange(&mut self, service: Service, request: &[u8]) -> GitResult<Vec<u8>> {
            self.remote
                .refs()
                .update(self.destination, &Reference::Direct(self.move_to))?;
            self.exchanged = true;
            self.inner.exchange(service, request)
        }
    }

    #[test]
    fn report_status_v1_accepts_one_valid_confirmation() {
        const DESTINATION: &str = "refs/heads/main";
        let status = parse_report_status_v1(
            &report_packets(&["unpack ok", "ok refs/heads/main"]),
            DESTINATION,
        )
        .unwrap();
        assert!(status.unpack.is_ok());
        assert_eq!(status.refs.len(), 1);
        assert_eq!(status.refs[0].name, DESTINATION);
        assert_eq!(status.refs[0].result, Ok(()));

        let refused = parse_report_status_v1(
            &report_packets(&["unpack ok", "ng refs/heads/main non-fast-forward"]),
            DESTINATION,
        )
        .unwrap();
        assert_eq!(refused.refs[0].result, Err("non-fast-forward".to_string()));
    }

    #[test]
    fn report_status_v1_rejects_missing_evidence() {
        const DESTINATION: &str = "refs/heads/main";
        assert!(parse_report_status_v1(&report_packets(&["unpack ok"]), DESTINATION).is_err());
        assert!(
            parse_report_status_v1(&report_packets(&["ok refs/heads/main"]), DESTINATION).is_err()
        );
        assert!(parse_report_status_v1(&[], DESTINATION).is_err());
    }

    #[test]
    fn report_status_v1_rejects_duplicate_evidence() {
        const DESTINATION: &str = "refs/heads/main";
        assert!(parse_report_status_v1(
            &report_packets(&["unpack ok", "unpack ok", "ok refs/heads/main"]),
            DESTINATION
        )
        .is_err());
        assert!(parse_report_status_v1(
            &report_packets(&["unpack ok", "ok refs/heads/main", "ok refs/heads/main"]),
            DESTINATION
        )
        .is_err());
    }

    #[test]
    fn report_status_v1_rejects_contradictory_evidence() {
        const DESTINATION: &str = "refs/heads/main";
        assert!(parse_report_status_v1(
            &report_packets(&[
                "unpack ok",
                "ok refs/heads/main",
                "ng refs/heads/main rejected"
            ]),
            DESTINATION
        )
        .is_err());
        assert!(parse_report_status_v1(
            &report_packets(&["unpack failed", "ok refs/heads/main"]),
            DESTINATION
        )
        .is_err());
    }

    #[test]
    fn report_status_v1_rejects_unknown_evidence() {
        const DESTINATION: &str = "refs/heads/main";
        assert!(parse_report_status_v1(
            &report_packets(&["unpack ok", "ok refs/heads/main", "option old-oid abc"]),
            DESTINATION
        )
        .is_err());
        assert!(parse_report_status_v1(
            &report_packets(&["unpack ok", "ok refs/heads/other"]),
            DESTINATION
        )
        .is_err());
        assert!(parse_report_status_v1(
            &report_packets(&["ok refs/heads/main", "unpack ok"]),
            DESTINATION
        )
        .is_err());
    }

    #[test]
    fn same_tip_update_is_sent_and_an_armed_move_is_not_confirmed() {
        const DESTINATION: &str = "refs/heads/main";
        let temp = TestDir::new();
        let backend = Backend::new();
        let remote_path = temp.path.join("remote");
        let local_path = temp.path.join("local");
        backend.init_bare(&remote_path).unwrap();
        backend.init_bare(&local_path).unwrap();
        let a = backend
            .commit(&local_path, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        let b = backend
            .commit(&local_path, &[&a], &[], &files(&[("file", "b\n")]), "b")
            .unwrap();
        copy_objects(&local_path, &remote_path);
        let remote = Repository::open(&remote_path).unwrap();
        remote
            .refs()
            .update(DESTINATION, &Reference::Direct(git_oid(&a).unwrap()))
            .unwrap();
        let local = Repository::open(&local_path).unwrap();
        let mut discovery = LocalTransport::new(&remote);
        let advert = discovery.discover(Service::ReceivePack).unwrap();
        let mut transport = MoveOnExchange {
            remote: &remote,
            move_to: git_oid(&b).unwrap(),
            destination: DESTINATION,
            inner: LocalTransport::new(&remote),
            exchanged: false,
        };

        let status = match send_update(
            &local,
            &mut transport,
            &advert,
            git_oid(&a).unwrap(),
            DESTINATION,
        ) {
            Ok(status) => status,
            Err(SendUpdateError::BeforeSend(e)) => panic!("update failed before send: {e}"),
            Err(SendUpdateError::AfterSend(e)) => panic!("update failed after send: {e}"),
        };
        assert!(transport.exchanged, "the old == new update was not sent");
        assert!(status.unpack.is_ok());
        assert_eq!(status.refs.len(), 1);
        assert_eq!(
            status.refs[0].result,
            Err("stale info".to_string()),
            "the armed remote move must not be synthesized as Confirmed"
        );
        assert_eq!(
            remote.refs().resolve(DESTINATION).unwrap(),
            git_oid(&b).unwrap()
        );
    }

    #[test]
    fn key_file_ignores_a_preexisting_symlink_and_cleans_only_its_file() {
        let temp = TestDir::new();
        let home = temp.path.join("home");
        std::fs::create_dir(&home).unwrap();
        let marker = temp.path.join("marker");
        std::fs::write(&marker, b"do not overwrite or remove\n").unwrap();
        let predictable = home.join(format!(".spike-key-{}", std::process::id()));
        std::os::unix::fs::symlink(&marker, &predictable).unwrap();
        let endpoint = Endpoint {
            host: "localhost".into(),
            port: 22,
            user: "spike".into(),
            repo_path: "repository".into(),
        };
        let ssh = Ssh {
            endpoint: &endpoint,
            user_private_key: b"private key\n",
            user_public_key: "",
            pinned_host_key: None,
            on_host_key_seen: None,
            on_first_contact: None,
        };

        let key = KeyFile::write(&home, &ssh).unwrap();
        let owned = key.path().to_path_buf();
        assert_eq!(owned.parent(), Some(home.as_path()));
        assert_ne!(owned, predictable);
        assert_eq!(std::fs::read(&owned).unwrap(), b"private key\n");
        assert_eq!(
            std::fs::metadata(&owned).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(std::fs::symlink_metadata(&predictable)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read(&marker).unwrap(),
            b"do not overwrite or remove\n"
        );

        drop(key);
        assert!(!owned.exists());
        assert!(std::fs::symlink_metadata(&predictable)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read(&marker).unwrap(),
            b"do not overwrite or remove\n"
        );
    }

    #[test]
    fn spike_home_rejects_symlinks_and_non_regular_markers() {
        let temp = TestDir::new();
        let real_home = temp.path.join("real-home");
        owned_home(&real_home);
        let home_link = temp.path.join("home-link");
        std::os::unix::fs::symlink(&real_home, &home_link).unwrap();
        let outside = temp.path.join("outside");
        std::fs::write(&outside, b"do not follow or modify\n").unwrap();
        let marker_home = temp.path.join("marker-home");
        std::fs::create_dir(&marker_home).unwrap();
        let marker_link = marker_home.join(".spike-home");
        std::os::unix::fs::symlink(&outside, &marker_link).unwrap();
        let directory_marker_home = temp.path.join("directory-marker-home");
        std::fs::create_dir(&directory_marker_home).unwrap();
        std::fs::create_dir(directory_marker_home.join(".spike-home")).unwrap();

        assert_eq!(
            spike_home_from(Some(real_home.clone().into_os_string())).unwrap(),
            real_home
        );
        let error = spike_home_from(Some(home_link.clone().into_os_string())).unwrap_err();
        assert!(error.to_string().contains("HOME"), "{error}");
        assert!(std::fs::symlink_metadata(&home_link)
            .unwrap()
            .file_type()
            .is_symlink());

        let error = spike_home_from(Some(marker_home.clone().into_os_string())).unwrap_err();
        assert!(error.to_string().contains("marker"), "{error}");
        assert!(std::fs::symlink_metadata(&marker_link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read(&outside).unwrap(),
            b"do not follow or modify\n"
        );

        assert!(spike_home_from(Some(directory_marker_home.into_os_string())).is_err());
    }

    #[test]
    fn missing_home_and_spike_home_marker_are_infrastructure_not_network() {
        let temp = TestDir::new();
        let home = temp.path.join("home");
        std::fs::create_dir(&home).unwrap();
        let endpoint = test_endpoint();
        let ssh = test_ssh(&endpoint);

        let error = spike_home_from(None).unwrap_err();
        assert!(spike_common::control::is_infrastructure(&error), "{error}");
        let error = push_failure(error).unwrap_err();
        assert!(spike_common::control::is_infrastructure(&error), "{error}");

        let error = with_ssh_at(&home, &ssh, |_| -> Result<()> {
            panic!("SSH operation ran without the spike-home marker")
        })
        .unwrap_err();
        assert!(spike_common::control::is_infrastructure(&error), "{error}");
        assert!(error.to_string().contains(".spike-home"), "{error}");
        let error = push_failure(error).unwrap_err();
        assert!(spike_common::control::is_infrastructure(&error), "{error}");
    }

    #[test]
    fn temporary_key_and_operation_setup_errors_keep_infrastructure_classification() {
        let temp = TestDir::new();
        let endpoint = test_endpoint();
        let ssh = test_ssh(&endpoint);
        let missing_home = temp.path.join("missing");
        let error = KeyFile::write(&missing_home, &ssh).map(|_| ()).unwrap_err();
        assert!(spike_common::control::is_infrastructure(&error), "{error}");

        let home = temp.path.join("home");
        owned_home(&home);
        let error = with_ssh_at(&home, &ssh, |_| -> Result<()> {
            Err(spike_common::control::infrastructure_error(
                "authentication setup failed",
            ))
        })
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "INFRASTRUCTURE: authentication setup failed"
        );
    }

    #[test]
    fn pin_host_key_rejects_a_symlink_ssh_directory() {
        let temp = TestDir::new();
        let home = temp.path.join("home");
        owned_home(&home);
        let outside = temp.path.join("outside");
        std::fs::create_dir(&outside).unwrap();
        let outside_known_hosts = outside.join("known_hosts");
        std::fs::write(&outside_known_hosts, b"outside\n").unwrap();
        let ssh_dir = home.join(".ssh");
        std::os::unix::fs::symlink(&outside, &ssh_dir).unwrap();
        let endpoint = test_endpoint();

        let error = pin_host_key(&home, &test_ssh(&endpoint)).unwrap_err();
        assert!(error.to_string().contains("SSH directory"), "{error}");
        assert!(std::fs::symlink_metadata(&ssh_dir)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&outside_known_hosts).unwrap(), b"outside\n");
    }

    #[test]
    fn pin_host_key_rejects_a_symlink_known_hosts() {
        let temp = TestDir::new();
        let home = temp.path.join("home");
        owned_home(&home);
        let ssh_dir = home.join(".ssh");
        std::fs::create_dir(&ssh_dir).unwrap();
        let outside = temp.path.join("outside");
        std::fs::write(&outside, b"outside\n").unwrap();
        let known_hosts = ssh_dir.join("known_hosts");
        std::os::unix::fs::symlink(&outside, &known_hosts).unwrap();
        let endpoint = test_endpoint();

        let error = pin_host_key(&home, &test_ssh(&endpoint)).unwrap_err();
        assert!(error.to_string().contains("known_hosts"), "{error}");
        assert!(std::fs::symlink_metadata(&known_hosts)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&outside).unwrap(), b"outside\n");
    }

    #[test]
    fn pin_host_key_creates_files_only_in_an_owned_home() {
        let temp = TestDir::new();
        let home = temp.path.join("home");
        owned_home(&home);
        let endpoint = test_endpoint();

        pin_host_key(&home, &test_ssh(&endpoint)).unwrap();
        let known_hosts = home.join(".ssh/known_hosts");
        assert!(std::fs::symlink_metadata(&known_hosts)
            .unwrap()
            .file_type()
            .is_file());
        assert_eq!(std::fs::read(&known_hosts).unwrap(), b"");
    }

    #[test]
    fn disarmed_ref_cleanup_preserves_another_writers_lock() {
        let temp = TestDir::new();
        let lock = temp.path.join("refs/heads/main.lock");
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        std::fs::write(&lock, b"another writer\n").unwrap();
        let identity = LockIdentity::capture(&File::open(&lock).unwrap()).unwrap();
        assert_eq!(
            finish_conditional_ref(&lock, &identity, false, Ok(RefUpdate::Done)).unwrap(),
            RefUpdate::Done
        );
        assert_eq!(std::fs::read(&lock).unwrap(), b"another writer\n");
    }

    #[test]
    fn loose_ref_lock_replacement_before_rename_is_preserved() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        let b = backend
            .commit(&repo, &[&a], &[], &files(&[("file", "b\n")]), "b")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let lock = repo.join(format!("{REF}.lock"));
        let replacement = lock.clone();
        BEFORE_LOOSE_REF_RENAME.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_file(&replacement).unwrap();
                std::fs::write(&replacement, b"replacement writer\n").unwrap();
            }));
        });

        let error = backend.set_ref(&repo, REF, &b, Some(&a)).unwrap_err();
        assert!(error.to_string().contains("changed ownership"), "{error}");
        assert_eq!(std::fs::read(&lock).unwrap(), b"replacement writer\n");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(a));
    }

    #[test]
    fn loose_ref_lock_replacement_before_cleanup_is_preserved() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        let b = backend
            .commit(&repo, &[&a], &[], &files(&[("file", "b\n")]), "b")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let lock = repo.join(format!("{REF}.lock"));
        let replacement = lock.clone();
        BEFORE_LOOSE_REF_CLEANUP.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_file(&replacement).unwrap();
                std::fs::write(&replacement, b"replacement writer\n").unwrap();
            }));
        });

        // The expected-old-value mismatch leaves cleanup armed without a rename.
        let error = backend.set_ref(&repo, REF, &b, None).unwrap_err();
        assert!(error.to_string().contains("changed ownership"), "{error}");
        assert_eq!(std::fs::read(&lock).unwrap(), b"replacement writer\n");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(a));
    }

    #[test]
    fn packed_refs_contention_fails_closed_and_preserves_the_other_lock() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let packed_lock = repo.join("packed-refs.lock");
        std::fs::write(&packed_lock, b"another writer\n").unwrap();

        let error = backend.delete_ref(&repo, REF, &a).unwrap_err();
        assert!(
            error.to_string().contains("cannot lock packed-refs"),
            "{error}"
        );
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(a.clone()));
        assert_eq!(
            std::fs::read_to_string(repo.join(REF)).unwrap(),
            format!("{a}\n")
        );
        assert_eq!(std::fs::read(&packed_lock).unwrap(), b"another writer\n");
        assert!(!repo.join(format!("{REF}.lock")).exists());
    }

    #[test]
    fn loose_ref_lock_replacement_before_delete_preserves_ref_and_replacement() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let lock = repo.join(format!("{REF}.lock"));
        let replacement = lock.clone();
        AFTER_PACKED_REFS_LOCK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_file(&replacement).unwrap();
                std::fs::write(&replacement, b"replacement writer\n").unwrap();
            }));
        });

        let error = backend.delete_ref(&repo, REF, &a).unwrap_err();
        assert!(error.to_string().contains("changed ownership"), "{error}");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(a.clone()));
        assert_eq!(
            std::fs::read_to_string(repo.join(REF)).unwrap(),
            format!("{a}\n")
        );
        assert_eq!(std::fs::read(&lock).unwrap(), b"replacement writer\n");
    }

    #[test]
    fn loose_ref_lock_disappearance_before_delete_preserves_ref() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let lock = repo.join(format!("{REF}.lock"));
        let disappeared = lock.clone();
        AFTER_PACKED_REFS_LOCK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_file(&disappeared).unwrap();
            }));
        });

        let error = backend.delete_ref(&repo, REF, &a).unwrap_err();
        assert!(error.to_string().contains("disappeared"), "{error}");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(a.clone()));
        assert_eq!(
            std::fs::read_to_string(repo.join(REF)).unwrap(),
            format!("{a}\n")
        );
        assert!(!lock.exists());
    }

    #[test]
    fn packed_refs_lock_replacement_before_delete_preserves_ref_and_replacement() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let packed_lock = repo.join("packed-refs.lock");
        let replacement = packed_lock.clone();
        AFTER_PACKED_REFS_LOCK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_file(&replacement).unwrap();
                std::fs::write(&replacement, b"replacement writer\n").unwrap();
            }));
        });

        let error = backend.delete_ref(&repo, REF, &a).unwrap_err();
        assert!(error.to_string().contains("changed ownership"), "{error}");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(a.clone()));
        assert_eq!(
            std::fs::read_to_string(repo.join(REF)).unwrap(),
            format!("{a}\n")
        );
        assert_eq!(
            std::fs::read(&packed_lock).unwrap(),
            b"replacement writer\n"
        );
    }

    #[test]
    fn packed_refs_lock_disappearance_before_delete_preserves_ref() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let packed_lock = repo.join("packed-refs.lock");
        let disappeared = packed_lock.clone();
        AFTER_PACKED_REFS_LOCK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_file(&disappeared).unwrap();
            }));
        });

        let error = backend.delete_ref(&repo, REF, &a).unwrap_err();
        assert!(error.to_string().contains("disappeared"), "{error}");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(a.clone()));
        assert_eq!(
            std::fs::read_to_string(repo.join(REF)).unwrap(),
            format!("{a}\n")
        );
        assert!(!packed_lock.exists());
    }

    #[test]
    fn non_regular_lock_replacement_before_delete_is_preserved() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let lock = repo.join(format!("{REF}.lock"));
        let replacement = lock.clone();
        AFTER_PACKED_REFS_LOCK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_file(&replacement).unwrap();
                std::fs::create_dir(&replacement).unwrap();
            }));
        });

        let error = backend.delete_ref(&repo, REF, &a).unwrap_err();
        assert!(error.to_string().contains("changed ownership"), "{error}");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(a));
        assert!(std::fs::symlink_metadata(&lock)
            .unwrap()
            .file_type()
            .is_dir());
    }

    #[test]
    fn git_pack_refs_cannot_interleave_with_a_delete() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let git_repo = repo.clone();
        AFTER_PACKED_REFS_LOCK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                let output = std::process::Command::new("git")
                    .arg("--git-dir")
                    .arg(git_repo)
                    .args(["pack-refs", "--all", "--no-prune"])
                    .output()
                    .unwrap();
                send.send(output).unwrap();
            }));
        });

        // The hook runs after this deletion exclusively creates packed-refs.lock
        // and before it reads refs. Git therefore makes a real, deterministic
        // contention attempt while the loose ref is still present.
        let outcome = backend.delete_ref(&repo, REF, &a);
        let output = receive
            .try_recv()
            .expect("deletion did not reach the packed-refs lock hook");
        assert!(!output.status.success(), "git unexpectedly packed the ref");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("packed-refs.lock"), "{stderr}");
        assert_eq!(outcome.unwrap(), RefUpdate::Done);
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), None);
        assert!(!repo.join(REF).exists());
        assert!(!repo.join("packed-refs").exists());
        assert!(!repo.join("packed-refs.lock").exists());
        assert!(!repo.join(format!("{REF}.lock")).exists());
    }

    #[test]
    fn packed_refs_lock_release_preserves_a_replacement() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        std::fs::create_dir(&repo).unwrap();
        let lock = PackedRefsLock::acquire(&repo).unwrap();
        let path = repo.join("packed-refs.lock");
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"replacement writer\n").unwrap();

        let error = lock.release().unwrap_err();
        assert!(error.to_string().contains("changed ownership"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement writer\n");
    }

    #[test]
    fn packed_refs_lock_disappearance_during_release_is_tampering() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        std::fs::create_dir(&repo).unwrap();
        let lock = PackedRefsLock::acquire(&repo).unwrap();
        let path = repo.join("packed-refs.lock");
        std::fs::remove_file(&path).unwrap();

        // The armed lock vanished before its release. This must be reported,
        // not accepted as a released lock.
        let error = lock.release().unwrap_err();
        assert!(error.to_string().contains("disappeared"), "{error}");
        assert!(error.to_string().contains("tampering"), "{error}");
        assert!(spike_common::control::is_infrastructure(&error), "{error}");
    }

    #[test]
    fn armed_loose_lock_disappearance_during_release_is_tampering() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        let b = backend
            .commit(&repo, &[&a], &[], &files(&[("file", "b\n")]), "b")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let lock = repo.join(format!("{REF}.lock"));
        let disappeared = lock.clone();
        BEFORE_LOOSE_REF_CLEANUP.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_file(&disappeared).unwrap();
            }));
        });

        // The expected-old-value mismatch leaves cleanup armed without a
        // rename; the hook then removes the armed lock before its release.
        let error = backend.set_ref(&repo, REF, &b, None).unwrap_err();
        assert!(error.to_string().contains("disappeared"), "{error}");
        assert!(error.to_string().contains("tampering"), "{error}");
        assert!(spike_common::control::is_infrastructure(&error), "{error}");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(a));
    }

    #[test]
    fn verified_present_ref_disappearance_during_delete_is_tampering() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        const REF: &str = "refs/heads/main";
        backend.set_ref(&repo, REF, &a, None).unwrap();
        let target = repo.join(REF);
        let disappeared = target.clone();
        BEFORE_LOOSE_REF_UNLINK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_file(&disappeared).unwrap();
            }));
        });

        // The ref was verified present and both deletion locks were verified
        // immediately before the unlink; the hook removes it in between. The
        // NotFound must be reported as tampering, not returned as Done.
        let error = backend.delete_ref(&repo, REF, &a).unwrap_err();
        assert!(error.to_string().contains("disappeared"), "{error}");
        assert!(error.to_string().contains("tampering"), "{error}");
        assert!(spike_common::control::is_infrastructure(&error), "{error}");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), None);
        assert!(
            !repo.join(format!("{REF}.lock")).exists(),
            "the armed loose lock was left behind"
        );
        assert!(
            !repo.join("packed-refs.lock").exists(),
            "the packed-refs lock was left behind"
        );
    }

    #[test]
    fn test_directory_creation_and_cleanup_preserve_preexisting_sentinels() {
        // Pre-existing data in the shared temporary directory must survive
        // helper creation and cleanup: the helper owns only the directory it
        // exclusively allocated.
        let sentinel_root = std::env::temp_dir().join(format!(
            "spike-puregit-test-sentinel-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&sentinel_root).unwrap();
        let sentinel = sentinel_root.join("sentinel");
        std::fs::write(&sentinel, b"do not remove\n").unwrap();

        let owned = TestDir::new();
        let owned_path = owned.path.clone();
        assert_ne!(owned_path, sentinel_root);
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"do not remove\n");

        drop(owned);
        assert!(!owned_path.exists(), "the owned directory was not cleaned");
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"do not remove\n");

        std::fs::remove_dir_all(&sentinel_root).unwrap();
    }

    #[test]
    fn packed_only_delete_is_unsupported_and_preserves_the_ref() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "contents\n")]), "a")
            .unwrap();
        const REF: &str = "refs/heads/packed";
        let packed = format!("# pack-refs with: peeled fully-peeled sorted \n{a} {REF}\n");
        std::fs::write(repo.join("packed-refs"), &packed).unwrap();
        assert!(!repo.join(REF).exists());

        let error = backend.delete_ref(&repo, REF, &a).unwrap_err();
        assert!(error.to_string().contains("unsupported"), "{error}");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(a));
        assert_eq!(
            std::fs::read_to_string(repo.join("packed-refs")).unwrap(),
            packed
        );
        assert!(!repo.join(format!("{REF}.lock")).exists());
    }

    #[test]
    fn deleting_a_loose_ref_shadowing_a_packed_ref_is_rejected() {
        let temp = TestDir::new();
        let repo = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo).unwrap();
        let a = backend
            .commit(&repo, &[], &[], &files(&[("file", "a\n")]), "a")
            .unwrap();
        let b = backend
            .commit(&repo, &[&a], &[], &files(&[("file", "b\n")]), "b")
            .unwrap();
        const REF: &str = "refs/heads/shadowed";
        let packed = format!("# pack-refs with: peeled fully-peeled sorted \n{a} {REF}\n");
        std::fs::write(repo.join("packed-refs"), &packed).unwrap();
        assert_eq!(
            backend.set_ref(&repo, REF, &b, Some(&a)).unwrap(),
            RefUpdate::Done
        );
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(b.clone()));

        let error = backend.delete_ref(&repo, REF, &b).unwrap_err();
        assert!(error.to_string().contains("packed-refs"), "{error}");
        assert_eq!(backend.read_ref(&repo, REF).unwrap(), Some(b.clone()));
        assert_eq!(
            std::fs::read_to_string(repo.join(REF)).unwrap(),
            format!("{b}\n")
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("packed-refs")).unwrap(),
            packed
        );
        assert!(!repo.join(format!("{REF}.lock")).exists());
    }

    #[test]
    fn ssh_host_key_rejection_is_not_auth_or_connectivity() {
        let mapped = Err::<(), _>(GitError::Io("ssh: HostKeyRejected".into()))
            .spike()
            .unwrap_err();
        assert_eq!(
            ssh_failure(GitError::Io(mapped.to_string())),
            PushOutcome::HostKeyChanged
        );
        assert_eq!(
            ssh_failure(GitError::Io("ssh: HostKeyRejected during auth".into())),
            PushOutcome::HostKeyChanged
        );
        assert_eq!(
            ssh_failure(GitError::Io("ssh: AuthenticationFailed".into())),
            PushOutcome::Auth
        );
        assert_eq!(
            ssh_failure(GitError::Io("ssh: ConnectionRefused".into())),
            PushOutcome::Network
        );
        assert_eq!(
            push_failure(SpikeError("io error: connection refused".into())).unwrap(),
            PushOutcome::Network
        );
    }

    #[test]
    fn https_url_setup_failure_is_infrastructure_before_connecting() {
        let result =
            Backend::new().https_observe("https://example.invalid/\0/repository", None, None);
        assert!(matches!(result, Err(HttpsError::Infrastructure(_))));
    }

    #[test]
    fn https_classification_requires_a_specific_certificate_error() {
        for detail in [
            "http url: scheme must be http:// or https://",
            "http url: contains control characters (CR/LF/NUL)",
        ] {
            assert!(
                matches!(
                    https_failure(GitError::Protocol(detail.into())),
                    HttpsError::Infrastructure(_)
                ),
                "{detail}"
            );
        }
        for kind in [
            "UnknownIssuer",
            "BadCertificate",
            "CertificateExpired",
            "CertificateRevoked",
            "CertificateRejected",
            "OcspResponseInvalid",
        ] {
            assert!(
                matches!(
                    https_failure(GitError::Io(format!("io error: tls: {kind}"))),
                    HttpsError::Certificate(_)
                ),
                "{kind}"
            );
        }
        for message in [
            "io error: tls: HandshakeFailure",
            "io error: tls: CertificateExpiredExtra",
            "io error: unexpected EOF",
            "io error: connection timed out",
            "io error: connection refused",
            "bad response: invalid HTTP",
        ] {
            assert!(
                matches!(
                    https_failure(GitError::Io(message.into())),
                    HttpsError::Other(_)
                ),
                "{message}"
            );
        }
        assert!(matches!(
            https_failure(GitError::Protocol("tls: UnknownIssuer".into())),
            HttpsError::Other(_)
        ));
    }

    #[test]
    fn local_operations_match_git_cli() {
        let temp = TestDir::new();
        let repo_path = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo_path).unwrap();

        let a_files = files(&[
            ("README", "root\n"),
            ("events/expense.created/a.json", "{\"id\":\"a\"}\n"),
            ("events/obsolete.json", "obsolete\n"),
        ]);
        let a = backend
            .commit(&repo_path, &[], &[], &a_files, "root")
            .unwrap();
        let b_files = files(&[
            ("README", "replacement\n"),
            ("events/expense.created/b.json", "{\"id\":\"b\"}\n"),
        ]);
        let b = backend
            .commit(
                &repo_path,
                &[&a],
                &["events/obsolete.json"],
                &b_files,
                "second",
            )
            .unwrap();
        let x = backend
            .commit(
                &repo_path,
                &[&a],
                &[],
                &files(&[("side.txt", "other parent\n")]),
                "side",
            )
            .unwrap();
        let merge = backend
            .commit(
                &repo_path,
                &[&b, &x],
                &["events/expense.created/a.json"],
                &files(&[("events/group.created/g.json", "{\"id\":\"g\"}\n")]),
                "merge",
            )
            .unwrap();

        let commit_text = out(&repo_path, &["cat-file", "-p", &merge]);
        assert!(
            commit_text.contains("author Borrow Checker Spike <spike@localhost> 1700000000 +0000"),
            "{commit_text}"
        );
        assert!(commit_text
            .contains("committer Borrow Checker Spike <spike@localhost> 1700000000 +0000"));
        let parent_line = out(&repo_path, &["log", "--format=%P", "-1", &merge]);
        assert_eq!(parent_line.trim(), format!("{b} {x}"));
        let tree_listing = out(&repo_path, &["ls-tree", "-r", "--name-only", &merge]);
        assert_eq!(
            tree_listing.lines().collect::<Vec<&str>>(),
            vec![
                "README",
                "events/expense.created/b.json",
                "events/group.created/g.json",
            ]
        );
        assert_eq!(
            out(
                &repo_path,
                &["show", &format!("{merge}:events/expense.created/b.json")]
            ),
            "{\"id\":\"b\"}\n"
        );
        git(&repo_path, &["fsck", "--strict"]);

        const REF: &str = "refs/borrow-checker/log";
        assert_eq!(backend.read_ref(&repo_path, REF).unwrap(), None);
        assert_eq!(
            backend.set_ref(&repo_path, REF, &a, None).unwrap(),
            RefUpdate::Done
        );
        assert_eq!(
            backend.set_ref(&repo_path, REF, &b, None).unwrap(),
            RefUpdate::NotAtExpected
        );
        assert_eq!(backend.read_ref(&repo_path, REF).unwrap(), Some(a.clone()));
        assert_eq!(
            backend.set_ref(&repo_path, REF, &b, Some(&a)).unwrap(),
            RefUpdate::Done
        );
        assert_eq!(
            backend.set_ref(&repo_path, REF, &a, Some(&a)).unwrap(),
            RefUpdate::NotAtExpected
        );
        assert_eq!(backend.read_ref(&repo_path, REF).unwrap(), Some(b.clone()));
        assert_eq!(
            out(&repo_path, &["for-each-ref", "--format=%(refname)"]),
            format!("{REF}\n")
        );
        assert_eq!(
            backend.delete_ref(&repo_path, REF, &a).unwrap(),
            RefUpdate::NotAtExpected
        );
        assert_eq!(
            backend.delete_ref(&repo_path, REF, &b).unwrap(),
            RefUpdate::Done
        );
        assert_eq!(backend.read_ref(&repo_path, REF).unwrap(), None);
        assert_eq!(
            backend.delete_ref(&repo_path, REF, &b).unwrap(),
            RefUpdate::NotAtExpected
        );
        assert_eq!(
            backend.set_ref(&repo_path, REF, &a, Some(&b)).unwrap(),
            RefUpdate::NotAtExpected
        );
        assert!(
            !repo_path
                .join("refs/borrow-checker")
                .join("log.lock")
                .exists(),
            "a lock file was left behind"
        );

        backend
            .set_config(&repo_path, "borrowchecker.test", Some("x y z"))
            .unwrap();
        assert_eq!(
            out(&repo_path, &["config", "--get", "borrowchecker.test"]).trim(),
            "x y z"
        );
        backend
            .set_config(&repo_path, "borrowchecker.test", None)
            .unwrap();
        // `git config --get` exits with 1 and prints nothing for a missing entry.
        let lookup = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&repo_path)
            .args(["config", "--get", "borrowchecker.test"])
            .output()
            .unwrap();
        assert_eq!(
            (lookup.status.code(), lookup.stdout.as_slice()),
            (Some(1), &b""[..]),
            "the entry was not removed"
        );
        assert_eq!(
            out(&repo_path, &["config", "--get", "core.bare"]).trim(),
            "true",
            "the other entries of the config are kept"
        );

        for step in [
            SyncStep::Objects,
            SyncStep::ConfigSet,
            SyncStep::RefSet,
            SyncStep::RefSetSecond,
            SyncStep::RefDelete,
            SyncStep::ConfigRemove,
        ] {
            assert_eq!(
                backend.sync(&repo_path, step).unwrap(),
                SyncMechanism::AdapterSync
            );
        }
        assert!(free_bytes(&repo_path).unwrap() > 0);
    }

    #[test]
    fn config_key_with_a_dotted_subsection_round_trips() {
        let temp = TestDir::new();
        let repo_path = temp.path.join("bare");
        let backend = Backend::new();
        backend.init_bare(&repo_path).unwrap();
        let decoy = "ssh://spike@127.0.0.1:2223/";
        let bound = "ssh://spike@127.0.0.1:2222/repository";
        let key = format!("url.{decoy}.insteadOf");
        backend.set_config(&repo_path, &key, Some(bound)).unwrap();
        let written = std::fs::read_to_string(repo_path.join("config")).unwrap();
        println!("config after set:\n{written}");
        assert!(written.contains(decoy), "{written}");
        assert!(written.contains(bound), "{written}");
        backend.set_config(&repo_path, &key, None).unwrap();
        let removed = std::fs::read_to_string(repo_path.join("config")).unwrap();
        println!("config after remove:\n{removed}");
        assert!(!removed.contains("insteadof"), "{removed}");
        assert!(!removed.contains(bound), "{removed}");
        assert_eq!(
            out(&repo_path, &["config", "--get", "core.bare"]).trim(),
            "true"
        );
    }

    /// The control for probe 5, case b: `client::push` takes the old value
    /// from its own advertisement. The caller expects A while the remote
    /// advertises B, so the library applies C from the unexpected tip.
    #[test]
    fn library_push_applies_an_update_from_a_tip_the_caller_did_not_expect() {
        let temp = TestDir::new();
        let backend = Backend::new();
        let remote_path = temp.path.join("remote");
        let local_path = temp.path.join("local");
        backend.init_bare(&remote_path).unwrap();
        backend.init_bare(&local_path).unwrap();
        let a = backend
            .commit(
                &local_path,
                &[],
                &[],
                &files(&[("events/group.created/g.json", "{}\n")]),
                "a",
            )
            .unwrap();
        let b = backend
            .commit(
                &local_path,
                &[&a],
                &[],
                &files(&[("events/entity.added/e.json", "{}\n")]),
                "b",
            )
            .unwrap();
        let c = backend
            .commit(
                &local_path,
                &[&b],
                &[],
                &files(&[("events/expense.created/x.json", "{}\n")]),
                "c",
            )
            .unwrap();
        // The remote holds every object and is actually at B. Independently,
        // the caller expects A and holds C, which descends from B.
        let expected = a.clone();
        copy_objects(&local_path, &remote_path);
        let remote = Repository::open(&remote_path).unwrap();
        remote
            .refs()
            .update("refs/heads/main", &Reference::Direct(git_oid(&b).unwrap()))
            .unwrap();
        backend
            .set_ref(&local_path, "refs/spike/push", &c, None)
            .unwrap();
        let actual = remote.refs().resolve("refs/heads/main").unwrap().to_hex();
        assert_eq!(actual, b);
        assert_ne!(
            actual, expected,
            "the fixture must have distinct expected and actual tips"
        );
        let mut local = Repository::open(&local_path).unwrap();
        let mut transport = LocalTransport::new(&remote);
        let status = client::push(
            &mut local,
            &mut transport,
            "refs/spike/push",
            "refs/heads/main",
        );
        let applied = remote.refs().resolve("refs/heads/main").unwrap().to_hex();
        println!(
            "client::push with expected A ({}), actual remote B ({}), and caller C ({}): {:?}; the remote now holds {}",
            &expected[..8],
            &actual[..8],
            &c[..8],
            status.as_ref().map(|s| s.refs.iter().map(|r| format!("{} {:?}", r.name, r.result)).collect::<Vec<_>>()),
            &applied[..8]
        );
        assert_eq!(
            applied, c,
            "the library pushed C over a tip the caller did not expect"
        );
    }

    fn copy_objects(from: &Path, to: &Path) {
        fn walk(dir: &Path, to: &Path) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let target = to.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    std::fs::create_dir_all(&target).unwrap();
                    walk(&entry.path(), &target);
                } else {
                    std::fs::copy(entry.path(), target).unwrap();
                }
            }
        }
        walk(&from.join("objects"), &to.join("objects"));
    }
}
