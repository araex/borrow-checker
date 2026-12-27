#![cfg(feature = "test-controls")]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use storage::memory::{MemoryRemote, MemoryStore};
use storage::{
    Envelope, ErrorKind, EventLog, LogRevision, RemoteToken, StorageError, ValidationSnapshot,
};

fn accept(_: &ValidationSnapshot<LogRevision, RemoteToken>) -> Result<(), String> {
    Ok(())
}

fn append(store: &MemoryStore, events: &[Envelope]) {
    let revision = store.load().unwrap().revision;
    store.append(&revision, events).unwrap();
}

fn error_kind<R>(result: &storage::SyncResult<R>) -> Option<ErrorKind> {
    result.storage_error().map(|error| error.kind())
}

fn setup_unsettled() -> (MemoryStore, MemoryRemote, StorageError) {
    let remote = MemoryRemote::new();
    let store = MemoryStore::bound(&remote).unwrap();
    append(&store, &[group_created(EVENT_A, GROUP)]);
    remote.lose_next_write_reply(Vec::new()).unwrap();
    let cause = StorageError::new(ErrorKind::Network, "first observation failed");
    remote
        .fail_observation_after_successes(1, cause.clone())
        .unwrap();
    let result = store.sync(accept);
    assert_eq!(result.storage_error(), Some(&cause));
    assert!(!result.pushed);
    let inspection = store.inspect_unconditional().unwrap();
    assert!(inspection.unsettled.is_some());
    assert!(inspection.accepted.is_none());
    assert_eq!(inspection.snapshot.pending_ids, vec![EVENT_A]);
    (store, remote, cause)
}

#[test]
fn case_27_lost_reply_then_observation_error_recovers_without_resend() {
    let (store, remote, cause) = setup_unsettled();
    let before = store.inspect_unconditional().unwrap();
    let attempt = before.unsettled.as_ref().unwrap();
    assert_eq!(attempt.outgoing.len(), 1);
    assert_eq!(attempt.outgoing[0].id(), EVENT_A);
    assert_eq!(before.snapshot.pending_ids, vec![EVENT_A]);
    assert!(before.accepted.is_none());
    assert_eq!(remote.counters().unwrap().writes, 1);
    assert_eq!(remote.counters().unwrap().observations, 2);
    assert_eq!(remote.pending_faults().unwrap(), 0);

    // Inspection is independent: it consumes no observation and runs no recovery.
    let observed = remote.inspect_unconditional().unwrap().unwrap();
    assert_eq!(observed.event_bytes().len(), 1);
    assert_eq!(remote.counters().unwrap().observations, 2);
    assert!(store.inspect_unconditional().unwrap().unsettled.is_some());

    let result = store.sync(accept);
    assert!(result.pushed, "{:?}", result.failure);
    assert_eq!(result.integrated, 0);
    let after = store.inspect_unconditional().unwrap();
    assert!(after.unsettled.is_none());
    assert!(after.snapshot.pending_ids.is_empty());
    let accepted = after.accepted.unwrap();
    assert_eq!(accepted.token, *observed.token());
    assert_eq!(accepted.baseline.len(), 1);
    assert_eq!(
        accepted.baseline[0].canonical_bytes(),
        observed.event_bytes()[0]
    );
    assert_eq!(
        remote.counters().unwrap().writes,
        1,
        "recovery resent the push"
    );
    assert_eq!(remote.counters().unwrap().observations, 4);
    assert_eq!(cause.kind(), ErrorKind::Network);
}

#[test]
fn immediate_reconciliation_has_a_fault_free_control() {
    let remote = MemoryRemote::new();
    let store = MemoryStore::bound(&remote).unwrap();
    append(&store, &[group_created(EVENT_A, GROUP)]);
    remote.lose_next_write_reply(Vec::new()).unwrap();

    let result = store.sync(accept);
    assert!(result.pushed, "{:?}", result.failure);
    let inspection = store.inspect_unconditional().unwrap();
    assert!(inspection.unsettled.is_none());
    assert!(inspection.snapshot.pending_ids.is_empty());
    assert_eq!(inspection.accepted.unwrap().baseline.len(), 1);
    assert_eq!(remote.counters().unwrap().writes, 1);
    assert_eq!(remote.counters().unwrap().observations, 2);
    assert_eq!(remote.pending_faults().unwrap(), 0);
}

