//! Fault-injection tests: journals and recovery across restarts, crashes
//! between persistent writes, conditional-ref lock tampering, and
//! prevalidation failure-before-mutation.

mod common;

use borrowchecker_storage::testing;
use borrowchecker_storage::{HistoryScope, Storage, StorageError};
use borrowchecker_storage_git::journal;
use borrowchecker_storage_git::repo::{self, RefUpdate};
use common::*;
use puregit::odb::ObjectDatabase as _;
use uuid::Uuid;

#[test]
fn crash_after_integrate_journal_before_ref_move_is_recovered() {
    let dir = temp_dir("fault-integrate");
    let remote = init_remote(&dir);
    let a = bound_adapter(&dir.join("a"), &remote);
    let b = bound_adapter(&dir.join("b"), &remote);
    a.initialize_dataset().unwrap();
    b.sync().unwrap();
    let creator = Uuid::new_v4();
    let cb = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    b.commit(&cb).unwrap();
    b.sync().unwrap();

    // Simulate a crash on A after the integrate journal was written but
    // before the log ref moved. A has fetched the remote objects (as the
    // fetch stage would have) but not integrated them.
    {
        let mut repo_a = repo::open_or_init(&dir.join("a")).unwrap();
        let remote_repo = repo::open_or_init(&remote).unwrap();
        let mut transport = puregit::server::LocalTransport::new(&remote_repo);
        puregit::client::fetch(&mut repo_a, &mut transport).unwrap();
    }
    let bound_url = journal::bound_url(&dir.join("a")).unwrap().unwrap();
    let repo_a = repo::open_or_init(&dir.join("a")).unwrap();
    let old_tip = repo::read_ref(&repo_a, repo::LOG_REF).unwrap().unwrap();
    let repo_remote = repo::open_or_init(&remote).unwrap();
    let fetched_tip = repo::read_ref(&repo_remote, repo::MAIN_REF)
        .unwrap()
        .unwrap();
    // The integration commit A would have written: union tree, parents
    // [old_tip, fetched_tip].
    let new_tip = {
        let fetched_snapshot = repo::read_snapshot(&repo_a, &fetched_tip).unwrap();
        let mut entries = repo::leaf_entries(&repo_a, &fetched_tip).unwrap();
        let local_snapshot = repo::read_snapshot(&repo_a, &old_tip).unwrap();
        let local_entries = repo::leaf_entries(&repo_a, &old_tip).unwrap();
        for envelope in &local_snapshot.events {
            if fetched_snapshot
                .events
                .iter()
                .any(|f| f.id() == envelope.id())
            {
                continue;
            }
            let path = repo::event_path(envelope);
            let blob = local_entries
                .iter()
                .find(|(p, _, _)| p == &path)
                .map(|(_, _, id)| *id)
                .unwrap();
            entries.retain(|(p, _, _)| p != &path);
            entries.push((path, puregit::object::FileMode::Regular, blob));
        }
        let tree = repo::build_tree(&repo_a, entries).unwrap();
        let signature = repo::integration_signature(repo::now_seconds());
        repo::write_commit(
            &repo_a,
            tree,
            vec![old_tip, fetched_tip],
            &signature,
            format!("sync {}\n", fetched_tip.to_hex()).as_bytes(),
        )
        .unwrap()
    };
    journal::write_integrate_journal(
        &dir.join("a"),
        &journal::IntegrateJournal {
            url: bound_url,
            old_tip: Some(old_tip),
            new_tip,
            fetched_tip,
            version: None,
        },
    )
    .unwrap();
    drop(a);

    // Reopen: recovery completes the integration (moves both tips), then the
    // store loads the union.
    let a2 = bound_adapter(&dir.join("a"), &remote);
    let loaded = a2.load().unwrap().unwrap();
    assert_eq!(
        a2.read_history(HistoryScope::All).unwrap().len(),
        cb.events.len(),
        "recovered integration is visible"
    );
    assert!(
        journal::read_integrate_journal(&dir.join("a"))
            .unwrap()
            .is_none(),
        "journal removed after recovery"
    );
    let accepted = repo::read_ref(
        &repo::open_or_init(&dir.join("a")).unwrap(),
        repo::REMOTE_REF,
    )
    .unwrap()
    .unwrap();
    assert_eq!(accepted, fetched_tip, "accepted tip moved by recovery");
    // `pending` lists change IDs committed locally but not yet pushed.
    // Recovery completed the integration and moved both tips (the log ref to
    // the union commit, the accepted ref to the fetched tip), and A had no
    // local commits of its own — so nothing remains unpushed.
    assert!(
        loaded.pending.is_empty(),
        "recovery left no unpushed changes, got {:?}",
        loaded.pending
    );
    cleanup(&dir);
}

