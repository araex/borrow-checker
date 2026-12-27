//! Storage API for BorrowChecker.
//!
//! One trait, [`Storage`], covers the full backend contract from
//! `docs/architecture.md`: load, commit (with expected-version checks and
//! idempotent change IDs), history reads, pull/push and export/import.
//!
//! **Uniform event-sourced paradigm** (see
//! `docs/spec/working/git-storage-adapter-design.md`): every backend stores an
//! append-only event log plus committed change IDs. [`Document`] and [`Change`]
//! carry no state snapshot; `load()` always returns a materialized
//! [`VersionedState::state`], derived by folding the history through the
//! [`Reducer`] the adapter was constructed with. That keeps very different
//! backends (single JSON file, distributed git repo, …) interchangeable behind
//! one contract: the core and shell never see backend-specific shapes.
//!
//! Adapters ship in peer crates: `borrowchecker-storage-json` (single JSON
//! file) and `borrowchecker-storage-git` (bare git repo of per-change files).
//! This crate provides the API, the shared [`adapter_ops`], and [`Memory`], the
//! dep-free in-memory test adapter. The shared contract suite lives in
//! [`testing`] behind the `testkit` feature so every adapter crate can run it.

mod memory;

pub mod adapter_ops;
#[cfg(feature = "testkit")]
pub mod testing;

pub use memory::Memory;

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const STORAGE_FORMAT_VERSION: u32 = 2;

fn default_format_version() -> u32 {
    STORAGE_FORMAT_VERSION
}

/// Folds persisted history into a materialized state value. Implemented by the
/// host (e.g. via the core's event replay); the storage crate itself stays
/// domain-agnostic and treats state as an opaque JSON value.
pub type Reducer = Arc<dyn Fn(serde_json::Value, &[HistoryEntry]) -> Result<serde_json::Value, String> + Send + Sync>;

/// The whole persisted document: an append-only event log with its version and
/// the committed change IDs (for idempotent retries). No state snapshot — state
/// is derived through the [`Reducer`] on every load. `session` is device-local
/// UI state (selected identity, current ledger, screen): stored by local
/// backends, kept out of any synced/exported form.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    pub version: u64,
    pub changes: Vec<CommittedChange>,
    pub history: Vec<HistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<serde_json::Value>,
}

impl Document {
    pub fn empty() -> Self {
        Document {
            format_version: STORAGE_FORMAT_VERSION,
            version: 0,
            changes: Vec::new(),
            history: Vec::new(),
            session: None,
        }
    }
}

/// A change ID that was already committed, with a hash of its content so a
/// retry with *changed* content under the same ID can be rejected.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommittedChange {
    pub change_id: Uuid,
    pub content_hash: u64,
}

/// The result of looking up a committed change and comparing its content with
/// the frozen change being recovered. `Ok(None)` means the change is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupOutcome {
    CommittedIdentical,
    CommittedDifferent,
}

/// A single commit request: append `events`, based on `expected_version`.
/// `change_id` makes retries safe. There is deliberately no state field — the
/// new state is the history folded through the [`Reducer`]. `session` carries
/// the device-local UI state alongside (never synced or exported).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Change {
    pub change_id: Uuid,
    pub expected_version: u64,
    pub events: Vec<HistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<serde_json::Value>,
}

/// The loaded state together with its version and the change IDs that are
/// committed locally but not yet synced (empty for local-only backends).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionedState {
    pub version: u64,
    pub state: serde_json::Value,
    pub pending: Vec<Uuid>,
}

/// One persisted history entry (the storage-level view of a domain event
/// envelope): identity, type, time, actor, predecessor links and payload.
/// `change_id` groups entries into the change (commit) that produced them, so
/// per-change backends (git) can split the log back into change files on
/// import.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: Uuid,
    pub event_type: String,
    pub at: String,
    pub by: Uuid,
    pub previous: Vec<Uuid>,
    pub payload: serde_json::Value,
    #[serde(default = "uuid::Uuid::nil")]
    pub change_id: Uuid,
}

/// Scope for [`Storage::read_history`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryScope {
    All,
    Ledger(Uuid),
    Record(Uuid),
}

/// Result of a pull: whether the remote changed anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PullResult {
    pub remote_changed: bool,
}

/// Result of a push: whether local changes were pushed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushResult {
    pub pushed: bool,
}

