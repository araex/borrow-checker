mod common;

use std::fmt::Debug;

use common::*;
use storage::memory::MemoryLog;
use storage::{Envelope, ErrorKind, EventLog, LogRevision, LogSnapshot, StorageError};

fn expect_error<T: Debug>(result: Result<T, StorageError>, kind: ErrorKind) -> StorageError {
    let error = result.expect_err("operation unexpectedly succeeded");
    assert_eq!(error.kind(), kind, "unexpected error: {error}");
    error
}

fn snapshot_bytes(snapshot: &LogSnapshot) -> Vec<(String, Vec<u8>)> {
    snapshot
        .events
        .iter()
        .map(|event| (event.id().to_owned(), event.canonical_bytes().to_vec()))
        .collect()
}

fn assert_unchanged(before: &LogSnapshot, after: &LogSnapshot) {
    assert_eq!(before.revision, after.revision);
    assert_eq!(before.pending_ids, after.pending_ids);
    assert_eq!(snapshot_bytes(before), snapshot_bytes(after));
}

fn log_with_group() -> (MemoryLog, LogRevision, Envelope) {
    let log = MemoryLog::new();
    let empty = log.load().unwrap();
    let created = group_created(EVENT_A, GROUP);
    let report = log
        .append(&empty.revision, std::slice::from_ref(&created))
        .unwrap();
    assert_eq!(report.added, 1);
    (log, report.revision, created)
}

#[test]
fn case_01_append_group_created() {
    let log = MemoryLog::new();
    let empty = log.load().unwrap();
    assert!(empty.events.is_empty());
    assert!(empty.pending_ids.is_empty());

    let report = log
        .append(&empty.revision, &[group_created(EVENT_A, GROUP)])
        .unwrap();
    assert_eq!(report.added, 1);
    assert_ne!(report.revision, empty.revision);

    let snapshot = log.load().unwrap();
    assert_eq!(snapshot.revision, report.revision);
    assert_eq!(snapshot.events.len(), 1);
    assert_eq!(snapshot.pending_ids, vec![EVENT_A]);
}

#[test]
fn case_02_equal_duplicate_is_a_noop() {
    let (log, revision, created) = log_with_group();
    let before = log.load().unwrap();
    let report = log.append(&revision, &[created]).unwrap();
    assert_eq!(report.added, 0);
    assert_eq!(report.revision, revision);
    assert_unchanged(&before, &log.load().unwrap());
}

#[test]
fn case_03_same_id_with_different_content_conflicts() {
    let (log, revision, _) = log_with_group();
    let before = log.load().unwrap();
    expect_error(
        log.append(&revision, &[group_created(EVENT_A, OTHER_GROUP)]),
        ErrorKind::IdConflict,
    );
    assert_unchanged(&before, &log.load().unwrap());
}

#[test]
fn case_04_nonempty_log_requires_group_created() {
    let log = MemoryLog::new();
    let before = log.load().unwrap();
    expect_error(
        log.append(&before.revision, &[event(EVENT_A, "entity.added", &[])]),
        ErrorKind::InvalidData,
    );
    assert_unchanged(&before, &log.load().unwrap());
}

#[test]
fn case_05_two_group_creations_are_rejected() {
    let log = MemoryLog::new();
    let before = log.load().unwrap();
    expect_error(
        log.append(
            &before.revision,
            &[group_created(EVENT_A, GROUP), group_created(EVENT_B, GROUP)],
        ),
        ErrorKind::InvalidData,
    );
    assert_unchanged(&before, &log.load().unwrap());
}

#[test]
fn case_06_stale_revision_changes_nothing() {
    let log = MemoryLog::new();
    let empty = log.load().unwrap();
    log.append(&empty.revision, &[group_created(EVENT_A, GROUP)])
        .unwrap();
    let before = log.load().unwrap();
    expect_error(
        log.append(&empty.revision, &[event(EVENT_B, "entity.added", &[])]),
        ErrorKind::StaleLog,
    );
    assert_unchanged(&before, &log.load().unwrap());
}