#[test]
fn reconciliation_accepts_only_pushed_baseline_and_later_fetches_extras() {
    let remote = MemoryRemote::new();
    let store = MemoryStore::bound(&remote).unwrap();
    let created = group_created(EVENT_A, GROUP);
    let extra = event(EVENT_B, "entity.added", &[]);
    append(&store, std::slice::from_ref(&created));
    remote
        .lose_next_write_reply(raw_bytes(std::slice::from_ref(&extra)))
        .unwrap();

    let first = store.sync(accept);
    assert!(first.pushed, "{:?}", first.failure);
    let inspection = store.inspect_unconditional().unwrap();
    assert_eq!(
        inspection.snapshot.events.len(),
        1,
        "recovery integrated an extra"
    );
    assert!(inspection.snapshot.pending_ids.is_empty());
    let accepted = inspection.accepted.unwrap();
    assert_eq!(accepted.baseline, vec![created.clone()]);
    let observed = remote.inspect_unconditional().unwrap().unwrap();
    assert_eq!(accepted.token, *observed.token());
    assert_eq!(observed.event_bytes().len(), 2);
    assert_eq!(remote.counters().unwrap().writes, 1);

    let calls = AtomicUsize::new(0);
    let second = store.sync(|snapshot| {
        calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(snapshot.delta().len(), 1);
        assert_eq!(snapshot.delta()[0].id(), EVENT_B);
        Ok::<(), String>(())
    });
    assert!(second.pushed, "{:?}", second.failure);
    assert_eq!(second.integrated, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let after = store.inspect_unconditional().unwrap();
    assert_eq!(after.snapshot.events.len(), 2);
    assert_eq!(after.accepted.unwrap().baseline.len(), 2);
    assert!(after.snapshot.pending_ids.is_empty());
    assert_eq!(
        remote.counters().unwrap().writes,
        1,
        "covered outgoing set wrote"
    );
}

#[test]
fn case_30_observation_network_failure_has_a_fault_free_control() {
    for fail in [false, true] {
        let remote = MemoryRemote::new();
        let store = MemoryStore::bound(&remote).unwrap();
        append(&store, &[group_created(EVENT_A, GROUP)]);
        let before = store.inspect_unconditional().unwrap();
        if fail {
            remote
                .fail_next_observation(StorageError::new(ErrorKind::Network, "offline"))
                .unwrap();
        }
        let result = store.sync(accept);
        if fail {
            assert_eq!(error_kind(&result), Some(ErrorKind::Network));
            assert_eq!(result.storage_error().unwrap().message(), "offline");
            let after = store.inspect_unconditional().unwrap();
            assert_eq!(after.snapshot, before.snapshot);
            assert_eq!(remote.counters().unwrap().writes, 0);
            assert_eq!(remote.counters().unwrap().observations, 1);
            assert_eq!(remote.pending_faults().unwrap(), 0);
        } else {
            assert!(result.pushed, "{:?}", result.failure);
            assert!(store.load().unwrap().pending_ids.is_empty());
            assert_eq!(remote.counters().unwrap().writes, 1);
        }
    }
}

#[test]
fn recovery_observation_error_table_for_local_sync_and_binding_entries() {
    for operation in ["load", "append", "sync", "same-bind", "different-bind"] {
        let (store, old_remote, first_cause) = setup_unsettled();
        let cause = StorageError::new(ErrorKind::Auth, format!("{operation} observation"));
        old_remote.fail_next_observation(cause.clone()).unwrap();
        let before = store.inspect_unconditional().unwrap();
        let old_observations = old_remote.counters().unwrap().observations;
        let new_remote = MemoryRemote::new();

        match operation {
            "load" => {
                store.load().unwrap();
            }
            "append" => {
                store
                    .append(
                        &before.snapshot.revision,
                        &[event(EVENT_B, "entity.added", &[])],
                    )
                    .unwrap();
            }
            "sync" => {
                let result = store.sync(accept);
                assert_eq!(result.storage_error(), Some(&cause));
            }
            "same-bind" => {
                assert_eq!(store.bind(&old_remote), Err(cause.clone()));
            }
            "different-bind" => {
                store.bind(&new_remote).unwrap();
            }
            _ => unreachable!(),
        }

        let after = store.inspect_unconditional().unwrap();
        if operation == "different-bind" {
            assert_eq!(
                old_remote.counters().unwrap().observations,
                old_observations
            );
            assert_eq!(
                old_remote.pending_faults().unwrap(),
                1,
                "old fault was contacted"
            );
            assert!(after.unsettled.is_none());
            assert_ne!(after.binding.unwrap().id, before.binding.unwrap().id);
            assert_eq!(after.snapshot.events, before.snapshot.events);
            let synced = store.sync(accept);
            assert!(synced.pushed, "{:?}", synced.failure);
            assert_eq!(
                old_remote.counters().unwrap().observations,
                old_observations
            );
        } else {
            assert!(
                after.unsettled.is_some(),
                "{operation} abandoned the attempt"
            );
            assert_eq!(
                after.unsettled.unwrap().attempt,
                before.unsettled.unwrap().attempt
            );
            assert_eq!(
                old_remote.counters().unwrap().observations,
                old_observations + 1
            );
            assert_eq!(old_remote.pending_faults().unwrap(), 0);
            if operation == "same-bind" {
                assert_eq!(after.binding.unwrap().id, before.binding.unwrap().id);
                assert!(after.accepted.is_none());
            }
            if operation == "sync" {
                assert_eq!(old_remote.counters().unwrap().writes, 1);
            }
        }
        assert_eq!(first_cause.kind(), ErrorKind::Network);
        let log = &after.operation_log;
        assert!(log.contains(&storage::memory::log::StoreOperation::Recover));
    }
}

#[test]
fn same_endpoint_bind_succeeds_after_confirmed_or_definite_non_delivery() {
    for non_delivery in [false, true] {
        let (store, remote, _) = setup_unsettled();
        if non_delivery {
            remote.seed(&[]).unwrap();
        }
        let before = store.inspect_unconditional().unwrap();
        let observations = remote.counters().unwrap().observations;
        store.bind(&remote).unwrap();
        let after = store.inspect_unconditional().unwrap();
        assert!(after.unsettled.is_none());
        assert!(after.accepted.is_none(), "binding reset cleared acceptance");
        assert_eq!(after.blocked, None);
        assert_ne!(after.binding.unwrap().id, before.binding.unwrap().id);
        assert_eq!(after.snapshot.events, before.snapshot.events);
        assert_eq!(after.snapshot.revision, before.snapshot.revision);
        assert!(after.acceptance_generation > before.acceptance_generation);
        assert_eq!(remote.counters().unwrap().observations, observations + 1);
        assert_eq!(remote.counters().unwrap().writes, 1, "bind itself resent");
        assert_eq!(remote.pending_faults().unwrap(), 0);
    }
}

#[test]
fn observed_absence_blocks_uncertain_but_local_work_and_rebind_remain_available() {
    let (store, remote, _) = setup_unsettled();
    let before = store.inspect_unconditional().unwrap();
    remote.seed_absent().unwrap();

    // Same-endpoint binding is the operation that observes the disappearance.
    let error = store.bind(&remote).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Uncertain);
    let blocked = store.inspect_unconditional().unwrap();
    assert_eq!(blocked.blocked, Some(ErrorKind::Uncertain));
    assert!(blocked.unsettled.is_none());
    assert_eq!(blocked.binding.unwrap().id, before.binding.unwrap().id);
    assert!(blocked.accepted.is_none());
    assert_eq!(blocked.snapshot.pending_ids, vec![EVENT_A]);

    let observations = remote.counters().unwrap().observations;
    let loaded = store.load().unwrap();
    assert_eq!(loaded.events.len(), 1);
    append(&store, &[event(EVENT_B, "entity.added", &[])]);
    let sync = store.sync(accept);
    assert_eq!(error_kind(&sync), Some(ErrorKind::Uncertain));
    assert_eq!(remote.counters().unwrap().observations, observations);
    assert_eq!(remote.counters().unwrap().writes, 1);
    assert!(remote.inspect_unconditional().unwrap().is_none());

    let old_binding = store.inspect_unconditional().unwrap().binding.unwrap().id;
    store.bind(&remote).unwrap();
    let rebound = store.inspect_unconditional().unwrap();
    assert_eq!(rebound.blocked, None);
    assert!(rebound.accepted.is_none());
    assert_ne!(rebound.binding.unwrap().id, old_binding);
}

