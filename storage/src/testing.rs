//! The shared adapter contract suite, exposed to peer adapter crates (e.g.
//! `storage-json`, `storage-git`) via the `testkit` feature. Every backend
//! must pass these exercises unchanged, including the multi-group
//! conformance matrix.

use std::collections::BTreeMap;
use std::sync::Arc;

use uuid::Uuid;

use crate::{
    Change, Envelope, HistoryEntry, HistoryScope, LookupOutcome, Reducer, Storage, StorageError,
};

/// Fixed timestamp for test fixtures.
pub const AT: &str = "2026-12-27T10:15:30Z";
/// Fixed actor UUID string for test fixtures.
pub const ACTOR: &str = "11111111-1111-4111-8111-111111111111";

/// A trivial fold reducer for contract tests: state counts the events folded
/// so far. Works both for whole-log materialization and incremental folds.
pub fn dummy_reducer() -> Reducer {
    Arc::new(|state, events: &[Envelope]| {
        let n = state.get("events").and_then(|v| v.as_u64()).unwrap_or(0) + events.len() as u64;
        Ok(crate::Fold {
            state: serde_json::json!({ "events": n }),
            open_conflicts: 0,
        })
    })
}

/// A reducer that rejects any history containing an event whose payload has
/// `"reject": true`. Used to test core pre-integration validation.
pub fn rejecting_reducer() -> Reducer {
    Arc::new(|state, events: &[Envelope]| {
        for event in events {
            let rejected = event
                .payload()
                .get("reject")
                .and_then(|value| value.as_bool())
                == Some(true);
            if rejected {
                return Err("core rejected the candidate".to_string());
            }
        }
        let n = state.get("events").and_then(|v| v.as_u64()).unwrap_or(0) + events.len() as u64;
        Ok(crate::Fold {
            state: serde_json::json!({ "events": n }),
            open_conflicts: 0,
        })
    })
}

/// Builds a valid test entry. All required envelope fields are populated with
/// canonical-valid values.
pub fn entry(id: Uuid, change_id: Uuid, group_id: Uuid, event_type: &str) -> HistoryEntry {
    HistoryEntry {
        id,
        change_id,
        group_id,
        event_type: event_type.to_string(),
        payload: serde_json::json!({ "note": "test" }),
        at: AT.to_string(),
        by: ACTOR.to_string(),
        previous: Vec::new(),
        basis: Vec::new(),
        corrects: None,
        unknown: BTreeMap::new(),
    }
}

/// Builds a `group.created` entry for the given Group.
pub fn group_created(change_id: Uuid, group_id: Uuid, event_id: Uuid) -> HistoryEntry {
    let mut e = entry(event_id, change_id, group_id, "group.created");
    e.payload = serde_json::json!({
        "group_id": group_id.to_string(),
        "display_name": "Test Group"
    });
    e
}

/// Builds a `member.added` entry (the atomic creator registration that
/// accompanies `group.created`).
pub fn member_added(
    change_id: Uuid,
    group_id: Uuid,
    event_id: Uuid,
    member_id: Uuid,
) -> HistoryEntry {
    let mut e = entry(event_id, change_id, group_id, "member.added");
    e.payload = serde_json::json!({
        "member_id": member_id.to_string(),
        "display_name": "Creator"
    });
    e.by = member_id.to_string();
    e
}

/// Assembles a `Change` from events, stamping each event's `change_id`.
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

/// Creates an atomic Group creation change: `group.created` plus the creator's
/// `member.added`, sharing group_id, by, at, and basis.
pub fn create_group_change(
    change_id: Uuid,
    group_id: Uuid,
    creator_id: Uuid,
    expected_version: u64,
) -> Change {
    let created = group_created(change_id, group_id, Uuid::new_v4());
    let mut added = member_added(change_id, group_id, Uuid::new_v4(), creator_id);
    added.at = created.at.clone();
    added.by = creator_id.to_string();
    // The creator registration shares the creation's actor.
    let mut created = created;
    created.by = creator_id.to_string();
    change(change_id, expected_version, vec![created, added])
}

