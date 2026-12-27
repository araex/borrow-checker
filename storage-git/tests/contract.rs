//! The git adapter must satisfy the shared storage contract unchanged,
//! including the multi-group conformance matrix.

mod common;

use borrowchecker_storage::testing;
use borrowchecker_storage::{LookupOutcome, Storage};
use common::*;
use uuid::Uuid;

#[test]
fn git_adapter_satisfies_shared_contract() {
    let dir = temp_dir("contract");
    // Each factory call gets its own fresh directory: the suite may call a
    // factory more than once and expects a pristine adapter every time.
    let counter = std::sync::atomic::AtomicUsize::new(0);
    let fresh = || {
        let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        local_adapter(&dir.join(format!("s{n}")))
    };
    testing::exercise_contract(&fresh());
    testing::exercise_lookup_contract(&fresh());
    testing::exercise_multi_group_contract(&fresh());
    testing::exercise_session_contract(fresh, fresh);
    testing::exercise_group_transfer_contract(fresh, fresh);
    testing::exercise_dataset_transfer_contract(fresh, fresh);
    testing::exercise_append_identity_cases(&fresh());
    testing::exercise_import_identity_cases(fresh, fresh);
    testing::exercise_backup_empty_cases(fresh);
    cleanup(&dir);
}

#[test]
fn committed_state_and_receipts_survive_reopen() {
    let dir = temp_dir("reopen");
    let repo = dir.join("repo");
    let storage = local_adapter(&repo);
    let group_id = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let original = testing::create_group_change(Uuid::new_v4(), group_id, creator, 0);
    let session_only = testing::change(Uuid::new_v4(), 1, vec![]);
    assert_eq!(storage.commit(&original).unwrap(), 1);
    assert_eq!(storage.commit(&session_only).unwrap(), 2);

    let reopened = local_adapter(&repo);
    assert_eq!(reopened.current_version().unwrap(), 2);
    let loaded = reopened.load().unwrap().expect("state after reopen");
    assert_eq!(loaded.version, 2);
    assert_eq!(
        loaded.state,
        serde_json::json!({ "events": original.events.len() as u64 })
    );
    assert!(loaded.manifest.is_some());
    assert_eq!(
        reopened.lookup_change(&original).unwrap(),
        Some(LookupOutcome::CommittedIdentical)
    );
    assert_eq!(
        reopened.lookup_change(&session_only).unwrap(),
        Some(LookupOutcome::CommittedIdentical)
    );
    // Idempotent retry after reopen: no version bump.
    assert_eq!(reopened.commit(&original).unwrap(), 2);
    cleanup(&dir);
}

#[test]
fn session_only_first_commit_initializes_manifest_locally() {
    let dir = temp_dir("session-first");
    let storage = local_adapter(&dir.join("repo"));
    let session_only = testing::change_with_session(
        Uuid::new_v4(),
        0,
        vec![],
        serde_json::json!({ "screen": "Home" }),
    );
    assert_eq!(storage.commit(&session_only).unwrap(), 1);
    let loaded = storage.load().unwrap().expect("state");
    assert!(loaded.manifest.is_some(), "manifest initialized");
    assert_eq!(loaded.state["local_session"]["screen"], "Home");
    assert!(
        loaded.pending.is_empty(),
        "local-only storage has no pending"
    );
    cleanup(&dir);
}