#[test]
fn crash_after_integrate_ref_moves_before_version_save_is_recovered() {
    // The integration version bump is journaled with the integrate journal
    // (before the ref moves) and completed before the journal is removed,
    // so a crash between the ref moves and the sidecar save cannot
    // under-count the local revision.
    let dir = temp_dir("fault-version");
    let remote = init_remote(&dir);
    let a = bound_adapter(&dir.join("a"), &remote);
    let b = bound_adapter(&dir.join("b"), &remote);
    a.initialize_dataset().unwrap();
    b.sync().unwrap();
    let creator = Uuid::new_v4();
    let cb = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    b.commit(&cb).unwrap();
    b.sync().unwrap();

    // A fetches the remote objects (as the fetch stage would have).
    {
        let mut repo_a = repo::open_or_init(&dir.join("a")).unwrap();
        let remote_repo = repo::open_or_init(&remote).unwrap();
        let mut transport = puregit::server::LocalTransport::new(&remote_repo);
        puregit::client::fetch(&mut repo_a, &mut transport).unwrap();
    }
    let repo_a = repo::open_or_init(&dir.join("a")).unwrap();
    let old_tip = repo::read_ref(&repo_a, repo::LOG_REF).unwrap().unwrap();
    let repo_remote = repo::open_or_init(&remote).unwrap();
    let fetched_tip = repo::read_ref(&repo_remote, repo::MAIN_REF)
        .unwrap()
        .unwrap();
    // The integration commit A would have written: union tree, parents
    // [old_tip, fetched_tip].
    let new_tip = {
        let fetched_snapshot = repo::read_snapshot(&repo_a, &fetched_tip).unwrap();
        let mut entries = repo::leaf_entries(&repo_a, &fetched_tip).unwrap();
        let local_snapshot = repo::read_snapshot(&repo_a, &old_tip).unwrap();
        let local_entries = repo::leaf_entries(&repo_a, &old_tip).unwrap();
        for envelope in &local_snapshot.events {
            if fetched_snapshot
                .events
                .iter()
                .any(|f| f.id() == envelope.id())
            {
                continue;
            }
            let path = repo::event_path(envelope);
            let blob = local_entries
                .iter()
                .find(|(p, _, _)| p == &path)
                .map(|(_, _, id)| *id)
                .unwrap();
            entries.retain(|(p, _, _)| p != &path);
            entries.push((path, puregit::object::FileMode::Regular, blob));
        }
        let tree = repo::build_tree(&repo_a, entries).unwrap();
        let signature = repo::integration_signature(repo::now_seconds());
        repo::write_commit(
            &repo_a,
            tree,
            vec![old_tip, fetched_tip],
            &signature,
            format!("sync {}\n", fetched_tip.to_hex()).as_bytes(),
        )
        .unwrap()
    };
    let bound_url = journal::bound_url(&dir.join("a")).unwrap().unwrap();
    let old_version = borrowchecker_storage_git::state::load(&dir.join("a"))
        .unwrap()
        .version;
    // Crash simulation: the journal (carrying the version intent) is
    // written and both refs moved, but the sidecar save never happened.
    journal::write_integrate_journal(
        &dir.join("a"),
        &journal::IntegrateJournal {
            url: bound_url,
            old_tip: Some(old_tip),
            new_tip,
            fetched_tip,
            version: Some((old_version, old_version + 1)),
        },
    )
    .unwrap();
    repo::conditional_ref(&dir.join("a"), repo::LOG_REF, Some(new_tip), Some(old_tip)).unwrap();
    let accepted = repo::read_ref(&repo_a, repo::REMOTE_REF).unwrap();
    repo::conditional_ref(
        &dir.join("a"),
        repo::REMOTE_REF,
        Some(fetched_tip),
        accepted,
    )
    .unwrap();
    drop(a);

    // Reopen: recovery completes the integration AND the journaled version
    // transition — the revision must not under-count.
    let a2 = bound_adapter(&dir.join("a"), &remote);
    let loaded = a2.load().unwrap().unwrap();
    assert_eq!(
        loaded.version,
        old_version + 1,
        "the integrated revision must not under-count"
    );
    assert_eq!(
        a2.read_history(HistoryScope::All).unwrap().len(),
        cb.events.len(),
        "recovered integration is visible"
    );
    assert!(
        journal::read_integrate_journal(&dir.join("a"))
            .unwrap()
            .is_none(),
        "journal removed after recovery"
    );
    cleanup(&dir);
}

