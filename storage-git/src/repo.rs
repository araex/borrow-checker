//! Bare-repo layout and the mapping between the event-sourced [`Document`] and
//! git objects. The repo contains only `changes/<change_id>.json` files — one
//! commit per change — so git-level merges are conflict-free by construction
//! (filenames are unique change IDs). Device-local session state lives in a
//! sidecar file next to the repo and is never committed.

use std::collections::BTreeMap;
use std::path::Path;

use borrowchecker_storage::adapter_ops;
use borrowchecker_storage::{Change, CommittedChange, Document, HistoryEntry, StorageError};
use puregit::error::{Error, Result as GitResult};
use puregit::odb::ObjectDatabase as _;
use puregit::vfs::Vfs as _;
use puregit::object::{Commit, FileMode, ObjectType, Signature};
use puregit::refs::Reference;
use puregit::tree_builder::write_tree_from_entries;
use puregit::walk::{RevWalk, flatten_tree};
use puregit::{ObjectId, Repository};
use uuid::Uuid;

pub const CHANGES_DIR: &str = "changes";
/// Sidecar file inside the repo *directory* (next to the bare git dir contents),
/// never committed: device-local session state.
pub const SESSION_FILE: &str = "borrowchecker-session.json";

/// What a `changes/<change_id>.json` file stores.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct StoredChange {
    pub change_id: Uuid,
    pub events: Vec<HistoryEntry>,
}

pub fn branch_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

pub fn tracking_ref(branch: &str) -> String {
    format!("refs/remotes/origin/{branch}")
}

/// Create a bare repository layout at `path` and open it.
pub fn init_bare(path: &Path) -> GitResult<Repository> {
    let fs = puregit::vfs::StdFs::new(path);
    fs.create_dir_all("objects/pack")?;
    fs.create_dir_all("objects/info")?;
    fs.create_dir_all("refs/heads")?;
    fs.create_dir_all("refs/tags")?;
    let mut config = puregit::config::Config::new();
    config.set("core", None, "repositoryformatversion", "0");
    config.set("core", None, "bare", "true");
    fs.write("config", config.serialize().as_bytes())?;
    fs.write("HEAD", b"ref: refs/heads/main\n")?;
    Repository::open(path)
}

/// Open the bare repo at `path`, initializing it if empty.
pub fn open_or_init(path: &Path) -> GitResult<Repository> {
    if path.join("HEAD").is_file() && path.join("objects").is_dir() {
        Repository::open(path)
    } else {
        std::fs::create_dir_all(path).map_err(|e| Error::Io(e.to_string()))?;
        init_bare(path)
    }
}

pub fn head(repo: &Repository, branch: &str) -> Option<ObjectId> {
    repo.refs().resolve(&branch_ref(branch)).ok()
}

pub fn signature_for(name: &str, email: &str) -> Signature {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Signature {
        name: name.as_bytes().to_vec(),
        email: email.as_bytes().to_vec(),
        time,
        tz: b"+0000".to_vec(),
    }
}

