//! Storage API for BorrowChecker.
//!
//! One object-safe trait, [`Storage`], covers the full backend contract:
//! load, commit (with expected-version checks and idempotent change IDs),
//! history reads, sync, explicit group/dataset transfer, and clear.
//!
//! **Uniform event-sourced paradigm**: every backend stores an append-only
//! event log plus committed change receipts. [`Document`] and [`Change`]
//! carry no state snapshot; `load()` always returns a materialized
//! [`VersionedState::state`], derived by folding the history through the
//! [`Reducer`] the adapter was constructed with.
//!
//! **Multi-group dataset**: every event envelope carries an explicit
//! `group_id`, `change_id`, `basis`, and `by` actor. Groups coexist in one
//! dataset; each Group has exactly one distinct `group.created` event.
//! Dataset-wide unique UUIDs identify events and changes.
//!
//! **Canonical wire format**: event envelopes serialize to a restricted
//! canonical JSON (objects, arrays, strings, booleans only — no numbers or
//! null) via [`canonical`] and [`envelope`]. Identity is SHA-256 over the
//! exact canonical bytes, never `DefaultHasher`.
//!
//! Adapters ship in peer crates: `borrowchecker-storage-json` (single JSON
//! file) and `borrowchecker-storage-git` (bare git repo of per-change files).
//! This crate provides the API, the shared [`adapter_ops`], structural
//! [`validate`] helpers, [`transfer`] codecs, and [`Memory`], the dep-free
//! in-memory test adapter. The shared contract suite lives in [`testing`]
//! behind the `testkit` feature so every adapter crate can run it.

pub mod canonical;
pub mod envelope;
mod memory;
pub mod timestamp;
pub mod transfer;
pub mod validate;

pub mod adapter_ops;
#[cfg(feature = "testkit")]
pub mod testing;

pub use envelope::Envelope;
pub use memory::Memory;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Bump on any incompatible change to the stored document schema, including
/// the envelope wire payloads: 4 = flat expense payload, 5 = nested `money`.
pub const STORAGE_FORMAT_VERSION: u32 = 5;

/// Wire format identifier for the root dataset manifest.
pub const DATASET_FORMAT: &str = "borrowchecker.dataset";
/// Wire version string for the root dataset manifest.
pub const DATASET_VERSION: &str = "1";
/// Wire format identifier for a single-Group export wrapper.
pub const GROUP_EXPORT_FORMAT: &str = "borrowchecker.group-export";
/// Wire format identifier for a whole-dataset backup wrapper.
pub const DATASET_BACKUP_FORMAT: &str = "borrowchecker.dataset-backup";
/// Wire version string for transfer wrappers.
pub const TRANSFER_VERSION: &str = "1";

fn default_format_version() -> u32 {
    STORAGE_FORMAT_VERSION
}

/// The result of folding a candidate history through a [`Reducer`]: the
/// materialized state plus the number of open record conflicts the domain
/// derived from that history. Storage gates publication on
/// `open_conflicts` (resolve-before-push: a conflicting branch is resolved
/// locally before it is ever pushed).
#[derive(Debug, Clone)]
pub struct Fold {
    pub state: serde_json::Value,
    pub open_conflicts: usize,
}

/// Folds persisted history into a materialized state value. Implemented by the
/// host (e.g. via the core's event replay); the storage crate itself stays
/// domain-agnostic and treats state as an opaque JSON value. Events arrive as
/// validated [`Envelope`]s: read the typed fields through [`Envelope::header`]
/// and the payload through [`Envelope::payload`].
pub type Reducer =
    Arc<dyn Fn(serde_json::Value, &[Envelope]) -> Result<Fold, String> + Send + Sync>;

/// The dataset identity manifest. Persisted at the root of every backend;
/// immutable once initialized. A manifest-only dataset (no events yet) is
/// valid; an uninitialized local cache has no manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetManifest {
    pub dataset_id: Uuid,
    pub format: String,
    pub version: String,
}