#[test]
fn crash_between_ref_move_and_sidecar_keeps_lookup_correct() {
    let dir = temp_dir("fault-sidecar");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let change = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    storage.commit(&change).unwrap();

    // Simulate a crash after the ref move but before the sidecar write:
    // rewind the sidecar to pristine while the log keeps the commit.
    borrowchecker_storage_git::state::save(
        &repo_dir,
        &borrowchecker_storage_git::state::LocalState::default(),
    )
    .unwrap();
    drop(storage);

    let reopened = local_adapter(&repo_dir);
    // The log-derived fallback still recognizes the identical retry.
    assert_eq!(
        reopened.lookup_change(&change).unwrap(),
        Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
    );
    assert_eq!(
        reopened.read_history(HistoryScope::All).unwrap().len(),
        change.events.len()
    );
    cleanup(&dir);
}

#[test]
fn unreadable_log_ref_is_io_not_absence() {
    let dir = temp_dir("fault-ref");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let change = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    storage.commit(&change).unwrap();
    drop(storage);

    // Corrupt the log ref file: unreadable content must be Io, not absence.
    let ref_path = repo_dir.join(repo::LOG_REF);
    std::fs::write(&ref_path, b"not-a-valid-object-id\n").unwrap();
    let reopened = local_adapter(&repo_dir);
    let err = reopened.load().unwrap_err();
    assert!(matches!(err, StorageError::Io(_)), "got {err:?}");
    cleanup(&dir);
}

#[test]
fn conditional_ref_rejects_concurrent_move() {
    let dir = temp_dir("fault-cas");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    storage.commit(&c1).unwrap();
    drop(storage);

    let repo = repo::open_or_init(&repo_dir).unwrap();
    let tip = repo::read_ref(&repo, repo::LOG_REF).unwrap().unwrap();
    // A second writer moved the ref; a CAS from the old value must fail
    // without changing anything.
    let other = repo::write_blob(&repo, b"other\n").unwrap();
    let tree = repo::build_tree(
        &repo,
        vec![(b"other".to_vec(), puregit::object::FileMode::Regular, other)],
    )
    .unwrap();
    let signature = repo::metadata_signature(1_700_000_000);
    let other_commit = repo::write_commit(&repo, tree, vec![tip], &signature, b"other\n").unwrap();
    assert_eq!(
        repo::conditional_ref(&repo_dir, repo::LOG_REF, Some(other_commit), Some(tip)).unwrap(),
        RefUpdate::Done
    );
    assert_eq!(
        repo::conditional_ref(&repo_dir, repo::LOG_REF, Some(tip), Some(tip)).unwrap(),
        RefUpdate::NotAtExpected
    );
    assert_eq!(
        repo::read_ref(&repo, repo::LOG_REF).unwrap(),
        Some(other_commit),
        "the failed CAS changed nothing"
    );
    cleanup(&dir);
}