#[test]
fn case_07_batch_is_atomic_and_visible_together() {
    let (log, revision, created) = log_with_group();
    let batch = [
        event(EVENT_B, "entity.added", &[]),
        event(EVENT_C, "ledger.created", &[]),
        event(EVENT_D, "expense.created", &[]),
    ];
    let expected = [
        created,
        batch[0].clone(),
        batch[1].clone(),
        batch[2].clone(),
    ];
    let report = log.append(&revision, &batch).unwrap();
    assert_eq!(report.added, 3);

    let snapshot = log.load().unwrap();
    assert_eq!(snapshot.revision, report.revision);
    assert_eq!(
        snapshot.pending_ids,
        vec![EVENT_A, EVENT_B, EVENT_C, EVENT_D]
    );
    assert_eq!(snapshot.events.len(), expected.len());
    for (actual, expected) in snapshot.events.iter().zip(expected.iter()) {
        assert_eq!(actual.id(), expected.id());
        assert_eq!(actual.canonical_bytes(), expected.canonical_bytes());
    }
}

#[test]
fn case_08_number_requires_raw_ingestion_and_has_a_valid_control() {
    let (log, revision, _) = log_with_group();
    let before = log.load().unwrap();
    let raw = raw_event(
        EVENT_B,
        "expense.updated",
        &[(String::from("x"), String::from("1"))],
        &[],
    );
    expect_error(
        Envelope::from_canonical_bytes(raw.as_bytes()),
        ErrorKind::InvalidData,
    );
    assert_unchanged(&before, &log.load().unwrap());

    let control = event_with_string_payload(EVENT_B, "expense.updated", "x", "1", &[]);
    let report = log.append(&revision, &[control]).unwrap();
    assert_eq!(report.added, 1);
    assert_eq!(log.load().unwrap().events.len(), 2);
}

#[test]
fn case_09_local_session_type_has_a_shared_event_control() {
    let (log, revision, _) = log_with_group();
    let before = log.load().unwrap();
    let fields = || vec![(String::from("entity_id"), format!("\"{ACTOR}\""))];
    let raw = raw_event(EVENT_B, "entity.selected", &fields(), &[]);
    expect_error(
        Envelope::from_canonical_bytes(raw.as_bytes()),
        ErrorKind::InvalidData,
    );
    assert_unchanged(&before, &log.load().unwrap());

    let control = event_with_string_payload(EVENT_B, "entity.removed", "entity_id", ACTOR, &[]);
    let report = log.append(&revision, &[control]).unwrap();
    assert_eq!(report.added, 1);
    assert_eq!(log.load().unwrap().events.len(), 2);
}

#[test]
fn case_10_storage_does_not_apply_domain_participant_rules() {
    let (log, revision, _) = log_with_group();
    let report = log
        .append(
            &revision,
            &[event(EVENT_B, "ledger.participant_added", &[])],
        )
        .unwrap();
    assert_eq!(report.added, 1);
    assert_eq!(log.load().unwrap().events.len(), 2);
}

#[test]
fn case_11_unknown_previous_event_is_preserved() {
    let (log, revision, _) = log_with_group();
    let report = log
        .append(
            &revision,
            &[event(EVENT_B, "expense.updated", &[UNKNOWN_PREVIOUS])],
        )
        .unwrap();
    assert_eq!(report.added, 1);
    let snapshot = log.load().unwrap();
    assert_eq!(snapshot.events.len(), 2);
    let encoded = String::from_utf8_lossy(snapshot.events[1].canonical_bytes());
    assert!(encoded.contains(UNKNOWN_PREVIOUS));
}