/// The shared contract every adapter must satisfy.
pub fn exercise_contract<S: Storage>(s: &S) {
    let group_a = Uuid::new_v4();
    let group_b = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let change_a = Uuid::new_v4();
    let change_b = Uuid::new_v4();

    // Empty storage loads as None.
    assert!(s.load().unwrap().is_none());
    assert!(s.read_history(HistoryScope::All).unwrap().is_empty());

    // First commit: atomic Group A creation on expected version 0.
    let first = create_group_change(change_a, group_a, creator, 0);
    let event_count = first.events.len();
    let v1 = s.commit(&first).unwrap();
    assert_eq!(v1, 1);

    // State is materialized from history with its version and manifest.
    let loaded = s.load().unwrap().expect("state after first commit");
    assert_eq!(loaded.version, 1);
    assert_eq!(
        loaded.state,
        serde_json::json!({ "events": event_count as u64 })
    );
    assert!(
        loaded.manifest.is_some(),
        "first commit initializes manifest"
    );

    // Retrying the same change ID with the same content is a safe no-op.
    let v = s.commit(&first).unwrap();
    assert_eq!(v, 1, "retry must not bump the version");
    assert_eq!(
        s.read_history(HistoryScope::All).unwrap().len(),
        event_count
    );

    // Retrying the same change ID with different content is an identity
    // conflict (protocol cases 3/19: one change_id, different content).
    let mut different = first.clone();
    different.events.pop();
    let err = s.commit(&different).unwrap_err();
    assert!(matches!(err, StorageError::IdConflict(_)), "got {err:?}");

    // A commit based on a stale version is rejected.
    let stale = create_group_change(Uuid::new_v4(), group_b, creator, 5);
    let err = s.commit(&stale).unwrap_err();
    assert!(matches!(
        err,
        StorageError::VersionMismatch {
            expected: 5,
            actual: 1
        }
    ));

    // A correct follow-up commit for Group B succeeds (multi-group).
    let second = create_group_change(change_b, group_b, creator, 1);
    let second_count = second.events.len();
    let v2 = s.commit(&second).unwrap();
    assert_eq!(v2, 2);
    let loaded = s.load().unwrap().expect("state after second commit");
    assert_eq!(
        loaded.state,
        serde_json::json!({ "events": (event_count + second_count) as u64 })
    );

    // Group-scoped history reads isolate the two Groups.
    assert_eq!(
        s.read_history(HistoryScope::Group(group_a)).unwrap().len(),
        event_count
    );
    assert_eq!(
        s.read_history(HistoryScope::Group(group_b)).unwrap().len(),
        second_count
    );
    assert!(
        s.read_history(HistoryScope::Group(Uuid::new_v4()))
            .unwrap()
            .is_empty()
    );

    // Local-only adapters: sync reports no remote.
    let report = s.sync().unwrap();
    assert_eq!(report.integrated, 0);
    assert!(!report.pushed);
    assert!(report.pending.is_empty());
    assert!(report.failure.is_none());
}

