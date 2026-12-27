//! Canonical domain fixtures used by adapter-neutral scenarios.

use std::collections::{BTreeMap, BTreeSet};

use crate::canonical::{CanonicalValue, CanonicalValueRef};
use crate::Envelope;

pub const ACTOR: &str = "11111111-1111-4111-8111-111111111111";
pub const ACTOR_B: &str = "22222222-2222-4222-8222-222222222222";
pub const ACTOR_C: &str = "33333333-3333-4333-8333-333333333333";
pub const AT: &str = "2026-12-27T10:15:30Z";
pub const GROUP: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
pub const OTHER_GROUP: &str = "ffffffff-ffff-4fff-8fff-ffffffffffff";
pub const LEDGER: &str = "44444444-4444-4444-8444-444444444444";
pub const EXPENSE: &str = "abababab-abab-4aba-8aba-abababababab";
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

pub fn string(value: impl Into<String>) -> CanonicalValue {
    CanonicalValue::string(value)
}

pub fn object(members: Vec<(&str, CanonicalValue)>) -> CanonicalValue {
    CanonicalValue::object(members).unwrap()
}

pub fn empty_object() -> CanonicalValue {
    object(Vec::new())
}

/// Fixture-level UUID spelling check, independent of envelope ingestion.
#[track_caller]
pub fn assert_uuid(value: &str) {
    let bytes = value.as_bytes();
    assert!(
        bytes.len() == 36
            && bytes.iter().enumerate().all(|(index, byte)| match index {
                8 | 13 | 18 | 23 => *byte == b'-',
                _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(byte),
            }),
        "malformed lowercase UUID: {value}"
    );
}

pub fn envelope(
    actor: &str,
    at: &str,
    id: &str,
    event_type: &str,
    payload: CanonicalValue,
    previous: &[&str],
    corrects: Option<&str>,
) -> Envelope {
    assert_uuid(id);
    if actor != "unknown" {
        assert_uuid(actor);
    }
    for previous in previous {
        assert_uuid(previous);
    }
    if let Some(corrects) = corrects {
        assert_uuid(corrects);
    }
    let mut members = vec![
        ("at", string(at)),
        ("by", string(actor)),
        ("id", string(id)),
        ("payload", payload),
        (
            "previous",
            CanonicalValue::array(previous.iter().map(|id| string(*id))),
        ),
        ("type", string(event_type)),
    ];
    if let Some(corrects) = corrects {
        members.push(("corrects", string(corrects)));
    }
    Envelope::from_value(object(members)).unwrap()
}

pub fn event(id: &str, event_type: &str, previous: &[&str]) -> Envelope {
    envelope(ACTOR, AT, id, event_type, empty_object(), previous, None)
}

pub fn group_created_for(id: &str, group_id: &str) -> Envelope {
    assert_uuid(group_id);
    envelope(
        ACTOR,
        AT,
        id,
        "group.created",
        object(vec![("group_id", string(group_id))]),
        &[],
        None,
    )
}

pub fn group_created(id: &str) -> Envelope {
    group_created_for(id, GROUP)
}

pub fn entity_added(
    actor: &str,
    at: &str,
    event_id: &str,
    entity_id: &str,
    display_name: &str,
) -> Envelope {
    assert_uuid(entity_id);
    let entity = object(vec![
        ("display_name", string(display_name)),
        ("id", string(entity_id)),
    ]);
    envelope(
        actor,
        at,
        event_id,
        "entity.added",
        object(vec![("entity", entity)]),
        &[],
        None,
    )
}

pub fn ledger_created(
    actor: &str,
    at: &str,
    event_id: &str,
    ledger_id: &str,
    display_name: &str,
    participants: &[&str],
) -> Envelope {
    assert_uuid(ledger_id);
    for participant in participants {
        assert_uuid(participant);
    }
    let ledger = object(vec![
        ("display_name", string(display_name)),
        ("id", string(ledger_id)),
        (
            "participants",
            CanonicalValue::array(participants.iter().map(|id| string(*id))),
        ),
    ]);
    envelope(
        actor,
        at,
        event_id,
        "ledger.created",
        object(vec![("ledger", ledger)]),
        &[],
        None,
    )
}

