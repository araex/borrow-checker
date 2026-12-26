//! Storage API for BorrowChecker.
//!
//! One trait, [`Storage`], covers the full backend contract from
//! `docs/architecture.md`: load, commit (with expected-version checks and
//! idempotent change IDs), history reads, pull/push and export/import — so a
//! future git backend can slot in later without API changes.
//!
//! Two adapters ship today:
//!
//! - [`JsonFile`] — the single-device MVP backend: one JSON document on disk,
//!   written atomically (temp file + rename). `pull`/`push` are honest no-ops
//!   (nothing remote), `export`/`import` move the whole document.
//! - [`Memory`] — the in-memory adapter, used as the test adapter.
//!
//! The crate is domain-agnostic: application state travels as
//! [`serde_json::Value`]; the shell (and core tests) serialize their model.

mod json;
mod memory;

pub use json::JsonFile;
pub use memory::Memory;

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const STORAGE_FORMAT_VERSION: u32 = 1;

fn default_format_version() -> u32 {
    STORAGE_FORMAT_VERSION
}

/// The whole persisted document: current state with its version, the
/// committed change IDs (for idempotent retries) and the event history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    pub version: u64,
    pub changes: Vec<CommittedChange>,
    pub state: serde_json::Value,
    pub history: Vec<HistoryEntry>,
}

impl Document {
    pub fn empty() -> Self {
        Document {
            format_version: STORAGE_FORMAT_VERSION,
            version: 0,
            changes: Vec::new(),
            state: serde_json::Value::Null,
            history: Vec::new(),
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

/// A single commit request: save `state` and append `events`, based on
/// `expected_version`. `change_id` makes retries safe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Change {
    pub change_id: Uuid,
    pub expected_version: u64,
    pub state: serde_json::Value,
    pub events: Vec<HistoryEntry>,
}

/// The persisted state together with its version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionedState {
    pub version: u64,
    pub state: serde_json::Value,
}

/// One persisted history entry (the storage-level view of a domain event
/// envelope): identity, type, time, actor, predecessor links and payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: Uuid,
    pub event_type: String,
    pub at: String,
    pub by: Uuid,
    pub previous: Vec<Uuid>,
    pub payload: serde_json::Value,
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
        }
    }
}

impl std::error::Error for StorageError {}

impl From<std::io::Error> for StorageError {
    fn from(e: std::io::Error) -> Self {
        StorageError::Io(e)
    }
}

/// The full backend contract. Implementations must keep data, history and
/// pending-sync bookkeeping together in one commit.
pub trait Storage {
    /// Load the persisted state, if any.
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

pub(crate) fn validate_format_value(value: &serde_json::Value) -> Result<(), StorageError> {
    let found = match value.get("format_version") {
        Some(version) => version
            .as_u64()
            .ok_or_else(|| StorageError::Corrupt("invalid storage format_version".to_string()))?,
        None => u64::from(STORAGE_FORMAT_VERSION),
    };
    if found == u64::from(STORAGE_FORMAT_VERSION) {
        return Ok(());
    }
    Err(StorageError::UnsupportedFormatVersion {
        found: u32::try_from(found).unwrap_or(u32::MAX),
    })
}

pub(crate) fn validate_format(document: &Document) -> Result<(), StorageError> {
    if document.format_version != STORAGE_FORMAT_VERSION {
        return Err(StorageError::UnsupportedFormatVersion {
            found: document.format_version,
        });
    }
    Ok(())
}

/// Shared commit logic used by every adapter.
fn apply_commit(doc: &mut Option<Document>, change: &Change) -> Result<u64, StorageError> {
    if let Some(document) = doc.as_ref() {
        validate_format(document)?;
    }
    let content_hash = hash_content(change);
    let current_version = doc.as_ref().map_or(0, |d| d.version);

    if let Some(existing) = doc
        .as_ref()
        .and_then(|d| d.changes.iter().find(|c| c.change_id == change.change_id))
    {
        return if existing.content_hash == content_hash {
            // Safe retry of the same change: nothing to do.
            Ok(current_version)
        } else {
            Err(StorageError::DuplicateChange {
                change_id: change.change_id,
                differing_content: true,
            })
        };
    }

    if change.expected_version != current_version {
        return Err(StorageError::VersionMismatch {
            expected: change.expected_version,
            actual: current_version,
        });
    }

    let d = doc.get_or_insert_with(Document::empty);
    d.version += 1;
    d.changes.push(CommittedChange {
        change_id: change.change_id,
        content_hash,
    });
    d.history.extend(change.events.iter().cloned());
    d.state = change.state.clone();
    Ok(d.version)
}

fn hash_content(change: &Change) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    change.change_id.hash(&mut h);
    serde_json::to_string(&(&change.state, &change.events))
        .expect("state and events are serializable")
        .hash(&mut h);
    h.finish()
}