#[test]
fn present_non_delivery_is_distinct_outside_and_inside_sync() {
    // Outside sync, recovery settles non-delivery without a resend or block.
    let (outside, outside_remote, _) = setup_unsettled();
    outside_remote.seed(&[]).unwrap();
    let writes = outside_remote.counters().unwrap().writes;
    outside.load().unwrap();
    let inspection = outside.inspect_unconditional().unwrap();
    assert!(inspection.unsettled.is_none());
    assert_eq!(inspection.blocked, None);
    assert!(inspection.accepted.is_none());
    assert_eq!(inspection.snapshot.pending_ids, vec![EVENT_A]);
    assert_eq!(outside_remote.counters().unwrap().writes, writes);

    // The same outcome at sync entry consumes one movement and restarts with
    // fresh fetch/validation before a conditional resend.
    let (inside, inside_remote, _) = setup_unsettled();
    inside_remote.seed(&[]).unwrap();
    let validations = AtomicUsize::new(0);
    let result = inside.sync(|_| {
        validations.fetch_add(1, Ordering::SeqCst);
        Ok::<(), String>(())
    });
    assert!(result.pushed, "{:?}", result.failure);
    assert_eq!(validations.load(Ordering::SeqCst), 1);
    let inspection = inside.inspect_unconditional().unwrap();
    assert_eq!(inspection.counters.movements, 1);
    assert!(inspection.unsettled.is_none());
    assert!(inspection.snapshot.pending_ids.is_empty());
    assert_eq!(inside_remote.counters().unwrap().writes, 2);
}

