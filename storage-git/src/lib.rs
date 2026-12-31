//! Git storage adapter: a bare `git2`/libgit2 repository holding the canonical
//! `events/<type>/<id>.json` layout plus the root `borrowchecker.json` dataset
//! manifest, with the local log tip at `refs/borrow-checker/log` and the
//! accepted remote tip at `refs/borrow-checker/remote`.
//!
//! - One commit per change, holding all of its event files with the shared
//!   author and time; batches are staged as objects first and moved with one
//!   conditional ref update (Git's lock-file protocol, done adapter-side to
//!   preserve the adapter's tamper-evidence and durability rules).
//! - `sync()` runs fetch → core gate (the injected [`Reducer`] over the whole
//!   candidate union, before any ref mutation) → integrate → push, with
//!   journals and recovery, same-connection expected-old push, and bounded
//!   restarts. There is no public ungated push or integrate.
//! - [`GitStorage::initialize_dataset`] is the explicit initializer: it
//!   publishes the manifest alone to an uninitialized bound remote (CAS
//!   against expected absence or the observed root-files-only tip, preserving
//!   allowed root files), or writes the manifest into a local-only log. The
//!   caller seam: open the store, call `initialize_dataset()` when the remote
//!   is uninitialized, then commit and sync. Opening never transfers data.
//! - Binding happens at [`open`]: a `remote_url` that differs from the
//!   persisted binding runs the journaled binding procedure; reopening with
//!   the same URL keeps the accepted tip and pending state.

#[cfg(any(target_os = "android", test))]
mod android_tls;

pub mod creds;
pub mod journal;
pub mod local;
pub mod repo;
pub mod state;
pub mod store_lock;
pub mod sync;
pub mod transport;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use borrowchecker_storage::adapter_ops;
use borrowchecker_storage::envelope::Envelope;
use borrowchecker_storage::validate;
use borrowchecker_storage::{
    Change, DatasetManifest, Document, HistoryScope, LookupOutcome, Reducer,
    STORAGE_FORMAT_VERSION, Storage, StorageError, SyncReport, VersionedState,
};
use git2::{Oid as ObjectId, Repository};
use uuid::Uuid;

use creds::RemoteCredentials;
use transport::Remote;

/// Backend-specific configuration (the host's app-state for this backend).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GitConfig {
    /// Directory of the bare repository.
    pub repo_dir: PathBuf,
    /// Remote URL (`ssh://…`, scp-style `git@host:path`, `https://…`) or a
    /// local path / `file://` URL. `None` means purely local storage.
    #[serde(default)]
    pub remote_url: Option<String>,
    /// Device-local credentials (stored only in the local app-state file).
    #[serde(default)]
    pub credentials: RemoteCredentials,
    /// The app-owned credential home for SSH host-key pins. Must match the
    /// home established by [`creds::initialize_credential_home`] at startup.
    #[serde(default)]
    pub home_dir: Option<PathBuf>,
}

/// Open (or init) a git-backed storage adapter.
pub fn open(config: GitConfig, reducer: Reducer) -> Result<GitStorage, StorageError> {
    GitStorage::open(config, reducer)
}

/// The git-backed [`Storage`] adapter.
pub struct GitStorage {
    repo: Mutex<Repository>,
    config: GitConfig,
    remote: Option<Remote>,
    reducer: Reducer,
}

/// The loaded local log, assembled in one point in time.
pub(crate) struct LogView {
    pub tip: Option<ObjectId>,
    /// Ordered history envelopes (commit topological order, then path).
    pub events: Vec<Envelope>,
    pub manifest: Option<DatasetManifest>,
    pub accepted_tip: Option<ObjectId>,
    pub accepted: Option<repo::Snapshot>,
    pub local: state::LocalState,
}

impl GitStorage {
    pub fn open(config: GitConfig, reducer: Reducer) -> Result<Self, StorageError> {
        let remote = match &config.remote_url {
            Some(url) => Some(Remote::parse(url)?),
            None => None,
        };
        let repo = repo::open_or_init(&config.repo_dir)?;
        // Sweep stale atomic_write temp files left by a crash before any
        // operation runs.
        state::sweep_temp_files(&config.repo_dir)?;
        let storage = GitStorage {
            repo: Mutex::new(repo),
            config,
            remote,
            reducer,
        };
        let _lock = store_lock::StoreLock::acquire(&storage.config.repo_dir)?;
        storage.apply_binding()?;
        Ok(storage)
    }

