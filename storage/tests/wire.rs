//! Wire-format conformance tests: canonical JSON encoding, envelope
//! validation, SHA-256 identity, and unknown-field preservation.
//!
//! Ported from the git-backend reference implementation's wire tests,
//! adapted to the multi-group envelope (id, change_id, group_id, type,
//! payload, at, by, previous, basis, optional corrects).

use std::collections::BTreeMap;
use std::fmt::Debug;

use borrowchecker_storage::adapter_ops;
use borrowchecker_storage::canonical::{CanonicalValue, CanonicalValueRef};
use borrowchecker_storage::envelope::{json_to_canonical, validate_event_type, validate_uuid};
use borrowchecker_storage::{Document, Envelope, HistoryEntry, StorageError};
use uuid::Uuid;

const ACTOR: &str = "11111111-1111-4111-8111-111111111111";
const EVENT: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const OTHER_EVENT: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
const CHANGE: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
const GROUP: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const AT: &str = "2026-12-27T10:15:30Z";

fn assert_invalid<T: Debug>(result: Result<T, StorageError>) -> StorageError {
    let error = result.expect_err("input unexpectedly succeeded");
    assert!(
        matches!(error, StorageError::InvalidData(_)),
        "expected InvalidData, got {error}"
    );
    error
}

fn string(value: &str) -> CanonicalValue {
    CanonicalValue::string(value)
}

fn empty_object() -> CanonicalValue {
    CanonicalValue::object(Vec::<(String, CanonicalValue)>::new()).unwrap()
}

fn base_members() -> Vec<(String, CanonicalValue)> {
    vec![
        ("at".to_owned(), string(AT)),
        ("basis".to_owned(), CanonicalValue::array([])),
        ("by".to_owned(), string(ACTOR)),
        ("change_id".to_owned(), string(CHANGE)),
        ("group_id".to_owned(), string(GROUP)),
        ("id".to_owned(), string(EVENT)),
        ("payload".to_owned(), empty_object()),
        ("previous".to_owned(), CanonicalValue::array([])),
        ("type".to_owned(), string("member.renamed")),
    ]
}

/// The new-command input matching [`base_members`].
fn base_entry() -> HistoryEntry {
    HistoryEntry {
        id: Uuid::parse_str(EVENT).unwrap(),
        change_id: Uuid::parse_str(CHANGE).unwrap(),
        group_id: Uuid::parse_str(GROUP).unwrap(),
        event_type: "member.renamed".to_string(),
        payload: serde_json::json!({}),
        at: AT.to_string(),
        by: ACTOR.to_string(),
        previous: Vec::new(),
        basis: Vec::new(),
        corrects: None,
        unknown: BTreeMap::new(),
    }
}

/// Builds a deeply nested value whose root is always an object, so it is
/// valid both as a payload and as an unknown envelope field.
fn deep_object(depth: usize) -> CanonicalValue {
    let mut value = CanonicalValue::boolean(true);
    for level in 0..depth {
        value = if level % 2 == 0 {
            CanonicalValue::array([value])
        } else {
            CanonicalValue::object([("k", value)]).unwrap()
        };
    }
    CanonicalValue::object([("root", value)]).unwrap()
}

/// Walks a [`deep_object`] value down to its boolean leaf.
fn deep_leaf<'a>(mut node: CanonicalValueRef<'a>, depth: usize) -> CanonicalValueRef<'a> {
    node = node.get("root").expect("deep object root");
    for _ in 0..depth {
        node = match node.as_array() {
            Some(array) => array.get(0).expect("deep array element"),
            None => node.get("k").expect("deep object member"),
        };
    }
    node
}

fn from_members(members: Vec<(String, CanonicalValue)>) -> Result<Envelope, StorageError> {
    let value = CanonicalValue::object(members)?;
    let bytes = value.to_canonical_bytes();
    Envelope::from_canonical_bytes(&bytes)
}

fn valid_control() -> Envelope {
    from_members(base_members()).expect("the valid shared control must build")
}

fn replace_field(members: &mut [(String, CanonicalValue)], key: &str, value: CanonicalValue) {
    let field = members
        .iter_mut()
        .find(|(candidate, _)| candidate == key)
        .unwrap_or_else(|| panic!("control is missing {key}"));
    field.1 = value;
}

fn remove_field(members: &mut Vec<(String, CanonicalValue)>, key: &str) {
    let old_len = members.len();
    members.retain(|(candidate, _)| candidate != key);
    assert_eq!(members.len(), old_len - 1, "control is missing {key}");
}

fn valid_raw() -> String {
    String::from_utf8(valid_control().canonical_bytes().to_vec()).unwrap()
}

fn replace_once(raw: &str, from: &str, to: &str) -> String {
    assert!(raw.contains(from), "control does not contain {from:?}");
    raw.replacen(from, to, 1)
}