/// Shared committed-change lookup used by every adapter.
fn lookup_change_from(
    doc: &Option<Document>,
    change: &Change,
) -> Result<Option<LookupOutcome>, StorageError> {
    if let Some(document) = doc.as_ref() {
        validate_format(document)?;
    }
    let content_hash = hash_content(change);
    Ok(doc
        .as_ref()
        .and_then(|document| {
            document
                .changes
                .iter()
                .find(|committed| committed.change_id == change.change_id)
        })
        .map(|committed| {
            if committed.content_hash == content_hash {
                LookupOutcome::CommittedIdentical
            } else {
                LookupOutcome::CommittedDifferent
            }
        }))
}

/// Shared history read used by every adapter.
fn read_history_from(doc: &Option<Document>, scope: HistoryScope) -> Vec<HistoryEntry> {
    let Some(d) = doc else { return Vec::new() };
    d.history
        .iter()
        .filter(|e| match scope {
            HistoryScope::All => true,
            HistoryScope::Ledger(id) | HistoryScope::Record(id) => {
                payload_refers_to(&e.payload, id)
            }
        })
        .cloned()
        .collect()
}

/// Whether a history payload references the given record/ledger ID anywhere.
fn payload_refers_to(payload: &serde_json::Value, id: Uuid) -> bool {
    let needle = id.to_string();
    match payload {
        serde_json::Value::Object(map) => map
            .values()
            .any(|v| v.as_str() == Some(needle.as_str()) || payload_refers_to(v, id)),
        serde_json::Value::Array(arr) => arr.iter().any(|v| payload_refers_to(v, id)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: Uuid, event_type: &str, ledger_id: Option<Uuid>) -> HistoryEntry {
        let payload = match ledger_id {
            Some(l) => serde_json::json!({ "ledger_id": l }),
            None => serde_json::json!({ "note": "no ledger" }),
        };
        HistoryEntry {
            id,
            event_type: event_type.to_string(),
            at: "2025-01-01T00:00:00Z".to_string(),
            by: Uuid::new_v4(),
            previous: Vec::new(),
            payload,
        }
    }

    fn change(change_id: Uuid, expected_version: u64, n: u64, events: Vec<HistoryEntry>) -> Change {
        Change {
            change_id,
            expected_version,
            state: serde_json::json!({ "n": n }),
            events,
        }
    }

    /// The shared contract every adapter must satisfy
    /// (cf. the history cases in docs/architecture.md).
    fn exercise_contract<S: Storage>(s: &S) {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let ledger = Uuid::new_v4();

        // Empty storage loads as None.
        assert!(s.load().unwrap().is_none());
        assert!(s.read_history(HistoryScope::All).unwrap().is_empty());

        // First commit on expected version 0.
        let first_events = vec![entry(Uuid::new_v4(), "expense.created", Some(ledger))];
        let v1 = s.commit(&change(a, 0, 1, first_events.clone())).unwrap();
        assert_eq!(v1, 1);

        // State round-trips with its version.
        let loaded = s.load().unwrap().expect("state after first commit");
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.state, serde_json::json!({ "n": 1 }));

        // Retrying the same change ID with the same content is a safe no-op.
        let v = s.commit(&change(a, 1, 1, first_events)).unwrap();
        assert_eq!(v, 1, "retry must not bump the version");
        assert_eq!(s.read_history(HistoryScope::All).unwrap().len(), 1);

        // Retrying the same change ID with different content is rejected.
        let err = s.commit(&change(a, 1, 999, vec![])).unwrap_err();
        assert!(matches!(
            err,
            StorageError::DuplicateChange {
                differing_content: true,
                ..
            }
        ));

        // A commit based on a stale version is rejected.
        let err = s.commit(&change(b, 5, 2, vec![])).unwrap_err();
        assert!(matches!(
            err,
            StorageError::VersionMismatch {
                expected: 5,
                actual: 1
            }
        ));

        // A correct follow-up commit succeeds and appends history.
        let v2 = s
            .commit(&change(
                b,
                1,
                2,
                vec![entry(Uuid::new_v4(), "expense.updated", Some(ledger))],
            ))
            .unwrap();
        assert_eq!(v2, 2);
        assert_eq!(s.read_history(HistoryScope::All).unwrap().len(), 2);
        assert_eq!(
            s.read_history(HistoryScope::Ledger(ledger)).unwrap().len(),
            2
        );
        assert_eq!(
            s.read_history(HistoryScope::Ledger(Uuid::new_v4()))
                .unwrap()
                .len(),
            0
        );

        // Local-only adapters: pull/push report "nothing remote".
        assert_eq!(
            s.pull().unwrap(),
            PullResult {
                remote_changed: false
            }
        );
        assert_eq!(s.push().unwrap(), PushResult { pushed: false });
    }

    /// Committed-change lookup covers absent, identical and different content,
    /// including session-only changes and an ambiguous-ack retry.
    fn exercise_lookup_contract<S: Storage>(s: &S) -> (Change, Change) {
        let change_id = Uuid::new_v4();
        let original = change(
            change_id,
            0,
            1,
            vec![entry(Uuid::new_v4(), "expense.created", None)],
        );
        assert_eq!(s.current_version().unwrap(), 0);
        assert_eq!(s.lookup_change(&original).unwrap(), None);

        assert_eq!(s.commit(&original).unwrap(), 1);
        assert_eq!(
            s.lookup_change(&original).unwrap(),
            Some(LookupOutcome::CommittedIdentical)
        );
        assert_eq!(
            s.lookup_change(&change(change_id, 0, 999, vec![])).unwrap(),
            Some(LookupOutcome::CommittedDifferent)
        );

        // A lost acknowledgment can be retried without another version bump.
        assert_eq!(s.commit(&original).unwrap(), 1);
        assert_eq!(s.current_version().unwrap(), 1);

        // Empty event lists are committed changes too, not lookup misses.
        let session_only = change(Uuid::new_v4(), 1, 2, vec![]);
        assert_eq!(s.commit(&session_only).unwrap(), 2);
        assert_eq!(
            s.lookup_change(&session_only).unwrap(),
            Some(LookupOutcome::CommittedIdentical)
        );
        assert_eq!(s.current_version().unwrap(), 2);
        (original, session_only)
    }

    /// Export → import into a fresh adapter preserves state and history.
    fn exercise_export_import<S: Storage>(
        make: impl FnOnce() -> S,
        make_fresh: impl FnOnce() -> S,
    ) {
        let s = make();
        let a = Uuid::new_v4();
        s.commit(&change(
            a,
            0,
            7,
            vec![entry(Uuid::new_v4(), "ledger.created", None)],
        ))
        .unwrap();

        let exported = s.export().unwrap();
        let fresh = make_fresh();
        fresh.import(exported).unwrap();
        let loaded = fresh.load().unwrap().expect("state after import");
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.state, serde_json::json!({ "n": 7 }));
        assert_eq!(fresh.read_history(HistoryScope::All).unwrap().len(), 1);
    }

    #[test]
    fn memory_adapter_satisfies_contract() {
        exercise_contract(&Memory::new());
        exercise_export_import(Memory::new, Memory::new);
    }

    #[test]
    fn json_file_adapter_satisfies_contract() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-storage-test-{}", Uuid::new_v4()));
        let path = dir.join("state.json");
        let export_path = dir.join("export.json");
        exercise_contract(&JsonFile::new(&path));
        exercise_export_import(
            || JsonFile::new(&export_path),
            || JsonFile::new(dir.join("import.json")),
        );
        // Importing corrupt data is rejected.
        let err = JsonFile::new(&path)
            .import(serde_json::json!({ "nope": true }))
            .unwrap_err();
        assert!(matches!(err, StorageError::Corrupt(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_committed_change_lookup_contract() {
        exercise_lookup_contract(&Memory::new());
    }

    #[test]
    fn json_committed_change_lookup_contract_survives_restart() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-lookup-test-{}", Uuid::new_v4()));
        let path = dir.join("state.json");
        let storage = JsonFile::new(&path);
        let (original, session_only) = exercise_lookup_contract(&storage);

        let restarted = JsonFile::new(&path);
        assert_eq!(restarted.current_version().unwrap(), 2);
        assert_eq!(
            restarted.lookup_change(&original).unwrap(),
            Some(LookupOutcome::CommittedIdentical)
        );
        assert_eq!(
            restarted.lookup_change(&session_only).unwrap(),
            Some(LookupOutcome::CommittedIdentical)
        );
        assert_eq!(restarted.commit(&original).unwrap(), 2);
        assert_eq!(restarted.current_version().unwrap(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_version_defaults_to_one_and_future_versions_are_rejected() {
        let document = Document::empty();
        let mut json = serde_json::to_value(&document).unwrap();
        assert_eq!(json["format_version"], 1);
        json.as_object_mut().unwrap().remove("format_version");
        let memory = Memory::new();
        memory.import(json.clone()).unwrap();
        assert_eq!(memory.load().unwrap().unwrap().version, 0);

        json["format_version"] = serde_json::json!(STORAGE_FORMAT_VERSION + 1);
        let error = Memory::new().import(json).unwrap_err();
        assert!(matches!(
            error,
            StorageError::UnsupportedFormatVersion { found: 2 }
        ));
    }

    #[test]
    fn json_identical_retry_returns_before_rewriting_the_file() {
        let dir = std::env::temp_dir().join(format!("borrowchecker-noop-test-{}", Uuid::new_v4()));
        let path = dir.join("state.json");
        let storage = JsonFile::new(&path);
        let change = change(Uuid::new_v4(), 0, 1, vec![]);
        assert_eq!(storage.commit(&change).unwrap(), 1);

        // write_doc uses this path for its temporary file. If the identical
        // retry attempted a write, creating the temp file would fail here.
        let temporary = path.with_extension("tmp");
        std::fs::create_dir(&temporary).unwrap();
        assert_eq!(storage.commit(&change).unwrap(), 1);
        assert!(temporary.is_dir());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_version_is_checked_before_document_schema() {
        let future = serde_json::json!({
            "format_version": 99,
            "garbage": { "unknown_future_field": true }
        });
        let error = Memory::new().import(future.clone()).unwrap_err();
        assert!(matches!(
            error,
            StorageError::UnsupportedFormatVersion { found: 99 }
        ));

        let dir =
            std::env::temp_dir().join(format!("borrowchecker-schema-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        std::fs::write(&path, serde_json::to_vec(&future).unwrap()).unwrap();
        let error = JsonFile::new(&path).load().unwrap_err();
        assert!(matches!(
            error,
            StorageError::UnsupportedFormatVersion { found: 99 }
        ));

        std::fs::write(&path, b"{").unwrap();
        assert!(matches!(
            JsonFile::new(&path).load().unwrap_err(),
            StorageError::Corrupt(_)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