#[test]
fn lock_replacement_is_detected_and_preserved() {
    let dir = temp_dir("fault-lock");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    storage.commit(&c1).unwrap();
    drop(storage);

    // A foreign lock file at the ref lock path blocks the update and is
    // never unlinked by cleanup.
    let lock = repo_dir.join(format!("{}.lock", repo::LOG_REF));
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::write(&lock, b"another writer\n").unwrap();
    let repo = repo::open_or_init(&repo_dir).unwrap();
    let tip = repo::read_ref(&repo, repo::LOG_REF).unwrap().unwrap();
    let err = repo::conditional_ref(&repo_dir, repo::LOG_REF, Some(tip), Some(tip)).unwrap_err();
    assert!(err.to_string().contains("cannot lock ref"), "got {err:?}");
    assert_eq!(
        std::fs::read(&lock).unwrap(),
        b"another writer\n",
        "the foreign lock is preserved"
    );
    assert_eq!(repo::read_ref(&repo, repo::LOG_REF).unwrap(), Some(tip));
    cleanup(&dir);
}

#[test]
fn prevalidation_failures_happen_before_any_mutation() {
    let dir = temp_dir("fault-prevalidate");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let group = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), group, creator, 0);
    storage.commit(&c1).unwrap();
    let tip_before = {
        let repo = repo::open_or_init(&repo_dir).unwrap();
        repo::read_ref(&repo, repo::LOG_REF).unwrap()
    };
    let version_before = storage.current_version().unwrap();

    // Identity conflict: same event ID, different content.
    let mut conflicting = c1.events[0].clone();
    conflicting.payload = serde_json::json!({ "note": "changed" });
    let bad = testing::change(Uuid::new_v4(), 1, vec![conflicting]);
    assert!(matches!(
        storage.commit(&bad).unwrap_err(),
        StorageError::IdConflict(_) | StorageError::InvalidData(_)
    ));

    // Mixed change metadata: one change, two actors.
    let mut e1 = testing::entry(Uuid::new_v4(), Uuid::new_v4(), group, "member.renamed");
    let mut e2 = testing::entry(Uuid::new_v4(), e1.change_id, group, "member.renamed");
    e2.by = Uuid::new_v4().to_string();
    e1.at = testing::AT.to_string();
    e2.at = "2026-12-27T10:15:31Z".to_string();
    let mixed = testing::change(e1.change_id, 1, vec![e1, e2]);
    assert!(matches!(
        storage.commit(&mixed).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Nothing moved: same tip, same version, same history.
    let repo = repo::open_or_init(&repo_dir).unwrap();
    assert_eq!(repo::read_ref(&repo, repo::LOG_REF).unwrap(), tip_before);
    assert_eq!(storage.current_version().unwrap(), version_before);
    assert_eq!(
        storage.read_history(HistoryScope::All).unwrap().len(),
        c1.events.len()
    );
    cleanup(&dir);
}

#[test]
fn illegal_tree_entries_are_rejected_on_read() {
    let dir = temp_dir("fault-tree");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    storage.commit(&c1).unwrap();
    drop(storage);

    // Graft a symlink into the tip tree: reading must refuse it.
    let repo = repo::open_or_init(&repo_dir).unwrap();
    let tip = repo::read_ref(&repo, repo::LOG_REF).unwrap().unwrap();
    let mut entries = repo::leaf_entries(&repo, &tip).unwrap();
    let target = repo::write_blob(&repo, b"/etc/passwd").unwrap();
    entries.push((
        b"evil-link".to_vec(),
        puregit::object::FileMode::Symlink,
        target,
    ));
    let tree = repo::build_tree(&repo, entries).unwrap();
    let signature = repo::metadata_signature(repo::now_seconds());
    let evil = repo::write_commit(&repo, tree, vec![tip], &signature, b"evil\n").unwrap();
    repo::conditional_ref(&repo_dir, repo::LOG_REF, Some(evil), Some(tip)).unwrap();

    let reopened = local_adapter(&repo_dir);
    let err = reopened.load().unwrap_err();
    assert!(
        matches!(err, StorageError::InvalidData(_)),
        "symlink must be refused, got {err:?}"
    );
    cleanup(&dir);
}

#[test]
fn event_path_mismatch_is_rejected_on_read() {
    let dir = temp_dir("fault-path");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let group = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), group, creator, 0);
    storage.commit(&c1).unwrap();
    drop(storage);

    // Move an event file to a path that does not match its envelope.
    let repo = repo::open_or_init(&repo_dir).unwrap();
    let tip = repo::read_ref(&repo, repo::LOG_REF).unwrap().unwrap();
    let snapshot = repo::read_snapshot(&repo, &tip).unwrap();
    let envelope = snapshot.events.first().unwrap().clone();
    let mut entries = repo::leaf_entries(&repo, &tip).unwrap();
    let correct_path = repo::event_path(&envelope);
    let blob = entries
        .iter()
        .find(|(p, _, _)| p == &correct_path)
        .map(|(_, _, id)| *id)
        .unwrap();
    entries.retain(|(p, _, _)| p != &correct_path);
    let wrong_path = format!("events/wrong.type/{}.json", envelope.id()).into_bytes();
    entries.push((wrong_path, puregit::object::FileMode::Regular, blob));
    let tree = repo::build_tree(&repo, entries).unwrap();
    let signature = repo::metadata_signature(repo::now_seconds());
    let evil = repo::write_commit(&repo, tree, vec![tip], &signature, b"evil\n").unwrap();
    repo::conditional_ref(&repo_dir, repo::LOG_REF, Some(evil), Some(tip)).unwrap();

    let reopened = local_adapter(&repo_dir);
    let err = reopened.load().unwrap_err();
    assert!(
        matches!(err, StorageError::InvalidData(_)),
        "path mismatch must be refused, got {err:?}"
    );
    cleanup(&dir);
}