#[test]
fn canonical_round_trip_preserves_exact_bytes_and_sha256() {
    let control = valid_control();
    let bytes = control.canonical_bytes();
    let reparsed = Envelope::from_canonical_bytes(bytes).unwrap();
    assert_eq!(reparsed.canonical_bytes(), bytes);
    assert_eq!(reparsed.content_id(), control.content_id());
    assert_eq!(reparsed, control);

    // SHA-256 is 64 lowercase hex characters.
    assert_eq!(control.content_id().len(), 64);
    assert!(
        control
            .content_id()
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );

    // Construction from new-command input produces identical bytes, and the
    // header carries the typed known fields.
    let from_entry = Envelope::from_entry(&base_entry()).unwrap();
    assert_eq!(from_entry.canonical_bytes(), bytes);
    assert_eq!(from_entry.content_id(), control.content_id());
    assert_eq!(from_entry.header(), control.header());
    assert_eq!(from_entry.header().id.to_string(), EVENT);
    assert_eq!(from_entry.header().change_id.to_string(), CHANGE);
    assert_eq!(from_entry.header().group_id.to_string(), GROUP);
    assert_eq!(from_entry.header().event_type, "member.renamed");
    assert_eq!(from_entry.header().at, AT);
    assert_eq!(from_entry.header().by, ACTOR);
    assert!(from_entry.header().previous.is_empty());
    assert!(from_entry.header().basis.is_empty());
    assert_eq!(from_entry.header().corrects, None);
}

