#![allow(dead_code)]

use storage::Envelope;

pub const ACTOR: &str = "11111111-1111-4111-8111-111111111111";
pub const AT: &str = "2026-12-27T10:15:30Z";
pub const GROUP: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
pub const OTHER_GROUP: &str = "ffffffff-ffff-4fff-8fff-ffffffffffff";
pub const EVENT_A: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
pub const EVENT_B: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
pub const EVENT_C: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
pub const EVENT_D: &str = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
pub const EVENT_E: &str = "55555555-5555-4555-8555-555555555555";
pub const EVENT_F: &str = "66666666-6666-4666-8666-666666666666";
pub const EVENT_G: &str = "77777777-7777-4777-8777-777777777777";
pub const EVENT_H: &str = "88888888-8888-4888-8888-888888888888";
pub const EVENT_I: &str = "99999999-9999-4999-8999-999999999999";
pub const EVENT_J: &str = "aaaaaaaa-0000-4000-8000-00000000000a";
pub const EVENT_K: &str = "bbbbbbbb-0000-4000-8000-00000000000b";
pub const EVENT_L: &str = "cccccccc-0000-4000-8000-00000000000c";
pub const UNKNOWN_PREVIOUS: &str = "99999999-9999-4999-8999-999999999998";

fn json_string(value: &str) -> String {
    format!("\"{value}\"")
}

fn previous_json(previous: &[&str]) -> String {
    if previous.is_empty() {
        return "[]".to_owned();
    }
    let elements = previous
        .iter()
        .map(|id| format!("    {}", json_string(id)))
        .collect::<Vec<_>>()
        .join(",\n");
    format!("[\n{elements}\n  ]")
}

#[allow(clippy::too_many_arguments)]
pub fn raw_event_full(
    actor: &str,
    at: &str,
    id: &str,
    event_type: &str,
    fields: &[(String, String)],
    previous: &[&str],
    corrects: Option<&str>,
) -> String {
    let mut fields = fields.to_vec();
    fields.sort_by(|left, right| left.0.cmp(&right.0));
    let payload = if fields.is_empty() {
        "{}".to_owned()
    } else {
        let members = fields
            .iter()
            .map(|(key, value)| format!("    {}: {value}", json_string(key)))
            .collect::<Vec<_>>()
            .join(",\n");
        format!("{{\n{members}\n  }}")
    };
    let corrects = corrects
        .map(|value| format!("  \"corrects\": {},\n", json_string(value)))
        .unwrap_or_default();

    format!(
        "{{\n  \"at\": {},\n  \"by\": {},\n{corrects}  \"id\": {},\n  \"payload\": {payload},\n  \"previous\": {},\n  \"type\": {}\n}}\n",
        json_string(at),
        json_string(actor),
        json_string(id),
        previous_json(previous),
        json_string(event_type),
    )
}

pub fn raw_event(
    id: &str,
    event_type: &str,
    fields: &[(String, String)],
    previous: &[&str],
) -> String {
    raw_event_full(ACTOR, AT, id, event_type, fields, previous, None)
}

pub fn envelope(
    id: &str,
    event_type: &str,
    fields: &[(String, String)],
    previous: &[&str],
) -> Envelope {
    let raw = raw_event(id, event_type, fields, previous);
    Envelope::from_canonical_bytes(raw.as_bytes())
        .unwrap_or_else(|error| panic!("invalid test event {id} {event_type}: {error}\n{raw}"))
}

pub fn event(id: &str, event_type: &str, previous: &[&str]) -> Envelope {
    envelope(id, event_type, &[], previous)
}

pub fn event_with_string_payload(
    id: &str,
    event_type: &str,
    key: &str,
    value: &str,
    previous: &[&str],
) -> Envelope {
    envelope(
        id,
        event_type,
        &[(key.to_owned(), json_string(value))],
        previous,
    )
}

pub fn group_created(id: &str, group_id: &str) -> Envelope {
    event_with_string_payload(id, "group.created", "group_id", group_id, &[])
}

pub fn raw_bytes(events: &[Envelope]) -> Vec<Vec<u8>> {
    events
        .iter()
        .map(|event| event.canonical_bytes().to_vec())
        .collect()
}

pub fn byte_map(events: &[Envelope]) -> std::collections::BTreeMap<String, Vec<u8>> {
    events
        .iter()
        .map(|event| (event.id().to_owned(), event.canonical_bytes().to_vec()))
        .collect()
}

pub fn full_event(
    actor: &str,
    at: &str,
    id: &str,
    event_type: &str,
    fields: &[(String, String)],
    previous: &[&str],
    corrects: Option<&str>,
) -> Envelope {
    let raw = raw_event_full(actor, at, id, event_type, fields, previous, corrects);
    Envelope::from_canonical_bytes(raw.as_bytes())
        .unwrap_or_else(|error| panic!("invalid full test event {id}: {error}\n{raw}"))
}
