//! Canonical event envelope: validated wire structure, exact bytes, and
//! SHA-256 identity.
//!
//! An [`Envelope`] is the sole persisted event type. It pairs a typed
//! [`EventHeader`] with the immutable flat [`CanonicalValue`] arena of the
//! whole event, the authoritative standalone canonical bytes (including the
//! final LF), and the SHA-256 hex digest of those bytes — all shared behind
//! one `Arc`, so clones are cheap and never re-encode. Encoding rejects
//! numbers and null anywhere in the payload or unknown fields; decoding
//! rejects noncanonical input, duplicate decoded keys, invalid timestamps,
//! and malformed UUIDs. Unknown envelope fields stay in the arena and
//! round-trip byte-exactly in both directions; they are never converted to
//! another representation.

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::canonical::{CanonicalValue, CanonicalValueRef, Node, NodeId};
use crate::{HistoryEntry, StorageError, timestamp};

/// Wire key for the event type field.
pub const TYPE_KEY: &str = "type";
/// Literal actor value for imported history without attribution.
pub const UNKNOWN_ACTOR: &str = "unknown";

/// The known, typed fields of an event envelope: identity, change and group
/// scope, type, time, actor, predecessor links, causal basis, and correction
/// target. The payload and unknown fields are deliberately not part of the
/// header; they stay in the envelope's immutable arena.
///
/// `event_type` maps to the wire key `"type"`. `by` is a UUID string, or the
/// literal `"unknown"` for imported history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventHeader {
    pub id: Uuid,
    pub change_id: Uuid,
    pub group_id: Uuid,
    pub event_type: String,
    pub at: String,
    pub by: String,
    /// Same-record predecessor event IDs.
    pub previous: Vec<Uuid>,
    /// Sorted distinct same-Group change UUIDs: the maximal causal heads of
    /// the validated Group snapshot against which the command was prepared.
    pub basis: Vec<Uuid>,
    /// The corrected change UUID; `None` when absent.
    pub corrects: Option<Uuid>,
}

#[derive(Debug)]
struct EnvelopeData {
    header: EventHeader,
    value: CanonicalValue,
    payload: NodeId,
    canonical: Box<[u8]>,
    content_id: Box<str>,
}

/// A structurally validated event envelope: the sole persisted event type.
///
/// Clones share the immutable header, arena, canonical allocation, and
/// digest. Equality and hashing use the canonical bytes directly, never the
/// digest.
#[derive(Clone, Debug)]
pub struct Envelope {
    data: Arc<EnvelopeData>,
}

impl Envelope {
    /// Ingests an existing event without normalizing it. Any departure from
    /// the canonical encoding or envelope structure is `InvalidData`.
    pub fn from_canonical_bytes(bytes: &[u8]) -> Result<Self, StorageError> {
        let value = CanonicalValue::from_canonical_bytes(bytes)?;
        let header = header_from_value(&value)?;
        let payload = payload_node(&value)?;
        let content_id: Box<str> = Box::from(sha256_hex(bytes));
        Ok(Self {
            data: Arc::new(EnvelopeData {
                header,
                value,
                payload,
                canonical: Box::from(bytes),
                content_id,
            }),
        })
    }

    /// Validates and canonically encodes a new-command entry. Payload-domain
    /// rules are intentionally left to the core; structural rules are
    /// enforced here. This is the only way a [`HistoryEntry`] enters
    /// persistence: as an [`Envelope`].
    pub fn from_entry(entry: &HistoryEntry) -> Result<Self, StorageError> {
        let value = value_from_entry(entry)?;
        let header = header_from_value(&value)?;
        let payload = payload_node(&value)?;
        let canonical = value.to_canonical_bytes();
        let content_id: Box<str> = Box::from(sha256_hex(&canonical));
        Ok(Self {
            data: Arc::new(EnvelopeData {
                header,
                value,
                payload,
                canonical: Box::from(canonical),
                content_id,
            }),
        })
    }

    /// The typed known fields of the envelope.
    pub fn header(&self) -> &EventHeader {
        &self.data.header
    }

    /// The immutable flat arena value of the whole event. Cloning it shares
    /// the arena; no mutable access to any subtree is exposed.
    pub fn value(&self) -> &CanonicalValue {
        &self.data.value
    }