/// A complete Expense value. The single fixed split covers the full amount,
/// keeping every generated state valid under the section-12 allocation rules.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Expense {
    pub id: &'static str,
    pub ledger_id: &'static str,
    pub description: &'static str,
    pub paid_by: &'static str,
    pub amount: &'static str,
    pub currency: &'static str,
    pub datetime: &'static str,
}

impl Expense {
    pub fn new() -> Self {
        Self {
            id: EXPENSE,
            ledger_id: LEDGER,
            description: "Dinner",
            paid_by: ACTOR_B,
            amount: "12",
            currency: "CHF",
            datetime: "2026-12-27T09:00:00Z",
        }
    }

    pub fn with_amount(&self, amount: &'static str) -> Self {
        Self {
            amount,
            ..self.clone()
        }
    }

    pub fn with_description(&self, description: &'static str) -> Self {
        Self {
            description,
            ..self.clone()
        }
    }

    pub fn value(&self) -> CanonicalValue {
        assert_uuid(self.id);
        assert_uuid(self.ledger_id);
        assert_uuid(self.paid_by);
        let split = object(vec![
            ("amount", string(self.amount)),
            ("entity_id", string(self.paid_by)),
            ("kind", string("fixed")),
        ]);
        object(vec![
            ("amount", string(self.amount)),
            ("currency", string(self.currency)),
            ("datetime", string(self.datetime)),
            ("description", string(self.description)),
            ("id", string(self.id)),
            ("ledger_id", string(self.ledger_id)),
            ("paid_by", string(self.paid_by)),
            ("splits", CanonicalValue::array([split])),
        ])
    }
}

impl Default for Expense {
    fn default() -> Self {
        Self::new()
    }
}

pub fn expense_created(actor: &str, at: &str, event_id: &str, expense: &Expense) -> Envelope {
    envelope(
        actor,
        at,
        event_id,
        "expense.created",
        object(vec![("expense", expense.value())]),
        &[],
        None,
    )
}

pub fn expense_updated(
    actor: &str,
    at: &str,
    event_id: &str,
    expense: &Expense,
    previous: &str,
) -> Envelope {
    expense_update_inner(actor, at, event_id, expense, previous, None)
}

pub fn expense_correction(
    actor: &str,
    at: &str,
    event_id: &str,
    expense: &Expense,
    previous: &str,
    corrects: &str,
) -> Envelope {
    expense_update_inner(actor, at, event_id, expense, previous, Some(corrects))
}

fn expense_update_inner(
    actor: &str,
    at: &str,
    event_id: &str,
    expense: &Expense,
    previous: &str,
    corrects: Option<&str>,
) -> Envelope {
    envelope(
        actor,
        at,
        event_id,
        "expense.updated",
        object(vec![
            ("expense", expense.value()),
            ("expense_id", string(expense.id)),
        ]),
        &[previous],
        corrects,
    )
}

pub fn expense_deleted(
    actor: &str,
    at: &str,
    event_id: &str,
    expense_id: &str,
    previous: &str,
) -> Envelope {
    assert_uuid(expense_id);
    envelope(
        actor,
        at,
        event_id,
        "expense.deleted",
        object(vec![("expense_id", string(expense_id))]),
        &[previous],
        None,
    )
}

pub fn expense_resolution_replacement(
    actor: &str,
    at: &str,
    event_id: &str,
    expense: &Expense,
    reviewed_heads: &[&str],
) -> Envelope {
    assert!(!reviewed_heads.is_empty());
    let outcome = object(vec![
        ("expense", expense.value()),
        ("kind", string("replacement")),
    ]);
    envelope(
        actor,
        at,
        event_id,
        "expense.resolved",
        object(vec![
            ("expense_id", string(expense.id)),
            ("outcome", outcome),
        ]),
        reviewed_heads,
        None,
    )
}

pub fn expense_resolution_deletion(
    actor: &str,
    at: &str,
    event_id: &str,
    expense_id: &str,
    reviewed_heads: &[&str],
) -> Envelope {
    assert!(!reviewed_heads.is_empty());
    assert_uuid(expense_id);
    let outcome = object(vec![("kind", string("deletion"))]);
    envelope(
        actor,
        at,
        event_id,
        "expense.resolved",
        object(vec![
            ("expense_id", string(expense_id)),
            ("outcome", outcome),
        ]),
        reviewed_heads,
        None,
    )
}