#[test]
fn immediate_non_delivery_restarts_inside_sync_with_fresh_validation() {
    let remote = MemoryRemote::new();
    let store = MemoryStore::bound(&remote).unwrap();
    append(&store, &[group_created(EVENT_A, GROUP)]);
    remote.lose_next_write_reply_to(raw_bytes(&[])).unwrap();
    let validations = AtomicUsize::new(0);
    let result = store.sync(|_| {
        validations.fetch_add(1, Ordering::SeqCst);
        Ok::<(), String>(())
    });
    assert!(result.pushed, "{:?}", result.failure);
    assert_eq!(validations.load(Ordering::SeqCst), 2);
    let inspection = store.inspect_unconditional().unwrap();
    assert_eq!(inspection.counters.movements, 1);
    assert!(inspection.unsettled.is_none());
    assert!(inspection.snapshot.pending_ids.is_empty());
    assert_eq!(remote.counters().unwrap().writes, 2);
    assert_eq!(remote.counters().unwrap().observations, 3);
    assert_eq!(remote.pending_faults().unwrap(), 0);
}

#[test]
fn case_63_changed_accepted_event_blocks_before_core_without_local_mutation() {
    let remote = MemoryRemote::new();
    let store = MemoryStore::bound(&remote).unwrap();
    append(&store, &[group_created(EVENT_A, GROUP)]);
    assert!(store.sync(accept).pushed);
    let before = store.inspect_unconditional().unwrap();
    let changed = envelope(
        EVENT_A,
        "group.created",
        &[
            (String::from("group_id"), format!("\"{GROUP}\"")),
            (String::from("x"), String::from("\"changed\"")),
        ],
        &[],
    );
    remote.seed(&[changed]).unwrap();
    let calls = AtomicUsize::new(0);
    let result = store.sync(|_| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok::<(), String>(())
    });
    assert_eq!(error_kind(&result), Some(ErrorKind::RemoteRewritten));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let blocked = store.inspect_unconditional().unwrap();
    assert_eq!(blocked.snapshot, before.snapshot);
    assert_eq!(
        blocked.accepted.unwrap().token,
        before.accepted.unwrap().token
    );
    assert_eq!(blocked.blocked, Some(ErrorKind::RemoteRewritten));
    assert_eq!(remote.counters().unwrap().writes, 1);

    let observations = remote.counters().unwrap().observations;
    assert_eq!(
        error_kind(&store.sync(accept)),
        Some(ErrorKind::RemoteRewritten)
    );
    assert_eq!(remote.counters().unwrap().observations, observations);
}

