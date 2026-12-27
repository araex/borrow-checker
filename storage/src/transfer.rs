//! Transfer codecs for explicit Group export/import and dataset
//! backup/restore.
//!
//! Two wrapper formats, both canonically encoded as single documents:
//!
//! - Group export: `{"format":"borrowchecker.group-export","version":"1",
//!   "group_id":"<uuid>","events":[...]}`. Carries no dataset ID.
//! - Dataset backup: `{"format":"borrowchecker.dataset-backup","version":"1",
//!   "manifest":{...},"events":[...]}`. Carries the original manifest.
//!
//! Events within a wrapper are sorted by `at` then `id`. Each embedded event
//! shares the envelope's existing immutable arena (wrapper indentation
//! differs from standalone encoding); on decode the exact standalone bytes —
//! final LF included — are reconstructed from that arena, so the envelope
//! identity never depends on the wrapper layout.

use uuid::Uuid;

use crate::canonical::CanonicalValue;
use crate::envelope::{self, Envelope};
use crate::{
    DATASET_BACKUP_FORMAT, DATASET_FORMAT, DATASET_VERSION, DatasetManifest, GROUP_EXPORT_FORMAT,
    StorageError, TRANSFER_VERSION,
};

/// Encodes a Group export wrapper. Events are sorted by `at` then `id`.
/// The wrapper carries no dataset ID.
pub fn encode_group_export(
    group_id: Uuid,
    envelopes: &[Envelope],
) -> Result<Vec<u8>, StorageError> {
    let sorted = sort_envelopes(envelopes);
    let events = CanonicalValue::array(sorted.iter().map(|e| standalone_value(e)));
    let wrapper = CanonicalValue::object([
        ("format", CanonicalValue::string(GROUP_EXPORT_FORMAT)),
        ("version", CanonicalValue::string(TRANSFER_VERSION)),
        ("group_id", CanonicalValue::string(group_id.to_string())),
        ("events", events),
    ])?;
    Ok(wrapper.to_canonical_bytes())
}

/// Decodes and validates a Group export wrapper. Returns the Group ID and the
/// validated envelopes in wrapper order.
pub fn decode_group_export(bytes: &[u8]) -> Result<(Uuid, Vec<Envelope>), StorageError> {
    let value = CanonicalValue::from_canonical_bytes(bytes)?;
    let object = value
        .view()
        .as_object()
        .ok_or_else(|| envelope::invalid("group export wrapper must be an object"))?;

    expect_str(&object, "format", GROUP_EXPORT_FORMAT)?;
    expect_version(&object)?;
    let group_id_str = required_str(&object, "group_id")?;
    let group_id = envelope::parse_uuid(group_id_str, "group_id")?;

    let events = decode_events_array(&object)?;
    if events.is_empty() {
        // Protocol section 8: an empty event file or export is InvalidData.
        return Err(envelope::invalid("group export contains no events"));
    }
    for envelope in &events {
        if envelope.group_id() != group_id {
            return Err(envelope::invalid(format!(
                "event {} belongs to group {}, not the exported group {}",
                envelope.id(),
                envelope.group_id(),
                group_id
            )));
        }
    }
    Ok((group_id, events))
}

/// Encodes a dataset backup wrapper. Events are sorted by `at` then `id`.
pub fn encode_dataset_backup(
    manifest: &DatasetManifest,
    envelopes: &[Envelope],
) -> Result<Vec<u8>, StorageError> {
    manifest.validate()?;
    let sorted = sort_envelopes(envelopes);
    let events = CanonicalValue::array(sorted.iter().map(|e| standalone_value(e)));
    let manifest_value = CanonicalValue::object([
        (
            "dataset_id",
            CanonicalValue::string(manifest.dataset_id.to_string()),
        ),
        ("format", CanonicalValue::string(manifest.format.clone())),
        ("version", CanonicalValue::string(manifest.version.clone())),
    ])?;
    let wrapper = CanonicalValue::object([
        ("format", CanonicalValue::string(DATASET_BACKUP_FORMAT)),
        ("version", CanonicalValue::string(TRANSFER_VERSION)),
        ("manifest", manifest_value),
        ("events", events),
    ])?;
    Ok(wrapper.to_canonical_bytes())
}