pub fn previous_ids(event: &Envelope) -> Vec<String> {
    event
        .value()
        .view()
        .get("previous")
        .and_then(|value| value.as_array())
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect()
}

fn field<'a>(value: &CanonicalValueRef<'a>, key: &str) -> CanonicalValueRef<'a> {
    value.get(key).unwrap_or_else(|| panic!("missing {key}"))
}

fn string_field<'a>(value: &CanonicalValueRef<'a>, key: &str) -> &'a str {
    field(value, key).as_str().unwrap()
}

/// Validates the nested domain shape and the history cardinality rules used by
/// these scenarios. Domain-fold decisions remain with the test core.
pub fn validate_expense_value(value: CanonicalValueRef<'_>) {
    let object = value.as_object().expect("Expense must be an object");
    let value = CanonicalValueRef::Object(object);
    for key in [
        "amount",
        "currency",
        "datetime",
        "description",
        "id",
        "ledger_id",
        "paid_by",
    ] {
        string_field(&value, key);
    }
    assert_uuid(string_field(&value, "id"));
    assert_uuid(string_field(&value, "ledger_id"));
    assert_uuid(string_field(&value, "paid_by"));
    let splits = field(&value, "splits").as_array().expect("splits array");
    assert_eq!(
        splits.len(),
        1,
        "fixture uses one full-covering fixed split"
    );
    let amount = string_field(&value, "amount");
    let paid_by = string_field(&value, "paid_by");
    for split in splits.iter() {
        assert_eq!(string_field(&split, "kind"), "fixed");
        assert_eq!(string_field(&split, "amount"), amount);
        assert_uuid(string_field(&split, "entity_id"));
        assert_eq!(string_field(&split, "entity_id"), paid_by);
    }
}

fn validate_expense_refs(
    value: CanonicalValueRef<'_>,
    entities: &BTreeSet<String>,
    ledgers: &BTreeMap<String, BTreeSet<String>>,
) {
    validate_expense_value(value);
    let paid_by = string_field(&value, "paid_by");
    let ledger_id = string_field(&value, "ledger_id");
    assert!(entities.contains(paid_by), "payer must be a group entity");
    let participants = ledgers.get(ledger_id).expect("expense ledger must exist");
    assert!(
        participants.contains(paid_by),
        "payer must be a ledger participant"
    );
    let splits = field(&value, "splits").as_array().unwrap();
    for split in splits.iter() {
        assert!(participants.contains(string_field(&split, "entity_id")));
    }
}

