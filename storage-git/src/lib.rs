//! Git storage adapter: a bare `puregit` repository holding append-only
//! `changes/<change_id>.json` files (one commit per change). Pull fast-forwards
//! or union-merges (conflict-free by construction); push is fast-forward-checked
//! and reports `PushRejected` when the remote moved. Transports: SSH (puressh),
//! HTTPS+PAT, and local paths (tests). State is materialized from the event log
//! through the injected [`Reducer`], exactly like every other backend.

pub mod creds;
pub mod repo;
pub mod sync;
pub mod transport;

use std::path::PathBuf;
use std::sync::Mutex;

use borrowchecker_storage::adapter_ops;
use borrowchecker_storage::{
    Change, Document, HistoryEntry, HistoryScope, LookupOutcome, PullResult, PushResult, Reducer,
    Storage, StorageError, VersionedState,
};
use puregit::object::Signature;
use puregit::Repository;

use creds::RemoteCredentials;
use transport::Remote;

/// Backend-specific configuration (the `backend_config` object for
/// `"backend": "git"` in the app-state file).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GitConfig {
    /// Directory of the bare repository.
    pub repo_dir: PathBuf,
    /// Remote URL (`ssh://…`, `git@host:path`, `https://…`) or a local path /
    /// `file://` URL. `None` means purely local.
    #[serde(default)]
    pub remote_url: Option<String>,
    /// Branch to sync (default `main`).
    #[serde(default = "default_branch")]
    pub branch: String,
    /// Commit author identity.
    #[serde(default = "default_author_name")]
    pub author_name: String,
    #[serde(default = "default_author_email")]
    pub author_email: String,
    /// Device-local credentials (stored only in the local app-state file).
    /// TODO: credential helper / keystore bridge instead of plaintext.
    #[serde(default)]
    pub credentials: RemoteCredentials,
}

fn default_branch() -> String {
    "main".to_string()
}
fn default_author_name() -> String {
    "BorrowChecker".to_string()
}
fn default_author_email() -> String {
    "borrowchecker@localhost".to_string()
}

/// Open (or init) a git-backed storage adapter.
pub fn open(config: GitConfig, reducer: Reducer) -> Result<GitStorage, StorageError> {
    GitStorage::open(config, reducer)
}

/// The git-backed [`Storage`] adapter.
pub struct GitStorage {
    repo: Mutex<Repository>,
    config: GitConfig,
    reducer: Reducer,
}

impl GitStorage {
    pub fn open(config: GitConfig, reducer: Reducer) -> Result<Self, StorageError> {
        let mut repo = repo::open_or_init(&config.repo_dir).map_err(repo::clone_error)?;
        // Initial sync: when a remote is configured and already has content
        // (e.g. a repo primed by another device), adopt it right away instead
        // of booting empty until the first manual sync. If the pull fails but
        // we already have local commits, keep working offline (warn only); with
        // nothing local, fail loudly so setup surfaces the bad remote/credentials.
        if let Some(url) = &config.remote_url {
            let remote = Remote::parse(url);
            let author = repo::signature_for(&config.author_name, &config.author_email);
            if let Err(e) = sync::pull(&mut repo, &config.branch, &remote, &config.credentials, &author) {
                if repo::head(&repo, &config.branch).is_none() {
                    return Err(e);
                }
                eprintln!("borrowchecker: initial pull failed, continuing with local state: {e}");
            }
        }
        Ok(GitStorage {
            repo: Mutex::new(repo),
            config,
            reducer,
        })
    }

    fn remote(&self) -> Remote {
        match &self.config.remote_url {
            Some(url) => Remote::parse(url),
            None => Remote::Local(self.config.repo_dir.clone()),
        }
    }

    fn author(&self) -> Signature {
        repo::signature_for(&self.config.author_name, &self.config.author_email)
    }

    fn document(&self, repo: &Repository) -> Result<Document, StorageError> {
        repo::rebuild_document(repo, repo::head(repo, &self.config.branch))
            .map_err(repo::network_error)
    }
}

