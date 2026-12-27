//! The shared adapter contract suite, exposed to peer adapter crates (e.g.
//! `storage-json`, `storage-git`) via the `testkit` feature. Every backend must
//! pass [`exercise_contract`], [`exercise_lookup_contract`] and
//! [`exercise_export_import`] unchanged.

use std::sync::Arc;

use uuid::Uuid;

use crate::{
    Change, HistoryEntry, HistoryScope, LookupOutcome, PullResult, PushResult, Reducer, Storage,
    StorageError,
};

/// A trivial fold reducer for contract tests: state counts the events folded
/// so far. Works both for whole-log materialization and incremental folds.
pub fn dummy_reducer() -> Reducer {
    Arc::new(|state, events| {
        let n = state.get("events").and_then(|v| v.as_u64()).unwrap_or(0) + events.len() as u64;
        Ok(serde_json::json!({ "events": n }))
    })
}

pub fn entry(id: Uuid, event_type: &str, ledger_id: Option<Uuid>) -> HistoryEntry {
    let payload = match ledger_id {
        Some(l) => serde_json::json!({ "ledger_id": l }),
        None => serde_json::json!({ "note": "no ledger" }),
    };
    HistoryEntry {
        id,
        event_type: event_type.to_string(),
        at: "2025-01-01T00:00:00Z".to_string(),
        by: Uuid::new_v4(),
        previous: Vec::new(),
        payload,
        change_id: Uuid::nil(),
    }
}

pub fn change(change_id: Uuid, expected_version: u64, mut events: Vec<HistoryEntry>) -> Change {
    for e in &mut events {
        e.change_id = change_id;
    }
    Change {
        change_id,
        expected_version,
        events,
        session: None,
    }
}

/// A change carrying device-local session state alongside its events.
pub fn change_with_session(
    change_id: Uuid,
    expected_version: u64,
    events: Vec<HistoryEntry>,
    session: serde_json::Value,
) -> Change {
    let mut c = change(change_id, expected_version, events);
    c.session = Some(session);
    c
}

/// Session state round-trips through load but is stripped from export/import.
pub fn exercise_session_contract<S: Storage>(make: impl FnOnce() -> S, make_fresh: impl FnOnce() -> S) {
    let s = make();
    let c = change_with_session(
        Uuid::new_v4(),
        0,
        vec![entry(Uuid::new_v4(), "entity.added", None)],
        serde_json::json!({ "screen": "GroupDetail" }),
    );
    s.commit(&c).unwrap();
    let loaded = s.load().unwrap().unwrap();
    assert_eq!(loaded.state["session"]["screen"], "GroupDetail");

    let exported = s.export().unwrap();
    assert!(
        exported.get("session").is_none(),
        "export must not carry device-local session"
    );
    let fresh = make_fresh();
    fresh.import(exported).unwrap();
    let loaded = fresh.load().unwrap().unwrap();
    assert!(
        loaded.state.get("session").is_none(),
        "imported document carries no session"
    );
    // The event itself survives the hop.
    assert_eq!(loaded.state["events"], 1);
}