    /// The bound remote, if any.
    pub fn remote(&self) -> Option<&Remote> {
        self.remote.as_ref()
    }

    fn repo_dir(&self) -> &Path {
        &self.config.repo_dir
    }

    /// Runs the journaled binding procedure when the configured URL differs
    /// from the persisted binding. Reopening with the same URL keeps the
    /// accepted tip, journals and pending state: an unresolved push journal
    /// is left for recovery (load and append work offline; sync does not) —
    /// only an explicit rebind settles delivery eagerly. Opening with no URL
    /// clears a persisted binding (the store becomes local-only).
    fn apply_binding(&self) -> Result<(), StorageError> {
        let mut repo = self.repo.lock().expect("git storage lock");
        let repo_dir = self.repo_dir();
        let configured = self.remote.as_ref().map(|r| r.sanitized());
        let persisted = journal::bound_url(repo_dir)?;
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir,
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        if configured == persisted {
            // Same-URL reopen: keep all state and leave any unresolved
            // delivery journal for recovery. Established cached backends
            // reopen offline (protocol section 5 step 5).
            return Ok(());
        }
        run_binding(&mut ctx, configured.as_deref())
    }

    /// Explicitly (re)binds the store to its configured remote, running the
    /// full journaled binding procedure even when the URL is unchanged:
    /// settles unresolved delivery, deletes the accepted remote tip, rewrites
    /// the sanitized URL, and clears any block (`dataset-mismatch`,
    /// `rewritten`, `uncertain`). This is the caller seam for binding the
    /// same URL again after a block or a rewrite; the dataset UUID is never
    /// cleared by rebinding.
    pub fn rebind(&self) -> Result<(), StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let configured = self.remote.as_ref().map(|r| r.sanitized());
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: self.repo_dir(),
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        run_binding(&mut ctx, configured.as_deref())
    }

    /// The explicit dataset initializer. Publishes the dataset manifest alone
    /// to an uninitialized bound remote — conditionally, against authoritative
    /// expected absence or the observed root-files-only tip, preserving
    /// allowed root files, with the push journal and reconciliation rules — or
    /// writes the manifest into a local-only log. No Group events are sent.
    /// A pristine device that loses the initialization race adopts the
    /// winner's manifest through the normal validation gate.
    ///
    /// Caller seam: open the store bound to the remote, call this once when
    /// the remote is uninitialized, then commit and `sync()`.
    pub fn initialize_dataset(&self) -> Result<(), StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: self.repo_dir(),
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        sync::initialize_dataset(&mut ctx)
    }
}