impl DatasetManifest {
    /// Creates a fresh manifest with a new random dataset UUID.
    pub fn new() -> Self {
        DatasetManifest {
            dataset_id: Uuid::new_v4(),
            format: DATASET_FORMAT.to_string(),
            version: DATASET_VERSION.to_string(),
        }
    }

    /// Validates the manifest's format and version strings.
    pub fn validate(&self) -> Result<(), StorageError> {
        if self.format != DATASET_FORMAT {
            return Err(StorageError::InvalidData(format!(
                "manifest format must be {DATASET_FORMAT:?}, found {:?}",
                self.format
            )));
        }
        if self.version != DATASET_VERSION {
            return Err(StorageError::InvalidData(format!(
                "manifest version must be {DATASET_VERSION:?}, found {:?}",
                self.version
            )));
        }
        Ok(())
    }
}

impl Default for DatasetManifest {
    fn default() -> Self {
        Self::new()
    }
}

/// The whole persisted document: an append-only event log with its version,
/// the committed change receipts (for idempotent retries), the dataset
/// manifest, and device-local session state. No state snapshot — state is
/// derived through the [`Reducer`] on every load. `session` is device-local
/// UI state: stored by local backends, kept out of any synced/exported form.
///
/// `history` holds validated [`Envelope`]s — the sole persisted event type.
/// Local JSON persistence writes each envelope as one JSON string containing
/// its exact canonical bytes (see [`adapter_ops::encode_local_document`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    pub version: u64,
    pub changes: Vec<CommittedChange>,
    pub history: Vec<Envelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<DatasetManifest>,
}

impl Document {
    pub fn empty() -> Self {
        Document {
            format_version: STORAGE_FORMAT_VERSION,
            version: 0,
            changes: Vec::new(),
            history: Vec::new(),
            session: None,
            manifest: None,
        }
    }

    /// Whether this document is pristine: no events, no receipts, no manifest.
    pub fn is_pristine(&self) -> bool {
        self.version == 0
            && self.changes.is_empty()
            && self.history.is_empty()
            && self.manifest.is_none()
    }
}

/// A durable receipt for a committed change. `content_hash` is the SHA-256
/// hex digest of the exact frozen operation identity: the change ID, the
/// complete unordered set of canonical event bytes, and the device-local
/// session. A retry matches only when the entire frozen identity matches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommittedChange {
    pub change_id: Uuid,
    pub content_hash: String,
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

/// The loaded state together with its version, the dataset manifest, and the
/// event IDs that are committed locally but not yet synced (empty for
/// local-only backends).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionedState {
    pub version: u64,
    pub state: serde_json::Value,
    pub pending: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<DatasetManifest>,
}

/// New-command input for a single event (the storage-level view of a domain
/// event envelope): identity, change and group scope, type, time, actor,
/// predecessor links, causal basis, correction target, and payload.
///
/// `HistoryEntry` is only the input side of [`Change::events`]: commit
/// validates and encodes each entry into an [`Envelope`], the sole persisted
/// event type; there is deliberately no conversion back from a persisted
/// envelope to a `HistoryEntry`. `event_type` maps to the wire key `"type"`.
/// Unknown envelope fields are retained in `unknown` and round-trip through
/// canonical encoding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: Uuid,
    pub change_id: Uuid,
    pub group_id: Uuid,
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload: serde_json::Value,
    pub at: String,
    /// UUID string, or the literal `"unknown"` for imported history.
    pub by: String,
    /// Same-record predecessor event IDs.
    pub previous: Vec<Uuid>,
    /// Sorted distinct same-Group change UUIDs: the maximal causal heads of
    /// the validated Group snapshot against which the command was prepared.
    pub basis: Vec<Uuid>,
    /// The corrected change UUID; omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrects: Option<Uuid>,
    /// Unknown envelope fields, preserved across serialization and transfers.
    #[serde(flatten)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