#[test]
fn event_blob_bytes_round_trip_exactly_and_corruption_is_rejected() {
    let dir = temp_dir("fault-blob");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    storage.commit(&c1).unwrap();
    let history = storage.read_history(HistoryScope::All).unwrap();
    drop(storage);

    let repo = repo::open_or_init(&repo_dir).unwrap();
    let tip = repo::read_ref(&repo, repo::LOG_REF).unwrap().unwrap();
    let snapshot = repo::read_snapshot(&repo, &tip).unwrap();
    let envelope = snapshot.events.first().unwrap().clone();
    let path = repo::event_path(&envelope);
    let entries = repo::leaf_entries(&repo, &tip).unwrap();
    let blob_id = entries
        .iter()
        .find(|(p, _, _)| p == &path)
        .map(|(_, _, id)| *id)
        .unwrap();

    // Byte-exact round-trip through Git: the stored blob is exactly the
    // envelope's canonical bytes (final LF included), the adapter reads the
    // same bytes back, and re-parsing them yields an equal envelope.
    let stored = repo.objects().read(&blob_id).unwrap().1;
    assert_eq!(stored.as_slice(), envelope.canonical_bytes());
    assert!(stored.ends_with(b"\n"), "final LF included");
    let reparsed = borrowchecker_storage::Envelope::from_canonical_bytes(&stored).unwrap();
    assert_eq!(reparsed, envelope);
    let read_back = history
        .iter()
        .find(|e| e.id() == envelope.id())
        .unwrap()
        .canonical_bytes();
    assert_eq!(read_back, stored.as_slice());

    // A corrupted blob at the same path is rejected on read, whatever the
    // corruption: truncated (final LF dropped), extended (trailing byte
    // after the final LF), or garbage.
    let mut truncated = stored.clone();
    truncated.pop();
    let mut extended = stored.clone();
    extended.push(b' ');
    let garbage = b"this is not canonical json\n".to_vec();
    for (label, corrupted) in [
        ("truncated", truncated),
        ("extended", extended),
        ("garbage", garbage),
    ] {
        let blob = repo::write_blob(&repo, &corrupted).unwrap();
        let mut corrupted_entries = entries.clone();
        corrupted_entries.retain(|(p, _, _)| p != &path);
        corrupted_entries.push((path.clone(), puregit::object::FileMode::Regular, blob));
        let tree = repo::build_tree(&repo, corrupted_entries).unwrap();
        let signature = repo::metadata_signature(repo::now_seconds());
        let evil = repo::write_commit(
            &repo,
            tree,
            vec![tip],
            &signature,
            format!("corrupt {label}\n").as_bytes(),
        )
        .unwrap();
        assert_eq!(
            repo::conditional_ref(&repo_dir, repo::LOG_REF, Some(evil), Some(tip)).unwrap(),
            RefUpdate::Done
        );
        let reopened = local_adapter(&repo_dir);
        let err = reopened.load().unwrap_err();
        assert!(
            matches!(err, StorageError::InvalidData(_)),
            "{label} blob must be refused, got {err:?}"
        );
        drop(reopened);
        // Restore the original tip for the next variant.
        assert_eq!(
            repo::conditional_ref(&repo_dir, repo::LOG_REF, Some(tip), Some(evil)).unwrap(),
            RefUpdate::Done
        );
    }
    cleanup(&dir);
}