/// Rebuild the event-sourced document from all change files reachable from
/// `tip`, in deterministic topological order (parents first, ties broken by
/// commit ID) so every device computes the identical document from the same
/// commit graph.
pub fn rebuild_document(repo: &Repository, tip: Option<ObjectId>) -> GitResult<Document> {
    let Some(tip) = tip else {
        return Ok(Document::empty());
    };
    let commits: Vec<(ObjectId, Commit)> = RevWalk::new(repo.objects(), &[tip])
        .collect::<GitResult<Vec<_>>>()?;

    // Deterministic topo order: parents before children, ties by commit hex.
    let by_id: BTreeMap<String, &(ObjectId, Commit)> = commits
        .iter()
        .map(|entry| (entry.0.to_hex(), entry))
        .collect();
    let mut emitted: std::collections::BTreeSet<String> = Default::default();
    let mut order: Vec<&(ObjectId, Commit)> = Vec::new();
    while order.len() < commits.len() {
        let mut progressed = false;
        for (hex, entry) in &by_id {
            if emitted.contains(hex) {
                continue;
            }
            let parents_done = entry
                .1
                .parents
                .iter()
                .all(|p| emitted.contains(&p.to_hex()) || !by_id.contains_key(&p.to_hex()));
            if parents_done {
                emitted.insert(hex.clone());
                order.push(entry);
                progressed = true;
            }
        }
        if !progressed {
            return Err(Error::Parse("commit graph has a cycle".into()));
        }
    }

    // Union of all change files; earliest (topo-first) occurrence wins. Files
    // are immutable per change ID, so any occurrence has identical content.
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut history: Vec<HistoryEntry> = Vec::new();
    let mut changes: Vec<CommittedChange> = Vec::new();
    for (_, commit) in &order {
        let entries = flatten_tree(repo.objects(), &commit.tree)?;
        for (path, (_mode, blob)) in entries {
            let name = String::from_utf8_lossy(&path).to_string();
            let Some(file) = name.strip_prefix(CHANGES_DIR).and_then(|rest| rest.strip_prefix('/'))
            else {
                continue;
            };
            if files.contains_key(file) {
                continue;
            }
            let payload = repo.objects().read(&blob)?.1;
            let stored: StoredChange = serde_json::from_slice(&payload)
                .map_err(|e| Error::Parse(format!("change file {file}: {e}")))?;
            let change = Change {
                change_id: stored.change_id,
                expected_version: 0,
                events: stored.events.clone(),
                session: None,
            };
            changes.push(CommittedChange {
                change_id: stored.change_id,
                content_hash: adapter_ops::hash_content(&change),
            });
            history.extend(stored.events);
            files.insert(file.to_string(), payload);
        }
    }

    Ok(Document {
        format_version: borrowchecker_storage::STORAGE_FORMAT_VERSION,
        version: changes.len() as u64,
        changes,
        history,
        session: read_session(repo.git_dir()),
    })
}

/// Commit one change as `changes/<change_id>.json` in a new commit on `branch`.
/// Idempotent retries and version checks behave exactly like the shared
/// `apply_commit` contract; an identical retry performs no write.
pub fn commit_change(
    repo: &Repository,
    branch: &str,
    change: &Change,
    author: &Signature,
) -> std::result::Result<u64, StorageError> {
    let tip = head(repo, branch);
    let mut doc = Some(rebuild_document(repo, tip).map_err(network_error)?);

    if matches!(
        adapter_ops::lookup_change_from(&doc, change)?,
        Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
    ) {
        return Ok(doc.as_ref().expect("doc").version);
    }
    adapter_ops::apply_commit(&mut doc, change)?;
    force_commit_change(repo, branch, change, author).map_err(network_error)
}

/// Write one change as a new commit on `branch` without the expected-version
/// check (used by `import`, which rebuilds history wholesale). Returns the new
/// version (change-file count).
pub fn force_commit_change(
    repo: &Repository,
    branch: &str,
    change: &Change,
    author: &Signature,
) -> GitResult<u64> {
    let tip = head(repo, branch);
    let doc = rebuild_document(repo, tip)?;
    let new_version = doc.version + 1;

    // Write the change file as a blob and add it to the tree.
    let stored = StoredChange {
        change_id: change.change_id,
        events: change.events.clone(),
    };
    let blob = repo.write_object(
        ObjectType::Blob,
        &serde_json::to_vec_pretty(&stored).map_err(|e| Error::Parse(e.to_string()))?,
    )?;
    let mut entries: Vec<(Vec<u8>, FileMode, ObjectId)> = match tip {
        Some(tip) => {
            let commit_payload = repo.objects().read(&tip)?.1;
            let commit = Commit::parse(repo.algo(), &commit_payload)?;
            flatten_tree(repo.objects(), &commit.tree)?
                .into_iter()
                .map(|(path, (mode, id))| (path, mode, id))
                .collect()
        }
        None => Vec::new(),
    };
    entries.push((
        format!("{CHANGES_DIR}/{}.json", change.change_id).into_bytes(),
        FileMode::Regular,
        blob,
    ));
    let tree = write_tree_from_entries(repo.objects(), entries)?;

    let event_types: Vec<&str> = change.events.iter().map(|e| e.event_type.as_str()).collect();
    let message = format!(
        "change {}\n\n{}\n",
        change.change_id,
        if event_types.is_empty() {
            "session-only".to_string()
        } else {
            event_types.join(", ")
        }
    );
    let commit = Commit {
        tree,
        parents: tip.into_iter().collect(),
        author: author.clone(),
        committer: author.clone(),
        extra_headers: Vec::new(),
        message: message.into_bytes(),
    };
    let commit_id = repo.write_object(ObjectType::Commit, &commit.serialize())?;
    repo.refs()
        .update(&branch_ref(branch), &Reference::Direct(commit_id))?;

    if change.session.is_some() {
        write_session(repo.git_dir(), change.session.clone());
    }
    Ok(new_version)
}