#[test]
fn case_15_equal_duplicates_within_one_batch_are_added_once() {
    let (log, revision, _) = log_with_group();
    let event = event(EVENT_B, "entity.added", &[]);
    let report = log.append(&revision, &[event.clone(), event]).unwrap();
    assert_eq!(report.added, 1);
    assert_eq!(log.load().unwrap().events.len(), 2);
}

#[test]
fn case_16_conflicting_duplicates_within_one_batch_are_atomic() {
    let (log, revision, _) = log_with_group();
    let before = log.load().unwrap();
    expect_error(
        log.append(
            &revision,
            &[
                event_with_string_payload(EVENT_B, "expense.updated", "x", "one", &[]),
                event_with_string_payload(EVENT_B, "expense.updated", "x", "two", &[]),
            ],
        ),
        ErrorKind::IdConflict,
    );
    assert_unchanged(&before, &log.load().unwrap());
}

#[test]
fn later_conflict_does_not_expose_an_earlier_valid_addition() {
    let (log, revision, _) = log_with_group();
    let before = log.load().unwrap();
    expect_error(
        log.append(
            &revision,
            &[
                event(EVENT_B, "entity.added", &[]),
                group_created(EVENT_A, OTHER_GROUP),
            ],
        ),
        ErrorKind::IdConflict,
    );
    assert_unchanged(&before, &log.load().unwrap());
}

#[test]
fn empty_append_preserves_revision() {
    let (log, revision, _) = log_with_group();
    let before = log.load().unwrap();
    let report = log.append(&revision, &[]).unwrap();
    assert_eq!(report.added, 0);
    assert_eq!(report.revision, revision);
    assert_unchanged(&before, &log.load().unwrap());
}

#[test]
fn revisions_are_store_scoped() {
    let first = MemoryLog::new();
    let second = MemoryLog::new();
    let first_empty = first.load().unwrap();
    let second_empty = second.load().unwrap();
    first
        .append(&first_empty.revision, &[group_created(EVENT_A, GROUP)])
        .unwrap();
    let before = second.load().unwrap();
    expect_error(
        second.append(&first_empty.revision, &[group_created(EVENT_B, GROUP)]),
        ErrorKind::StaleLog,
    );
    assert_unchanged(&before, &second.load().unwrap());
    assert_ne!(first_empty.revision, second_empty.revision);
}

#[test]
fn same_revision_concurrent_append_has_exactly_one_winner() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    for _ in 0..16 {
        let log = Arc::new(MemoryLog::new());
        let empty = log.load().unwrap();
        log.append(&empty.revision, &[group_created(EVENT_A, GROUP)])
            .unwrap();
        let revision = log.load().unwrap().revision;
        let barrier = Arc::new(Barrier::new(3));
        let mut handles = Vec::new();

        for event in [
            event(EVENT_B, "entity.added", &[]),
            event(EVENT_C, "entity.added", &[]),
        ] {
            let log = Arc::clone(&log);
            let revision = revision.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                log.append(&revision, &[event])
            }));
        }

        barrier.wait();
        let first = handles.remove(0).join().unwrap();
        let second = handles.remove(0).join().unwrap();
        let (winner, winner_index, loser) = match (first, second) {
            (Ok(winner), Err(loser)) => (winner, 0, loser),
            (Err(loser), Ok(winner)) => (winner, 1, loser),
            (Ok(_), Ok(_)) => panic!("both same-revision appends succeeded"),
            (Err(first), Err(second)) => {
                panic!("both same-revision appends failed: {first}, {second}")
            }
        };
        assert_eq!(loser.kind(), ErrorKind::StaleLog);
        assert_eq!(winner.added, 1);

        let snapshot = log.load().unwrap();
        assert_eq!(snapshot.revision, winner.revision);
        assert_eq!(snapshot.events.len(), 2);
        let expected_id = if winner_index == 0 { EVENT_B } else { EVENT_C };
        assert_eq!(snapshot.events[1].id(), expected_id);
        assert_eq!(snapshot.pending_ids, vec![EVENT_A, expected_id]);
    }
}