/// Scope for [`Storage::read_history`]. Record scope matches events in the
/// given Group whose payload directly names the record ID at the top level;
/// no recursive payload UUID matching is performed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryScope {
    All,
    Group(Uuid),
    Record { group_id: Uuid, record_id: Uuid },
}

/// Result of a [`Storage::sync`] call. Partial integration is retained and
/// reportable: `integrated` counts events actually added locally, `pending`
/// lists event IDs still awaiting push, and `failure` carries the error that
/// stopped the sync after any partial progress. `conflicts` is the number of
/// open record conflicts in the integrated log when the push was gated
/// (resolve-before-push); zero otherwise.
#[derive(Debug)]
pub struct SyncReport {
    pub integrated: usize,
    pub pushed: bool,
    pub pending: Vec<Uuid>,
    pub failure: Option<StorageError>,
    pub conflicts: usize,
}

/// Errors a storage adapter can return.
#[derive(Debug)]
pub enum StorageError {
    Io(std::io::Error),
    Corrupt(String),
    UnsupportedFormatVersion {
        found: u32,
    },
    /// The change was based on a stale expected_version.
    VersionMismatch {
        expected: u64,
        actual: u64,
    },
    /// Retained for shell compatibility with older storage builds. Storage
    /// itself now returns [`StorageError::IdConflict`] for a `change_id`
    /// committed with different content (protocol cases 3/19); the shell maps
    /// that commit-path conflict to its integrity-error recovery.
    DuplicateChange {
        change_id: Uuid,
        differing_content: bool,
    },
    /// Canonical wire data is malformed, noncanonical, or structurally invalid.
    InvalidData(String),
    /// Two distinct events or changes claim the same UUID with different content.
    IdConflict(String),
    /// The remote dataset identity differs from the local manifest.
    DatasetMismatch,
    /// The bound remote is uninitialized (no manifest) and ordinary sync
    /// refuses to publish to it: protocol section 7 — ordinary sync never
    /// initializes a repository. The explicit `initialize_dataset` flow is
    /// required before any publication.
    RemoteUninitialized,
    /// The remote history was rewritten; accepted ancestry no longer matches.
    RemoteRewritten,
    /// The remote moved during repeated sync attempts.
    RemoteBusy,
    /// The remote or core rejected the operation.
    Rejected(String),
    /// The outcome of a remote operation is unknown (e.g. lost reply).
    Uncertain,
    /// The remote host key changed.
    HostKeyChanged,
    /// The operation or format is not supported by this adapter.
    Unsupported(String),
    /// Authentication failed (bad key / token / credentials).
    Auth,
    /// Network or transport failure; the message preserves the cause.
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
            StorageError::InvalidData(msg) => write!(f, "invalid data: {msg}"),
            StorageError::IdConflict(msg) => write!(f, "identity conflict: {msg}"),
            StorageError::DatasetMismatch => write!(f, "dataset identity mismatch"),
            StorageError::RemoteUninitialized => write!(
                f,
                "remote is uninitialized; explicit dataset initialization is required before sync can publish"
            ),
            StorageError::RemoteRewritten => write!(f, "remote history was rewritten"),
            StorageError::RemoteBusy => write!(f, "remote busy: moved during sync retries"),
            StorageError::Rejected(msg) => write!(f, "rejected: {msg}"),
            StorageError::Uncertain => write!(f, "operation outcome uncertain"),
            StorageError::HostKeyChanged => write!(f, "remote host key changed"),
            StorageError::Unsupported(msg) => write!(f, "unsupported: {msg}"),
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

/// The full backend contract. Implementations must keep the event log, the
/// committed change receipts, and the dataset manifest together in one atomic
/// commit. All methods are object-safe.
/// Storage adapters are shared with the sync worker thread, so they must be
/// `Send + Sync` (the shell holds them as `Arc<dyn Storage>`).
pub trait Storage: Send + Sync {
    /// Load the persisted state, if any. `state` is always materialized through
    /// the adapter's [`Reducer`]; `pending` lists event IDs committed locally
    /// but not yet pushed (empty for local-only backends).
    fn load(&self) -> Result<Option<VersionedState>, StorageError>;

