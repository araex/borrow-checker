//! Focused tests for the full-candidate validator (`replay::validate_candidate`),
//! the causal name index and the wire DTO conversion. These build envelope
//! histories by hand to exercise DAG rules the command flow cannot produce:
//! cross-group references, ID collisions, concurrent changes, cycles and
//! malformed money.

use bigdecimal::BigDecimal;
use chrono::{DateTime, Utc};
use num_bigint::BigInt;
use std::str::FromStr;
use uuid::Uuid;

use crate::Model;
use crate::domain::{
    DomainEvent, EventEnvelope, Expense, MoneySplit, Ratio, ResolutionOutcome, Settlement, Split,
    SplitKind, SplitMode,
};
use crate::replay::{CausalIndex, reducer_json, validate_candidate};
use crate::wire;

fn time(seed: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000 + seed, 0).expect("valid timestamp")
}

#[allow(clippy::too_many_arguments)]
fn envelope(
    id: Uuid,
    change_id: Uuid,
    group_id: Uuid,
    payload: DomainEvent,
    by: Uuid,
    previous: Vec<Uuid>,
    basis: Vec<Uuid>,
    seed: i64,
) -> EventEnvelope {
    EventEnvelope {
        id,
        change_id,
        group_id,
        event_type: payload.event_type().to_string(),
        payload,
        at: time(seed),
        by: by.to_string(),
        previous,
        basis,
        corrects: None,
    }
}

/// The atomic creation change: `group.created` plus the creator's
/// `member.added` (self-authored) and any staged members, one shared
/// change ID, empty basis.
fn creation(
    change_id: Uuid,
    group_id: Uuid,
    creator: Uuid,
    creator_name: &str,
    staged: &[(Uuid, &str)],
) -> Vec<EventEnvelope> {
    let mut events = vec![
        envelope(
            Uuid::new_v4(),
            change_id,
            group_id,
            DomainEvent::GroupCreated {
                group_id,
                display_name: "Trip".to_string(),
            },
            creator,
            vec![],
            vec![],
            0,
        ),
        envelope(
            Uuid::new_v4(),
            change_id,
            group_id,
            DomainEvent::MemberAdded {
                member_id: creator,
                display_name: creator_name.to_string(),
            },
            creator,
            vec![],
            vec![],
            0,
        ),
    ];
    for (member_id, name) in staged {
        events.push(envelope(
            Uuid::new_v4(),
            change_id,
            group_id,
            DomainEvent::MemberAdded {
                member_id: *member_id,
                display_name: (*name).to_string(),
            },
            creator,
            vec![],
            vec![],
            0,
        ));
    }
    events
}

/// The causal heads of a history: change IDs no later change lists in its
/// basis. Mirrors `Model.heads` (`basis` carries change IDs; `previous`
/// carries event IDs).
fn heads_of(events: &[EventEnvelope]) -> Vec<Uuid> {
    let mut heads: std::collections::BTreeSet<Uuid> =
        events.iter().map(|event| event.change_id).collect();
    for event in events {
        for basis in &event.basis {
            heads.remove(basis);
        }
    }
    heads.into_iter().collect()
}

fn equal_expense(group_id: Uuid, payer: Uuid, members: &[Uuid], amount: i64) -> Expense {
    let ratio = Ratio::equal_share(members.len()).expect("positive share count");
    Expense {
        id: Uuid::new_v4(),
        group_id,
        description: "Lunch".to_string(),
        paid_by: payer,
        currency: "EUR".to_string(),
        datetime: time(10),
        money: MoneySplit {
            amount: BigDecimal::from(amount),
            splits: members
                .iter()
                .map(|member_id| Split {
                    member_id: *member_id,
                    kind: SplitKind::Ratio(ratio.clone()),
                })
                .collect(),
            split_mode: SplitMode::Equal,
            exchange_rate: None,
            converted_amount: None,
            converted_currency: None,
        },
    }
}

/// A standard two-member group history: creation change plus the event IDs
/// of its three envelopes.
fn two_member_group() -> (Uuid, Uuid, Uuid, Vec<EventEnvelope>) {
    let group_id = Uuid::new_v4();
    let ana = Uuid::new_v4();
    let bo = Uuid::new_v4();
    let change_id = Uuid::new_v4();
    let events = creation(change_id, group_id, ana, "Ana", &[(bo, "Bo")]);
    (group_id, ana, bo, events)
}

#[test]
fn creation_is_one_atomic_self_authored_change() {
    let (group_id, ana, bo, events) = two_member_group();
    let change_id = events[0].change_id;
    assert!(events.iter().all(|event| event.change_id == change_id));
    assert!(events.iter().all(|event| event.basis.is_empty()));
    assert!(events.iter().all(|event| event.by == ana.to_string()));

    let model = validate_candidate(&events).expect("valid creation");
    let group = model.group(group_id).expect("group exists");
    assert_eq!(group.members.len(), 2);
    assert!(group.member(ana).is_some());
    assert!(group.member(bo).is_some());
    // Every record head points at its creation event.
    assert_eq!(model.record_heads.len(), 3);
}

#[test]
fn creation_retry_with_same_envelopes_is_an_id_collision() {
    let (_, _, _, events) = two_member_group();
    let mut retried = events.clone();
    retried.extend(events.iter().cloned());
    let error = validate_candidate(&retried).expect_err("replayed retry must be rejected");
    assert!(error.contains("duplicate event ID"), "{error}");
}

#[test]
fn duplicate_member_add_and_duplicate_group_creation_are_rejected() {
    let (group_id, ana, bo, events) = two_member_group();

    // The same member added twice (e.g. a retried non-atomic creation).
    let mut dup_member = events.clone();
    let change_id = Uuid::new_v4();
    dup_member.push(envelope(
        Uuid::new_v4(),
        change_id,
        group_id,
        DomainEvent::MemberAdded {
            member_id: bo,
            display_name: "Bo".to_string(),
        },
        ana,
        vec![],
        heads_of(&events),
        1,
    ));
    let error = validate_candidate(&dup_member).expect_err("duplicate member.added");
    assert!(error.contains("added 2 times"), "{error}");

    // A second group.created for the same group.
    let mut dup_group = events.clone();
    dup_group.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::GroupCreated {
            group_id,
            display_name: "Trip".to_string(),
        },
        ana,
        vec![],
        vec![],
        1,
    ));
    let error = validate_candidate(&dup_group).expect_err("duplicate group.created");
    assert!(error.contains("creations"), "{error}");
}