/// Builds the commit a save of `change` would stage on top of `base_tip`
/// (objects only), without moving any ref.
fn stage_change_commit(
    repo_dir: &std::path::Path,
    base_tip: puregit::ObjectId,
    change: &borrowchecker_storage::Change,
) -> puregit::ObjectId {
    let repo = repo::open_or_init(repo_dir).unwrap();
    let envelopes: Vec<borrowchecker_storage::Envelope> = change
        .events
        .iter()
        .map(|e| borrowchecker_storage::Envelope::from_entry(e).unwrap())
        .collect();
    let mut entries = repo::leaf_entries(&repo, &base_tip).unwrap();
    for envelope in &envelopes {
        let blob = repo::write_blob(&repo, envelope.canonical_bytes()).unwrap();
        let path = repo::event_path(envelope);
        entries.retain(|(p, _, _)| p != &path);
        entries.push((path, puregit::object::FileMode::Regular, blob));
    }
    let tree = repo::build_tree(&repo, entries).unwrap();
    let first = &envelopes[0];
    let signature = repo::change_signature(&first.header().by, &first.header().at).unwrap();
    repo::write_commit(
        &repo,
        tree,
        vec![base_tip],
        &signature,
        format!("change {}\n\ntest\n", change.change_id).as_bytes(),
    )
    .unwrap()
}

#[test]
fn save_journal_recovers_crash_before_ref_move() {
    // B7: a crash after the save journal was written but before the
    // conditional ref move is completed by recovery: the ref moves, the
    // durable metadata (version, receipt, session) is saved, the journal is
    // removed.
    let dir = temp_dir("fault-save-before");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    storage.commit(&c1).unwrap();
    let c2 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);

    let repo = repo::open_or_init(&repo_dir).unwrap();
    let t1 = repo::read_ref(&repo, repo::LOG_REF).unwrap().unwrap();
    let t2 = stage_change_commit(&repo_dir, t1, &c2);
    let content_hash = borrowchecker_storage::adapter_ops::hash_content(&c2).unwrap();
    journal::write_save_journal(
        &repo_dir,
        &journal::SaveJournal {
            old_tip: Some(t1.to_hex()),
            new_tip: Some(t2.to_hex()),
            old_version: 1,
            new_version: 2,
            receipt: Some(borrowchecker_storage_git::state::Receipt {
                change_id: c2.change_id,
                content_hash,
            }),
            new_session: None,
        },
    )
    .unwrap();
    drop(storage);

    // Reopen: recovery completes the transaction from the journal.
    let reopened = local_adapter(&repo_dir);
    assert_eq!(reopened.current_version().unwrap(), 2);
    assert_eq!(
        reopened.lookup_change(&c2).unwrap(),
        Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
    );
    assert_eq!(
        reopened.read_history(HistoryScope::All).unwrap().len(),
        c1.events.len() + c2.events.len()
    );
    assert!(journal::read_save_journal(&repo_dir).unwrap().is_none());
    let repo = repo::open_or_init(&repo_dir).unwrap();
    assert_eq!(repo::read_ref(&repo, repo::LOG_REF).unwrap(), Some(t2));
    cleanup(&dir);
}