/// The journaled binding procedure (protocol section 7): recovery up to and
/// including step 4, settlement of an unresolved delivery to the same URL,
/// then journal, accepted-tip deletion, sanitized URL write, block and push
/// journal removal. `url` is `None` to unbind (local-only storage).
fn run_binding(ctx: &mut sync::SyncCtx, url: Option<&str>) -> Result<(), StorageError> {
    let repo_dir = ctx.repo_dir;
    // Recovery up to and including step 4 must complete before binding.
    sync::recovery(ctx, sync::RecoveryMode::Local)?;
    // Settle unresolved delivery to the same URL first; if it stays
    // unconfirmed, binding fails with that error and nothing changes.
    if let Some(push_journal) = journal::read_push_journal(repo_dir)? {
        let bound = journal::bound_url(repo_dir)?;
        if bound.as_deref() == Some(push_journal.url.as_str()) && url == bound.as_deref() {
            sync::reconcile_push(ctx, &push_journal)?;
        }
    }
    if let Some(entry) = journal::read_initialize_journal(repo_dir)? {
        let bound = journal::bound_url(repo_dir)?;
        if bound.as_deref() == Some(entry.url.as_str()) && url == bound.as_deref() {
            sync::reconcile_initialize(ctx, &entry)?;
        }
    }
    match url {
        Some(url) => {
            journal::validate_persisted_url(url)?;
            journal::write_binding_journal(repo_dir, url)?;
            sync::delete_accepted_tip(ctx)?;
            journal::config_set(repo_dir, journal::CONFIG_REMOTE_URL, Some(url))?;
            journal::config_set(repo_dir, journal::CONFIG_BLOCKED, None)?;
            journal::remove_push_journal(repo_dir)?;
            journal::remove_initialize_journal(repo_dir)?;
            journal::remove_binding_journal(repo_dir)?;
        }
        None => {
            // Unbind: journal the unbind first (a crash mid-unbind is repaired
            // by recovery), then drop the accepted tip and the config state.
            journal::write_binding_journal(repo_dir, journal::BINDING_UNBIND)?;
            sync::delete_accepted_tip(ctx)?;
            journal::config_set(repo_dir, journal::CONFIG_REMOTE_URL, None)?;
            journal::config_set(repo_dir, journal::CONFIG_BLOCKED, None)?;
            journal::remove_push_journal(repo_dir)?;
            journal::remove_initialize_journal(repo_dir)?;
            journal::remove_binding_journal(repo_dir)?;
        }
    }
    Ok(())
}

/// Assembles the loaded log view at one point in time. The tip tree and the
/// accepted tip tree are fully validated; unreadable refs are `Io`.
pub(crate) fn load_log(repo: &Repository, repo_dir: &Path) -> Result<LogView, StorageError> {
    let tip = repo::read_ref(repo, repo::LOG_REF)?;
    let snapshot = match &tip {
        Some(tip) => Some(repo::read_snapshot(repo, tip)?),
        None => None,
    };
    let events = match (&tip, &snapshot) {
        (Some(tip), Some(snapshot)) => repo::ordered_events(repo, tip, snapshot)?,
        _ => Vec::new(),
    };
    let manifest = snapshot.as_ref().and_then(|s| s.manifest.clone());
    let accepted_tip = repo::read_ref(repo, repo::REMOTE_REF)?;
    let accepted = match &accepted_tip {
        Some(tip) => Some(repo::read_snapshot(repo, tip)?),
        None => None,
    };
    let local = state::load(repo_dir)?;
    Ok(LogView {
        tip,
        events,
        manifest,
        accepted_tip,
        accepted,
        local,
    })
}

/// Builds the shared [`Document`] view of the loaded log so the shared
/// `adapter_ops` helpers (materialize, history reads, lookup, export, backup)
/// apply unchanged.
pub(crate) fn document_view(view: &LogView) -> Document {
    Document {
        format_version: STORAGE_FORMAT_VERSION,
        version: view.local.version,
        changes: view
            .local
            .receipts
            .iter()
            .map(|r| borrowchecker_storage::CommittedChange {
                change_id: r.change_id,
                content_hash: r.content_hash.clone(),
            })
            .collect(),
        history: view.events.clone(),
        session: view.local.session.clone(),
        manifest: view.manifest.clone(),
    }
}

/// Pending event IDs: events of the log tip not present with equal bytes in
/// the accepted remote tip's tree. Without an accepted tip, all are pending.
/// Local-only (unbound) storage reports no pending, per the shared contract.
pub(crate) fn pending_ids(view: &LogView, bound: bool) -> Vec<Uuid> {
    if !bound {
        return Vec::new();
    }
    match &view.accepted {
        Some(accepted) => view
            .events
            .iter()
            .filter(|e| {
                !accepted
                    .events
                    .iter()
                    .any(|a| a.id() == e.id() && a.canonical_bytes() == e.canonical_bytes())
            })
            .map(|e| e.id())
            .collect(),
        None => view.events.iter().map(|e| e.id()).collect(),
    }
}