#[test]
fn two_groups_are_fully_isolated() {
    let (group_a, ana, bo, events_a) = two_member_group();
    let group_b = Uuid::new_v4();
    let cy = Uuid::new_v4();
    let events_b = creation(Uuid::new_v4(), group_b, cy, "Cy", &[]);

    // Same display name in both groups is allowed: identity is the UUID.
    let mut events = events_a.clone();
    events.extend(events_b.iter().cloned());
    // An expense in A paid by Ana, split Ana/Bo.
    let expense = equal_expense(group_a, ana, &[ana, bo], 12);
    let expense_event = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_a,
        DomainEvent::ExpenseCreated {
            expense: expense.clone(),
        },
        ana,
        vec![],
        heads_of(&events_a),
        1,
    );
    events.push(expense_event);

    let model = validate_candidate(&events).expect("two isolated groups");
    assert_eq!(model.groups.len(), 2);
    assert_eq!(model.group(group_a).expect("A").members.len(), 2);
    assert_eq!(model.group(group_b).expect("B").members.len(), 1);
    assert_eq!(model.expenses.len(), 1);
    assert_eq!(model.expenses[0].group_id, group_a);

    // A basis that reaches across groups is rejected.
    let mut cross_basis = events.clone();
    cross_basis.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_b,
        DomainEvent::GroupRenamed {
            display_name: "Other".to_string(),
        },
        cy,
        vec![],
        heads_of(&events),
        2,
    ));
    let error = validate_candidate(&cross_basis).expect_err("cross-group basis");
    assert!(error.contains("group"), "{error}");
}

#[test]
fn cross_group_references_are_rejected() {
    let (group_a, ana, bo, events_a) = two_member_group();
    let group_b = Uuid::new_v4();
    let cy = Uuid::new_v4();
    let events_b = creation(Uuid::new_v4(), group_b, cy, "Cy", &[]);
    let mut events = events_a.clone();
    events.extend(events_b.iter().cloned());

    // An expense in group B paid by a member of group A.
    let foreign_payer = equal_expense(group_b, ana, &[cy], 12);
    events.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_b,
        DomainEvent::ExpenseCreated {
            expense: foreign_payer,
        },
        cy,
        vec![],
        heads_of(&events_b),
        1,
    ));
    let error = validate_candidate(&events).expect_err("foreign payer");
    assert!(error.contains("payer"), "{error}");

    // An expense payload whose group does not match its envelope.
    let mut events = events_a.clone();
    events.extend(events_b.iter().cloned());
    let mismatched = equal_expense(group_a, ana, &[ana, bo], 12);
    events.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_b,
        DomainEvent::ExpenseCreated {
            expense: mismatched,
        },
        cy,
        vec![],
        heads_of(&events_b),
        1,
    ));
    let error = validate_candidate(&events).expect_err("mismatched expense group");
    assert!(error.contains("does not match"), "{error}");

    // A previous link that reaches into another group.
    let mut events = events_a.clone();
    events.extend(events_b.iter().cloned());
    let rename = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_b,
        DomainEvent::MemberRenamed {
            member_id: cy,
            display_name: "Cy2".to_string(),
        },
        cy,
        vec![events_a[1].id],
        heads_of(&events_b),
        1,
    );
    events.push(rename);
    let error = validate_candidate(&events).expect_err("cross-group previous");
    assert!(error.contains("cross-group"), "{error}");
}

#[test]
fn malformed_money_is_rejected_without_mutation() {
    let (group_id, ana, bo, events) = two_member_group();
    let basis = heads_of(&events);

    let mut negative = equal_expense(group_id, ana, &[ana, bo], 12);
    negative.money.amount = BigDecimal::from(-5);
    let mut history = events.clone();
    history.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated { expense: negative },
        ana,
        vec![],
        basis.clone(),
        1,
    ));
    assert!(validate_candidate(&history).is_err());

    // Sub-cent fixed shares that do not total the amount.
    let mut bad_split = equal_expense(group_id, ana, &[ana, bo], 12);
    bad_split.money.splits = vec![
        Split {
            member_id: ana,
            kind: SplitKind::Fixed(BigDecimal::from(5)),
        },
        Split {
            member_id: bo,
            kind: SplitKind::Fixed(BigDecimal::from(6)),
        },
    ];
    bad_split.money.split_mode = SplitMode::Custom;
    let mut history = events.clone();
    history.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated { expense: bad_split },
        ana,
        vec![],
        basis.clone(),
        1,
    ));
    let error = validate_candidate(&history).expect_err("fixed shares must total");
    assert!(error.contains("total"), "{error}");

    // Ratios that do not sum to one.
    let mut bad_ratio = equal_expense(group_id, ana, &[ana, bo], 12);
    bad_ratio.money.splits = vec![
        Split {
            member_id: ana,
            kind: SplitKind::Ratio(Ratio::new(1.into(), 3.into()).unwrap()),
        },
        Split {
            member_id: bo,
            kind: SplitKind::Ratio(Ratio::new(1.into(), 3.into()).unwrap()),
        },
    ];
    let mut history = events.clone();
    history.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated { expense: bad_ratio },
        ana,
        vec![],
        basis,
        1,
    ));
    let error = validate_candidate(&history).expect_err("ratios must total 1");
    assert!(error.contains("total 1"), "{error}");
}