impl Storage for GitStorage {
    fn load(&self) -> Result<Option<VersionedState>, StorageError> {
        let repo = self.repo.lock().expect("git storage lock");
        if repo::head(&repo, &self.config.branch).is_none() {
            return Ok(None);
        }
        let doc = self.document(&repo)?;
        let pending =
            repo::pending_change_ids(&repo, &self.config.branch).map_err(repo::network_error)?;
        Ok(Some(VersionedState {
            version: doc.version,
            state: adapter_ops::materialize(&Some(doc), &self.reducer)?,
            pending,
        }))
    }

    fn commit(&self, change: &Change) -> Result<u64, StorageError> {
        let repo = self.repo.lock().expect("git storage lock");
        repo::commit_change(&repo, &self.config.branch, change, &self.author())
    }

    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError> {
        let repo = self.repo.lock().expect("git storage lock");
        let doc = self.document(&repo)?;
        adapter_ops::lookup_change_from(&Some(doc), change)
    }

    fn read_history(&self, scope: HistoryScope) -> Result<Vec<HistoryEntry>, StorageError> {
        let repo = self.repo.lock().expect("git storage lock");
        let doc = self.document(&repo)?;
        Ok(adapter_ops::read_history_from(&Some(doc), scope))
    }

    fn pull(&self) -> Result<PullResult, StorageError> {
        if self.config.remote_url.is_none() {
            // No remote configured: honest no-op, like the local-only adapters.
            return Ok(PullResult {
                remote_changed: false,
            });
        }
        let mut repo = self.repo.lock().expect("git storage lock");
        let remote = self.remote();
        let creds = self.config.credentials.clone();
        let author = self.author();
        let branch = self.config.branch.clone();
        sync::pull(&mut repo, &branch, &remote, &creds, &author)
    }

    fn push(&self) -> Result<PushResult, StorageError> {
        if self.config.remote_url.is_none() {
            return Ok(PushResult { pushed: false });
        }
        let mut repo = self.repo.lock().expect("git storage lock");
        let remote = self.remote();
        let creds = self.config.credentials.clone();
        let branch = self.config.branch.clone();
        sync::push(&mut repo, &branch, &remote, &creds)
    }

    fn export(&self) -> Result<serde_json::Value, StorageError> {
        let repo = self.repo.lock().expect("git storage lock");
        let doc = self.document(&repo)?;
        serde_json::to_value(adapter_ops::exportable(&doc))
            .map_err(|e| StorageError::Corrupt(e.to_string()))
    }

    fn import(&self, data: serde_json::Value) -> Result<(), StorageError> {
        adapter_ops::validate_format_value(&data)?;
        let doc: Document =
            serde_json::from_value(data).map_err(|e| StorageError::Corrupt(e.to_string()))?;
        adapter_ops::validate_format(&doc)?;

        // Group the flat history back into per-change files via change_id.
        let mut by_change: std::collections::BTreeMap<uuid::Uuid, Vec<HistoryEntry>> =
            Default::default();
        for entry in &doc.history {
            by_change.entry(entry.change_id).or_default().push(entry.clone());
        }

        let repo = self.repo.lock().expect("git storage lock");
        let author = self.author();
        let branch = self.config.branch.clone();
        // One commit per imported change, in the document's change order.
        for committed in &doc.changes {
            let events = by_change.remove(&committed.change_id).unwrap_or_default();
            let change = Change {
                change_id: committed.change_id,
                expected_version: 0,
                events,
                session: None,
            };
            // Bypass the version check: import rebuilds history wholesale.
            repo::force_commit_change(&repo, &branch, &change, &author)
                .map_err(repo::network_error)?;
        }
        Ok(())
    }

    fn clear(&self) -> Result<(), StorageError> {
        let dir = self.config.repo_dir.clone();
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StorageError::Io(e)),
        }
    }
}