/// Decodes and validates a dataset backup wrapper. Returns the manifest and
/// the validated envelopes in wrapper order.
pub fn decode_dataset_backup(
    bytes: &[u8],
) -> Result<(DatasetManifest, Vec<Envelope>), StorageError> {
    let value = CanonicalValue::from_canonical_bytes(bytes)?;
    let object = value
        .view()
        .as_object()
        .ok_or_else(|| envelope::invalid("dataset backup wrapper must be an object"))?;

    expect_str(&object, "format", DATASET_BACKUP_FORMAT)?;
    expect_version(&object)?;

    let manifest_ref = object
        .get("manifest")
        .ok_or_else(|| envelope::invalid("missing required wrapper key \"manifest\""))?;
    let manifest_obj = manifest_ref
        .as_object()
        .ok_or_else(|| envelope::invalid("wrapper manifest must be an object"))?;
    let dataset_id_str = required_str(&manifest_obj, "dataset_id")?;
    let dataset_id = envelope::parse_uuid(dataset_id_str, "manifest dataset_id")?;
    let manifest = DatasetManifest {
        dataset_id,
        format: required_str(&manifest_obj, "format")?.to_string(),
        version: required_str(&manifest_obj, "version")?.to_string(),
    };
    manifest.validate()?;
    if manifest.format != DATASET_FORMAT || manifest.version != DATASET_VERSION {
        return Err(envelope::invalid(
            "backup manifest has unexpected format/version",
        ));
    }

    let events = decode_events_array(&object)?;
    if events.is_empty() {
        // Protocol section 8: an empty event file or export is InvalidData;
        // a zero-event backup is refused on restore.
        return Err(envelope::invalid("dataset backup contains no events"));
    }
    Ok((manifest, events))
}

/// Sorts envelopes by `at` then `id` for wrapper embedding.
fn sort_envelopes(envelopes: &[Envelope]) -> Vec<&Envelope> {
    let mut sorted: Vec<&Envelope> = envelopes.iter().collect();
    sorted.sort_by(|a, b| {
        a.header()
            .at
            .cmp(&b.header().at)
            .then_with(|| a.id().cmp(&b.id()))
    });
    sorted
}

/// Embeds an envelope's existing immutable arena into a wrapper document.
/// The flat arena is shared, never re-parsed from the standalone bytes.
fn standalone_value(envelope: &Envelope) -> CanonicalValue {
    envelope.arena_value()
}

/// Decodes the `events` array of a wrapper into validated envelopes. Each
/// nested value's exact standalone bytes are reconstructed from the wrapper's
/// existing arena; wrapper indentation never alters standalone identity.
fn decode_events_array(
    object: &crate::canonical::CanonicalObjectRef<'_>,
) -> Result<Vec<Envelope>, StorageError> {
    let events_ref = object
        .get("events")
        .ok_or_else(|| envelope::invalid("missing required wrapper key \"events\""))?;
    let events_array = events_ref
        .as_array()
        .ok_or_else(|| envelope::invalid("wrapper events must be an array"))?;
    let mut envelopes = Vec::with_capacity(events_array.len());
    for item in events_array.iter() {
        if item.as_object().is_none() {
            return Err(envelope::invalid("wrapper event must be an object"));
        }
        let bytes = item.standalone_bytes();
        envelopes.push(Envelope::from_canonical_bytes(&bytes)?);
    }
    Ok(envelopes)
}

fn expect_str(
    object: &crate::canonical::CanonicalObjectRef<'_>,
    key: &str,
    expected: &str,
) -> Result<(), StorageError> {
    let found = required_str(object, key)?;
    if found != expected {
        return Err(envelope::invalid(format!(
            "wrapper key {key:?} must be {expected:?}, found {found:?}"
        )));
    }
    Ok(())
}

/// The wrapper `version` check (protocol section 8 and case 92): a
/// well-formed version string this implementation does not handle is
/// `Unsupported`; a missing or non-string version is malformed `InvalidData`.
fn expect_version(object: &crate::canonical::CanonicalObjectRef<'_>) -> Result<(), StorageError> {
    let found = required_str(object, "version")?;
    if found != TRANSFER_VERSION {
        return Err(StorageError::Unsupported(format!(
            "transfer wrapper version {found:?} is not supported (expected {TRANSFER_VERSION:?})"
        )));
    }
    Ok(())
}

fn required_str<'a>(
    object: &crate::canonical::CanonicalObjectRef<'a>,
    key: &str,
) -> Result<&'a str, StorageError> {
    object
        .get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| envelope::invalid(format!("missing or non-string wrapper key {key:?}")))
}