#[test]
fn settlement_obligation_and_rate_are_validated() {
    let (group_id, ana, bo, events) = two_member_group();
    let basis = heads_of(&events);

    // Same currency with a non-one rate is rejected even when the math works.
    let mut bad_rate = Settlement::same_currency(
        Uuid::new_v4(),
        group_id,
        ana,
        bo,
        BigDecimal::from(6),
        "EUR".to_string(),
        time(2),
    );
    bad_rate.exchange_rate = Ratio::new(2.into(), 1.into()).unwrap();
    bad_rate.obligation_amount = BigDecimal::from(12);
    let mut history = events.clone();
    history.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::SettlementRecorded {
            settlement: bad_rate,
        },
        ana,
        vec![],
        basis.clone(),
        1,
    ));
    let error = validate_candidate(&history).expect_err("same-currency rate must be 1/1");
    assert!(error.contains("1/1"), "{error}");

    // amount * rate must equal the obligation exactly.
    let mut bad_math = Settlement::same_currency(
        Uuid::new_v4(),
        group_id,
        ana,
        bo,
        BigDecimal::from(6),
        "EUR".to_string(),
        time(2),
    );
    bad_math.obligation_currency = "USD".to_string();
    bad_math.exchange_rate = Ratio::new(2.into(), 1.into()).unwrap();
    bad_math.obligation_amount = BigDecimal::from(13);
    let mut history = events.clone();
    history.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::SettlementRecorded {
            settlement: bad_math,
        },
        ana,
        vec![],
        basis.clone(),
        1,
    ));
    let error = validate_candidate(&history).expect_err("obligation must match conversion");
    assert!(error.contains("obligation"), "{error}");

    // A correct cross-currency settlement validates and applies the obligation.
    let mut good = Settlement::same_currency(
        Uuid::new_v4(),
        group_id,
        ana,
        bo,
        BigDecimal::from(6),
        "EUR".to_string(),
        time(2),
    );
    good.obligation_currency = "USD".to_string();
    good.exchange_rate = Ratio::new(2.into(), 1.into()).unwrap();
    good.obligation_amount = BigDecimal::from(12);
    let mut history = events.clone();
    history.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::SettlementRecorded {
            settlement: good.clone(),
        },
        ana,
        vec![],
        basis,
        1,
    ));
    let model = validate_candidate(&history).expect("valid cross-currency settlement");
    assert_eq!(model.settlements.len(), 1);
    assert_eq!(model.settlements[0].obligation_amount, BigDecimal::from(12));
    assert_eq!(model.settlements[0].obligation_currency, "USD");
}

#[test]
fn same_currency_settlement_in_a_non_home_currency_validates_exactly() {
    let (group_id, ana, bo, events) = two_member_group();
    let basis = heads_of(&events);

    // A USD payment in an EUR-home group (the record-payment sheet's
    // same-currency rate-one shape in an explicit obligation currency):
    // amount × rate == obligation exactly, same-currency rate 1/1.
    let settlement = Settlement::same_currency(
        Uuid::new_v4(),
        group_id,
        bo,
        ana,
        BigDecimal::from(10),
        "USD".to_string(),
        time(2),
    );
    let mut history = events.clone();
    history.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::SettlementRecorded {
            settlement: settlement.clone(),
        },
        bo,
        vec![],
        basis,
        1,
    ));
    let model = validate_candidate(&history).expect("same-currency USD settlement validates");
    assert_eq!(model.settlements.len(), 1);
    assert_eq!(model.settlements[0].currency, "USD");
    assert_eq!(model.settlements[0].obligation_currency, "USD");
    assert_eq!(model.settlements[0].obligation_amount, BigDecimal::from(10));
    assert_eq!(model.settlements[0].exchange_rate, Ratio::one());
    // The obligation moved in USD: Bo paid, so Bo's USD balance rises and
    // Ana's falls by the obligation amount.
    let balances = crate::accounting::exact_balances(group_id, &model.expenses, &model.settlements);
    let bo_usd = balances
        .get(&(bo, "USD".to_string()))
        .expect("Bo has a USD balance leg");
    let ana_usd = balances
        .get(&(ana, "USD".to_string()))
        .expect("Ana has a USD balance leg");
    assert_eq!(
        *bo_usd,
        crate::accounting::exact_decimal(&BigDecimal::from(10))
    );
    assert_eq!(
        *ana_usd,
        crate::accounting::exact_decimal(&BigDecimal::from(-10))
    );
}

#[test]
fn basis_cycles_are_rejected() {
    let (group_id, ana, _bo, events) = two_member_group();

    // Two changes that list each other's change ID in their basis.
    let change_a = Uuid::new_v4();
    let change_b = Uuid::new_v4();
    let event_a = envelope(
        Uuid::new_v4(),
        change_a,
        group_id,
        DomainEvent::GroupRenamed {
            display_name: "A".to_string(),
        },
        ana,
        vec![],
        vec![change_b],
        1,
    );
    let event_b = envelope(
        Uuid::new_v4(),
        change_b,
        group_id,
        DomainEvent::GroupRenamed {
            display_name: "B".to_string(),
        },
        ana,
        vec![],
        vec![change_a],
        1,
    );
    let mut cyclic = events.clone();
    cyclic.push(event_a);
    cyclic.push(event_b);

    let error = validate_candidate(&cyclic).expect_err("basis cycle");
    assert!(error.contains("cycle"), "{error}");
}

#[test]
fn concurrent_renames_resolve_by_causal_context_and_uuid_tiebreak() {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);
    let bo_added = events[2].id;

    // Two concurrent renames of Bo, both based on the creation heads.
    let change_a = Uuid::new_v4();
    let rename_a = envelope(
        Uuid::new_v4(),
        change_a,
        group_id,
        DomainEvent::MemberRenamed {
            member_id: bo,
            display_name: "Bob".to_string(),
        },
        ana,
        vec![bo_added],
        creation_heads.clone(),
        1,
    );
    let change_b = Uuid::new_v4();
    let rename_b = envelope(
        Uuid::new_v4(),
        change_b,
        group_id,
        DomainEvent::MemberRenamed {
            member_id: bo,
            display_name: "Bobby".to_string(),
        },
        ana,
        vec![bo_added],
        creation_heads.clone(),
        1,
    );
    let mut history = events.clone();
    history.push(rename_a.clone());
    history.push(rename_b.clone());

    let model = validate_candidate(&history).expect("concurrent renames are valid");
    // Both heads survive: the member record is genuinely concurrent.
    assert_eq!(model.record_heads[&bo].len(), 2);

    let index = CausalIndex::new(&history);
    // In A's own context only A's rename is visible.
    assert_eq!(
        index.historical_member_name(group_id, bo, change_a),
        Some("Bob".to_string())
    );
    assert_eq!(
        index.historical_member_name(group_id, bo, change_b),
        Some("Bobby".to_string())
    );

    // A later change that sees both renames but does not touch Bo: the two
    // renames are incomparable, so the greatest event UUID breaks the tie.
    let merge_change = Uuid::new_v4();
    let mut merge_basis = vec![change_a, change_b];
    merge_basis.sort();
    let merge = envelope(
        Uuid::new_v4(),
        merge_change,
        group_id,
        DomainEvent::GroupRenamed {
            display_name: "Merged".to_string(),
        },
        ana,
        vec![],
        merge_basis,
        2,
    );
    let mut merged = history.clone();
    merged.push(merge);
    validate_candidate(&merged).expect("merge change is valid");
    let index = CausalIndex::new(&merged);
    let expected = if rename_a.id > rename_b.id {
        "Bob"
    } else {
        "Bobby"
    };
    assert_eq!(
        index.historical_member_name(group_id, bo, merge_change),
        Some(expected.to_string()),
        "incomparable renames break ties by greatest event UUID"
    );
}