#[test]
fn ordinary_fetch_disappearance_is_rewritten_not_uncertain_or_recreated() {
    let remote = MemoryRemote::new();
    let store = MemoryStore::bound(&remote).unwrap();
    append(&store, &[group_created(EVENT_A, GROUP)]);
    assert!(store.sync(accept).pushed);
    let before = store.inspect_unconditional().unwrap();
    remote.seed_absent().unwrap();

    let result = store.sync(accept);
    assert_eq!(error_kind(&result), Some(ErrorKind::RemoteRewritten));
    let blocked = store.inspect_unconditional().unwrap();
    assert_eq!(blocked.blocked, Some(ErrorKind::RemoteRewritten));
    assert_eq!(blocked.snapshot, before.snapshot);
    assert!(remote.inspect_unconditional().unwrap().is_none());
    assert_eq!(remote.counters().unwrap().writes, 1);

    let observations = remote.counters().unwrap().observations;
    append(&store, &[event(EVENT_B, "entity.added", &[])]);
    assert_eq!(
        error_kind(&store.sync(accept)),
        Some(ErrorKind::RemoteRewritten)
    );
    assert_eq!(remote.counters().unwrap().observations, observations);
    assert!(remote.inspect_unconditional().unwrap().is_none());
}

#[test]
fn case_70_group_mismatch_blocks_until_rebind() {
    let remote = MemoryRemote::new();
    let store = MemoryStore::bound(&remote).unwrap();
    append(&store, &[group_created(EVENT_A, GROUP)]);
    remote.seed(&[group_created(EVENT_B, OTHER_GROUP)]).unwrap();
    let before = store.inspect_unconditional().unwrap();
    let calls = AtomicUsize::new(0);
    let result = store.sync(|_| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok::<(), String>(())
    });
    assert_eq!(error_kind(&result), Some(ErrorKind::GroupMismatch));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        store.inspect_unconditional().unwrap().snapshot,
        before.snapshot
    );
    assert_eq!(
        store.inspect_unconditional().unwrap().blocked,
        Some(ErrorKind::GroupMismatch)
    );
    let observations = remote.counters().unwrap().observations;
    assert_eq!(
        error_kind(&store.sync(accept)),
        Some(ErrorKind::GroupMismatch)
    );
    assert_eq!(remote.counters().unwrap().observations, observations);

    let old_binding = before.binding.unwrap().id;
    store.bind(&remote).unwrap();
    let rebound = store.inspect_unconditional().unwrap();
    assert_eq!(rebound.blocked, None);
    assert!(rebound.accepted.is_none());
    assert_ne!(rebound.binding.unwrap().id, old_binding);
    assert_eq!(rebound.snapshot.events, before.snapshot.events);
    assert_eq!(rebound.snapshot.revision, before.snapshot.revision);
}