/// Stages one commit per change on top of `base_tip` and returns the last
/// commit ID. `manifest` is added to the first staged tree when given
/// (dataset initialization as a metadata commit). Trees are cumulative:
/// each commit's tree is the previous tree plus its change's event files.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stage_change_commits(
    repo: &Repository,
    base_tip: Option<ObjectId>,
    base_entries: Vec<(Vec<u8>, repo::FileMode, ObjectId)>,
    manifest: Option<&DatasetManifest>,
    changes: &[StagedChange],
) -> Result<ObjectId, StorageError> {
    let mut entries = base_entries;
    let mut parent = base_tip;
    let mut last = base_tip;
    if let Some(manifest) = manifest {
        let blob = repo::write_blob(repo, &repo::manifest_bytes(manifest)?)?;
        entries.retain(|(path, _, _)| path != repo::MANIFEST_FILE.as_bytes());
        entries.push((
            repo::MANIFEST_FILE.as_bytes().to_vec(),
            repo::FileMode::Regular,
            blob,
        ));
        let tree = repo::build_tree(repo, entries.clone())?;
        let message = format!("initialize dataset {}\n", manifest.dataset_id);
        let signature = repo::metadata_signature(repo::now_seconds());
        let commit = repo::write_commit(
            repo,
            tree,
            parent.into_iter().collect(),
            &signature,
            message.as_bytes(),
        )?;
        parent = Some(commit);
        last = Some(commit);
    }
    for change in changes {
        for envelope in &change.envelopes {
            let blob = repo::write_blob(repo, envelope.canonical_bytes())?;
            let path = repo::event_path(envelope);
            entries.retain(|(p, _, _)| p != &path);
            entries.push((path, repo::FileMode::Regular, blob));
        }
        let tree = repo::build_tree(repo, entries.clone())?;
        let types: Vec<&str> = change.envelopes.iter().map(|e| e.event_type()).collect();
        let message = format!("change {}\n\n{}\n", change.change_id, types.join(", "));
        let first_envelope = change
            .envelopes
            .first()
            .ok_or_else(|| StorageError::InvalidData("staged change has no events".to_string()))?;
        let signature =
            repo::change_signature(&first_envelope.header().by, &first_envelope.header().at)?;
        let commit = repo::write_commit(
            repo,
            tree,
            parent.into_iter().collect(),
            &signature,
            message.as_bytes(),
        )?;
        parent = Some(commit);
        last = Some(commit);
    }
    last.ok_or_else(|| StorageError::InvalidData("nothing was staged".to_string()))
}

/// One change staged for commit: its ID and validated envelopes in batch
/// order.
pub(crate) struct StagedChange {
    pub change_id: Uuid,
    pub envelopes: Vec<Envelope>,
}

/// Groups envelopes by `change_id`, preserving the order in which each change
/// first appears.
pub(crate) fn group_by_change(envelopes: &[Envelope]) -> Vec<StagedChange> {
    let mut order: Vec<Uuid> = Vec::new();
    let mut map: std::collections::BTreeMap<Uuid, Vec<Envelope>> = Default::default();
    for envelope in envelopes {
        if !map.contains_key(&envelope.change_id()) {
            order.push(envelope.change_id());
        }
        map.entry(envelope.change_id())
            .or_default()
            .push(envelope.clone());
    }
    order
        .into_iter()
        .map(|change_id| StagedChange {
            change_id,
            envelopes: map.remove(&change_id).expect("present"),
        })
        .collect()
}