#[test]
fn removed_members_resolve_historical_names_and_commands_need_active_actors() {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);
    let bo_added = events[2].id;

    // Bo is renamed, then removed, in sequential changes.
    let rename = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::MemberRenamed {
            member_id: bo,
            display_name: "Robert".to_string(),
        },
        ana,
        vec![bo_added],
        creation_heads.clone(),
        1,
    );
    let mut after_rename = events.clone();
    after_rename.push(rename.clone());
    let remove = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::MemberRemoved { member_id: bo },
        ana,
        vec![rename.id],
        heads_of(&after_rename),
        2,
    );
    let mut history = after_rename.clone();
    history.push(remove.clone());

    let model = validate_candidate(&history).expect("removal after rename");
    let group = model.group(group_id).expect("group");
    assert!(group.member(bo).expect("tombstone").removed);

    // Historical name resolution still works after removal: the removed
    // member's recorded name comes from the causal context, not from a
    // later name or a fallback.
    let index = CausalIndex::new(&history);
    let remove_change = remove.change_id;
    assert_eq!(
        index.historical_member_name(group_id, bo, remove_change),
        Some("Robert".to_string())
    );

    // A command authored by the removed member afterwards is rejected.
    let mut late = history.clone();
    late.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::GroupRenamed {
            display_name: "Late".to_string(),
        },
        bo,
        vec![],
        heads_of(&history),
        3,
    ));
    let error = validate_candidate(&late).expect_err("removed actor");
    assert!(error.contains("actor"), "{error}");

    // But history authored by Bo while still active remains valid.
    let mut early = events.clone();
    early.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::GroupRenamed {
            display_name: "ByBo".to_string(),
        },
        bo,
        vec![],
        creation_heads,
        1,
    ));
    validate_candidate(&early).expect("active actor may author changes");
}

#[test]
fn concurrent_expense_and_removal_history_is_preserved() {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);

    // Concurrent with each other: an expense split across Ana and Bo, and
    // Bo's removal. Both based on the creation heads.
    let expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let expense_event = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: expense.clone(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    );
    let removal = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::MemberRemoved { member_id: bo },
        ana,
        vec![events[2].id],
        creation_heads,
        1,
    );
    let mut history = events.clone();
    history.push(expense_event.clone());
    history.push(removal.clone());

    // The expense references Bo, who is active in its own causal context
    // (the removal is concurrent, not an ancestor), so the history is
    // legitimate and must replay with both facts intact.
    let model = validate_candidate(&history).expect("concurrent expense + removal");
    assert_eq!(model.expenses.len(), 1);
    assert!(
        model
            .group(group_id)
            .expect("group")
            .member(bo)
            .expect("tombstone")
            .removed
    );
    assert_eq!(model.record_heads[&bo].len(), 1);

    // A later expense that includes Bo after the removal saw it is rejected.
    let mut late = history.clone();
    let late_expense = equal_expense(group_id, ana, &[ana, bo], 6);
    late.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: late_expense,
        },
        ana,
        vec![],
        heads_of(&history),
        2,
    ));
    let error = validate_candidate(&late).expect_err("removed member in later split");
    assert!(error.contains("split member"), "{error}");
}

#[test]
fn replay_is_independent_of_input_order_across_changes() {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);

    // Change 2: an expense. Change 3: a settlement. Change 4: a rename.
    let expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let expense_event = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: expense.clone(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    );
    let mut after_expense = events.clone();
    after_expense.push(expense_event.clone());
    let settlement = Settlement::same_currency(
        Uuid::new_v4(),
        group_id,
        bo,
        ana,
        BigDecimal::from(6),
        "EUR".to_string(),
        time(2),
    );
    let settlement_event = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::SettlementRecorded { settlement },
        ana,
        vec![],
        heads_of(&after_expense),
        2,
    );
    let mut after_settlement = after_expense.clone();
    after_settlement.push(settlement_event.clone());
    let rename_event = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::MemberRenamed {
            member_id: bo,
            display_name: "Robert".to_string(),
        },
        ana,
        vec![events[2].id],
        heads_of(&after_settlement),
        3,
    );
    let mut history = after_settlement.clone();
    history.push(rename_event.clone());

    let expected = validate_candidate(&history).expect("ordered history");

    // Reverse the change order in the input: the settlement now arrives
    // before the expense it causally follows, and the creation arrives last.
    let creation_change = events[0].change_id;
    let mut shuffled: Vec<EventEnvelope> = Vec::new();
    for change_id in [
        rename_event.change_id,
        settlement_event.change_id,
        expense_event.change_id,
        creation_change,
    ] {
        shuffled.extend(
            history
                .iter()
                .filter(|event| event.change_id == change_id)
                .cloned(),
        );
    }
    assert_eq!(shuffled.len(), history.len());
    let replayed = validate_candidate(&shuffled).expect("shuffled input still validates");
    assert_eq!(replayed.groups, expected.groups);
    assert_eq!(replayed.expenses, expected.expenses);
    assert_eq!(replayed.settlements, expected.settlements);
    assert_eq!(replayed.record_heads, expected.record_heads);
    assert_eq!(replayed.heads, expected.heads);
    assert_eq!(replayed.disputes, expected.disputes);
}

