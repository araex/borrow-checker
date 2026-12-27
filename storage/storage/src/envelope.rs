use crate::canonical::{CanonicalValue, Node, NodeId};
use crate::{timestamp, ErrorKind, StorageError};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

const LOCAL_SESSION_TYPES: [&str; 7] = [
    "group.joined",
    "entity.selected",
    "user.reset",
    "ledger.switched",
    "config.exported",
    "config.imported",
    "data.synced",
];

/// A structurally validated event and its exact canonical bytes.
///
/// All fields are private and all owned data is immutable. Clones share the
/// value arena, canonical allocation, and validation strings. Equality and
/// hashing use the canonical bytes directly, never the content digest.
#[derive(Clone, Debug)]
pub struct Envelope {
    value: CanonicalValue,
    canonical: Arc<[u8]>,
    content_id: Arc<str>,
    id: Arc<str>,
    event_type: Arc<str>,
    group_id: Option<Arc<str>>,
}

impl Envelope {
    /// Ingests an existing event without normalizing it. Any departure from
    /// the canonical encoding is `InvalidData`.
    pub fn from_canonical_bytes(bytes: &[u8]) -> Result<Self, StorageError> {
        let value = CanonicalValue::from_json_bytes(bytes)?;
        value.require_canonical(bytes)?;
        let validated = validate(&value)?;
        let canonical: Arc<[u8]> = Arc::from(bytes.to_vec());
        let content_id = Arc::from(sha256_hex(&canonical));
        Ok(Self {
            value,
            canonical,
            content_id,
            id: Arc::from(validated.id),
            event_type: Arc::from(validated.event_type),
            group_id: validated.group_id.map(Arc::from),
        })
    }

    /// Validates and canonically encodes a newly constructed event value.
    /// Payload-domain rules are intentionally left to the core.
    pub fn from_value(value: CanonicalValue) -> Result<Self, StorageError> {
        let validated = validate(&value)?;
        let canonical_bytes = value.to_canonical_bytes();
        let content_id = Arc::from(sha256_hex(&canonical_bytes));
        let canonical: Arc<[u8]> = Arc::from(canonical_bytes);
        Ok(Self {
            value,
            canonical,
            content_id,
            id: Arc::from(validated.id),
            event_type: Arc::from(validated.event_type),
            group_id: validated.group_id.map(Arc::from),
        })
    }

    pub fn value(&self) -> &CanonicalValue {
        &self.value
    }

    pub fn canonical_bytes(&self) -> &[u8] {
        &self.canonical
    }

    /// Returns the lowercase SHA-256 digest of the exact canonical bytes.
    pub fn content_id(&self) -> String {
        self.content_id.to_string()
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn event_type(&self) -> &str {
        &self.event_type
    }

    /// The payload's `group_id` for `group.created`, and `None` otherwise.
    pub fn group_id(&self) -> Option<&str> {
        self.group_id.as_deref()
    }
}

impl PartialEq for Envelope {
    fn eq(&self, other: &Self) -> bool {
        self.canonical_bytes() == other.canonical_bytes()
    }
}

impl Eq for Envelope {}

impl Hash for Envelope {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.canonical_bytes().hash(state);
    }
}

struct Validated {
    id: String,
    event_type: String,
    group_id: Option<String>,
}

fn validate(value: &CanonicalValue) -> Result<Validated, StorageError> {
    let members = match value.root() {
        Node::Object(members) => members,
        _ => return Err(invalid("event envelope must be an object")),
    };

    let id = required_string(value, members, "id")?;
    validate_uuid(id, "id")?;

    let event_type = required_string(value, members, "type")?;
    validate_event_type(event_type)?;
    if LOCAL_SESSION_TYPES.contains(&event_type) {
        return Err(invalid(format!(
            "local session event type {:?} is not shared storage data",
            event_type
        )));
    }

    let payload_id = required_member(members, "payload")?;
    let payload_members = match value.node(payload_id) {
        Node::Object(members) => members,
        _ => return Err(invalid("event payload must be an object")),
    };

    let at = required_string(value, members, "at")?;
    timestamp::validate(at)?;

    let by = required_string(value, members, "by")?;
    if by != "unknown" {
        validate_uuid(by, "by")?;
    }

    let previous_id = required_member(members, "previous")?;
    let previous = match value.node(previous_id) {
        Node::Array(elements) => elements,
        _ => return Err(invalid("event previous must be an array")),
    };
    let mut seen = HashSet::new();
    for element in previous {
        let previous_id = match value.node(*element) {
            Node::String(value) => value.as_str(),
            _ => return Err(invalid("each previous item must be a UUID string")),
        };
        validate_uuid(previous_id, "previous item")?;
        if !seen.insert(previous_id) {
            return Err(invalid("event previous UUIDs must be distinct"));
        }
    }

    if let Some(corrects_id) = member(members, "corrects") {
        let corrects = match value.node(corrects_id) {
            Node::String(value) => value.as_str(),
            _ => return Err(invalid("event corrects must be a UUID string")),
        };
        validate_uuid(corrects, "corrects")?;
    }

    let group_id = if event_type == "group.created" {
        let group_id = required_string(value, payload_members, "group_id")?;
        validate_uuid(group_id, "group.created payload group_id")?;
        Some(group_id.to_owned())
    } else {
        None
    };

    Ok(Validated {
        id: id.to_owned(),
        event_type: event_type.to_owned(),
        group_id,
    })
}

fn member(members: &[(String, NodeId)], key: &str) -> Option<NodeId> {
    members
        .binary_search_by(|(candidate, _)| candidate.as_str().cmp(key))
        .ok()
        .map(|index| members[index].1)
}

fn required_member(members: &[(String, NodeId)], key: &str) -> Result<NodeId, StorageError> {
    member(members, key).ok_or_else(|| invalid(format!("missing required event key {:?}", key)))
}

fn required_string<'a>(
    value: &'a CanonicalValue,
    members: &'a [(String, NodeId)],
    key: &str,
) -> Result<&'a str, StorageError> {
    let id = required_member(members, key)?;
    match value.node(id) {
        Node::String(string) => Ok(string),
        _ => Err(invalid(format!("event key {:?} must be a string", key))),
    }
}

fn validate_uuid(value: &str, field: &str) -> Result<(), StorageError> {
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
            "{} must be a lowercase 8-4-4-4-12 UUID",
            field
        )))
    }
}

fn validate_event_type(value: &str) -> Result<(), StorageError> {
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

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(64);
    for byte in digest {
        output.push(HEX[usize::from(byte >> 4)] as char);
        output.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    output
}

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::new(ErrorKind::InvalidData, message)
}