/// Committed-change lookup covers absent, identical and different content,
/// including session-only changes and an ambiguous-ack retry.
pub fn exercise_lookup_contract<S: Storage>(s: &S) -> (Change, Change) {
    let group_id = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let change_id = Uuid::new_v4();
    let original = create_group_change(change_id, group_id, creator, 0);
    assert_eq!(s.current_version().unwrap(), 0);
    assert_eq!(s.lookup_change(&original).unwrap(), None);

    assert_eq!(s.commit(&original).unwrap(), 1);
    assert_eq!(
        s.lookup_change(&original).unwrap(),
        Some(LookupOutcome::CommittedIdentical)
    );

    // Same change ID, different events: lookup reports different content.
    let mut different = original.clone();
    different.events.pop();
    assert_eq!(
        s.lookup_change(&different).unwrap(),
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

/// Session state round-trips through load but is stripped from dataset
/// backups and restores.
pub fn exercise_session_contract<S: Storage>(
    make: impl FnOnce() -> S,
    make_fresh: impl FnOnce() -> S,
) {
    let s = make();
    let group_id = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let mut c = create_group_change(Uuid::new_v4(), group_id, creator, 0);
    c.session = Some(serde_json::json!({ "screen": "GroupDetail" }));
    s.commit(&c).unwrap();
    let loaded = s.load().unwrap().unwrap();
    assert_eq!(loaded.state["local_session"]["screen"], "GroupDetail");

    // Dataset backup never carries device-local session.
    let backup = s.backup_dataset().unwrap();
    let fresh = make_fresh();
    fresh.restore_dataset(&backup, 0).unwrap();
    let loaded = fresh.load().unwrap().unwrap();
    assert!(
        loaded.state.get("local_session").is_none(),
        "restored dataset carries no session"
    );
    // The events themselves survive the hop.
    assert_eq!(loaded.state["events"], c.events.len() as u64);
}

/// Transfer contract: group export/import preserves exact canonical bytes,
/// IDs, and isolates to the requested Group.
pub fn exercise_group_transfer_contract<S: Storage>(
    make: impl Fn() -> S,
    make_fresh: impl Fn() -> S,
) {
    let s = make();
    let group_a = Uuid::new_v4();
    let group_b = Uuid::new_v4();
    let creator = Uuid::new_v4();

    // Uninitialized export is rejected.
    assert!(matches!(
        s.export_group(group_a).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Commit two groups.
    let ca = create_group_change(Uuid::new_v4(), group_a, creator, 0);
    s.commit(&ca).unwrap();
    let cb = create_group_change(Uuid::new_v4(), group_b, creator, 1);
    s.commit(&cb).unwrap();

    // Export Group A; import into a fresh adapter.
    let export = s.export_group(group_a).unwrap();
    let fresh = make_fresh();
    let v = fresh.import_group(&export, 0).unwrap();
    assert_eq!(v, 1);
    assert_eq!(
        fresh
            .read_history(HistoryScope::Group(group_a))
            .unwrap()
            .len(),
        ca.events.len()
    );
    assert!(
        fresh
            .read_history(HistoryScope::Group(group_b))
            .unwrap()
            .is_empty(),
        "group export carries only the requested group"
    );

    // Re-importing the same export is a no-op (identical bytes already present).
    let v = fresh.import_group(&export, 1).unwrap();
    assert_eq!(v, 1, "re-import of identical events must not bump version");

    // Stale expected_version is rejected.
    assert!(matches!(
        fresh.import_group(&export, 99).unwrap_err(),
        StorageError::VersionMismatch { .. }
    ));

    // Exporting an unknown group is rejected.
    assert!(matches!(
        s.export_group(Uuid::new_v4()).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Exact canonical bytes survive the transfer hop (order-insensitive:
    // wrappers sort by at then id, which may differ from commit order).
    let original_history = s.read_history(HistoryScope::Group(group_a)).unwrap();
    let imported_history = fresh.read_history(HistoryScope::Group(group_a)).unwrap();
    assert_eq!(original_history.len(), imported_history.len());
    let original_bytes: std::collections::BTreeSet<Vec<u8>> = original_history
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect();
    let imported_bytes: std::collections::BTreeSet<Vec<u8>> = imported_history
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect();
    assert_eq!(
        original_bytes, imported_bytes,
        "canonical bytes must survive group transfer exactly"
    );
}

/// Transfer contract: dataset backup/restore preserves manifest identity and
/// exact canonical bytes, and requires a pristine target.
pub fn exercise_dataset_transfer_contract<S: Storage>(
    make: impl Fn() -> S,
    make_fresh: impl Fn() -> S,
) {
    let s = make();
    let group_a = Uuid::new_v4();
    let group_b = Uuid::new_v4();
    let creator = Uuid::new_v4();

    // Uninitialized backup is rejected.
    assert!(matches!(
        s.backup_dataset().unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Commit two groups.
    let ca = create_group_change(Uuid::new_v4(), group_a, creator, 0);
    s.commit(&ca).unwrap();
    let cb = create_group_change(Uuid::new_v4(), group_b, creator, 1);
    s.commit(&cb).unwrap();

    // Dataset backup → restore onto a pristine target preserves manifest.
    let backup = s.backup_dataset().unwrap();
    let source_manifest = s.load().unwrap().unwrap().manifest.unwrap();
    let restored = make_fresh();
    let v = restored.restore_dataset(&backup, 0).unwrap();
    assert_eq!(v, 1);
    let restored_loaded = restored.load().unwrap().unwrap();
    assert_eq!(
        restored_loaded.manifest.as_ref().unwrap().dataset_id,
        source_manifest.dataset_id,
        "restore preserves manifest identity"
    );
    assert_eq!(
        restored.read_history(HistoryScope::All).unwrap().len(),
        ca.events.len() + cb.events.len()
    );

    // Restore onto a non-pristine target is rejected.
    assert!(matches!(
        restored.restore_dataset(&backup, 1).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Stale expected_version on restore is rejected.
    let another = make_fresh();
    assert!(matches!(
        another.restore_dataset(&backup, 99).unwrap_err(),
        StorageError::VersionMismatch { .. }
    ));

    // Exact canonical bytes survive the transfer hop (order-insensitive).
    let original_history = s.read_history(HistoryScope::All).unwrap();
    let restored_history = restored.read_history(HistoryScope::All).unwrap();
    assert_eq!(original_history.len(), restored_history.len());
    let original_bytes: std::collections::BTreeSet<Vec<u8>> = original_history
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect();
    let restored_bytes: std::collections::BTreeSet<Vec<u8>> = restored_history
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect();
    assert_eq!(
        original_bytes, restored_bytes,
        "canonical bytes must survive dataset transfer exactly"
    );
}

/// Multi-group conformance: a second Group's creation is rejected when the
/// Group already has one, cross-group basis references are rejected, and
/// record-scoped reads isolate by Group.
pub fn exercise_multi_group_contract<S: Storage>(s: &S) {
    let group_a = Uuid::new_v4();
    let group_b = Uuid::new_v4();
    let creator = Uuid::new_v4();

    let ca = create_group_change(Uuid::new_v4(), group_a, creator, 0);
    s.commit(&ca).unwrap();

    // A second creation for the same Group is rejected.
    let duplicate_creation = create_group_change(Uuid::new_v4(), group_a, creator, 1);
    assert!(matches!(
        s.commit(&duplicate_creation).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // A different Group coexists.
    let cb = create_group_change(Uuid::new_v4(), group_b, creator, 1);
    s.commit(&cb).unwrap();
    assert_eq!(s.current_version().unwrap(), 2);

    // A change mixing two Groups in one change_id is rejected.
    let mixed_change_id = Uuid::new_v4();
    let event_a = entry(Uuid::new_v4(), mixed_change_id, group_a, "member.renamed");
    let event_b = entry(Uuid::new_v4(), mixed_change_id, group_b, "member.renamed");
    let mixed = change(mixed_change_id, 2, vec![event_a, event_b]);
    assert!(matches!(
        s.commit(&mixed).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // An event for a Group with no creation is rejected.
    let phantom_group = Uuid::new_v4();
    let phantom = change(
        Uuid::new_v4(),
        2,
        vec![entry(
            Uuid::new_v4(),
            Uuid::new_v4(),
            phantom_group,
            "member.renamed",
        )],
    );
    assert!(matches!(
        s.commit(&phantom).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Record-scoped reads match only within the given Group.
    let record_id = Uuid::new_v4();
    let record_change_id = Uuid::new_v4();
    let mut record_event = entry(Uuid::new_v4(), record_change_id, group_a, "expense.created");
    record_event.payload = serde_json::json!({ "expense_id": record_id.to_string() });
    let rc = change(record_change_id, 2, vec![record_event]);
    s.commit(&rc).unwrap();

    let in_a = s
        .read_history(HistoryScope::Record {
            group_id: group_a,
            record_id,
        })
        .unwrap();
    assert_eq!(in_a.len(), 1);
    let in_b = s
        .read_history(HistoryScope::Record {
            group_id: group_b,
            record_id,
        })
        .unwrap();
    assert!(in_b.is_empty(), "record scope must not leak across groups");
}

/// Append identity acceptance cases 5, 15, 16, 18, 19, 124, 137: intra-batch
/// duplicate event IDs (equal content collapses, different content is
/// `IdConflict`), complete-change-group identity on retry (reverse order is
/// a no-op; a subset is `IdConflict`), distinct creation-ID counting
/// (identical repeats count once; different bytes under one creation ID are
/// deferred `IdConflict`; two different creation IDs are `InvalidData`).
pub fn exercise_append_identity_cases<S: Storage>(s: &S) {
    let group = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let c1 = Uuid::new_v4();
    let first = create_group_change(c1, group, creator, 0);
    let first_len = first.events.len();
    assert_eq!(s.commit(&first).unwrap(), 1);

    // Case 18 setup: a two-event change C2.
    let c2 = Uuid::new_v4();
    let mut e1 = entry(Uuid::new_v4(), c2, group, "member.renamed");
    let mut e2 = entry(Uuid::new_v4(), c2, group, "member.renamed");
    e1.basis = vec![c1];
    e2.basis = vec![c1];
    e2.at = e1.at.clone();
    let change_c2 = change(c2, 1, vec![e1.clone(), e2.clone()]);
    assert_eq!(s.commit(&change_c2).unwrap(), 2);
    assert_eq!(
        s.read_history(HistoryScope::All).unwrap().len(),
        first_len + 2
    );

    // Case 18: retrying the complete change with its events in reverse order
    // is a no-op; event order does not alter complete-group identity.
    let reversed = change(c2, 2, vec![e2.clone(), e1.clone()]);
    assert_eq!(s.commit(&reversed).unwrap(), 2);
    assert_eq!(
        s.read_history(HistoryScope::All).unwrap().len(),
        first_len + 2
    );

    // Case 19: appending only one event of the existing two-event change is
    // IdConflict — a subset is not an identical retry. (The envelope keeps
    // change C2; the commit receipt uses a fresh ID so the shared pipeline,
    // not the receipt check, classifies it.)
    let subset = Change {
        change_id: Uuid::new_v4(),
        expected_version: 2,
        events: vec![e1.clone()],
        session: None,
    };
    assert!(matches!(
        s.commit(&subset).unwrap_err(),
        StorageError::IdConflict(_)
    ));
    assert_eq!(s.current_version().unwrap(), 2);

    // Case 15: one event twice in one batch with equal content collapses to
    // one append.
    let c3 = Uuid::new_v4();
    let mut twin = entry(Uuid::new_v4(), c3, group, "member.renamed");
    twin.basis = vec![c1];
    let twins = change(c3, 2, vec![twin.clone(), twin.clone()]);
    assert_eq!(s.commit(&twins).unwrap(), 3);
    assert_eq!(
        s.read_history(HistoryScope::All).unwrap().len(),
        first_len + 3
    );

    // Case 16: one ID twice in one batch with different content is
    // IdConflict; nothing is appended.
    let c4 = Uuid::new_v4();
    let mut dup_a = entry(Uuid::new_v4(), c4, group, "member.renamed");
    let mut dup_b = dup_a.clone();
    dup_a.basis = vec![c1];
    dup_b.basis = vec![c1];
    dup_b.payload = serde_json::json!({ "note": "different" });
    let conflict = change(c4, 3, vec![dup_a, dup_b]);
    assert!(matches!(
        s.commit(&conflict).unwrap_err(),
        StorageError::IdConflict(_)
    ));
    assert_eq!(s.current_version().unwrap(), 3);
    assert_eq!(
        s.read_history(HistoryScope::All).unwrap().len(),
        first_len + 3
    );

    // Case 124: a batch repeating one group.created with identical ID and
    // bytes counts the distinct creation ID once and appends it once.
    let group_h = Uuid::new_v4();
    let c5 = Uuid::new_v4();
    let created_h = group_created(c5, group_h, Uuid::new_v4());
    let repeat_identical = change(c5, 3, vec![created_h.clone(), created_h.clone()]);
    assert_eq!(s.commit(&repeat_identical).unwrap(), 4);
    assert_eq!(
        s.read_history(HistoryScope::All).unwrap().len(),
        first_len + 4
    );

    // Case 137: a batch repeating one creation ID and Group with different
    // non-UUID bytes counts once for structure, then reports the deferred
    // IdConflict after the structural checks.
    let group_i = Uuid::new_v4();
    let c6 = Uuid::new_v4();
    let mut created_i1 = group_created(c6, group_i, Uuid::new_v4());
    let mut created_i2 = created_i1.clone();
    created_i1.payload = serde_json::json!({
        "group_id": group_i.to_string(),
        "display_name": "Name One"
    });
    created_i2.payload = serde_json::json!({
        "group_id": group_i.to_string(),
        "display_name": "Name Two"
    });
    let repeat_conflicting = change(c6, 4, vec![created_i1, created_i2]);
    assert!(matches!(
        s.commit(&repeat_conflicting).unwrap_err(),
        StorageError::IdConflict(_)
    ));
    assert_eq!(s.current_version().unwrap(), 4);

    // Case 5: two different group.created event IDs with one Group UUID in
    // one batch are InvalidData (structural, before identity classification).
    let group_j = Uuid::new_v4();
    let c7 = Uuid::new_v4();
    let created_j1 = group_created(c7, group_j, Uuid::new_v4());
    let created_j2 = group_created(c7, group_j, Uuid::new_v4());
    let two_creations = change(c7, 4, vec![created_j1, created_j2]);
    assert!(matches!(
        s.commit(&two_creations).unwrap_err(),
        StorageError::InvalidData(_)
    ));
    assert_eq!(s.current_version().unwrap(), 4);
}

/// Import acceptance cases 92, 94, 95, 96, 101, 102, 133: wrapper version
/// mismatch is `Unsupported`, duplicate IDs in one file, header scope
/// mismatch, subset and superset change groups against the log, and empty
/// event files.
pub fn exercise_import_identity_cases<S: Storage>(
    make: impl Fn() -> S,
    make_fresh: impl Fn() -> S,
) {
    let source = make();
    let group = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let c1 = Uuid::new_v4();
    let first = create_group_change(c1, group, creator, 0);
    source.commit(&first).unwrap();

    // A second two-event change C2 in the same Group.
    let c2 = Uuid::new_v4();
    let mut e1 = entry(Uuid::new_v4(), c2, group, "member.renamed");
    let mut e2 = entry(Uuid::new_v4(), c2, group, "member.renamed");
    e1.basis = vec![c1];
    e2.basis = vec![c1];
    e2.at = e1.at.clone();
    e2.by = e1.by.clone();
    source
        .commit(&change(c2, 1, vec![e1.clone(), e2.clone()]))
        .unwrap();

    let full_export = source.export_group(group).unwrap();

    // Target already holds the complete Group.
    let target = make_fresh();
    target.import_group(&full_export, 0).unwrap();
    let target_len = target.read_history(HistoryScope::All).unwrap().len();

    // Case 101: an otherwise complete group snapshot containing only a
    // subset of a change already in the log is IdConflict before core.
    let mut subset_events: Vec<HistoryEntry> = first.events.clone();
    subset_events.push(e1.clone());
    let subset_file =
        crate::transfer::encode_group_export(group, &envelopes_of(&subset_events)).unwrap();
    assert!(matches!(
        target.import_group(&subset_file, 1).unwrap_err(),
        StorageError::IdConflict(_)
    ));
    assert_eq!(
        target.read_history(HistoryScope::All).unwrap().len(),
        target_len
    );

    // Case 102: the file and the log use one change_id with different
    // complete groups (here a superset) — IdConflict before core.
    let mut e3 = entry(Uuid::new_v4(), c2, group, "member.renamed");
    e3.basis = vec![c1];
    e3.at = e1.at.clone();
    e3.by = e1.by.clone();
    let mut superset_events: Vec<HistoryEntry> = first.events.clone();
    superset_events.extend([e1.clone(), e2.clone(), e3]);
    let superset_file =
        crate::transfer::encode_group_export(group, &envelopes_of(&superset_events)).unwrap();
    assert!(matches!(
        target.import_group(&superset_file, 1).unwrap_err(),
        StorageError::IdConflict(_)
    ));

    // Case 94: one event ID with two contents in one file is IdConflict.
    let mut e1_conflict = e1.clone();
    e1_conflict.payload = serde_json::json!({ "note": "conflicting" });
    let mut conflict_events: Vec<HistoryEntry> = first.events.clone();
    conflict_events.extend([e1.clone(), e1_conflict.clone()]);
    let conflict_file =
        crate::transfer::encode_group_export(group, &envelopes_of(&conflict_events)).unwrap();
    let fresh = make_fresh();
    assert!(matches!(
        fresh.import_group(&conflict_file, 0).unwrap_err(),
        StorageError::IdConflict(_)
    ));

    // Case 95: one event twice with equal content in one file is appended
    // once.
    let mut twin_events: Vec<HistoryEntry> = first.events.clone();
    twin_events.extend([e1.clone(), e1.clone()]);
    let twin_file =
        crate::transfer::encode_group_export(group, &envelopes_of(&twin_events)).unwrap();
    let fresh = make_fresh();
    fresh.import_group(&twin_file, 0).unwrap();
    assert_eq!(
        fresh.read_history(HistoryScope::All).unwrap().len(),
        first.events.len() + 1
    );

    // Case 96: the wrapper header group_id differs from a raw event's scope.
    let wrong_header =
        crate::transfer::encode_group_export(Uuid::new_v4(), &envelopes_of(&first.events)).unwrap();
    let fresh = make_fresh();
    assert!(matches!(
        fresh.import_group(&wrong_header, 0).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Case 133: an events file with zero events is InvalidData.
    let empty_file = crate::transfer::encode_group_export(group, &[]).unwrap();
    let fresh = make_fresh();
    assert!(matches!(
        fresh.import_group(&empty_file, 0).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Case 92: a newer wrapper version is Unsupported; nothing is appended.
    let text = String::from_utf8(full_export.clone()).unwrap();
    let newer = text.replacen("\"version\": \"1\"", "\"version\": \"2\"", 1);
    assert_ne!(newer, text, "version string must be present in the wrapper");
    let fresh = make_fresh();
    assert!(matches!(
        fresh.import_group(newer.as_bytes(), 0).unwrap_err(),
        StorageError::Unsupported(_)
    ));
    assert_eq!(fresh.current_version().unwrap(), 0);

    // Case 119: the file and the local log together have two different
    // group.created IDs with one Group UUID, and an identity conflict
    // coexists — the candidate-union InvalidData wins before identity
    // classification.
    let mut creation_b = group_created(Uuid::new_v4(), group, Uuid::new_v4());
    creation_b.change_id = Uuid::new_v4();
    let mut e1_conflict2 = e1.clone();
    e1_conflict2.payload = serde_json::json!({ "note": "conflicting" });
    let union_conflict_file =
        crate::transfer::encode_group_export(group, &envelopes_of(&[creation_b, e1_conflict2]))
            .unwrap();
    assert!(matches!(
        target.import_group(&union_conflict_file, 1).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Case 120: a file with conflicting duplicate IDs AND mixed change
    // metadata — the source-structure InvalidData wins before the deferred
    // IdConflict.
    let mut e_mixed = entry(Uuid::new_v4(), c2, group, "member.renamed");
    e_mixed.by = Uuid::new_v4().to_string();
    e_mixed.basis = vec![c1];
    e_mixed.at = e1.at.clone();
    let mixed_file = crate::transfer::encode_group_export(
        group,
        &envelopes_of(&[
            first.events[0].clone(),
            first.events[1].clone(),
            e1.clone(),
            e1_conflict,
            e_mixed,
        ]),
    )
    .unwrap();
    let fresh = make_fresh();
    assert!(matches!(
        fresh.import_group(&mixed_file, 0).unwrap_err(),
        StorageError::InvalidData(_)
    ));
}

/// Encodes entries into validated envelopes for hand-built transfer files.
fn envelopes_of(entries: &[HistoryEntry]) -> Vec<Envelope> {
    entries
        .iter()
        .map(|e| Envelope::from_entry(e).expect("valid test entry"))
        .collect()
}

/// Case 149: a manifest-only dataset loads successfully, but its backup is
/// InvalidData and produces no file. Restore also rejects a zero-event
/// backup.
pub fn exercise_backup_empty_cases<S: Storage>(make: impl Fn() -> S) {
    let s = make();
    // A session-only first commit initializes the manifest with no events.
    let session_only = change_with_session(
        Uuid::new_v4(),
        0,
        vec![],
        serde_json::json!({ "screen": "Home" }),
    );
    s.commit(&session_only).unwrap();
    let loaded = s.load().unwrap().expect("manifest-only dataset loads");
    assert!(loaded.manifest.is_some());
    assert!(s.read_history(HistoryScope::All).unwrap().is_empty());

    // Case 149: backup of the manifest-only dataset is InvalidData.
    assert!(matches!(
        s.backup_dataset().unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Restore rejects a zero-event backup file.
    let manifest = loaded.manifest.unwrap();
    let zero_event_backup = crate::transfer::encode_dataset_backup(&manifest, &[]).unwrap();
    let fresh = make();
    assert!(matches!(
        fresh.restore_dataset(&zero_event_backup, 0).unwrap_err(),
        StorageError::InvalidData(_)
    ));
}