#[test]
fn concurrent_expense_versions_derive_a_dispute_and_resolution_merges() {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);

    let base_expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let create = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: base_expense.clone(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    );
    let mut after_create = events.clone();
    after_create.push(create.clone());
    let created_heads = heads_of(&after_create);

    // Two concurrent updates of the same expense (a conflict).
    let mut version_a = base_expense.clone();
    version_a.description = "Lunch A".to_string();
    let update_a = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_a,
        },
        ana,
        vec![create.id],
        created_heads.clone(),
        2,
    );
    let mut version_b = base_expense.clone();
    version_b.description = "Lunch B".to_string();
    let update_b = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_b,
        },
        bo,
        vec![create.id],
        created_heads,
        2,
    );
    let mut history = after_create.clone();
    history.push(update_a.clone());
    history.push(update_b.clone());

    let model = validate_candidate(&history).expect("concurrent updates");
    assert_eq!(model.record_heads[&base_expense.id].len(), 2);
    assert_eq!(model.disputes.len(), 1, "two heads derive one dispute");
    let dispute = &model.disputes[0];
    assert_eq!(dispute.expense_id, base_expense.id);
    assert_eq!(dispute.choices.len(), 2);

    // A resolution links every head and corrects the losing change.
    let mut heads = vec![update_a.id, update_b.id];
    heads.sort();
    let loser = if update_a.change_id < update_b.change_id {
        update_a.change_id
    } else {
        update_b.change_id
    };
    let mut resolution_payload = base_expense.clone();
    resolution_payload.description = "Lunch A".to_string();
    let mut resolution = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseResolved {
            expense_id: base_expense.id,
            outcome: ResolutionOutcome::Replacement {
                expense: resolution_payload,
            },
        },
        ana,
        heads,
        heads_of(&history),
        3,
    );
    resolution.corrects = Some(loser);
    let mut resolved = history.clone();
    resolved.push(resolution);

    let model = validate_candidate(&resolved).expect("resolution merges the DAG");
    assert_eq!(model.record_heads[&base_expense.id].len(), 1);
    assert!(model.disputes.is_empty(), "resolved dispute closes");
    assert_eq!(model.expenses[0].description, "Lunch A");

    // A deletion outcome resolves the same dispute by removing the record.
    let deletion = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseResolved {
            expense_id: base_expense.id,
            outcome: ResolutionOutcome::Deletion,
        },
        ana,
        vec![update_a.id, update_b.id],
        heads_of(&history),
        3,
    );
    let mut deleted = history.clone();
    deleted.push(deletion);
    let model = validate_candidate(&deleted).expect("deletion resolution merges the DAG");
    assert_eq!(model.record_heads[&base_expense.id].len(), 1);
    assert!(model.disputes.is_empty());
    assert!(
        model.expenses.is_empty(),
        "deletion outcome removes the expense"
    );
}

/// Build a history where two concurrent updates of the same expense edit
/// DIFFERENT field groups (one the description, one the amount). Returns the
/// model plus the base expense.
fn concurrent_disjoint_edits(description: &str, amount: i64) -> (Model, Expense) {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);
    let base_expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let create = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: base_expense.clone(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    );
    let mut after_create = events.clone();
    after_create.push(create.clone());
    let created_heads = heads_of(&after_create);

    let mut version_a = base_expense.clone();
    version_a.description = description.to_string();
    let update_a = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_a,
        },
        ana,
        vec![create.id],
        created_heads.clone(),
        2,
    );
    let mut version_b = base_expense.clone();
    version_b.money.amount = BigDecimal::from(amount);
    let update_b = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_b,
        },
        bo,
        vec![create.id],
        created_heads,
        2,
    );
    let mut history = after_create.clone();
    history.push(update_a);
    history.push(update_b);
    let model = validate_candidate(&history).expect("concurrent disjoint updates");
    (model, base_expense)
}

#[test]
fn concurrent_edits_of_different_fields_automerge() {
    let (model, base) = concurrent_disjoint_edits("Lunch A", 99);
    assert!(
        model.disputes.is_empty(),
        "disjoint field groups merge without a dispute"
    );
    assert_eq!(model.expenses.len(), 1);
    let merged = &model.expenses[0];
    assert_eq!(merged.id, base.id);
    assert_eq!(merged.description, "Lunch A", "title edit taken");
    assert_eq!(
        merged.money.amount,
        BigDecimal::from(99),
        "amount edit taken"
    );
    // Physical heads remain: a later resolution still links both.
    assert_eq!(model.record_heads[&base.id].len(), 2);
}

#[test]
fn automerge_is_independent_of_input_order() {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);
    let base_expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let create = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: base_expense.clone(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    );
    let mut after_create = events.clone();
    after_create.push(create.clone());
    let created_heads = heads_of(&after_create);
    let mut version_a = base_expense.clone();
    version_a.description = "Lunch A".to_string();
    let update_a = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_a,
        },
        ana,
        vec![create.id],
        created_heads.clone(),
        2,
    );
    let mut version_b = base_expense.clone();
    version_b.money.amount = BigDecimal::from(99);
    let update_b = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_b,
        },
        bo,
        vec![create.id],
        created_heads,
        2,
    );
    let mut forward = after_create.clone();
    forward.push(update_a.clone());
    forward.push(update_b.clone());
    let mut reverse = after_create.clone();
    reverse.push(update_b);
    reverse.push(update_a);
    let a = validate_candidate(&forward).unwrap();
    let b = validate_candidate(&reverse).unwrap();
    assert_eq!(a.expenses, b.expenses, "merge is deterministic");
    assert_eq!(a.disputes.len(), b.disputes.len());
}

#[test]
fn concurrent_edits_of_the_same_field_stay_a_dispute() {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);
    let base_expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let create = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: base_expense.clone(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    );
    let mut after_create = events.clone();
    after_create.push(create.clone());
    let created_heads = heads_of(&after_create);
    let mut version_a = base_expense.clone();
    version_a.description = "Lunch A".to_string();
    let mut version_b = base_expense.clone();
    version_b.description = "Lunch B".to_string();
    let update_a = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_a,
        },
        ana,
        vec![create.id],
        created_heads.clone(),
        2,
    );
    let update_b = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_b,
        },
        bo,
        vec![create.id],
        created_heads,
        2,
    );
    let mut history = after_create.clone();
    history.push(update_a);
    history.push(update_b);
    let model = validate_candidate(&history).expect("concurrent same-field updates");
    assert_eq!(model.disputes.len(), 1, "same-group conflict needs a human");
    assert_eq!(model.disputes[0].choices.len(), 2);
}