/// The shared contract every adapter must satisfy
/// (cf. the history cases in docs/architecture.md).
pub fn exercise_contract<S: Storage>(s: &S) {
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let ledger = Uuid::new_v4();

    // Empty storage loads as None.
    assert!(s.load().unwrap().is_none());
    assert!(s.read_history(HistoryScope::All).unwrap().is_empty());

    // First commit on expected version 0.
    let first_events = vec![entry(Uuid::new_v4(), "expense.created", Some(ledger))];
    let v1 = s.commit(&change(a, 0, first_events.clone())).unwrap();
    assert_eq!(v1, 1);

    // State is materialized from history with its version.
    let loaded = s.load().unwrap().expect("state after first commit");
    assert_eq!(loaded.version, 1);
    assert_eq!(loaded.state, serde_json::json!({ "events": 1 }));

    // Retrying the same change ID with the same content is a safe no-op.
    let v = s.commit(&change(a, 1, first_events)).unwrap();
    assert_eq!(v, 1, "retry must not bump the version");
    assert_eq!(s.read_history(HistoryScope::All).unwrap().len(), 1);

    // Retrying the same change ID with different content is rejected.
    let err = s.commit(&change(a, 1, vec![])).unwrap_err();
    assert!(matches!(
        err,
        StorageError::DuplicateChange {
            differing_content: true,
            ..
        }
    ));

    // A commit based on a stale version is rejected.
    let err = s.commit(&change(b, 5, vec![])).unwrap_err();
    assert!(matches!(
        err,
        StorageError::VersionMismatch {
            expected: 5,
            actual: 1
        }
    ));

    // A correct follow-up commit succeeds and appends history.
    let v2 = s
        .commit(&change(
            b,
            1,
            vec![entry(Uuid::new_v4(), "expense.updated", Some(ledger))],
        ))
        .unwrap();
    assert_eq!(v2, 2);
    let loaded = s.load().unwrap().expect("state after second commit");
    assert_eq!(loaded.state, serde_json::json!({ "events": 2 }));
    assert_eq!(s.read_history(HistoryScope::All).unwrap().len(), 2);
    assert_eq!(
        s.read_history(HistoryScope::Ledger(ledger)).unwrap().len(),
        2
    );
    assert_eq!(
        s.read_history(HistoryScope::Ledger(Uuid::new_v4()))
            .unwrap()
            .len(),
        0
    );

    // Local-only adapters: pull/push report "nothing remote".
    assert_eq!(
        s.pull().unwrap(),
        PullResult {
            remote_changed: false
        }
    );
    assert_eq!(s.push().unwrap(), PushResult { pushed: false });
}

/// Committed-change lookup covers absent, identical and different content,
/// including session-only changes and an ambiguous-ack retry.
pub fn exercise_lookup_contract<S: Storage>(s: &S) -> (Change, Change) {
    let change_id = Uuid::new_v4();
    let original = change(
        change_id,
        0,
        vec![entry(Uuid::new_v4(), "expense.created", None)],
    );
    assert_eq!(s.current_version().unwrap(), 0);
    assert_eq!(s.lookup_change(&original).unwrap(), None);

    assert_eq!(s.commit(&original).unwrap(), 1);
    assert_eq!(
        s.lookup_change(&original).unwrap(),
        Some(LookupOutcome::CommittedIdentical)
    );
    assert_eq!(
        s.lookup_change(&change(change_id, 0, vec![])).unwrap(),
        Some(LookupOutcome::CommittedDifferent)
    );

    // A lost acknowledgment can be retried without another version bump.
    assert_eq!(s.commit(&original).unwrap(), 1);
    assert_eq!(s.current_version().unwrap(), 1);

    // Empty event lists are committed changes too, not lookup misses.
    let session_only = change(Uuid::new_v4(), 1, vec![]);
    assert_eq!(s.commit(&session_only).unwrap(), 2);
    assert_eq!(
        s.lookup_change(&session_only).unwrap(),
        Some(LookupOutcome::CommittedIdentical)
    );
    assert_eq!(s.current_version().unwrap(), 2);
    (original, session_only)
}

/// Export → import into a fresh adapter preserves the event log, version and
/// committed change IDs (an idempotent retry survives the backend hop).
pub fn exercise_export_import<S: Storage>(
    make: impl FnOnce() -> S,
    make_fresh: impl FnOnce() -> S,
) {
    let s = make();
    let original = change(
        Uuid::new_v4(),
        0,
        vec![entry(Uuid::new_v4(), "ledger.created", None)],
    );
    s.commit(&original).unwrap();

    let exported = s.export().unwrap();
    let fresh = make_fresh();
    fresh.import(exported).unwrap();
    let loaded = fresh.load().unwrap().expect("state after import");
    assert_eq!(loaded.version, 1);
    assert_eq!(loaded.state, serde_json::json!({ "events": 1 }));
    assert_eq!(fresh.read_history(HistoryScope::All).unwrap().len(), 1);
    assert_eq!(
        fresh.lookup_change(&original).unwrap(),
        Some(LookupOutcome::CommittedIdentical)
    );
    assert_eq!(fresh.commit(&original).unwrap(), 1, "retry after import");
}
