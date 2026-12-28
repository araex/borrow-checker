//! Regression: datasets written through the production `Storage` API must load
//! through the APPLICATION reducer (full-candidate core validation), not a
//! dummy one. The published bc-40c3-test dataset originally failed here because
//! the writer used flat payloads and empty causal bases; commits in this file
//! pin the conformant shapes (wire-codec payloads, non-empty `basis` for changes
//! to an existing group).

mod common;

use borrowchecker_core::domain::{
    DomainEvent, Expense, MoneySplit, Ratio, Split, SplitKind, SplitMode,
};
use borrowchecker_core::wire::payload_to_wire;
use borrowchecker_storage::testing;
use borrowchecker_storage::{HistoryScope, Reducer, Storage};
use common::*;
use uuid::Uuid;

/// The application reducer: project storage envelopes through the core wire
/// codec and run full-candidate validation, exactly like the shell's
/// `persist::reducer`.
fn app_reducer() -> Reducer {
    std::sync::Arc::new(|state, envelopes| {
        let entries: Vec<serde_json::Value> = envelopes
            .iter()
            .map(|e| serde_json::from_slice(e.canonical_bytes()).expect("canonical bytes are JSON"))
            .collect();
        borrowchecker_core::replay::reducer_json(state, &entries).map(|(state, open_conflicts)| {
            borrowchecker_storage::Fold {
                state,
                open_conflicts,
            }
        })
    })
}

fn app_adapter(dir: &std::path::Path) -> borrowchecker_storage_git::GitStorage {
    borrowchecker_storage_git::open(local_config(dir), app_reducer())
        .expect("open adapter with the app reducer")
}

#[test]
fn written_dataset_loads_through_the_app_reducer() {
    let dir = temp_dir("core-reducer");
    let storage = app_adapter(&dir.join("repo"));
    let creator = Uuid::new_v4();
    let group = Uuid::new_v4();

    // Group creation (empty basis is correct for a new group).
    let create = testing::create_group_change(Uuid::new_v4(), group, creator, 0);
    let v1 = storage.commit(&create).unwrap();

    // An expense change on the existing group: wire-codec payload and the
    // group's causal head as basis.
    let expense = Expense {
        id: Uuid::new_v4(),
        group_id: group,
        description: "Dinner".into(),
        paid_by: creator,
        currency: "CHF".into(),
        datetime: chrono::DateTime::parse_from_rfc3339("2026-12-27T10:15:30Z")
            .unwrap()
            .to_utc(),
        money: MoneySplit {
            amount: "12.5".parse().unwrap(),
            splits: vec![Split {
                member_id: creator,
                kind: SplitKind::Ratio(Ratio::equal_share(1).unwrap()),
            }],
            split_mode: SplitMode::Equal,
            exchange_rate: None,
            converted_amount: None,
            converted_currency: None,
        },
    };
    let mut entry = testing::entry(Uuid::new_v4(), Uuid::new_v4(), group, "expense.created");
    entry.payload = payload_to_wire(&DomainEvent::ExpenseCreated {
        expense: expense.clone(),
    });
    entry.at = "2026-12-27T10:15:30Z".to_string();
    entry.by = creator.to_string();
    entry.basis = vec![create.change_id];
    let change = testing::change(entry.change_id, v1, vec![entry]);
    let v2 = storage.commit(&change).unwrap();
    assert_eq!(v2, v1 + 1);

    // The load path a device takes after syncing: full-candidate validation
    // through the app reducer must accept the dataset.
    let loaded = storage.load().unwrap().expect("dataset loads");
    assert_eq!(loaded.version, v2);
    let model: serde_json::Value = loaded.state;
    assert_eq!(model["groups"].as_array().unwrap().len(), 1);
    assert_eq!(model["expenses"].as_array().unwrap().len(), 1);
    assert_eq!(model["expenses"][0]["money"]["amount"], "12.5");
    assert_eq!(storage.read_history(HistoryScope::All).unwrap().len(), 3);

    // A second adapter over the same repository agrees.
    let reader = app_adapter(&dir.join("repo"));
    assert!(reader.load().unwrap().is_some());

    cleanup(&dir);
}
