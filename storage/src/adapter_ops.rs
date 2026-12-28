//! Shared, pure storage operations for adapter implementors (peer crates such
//! as `storage-json` and `storage-git`). Keeping them here guarantees that
//! receipt identity, format validation, history reads, structural checks, and
//! transfer codecs behave identically across backends.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::canonical::CanonicalValueRef;
use crate::envelope::Envelope;
use crate::validate;
use crate::{
    Change, CommittedChange, DATASET_FORMAT, DATASET_VERSION, DatasetManifest, Document,
    HistoryEntry, HistoryScope, LookupOutcome, Reducer, STORAGE_FORMAT_VERSION, StorageError,
    VersionedState,
};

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

/// Serializes a document for local JSON-file persistence. Each history
/// envelope is written as one JSON string holding its exact canonical UTF-8
/// bytes, final LF included.
pub fn encode_local_document(doc: &Document) -> Result<Vec<u8>, StorageError> {
    serde_json::to_vec_pretty(doc).map_err(|e| StorageError::Corrupt(e.to_string()))
}

/// Decodes a local JSON-file document.
///
/// Error mapping is deliberate: JSON syntax and schema corruption is
/// `Corrupt`, a future `format_version` is `UnsupportedFormatVersion`
/// (rejected before the schema is inspected), and a history string that
/// fails canonical envelope validation stays `InvalidData` — validation
/// failures are never remapped to `Corrupt`.
pub fn decode_local_document(bytes: &[u8]) -> Result<Document, StorageError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| StorageError::Corrupt(e.to_string()))?;
    // Reject a future format before looking at its unknown schema.
    validate_format_value(&value)?;

    // The schema mirror keeps history as raw JSON values so each envelope
    // string can be validated through `Envelope::from_canonical_bytes` with
    // its error variant preserved.
    #[derive(serde::Deserialize)]
    struct LocalDocumentFields {
        #[serde(default = "crate::default_format_version")]
        format_version: u32,
        version: u64,
        changes: Vec<CommittedChange>,
        history: Vec<serde_json::Value>,
        #[serde(default)]
        session: Option<serde_json::Value>,
        #[serde(default)]
        manifest: Option<DatasetManifest>,
    }

    let fields: LocalDocumentFields =
        serde_json::from_value(value).map_err(|e| StorageError::Corrupt(e.to_string()))?;

    let mut history = Vec::with_capacity(fields.history.len());
    for item in fields.history {
        let serde_json::Value::String(text) = item else {
            return Err(StorageError::Corrupt(
                "local document history entries must be JSON strings".to_string(),
            ));
        };
        history.push(Envelope::from_canonical_bytes(text.as_bytes())?);
    }

    let document = Document {
        format_version: fields.format_version,
        version: fields.version,
        changes: fields.changes,
        history,
        session: fields.session,
        manifest: fields.manifest,
    };
    validate_format(&document)?;
    Ok(document)
}

/// SHA-256 receipt identity for a frozen change. Covers the change ID, the
/// complete unordered set of (event ID, canonical bytes) pairs sorted by
/// event ID, and the device-local session. Every element is length-prefixed
/// so the hashed byte stream is unambiguous. A retry matches only when the
/// entire frozen identity matches.
pub fn hash_content(change: &Change) -> Result<String, StorageError> {
    let mut hasher = Sha256::new();
    let change_id = change.change_id.as_bytes();
    hasher.update((change_id.len() as u64).to_le_bytes());
    hasher.update(change_id);

    let mut pairs: Vec<(Uuid, Vec<u8>)> = Vec::with_capacity(change.events.len());
    for entry in &change.events {
        let envelope = Envelope::from_entry(entry)?;
        pairs.push((envelope.id(), envelope.canonical_bytes().to_vec()));
    }
    pairs.sort_by_key(|(id, _)| *id);
    for (id, bytes) in &pairs {
        let id_bytes = id.as_bytes();
        hasher.update((id_bytes.len() as u64).to_le_bytes());
        hasher.update(id_bytes);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }

    if let Some(session) = &change.session {
        let session_bytes =
            serde_json::to_vec(session).map_err(|e| StorageError::Corrupt(e.to_string()))?;
        hasher.update((session_bytes.len() as u64).to_le_bytes());
        hasher.update(&session_bytes);
    }

    Ok(hex_encode(&hasher.finalize()))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[usize::from(byte >> 4)] as char);
        output.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    output
}