    /// Borrowed arena access to the payload subtree.
    pub fn payload(&self) -> CanonicalValueRef<'_> {
        CanonicalValueRef::new(self.data.value.document.as_ref(), self.data.payload)
    }

    /// The authoritative standalone canonical bytes, including the final LF.
    pub fn canonical_bytes(&self) -> &[u8] {
        &self.data.canonical
    }

    /// The lowercase SHA-256 digest of the exact canonical bytes.
    pub fn content_id(&self) -> &str {
        &self.data.content_id
    }

    pub fn id(&self) -> Uuid {
        self.data.header.id
    }

    pub fn change_id(&self) -> Uuid {
        self.data.header.change_id
    }

    pub fn group_id(&self) -> Uuid {
        self.data.header.group_id
    }

    pub fn event_type(&self) -> &str {
        &self.data.header.event_type
    }

    /// Shares the immutable arena for embedding into transfer wrappers.
    pub(crate) fn arena_value(&self) -> CanonicalValue {
        self.data.value.clone()
    }
}

impl PartialEq for Envelope {
    fn eq(&self, other: &Self) -> bool {
        self.canonical_bytes() == other.canonical_bytes()
    }
}

impl Eq for Envelope {}

impl std::hash::Hash for Envelope {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.canonical_bytes().hash(state);
    }
}

/// Local JSON persistence writes each envelope as one JSON string holding
/// its exact canonical UTF-8 bytes (final LF included); reading goes back
/// through [`Envelope::from_canonical_bytes`], so the persisted form is
/// byte-exact by construction.
impl Serialize for Envelope {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        // Canonical bytes are always valid UTF-8: they were parsed from
        // UTF-8 input or encoded from valid strings.
        let text =
            std::str::from_utf8(self.canonical_bytes()).expect("canonical bytes are valid UTF-8");
        serializer.serialize_str(text)
    }
}

impl<'de> Deserialize<'de> for Envelope {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        Envelope::from_canonical_bytes(text.as_bytes()).map_err(serde::de::Error::custom)
    }
}

/// Validates the canonical envelope structure of a parsed value: required
/// keys, field types, UUID grammar, timestamp profile, event-type grammar,
/// distinct/sorted `previous` and `basis`, and optional `corrects`. Known
/// fields are looked up directly; unknown subtrees are never traversed.
pub fn validate_envelope(value: &CanonicalValue) -> Result<(), StorageError> {
    let members = match value.root() {
        Node::Object(members) => members,
        _ => return Err(invalid("event envelope must be an object")),
    };

    let id = required_string(value, members, "id")?;
    validate_uuid(id, "id")?;

    let change_id = required_string(value, members, "change_id")?;
    validate_uuid(change_id, "change_id")?;

    let group_id = required_string(value, members, "group_id")?;
    validate_uuid(group_id, "group_id")?;

    let event_type = required_string(value, members, TYPE_KEY)?;
    validate_event_type(event_type)?;

    let payload_id = required_member(members, "payload")?;
    match value.node(payload_id) {
        Node::Object(_) => {}
        _ => return Err(invalid("event payload must be an object")),
    }

    let at = required_string(value, members, "at")?;
    timestamp::validate(at)?;

    let by = required_string(value, members, "by")?;
    if by != UNKNOWN_ACTOR {
        validate_uuid(by, "by")?;
    }

    let previous_id = required_member(members, "previous")?;
    let previous = match value.node(previous_id) {
        Node::Array(elements) => elements,
        _ => return Err(invalid("event previous must be an array")),
    };
    validate_uuid_array(value, previous, "previous", false)?;

    let basis_id = required_member(members, "basis")?;
    let basis = match value.node(basis_id) {
        Node::Array(elements) => elements,
        _ => return Err(invalid("event basis must be an array")),
    };
    validate_uuid_array(value, basis, "basis", true)?;

    if let Some(corrects_id) = member(members, "corrects") {
        let corrects = match value.node(corrects_id) {
            Node::String(value) => value.as_str(),
            _ => return Err(invalid("event corrects must be a UUID string")),
        };
        validate_uuid(corrects, "corrects")?;
    }

    Ok(())
}