pub fn validate_history(events: &[Envelope]) {
    let by_id: BTreeMap<&str, &Envelope> = events.iter().map(|event| (event.id(), event)).collect();
    assert_eq!(by_id.len(), events.len(), "duplicate event IDs");
    let mut entities = BTreeSet::new();
    let mut ledgers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for event in events {
        let payload = event.value().view().get("payload").unwrap();
        match event.event_type() {
            "entity.added" => {
                entities.insert(string_field(&field(&payload, "entity"), "id").to_owned());
            }
            "ledger.created" => {
                let ledger = field(&payload, "ledger");
                // Participant entries are UUID strings, not objects.
                let participants = field(&ledger, "participants")
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|id| id.as_str().unwrap().to_owned())
                    .collect();
                ledgers.insert(string_field(&ledger, "id").to_owned(), participants);
            }
            _ => {}
        }
    }
    let creation = events
        .iter()
        .find(|event| event.event_type() == "expense.created");
    let expense_id = creation.map(|event| {
        let payload = event.value().view().get("payload").unwrap();
        let expense = field(&payload, "expense");
        string_field(&expense, "id").to_owned()
    });
    let expense_ledger = creation.map(|event| {
        let payload = event.value().view().get("payload").unwrap();
        let expense = field(&payload, "expense");
        string_field(&expense, "ledger_id").to_owned()
    });

    for event in events {
        let view = event.value().view();
        let payload = field(&view, "payload");
        let previous = previous_ids(event);
        assert_uuid(event.id());
        let actor = string_field(&view, "by");
        if actor != "unknown" {
            assert_uuid(actor);
            assert!(
                entities.contains(actor),
                "undefined actor {actor} has no entity.added definition"
            );
        }
        for previous in &previous {
            assert_uuid(previous);
            assert!(
                by_id.contains_key(previous.as_str()),
                "undefined previous event {previous}"
            );
        }
        match event.event_type() {
            "group.created" | "entity.added" | "ledger.created" | "expense.created" => {
                assert!(previous.is_empty(), "creation must have no predecessor")
            }
            "expense.updated" | "expense.deleted" => {
                assert_eq!(previous.len(), 1, "ordinary change needs one predecessor")
            }
            "expense.resolved" => assert!(!previous.is_empty()),
            _ => {}
        }
        match event.event_type() {
            "group.created" => {
                assert_uuid(string_field(&payload, "group_id"));
            }
            "entity.added" => {
                let entity = field(&payload, "entity");
                assert_uuid(string_field(&entity, "id"));
                string_field(&entity, "display_name");
            }
            "ledger.created" => {
                let ledger = field(&payload, "ledger");
                assert_uuid(string_field(&ledger, "id"));
                string_field(&ledger, "display_name");
                for participant in field(&ledger, "participants").as_array().unwrap().iter() {
                    let participant = participant.as_str().unwrap();
                    assert_uuid(participant);
                    assert!(
                        entities.contains(participant),
                        "undefined ledger participant {participant}"
                    );
                }
            }
            "expense.created" => {
                validate_expense_refs(field(&payload, "expense"), &entities, &ledgers)
            }
            "expense.updated" => {
                let expense = field(&payload, "expense");
                validate_expense_refs(expense, &entities, &ledgers);
                assert_uuid(string_field(&payload, "expense_id"));
                assert_eq!(
                    string_field(&payload, "expense_id"),
                    string_field(&expense, "id")
                );
                if let Some(expected) = &expense_id {
                    assert_eq!(string_field(&expense, "id"), expected);
                    assert_eq!(
                        string_field(&expense, "ledger_id"),
                        expense_ledger.as_deref().unwrap()
                    );
                }
            }
            "expense.deleted" => {
                assert_uuid(string_field(&payload, "expense_id"));
                assert_eq!(
                    string_field(&payload, "expense_id"),
                    expense_id.as_deref().unwrap()
                );
                assert!(payload.get("expense").is_none());
            }
            "expense.resolved" => {
                assert_uuid(string_field(&payload, "expense_id"));
                assert_eq!(
                    string_field(&payload, "expense_id"),
                    expense_id.as_deref().unwrap()
                );
                let outcome = field(&payload, "outcome");
                match string_field(&outcome, "kind") {
                    "replacement" => {
                        let expense = field(&outcome, "expense");
                        validate_expense_refs(expense, &entities, &ledgers);
                        assert_eq!(string_field(&expense, "id"), expense_id.as_deref().unwrap());
                        assert_eq!(
                            string_field(&expense, "ledger_id"),
                            expense_ledger.as_deref().unwrap()
                        );
                    }
                    "deletion" => assert!(outcome.get("expense").is_none()),
                    other => panic!("unknown resolution outcome {other}"),
                }
            }
            _ => {}
        }
        if let Some(corrects) = view.get("corrects").and_then(|value| value.as_str()) {
            assert_uuid(corrects);
            assert!(by_id.contains_key(corrects), "missing correction target");
            assert_ne!(corrects, event.id());
        }
    }
    assert_acyclic(events);
}