#[test]
fn decoded_duplicates_are_rejected_at_every_depth() {
    let raw = valid_raw();
    let id_line = format!("  \"id\": \"{EVENT}\",\n");
    let duplicate = replace_once(&raw, &id_line, &format!("{id_line}  \"\\u0069d\": true,\n"));
    let error = assert_invalid(Envelope::from_canonical_bytes(duplicate.as_bytes()));
    assert!(error.to_string().contains("duplicate"), "{error}");

    let nested = replace_once(
        &raw,
        "  \"payload\": {},",
        "  \"payload\": {\n    \"x\": true,\n    \"\\u0078\": false\n  },",
    );
    let error = assert_invalid(Envelope::from_canonical_bytes(nested.as_bytes()));
    assert!(error.to_string().contains("duplicate"), "{error}");

    let deep = br#"{"a":[{"b":true,"\u0062":false}]}"#;
    let error = assert_invalid(CanonicalValue::from_json_bytes(deep));
    assert!(error.to_string().contains("duplicate"), "{error}");
    assert_invalid(CanonicalValue::from_json_bytes(br#"{"x":true,"x":false}"#));

    assert_invalid(CanonicalValue::object([
        ("x", CanonicalValue::boolean(true)),
        ("x", CanonicalValue::boolean(false)),
    ]));
    CanonicalValue::object([
        ("x", CanonicalValue::boolean(true)),
        ("y", CanonicalValue::boolean(false)),
    ])
    .expect("distinct decoded keys are a valid control");
}

#[test]
fn noncanonical_layout_and_escapes_are_never_normalized() {
    let raw = valid_raw();
    Envelope::from_canonical_bytes(raw.as_bytes()).expect("valid canonical control");

    let leading = format!(" {raw}");
    assert_invalid(Envelope::from_canonical_bytes(leading.as_bytes()));
    assert_invalid(Envelope::from_canonical_bytes(
        raw.replace(": ", ":").as_bytes(),
    ));
    assert_invalid(Envelope::from_canonical_bytes(
        raw.replace('\n', "\r\n").as_bytes(),
    ));
    assert_invalid(Envelope::from_canonical_bytes(
        raw.strip_suffix('\n').unwrap().as_bytes(),
    ));
    assert_invalid(Envelope::from_canonical_bytes(
        format!("{raw}\n").as_bytes(),
    ));

    let at_line = format!("  \"at\": \"{AT}\",");
    let escaped_at = "  \"at\": \"\\u0032026-12-27T10:15:30Z\",".to_owned();
    let alternate_escape = replace_once(&raw, &at_line, &escaped_at);
    assert_invalid(Envelope::from_canonical_bytes(alternate_escape.as_bytes()));

    // Reversed key order is noncanonical.
    let mut reversed = raw.clone();
    let at = format!("  \"at\": \"{AT}\",\n");
    let basis = "  \"basis\": [],\n".to_owned();
    reversed = replace_once(&reversed, &format!("{at}{basis}"), &format!("{basis}{at}"));
    assert_invalid(Envelope::from_canonical_bytes(reversed.as_bytes()));

    assert!(CanonicalValue::from_canonical_bytes(b"\"/\"\n").is_ok());
    assert_invalid(CanonicalValue::from_canonical_bytes(b"\"\\/\"\n"));
    assert_invalid(CanonicalValue::from_canonical_bytes(b"\"\\u000a\"\n"));
    assert!(CanonicalValue::from_canonical_bytes("\"😀\"\n".as_bytes()).is_ok());
    assert_invalid(CanonicalValue::from_canonical_bytes(
        b"\"\\uD83D\\uDE00\"\n",
    ));
}

#[test]
fn strict_utf8_and_json_ingestion_reject_malformed_inputs() {
    assert_invalid(CanonicalValue::from_canonical_bytes(&[
        b'"', 0xff, b'"', b'\n',
    ]));
    let mut bom = vec![0xef, 0xbb, 0xbf];
    bom.extend_from_slice(&valid_raw().into_bytes());
    assert_invalid(Envelope::from_canonical_bytes(&bom));

    assert_invalid(CanonicalValue::from_json_bytes(b"[true,]\n"));
    assert!(CanonicalValue::from_canonical_bytes(b"[\n  true\n]\n").is_ok());
    assert_invalid(CanonicalValue::from_json_bytes(br#""\uD800""#));
    assert_invalid(CanonicalValue::from_json_bytes(br#""\uDC00""#));
    assert_invalid(CanonicalValue::from_json_bytes(br#""\x20""#));
    assert_invalid(CanonicalValue::from_json_bytes(b"true false\n"));
}

#[test]
fn unicode_keys_use_code_point_not_utf16_order() {
    let value = CanonicalValue::object([
        ("😀", CanonicalValue::boolean(true)),
        ("\u{e000}", CanonicalValue::boolean(true)),
        ("\u{fffd}", CanonicalValue::boolean(true)),
        ("é", CanonicalValue::boolean(true)),
        ("", CanonicalValue::boolean(true)),
    ])
    .unwrap();
    let expected = "{\n  \"\": true,\n  \"é\": true,\n  \"\u{e000}\": true,\n  \"\u{fffd}\": true,\n  \"😀\": true\n}\n";
    assert_eq!(value.to_canonical_bytes(), expected.as_bytes());
    assert_eq!(
        CanonicalValue::from_canonical_bytes(expected.as_bytes())
            .unwrap()
            .to_canonical_bytes(),
        expected.as_bytes()
    );
}

#[test]
fn canonical_string_escapes_are_exact() {
    let value = CanonicalValue::string("\u{0}\u{1}\u{8}\u{9}\u{a}\u{c}\u{d}\u{1f}\"\\/é😀");
    let expected = "\"\\u0000\\u0001\\b\\t\\n\\f\\r\\u001f\\\"\\\\/é😀\"\n";
    assert_eq!(value.to_canonical_bytes(), expected.as_bytes());
    assert_eq!(
        CanonicalValue::from_canonical_bytes(expected.as_bytes())
            .unwrap()
            .to_canonical_bytes(),
        expected.as_bytes()
    );
}

#[test]
fn numbers_and_null_are_rejected_with_scalar_controls() {
    for raw in [
        &b"0\n"[..],
        &b"-1\n"[..],
        &b"1.5\n"[..],
        &b"null\n"[..],
        &b"[true,null]\n"[..],
        &b"{\"x\":1}\n"[..],
    ] {
        assert_invalid(CanonicalValue::from_json_bytes(raw));
    }
    for raw in [
        &b"true\n"[..],
        &b"false\n"[..],
        &b"\"1\"\n"[..],
        &b"[\n  true,\n  false\n]\n"[..],
    ] {
        CanonicalValue::from_canonical_bytes(raw).expect("valid scalar control");
    }

    let raw = valid_raw();
    let number = replace_once(
        &raw,
        "  \"payload\": {},",
        "  \"payload\": {\n    \"x\": 1\n  },",
    );
    assert_invalid(Envelope::from_canonical_bytes(number.as_bytes()));
    let null = replace_once(
        &raw,
        "  \"payload\": {},",
        "  \"payload\": {\n    \"x\": null\n  },",
    );
    assert_invalid(Envelope::from_canonical_bytes(null.as_bytes()));
    let control = replace_once(
        &raw,
        "  \"payload\": {},",
        "  \"payload\": {\n    \"x\": \"1\"\n  },",
    );
    Envelope::from_canonical_bytes(control.as_bytes()).expect("string control");
}

#[test]
fn required_optional_and_field_types_are_validated() {
    valid_control();
    for key in [
        "id",
        "change_id",
        "group_id",
        "type",
        "payload",
        "at",
        "by",
        "previous",
        "basis",
    ] {
        let mut members = base_members();
        remove_field(&mut members, key);
        assert_invalid(from_members(members));
    }

    for key in [
        "id",
        "change_id",
        "group_id",
        "type",
        "payload",
        "at",
        "by",
        "previous",
        "basis",
    ] {
        let mut members = base_members();
        replace_field(&mut members, key, CanonicalValue::boolean(true));
        assert_invalid(from_members(members));
    }
    assert_invalid(Envelope::from_canonical_bytes(
        &CanonicalValue::array([]).to_canonical_bytes(),
    ));
    assert_invalid(Envelope::from_canonical_bytes(
        &CanonicalValue::string("event").to_canonical_bytes(),
    ));

    // Optional corrects.
    let mut corrects = base_members();
    corrects.push(("corrects".to_owned(), string(OTHER_EVENT)));
    from_members(corrects).expect("valid optional corrects control");
    let mut wrong_corrects = base_members();
    wrong_corrects.push(("corrects".to_owned(), CanonicalValue::boolean(false)));
    assert_invalid(from_members(wrong_corrects));

    // previous: distinct UUIDs.
    let mut previous = base_members();
    replace_field(
        &mut previous,
        "previous",
        CanonicalValue::array([string(OTHER_EVENT), string(EVENT)]),
    );
    from_members(previous).expect("distinct previous UUID control");
    let mut duplicate = base_members();
    replace_field(
        &mut duplicate,
        "previous",
        CanonicalValue::array([string(OTHER_EVENT), string(OTHER_EVENT)]),
    );
    assert_invalid(from_members(duplicate));
    let mut previous_item = base_members();
    replace_field(
        &mut previous_item,
        "previous",
        CanonicalValue::array([CanonicalValue::boolean(true)]),
    );
    assert_invalid(from_members(previous_item));

    // basis: distinct AND sorted ascending.
    let mut basis = base_members();
    replace_field(
        &mut basis,
        "basis",
        CanonicalValue::array([string(CHANGE), string(OTHER_EVENT)]),
    );
    // CHANGE="dddd..." < OTHER_EVENT="cccc..." is false; d > c so this is unsorted.
    assert_invalid(from_members(basis));

    let mut sorted_basis = base_members();
    replace_field(
        &mut sorted_basis,
        "basis",
        CanonicalValue::array([string(OTHER_EVENT), string(CHANGE)]),
    );
    // OTHER_EVENT="cccc..." < CHANGE="dddd..." — sorted ascending, valid.
    from_members(sorted_basis).expect("sorted distinct basis control");

    let mut duplicate_basis = base_members();
    replace_field(
        &mut duplicate_basis,
        "basis",
        CanonicalValue::array([string(CHANGE), string(CHANGE)]),
    );
    assert_invalid(from_members(duplicate_basis));
}

#[test]
fn uuid_actor_and_event_type_grammar_are_enforced() {
    valid_control();
    for (key, bad) in [
        ("id", "BBBBBBBB-BBBB-4BBB-8BBB-BBBBBBBBBBBB"),
        ("id", "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb"),
        ("change_id", "DDDDDDDD-DDDD-4DDD-8DDD-DDDDDDDDDDDD"),
        ("group_id", "not-a-uuid"),
        ("by", "Unknown"),
        ("by", "11111111-1111-4111-8111-11111111111g"),
    ] {
        let mut members = base_members();
        replace_field(&mut members, key, string(bad));
        assert_invalid(from_members(members));
    }
    let mut unknown_actor = base_members();
    replace_field(&mut unknown_actor, "by", string("unknown"));
    from_members(unknown_actor).expect("unknown actor control");

    let mut corrects = base_members();
    corrects.push((
        "corrects".to_owned(),
        string("CCCCCCCC-CCCC-4CCC-8CCC-CCCCCCCCCCCC"),
    ));
    assert_invalid(from_members(corrects));

    for bad in [
        "", "single", "a..b", ".a.b", "a.b.", "A.b", "a.1b", "a._b", "a.b_", "a__b.c", "a-b.c",
    ] {
        let mut members = base_members();
        replace_field(&mut members, "type", string(bad));
        assert_invalid(from_members(members));
    }
    for good in ["a.b", "group.created", "member.added", "a_b.c_d"] {
        let mut members = base_members();
        replace_field(&mut members, "type", string(good));
        from_members(members).expect("valid shared type control");
    }
    let mut longest = base_members();
    replace_field(
        &mut longest,
        "type",
        string(&format!("a.{}", "b".repeat(62))),
    );
    from_members(longest).expect("64-character type control");
    let mut too_long = base_members();
    replace_field(
        &mut too_long,
        "type",
        string(&format!("a.{}", "b".repeat(63))),
    );
    assert_invalid(from_members(too_long));
}

#[test]
fn timestamp_profile_calendar_and_all_pinned_leap_dates() {
    const LEAP_DATES: [&str; 27] = [
        "1972-06-30",
        "1972-12-31",
        "1973-12-31",
        "1974-12-31",
        "1975-12-31",
        "1976-12-31",
        "1977-12-31",
        "1978-12-31",
        "1979-12-31",
        "1981-06-30",
        "1982-06-30",
        "1983-06-30",
        "1985-06-30",
        "1987-12-31",
        "1989-12-31",
        "1990-12-31",
        "1992-06-30",
        "1993-06-30",
        "1994-06-30",
        "1995-12-31",
        "1997-06-30",
        "1998-12-31",
        "2005-12-31",
        "2008-12-31",
        "2012-06-30",
        "2015-06-30",
        "2016-12-31",
    ];

    for date in LEAP_DATES {
        let mut members = base_members();
        replace_field(&mut members, "at", string(&format!("{date}T23:59:60Z")));
        from_members(members).unwrap_or_else(|error| panic!("pinned {date}: {error}"));
    }
    for valid in [
        // Protocol section 2 accepted examples.
        "2016-12-31T23:59:60Z",
        "2026-12-27T09:15:30Z",
        "2016-12-31T23:59:59Z",
        "2017-01-01T00:00:00Z",
        "2024-02-29T12:00:00Z",
        "2000-02-29T00:00:00Z",
    ] {
        let mut members = base_members();
        replace_field(&mut members, "at", string(valid));
        from_members(members).expect("valid timestamp control");
    }

    for invalid in [
        // Protocol section 2 rejected examples.
        "2017-12-31T23:59:60Z",
        "2026-12-27T23:59:60Z",
        "2026-02-29T10:15:30Z",
        "2026-12-27T24:00:00Z",
        "2026-12-27T10:15:30+01:00",
        "2026-12-27T10:15:30.5Z",
        // Regression vectors: dates that are not in the pinned table must be
        // rejected even though they look like leap days (previously pinned
        // here by mistake; the protocol pins the June dates instead).
        "1983-12-31T23:59:60Z",
        "1993-12-31T23:59:60Z",
        "1994-12-31T23:59:60Z",
        "1972-06-30T22:59:60Z",
        "2026-02-29T10:15:30Z",
        "1900-02-29T00:00:00Z",
        "2026-04-31T00:00:00Z",
        "2026-00-01T00:00:00Z",
        "2026-01-00T00:00:00Z",
        "2026-12-27T24:00:00Z",
        "2026-12-27T23:60:00Z",
        "2026-12-27T23:59:61Z",
        "2026-12-27T10:15:30+01:00",
        "2026-12-27T10:15:30.5Z",
        "2026-12-27t10:15:30Z",
        "2026-12-27T10:15:30z",
        "2026-1-01T00:00:00Z",
    ] {
        let mut members = base_members();
        replace_field(&mut members, "at", string(invalid));
        assert_invalid(from_members(members));
    }
}

#[test]
fn unknown_fields_survive_round_trip_and_change_identity() {
    let nested = CanonicalValue::object(vec![
        (
            "z".to_owned(),
            CanonicalValue::array([
                CanonicalValue::boolean(true),
                CanonicalValue::boolean(false),
                CanonicalValue::boolean(true),
            ]),
        ),
        ("a".to_owned(), string("first")),
    ])
    .unwrap();
    let mut members = base_members();
    members.push(("x_future".to_owned(), nested));
    let event = from_members(members).unwrap();
    let reparsed = Envelope::from_canonical_bytes(event.canonical_bytes()).unwrap();
    assert_eq!(reparsed, event);
    assert_eq!(reparsed.content_id(), event.content_id());

    // Unknown fields stay in the immutable arena, reachable by key.
    let unknown = reparsed
        .value()
        .view()
        .get("x_future")
        .expect("unknown field preserved in the arena");
    let object = unknown.as_object().expect("unknown field object");
    assert_eq!(object.len(), 2);
    assert_eq!(object.get("a").and_then(|v| v.as_str()), Some("first"));
    let z = object.get("z").and_then(|v| v.as_array()).expect("z array");
    assert_eq!(z.len(), 3);
    assert_eq!(z.get(1).and_then(|v| v.as_bool()), Some(false));

    // New-command input with the same unknown field encodes to identical
    // bytes: the arena and the entry path agree exactly.
    let mut entry = base_entry();
    entry.unknown.insert(
        "x_future".to_string(),
        serde_json::json!({"z": [true, false, true], "a": "first"}),
    );
    let reencoded = Envelope::from_entry(&entry).unwrap();
    assert_eq!(reencoded.canonical_bytes(), event.canonical_bytes());
    assert_eq!(reencoded.content_id(), event.content_id());

    // An unknown field colliding with a known key is rejected on the input
    // path (duplicate decoded key), never silently overwriting it.
    let mut collision = base_entry();
    collision
        .unknown
        .insert("id".to_string(), serde_json::json!("anything"));
    assert_invalid(Envelope::from_entry(&collision));

    // Changed unknown content changes identity.
    let mut changed_members = base_members();
    changed_members.push((
        "x_future".to_owned(),
        CanonicalValue::object(vec![
            (
                "z".to_owned(),
                CanonicalValue::array([
                    CanonicalValue::boolean(true),
                    CanonicalValue::boolean(false),
                    CanonicalValue::boolean(false),
                ]),
            ),
            ("a".to_owned(), string("first")),
        ])
        .unwrap(),
    ));
    let changed = from_members(changed_members).unwrap();
    assert_eq!(changed.id(), event.id());
    assert_ne!(changed.canonical_bytes(), event.canonical_bytes());
    assert_ne!(changed.content_id(), event.content_id());
    assert_ne!(changed, event);
}

#[test]
fn json_to_canonical_rejects_numbers_and_null() {
    assert_invalid(json_to_canonical(&serde_json::Value::Null));
    assert_invalid(json_to_canonical(&serde_json::json!(42)));
    assert_invalid(json_to_canonical(&serde_json::json!(3.15)));
    assert_invalid(json_to_canonical(&serde_json::json!({"a": [1, 2]})));
    assert_invalid(json_to_canonical(&serde_json::json!({"a": null})));

    // Strings, booleans, arrays, and objects of those are fine.
    json_to_canonical(&serde_json::json!("hello")).unwrap();
    json_to_canonical(&serde_json::json!(true)).unwrap();
    json_to_canonical(&serde_json::json!(["a", "b"])).unwrap();
    json_to_canonical(&serde_json::json!({"key": "value", "flag": false})).unwrap();
}

#[test]
fn validate_uuid_enforces_lowercase_hyphenated_form() {
    assert!(validate_uuid(ACTOR, "test").is_ok());
    assert!(validate_uuid("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", "test").is_ok());
    assert!(validate_uuid("AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA", "test").is_err());
    assert!(validate_uuid("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa", "test").is_err());
    assert!(validate_uuid("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "test").is_err());
    assert!(validate_uuid("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaag", "test").is_err());
}

#[test]
fn validate_event_type_enforces_grammar() {
    assert!(validate_event_type("group.created").is_ok());
    assert!(validate_event_type("member.added").is_ok());
    assert!(validate_event_type("expense.created").is_ok());
    assert!(validate_event_type("a_b.c_d").is_ok());
    assert!(validate_event_type("single").is_err());
    assert!(validate_event_type("A.b").is_err());
    assert!(validate_event_type("a..b").is_err());
    assert!(validate_event_type("a-b.c").is_err());
    assert!(validate_event_type(&format!("a.{}", "b".repeat(63))).is_err());
}

#[test]
fn deep_parse_encode_clone_drop_use_small_stacks() {
    const DEPTH: usize = 2048;
    let mut output = Vec::new();
    for level in 1..=DEPTH {
        if level % 2 == 0 {
            output.extend_from_slice(b"{\n");
        } else {
            output.extend_from_slice(b"[\n");
        }
        output.resize(output.len() + level * 2, b' ');
        if level % 2 == 0 {
            output.extend_from_slice(b"\"x\": ");
        }
    }
    output.extend_from_slice(b"true");
    for level in (1..=DEPTH).rev() {
        output.push(b'\n');
        output.resize(output.len() + (level - 1) * 2, b' ');
        output.push(if level % 2 == 0 { b'}' } else { b']' });
    }
    output.push(b'\n');
    let canonical = output;

    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || {
            let value = CanonicalValue::from_canonical_bytes(&canonical)
                .expect("deep canonical document must parse");
            let clone = value.clone();
            drop(value);
            let encoded = clone.to_canonical_bytes();
            assert!(encoded == canonical, "deep canonical encoding changed");
            drop(clone);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn entry_serde_round_trip_preserves_unknown_fields() {
    let mut entry = HistoryEntry {
        id: Uuid::new_v4(),
        change_id: Uuid::new_v4(),
        group_id: Uuid::new_v4(),
        event_type: "member.renamed".to_string(),
        payload: serde_json::json!({"member_id": ACTOR, "display_name": "New Name"}),
        at: AT.to_string(),
        by: ACTOR.to_string(),
        previous: vec![],
        basis: vec![],
        corrects: None,
        unknown: BTreeMap::new(),
    };
    entry.unknown.insert(
        "x_future".to_string(),
        serde_json::json!({"nested": [true, "text"]}),
    );

    // New-command input serialization (serde_json) preserves unknown fields.
    let json = serde_json::to_value(&entry).unwrap();
    assert!(json.get("x_future").is_some());
    let deserialized: HistoryEntry = serde_json::from_value(json).unwrap();
    assert_eq!(
        deserialized.unknown.get("x_future"),
        entry.unknown.get("x_future")
    );
    assert_eq!(deserialized, entry);

    // Canonical encoding also preserves unknown fields, byte-exactly, with
    // the typed header matching the input.
    let envelope = Envelope::from_entry(&entry).unwrap();
    let reparsed = Envelope::from_canonical_bytes(envelope.canonical_bytes()).unwrap();
    assert_eq!(reparsed.canonical_bytes(), envelope.canonical_bytes());
    assert_eq!(reparsed.header().id, entry.id);
    assert_eq!(reparsed.header().change_id, entry.change_id);
    assert_eq!(reparsed.header().group_id, entry.group_id);
    let unknown = reparsed
        .value()
        .view()
        .get("x_future")
        .expect("unknown field survives the canonical round-trip");
    let nested = unknown
        .get("nested")
        .and_then(|v| v.as_array())
        .expect("nested array");
    assert_eq!(nested.len(), 2);
    assert_eq!(nested.get(0).and_then(|v| v.as_bool()), Some(true));
    assert_eq!(nested.get(1).and_then(|v| v.as_str()), Some("text"));
}

#[test]
fn deep_unknown_fields_at_envelope_and_payload_levels() {
    const DEPTH: usize = 512;
    let mut members = base_members();
    replace_field(&mut members, "payload", deep_object(DEPTH));
    members.push(("x_deep".to_owned(), deep_object(DEPTH)));
    let event = from_members(members).expect("deep envelope must build");
    let bytes = event.canonical_bytes().to_vec();

    // Parsing, validation, header extraction, arena navigation, cloning, and
    // dropping all run on a small stack: nothing recurses with depth.
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || {
            let reparsed = Envelope::from_canonical_bytes(&bytes).expect("deep envelope parses");
            assert_eq!(reparsed.canonical_bytes(), bytes.as_slice());
            assert_eq!(reparsed.content_id(), event.content_id());
            assert_eq!(reparsed.header(), event.header());

            // Payload-level deep unknown content is reachable through the
            // borrowed arena view.
            let leaf = deep_leaf(reparsed.payload(), DEPTH);
            assert_eq!(leaf.as_bool(), Some(true));

            // Envelope-level deep unknown content likewise.
            let unknown = reparsed
                .value()
                .view()
                .get("x_deep")
                .expect("deep unknown field preserved");
            let leaf = deep_leaf(unknown, DEPTH);
            assert_eq!(leaf.as_bool(), Some(true));

            // Clones share the arena; dropping the original is flat.
            let clone = reparsed.clone();
            drop(reparsed);
            assert_eq!(clone.canonical_bytes(), bytes.as_slice());
            assert_eq!(deep_leaf(clone.payload(), DEPTH).as_bool(), Some(true));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn malformed_known_fields_are_rejected_without_traversing_deep_subtrees() {
    const DEPTH: usize = 512;
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || {
            // A malformed known field is rejected by direct member lookup;
            // the deep payload and unknown subtrees are never traversed to
            // reach that verdict, and cannot mask it.
            let mut members = base_members();
            replace_field(&mut members, "id", string("not-a-uuid"));
            replace_field(&mut members, "payload", deep_object(DEPTH));
            members.push(("x_deep".to_owned(), deep_object(DEPTH)));
            let error = assert_invalid(from_members(members));
            assert!(
                error.to_string().contains("id must be a lowercase"),
                "{error}"
            );

            // Same for a malformed timestamp with deep subtrees present.
            let mut members = base_members();
            replace_field(&mut members, "at", string("2026-12-27T10:15:30+01:00"));
            replace_field(&mut members, "payload", deep_object(DEPTH));
            members.push(("x_deep".to_owned(), deep_object(DEPTH)));
            let error = assert_invalid(from_members(members));
            assert!(error.to_string().contains("timestamp"), "{error}");

            // A malformed event type, again with deep subtrees present.
            let mut members = base_members();
            replace_field(&mut members, "type", string("Not.A.Type"));
            replace_field(&mut members, "payload", deep_object(DEPTH));
            members.push(("x_deep".to_owned(), deep_object(DEPTH)));
            let error = assert_invalid(from_members(members));
            assert!(error.to_string().contains("event type"), "{error}");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn git_blob_round_trip_is_byte_exact() {
    // The Git adapter writes `envelope.canonical_bytes()` as a blob and reads
    // blobs back through `Envelope::from_canonical_bytes`. Identity must
    // survive the hop exactly, final LF included.
    let control = valid_control();
    let blob = control.canonical_bytes().to_vec();
    assert_eq!(blob.last(), Some(&b'\n'), "standalone bytes end with LF");

    let read = Envelope::from_canonical_bytes(&blob).expect("blob reads back");
    assert_eq!(read.canonical_bytes(), blob.as_slice());
    assert_eq!(read.content_id(), control.content_id());
    assert_eq!(read, control);

    // Re-encoding the shared arena reproduces the authoritative bytes.
    assert_eq!(read.value().to_canonical_bytes(), blob.as_slice());

    // The header accessors used for blob paths and commit signatures are
    // stable across the hop.
    assert_eq!(read.header().id.to_string(), EVENT);
    assert_eq!(read.event_type(), "member.renamed");
    assert_eq!(read.header().by, ACTOR);
    assert_eq!(read.header().at, AT);

    // Byte-exactness is enforced on read: a missing or extra final LF, and
    // any trailing garbage, are rejected rather than normalized.
    let mut truncated = blob.clone();
    truncated.pop();
    assert_invalid(Envelope::from_canonical_bytes(&truncated));
    let mut extended = blob.clone();
    extended.push(b'\n');
    assert_invalid(Envelope::from_canonical_bytes(&extended));
    let mut garbage = blob.clone();
    garbage.extend_from_slice(b" ");
    assert_invalid(Envelope::from_canonical_bytes(&garbage));
}

#[test]
fn envelope_local_json_form_is_one_string_with_exact_canonical_bytes() {
    let control = valid_control();

    // Local persistence serializes the envelope as one JSON string holding
    // the exact canonical UTF-8 event, final LF included.
    let json = serde_json::to_value(&control).unwrap();
    let text = json
        .as_str()
        .expect("envelope serializes as one JSON string");
    assert_eq!(text.as_bytes(), control.canonical_bytes());
    assert!(text.ends_with('\n'));

    // Deserialization goes through from_canonical_bytes: byte-exact round-trip.
    let back: Envelope = serde_json::from_value(json).unwrap();
    assert_eq!(back, control);
    assert_eq!(back.canonical_bytes(), control.canonical_bytes());
    assert_eq!(back.content_id(), control.content_id());

    // A string that fails canonical validation is rejected.
    assert!(serde_json::from_value::<Envelope>(serde_json::json!("{\"a\":true}\n")).is_err());
    assert!(serde_json::from_value::<Envelope>(serde_json::json!("not json")).is_err());
    // A non-string JSON value is rejected.
    assert!(serde_json::from_value::<Envelope>(serde_json::json!(42)).is_err());
    assert!(serde_json::from_value::<Envelope>(serde_json::json!({})).is_err());
}

#[test]
fn local_document_codec_serializes_history_as_canonical_strings() {
    let control = valid_control();
    let mut document = Document::empty();
    document.version = 1;
    document.history.push(control.clone());

    let bytes = adapter_ops::encode_local_document(&document).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let history = value["history"].as_array().expect("history array");
    assert_eq!(history.len(), 1);
    let text = history[0].as_str().expect("one JSON string per envelope");
    assert_eq!(text.as_bytes(), control.canonical_bytes());

    // Decode round-trip preserves the envelope byte-exactly.
    let decoded = adapter_ops::decode_local_document(&bytes).unwrap();
    assert_eq!(decoded.version, 1);
    assert_eq!(decoded.history.len(), 1);
    assert_eq!(
        decoded.history[0].canonical_bytes(),
        control.canonical_bytes()
    );
    assert_eq!(decoded.history[0].content_id(), control.content_id());
}

#[test]
fn local_document_decode_preserves_error_variants() {
    let control = valid_control();
    let mut document = Document::empty();
    document.version = 1;
    document.history.push(control.clone());
    let good = adapter_ops::encode_local_document(&document).unwrap();

    // JSON syntax corruption is Corrupt.
    let error = adapter_ops::decode_local_document(b"{").unwrap_err();
    assert!(matches!(error, StorageError::Corrupt(_)), "{error}");

    // A future format version is rejected before the schema is inspected.
    let mut value: serde_json::Value = serde_json::from_slice(&good).unwrap();
    value["format_version"] =
        serde_json::json!(u64::from(borrowchecker_storage::STORAGE_FORMAT_VERSION) + 1);
    let error =
        adapter_ops::decode_local_document(&serde_json::to_vec(&value).unwrap()).unwrap_err();
    assert!(
        matches!(error, StorageError::UnsupportedFormatVersion { .. }),
        "{error}"
    );

    // A history string that fails canonical envelope validation stays
    // InvalidData — validation failures are never remapped to Corrupt.
    let mut value: serde_json::Value = serde_json::from_slice(&good).unwrap();
    value["history"][0] = serde_json::json!("{\"a\":true}\n");
    let error =
        adapter_ops::decode_local_document(&serde_json::to_vec(&value).unwrap()).unwrap_err();
    assert!(matches!(error, StorageError::InvalidData(_)), "{error}");

    // A non-canonical (but valid JSON) event string is also InvalidData.
    let mut value: serde_json::Value = serde_json::from_slice(&good).unwrap();
    let noncanonical = String::from_utf8(control.canonical_bytes().to_vec())
        .unwrap()
        .replace(": ", ":");
    value["history"][0] = serde_json::json!(noncanonical);
    let error =
        adapter_ops::decode_local_document(&serde_json::to_vec(&value).unwrap()).unwrap_err();
    assert!(matches!(error, StorageError::InvalidData(_)), "{error}");

    // A non-string history element is schema corruption, not validation.
    let mut value: serde_json::Value = serde_json::from_slice(&good).unwrap();
    value["history"][0] = serde_json::json!({"id": "structured"});
    let error =
        adapter_ops::decode_local_document(&serde_json::to_vec(&value).unwrap()).unwrap_err();
    assert!(matches!(error, StorageError::Corrupt(_)), "{error}");
}

#[test]
fn transfer_wrapper_preserves_standalone_identity_exactly() {
    let control = valid_control();
    let mut other_members = base_members();
    replace_field(&mut other_members, "id", string(OTHER_EVENT));
    let other = from_members(other_members).unwrap();
    let group_id = Uuid::parse_str(GROUP).unwrap();
    let expected: std::collections::BTreeSet<Vec<u8>> = [&control, &other]
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect();

    // Group export: events are embedded at wrapper indentation, so the
    // standalone byte sequence does not appear verbatim in the wrapper...
    let wrapper = borrowchecker_storage::transfer::encode_group_export(
        group_id,
        &[control.clone(), other.clone()],
    )
    .unwrap();
    for envelope in [&control, &other] {
        let standalone = envelope.canonical_bytes();
        assert!(
            !wrapper
                .windows(standalone.len())
                .any(|window| window == standalone),
            "wrapper re-indents embedded events"
        );
    }
    // ...yet decoding reconstructs the exact standalone bytes, final LF and
    // content id included: wrapper layout never alters standalone identity.
    let (decoded_group, envelopes) =
        borrowchecker_storage::transfer::decode_group_export(&wrapper).unwrap();
    assert_eq!(decoded_group, group_id);
    let decoded: std::collections::BTreeSet<Vec<u8>> = envelopes
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect();
    assert_eq!(decoded, expected);
    for envelope in &envelopes {
        assert_eq!(envelope.canonical_bytes().last(), Some(&b'\n'));
    }
    let decoded_control = envelopes.iter().find(|e| e.id() == control.id()).unwrap();
    assert_eq!(decoded_control.content_id(), control.content_id());
    assert_eq!(decoded_control.header(), control.header());

    // Dataset backup behaves the same.
    let manifest = borrowchecker_storage::DatasetManifest::new();
    let wrapper = borrowchecker_storage::transfer::encode_dataset_backup(
        &manifest,
        &[control.clone(), other.clone()],
    )
    .unwrap();
    let (decoded_manifest, envelopes) =
        borrowchecker_storage::transfer::decode_dataset_backup(&wrapper).unwrap();
    assert_eq!(decoded_manifest.dataset_id, manifest.dataset_id);
    let decoded: std::collections::BTreeSet<Vec<u8>> = envelopes
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect();
    assert_eq!(decoded, expected);
}
