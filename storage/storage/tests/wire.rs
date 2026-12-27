use std::fmt::Debug;

use storage::canonical::CanonicalValue;
use storage::{Envelope, ErrorKind, StorageError};

const ACTOR: &str = "11111111-1111-4111-8111-111111111111";
const EVENT: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const OTHER_EVENT: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
const GROUP: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const AT: &str = "2026-12-27T10:15:30Z";

const VECTOR1: &[u8] = include_bytes!("fixtures/vector1.json");
const VECTOR2: &[u8] = include_bytes!("fixtures/vector2.json");
const REPLACEMENT: &[u8] = include_bytes!("fixtures/resolution-replacement.json");
const DELETION: &[u8] = include_bytes!("fixtures/resolution-deletion.json");

fn assert_invalid<T: Debug>(result: Result<T, StorageError>) -> StorageError {
    let error = result.expect_err("input unexpectedly succeeded");
    assert_eq!(error.kind(), ErrorKind::InvalidData, "{error}");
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
        ("by".to_owned(), string(ACTOR)),
        ("id".to_owned(), string(EVENT)),
        ("payload".to_owned(), empty_object()),
        ("previous".to_owned(), CanonicalValue::array([])),
        ("type".to_owned(), string("entity.renamed")),
    ]
}

fn from_members(members: Vec<(String, CanonicalValue)>) -> Result<Envelope, StorageError> {
    Envelope::from_value(CanonicalValue::object(members).unwrap())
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

fn assert_public_envelope_view(
    event: &Envelope,
    at: &str,
    id: &str,
    event_type: &str,
    expected_previous: &[&str],
    corrects: Option<&str>,
) {
    let root = event.value().view();
    let object = root.as_object().expect("envelope root must be an object");
    assert_eq!(object.get("at").unwrap().as_str(), Some(at));
    assert_eq!(object.get("by").unwrap().as_str(), Some(ACTOR));
    assert_eq!(object.get("id").unwrap().as_str(), Some(id));
    assert_eq!(object.get("id").unwrap().as_str(), Some(event.id()));
    assert_eq!(object.get("type").unwrap().as_str(), Some(event_type));
    assert_eq!(
        object.get("type").unwrap().as_str(),
        Some(event.event_type())
    );
    assert!(object.get("payload").unwrap().as_object().is_some());
    assert!(object.get("missing").is_none());
    assert!(object.get("at").unwrap().as_array().is_none());
    assert!(root.at(0).is_none());

    let mut expected_keys = vec!["at", "by"];
    if corrects.is_some() {
        expected_keys.push("corrects");
    }
    expected_keys.extend(["id", "payload", "previous", "type"]);
    let keys = object.iter().map(|(key, _)| key).collect::<Vec<_>>();
    assert_eq!(keys, expected_keys);
    assert_eq!(object.len(), expected_keys.len());
    assert_eq!(object.iter().len(), expected_keys.len());
    assert!(!object.is_empty());

    match corrects {
        Some(expected) => assert_eq!(object.get("corrects").unwrap().as_str(), Some(expected)),
        None => assert!(object.get("corrects").is_none()),
    }

    let previous = object
        .get("previous")
        .unwrap()
        .as_array()
        .expect("previous must be an array");
    assert_eq!(previous.len(), expected_previous.len());
    assert_eq!(previous.iter().len(), expected_previous.len());
    assert_eq!(previous.is_empty(), expected_previous.is_empty());
    let actual = previous
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(actual, expected_previous);
    for (index, expected) in expected_previous.iter().enumerate() {
        assert_eq!(previous.get(index).unwrap().as_str(), Some(*expected));
        assert_eq!(
            object.get("previous").unwrap().at(index).unwrap().as_str(),
            Some(*expected)
        );
    }
    assert!(previous.get(expected_previous.len()).is_none());
    assert!(previous.get(usize::MAX).is_none());
}

#[test]
fn protocol_vectors_are_pinned_by_bytes_and_sha256() {
    assert_eq!(VECTOR1.len(), 301);
    assert_eq!(VECTOR2.len(), 731);

    let first = Envelope::from_canonical_bytes(VECTOR1).unwrap();
    assert_eq!(first.canonical_bytes(), VECTOR1);
    assert_eq!(
        first.content_id(),
        "89c4c41a42aeba2a3d86d0da79a5b1c41b2cd36f8585a5bb134669242f3008e1"
    );
    assert_eq!(first.id(), "7f2f9d3e-5c1b-4a8e-9d0a-2b3c4d5e6f70");
    assert_eq!(first.event_type(), "entity.renamed");
    assert_eq!(first.group_id(), None);
    assert_public_envelope_view(
        &first,
        "2026-12-27T10:15:30Z",
        "7f2f9d3e-5c1b-4a8e-9d0a-2b3c4d5e6f70",
        "entity.renamed",
        &[],
        None,
    );

    let second = Envelope::from_canonical_bytes(VECTOR2).unwrap();
    assert_eq!(second.canonical_bytes(), VECTOR2);
    assert_eq!(
        second.content_id(),
        "21b1dc49e6591baea6eb6d6487e7bf22a3f565687d541e189680a571a191ff7f"
    );
    assert_eq!(second.id(), "0a0b0c0d-0000-4000-8000-000000000001");
    assert_eq!(second.event_type(), "expense.created");
    assert_public_envelope_view(
        &second,
        "2026-12-27T09:15:30Z",
        "0a0b0c0d-0000-4000-8000-000000000001",
        "expense.created",
        &["0a0b0c0d-0000-4000-8000-000000000009"],
        Some("0a0b0c0d-0000-4000-8000-000000000008"),
    );

    for (bytes, ingested) in [(VECTOR1, first), (VECTOR2, second)] {
        let value = CanonicalValue::from_canonical_bytes(bytes).unwrap();
        assert_eq!(value.to_canonical_bytes(), bytes);
        let constructed = Envelope::from_value(value).unwrap();
        assert_eq!(constructed.canonical_bytes(), bytes);
        assert_eq!(constructed, ingested);
        assert_eq!(constructed.clone(), ingested);
    }
}

#[test]
fn section_12_resolution_alternatives_round_trip_exactly() {
    let replacement = Envelope::from_canonical_bytes(REPLACEMENT).unwrap();
    assert_public_envelope_view(
        &replacement,
        AT,
        "cccccccc-cccc-4ccc-8ccc-ccccccccccc3",
        "expense.resolved",
        &[
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb2",
        ],
        None,
    );
    let deletion = Envelope::from_canonical_bytes(DELETION).unwrap();
    assert_public_envelope_view(
        &deletion,
        AT,
        "dddddddd-dddd-4ddd-8ddd-ddddddddddd4",
        "expense.resolved",
        &[
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb2",
        ],
        None,
    );

    for (bytes, event) in [(REPLACEMENT, replacement), (DELETION, deletion)] {
        assert_eq!(event.event_type(), "expense.resolved");
        assert_eq!(event.canonical_bytes(), bytes);
        let reconstructed = Envelope::from_value(event.value().clone()).unwrap();
        assert_eq!(reconstructed.canonical_bytes(), bytes);
        assert_eq!(reconstructed, event);
    }
    assert_ne!(REPLACEMENT, DELETION);
}

#[test]
fn public_views_inspect_protocol_payloads_and_nested_unknown_fields() {
    let first = Envelope::from_canonical_bytes(VECTOR1).unwrap();
    let payload = first
        .value()
        .view()
        .get("payload")
        .unwrap()
        .as_object()
        .unwrap();
    assert_eq!(
        payload.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        ["entity_id", "new_display_name"]
    );
    assert_eq!(payload.get("entity_id").unwrap().as_str(), Some(ACTOR));
    assert_eq!(
        payload.get("new_display_name").unwrap().as_str(),
        Some("Bo \"Bo\" Ångström")
    );

    let second = Envelope::from_canonical_bytes(VECTOR2).unwrap();
    let payload = second
        .value()
        .view()
        .get("payload")
        .unwrap()
        .as_object()
        .unwrap();
    assert_eq!(
        payload.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        ["expense", "x_future"]
    );
    let expense = payload.get("expense").unwrap().as_object().unwrap();
    assert_eq!(
        expense.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        ["amount", "emoji", "flags", "note", "splits"]
    );
    assert_eq!(expense.get("amount").unwrap().as_str(), Some("12.5"));
    assert_eq!(expense.get("emoji").unwrap().as_str(), Some("😀"));
    assert_eq!(expense.get("flags").unwrap().as_bool(), Some(true));
    assert_eq!(
        expense.get("note").unwrap().as_str(),
        Some("line1\nline2 \u{1}\u{1f} \"quoted\" \\ back")
    );
    let splits = expense.get("splits").unwrap().as_array().unwrap();
    assert!(splits.is_empty());
    assert_eq!(splits.len(), 0);
    assert!(splits.get(0).is_none());

    let nested = payload
        .get("x_future")
        .unwrap()
        .get("nested")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(nested.len(), 3);
    assert_eq!(nested.iter().len(), 3);
    assert_eq!(nested.get(0).unwrap().as_bool(), Some(true));
    assert_eq!(nested.get(1).unwrap().as_bool(), Some(false));
    assert_eq!(
        nested
            .iter()
            .take(2)
            .map(|value| value.as_bool().unwrap())
            .collect::<Vec<_>>(),
        [true, false]
    );
    assert!(nested.get(3).is_none());
    assert!(nested.get(usize::MAX).is_none());

    let unknown = nested.get(2).unwrap().as_object().unwrap();
    assert_eq!(
        unknown.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        ["", "é", "�", "😀"]
    );
    assert_eq!(unknown.get("").unwrap().as_str(), Some("empty key"));
    assert_eq!(unknown.get("é").unwrap().as_str(), Some("e-acute"));
    assert_eq!(
        unknown.get("�").unwrap().as_str(),
        Some("U+FFFD. By code point it sorts before the non-BMP key.")
    );
    assert_eq!(unknown.get("😀").unwrap().as_str(), Some("non-BMP key"));
    assert!(unknown.get("absent").is_none());
}

#[test]
fn public_views_inspect_resolution_splits_fractions_and_deletion() {
    let replacement = Envelope::from_canonical_bytes(REPLACEMENT).unwrap();
    let payload = replacement
        .value()
        .view()
        .get("payload")
        .unwrap()
        .as_object()
        .unwrap();
    assert_eq!(
        payload.get("expense_id").unwrap().as_str(),
        Some("55555555-5555-4555-8555-555555555555")
    );
    let outcome = payload.get("outcome").unwrap().as_object().unwrap();
    assert_eq!(
        outcome.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        ["expense", "kind"]
    );
    assert_eq!(outcome.get("kind").unwrap().as_str(), Some("replacement"));
    let expense = outcome.get("expense").unwrap().as_object().unwrap();
    assert_eq!(
        expense.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        [
            "amount",
            "currency",
            "datetime",
            "description",
            "id",
            "ledger_id",
            "paid_by",
            "splits"
        ]
    );
    assert_eq!(expense.get("amount").unwrap().as_str(), Some("120"));
    assert_eq!(expense.get("currency").unwrap().as_str(), Some("CHF"));
    assert_eq!(
        expense.get("description").unwrap().as_str(),
        Some("Dinner resolved")
    );

    let splits = expense.get("splits").unwrap().as_array().unwrap();
    assert_eq!(splits.len(), 3);
    assert_eq!(splits.iter().len(), 3);
    assert_eq!(
        splits
            .iter()
            .map(|split| split.get("kind").unwrap().as_str().unwrap())
            .collect::<Vec<_>>(),
        ["fixed", "ratio", "ratio"]
    );
    let fixed = splits.get(0).unwrap().as_object().unwrap();
    assert_eq!(fixed.get("kind").unwrap().as_str(), Some("fixed"));
    assert_eq!(fixed.get("amount").unwrap().as_str(), Some("20"));
    assert!(fixed.get("fraction").is_none());

    for index in [1, 2] {
        let split = splits.get(index).unwrap().as_object().unwrap();
        assert_eq!(split.get("kind").unwrap().as_str(), Some("ratio"));
        assert!(split.get("amount").is_none());
        let fraction = split.get("fraction").unwrap().as_object().unwrap();
        assert_eq!(
            fraction.iter().map(|(key, _)| key).collect::<Vec<_>>(),
            ["denominator", "numerator"]
        );
        assert_eq!(fraction.get("denominator").unwrap().as_str(), Some("2"));
        assert_eq!(fraction.get("numerator").unwrap().as_str(), Some("1"));
    }
    assert!(splits.get(3).is_none());

    let deletion = Envelope::from_canonical_bytes(DELETION).unwrap();
    let outcome = deletion
        .value()
        .view()
        .get("payload")
        .unwrap()
        .get("outcome")
        .unwrap()
        .as_object()
        .unwrap();
    assert_eq!(outcome.len(), 1);
    assert_eq!(
        outcome.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        ["kind"]
    );
    assert_eq!(outcome.get("kind").unwrap().as_str(), Some("deletion"));
    assert!(outcome.get("expense").is_none());
}

#[test]
fn decoded_duplicates_are_rejected_at_every_depth() {
    let raw = valid_raw();
    let id_line = format!("  \"id\": \"{EVENT}\",\n");
    let duplicate = replace_once(&raw, &id_line, &format!("{id_line}  \"\\u0069d\": true,\n"));
    let error = assert_invalid(Envelope::from_canonical_bytes(duplicate.as_bytes()));
    assert!(error.message().contains("duplicate"), "{error}");

    let nested = replace_once(
        &raw,
        "  \"payload\": {},",
        "  \"payload\": {\n    \"x\": true,\n    \"\\u0078\": false\n  },",
    );
    let error = assert_invalid(Envelope::from_canonical_bytes(nested.as_bytes()));
    assert!(error.message().contains("duplicate"), "{error}");

    let deep = br#"{"a":[{"b":true,"\u0062":false}]}"#;
    let error = assert_invalid(CanonicalValue::from_json_bytes(deep));
    assert!(error.message().contains("duplicate"), "{error}");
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
    let error = assert_invalid(Envelope::from_canonical_bytes(leading.as_bytes()));
    assert!(error.message().contains("byte 0"), "{error}");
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

    let mut reversed = raw.clone();
    let at = format!("  \"at\": \"{AT}\",\n");
    let by = format!("  \"by\": \"{ACTOR}\",\n");
    reversed = replace_once(&reversed, &format!("{at}{by}"), &format!("{by}{at}"));
    assert_invalid(Envelope::from_canonical_bytes(reversed.as_bytes()));

    assert!(CanonicalValue::from_canonical_bytes(b"\"/\"\n").is_ok());
    assert_invalid(CanonicalValue::from_canonical_bytes(b"\"\\/\"\n"));
    assert_invalid(CanonicalValue::from_canonical_bytes(b"\"\\u000a\"\n"));
    assert!(CanonicalValue::from_canonical_bytes("\"😀\"\n".as_bytes()).is_ok());
    assert_invalid(CanonicalValue::from_canonical_bytes(
        b"\"\\uD83D\\uDE00\"\n",
    ));
}

#[cfg(debug_assertions)]
#[test]
fn canonical_comparison_stops_at_the_first_mismatching_emission() {
    let value = CanonicalValue::string("abc");
    let canonical = b"\"abc\"\n";
    let (result, emissions, position) = value.compare_canonical_emissions_for_test(canonical);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(emissions, 4, "quote, contents, quote, final LF");
    assert_eq!(position, canonical.len());

    let mismatch = b"\"axc\"\n";
    let (result, emissions, position) = value.compare_canonical_emissions_for_test(mismatch);
    assert_invalid(result);
    assert_eq!(emissions, 2, "comparison must stop inside the contents");
    assert_eq!(position, 2, "the first mismatch is the second content byte");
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
        ("�", CanonicalValue::boolean(true)),
        ("é", CanonicalValue::boolean(true)),
        ("", CanonicalValue::boolean(true)),
    ])
    .unwrap();
    let expected =
        "{\n  \"\": true,\n  \"é\": true,\n  \"\": true,\n  \"�\": true,\n  \"😀\": true\n}\n";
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
fn unknown_fields_and_array_order_survive_and_change_identity() {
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

    let text = String::from_utf8(event.canonical_bytes().to_vec()).unwrap();
    assert!(text.contains("\"x_future\""));
    let true_pos = text.find("true").unwrap();
    let false_pos = text.find("false").unwrap();
    let last_true = text.rfind("true").unwrap();
    assert!(true_pos < false_pos && false_pos < last_true);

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
    for key in ["id", "type", "payload", "at", "by", "previous"] {
        let mut members = base_members();
        remove_field(&mut members, key);
        assert_invalid(from_members(members));
    }

    for key in ["id", "type", "payload", "at", "by", "previous"] {
        let mut members = base_members();
        replace_field(&mut members, key, CanonicalValue::boolean(true));
        assert_invalid(from_members(members));
    }
    assert_invalid(Envelope::from_value(CanonicalValue::array([])));
    assert_invalid(Envelope::from_value(string("event")));

    let mut corrects = base_members();
    corrects.push(("corrects".to_owned(), string(OTHER_EVENT)));
    from_members(corrects).expect("valid optional corrects control");
    let mut wrong_corrects = base_members();
    wrong_corrects.push(("corrects".to_owned(), CanonicalValue::boolean(false)));
    assert_invalid(from_members(wrong_corrects));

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
}