#[test]
fn delete_vs_edit_stays_a_dispute() {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);
    let base_expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let create = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: base_expense.clone(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    );
    let mut after_create = events.clone();
    after_create.push(create.clone());
    let created_heads = heads_of(&after_create);
    let mut version_a = base_expense.clone();
    version_a.description = "Lunch A".to_string();
    let update_a = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_a,
        },
        ana,
        vec![create.id],
        created_heads.clone(),
        2,
    );
    let delete_b = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseDeleted {
            expense_id: base_expense.id,
        },
        bo,
        vec![create.id],
        created_heads,
        2,
    );
    let mut history = after_create.clone();
    history.push(update_a);
    history.push(delete_b);
    let model = validate_candidate(&history).expect("delete vs edit");
    assert_eq!(
        model.disputes.len(),
        1,
        "delete mixed with an edit needs a human"
    );
    assert!(
        model.disputes[0]
            .choices
            .iter()
            .any(|c| c.expense.is_none()),
        "the deletion stays available as a choice"
    );
}

#[test]
fn automerge_falls_back_to_dispute_when_the_merged_version_is_invalid() {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);
    let bo_added = events[2].id;
    let base_expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let create = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: base_expense.clone(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    );
    let mut after_create = events.clone();
    after_create.push(create.clone());
    let created_heads = heads_of(&after_create);

    // Disjoint concurrent edits (description vs amount) that would auto-merge…
    let mut version_a = base_expense.clone();
    version_a.description = "Lunch A".to_string();
    let update_a = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_a,
        },
        ana,
        vec![create.id],
        created_heads.clone(),
        2,
    );
    let mut version_b = base_expense.clone();
    version_b.money.amount = BigDecimal::from(99);
    let update_b = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_b,
        },
        bo,
        vec![create.id],
        created_heads.clone(),
        2,
    );
    // …plus a concurrent removal of a split member that the edits' basis
    // context never saw. The merged expense still references the removed
    // member, so validation rejects it and the record stays a dispute.
    let remove_bo = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::MemberRemoved { member_id: bo },
        ana,
        vec![bo_added],
        creation_heads,
        2,
    );
    let mut history = after_create.clone();
    history.push(update_a);
    history.push(update_b);
    history.push(remove_bo);

    let model = validate_candidate(&history).expect("concurrent edits and removal");
    assert_eq!(model.record_heads[&base_expense.id].len(), 2);
    assert_eq!(
        model.disputes.len(),
        1,
        "a merged version that fails validation falls back to a dispute"
    );
    assert_eq!(model.disputes[0].choices.len(), 2);
}

#[test]
fn three_heads_merge_when_one_distinct_value_differs_from_the_base() {
    let (group_id, ana, bo, events) = two_member_group();
    let creation_heads = heads_of(&events);
    let base_expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let create = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: base_expense.clone(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    );
    let mut after_create = events.clone();
    after_create.push(create.clone());
    let created_heads = heads_of(&after_create);

    let mut version_a = base_expense.clone();
    version_a.description = "Lunch A".to_string();
    let update_a = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_a,
        },
        ana,
        vec![create.id],
        created_heads.clone(),
        2,
    );
    let mut version_b = base_expense.clone();
    version_b.money.amount = BigDecimal::from(99);
    let update_b = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_b,
        },
        bo,
        vec![create.id],
        created_heads.clone(),
        2,
    );
    // A third concurrent edit that agrees with update_a on the description.
    let mut version_c = base_expense.clone();
    version_c.description = "Lunch A".to_string();
    let update_c = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseUpdated {
            expense_id: base_expense.id,
            expense: version_c,
        },
        bo,
        vec![create.id],
        created_heads,
        2,
    );
    let mut history = after_create.clone();
    history.push(update_a);
    history.push(update_b);
    history.push(update_c);

    let model = validate_candidate(&history).expect("three concurrent updates");
    assert_eq!(model.record_heads[&base_expense.id].len(), 3);
    assert!(
        model.disputes.is_empty(),
        "the single distinct non-base value per field wins"
    );
    let merged = &model.expenses[0];
    assert_eq!(merged.description, "Lunch A");
    assert_eq!(merged.money.amount, BigDecimal::from(99));
}