/// Flattened path set of a commit's tree, cached per commit so merge parents
/// are walked at most once.
fn tree_paths(
    repo: &Repository,
    commit_id: &ObjectId,
    cache: &mut std::collections::HashMap<String, std::collections::BTreeSet<Vec<u8>>>,
) -> GitResult<std::collections::BTreeSet<Vec<u8>>> {
    let hex = commit_id.to_hex();
    if let Some(paths) = cache.get(&hex) {
        return Ok(paths.clone());
    }
    let payload = repo.objects().read(commit_id)?.1;
    let commit = Commit::parse(repo.algo(), &payload)?;
    let paths: std::collections::BTreeSet<Vec<u8>> =
        flatten_tree(repo.objects(), &commit.tree)?.into_keys().collect();
    cache.insert(hex, paths.clone());
    Ok(paths)
}

/// Change IDs committed on `branch` but not present on the remote-tracking ref.
/// A change counts as pending only if a *pending commit introduces* its file:
/// union-merge commits absorb change files from the remote parent, and those
/// are already synced — walking full trees would wrongly re-report them.
pub fn pending_change_ids(repo: &Repository, branch: &str) -> GitResult<Vec<Uuid>> {
    let Some(head_id) = head(repo, branch) else {
        return Ok(Vec::new());
    };
    let tracking = repo.refs().resolve(&tracking_ref(branch)).ok();
    let head_commits: std::collections::BTreeSet<String> =
        RevWalk::new(repo.objects(), &[head_id]).map(|r| r.map(|(id, _)| id.to_hex())).collect::<GitResult<_>>()?;
    let mut pending_commits: Vec<ObjectId> = Vec::new();
    if let Some(tracking_id) = tracking {
        let remote_commits: std::collections::BTreeSet<String> =
            RevWalk::new(repo.objects(), &[tracking_id]).map(|r| r.map(|(id, _)| id.to_hex())).collect::<GitResult<_>>()?;
        for id in &head_commits {
            if !remote_commits.contains(id) {
                pending_commits.push(ObjectId::from_hex(repo.algo(), id.as_str())?);
            }
        }
    } else {
        pending_commits = head_commits
            .iter()
            .map(|hex| ObjectId::from_hex(repo.algo(), hex.as_str()))
            .collect::<GitResult<_>>()?;
    }
    let mut tree_cache = std::collections::HashMap::new();
    let mut ids = Vec::new();
    for commit_id in pending_commits {
        let payload = repo.objects().read(&commit_id)?.1;
        let commit = Commit::parse(repo.algo(), &payload)?;
        let own = tree_paths(repo, &commit_id, &mut tree_cache)?;
        let mut inherited = std::collections::BTreeSet::new();
        for parent in &commit.parents {
            inherited.extend(tree_paths(repo, parent, &mut tree_cache)?);
        }
        for path in own.difference(&inherited) {
            let name = String::from_utf8_lossy(path).to_string();
            if let Some(file) = name
                .strip_prefix(CHANGES_DIR)
                .and_then(|rest| rest.strip_prefix('/'))
                .and_then(|f| f.strip_suffix(".json"))
                && let Ok(id) = Uuid::parse_str(file)
            {
                ids.push(id);
            }
        }
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

pub fn read_session(repo_dir: &Path) -> Option<serde_json::Value> {
    let path = repo_dir.join(SESSION_FILE);
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn write_session(repo_dir: &Path, session: Option<serde_json::Value>) {
    let path = repo_dir.join(SESSION_FILE);
    match session {
        Some(value) => {
            if let Ok(bytes) = serde_json::to_vec(&value) {
                let _ = std::fs::write(&path, bytes);
            }
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Map a puregit error to a storage error for clone/init/open paths.
pub fn clone_error(e: Error) -> StorageError {
    StorageError::Clone(format!("{e}"))
}

/// Map a puregit error to a storage error for network paths.
pub fn network_error(e: Error) -> StorageError {
    let msg = format!("{e}");
    let lower = msg.to_lowercase();
    if lower.contains("auth") || lower.contains("permission") || lower.contains("401") || lower.contains("403") {
        StorageError::Auth
    } else {
        StorageError::Network(msg)
    }
}