/// Errors a storage adapter can return.
#[derive(Debug)]
pub enum StorageError {
    Io(std::io::Error),
    Corrupt(String),
    UnsupportedFormatVersion {
        found: u32,
    },
    VersionMismatch {
        expected: u64,
        actual: u64,
    },
    DuplicateChange {
        change_id: Uuid,
        differing_content: bool,
    },
    /// Push was rejected because the remote moved (non-fast-forward); pull first.
    PushRejected,
    /// Authentication failed (bad key / token / credentials).
    Auth,
    /// Network or transport failure.
    Network(String),
    /// Clone/init of a remote repository failed.
    Clone(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StorageError::Io(e) => write!(f, "I/O error: {e}"),
            StorageError::Corrupt(msg) => write!(f, "corrupt storage data: {msg}"),
            StorageError::UnsupportedFormatVersion { found } => {
                write!(f, "unsupported storage format version {found}")
            }
            StorageError::VersionMismatch { expected, actual } => write!(
                f,
                "version mismatch: change based on v{expected} but storage is at v{actual}"
            ),
            StorageError::DuplicateChange {
                change_id,
                differing_content,
            } => {
                if *differing_content {
                    write!(
                        f,
                        "change {change_id} already committed with different content"
                    )
                } else {
                    write!(f, "change {change_id} already committed")
                }
            }
            StorageError::PushRejected => {
                write!(f, "push rejected: the remote has newer changes, pull first")
            }
            StorageError::Auth => write!(f, "authentication failed"),
            StorageError::Network(msg) => write!(f, "network error: {msg}"),
            StorageError::Clone(msg) => write!(f, "clone/init failed: {msg}"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<std::io::Error> for StorageError {
    fn from(e: std::io::Error) -> Self {
        StorageError::Io(e)
    }
}

/// The full backend contract. Implementations must keep the event log and the
/// committed change IDs together in one atomic commit.
pub trait Storage {
    /// Load the persisted state, if any. `state` is always materialized through
    /// the adapter's [`Reducer`]; `pending` lists change IDs committed locally
    /// but not yet pushed (empty for local-only backends).
    fn load(&self) -> Result<Option<VersionedState>, StorageError>;

    /// Commit a change atomically. Returns the new version.
    ///
    /// Retrying a `change_id` with identical content is a safe no-op;
    /// retrying with different content is rejected.
    fn commit(&self, change: &Change) -> Result<u64, StorageError>;

    /// Look up a durable change ID and verify it against the exact frozen
    /// content. Session-only changes (empty event lists) are included.
    ///
    /// The original change is required because a bare ID cannot distinguish an
    /// identical committed retry from a content-integrity failure.
    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError>;

    /// The authoritative storage version, including when no document exists.
    fn current_version(&self) -> Result<u64, StorageError> {
        Ok(self.load()?.map_or(0, |loaded| loaded.version))
    }

    /// Read history entries, optionally scoped to a ledger or record.
    fn read_history(&self, scope: HistoryScope) -> Result<Vec<HistoryEntry>, StorageError>;

    /// Pull remote changes. The local-only adapters have no remote.
    fn pull(&self) -> Result<PullResult, StorageError>;

    /// Push queued local changes. The local-only adapters have no remote.
    fn push(&self) -> Result<PushResult, StorageError>;

    /// Export the whole document (for migrating to another backend).
    fn export(&self) -> Result<serde_json::Value, StorageError>;

    /// Import a previously exported document, replacing local data.
    fn import(&self, data: serde_json::Value) -> Result<(), StorageError>;

    /// Delete all local data (fresh start).
    fn clear(&self) -> Result<(), StorageError>;
}

/// Shared ownership of a storage backend is itself a storage backend.
impl<T: Storage + ?Sized> Storage for Arc<T> {
    fn load(&self) -> Result<Option<VersionedState>, StorageError> {
        (**self).load()
    }
    fn commit(&self, change: &Change) -> Result<u64, StorageError> {
        (**self).commit(change)
    }
    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError> {
        (**self).lookup_change(change)
    }
    fn read_history(&self, scope: HistoryScope) -> Result<Vec<HistoryEntry>, StorageError> {
        (**self).read_history(scope)
    }
    fn pull(&self) -> Result<PullResult, StorageError> {
        (**self).pull()
    }
    fn push(&self) -> Result<PushResult, StorageError> {
        (**self).push()
    }
    fn export(&self) -> Result<serde_json::Value, StorageError> {
        (**self).export()
    }
    fn import(&self, data: serde_json::Value) -> Result<(), StorageError> {
        (**self).import(data)
    }
    fn clear(&self) -> Result<(), StorageError> {
        (**self).clear()
    }
}

/// References to a storage backend are themselves a storage backend.
impl<T: Storage + ?Sized> Storage for &T {
    fn load(&self) -> Result<Option<VersionedState>, StorageError> {
        (**self).load()
    }
    fn commit(&self, change: &Change) -> Result<u64, StorageError> {
        (**self).commit(change)
    }
    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError> {
        (**self).lookup_change(change)
    }
    fn read_history(&self, scope: HistoryScope) -> Result<Vec<HistoryEntry>, StorageError> {
        (**self).read_history(scope)
    }
    fn pull(&self) -> Result<PullResult, StorageError> {
        (**self).pull()
    }
    fn push(&self) -> Result<PushResult, StorageError> {
        (**self).push()
    }
    fn export(&self) -> Result<serde_json::Value, StorageError> {
        (**self).export()
    }
    fn import(&self, data: serde_json::Value) -> Result<(), StorageError> {
        (**self).import(data)
    }
    fn clear(&self) -> Result<(), StorageError> {
        (**self).clear()
    }
}
