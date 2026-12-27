//! Shared, pure storage operations for adapter implementors (peer crates such
//! as `storage-json` and `storage-git`). Keeping them here guarantees that
//! idempotency hashes, format validation and history reads behave identically
//! across backends — including after an export/import hop.

use crate::{
    Change, CommittedChange, Document, HistoryEntry, HistoryScope, LookupOutcome, Reducer,
    StorageError, STORAGE_FORMAT_VERSION,
};
use uuid::Uuid;

pub fn validate_format_value(value: &serde_json::Value) -> Result<(), StorageError> {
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

pub fn validate_format(document: &Document) -> Result<(), StorageError> {
    if document.format_version != STORAGE_FORMAT_VERSION {
        return Err(StorageError::UnsupportedFormatVersion {
            found: document.format_version,
        });
    }
    Ok(())
}

/// Shared commit logic used by every adapter: idempotent change IDs,
/// expected-version check, atomic append of the change record and its events.
pub fn apply_commit(doc: &mut Option<Document>, change: &Change) -> Result<u64, StorageError> {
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
    if change.session.is_some() {
        d.session = change.session.clone();
    }
    Ok(d.version)
}

/// Content hash for committed-change idempotency. Must stay stable across
/// backends so an exported change still matches after import elsewhere.
pub fn hash_content(change: &Change) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    change.change_id.hash(&mut h);
    serde_json::to_string(&change.events).expect("events are serializable").hash(&mut h);
    // Session is device-local and deliberately not hashed: it never participates
    // in durable change identity (and is absent from synced change files).
    h.finish()
}

/// Shared committed-change lookup used by every adapter.
pub fn lookup_change_from(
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
pub fn read_history_from(doc: &Option<Document>, scope: HistoryScope) -> Vec<HistoryEntry> {
    let Some(d) = doc else { return Vec::new() };
    d.history
        .iter()
        .filter(|e| match scope {
            HistoryScope::All => true,
            HistoryScope::Ledger(id) | HistoryScope::Record(id) => payload_refers_to(&e.payload, id),
        })
        .cloned()
        .collect()
}

/// Whether a history payload references the given record/ledger ID anywhere.
pub fn payload_refers_to(payload: &serde_json::Value, id: Uuid) -> bool {
    let needle = id.to_string();
    match payload {
        serde_json::Value::Object(map) => map
            .values()
            .any(|v| v.as_str() == Some(needle.as_str()) || payload_refers_to(v, id)),
        serde_json::Value::Array(arr) => arr.iter().any(|v| payload_refers_to(v, id)),
        _ => false,
    }
}

/// Materialize the state value of a document by folding its history through the
/// adapter's reducer, then overlaying the device-local session. `None` document
/// (empty storage) materializes to Null.
pub fn materialize(
    doc: &Option<Document>,
    reducer: &Reducer,
) -> Result<serde_json::Value, StorageError> {
    let Some(d) = doc else {
        return Ok(serde_json::Value::Null);
    };
    validate_format(d)?;
    let mut state = reducer(serde_json::Value::Null, &d.history).map_err(StorageError::Corrupt)?;
    if let Some(session) = &d.session {
        if !state.is_object() {
            state = serde_json::json!({});
        }
        state
            .as_object_mut()
            .expect("state is an object")
            .insert("session".to_string(), session.clone());
    }
    Ok(state)
}

/// Strip device-local data (session) from an exported document so backups and
/// backend migrations never carry UI state across devices.
pub fn exportable(doc: &Document) -> Document {
    let mut stripped = doc.clone();
    stripped.session = None;
    stripped
}

/// Pending list for local-only backends: nothing is ever unsynced.
pub fn no_pending() -> Vec<Uuid> {
    Vec::new()
}