#[test]
fn member_references_resolve_against_the_basis_context_only() {
    let (group_id, ana, _bo, events) = two_member_group();
    let creation_heads = heads_of(&events);

    // A change that registers a member and references them in an expense in
    // the SAME change is refused: references resolve against the basis
    // causal context, never the change's own events.
    let cy = Uuid::new_v4();
    let change_id = Uuid::new_v4();
    let mut same_change = events.clone();
    same_change.push(envelope(
        Uuid::new_v4(),
        change_id,
        group_id,
        DomainEvent::MemberAdded {
            member_id: cy,
            display_name: "Cy".to_string(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    ));
    same_change.push(envelope(
        Uuid::new_v4(),
        change_id,
        group_id,
        DomainEvent::ExpenseCreated {
            expense: equal_expense(group_id, cy, &[cy], 12),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    ));
    let error =
        validate_candidate(&same_change).expect_err("same-change member reference must fail");
    assert!(error.contains("not an active member"), "{error}");

    // Settlements resolve from/to against the basis only, too.
    let mut same_change_settlement = events.clone();
    same_change_settlement.push(envelope(
        Uuid::new_v4(),
        change_id,
        group_id,
        DomainEvent::MemberAdded {
            member_id: cy,
            display_name: "Cy".to_string(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    ));
    same_change_settlement.push(envelope(
        Uuid::new_v4(),
        change_id,
        group_id,
        DomainEvent::SettlementRecorded {
            settlement: Settlement::same_currency(
                Uuid::new_v4(),
                group_id,
                cy,
                ana,
                BigDecimal::from(6),
                "EUR".to_string(),
                time(1),
            ),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    ));
    let error = validate_candidate(&same_change_settlement)
        .expect_err("same-change settlement reference must fail");
    assert!(error.contains("not active"), "{error}");

    // The same reference in a LATER change (the registration is in its
    // basis) is accepted.
    let mut later = events.clone();
    later.push(envelope(
        Uuid::new_v4(),
        change_id,
        group_id,
        DomainEvent::MemberAdded {
            member_id: cy,
            display_name: "Cy".to_string(),
        },
        ana,
        vec![],
        creation_heads.clone(),
        1,
    ));
    let later_heads = heads_of(&later);
    later.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: equal_expense(group_id, cy, &[cy], 12),
        },
        ana,
        vec![],
        later_heads,
        2,
    ));
    validate_candidate(&later).expect("basis-context reference is accepted");

    // The atomic creation change is the single approved exception: its
    // same-change creator registration satisfies references to the creator.
    let creation_change = Uuid::new_v4();
    let mut creation_with_expense = creation(creation_change, group_id, ana, "Ana", &[]);
    creation_with_expense.push(envelope(
        Uuid::new_v4(),
        creation_change,
        group_id,
        DomainEvent::ExpenseCreated {
            expense: equal_expense(group_id, ana, &[ana], 12),
        },
        ana,
        vec![],
        vec![],
        0,
    ));
    validate_candidate(&creation_with_expense)
        .expect("the creator exception applies inside the creation change");

    // ...but only for the creator: a staged member referenced by an expense
    // in the same creation change is still refused.
    let staged = Uuid::new_v4();
    let staged_change = Uuid::new_v4();
    let mut creation_staged = creation(staged_change, group_id, ana, "Ana", &[(staged, "Dee")]);
    creation_staged.push(envelope(
        Uuid::new_v4(),
        staged_change,
        group_id,
        DomainEvent::ExpenseCreated {
            expense: equal_expense(group_id, staged, &[staged], 12),
        },
        ana,
        vec![],
        vec![],
        0,
    ));
    let error = validate_candidate(&creation_staged)
        .expect_err("staged member reference in the creation change must fail");
    assert!(error.contains("not an active member"), "{error}");
}

#[test]
fn wire_roundtrip_preserves_envelopes_and_reducer_rejects_bad_candidates() {
    let (group_id, ana, bo, events) = two_member_group();
    let expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let mut history = events.clone();
    history.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated {
            expense: expense.clone(),
        },
        ana,
        vec![],
        heads_of(&events),
        1,
    ));
    let settlement = Settlement::same_currency(
        Uuid::new_v4(),
        group_id,
        bo,
        ana,
        BigDecimal::from(6),
        "EUR".to_string(),
        time(2),
    );
    history.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::SettlementRecorded { settlement },
        ana,
        vec![],
        heads_of(&history),
        2,
    ));

    // Every envelope survives the explicit DTO conversion unchanged.
    let values: Vec<serde_json::Value> = history.iter().map(wire::envelope_to_value).collect();
    // Timestamps serialize in the storage canonical profile: whole seconds
    // with the UTC "Z" suffix (YYYY-MM-DDTHH:MM:SSZ).
    for value in &values {
        let at = value["at"].as_str().expect("at is a string");
        assert_eq!(at.len(), 20, "canonical timestamp length: {at}");
        assert!(at.ends_with('Z'), "canonical timestamp suffix: {at}");
    }
    let decoded: Vec<EventEnvelope> = values
        .iter()
        .map(wire::envelope_from_value)
        .collect::<Result<_, _>>()
        .expect("wire decode");
    assert_eq!(decoded, history);

    // The reducer rebuilds the same model from wire values and ignores the
    // prior state entirely. The reducer never emits a replay-derived
    // "session" key: storage overlays the document's device-local session on
    // load, and nothing replay-derived may be clobbered by that overlay.
    let model = validate_candidate(&history).expect("valid history");
    let (reduced, open_conflicts) =
        reducer_json(serde_json::Value::Null, &values).expect("reducer accepts");
    let mut expected = serde_json::to_value(&model).expect("model JSON");
    expected
        .as_object_mut()
        .expect("model is an object")
        .remove("session");
    assert_eq!(reduced, expected);
    assert_eq!(open_conflicts, model.disputes.len());
    let (reduced_over_state, _) =
        reducer_json(serde_json::json!({"groups": [{"id": "stale"}]}), &values)
            .expect("reducer ignores prior state");
    assert_eq!(reduced_over_state, expected);

    // A malformed candidate is rejected; the reducer returns an error rather
    // than a partially mutated state. The malformed amount is injected into
    // the expense.created event — where `amount` is a real, validated wire
    // field — under a fresh event id, change id and expense id, so the
    // rejection cannot come from a duplicate id or any other structural
    // rule: it must come from amount validation itself.
    let expense_index = history
        .iter()
        .position(|event| event.event_type == "expense.created")
        .expect("fixture contains an expense.created event");
    for (label, amount) in [
        // Exponent notation is not a canonical decimal string (wire rule).
        ("non-canonical exponent", serde_json::json!("1e2")),
        // Canonical on the wire, but the reducer's money validation refuses
        // a non-positive expense amount.
        ("non-positive", serde_json::json!("0")),
    ] {
        let mut bad_values = values.clone();
        let mut bad = wire::envelope_to_value(&history[expense_index]);
        bad["id"] = serde_json::json!(Uuid::new_v4());
        bad["change_id"] = serde_json::json!(Uuid::new_v4());
        bad["payload"]["expense"]["id"] = serde_json::json!(Uuid::new_v4());
        bad["payload"]["expense"]["money"]["amount"] = amount;
        bad_values.push(bad);
        let error = reducer_json(serde_json::Value::Null, &bad_values)
            .expect_err("malformed amount must be rejected");
        assert!(
            error.contains("amount"),
            "{label}: the rejection is about the amount, got: {error}"
        );
        assert!(
            !error.contains("duplicate"),
            "{label}: the rejection is not a duplicate id, got: {error}"
        );
    }

    // Unknown fields pass through the flatten capture without breaking decode.
    let mut extended = wire::envelope_to_value(&history[0]);
    extended["future_field"] = serde_json::json!({"nested": true});
    let decoded = wire::envelope_from_value(&extended).expect("unknown fields tolerated");
    assert_eq!(decoded.id, history[0].id);
}