/// Shared append validation for every adapter (protocol section 5 steps 2-5
/// and the section 9 append precedence): raw envelope structure, same-Group
/// basis scope, then the candidate-union pipeline (source metadata ->
/// union Group invariant -> identity classification). Returns the events to
/// append: the batch's events with identical duplicates collapsed — both
/// intra-batch (cases 15/16) and against the existing log — in batch order.
///
/// The [`Reducer`] is not re-run here — append enforces structural and
/// identity rules only; the command was already validated by the core.
pub fn validate_append_batch(
    events: &[HistoryEntry],
    existing: &[Envelope],
) -> Result<Vec<Envelope>, StorageError> {
    // Raw structure: every event encodes to a valid canonical envelope.
    let envelopes: Vec<Envelope> = events
        .iter()
        .map(Envelope::from_entry)
        .collect::<Result<_, _>>()?;
    // Same-Group basis scope. Basis changes absent from the local log are
    // the core's causal-closure domain and may arrive later.
    validate::validate_basis_scope(&envelopes, existing)?;
    // Candidate-union pipeline with the mandated precedence.
    let candidate = validate::union_candidate(existing, &envelopes)?;
    Ok(candidate.added)
}

/// Shared commit logic used by every adapter: idempotent change receipts,
/// expected-version check, structural append validation, manifest
/// initialization, and atomic append of the receipt and its events.
///
/// Ordering decision (protocol section 5 lists the version check first): the
/// receipt check runs BEFORE the expected-version check. An identical frozen
/// retry is a no-op regardless of the caller's possibly stale
/// `expected_version` — this is what reconciles a save whose acknowledgment
/// was lost (the save actually succeeded, so the version moved). A NEW change
/// with a stale version is still `VersionMismatch`. The receipt comparison
/// itself runs only after raw envelope validation (inside [`hash_content`]),
/// so structurally invalid input is `InvalidData` first.
///
/// The [`Reducer`] is not re-run here — append enforces structural and
/// identity rules only; the command was already validated by the core.
pub fn apply_commit(doc: &mut Option<Document>, change: &Change) -> Result<u64, StorageError> {
    if let Some(document) = doc.as_ref() {
        validate_format(document)?;
    }
    let content_hash = hash_content(change)?;
    let current_version = doc.as_ref().map_or(0, |d| d.version);

    // Receipt check first: an identical retry is a no-op regardless of
    // current structural rules; a differing retry is an identity conflict
    // (protocol cases 3/19: one change_id, different complete content).
    if let Some(existing) = doc
        .as_ref()
        .and_then(|d| d.changes.iter().find(|c| c.change_id == change.change_id))
    {
        return if existing.content_hash == content_hash {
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

    // Structural append validation against existing history, with identical
    // duplicates collapsed (intra-batch and against the log).
    let empty = Document::empty();
    let existing_doc = doc.as_ref().unwrap_or(&empty);
    let added = validate_append_batch(&change.events, &existing_doc.history)?;

    let d = doc.get_or_insert_with(Document::empty);
    // Initialize the dataset manifest on first write for local-only storage.
    if d.manifest.is_none() {
        d.manifest = Some(crate::DatasetManifest::new());
    }
    d.version += 1;
    d.changes.push(CommittedChange {
        change_id: change.change_id,
        content_hash,
    });
    d.history.extend(added);
    if change.session.is_some() {
        d.session = change.session.clone();
    }
    Ok(d.version)
}

/// Shared committed-change lookup used by every adapter.
pub fn lookup_change_from(
    doc: &Option<Document>,
    change: &Change,
) -> Result<Option<LookupOutcome>, StorageError> {
    if let Some(document) = doc.as_ref() {
        validate_format(document)?;
    }
    let content_hash = hash_content(change)?;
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

/// Shared history read used by every adapter. Record scope matches events in
/// the given Group whose payload names the record ID at the top level; no
/// recursive payload UUID matching is performed.
pub fn read_history_from(doc: &Option<Document>, scope: HistoryScope) -> Vec<Envelope> {
    let Some(d) = doc else { return Vec::new() };
    d.history
        .iter()
        .filter(|e| match scope {
            HistoryScope::All => true,
            HistoryScope::Group(group_id) => e.group_id() == group_id,
            HistoryScope::Record {
                group_id,
                record_id,
            } => e.group_id() == group_id && payload_names_record(e.payload(), record_id),
        })
        .cloned()
        .collect()
}

/// Whether a payload object directly names the record ID as a top-level
/// string value. Nested objects and arrays are not searched.
fn payload_names_record(payload: CanonicalValueRef<'_>, record_id: Uuid) -> bool {
    let needle = record_id.to_string();
    match payload.as_object() {
        Some(object) => object
            .iter()
            .any(|(_, value)| value.as_str() == Some(needle.as_str())),
        None => false,
    }
}

/// Materialize the state value of a document by folding its history through
/// the adapter's reducer, then overlaying the device-local session under the
/// `local_session` key. The overlay key is namespaced so it can never collide
/// with a `session` field in replayed model state: reducer entry points must
/// never emit a `session` key, and shells read the device-local session from
/// `local_session` only. `None` document (empty storage) materializes to Null.
pub fn materialize(
    doc: &Option<Document>,
    reducer: &Reducer,
) -> Result<serde_json::Value, StorageError> {
    let Some(d) = doc else {
        return Ok(serde_json::Value::Null);
    };
    validate_format(d)?;
    let mut state = reducer(serde_json::Value::Null, &d.history)
        .map_err(StorageError::Corrupt)?
        .state;
    if let Some(session) = &d.session {
        if !state.is_object() {
            state = serde_json::json!({});
        }
        state
            .as_object_mut()
            .expect("state is an object")
            .insert("local_session".to_string(), session.clone());
    }
    Ok(state)
}

/// Builds the [`VersionedState`] for a loaded document.
pub fn versioned_state(
    doc: &Option<Document>,
    reducer: &Reducer,
    pending: Vec<Uuid>,
) -> Result<Option<VersionedState>, StorageError> {
    let Some(d) = doc else { return Ok(None) };
    Ok(Some(VersionedState {
        version: d.version,
        state: materialize(doc, reducer)?,
        pending,
        manifest: d.manifest.clone(),
    }))
}

/// Strip device-local data (session) from a document so backups and backend
/// migrations never carry UI state across devices.
pub fn exportable(doc: &Document) -> Document {
    let mut stripped = doc.clone();
    stripped.session = None;
    stripped
}

/// Pending list for local-only backends: nothing is ever unsynced.
pub fn no_pending() -> Vec<Uuid> {
    Vec::new()
}

/// Encodes the current document's history as validated envelopes.
pub fn history_envelopes(doc: &Document) -> Vec<Envelope> {
    doc.history.clone()
}

/// Validates the complete candidate union through the reducer before any ref
/// mutation. Returns the fold (materialized state plus the domain-derived open
/// conflict count) on success. This is the core pre-integration validation
/// required by sync, import_group, and restore_dataset; sync additionally
/// gates the push on `open_conflicts`.
pub fn validate_candidate(
    envelopes: &[Envelope],
    reducer: &Reducer,
) -> Result<crate::Fold, StorageError> {
    reducer(serde_json::Value::Null, envelopes).map_err(StorageError::Rejected)
}

/// Shared group export: validates initialization and non-empty group history,
/// then encodes the canonical wrapper.
pub fn export_group_from(doc: &Option<Document>, group_id: Uuid) -> Result<Vec<u8>, StorageError> {
    let Some(d) = doc else {
        return Err(StorageError::InvalidData(
            "cannot export from uninitialized storage".to_string(),
        ));
    };
    validate_format(d)?;
    if d.manifest.is_none() {
        return Err(StorageError::InvalidData(
            "cannot export from uninitialized storage (no dataset manifest)".to_string(),
        ));
    }
    let envelopes = history_envelopes(d);
    let group_events: Vec<Envelope> = envelopes
        .into_iter()
        .filter(|e| e.group_id() == group_id)
        .collect();
    if group_events.is_empty() {
        return Err(StorageError::InvalidData(format!(
            "group {group_id} has no events to export"
        )));
    }
    crate::transfer::encode_group_export(group_id, &group_events)
}

/// Shared group import: decodes the wrapper, checks expected_version, runs
/// the shared import gate (source structure of the file and the local log,
/// candidate-union invariant, identity classification — all before the
/// no-op return and before core), validates the complete candidate through
/// the reducer, then appends. Preserves the target manifest. Returns the new
/// version.
pub fn import_group_into(
    doc: &mut Option<Document>,
    bytes: &[u8],
    expected_version: u64,
    reducer: &Reducer,
) -> Result<u64, StorageError> {
    let (_group_id, incoming) = crate::transfer::decode_group_export(bytes)?;

    let current_version = doc.as_ref().map_or(0, |d| d.version);
    if expected_version != current_version {
        return Err(StorageError::VersionMismatch {
            expected: expected_version,
            actual: current_version,
        });
    }

    let empty = Document::empty();
    let existing_doc = doc.as_ref().unwrap_or(&empty);
    if let Some(existing) = doc.as_ref() {
        validate_format(existing)?;
    }
    let local = history_envelopes(existing_doc);

    // Shared import gate (protocol section 8 steps 1-3): source structure of
    // both snapshots, candidate-union invariant, identity classification —
    // before the no-op return (a subset of an existing change is IdConflict,
    // not a no-op) and before core.
    let candidate = validate::validate_import_candidate(&local, &incoming)?;
    if candidate.added.is_empty() {
        // All events already present with identical bytes and identical
        // complete change groups: no-op.
        return Ok(current_version);
    }

    // Core pre-integration validation on the complete candidate.
    validate_candidate(&candidate.union, reducer)?;

    let d = doc.get_or_insert_with(Document::empty);
    if d.manifest.is_none() {
        d.manifest = Some(crate::DatasetManifest::new());
    }
    d.version += 1;
    d.history.extend(candidate.added);
    Ok(d.version)
}

/// Shared dataset backup: rejects uninitialized storage and datasets with no
/// events (protocol case 149: a manifest-only dataset loads fine but its
/// backup is `InvalidData` and produces no file), then encodes the manifest
/// and all events as a canonical wrapper.
pub fn backup_dataset_from(doc: &Option<Document>) -> Result<Vec<u8>, StorageError> {
    let Some(d) = doc else {
        return Err(StorageError::InvalidData(
            "cannot back up uninitialized storage".to_string(),
        ));
    };
    validate_format(d)?;
    let Some(manifest) = &d.manifest else {
        return Err(StorageError::InvalidData(
            "cannot back up uninitialized storage (no dataset manifest)".to_string(),
        ));
    };
    let envelopes = history_envelopes(d);
    if envelopes.is_empty() {
        return Err(StorageError::InvalidData(
            "cannot back up a dataset with no events".to_string(),
        ));
    }
    crate::transfer::encode_dataset_backup(manifest, &envelopes)
}

/// Shared dataset restore: requires a pristine target, decodes and validates
/// the backup, runs core validation on the complete history, then replaces
/// local data. Preserves the backup's manifest identity. Returns the new
/// version.
pub fn restore_dataset_into(
    doc: &mut Option<Document>,
    bytes: &[u8],
    expected_version: u64,
    reducer: &Reducer,
) -> Result<u64, StorageError> {
    // Restore only onto a pristine target.
    if let Some(existing) = doc.as_ref() {
        validate_format(existing)?;
        if !existing.is_pristine() {
            return Err(StorageError::InvalidData(
                "dataset restore requires a pristine target".to_string(),
            ));
        }
    }

    let current_version = doc.as_ref().map_or(0, |d| d.version);
    if expected_version != current_version {
        return Err(StorageError::VersionMismatch {
            expected: expected_version,
            actual: current_version,
        });
    }

    let (manifest, envelopes) = crate::transfer::decode_dataset_backup(bytes)?;
    // The backup file standing alone: source structure, its own Group
    // invariant, then identity classification (identical duplicates
    // collapse).
    let envelopes = validate::validate_snapshot(&envelopes)?;
    validate_candidate(&envelopes, reducer)?;

    let new_version = current_version + 1;
    *doc = Some(Document {
        format_version: STORAGE_FORMAT_VERSION,
        version: new_version,
        changes: Vec::new(),
        history: envelopes,
        session: None,
        manifest: Some(manifest),
    });
    Ok(new_version)
}

/// The sync report for local-only adapters: no remote, no progress.
pub fn local_sync_report() -> crate::SyncReport {
    crate::SyncReport {
        integrated: 0,
        pushed: false,
        pending: Vec::new(),
        failure: None,
        conflicts: 0,
    }
}

/// Validates that an incoming manifest matches the local one, if both exist.
pub fn check_dataset_identity(
    local: Option<&crate::DatasetManifest>,
    incoming: &crate::DatasetManifest,
) -> Result<(), StorageError> {
    incoming.validate()?;
    if incoming.format != DATASET_FORMAT || incoming.version != DATASET_VERSION {
        return Err(StorageError::InvalidData(
            "incoming manifest has unexpected format/version".to_string(),
        ));
    }
    if let Some(local) = local
        && local.dataset_id != incoming.dataset_id
    {
        return Err(StorageError::DatasetMismatch);
    }
    Ok(())
}