/// Validates an array of UUID strings for `previous` (distinct) or `basis`
/// (distinct and sorted ascending).
fn validate_uuid_array(
    value: &CanonicalValue,
    elements: &[usize],
    field: &str,
    require_sorted: bool,
) -> Result<(), StorageError> {
    let mut seen = std::collections::HashSet::new();
    let mut previous_str: Option<&str> = None;
    for element in elements {
        let item = match value.node(*element) {
            Node::String(value) => value.as_str(),
            _ => return Err(invalid(format!("each {field} item must be a UUID string"))),
        };
        validate_uuid(item, &format!("{field} item"))?;
        if !seen.insert(item) {
            return Err(invalid(format!("event {field} UUIDs must be distinct")));
        }
        if require_sorted
            && let Some(prev) = previous_str
            && prev >= item
        {
            return Err(invalid(format!(
                "event {field} UUIDs must be sorted ascending"
            )));
        }
        if require_sorted {
            previous_str = Some(item);
        }
    }
    Ok(())
}

/// Extracts the typed [`EventHeader`] from a canonical envelope value,
/// validating the structure first. Only the known fields are read; the
/// payload and unknown fields stay in the arena untouched.
fn header_from_value(value: &CanonicalValue) -> Result<EventHeader, StorageError> {
    validate_envelope(value)?;
    let members = match value.root() {
        Node::Object(members) => members,
        _ => return Err(invalid("event envelope must be an object")),
    };

    let id = parse_uuid(required_string(value, members, "id")?, "id")?;
    let change_id = parse_uuid(required_string(value, members, "change_id")?, "change_id")?;
    let group_id = parse_uuid(required_string(value, members, "group_id")?, "group_id")?;
    let event_type = required_string(value, members, TYPE_KEY)?.to_string();
    let at = required_string(value, members, "at")?.to_string();
    let by = required_string(value, members, "by")?.to_string();
    let previous = uuid_array(value, members, "previous")?;
    let basis = uuid_array(value, members, "basis")?;
    let corrects = match member(members, "corrects") {
        Some(corrects_id) => match value.node(corrects_id) {
            Node::String(s) => Some(parse_uuid(s, "corrects")?),
            _ => return Err(invalid("event corrects must be a UUID string")),
        },
        None => None,
    };

    Ok(EventHeader {
        id,
        change_id,
        group_id,
        event_type,
        at,
        by,
        previous,
        basis,
        corrects,
    })
}

/// The arena node of the `payload` member of a validated envelope value.
fn payload_node(value: &CanonicalValue) -> Result<NodeId, StorageError> {
    let members = match value.root() {
        Node::Object(members) => members,
        _ => return Err(invalid("event envelope must be an object")),
    };
    required_member(members, "payload")
}

/// Parses a `previous`/`basis` member of a validated envelope value.
fn uuid_array(
    value: &CanonicalValue,
    members: &[(String, usize)],
    key: &str,
) -> Result<Vec<Uuid>, StorageError> {
    let id = required_member(members, key)?;
    match value.node(id) {
        Node::Array(elements) => elements
            .iter()
            .map(|element| match value.node(*element) {
                Node::String(s) => parse_uuid(s, &format!("{key} item")),
                _ => Err(invalid(format!("each {key} item must be a UUID string"))),
            })
            .collect(),
        _ => Err(invalid(format!("event {key} must be an array"))),
    }
}

/// Converts a typed [`HistoryEntry`] into a [`CanonicalValue`] for canonical
/// encoding. Rejects numbers and null in the payload or unknown fields, and
/// duplicate keys between known and unknown fields.
pub fn value_from_entry(entry: &HistoryEntry) -> Result<CanonicalValue, StorageError> {
    let mut members: Vec<(String, CanonicalValue)> = vec![
        (
            "id".to_string(),
            CanonicalValue::string(entry.id.to_string()),
        ),
        (
            "change_id".to_string(),
            CanonicalValue::string(entry.change_id.to_string()),
        ),
        (
            "group_id".to_string(),
            CanonicalValue::string(entry.group_id.to_string()),
        ),
        (
            TYPE_KEY.to_string(),
            CanonicalValue::string(entry.event_type.clone()),
        ),
        ("payload".to_string(), json_to_canonical(&entry.payload)?),
        ("at".to_string(), CanonicalValue::string(entry.at.clone())),
        ("by".to_string(), CanonicalValue::string(entry.by.clone())),
        (
            "previous".to_string(),
            CanonicalValue::array(
                entry
                    .previous
                    .iter()
                    .map(|id| CanonicalValue::string(id.to_string())),
            ),
        ),
        (
            "basis".to_string(),
            CanonicalValue::array(
                entry
                    .basis
                    .iter()
                    .map(|id| CanonicalValue::string(id.to_string())),
            ),
        ),
    ];
    if let Some(corrects) = entry.corrects {
        members.push((
            "corrects".to_string(),
            CanonicalValue::string(corrects.to_string()),
        ));
    }
    for (key, value) in &entry.unknown {
        members.push((key.clone(), json_to_canonical(value)?));
    }
    CanonicalValue::object(members)
}