pub fn assert_acyclic(events: &[Envelope]) {
    let by_id: BTreeMap<&str, &Envelope> = events.iter().map(|event| (event.id(), event)).collect();
    let mut states: BTreeMap<String, u8> = BTreeMap::new();
    for start in by_id.keys() {
        let start = (*start).to_owned();
        if states.get(&start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack = vec![(start, false)];
        while let Some((id, exiting)) = stack.pop() {
            if exiting {
                states.insert(id, 2);
                continue;
            }
            match states.get(&id).copied().unwrap_or(0) {
                1 => panic!("cycle at {id}"),
                2 => continue,
                _ => {}
            }
            states.insert(id.clone(), 1);
            stack.push((id.clone(), true));
            for previous in previous_ids(by_id[id.as_str()]) {
                if !by_id.contains_key(previous.as_str()) {
                    continue;
                }
                match states.get(&previous).copied().unwrap_or(0) {
                    1 => panic!("cycle {id} -> {previous}"),
                    0 => stack.push((previous, false)),
                    _ => {}
                }
            }
        }
    }
}

pub fn assert_reviewed_heads(event: &Envelope, reviewed_heads: &[&str]) {
    let actual = previous_ids(event);
    let expected: Vec<String> = reviewed_heads.iter().map(|id| (*id).to_owned()).collect();
    assert_eq!(actual, expected, "reviewed-head link order changed");
    let actual_set: BTreeSet<&str> = actual.iter().map(String::as_str).collect();
    let expected_set: BTreeSet<&str> = reviewed_heads.iter().copied().collect();
    assert_eq!(actual_set, expected_set);
    assert_eq!(actual.len(), reviewed_heads.len());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
        if let Some(message) = payload.downcast_ref::<String>() {
            message.clone()
        } else if let Some(message) = payload.downcast_ref::<&str>() {
            (*message).to_owned()
        } else {
            String::new()
        }
    }

    fn valid_history() -> Vec<Envelope> {
        let expense = Expense::new();
        vec![
            group_created(EVENT_A),
            entity_added(ACTOR, AT, EVENT_B, ACTOR, "Ana"),
            entity_added(ACTOR_B, AT, EVENT_C, ACTOR_B, "Bo"),
            ledger_created(ACTOR, AT, EVENT_D, LEDGER, "Trip", &[ACTOR, ACTOR_B]),
            expense_created(ACTOR_B, AT, EVENT_E, &expense),
        ]
    }

    #[test]
    fn valid_fixture_uuids_and_actors_pass() {
        assert_uuid(EXPENSE);
        validate_history(&valid_history());
    }

    #[test]
    fn malformed_payload_expense_uuid_is_rejected() {
        let expense = Expense::new();
        let split = object(vec![
            ("amount", string(expense.amount)),
            ("entity_id", string(expense.paid_by)),
            ("kind", string("fixed")),
        ]);
        let malformed = object(vec![
            ("amount", string(expense.amount)),
            ("currency", string(expense.currency)),
            ("datetime", string(expense.datetime)),
            ("description", string(expense.description)),
            ("id", string("abababab-abab-4abab-8abab-abababababab")),
            ("ledger_id", string(expense.ledger_id)),
            ("paid_by", string(expense.paid_by)),
            ("splits", CanonicalValue::array([split])),
        ]);
        let malformed_event = envelope(
            ACTOR_B,
            AT,
            EVENT_E,
            "expense.created",
            object(vec![("expense", malformed)]),
            &[],
            None,
        );
        let mut events = valid_history();
        events.retain(|event| event.id() != EVENT_E);
        events.push(malformed_event);
        let panic = std::panic::catch_unwind(|| validate_history(&events)).unwrap_err();
        assert!(panic_text(panic).contains("UUID"));
    }

    #[test]
    fn undefined_actor_is_rejected_but_unknown_is_allowed() {
        let expense = Expense::new();
        let mut undefined = valid_history();
        undefined.push(expense_updated(ACTOR_C, AT, EVENT_F, &expense, EVENT_E));
        let panic = std::panic::catch_unwind(|| validate_history(&undefined)).unwrap_err();
        assert!(panic_text(panic).contains("undefined actor"));

        let mut unknown = valid_history();
        unknown.push(expense_updated("unknown", AT, EVENT_F, &expense, EVENT_E));
        validate_history(&unknown);
    }

    #[test]
    fn cycle_control_rejects_a_real_two_event_cycle() {
        let expense = Expense::new();
        let events = vec![
            expense_created(ACTOR, AT, EVENT_E, &expense),
            expense_updated(ACTOR, AT, EVENT_F, &expense, EVENT_G),
            expense_updated(ACTOR_B, AT, EVENT_G, &expense, EVENT_F),
        ];
        let panic = std::panic::catch_unwind(|| assert_acyclic(&events)).unwrap_err();
        assert!(panic_text(panic).contains("cycle"));
    }

    #[test]
    fn reviewed_head_control_rejects_missing_heads() {
        let expense = Expense::new();
        let resolution =
            expense_resolution_deletion(ACTOR, AT, EVENT_H, expense.id, &[EVENT_F, EVENT_G]);
        let panic = std::panic::catch_unwind(|| {
            assert_reviewed_heads(&resolution, &[EVENT_F]);
        })
        .unwrap_err();
        assert!(!panic_text(panic).is_empty());
    }
}