#[test]
fn uuid_actor_and_event_type_grammar_are_enforced() {
    valid_control();
    for (key, bad) in [
        ("id", "BBBBBBBB-BBBB-4BBB-8BBB-BBBBBBBBBBBB"),
        ("id", "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb"),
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
    for good in ["a.b", "unknown.shared", "a_b.c_d"] {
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
fn all_local_session_types_are_rejected_with_shared_controls() {
    valid_control();
    for local in [
        "group.joined",
        "entity.selected",
        "user.reset",
        "ledger.switched",
        "config.exported",
        "config.imported",
        "data.synced",
    ] {
        let mut members = base_members();
        replace_field(&mut members, "type", string(local));
        assert_invalid(from_members(members));
    }
    let mut shared = base_members();
    replace_field(&mut shared, "type", string("future.shared_type"));
    from_members(shared).expect("unknown shared types remain valid");
}

#[test]
fn group_created_requires_a_payload_group_uuid() {
    let mut missing = base_members();
    replace_field(&mut missing, "type", string("group.created"));
    assert_invalid(from_members(missing));

    let mut valid = base_members();
    replace_field(&mut valid, "type", string("group.created"));
    replace_field(
        &mut valid,
        "payload",
        CanonicalValue::object([("group_id", string(GROUP))]).unwrap(),
    );
    let created = from_members(valid).unwrap();
    assert_eq!(created.group_id(), Some(GROUP));
    assert_eq!(
        Envelope::from_canonical_bytes(created.canonical_bytes())
            .unwrap()
            .group_id(),
        Some(GROUP)
    );

    for payload in [
        CanonicalValue::boolean(true),
        CanonicalValue::object([("group_id", CanonicalValue::boolean(true))]).unwrap(),
        CanonicalValue::object([("group_id", string("NOT-A-UUID"))]).unwrap(),
    ] {
        let mut members = base_members();
        replace_field(&mut members, "type", string("group.created"));
        replace_field(&mut members, "payload", payload);
        assert_invalid(from_members(members));
    }

    let mut non_group = base_members();
    replace_field(
        &mut non_group,
        "payload",
        CanonicalValue::object([("group_id", CanonicalValue::boolean(true))]).unwrap(),
    );
    assert_eq!(from_members(non_group).unwrap().group_id(), None);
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
        "2017-12-31T23:59:60Z",
        "2026-12-27T23:59:60Z",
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
fn payload_domain_rules_remain_core_owned() {
    let invalid_decimal_and_split = CanonicalValue::object(vec![
        ("amount".to_owned(), string("12.50")),
        (
            "split".to_owned(),
            CanonicalValue::object(vec![
                ("amount".to_owned(), string("-0")),
                ("kind".to_owned(), string("unknown")),
                (
                    "fraction".to_owned(),
                    CanonicalValue::object([
                        ("denominator", string("4")),
                        ("numerator", string("2")),
                    ])
                    .unwrap(),
                ),
            ])
            .unwrap(),
        ),
        ("datetime".to_owned(), string("not-a-domain-timestamp")),
    ])
    .unwrap();
    let mut members = base_members();
    replace_field(&mut members, "type", string("expense.created"));
    replace_field(&mut members, "payload", invalid_decimal_and_split);
    let event = from_members(members).unwrap();
    assert_eq!(
        Envelope::from_canonical_bytes(event.canonical_bytes()).unwrap(),
        event
    );

    let deletion_with_forbidden_expense = CanonicalValue::object(vec![
        ("expense_id".to_owned(), string(EVENT)),
        (
            "outcome".to_owned(),
            CanonicalValue::object([
                ("expense", string("domain-invalid sentinel")),
                ("kind", string("deletion")),
            ])
            .unwrap(),
        ),
    ])
    .unwrap();
    let mut resolution = base_members();
    replace_field(&mut resolution, "type", string("expense.resolved"));
    replace_field(&mut resolution, "payload", deletion_with_forbidden_expense);
    from_members(resolution).expect("storage must pass domain-invalid payloads to the core");
}

fn deep_document(depth: usize) -> (Vec<u8>, usize) {
    let mut output = Vec::new();
    for level in 1..=depth {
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
    let leaf = output.len();
    output.extend_from_slice(b"true");
    for level in (1..=depth).rev() {
        output.push(b'\n');
        output.resize(output.len() + (level - 1) * 2, b' ');
        output.push(if level % 2 == 0 { b'}' } else { b']' });
    }
    output.push(b'\n');
    (output, leaf)
}

#[test]
fn deep_parse_encode_clone_drop_and_late_errors_use_small_stacks() {
    const DEPTH: usize = 2048;
    let (canonical, leaf) = deep_document(DEPTH);
    let mut late_error = canonical.clone();
    late_error[leaf..leaf + 4].copy_from_slice(b"null");
    let mut early_mismatch = Vec::with_capacity(canonical.len() + 1);
    early_mismatch.push(b' ');
    early_mismatch.extend_from_slice(&canonical);

    // The deep value is complete before this malformed trailing member. When
    // parsing fails, its completed arena nodes and the three still-open outer
    // frames must all be cleaned up on this same small-stack thread.
    let mut completed_then_error = Vec::new();
    completed_then_error.extend_from_slice(b"{\"completed\":");
    completed_then_error.extend_from_slice(&canonical[..canonical.len() - 1]);
    completed_then_error.extend_from_slice(b",\"open\":[{\"deeper\":");
    completed_then_error.extend_from_slice(b"!}]}\n");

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

            assert_invalid(CanonicalValue::from_json_bytes(&late_error));
            let error = assert_invalid(CanonicalValue::from_json_bytes(&completed_then_error));
            assert!(
                error.message().contains("expected a restricted JSON value"),
                "{error}"
            );
            let error = assert_invalid(CanonicalValue::from_canonical_bytes(&early_mismatch));
            assert!(error.message().contains("byte 0"), "{error}");
        })
        .unwrap()
        .join()
        .unwrap();
}