#[test]
fn cases_68_and_69_raw_invalid_remote_fail_before_core_with_valid_controls() {
    for case in [68, 69] {
        let remote = MemoryRemote::new();
        let store = MemoryStore::bound(&remote).unwrap();
        let raw = if case == 68 {
            raw_event(EVENT_A, "group.created", &[], &[])
        } else {
            raw_event(EVENT_B, "entity.added", &[], &[])
        };
        remote.seed_raw(vec![raw.into_bytes()]).unwrap();
        let calls = AtomicUsize::new(0);
        let result = store.sync(|_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<(), String>(())
        });
        assert_eq!(error_kind(&result), Some(ErrorKind::InvalidData));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(store.load().unwrap().events.is_empty());
        assert_eq!(remote.counters().unwrap().writes, 0);

        let control_remote = MemoryRemote::new();
        let control = MemoryStore::bound(&control_remote).unwrap();
        let mut valid = vec![group_created(EVENT_A, GROUP)];
        if case == 69 {
            valid.push(event(EVENT_B, "entity.added", &[]));
        }
        control_remote.seed(&valid).unwrap();
        let adopted = control.sync(accept);
        assert!(adopted.pushed, "{:?}", adopted.failure);
        assert_eq!(adopted.integrated, valid.len());
        assert_eq!(control.load().unwrap().events.len(), valid.len());
    }
}

#[test]
fn duplicate_remote_ids_are_invalid_data_even_when_bytes_match() {
    for different_bytes in [false, true] {
        let remote = MemoryRemote::new();
        let store = MemoryStore::bound(&remote).unwrap();
        let created = group_created(EVENT_A, GROUP);
        let first = event(EVENT_B, "entity.added", &[]);
        let second = if different_bytes {
            event_with_string_payload(EVENT_B, "entity.added", "x", "different", &[])
        } else {
            first.clone()
        };
        remote.seed(&[created, first, second]).unwrap();

        let calls = AtomicUsize::new(0);
        let result = store.sync(|_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<(), String>(())
        });
        assert_eq!(error_kind(&result), Some(ErrorKind::InvalidData));
        assert!(result
            .storage_error()
            .unwrap()
            .message()
            .contains("more than once"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(store.load().unwrap().events.is_empty());
        assert_eq!(remote.counters().unwrap().writes, 0);
    }

    let remote = MemoryRemote::new();
    let store = MemoryStore::bound(&remote).unwrap();
    remote
        .seed(&[
            group_created(EVENT_A, GROUP),
            event(EVENT_B, "entity.added", &[]),
        ])
        .unwrap();
    let control = store.sync(accept);
    assert!(control.pushed, "{:?}", control.failure);
    assert_eq!(control.integrated, 2);
}

#[test]
fn rebinding_preserves_bytes_and_revision_but_clears_acceptance_and_block() {
    for same_endpoint in [true, false] {
        let first = MemoryRemote::new();
        let second = MemoryRemote::new();
        let store = MemoryStore::bound(&first).unwrap();
        append(&store, &[group_created(EVENT_A, GROUP)]);
        assert!(store.sync(accept).pushed);
        append(&store, &[event(EVENT_B, "entity.added", &[])]);
        let before = store.inspect_unconditional().unwrap();
        let target = if same_endpoint { &first } else { &second };
        let target_observations = target.counters().unwrap().observations;
        store.bind(target).unwrap();
        let after = store.inspect_unconditional().unwrap();
        assert_eq!(after.snapshot.events, before.snapshot.events);
        assert_eq!(after.snapshot.revision, before.snapshot.revision);
        assert!(after.accepted.is_none());
        assert_eq!(after.blocked, None);
        assert_eq!(after.snapshot.pending_ids.len(), 2);
        assert_ne!(after.binding.unwrap().id, before.binding.unwrap().id);
        assert!(after.acceptance_generation > before.acceptance_generation);
        assert_eq!(target.counters().unwrap().observations, target_observations);

        let result = store.sync(accept);
        assert!(result.pushed, "{:?}", result.failure);
        assert!(store.load().unwrap().pending_ids.is_empty());
        assert_eq!(
            target
                .inspect_unconditional()
                .unwrap()
                .unwrap()
                .event_bytes()
                .len(),
            2
        );
    }
}