impl Storage for GitStorage {
    fn load(&self) -> Result<Option<VersionedState>, StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: self.repo_dir(),
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        sync::recovery(&mut ctx, sync::RecoveryMode::Local)?;
        let view = load_log(ctx.repo, ctx.repo_dir)?;
        if view.tip.is_none() && view.local.is_pristine() {
            return Ok(None);
        }
        let doc = document_view(&view);
        let pending = pending_ids(&view, self.remote.is_some());
        adapter_ops::versioned_state(&Some(doc), &self.reducer, pending)
    }

    fn commit(&self, change: &Change) -> Result<u64, StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let repo_dir = self.repo_dir().to_path_buf();
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: &repo_dir,
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        sync::recovery(&mut ctx, sync::RecoveryMode::Local)?;
        // An unresolved initialize journal (unknown initialization reply)
        // blocks Group writes until reconciled.
        if !change.events.is_empty() && journal::read_initialize_journal(&repo_dir)?.is_some() {
            return Err(StorageError::Uncertain);
        }
        let view = load_log(ctx.repo, &repo_dir)?;
        let current_version = view.local.version;

        // Receipt check first: an identical frozen retry is a no-op
        // regardless of the possibly stale expected_version (this reconciles
        // a lost acknowledgment); a differing retry is an identity conflict
        // (protocol cases 3/19).
        let content_hash = adapter_ops::hash_content(change)?;
        if let Some(receipt) = view.local.receipt(change.change_id) {
            return if receipt.content_hash == content_hash {
                Ok(current_version)
            } else {
                Err(StorageError::IdConflict(format!(
                    "change {} is already committed with different content",
                    change.change_id
                )))
            };
        }
        // Log-derived fallback for a crash between the ref move and the
        // sidecar write: the events are durable, the receipt is not.
        let log_group: Vec<&Envelope> = view
            .events
            .iter()
            .filter(|e| e.change_id() == change.change_id)
            .collect();
        if !log_group.is_empty() {
            let mut log_bytes: Vec<&[u8]> = log_group.iter().map(|e| e.canonical_bytes()).collect();
            log_bytes.sort();
            let mut change_bytes: Vec<Vec<u8>> = Vec::new();
            for entry in &change.events {
                change_bytes.push(Envelope::from_entry(entry)?.canonical_bytes().to_vec());
            }
            change_bytes.sort();
            let identical = log_bytes.len() == change_bytes.len()
                && log_bytes
                    .iter()
                    .zip(change_bytes.iter())
                    .all(|(a, b)| *a == b.as_slice());
            return if identical {
                Ok(current_version)
            } else {
                Err(StorageError::IdConflict(format!(
                    "change {} is already committed with different content",
                    change.change_id
                )))
            };
        }

        if change.expected_version != current_version {
            return Err(StorageError::VersionMismatch {
                expected: change.expected_version,
                actual: current_version,
            });
        }

        // Shared append validation with the mandated precedence (raw
        // structure, same-Group basis scope, union Group invariant, identity
        // classification); identical duplicates collapse.
        let added = adapter_ops::validate_append_batch(&change.events, &view.events)?;

        // Dataset initialization state.
        let auto_manifest = if view.manifest.is_none() {
            if self.remote.is_some() {
                return Err(StorageError::InvalidData(
                    "dataset is not initialized; call initialize_dataset before committing to a bound store"
                        .to_string(),
                ));
            }
            Some(DatasetManifest::new())
        } else {
            None
        };

        let new_session = change
            .session
            .clone()
            .or_else(|| view.local.session.clone());
        let receipt = state::Receipt {
            change_id: change.change_id,
            content_hash,
        };

        if added.is_empty() {
            // Session-only save: durable local metadata atomically, no shared
            // commit, no pending entries. A local-only store still
            // initializes its dataset manifest (as a metadata commit).
            let new_tip = if let Some(manifest) = &auto_manifest {
                let base_entries = match &view.tip {
                    Some(tip) => repo::leaf_entries(ctx.repo, tip)?,
                    None => Vec::new(),
                };
                Some(stage_change_commits(
                    ctx.repo,
                    view.tip,
                    base_entries,
                    Some(manifest),
                    &[],
                )?)
            } else {
                view.tip
            };
            return sync::save_transaction(&ctx, view.tip, new_tip, Some(receipt), new_session);
        }

        // Stage one commit per change (plus a manifest metadata commit when
        // auto-initializing local-only storage), then the durable save
        // transaction: journal -> conditional ref move -> sidecar -> journal
        // removal.
        let base_entries = match &view.tip {
            Some(tip) => repo::leaf_entries(ctx.repo, tip)?,
            None => Vec::new(),
        };
        let staged = group_by_change(&added);
        let last = stage_change_commits(
            ctx.repo,
            view.tip,
            base_entries,
            auto_manifest.as_ref(),
            &staged,
        )?;
        sync::save_transaction(&ctx, view.tip, Some(last), Some(receipt), new_session)
    }

    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let repo_dir = self.repo_dir().to_path_buf();
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: &repo_dir,
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        sync::recovery(&mut ctx, sync::RecoveryMode::Local)?;
        let view = load_log(ctx.repo, &repo_dir)?;
        let doc = document_view(&view);
        let outcome = adapter_ops::lookup_change_from(&Some(doc), change)?;
        if outcome.is_some() {
            return Ok(outcome);
        }
        // Log-derived fallback (receipt lost in a crash window).
        let log_group: Vec<&Envelope> = view
            .events
            .iter()
            .filter(|e| e.change_id() == change.change_id)
            .collect();
        if log_group.is_empty() {
            return Ok(None);
        }
        let mut log_bytes: Vec<&[u8]> = log_group.iter().map(|e| e.canonical_bytes()).collect();
        log_bytes.sort();
        let mut change_bytes: Vec<Vec<u8>> = Vec::new();
        for entry in &change.events {
            change_bytes.push(Envelope::from_entry(entry)?.canonical_bytes().to_vec());
        }
        change_bytes.sort();
        let identical = log_bytes.len() == change_bytes.len()
            && log_bytes
                .iter()
                .zip(change_bytes.iter())
                .all(|(a, b)| *a == b.as_slice());
        Ok(Some(if identical {
            LookupOutcome::CommittedIdentical
        } else {
            LookupOutcome::CommittedDifferent
        }))
    }

    fn read_history(&self, scope: HistoryScope) -> Result<Vec<Envelope>, StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let repo_dir = self.repo_dir().to_path_buf();
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: &repo_dir,
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        sync::recovery(&mut ctx, sync::RecoveryMode::Local)?;
        let view = load_log(ctx.repo, &repo_dir)?;
        let doc = document_view(&view);
        Ok(adapter_ops::read_history_from(&Some(doc), scope))
    }

    fn sync(&self) -> Result<SyncReport, StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: self.repo_dir(),
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        sync::run_sync(&mut ctx)
    }

    fn export_group(&self, group_id: Uuid) -> Result<Vec<u8>, StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let repo_dir = self.repo_dir().to_path_buf();
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: &repo_dir,
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        sync::recovery(&mut ctx, sync::RecoveryMode::Local)?;
        let view = load_log(ctx.repo, &repo_dir)?;
        let doc = document_view(&view);
        adapter_ops::export_group_from(&Some(doc), group_id)
    }

    fn import_group(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let repo_dir = self.repo_dir().to_path_buf();
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: &repo_dir,
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        sync::recovery(&mut ctx, sync::RecoveryMode::Local)?;
        // An unresolved initialize journal blocks Group writes until
        // reconciled.
        if journal::read_initialize_journal(&repo_dir)?.is_some() {
            return Err(StorageError::Uncertain);
        }

        // The decoder rejects an empty events file (protocol case 133).
        let (_group_id, incoming) = borrowchecker_storage::transfer::decode_group_export(bytes)?;

        let view = load_log(ctx.repo, &repo_dir)?;
        let current_version = view.local.version;
        if expected_version != current_version {
            return Err(StorageError::VersionMismatch {
                expected: expected_version,
                actual: current_version,
            });
        }

        // Shared import gate (protocol section 8 steps 1-3): source structure
        // of the file and the local log, the candidate-union invariant, and
        // identity classification — all before the no-op return (a subset of
        // an existing change is IdConflict, not a no-op) and before core.
        let candidate = validate::validate_import_candidate(&view.events, &incoming)?;
        if candidate.added.is_empty() {
            return Ok(current_version);
        }

        // Core gate on the complete candidate before any mutation.
        adapter_ops::validate_candidate(&candidate.union, &self.reducer)?;

        let auto_manifest = if view.manifest.is_none() {
            if self.remote.is_some() {
                return Err(StorageError::InvalidData(
                    "dataset is not initialized; call initialize_dataset before importing into a bound store"
                        .to_string(),
                ));
            }
            Some(DatasetManifest::new())
        } else {
            None
        };

        let staged = group_by_change(&candidate.added);
        let base_entries = match &view.tip {
            Some(tip) => repo::leaf_entries(ctx.repo, tip)?,
            None => Vec::new(),
        };
        let last = stage_change_commits(
            ctx.repo,
            view.tip,
            base_entries,
            auto_manifest.as_ref(),
            &staged,
        )?;
        // Imports advance the same revision through the durable save
        // transaction (no receipt, session unchanged).
        sync::save_transaction(&ctx, view.tip, Some(last), None, view.local.session.clone())
    }

    fn backup_dataset(&self) -> Result<Vec<u8>, StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let repo_dir = self.repo_dir().to_path_buf();
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: &repo_dir,
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        sync::recovery(&mut ctx, sync::RecoveryMode::Local)?;
        let view = load_log(ctx.repo, &repo_dir)?;
        let doc = document_view(&view);
        adapter_ops::backup_dataset_from(&Some(doc))
    }

    fn restore_dataset(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let mut repo = self.repo.lock().expect("git storage lock");
        let repo_dir = self.repo_dir().to_path_buf();
        let mut ctx = sync::SyncCtx {
            repo: &mut repo,
            repo_dir: &repo_dir,
            remote: self.remote.as_ref(),
            creds: &self.config.credentials,
            home: self.config.home_dir.as_deref(),
            reducer: &self.reducer,
        };
        sync::recovery(&mut ctx, sync::RecoveryMode::Local)?;

        let view = load_log(ctx.repo, &repo_dir)?;
        // Restore only onto a pristine UNBOUND target: no log, no
        // device-local state, no accepted remote tip, and no persisted
        // binding or binding journal (protocol case 150).
        if view.tip.is_some()
            || !view.local.is_pristine()
            || view.accepted_tip.is_some()
            || journal::bound_url(&repo_dir)?.is_some()
            || journal::read_binding_journal(&repo_dir)?.is_some()
        {
            return Err(StorageError::InvalidData(
                "dataset restore requires a pristine unbound target".to_string(),
            ));
        }
        if expected_version != view.local.version {
            return Err(StorageError::VersionMismatch {
                expected: expected_version,
                actual: view.local.version,
            });
        }

        // The decoder rejects a zero-event backup.
        let (manifest, envelopes) = borrowchecker_storage::transfer::decode_dataset_backup(bytes)?;
        // The backup file standing alone: source structure, its own Group
        // invariant, then identity classification.
        let envelopes = validate::validate_snapshot(&envelopes)?;
        adapter_ops::validate_candidate(&envelopes, &self.reducer)?;

        // Prepared history from scratch: one commit per change, creation
        // changes first, each set ordered by shared `at` then `change_id`;
        // events within a change keep transfer-file order (`at`, then `id`).
        let staged = prepared_history(&envelopes);
        let last = stage_change_commits(ctx.repo, None, Vec::new(), Some(&manifest), &staged)?;
        sync::save_transaction(&ctx, None, Some(last), None, None)
    }

    fn clear(&self) -> Result<(), StorageError> {
        let _lock = store_lock::StoreLock::acquire(self.repo_dir())?;
        let dir = self.config.repo_dir.clone();
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StorageError::Io(e)),
        }
    }
}

/// Orders a restored backup's events into prepared-history changes: creation
/// changes (containing a `group.created`) first, then non-creation changes;
/// within each set by the change's shared `at` string, then `change_id`.
/// Events within a change keep their transfer-file order (`at`, then `id`).
fn prepared_history(envelopes: &[Envelope]) -> Vec<StagedChange> {
    let mut changes = group_by_change(envelopes);
    changes.sort_by(|a, b| {
        let a_creation = a
            .envelopes
            .iter()
            .any(|e| e.event_type() == validate::GROUP_CREATED_TYPE);
        let b_creation = b
            .envelopes
            .iter()
            .any(|e| e.event_type() == validate::GROUP_CREATED_TYPE);
        b_creation
            .cmp(&a_creation)
            .then_with(|| {
                let a_at = a
                    .envelopes
                    .first()
                    .map(|e| e.header().at.as_str())
                    .unwrap_or("");
                let b_at = b
                    .envelopes
                    .first()
                    .map(|e| e.header().at.as_str())
                    .unwrap_or("");
                a_at.cmp(b_at)
            })
            .then_with(|| a.change_id.cmp(&b.change_id))
    });
    changes
}