/// Converts a `serde_json::Value` into a [`CanonicalValue`], rejecting numbers
/// and null (the canonical wire format does not permit them). Used only on
/// the new-command input path ([`HistoryEntry`] payload and unknown fields).
pub fn json_to_canonical(value: &serde_json::Value) -> Result<CanonicalValue, StorageError> {
    match value {
        serde_json::Value::Null => Err(invalid("null is not allowed in canonical event JSON")),
        serde_json::Value::Bool(b) => Ok(CanonicalValue::boolean(*b)),
        serde_json::Value::Number(_) => {
            Err(invalid("numbers are not allowed in canonical event JSON"))
        }
        serde_json::Value::String(s) => Ok(CanonicalValue::string(s.clone())),
        serde_json::Value::Array(items) => {
            let mut converted = Vec::with_capacity(items.len());
            for item in items {
                converted.push(json_to_canonical(item)?);
            }
            Ok(CanonicalValue::array(converted))
        }
        serde_json::Value::Object(map) => {
            let mut members = Vec::with_capacity(map.len());
            for (key, item) in map {
                members.push((key.clone(), json_to_canonical(item)?));
            }
            CanonicalValue::object(members)
        }
    }
}

/// Validates the lowercase 8-4-4-4-12 UUID string form used on the wire.
pub fn validate_uuid(value: &str, field: &str) -> Result<(), StorageError> {
    let bytes = value.as_bytes();
    if bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(byte),
        })
    {
        Ok(())
    } else {
        Err(invalid(format!(
            "{field} must be a lowercase 8-4-4-4-12 UUID"
        )))
    }
}

/// Parses a validated lowercase UUID string into a [`Uuid`].
pub fn parse_uuid(value: &str, field: &str) -> Result<Uuid, StorageError> {
    validate_uuid(value, field)?;
    Uuid::parse_str(value).map_err(|_| invalid(format!("{field} is not a valid UUID")))
}

/// Validates the event-type grammar: dot-separated segments of lowercase
/// ASCII words joined by single underscores, at most 64 characters.
pub fn validate_event_type(value: &str) -> Result<(), StorageError> {
    let valid = value.len() <= 64
        && value.contains('.')
        && value.split('.').all(|part| {
            !part.is_empty()
                && part.split('_').all(|word| {
                    !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_lowercase())
                })
        });
    if valid {
        Ok(())
    } else {
        Err(invalid(
            "event type must match [a-z]+(?:_[a-z]+)*(?:\\.[a-z]+(?:_[a-z]+)*)+ and be at most 64 characters",
        ))
    }
}

/// Computes the lowercase SHA-256 hex digest of the given bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(64);
    for byte in digest {
        output.push(HEX[usize::from(byte >> 4)] as char);
        output.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    output
}

fn member(members: &[(String, usize)], key: &str) -> Option<usize> {
    members
        .binary_search_by(|(candidate, _)| candidate.as_str().cmp(key))
        .ok()
        .map(|index| members[index].1)
}

fn required_member(members: &[(String, usize)], key: &str) -> Result<usize, StorageError> {
    member(members, key).ok_or_else(|| invalid(format!("missing required event key {key:?}")))
}

fn required_string<'a>(
    value: &'a CanonicalValue,
    members: &'a [(String, usize)],
    key: &str,
) -> Result<&'a str, StorageError> {
    let id = required_member(members, key)?;
    match value.node(id) {
        Node::String(string) => Ok(string),
        _ => Err(invalid(format!("event key {key:?} must be a string"))),
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::InvalidData(message.into())
}