#[test]
fn reducer_rejects_cross_group_and_unknown_actor_candidates() {
    let (group_id, ana, _bo, events) = two_member_group();

    // An imported history may use the "unknown" actor string...
    let mut imported = events.clone();
    let rename = envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::GroupRenamed {
            display_name: "Imported".to_string(),
        },
        ana,
        vec![],
        heads_of(&events),
        1,
    );
    let mut unknown_actor = rename.clone();
    unknown_actor.by = "unknown".to_string();
    imported.push(unknown_actor);
    validate_candidate(&imported).expect("unknown actor allowed for imported history");

    // ...but a non-UUID, non-unknown actor string is malformed.
    let mut malformed = events.clone();
    let mut bad = rename.clone();
    bad.by = "not-a-uuid".to_string();
    malformed.push(bad);
    let error = validate_candidate(&malformed).expect_err("malformed actor");
    assert!(error.contains("actor"), "{error}");
}

#[test]
fn model_replay_matches_validate_candidate() {
    let (group_id, ana, bo, events) = two_member_group();
    let expense = equal_expense(group_id, ana, &[ana, bo], 12);
    let mut history = events.clone();
    history.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated { expense },
        ana,
        vec![],
        heads_of(&events),
        1,
    ));
    let via_validator = validate_candidate(&history).expect("validator");
    let via_model = Model::replay(&history).expect("Model::replay");
    assert_eq!(via_validator.groups, via_model.groups);
    assert_eq!(via_validator.expenses, via_model.expenses);
    assert_eq!(via_validator.record_heads, via_model.record_heads);
    assert_eq!(via_validator.heads, via_model.heads);
}

/// Append one expense event to a group history with a fresh change ID.
fn push_expense(events: &mut Vec<EventEnvelope>, group_id: Uuid, by: Uuid, expense: Expense) {
    let basis = heads_of(events);
    events.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::ExpenseCreated { expense },
        by,
        vec![],
        basis,
        1,
    ));
}

fn rated_expense(
    group_id: Uuid,
    payer: Uuid,
    members: &[Uuid],
    rate: (i64, i64),
    converted: &str,
    converted_currency: &str,
) -> Expense {
    let mut expense = equal_expense(group_id, payer, members, 100);
    expense.money.exchange_rate =
        Some(Ratio::new(BigInt::from(rate.0), BigInt::from(rate.1)).unwrap());
    expense.money.converted_amount = Some(BigDecimal::from_str(converted).unwrap());
    expense.money.converted_currency = Some(converted_currency.to_string());
    expense
}

#[test]
fn rated_expense_replays_when_the_frozen_conversion_is_exact() {
    let (group_id, ana, bo, mut events) = two_member_group();
    // CHF 100 at "1 CHF = 0.952 EUR" (119/125) → tracked as EUR 95.20.
    let mut expense = rated_expense(group_id, ana, &[ana, bo], (119, 125), "95.2", "EUR");
    expense_currency_to_chf(&mut expense);
    push_expense(&mut events, group_id, ana, expense);
    let model = validate_candidate(&events).expect("exact conversion replays");
    let stored = model
        .expenses
        .iter()
        .find(|e| e.group_id == group_id)
        .unwrap();
    assert_eq!(stored.tracking_currency(), "EUR");
    assert_eq!(stored.tracking_amount().to_string(), "95.2");
}

fn expense_currency_to_chf(expense: &mut Expense) {
    expense.currency = "CHF".to_string();
}

#[test]
fn rated_expense_replay_rejects_mismatched_or_malformed_conversions() {
    let (group_id, ana, bo, events) = two_member_group();

    // Converted amount that does not match amount × rate.
    let mut bad = events.clone();
    let mut expense = rated_expense(group_id, ana, &[ana, bo], (119, 125), "95.3", "EUR");
    expense_currency_to_chf(&mut expense);
    push_expense(&mut bad, group_id, ana, expense);
    assert!(
        validate_candidate(&bad)
            .expect_err("mismatched converted amount")
            .contains("converted")
    );

    // Same-currency conversion.
    let mut bad = events.clone();
    let mut expense = rated_expense(group_id, ana, &[ana, bo], (1, 1), "100", "CHF");
    expense_currency_to_chf(&mut expense);
    push_expense(&mut bad, group_id, ana, expense);
    assert!(
        validate_candidate(&bad)
            .expect_err("same-currency conversion")
            .contains("differ")
    );

    // Unreduced rate (constructed directly; Ratio::new would reduce it).
    let mut bad = events.clone();
    let mut expense = rated_expense(group_id, ana, &[ana, bo], (119, 125), "95.2", "EUR");
    expense.money.exchange_rate = Some(Ratio {
        numerator: BigInt::from(238),
        denominator: BigInt::from(250),
    });
    expense_currency_to_chf(&mut expense);
    push_expense(&mut bad, group_id, ana, expense);
    assert!(
        validate_candidate(&bad)
            .expect_err("unreduced rate")
            .contains("reduced")
    );

    // Only some of the trio present.
    let mut bad = events.clone();
    let mut expense = equal_expense(group_id, ana, &[ana, bo], 100);
    expense_currency_to_chf(&mut expense);
    expense.money.converted_currency = Some("EUR".to_string());
    push_expense(&mut bad, group_id, ana, expense);
    assert!(
        validate_candidate(&bad)
            .expect_err("partial trio")
            .contains("all present or all absent")
    );
}

#[test]
fn home_currency_set_replays_and_defaults_to_eur() {
    let (group_id, ana, _bo, mut events) = two_member_group();
    // Never set: defaults to EUR.
    let model = validate_candidate(&events).expect("valid creation");
    assert_eq!(model.group(group_id).unwrap().home_currency(), "EUR");

    let basis = heads_of(&events);
    events.push(envelope(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_id,
        DomainEvent::GroupHomeCurrencySet {
            home_currency: "CHF".to_string(),
        },
        ana,
        vec![],
        basis,
        1,
    ));
    let model = validate_candidate(&events).expect("home currency set replays");
    assert_eq!(model.group(group_id).unwrap().home_currency(), "CHF");
}