#[test]
fn save_journal_recovers_crash_after_ref_move_before_sidecar() {
    // B7: a crash between the conditional ref move and the sidecar save must
    // not lose the receipt/session intent: recovery completes the durable
    // metadata only.
    let dir = temp_dir("fault-save-after");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    storage.commit(&c1).unwrap();
    let c2 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);

    let repo = repo::open_or_init(&repo_dir).unwrap();
    let t1 = repo::read_ref(&repo, repo::LOG_REF).unwrap().unwrap();
    let t2 = stage_change_commit(&repo_dir, t1, &c2);
    let content_hash = borrowchecker_storage::adapter_ops::hash_content(&c2).unwrap();
    journal::write_save_journal(
        &repo_dir,
        &journal::SaveJournal {
            old_tip: Some(t1.to_hex()),
            new_tip: Some(t2.to_hex()),
            old_version: 1,
            new_version: 2,
            receipt: Some(borrowchecker_storage_git::state::Receipt {
                change_id: c2.change_id,
                content_hash,
            }),
            new_session: Some(serde_json::json!({ "screen": "GroupDetail" })),
        },
    )
    .unwrap();
    // The ref moved; the sidecar did not.
    assert_eq!(
        repo::conditional_ref(&repo_dir, repo::LOG_REF, Some(t2), Some(t1)).unwrap(),
        RefUpdate::Done
    );
    drop(storage);

    let reopened = local_adapter(&repo_dir);
    assert_eq!(reopened.current_version().unwrap(), 2);
    assert_eq!(
        reopened.lookup_change(&c2).unwrap(),
        Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
    );
    let loaded = reopened.load().unwrap().unwrap();
    assert_eq!(loaded.state["local_session"]["screen"], "GroupDetail");
    assert!(journal::read_save_journal(&repo_dir).unwrap().is_none());
    cleanup(&dir);
}

#[test]
fn save_journal_fails_closed_on_state_mismatch() {
    // B7: recovery accepts only matching old/new states; anything else is a
    // hard Io error, never a silent reset.
    let dir = temp_dir("fault-save-mismatch");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    storage.commit(&c1).unwrap();
    drop(storage);

    let repo = repo::open_or_init(&repo_dir).unwrap();
    let t1 = repo::read_ref(&repo, repo::LOG_REF).unwrap().unwrap();
    // A journal whose old state no longer matches (the sidecar moved on).
    journal::write_save_journal(
        &repo_dir,
        &journal::SaveJournal {
            old_tip: Some(t1.to_hex()),
            new_tip: Some(t1.to_hex()),
            old_version: 99,
            new_version: 100,
            receipt: None,
            new_session: None,
        },
    )
    .unwrap();
    let reopened = local_adapter(&repo_dir);
    let err = reopened.load().unwrap_err();
    assert!(matches!(err, StorageError::Io(_)), "got {err:?}");
    // The journal is retained for manual inspection.
    assert!(journal::read_save_journal(&repo_dir).unwrap().is_some());
    cleanup(&dir);
}

#[test]
fn store_lock_breaks_stale_and_respects_live_holder() {
    // B7 cross-handle serialization: a lock held by a live process blocks
    // acquisition; a lock left by a dead process is stale and gets broken.
    let dir = temp_dir("fault-storelock");
    let repo_dir = dir.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let lock = repo_dir.join(borrowchecker_storage_git::store_lock::STORE_LOCK_FILE);

    // A live holder (this process) blocks acquisition.
    std::fs::write(&lock, std::process::id().to_string()).unwrap();
    assert!(
        borrowchecker_storage_git::store_lock::StoreLock::acquire_bounded(&repo_dir, 3).is_err()
    );

    // A dead holder's lock is stale and gets broken.
    let child = std::process::Command::new("true").spawn().unwrap();
    let dead_pid = child.id();
    child.wait_with_output().unwrap();
    std::fs::write(&lock, dead_pid.to_string()).unwrap();
    let guard =
        borrowchecker_storage_git::store_lock::StoreLock::acquire_bounded(&repo_dir, 5).unwrap();
    drop(guard);
    assert!(!lock.exists(), "the acquired lock is released on drop");
    cleanup(&dir);
}

#[test]
fn stale_temp_files_are_swept_at_startup() {
    // Minor: atomic_write temp files left by a crash are swept when the
    // store opens; foreign files are left untouched.
    let dir = temp_dir("fault-sweep");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    drop(storage);
    let stale = repo_dir.join(".borrowchecker-local.json.tmp-999-0");
    std::fs::write(&stale, b"partial").unwrap();
    let foreign = repo_dir.join("keep-me.txt");
    std::fs::write(&foreign, b"keep").unwrap();

    let _reopened = local_adapter(&repo_dir);
    assert!(!stale.exists(), "stale temp file swept at startup");
    assert!(foreign.exists(), "foreign files are left untouched");
    cleanup(&dir);
}