    /// Commit a change atomically. Returns the new version.
    ///
    /// Retrying a `change_id` with identical frozen content (events and
    /// session) is a safe no-op; retrying with different content is rejected.
    /// Append enforces structural and identity rules but does not re-run the
    /// [`Reducer`] as command validation — the command was already validated
    /// by the core before reaching storage.
    fn commit(&self, change: &Change) -> Result<u64, StorageError>;

    /// Look up a durable change receipt and verify it against the exact frozen
    /// content. Session-only changes (empty event lists) are included.
    ///
    /// The original change is required because a bare ID cannot distinguish an
    /// identical committed retry from a content-integrity failure.
    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError>;

    /// The authoritative storage version, including when no document exists.
    fn current_version(&self) -> Result<u64, StorageError> {
        Ok(self.load()?.map_or(0, |loaded| loaded.version))
    }

    /// Read history envelopes, optionally scoped to a Group or record.
    fn read_history(&self, scope: HistoryScope) -> Result<Vec<Envelope>, StorageError>;

    /// Synchronize with the remote, if any. Invokes the [`Reducer`] on the
    /// complete candidate union BEFORE any ref mutation. Local-only adapters
    /// have no remote and report no progress.
    ///
    /// There is deliberately no public ungated push/integrate API.
    fn sync(&self) -> Result<SyncReport, StorageError>;

    /// Export one complete Group as canonical bytes. The wrapper carries no
    /// dataset ID. Rejects uninitialized storage and Groups with no events.
    fn export_group(&self, group_id: Uuid) -> Result<Vec<u8>, StorageError>;

    /// Import a Group export, validating the complete candidate union through
    /// the [`Reducer`] before mutation. Preserves the target manifest, retains
    /// exact bytes and IDs, and does not sync. Returns the new version.
    fn import_group(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError>;

    /// Back up the whole dataset (manifest and all Groups) as canonical bytes.
    /// Excludes session, credentials, and journals. Rejects uninitialized
    /// storage and datasets with no events (a manifest-only dataset loads
    /// fine but its backup is `InvalidData`, protocol case 149).
    fn backup_dataset(&self) -> Result<Vec<u8>, StorageError>;

    /// Restore a dataset backup onto a pristine unbound target, preserving
    /// manifest identity. Returns the new version.
    fn restore_dataset(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError>;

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
    fn read_history(&self, scope: HistoryScope) -> Result<Vec<Envelope>, StorageError> {
        (**self).read_history(scope)
    }
    fn sync(&self) -> Result<SyncReport, StorageError> {
        (**self).sync()
    }
    fn export_group(&self, group_id: Uuid) -> Result<Vec<u8>, StorageError> {
        (**self).export_group(group_id)
    }
    fn import_group(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        (**self).import_group(bytes, expected_version)
    }
    fn backup_dataset(&self) -> Result<Vec<u8>, StorageError> {
        (**self).backup_dataset()
    }
    fn restore_dataset(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        (**self).restore_dataset(bytes, expected_version)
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
    fn read_history(&self, scope: HistoryScope) -> Result<Vec<Envelope>, StorageError> {
        (**self).read_history(scope)
    }
    fn sync(&self) -> Result<SyncReport, StorageError> {
        (**self).sync()
    }
    fn export_group(&self, group_id: Uuid) -> Result<Vec<u8>, StorageError> {
        (**self).export_group(group_id)
    }
    fn import_group(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        (**self).import_group(bytes, expected_version)
    }
    fn backup_dataset(&self) -> Result<Vec<u8>, StorageError> {
        (**self).backup_dataset()
    }
    fn restore_dataset(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        (**self).restore_dataset(bytes, expected_version)
    }
    fn clear(&self) -> Result<(), StorageError> {
        (**self).clear()
    }
}
