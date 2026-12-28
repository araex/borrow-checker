//! Two git adapters syncing through a shared bare remote on disk (loopback
//! LocalTransport — the same client/server protocol stack as SSH/HTTPS).

mod common;

use borrowchecker_storage::testing;
use borrowchecker_storage::{HistoryScope, Storage, StorageError};
use borrowchecker_storage_git::journal;
use borrowchecker_storage_git::open;
use common::*;
use uuid::Uuid;

/// A remote plus two bound device adapters.
fn setup(
    tag: &str,
) -> (
    std::path::PathBuf,
    std::path::PathBuf,
    borrowchecker_storage_git::GitStorage,
    borrowchecker_storage_git::GitStorage,
) {
    let dir = temp_dir(tag);
    let remote = init_remote(&dir);
    let a = bound_adapter(&dir.join("a"), &remote);
    let b = bound_adapter(&dir.join("b"), &remote);
    (dir, remote, a, b)
}

fn canonical_set(
    storage: &borrowchecker_storage_git::GitStorage,
) -> std::collections::BTreeSet<Vec<u8>> {
    storage
        .read_history(HistoryScope::All)
        .unwrap()
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect()
}

#[test]
fn two_devices_two_groups_converge() {
    let (dir, _remote, a, b) = setup("converge");

    // A initializes the dataset; B adopts the winner's manifest.
    a.initialize_dataset().unwrap();
    let report = b.sync().unwrap();
    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert_eq!(
        b.load().unwrap().unwrap().manifest,
        a.load().unwrap().unwrap().manifest
    );

    // Both devices create different Groups offline.
    let group_a = Uuid::new_v4();
    let group_b = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let ca = testing::create_group_change(Uuid::new_v4(), group_a, creator, 1);
    let cb = testing::create_group_change(Uuid::new_v4(), group_b, creator, 1);
    a.commit(&ca).unwrap();
    b.commit(&cb).unwrap();

    // Pending reflects unpushed local events on a bound store.
    let pending_a = a.load().unwrap().unwrap().pending;
    assert_eq!(pending_a.len(), ca.events.len());

    // A syncs (pushes), B syncs (integrates A's Group, pushes the union),
    // A syncs again (integrates B's Group).
    let ra = a.sync().unwrap();
    assert!(ra.pushed, "{:?}", ra.failure);
    let rb = b.sync().unwrap();
    assert!(rb.failure.is_none(), "{:?}", rb.failure);
    assert_eq!(rb.integrated, ca.events.len());
    let ra2 = a.sync().unwrap();
    assert!(ra2.failure.is_none(), "{:?}", ra2.failure);
    assert_eq!(ra2.integrated, cb.events.len());

    // Both hold every event of both Groups, with no pending work.
    for device in [&a, &b] {
        let loaded = device.load().unwrap().unwrap();
        assert!(loaded.pending.is_empty(), "pending: {:?}", loaded.pending);
        assert_eq!(
            device.read_history(HistoryScope::All).unwrap().len(),
            ca.events.len() + cb.events.len()
        );
        assert_eq!(
            device
                .read_history(HistoryScope::Group(group_a))
                .unwrap()
                .len(),
            ca.events.len()
        );
        assert_eq!(
            device
                .read_history(HistoryScope::Group(group_b))
                .unwrap()
                .len(),
            cb.events.len()
        );
    }
    assert_eq!(canonical_set(&a), canonical_set(&b));
    assert_eq!(
        a.load().unwrap().unwrap().manifest,
        b.load().unwrap().unwrap().manifest
    );

    // A repeated sync is a no-op.
    let again = a.sync().unwrap();
    assert!(again.failure.is_none());
    assert_eq!(again.integrated, 0);
    assert!(again.pushed);
    cleanup(&dir);
}

#[test]
fn initialize_race_loser_adopts_winner() {
    let (dir, _remote, a, b) = setup("init-race");
    // A wins the race; B (pristine) must adopt A's manifest, not mismatch.
    a.initialize_dataset().unwrap();
    b.initialize_dataset().unwrap();
    let manifest_a = a.load().unwrap().unwrap().manifest.unwrap();
    let manifest_b = b.load().unwrap().unwrap().manifest.unwrap();
    assert_eq!(manifest_a.dataset_id, manifest_b.dataset_id);

    // Both can now commit and converge.
    let creator = Uuid::new_v4();
    let ca = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    let cb = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    a.commit(&ca).unwrap();
    b.commit(&cb).unwrap();
    a.sync().unwrap();
    b.sync().unwrap();
    a.sync().unwrap();
    assert_eq!(canonical_set(&a), canonical_set(&b));
    cleanup(&dir);
}

#[test]
fn initialize_preserves_existing_root_files() {
    let dir = temp_dir("init-rootfiles");
    let remote = init_remote(&dir);
    // The remote already has a `main` holding only a README.
    {
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        let blob =
            borrowchecker_storage_git::repo::write_blob(&repo, b"# remote readme\n").unwrap();
        let tree = borrowchecker_storage_git::repo::build_tree(
            &repo,
            vec![(
                b"README.md".to_vec(),
                puregit::object::FileMode::Regular,
                blob,
            )],
        )
        .unwrap();
        let signature = borrowchecker_storage_git::repo::metadata_signature(1_700_000_000);
        let commit = borrowchecker_storage_git::repo::write_commit(
            &repo,
            tree,
            vec![],
            &signature,
            b"readme\n",
        )
        .unwrap();
        borrowchecker_storage_git::repo::conditional_ref(
            &remote,
            borrowchecker_storage_git::repo::MAIN_REF,
            Some(commit),
            None,
        )
        .unwrap();
    }
    let a = bound_adapter(&dir.join("a"), &remote);
    a.initialize_dataset().unwrap();

    // The README survived; the manifest was added; no events were sent.
    let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
    let tip =
        borrowchecker_storage_git::repo::read_ref(&repo, borrowchecker_storage_git::repo::MAIN_REF)
            .unwrap()
            .unwrap();
    let snapshot = borrowchecker_storage_git::repo::read_snapshot(&repo, &tip).unwrap();
    assert!(snapshot.manifest.is_some());
    assert!(
        snapshot.events.is_empty(),
        "no events may be sent by initialization"
    );
    assert!(
        snapshot
            .root_files
            .iter()
            .any(|(path, _)| path == b"README.md"),
        "root files preserved: {:?}",
        snapshot.root_files
    );
    cleanup(&dir);
}

#[test]
fn accepted_tip_missing_main_is_remote_rewritten_and_blocked() {
    let (dir, remote, a, _b) = setup("rewritten");
    a.initialize_dataset().unwrap();
    let creator = Uuid::new_v4();
    let ca = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    a.commit(&ca).unwrap();
    a.sync().unwrap();
    assert!(a.load().unwrap().unwrap().pending.is_empty());

    // The remote loses its branch.
    {
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        let tip = borrowchecker_storage_git::repo::read_ref(
            &repo,
            borrowchecker_storage_git::repo::MAIN_REF,
        )
        .unwrap()
        .unwrap();
        borrowchecker_storage_git::repo::conditional_ref(
            &remote,
            borrowchecker_storage_git::repo::MAIN_REF,
            None,
            Some(tip),
        )
        .unwrap();
    }

    // Sync reports RemoteRewritten and keeps local work; the branch is not
    // recreated.
    let report = a.sync().unwrap();
    assert!(matches!(
        report.failure,
        Some(StorageError::RemoteRewritten)
    ));
    assert!(!report.pushed);
    assert_eq!(
        a.read_history(HistoryScope::All).unwrap().len(),
        ca.events.len(),
        "local work is kept"
    );
    {
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        assert!(
            borrowchecker_storage_git::repo::read_ref(
                &repo,
                borrowchecker_storage_git::repo::MAIN_REF
            )
            .unwrap()
            .is_none(),
            "the branch must not be recreated"
        );
    }

    // The remote is blocked until the user binds again; a plain reopen keeps
    // the block.
    let err = a.sync().unwrap_err();
    assert!(matches!(err, StorageError::RemoteRewritten));
    drop(a);
    let a2 = bound_adapter(&dir.join("a"), &remote);
    assert!(matches!(
        a2.sync().unwrap_err(),
        StorageError::RemoteRewritten
    ));

    // An explicit rebind clears the block and drops the accepted tip. The
    // remote now looks authoritatively empty — but ordinary sync NEVER
    // initializes a repository (protocol section 7, case 113): it must not
    // republish the established local dataset.
    a2.rebind().unwrap();
    let report = a2.sync().unwrap();
    assert!(
        matches!(report.failure, Some(StorageError::RemoteUninitialized)),
        "got {:?}",
        report.failure
    );
    assert!(!report.pushed);
    {
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        assert!(
            borrowchecker_storage_git::repo::read_ref(
                &repo,
                borrowchecker_storage_git::repo::MAIN_REF
            )
            .unwrap()
            .is_none(),
            "ordinary sync must not recreate the branch"
        );
    }

    // The explicit initializer publishes the manifest ALONE: no local events
    // are copied (case 113).
    a2.initialize_dataset().unwrap();
    {
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        let tip = borrowchecker_storage_git::repo::read_ref(
            &repo,
            borrowchecker_storage_git::repo::MAIN_REF,
        )
        .unwrap()
        .unwrap();
        let snapshot = borrowchecker_storage_git::repo::read_snapshot(&repo, &tip).unwrap();
        assert!(snapshot.manifest.is_some());
        assert!(
            snapshot.events.is_empty(),
            "initialization publishes only the manifest"
        );
    }

    // Now ordinary sync converges: the local events push on top of the
    // initialized remote.
    let report = a2.sync().unwrap();
    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert!(report.pushed);
    assert!(a2.load().unwrap().unwrap().pending.is_empty());
    cleanup(&dir);
}

#[test]
fn dataset_mismatch_blocks_until_rebind() {
    let dir = temp_dir("mismatch");
    std::fs::create_dir_all(dir.join("ra")).unwrap();
    std::fs::create_dir_all(dir.join("rb")).unwrap();
    let remote_a = dir.join("ra").join("remote.git");
    let remote_b = dir.join("rb").join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote_a).unwrap();
    borrowchecker_storage_git::repo::init_bare(&remote_b).unwrap();

    // Device C establishes its own dataset identity on remote B.
    let c = bound_adapter(&dir.join("c"), &remote_b);
    c.initialize_dataset().unwrap();
    let creator = Uuid::new_v4();
    let cc = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    c.commit(&cc).unwrap();
    c.sync().unwrap();
    let manifest_c = c.load().unwrap().unwrap().manifest.unwrap();

    // Device A initializes remote A with a different identity.
    let a = bound_adapter(&dir.join("a"), &remote_a);
    a.initialize_dataset().unwrap();
    let manifest_a = a.load().unwrap().unwrap().manifest.unwrap();
    assert_ne!(manifest_a.dataset_id, manifest_c.dataset_id);

    // C rebinds to remote A: the mismatch is refused and blocked.
    drop(c);
    let c2 = bound_adapter(&dir.join("c"), &remote_a);
    let report = c2.sync().unwrap();
    assert!(matches!(
        report.failure,
        Some(StorageError::DatasetMismatch)
    ));
    // Accepted history and pending work are unchanged.
    assert_eq!(
        c2.read_history(HistoryScope::All).unwrap().len(),
        cc.events.len()
    );
    // Blocked: sync fails without contacting the remote.
    assert!(matches!(
        c2.sync().unwrap_err(),
        StorageError::DatasetMismatch
    ));
    // Explicitly binding the same URL again clears the block; the unchanged
    // mismatching remote is refused again (and blocked again).
    c2.rebind().unwrap();
    let report = c2.sync().unwrap();
    assert!(matches!(
        report.failure,
        Some(StorageError::DatasetMismatch)
    ));
    cleanup(&dir);
}

#[test]
fn core_refusal_prevents_integration() {
    let dir = temp_dir("core-gate");
    let remote = init_remote(&dir);
    // A accepts everything; B's core rejects payloads marked "reject".
    let a = open(
        bound_config(&dir.join("a"), &remote),
        testing::dummy_reducer(),
    )
    .unwrap();
    let b = open(
        bound_config(&dir.join("b"), &remote),
        testing::rejecting_reducer(),
    )
    .unwrap();

    a.initialize_dataset().unwrap();
    b.sync().unwrap();
    let creator = Uuid::new_v4();
    let group = Uuid::new_v4();
    let ca = testing::create_group_change(Uuid::new_v4(), group, creator, 1);
    a.commit(&ca).unwrap();

    // A adds an event B's core refuses.
    let mut bad = testing::entry(Uuid::new_v4(), Uuid::new_v4(), group, "expense.created");
    bad.payload = serde_json::json!({ "reject": true });
    let bad_change = testing::change(bad.change_id, 2, vec![bad]);
    a.commit(&bad_change).unwrap();
    a.sync().unwrap();

    // B's sync ends with the core's reason; nothing is integrated.
    let before = b.read_history(HistoryScope::All).unwrap().len();
    let report = b.sync().unwrap();
    match &report.failure {
        Some(StorageError::Rejected(reason)) => {
            assert!(reason.contains("core rejected"), "{reason}")
        }
        other => panic!("expected core rejection, got {other:?}"),
    }
    assert!(!report.pushed);
    assert_eq!(b.read_history(HistoryScope::All).unwrap().len(), before);
    cleanup(&dir);
}

#[test]
fn partial_integration_is_preserved_when_push_fails() {
    let (dir, remote, a, b) = setup("partial");
    a.initialize_dataset().unwrap();
    b.sync().unwrap();
    let creator = Uuid::new_v4();
    let cb = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    b.commit(&cb).unwrap();
    b.sync().unwrap();

    // A works offline, then the remote becomes read-only so the push fails.
    let ca = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    a.commit(&ca).unwrap();
    make_read_only(&remote);

    let report = a.sync().unwrap();
    assert!(
        report.failure.is_some(),
        "push failure must be reported: {report:?}"
    );
    assert!(!report.pushed);
    // The fetched events stay integrated; A's own events stay pending.
    assert_eq!(report.integrated, cb.events.len());
    let loaded = a.load().unwrap().unwrap();
    assert_eq!(
        a.read_history(HistoryScope::All).unwrap().len(),
        ca.events.len() + cb.events.len()
    );
    assert_eq!(loaded.pending.len(), ca.events.len());

    // Connectivity returns: the next sync converges.
    make_writable(&remote);
    let report = a.sync().unwrap();
    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert!(report.pushed);
    assert!(a.load().unwrap().unwrap().pending.is_empty());
    cleanup(&dir);
}

#[test]
fn lost_push_reply_is_reconciled_on_reopen() {
    let (dir, remote, a, _b) = setup("lost-reply");
    a.initialize_dataset().unwrap();
    let creator = Uuid::new_v4();
    let ca = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    a.commit(&ca).unwrap();
    a.sync().unwrap();
    assert!(a.load().unwrap().unwrap().pending.is_empty());

    // Simulate a crash after the remote confirmed the push but before the
    // accepted tip moved: a push journal whose pushed tip is the current
    // remote main, and no accepted tip.
    let bound_url = journal::bound_url(&dir.join("a")).unwrap().unwrap();
    let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
    let main_tip =
        borrowchecker_storage_git::repo::read_ref(&repo, borrowchecker_storage_git::repo::MAIN_REF)
            .unwrap()
            .unwrap();
    journal::write_push_journal(
        &dir.join("a"),
        &journal::PushJournal {
            url: bound_url,
            expected: None,
            pushed: main_tip,
        },
    )
    .unwrap();
    let accepted = borrowchecker_storage_git::repo::read_ref(
        &borrowchecker_storage_git::repo::open_or_init(&dir.join("a")).unwrap(),
        borrowchecker_storage_git::repo::REMOTE_REF,
    )
    .unwrap()
    .unwrap();
    borrowchecker_storage_git::repo::conditional_ref(
        &dir.join("a"),
        borrowchecker_storage_git::repo::REMOTE_REF,
        None,
        Some(accepted),
    )
    .unwrap();
    drop(a);

    // Reopening settles the delivery by observation: confirmed, pending 0.
    let a2 = bound_adapter(&dir.join("a"), &remote);
    let loaded = a2.load().unwrap().unwrap();
    assert!(loaded.pending.is_empty(), "pending: {:?}", loaded.pending);
    assert!(
        journal::read_push_journal(&dir.join("a"))
            .unwrap()
            .is_none(),
        "journal removed after reconciliation"
    );
    cleanup(&dir);
}

#[test]
fn expected_version_is_enforced_across_concurrent_openers() {
    let dir = temp_dir("versions");
    let repo = dir.join("repo");
    let first = local_adapter(&repo);
    let creator = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    first.commit(&c1).unwrap();

    // Two openers on the same store both loaded version 1.
    let second = local_adapter(&repo);
    let third = local_adapter(&repo);
    assert_eq!(second.current_version().unwrap(), 1);
    assert_eq!(third.current_version().unwrap(), 1);
    let c2 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    let c3 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    second.commit(&c2).unwrap();
    // The third opener's base version is now stale.
    assert!(matches!(
        third.commit(&c3).unwrap_err(),
        StorageError::VersionMismatch {
            expected: 1,
            actual: 2
        }
    ));
    cleanup(&dir);
}

#[test]
fn unbound_store_sync_contacts_nothing() {
    let dir = temp_dir("unbound");
    let storage = local_adapter(&dir.join("repo"));
    let creator = Uuid::new_v4();
    let c = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    storage.commit(&c).unwrap();
    let report = storage.sync().unwrap();
    assert_eq!(report.integrated, 0);
    assert!(!report.pushed);
    assert!(report.pending.is_empty());
    assert!(report.failure.is_none());
    cleanup(&dir);
}

#[cfg(unix)]
fn make_read_only(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    fn walk(path: &std::path::Path) {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.is_dir() {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o500));
                if let Ok(entries) = std::fs::read_dir(path) {
                    for entry in entries.flatten() {
                        walk(&entry.path());
                    }
                }
            } else {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o400));
            }
        }
    }
    walk(path);
}

#[cfg(unix)]
fn make_writable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    fn walk(path: &std::path::Path) {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.is_dir() {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
                if let Ok(entries) = std::fs::read_dir(path) {
                    for entry in entries.flatten() {
                        walk(&entry.path());
                    }
                }
            } else {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    walk(path);
}

#[test]
fn sync_never_publishes_to_uninitialized_remote() {
    // Case 113 / protocol section 7: an established local-only dataset bound
    // to an authoritatively empty remote must not be published by ordinary
    // sync; the explicit initializer publishes the manifest alone.
    let dir = temp_dir("no-implicit-init");
    let remote = init_remote(&dir);
    let repo_dir = dir.join("a");

    // Establish a local-only dataset with events.
    {
        let local = local_adapter(&repo_dir);
        let creator = Uuid::new_v4();
        let c = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
        local.commit(&c).unwrap();
    }

    // Bind the same store to the empty remote.
    let a = bound_adapter(&repo_dir, &remote);
    let report = a.sync().unwrap();
    assert!(
        matches!(report.failure, Some(StorageError::RemoteUninitialized)),
        "got {:?}",
        report.failure
    );
    assert!(!report.pushed);
    {
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        assert!(
            borrowchecker_storage_git::repo::read_ref(
                &repo,
                borrowchecker_storage_git::repo::MAIN_REF
            )
            .unwrap()
            .is_none(),
            "ordinary sync must not create main"
        );
    }
    // Local work is kept and stays pending.
    let loaded = a.load().unwrap().unwrap();
    assert_eq!(loaded.pending.len(), 2);

    // The explicit initializer publishes the manifest alone (case 113).
    a.initialize_dataset().unwrap();
    {
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        let tip = borrowchecker_storage_git::repo::read_ref(
            &repo,
            borrowchecker_storage_git::repo::MAIN_REF,
        )
        .unwrap()
        .unwrap();
        let snapshot = borrowchecker_storage_git::repo::read_snapshot(&repo, &tip).unwrap();
        assert!(snapshot.manifest.is_some());
        assert!(
            snapshot.events.is_empty(),
            "local-only events are not copied by initialization"
        );
    }

    // Ordinary sync now converges on top of the initialized remote.
    let report = a.sync().unwrap();
    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert!(report.pushed);
    assert!(a.load().unwrap().unwrap().pending.is_empty());
    cleanup(&dir);
}

#[test]
fn reopen_offline_with_unresolved_push_journal() {
    // B6 / protocol section 5 step 5 / case 48: reopening an established
    // bound cache works offline with an unresolved push journal; load and
    // append still work, sync does not; the journal is left for recovery.
    let dir = temp_dir("offline-reopen");
    let remote = init_remote(&dir);
    let repo_dir = dir.join("a");
    let a = bound_adapter(&repo_dir, &remote);
    a.initialize_dataset().unwrap();
    let creator = Uuid::new_v4();
    let ca = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    a.commit(&ca).unwrap();
    a.sync().unwrap();
    assert!(a.load().unwrap().unwrap().pending.is_empty());

    // Simulate a lost push reply: a push journal whose pushed tip is the
    // current remote main, and no accepted tip.
    let bound_url = journal::bound_url(&repo_dir).unwrap().unwrap();
    let main_tip = {
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        borrowchecker_storage_git::repo::read_ref(&repo, borrowchecker_storage_git::repo::MAIN_REF)
            .unwrap()
            .unwrap()
    };
    journal::write_push_journal(
        &repo_dir,
        &journal::PushJournal {
            url: bound_url,
            expected: None,
            pushed: main_tip,
        },
    )
    .unwrap();
    let accepted = borrowchecker_storage_git::repo::read_ref(
        &borrowchecker_storage_git::repo::open_or_init(&repo_dir).unwrap(),
        borrowchecker_storage_git::repo::REMOTE_REF,
    )
    .unwrap()
    .unwrap();
    borrowchecker_storage_git::repo::conditional_ref(
        &repo_dir,
        borrowchecker_storage_git::repo::REMOTE_REF,
        None,
        Some(accepted),
    )
    .unwrap();
    drop(a);

    // The remote becomes unreachable.
    let hidden = dir.join("remote-hidden");
    std::fs::rename(&remote, &hidden).unwrap();

    // Reopening offline succeeds (B6) — no eager reconciliation at open.
    let a2 = bound_adapter(&repo_dir, &remote);
    // Load still works; the journal is left for recovery.
    let loaded = a2.load().unwrap().unwrap();
    assert_eq!(loaded.version, 2);
    assert!(
        journal::read_push_journal(&repo_dir).unwrap().is_some(),
        "the unresolved journal is retained offline"
    );
    // Append still works offline (case 48).
    let cb = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 2);
    assert_eq!(a2.commit(&cb).unwrap(), 3);
    // Sync does not.
    assert!(a2.sync().is_err());

    // Connectivity returns: the next sync reconciles and converges.
    std::fs::rename(&hidden, &remote).unwrap();
    let report = a2.sync().unwrap();
    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert!(a2.load().unwrap().unwrap().pending.is_empty());
    assert!(journal::read_push_journal(&repo_dir).unwrap().is_none());
    cleanup(&dir);
}

#[test]
fn unresolved_initialize_journal_blocks_group_writes() {
    // M8: an unknown initialization reply retains the initialize journal and
    // blocks Group writes until reconciled; session-only saves still work.
    let dir = temp_dir("init-journal-block");
    let remote = init_remote(&dir);
    let repo_dir = dir.join("a");
    let a = bound_adapter(&repo_dir, &remote);
    a.initialize_dataset().unwrap();
    let manifest = a.load().unwrap().unwrap().manifest.unwrap();
    let main_tip = {
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        borrowchecker_storage_git::repo::read_ref(&repo, borrowchecker_storage_git::repo::MAIN_REF)
            .unwrap()
            .unwrap()
    };
    let creator = Uuid::new_v4();
    let ca = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    a.commit(&ca).unwrap();

    // The remote becomes unreachable and an initialize journal is left behind
    // (an initialization attempt whose reply was lost).
    let hidden = dir.join("remote-hidden");
    std::fs::rename(&remote, &hidden).unwrap();
    let bound_url = journal::bound_url(&repo_dir).unwrap().unwrap();
    journal::write_initialize_journal(
        &repo_dir,
        &journal::InitializeJournal {
            url: bound_url,
            expected: None,
            proposed: main_tip,
            dataset_id: manifest.dataset_id,
        },
    )
    .unwrap();

    // Group writes are blocked while the journal is unresolved.
    let cb = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 2);
    assert!(matches!(
        a.commit(&cb).unwrap_err(),
        StorageError::Uncertain
    ));
    assert_eq!(a.current_version().unwrap(), 2);
    // Session-only saves are not Group writes and still succeed.
    let session_only = testing::change_with_session(
        Uuid::new_v4(),
        2,
        vec![],
        serde_json::json!({ "screen": "Home" }),
    );
    assert_eq!(a.commit(&session_only).unwrap(), 3);

    // Once the remote is reachable again, recovery reconciles the journal
    // (the proposed tip is the remote main) and Group writes resume.
    std::fs::rename(&hidden, &remote).unwrap();
    let cc = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 3);
    assert_eq!(a.commit(&cc).unwrap(), 4);
    assert!(
        journal::read_initialize_journal(&repo_dir)
            .unwrap()
            .is_none()
    );
    cleanup(&dir);
}

#[test]
fn restore_rejects_bound_target() {
    // M7 / case 150: restore refuses a target with a persisted binding, even
    // when no tip exists yet.
    let dir = temp_dir("restore-bound");
    let source_dir = dir.join("source");
    let source = local_adapter(&source_dir);
    let creator = Uuid::new_v4();
    let c = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 0);
    source.commit(&c).unwrap();
    let backup = source.backup_dataset().unwrap();

    let remote = init_remote(&dir);
    let target_dir = dir.join("target");
    let target = bound_adapter(&target_dir, &remote);
    assert!(matches!(
        target.restore_dataset(&backup, 0).unwrap_err(),
        StorageError::InvalidData(_)
    ));
    assert_eq!(target.current_version().unwrap(), 0);
    assert!(target.read_history(HistoryScope::All).unwrap().is_empty());

    // Control: a pristine unbound target accepts the same backup.
    let fresh = local_adapter(&dir.join("fresh"));
    assert_eq!(fresh.restore_dataset(&backup, 0).unwrap(), 1);
    cleanup(&dir);
}

/// Writes a raw log tip directly into the repository, bypassing the
/// adapter's commit validation: every envelope is raw-valid (it decodes and
/// matches its path), but the set may be structurally invalid (mixed change
/// metadata, a Group without its creation). Used to prove the publication
/// gates reject such logs (protocol section 7 step 1, case 135).
fn write_raw_log(repo_dir: &std::path::Path, entries: &[borrowchecker_storage::HistoryEntry]) {
    use borrowchecker_storage::{DatasetManifest, Envelope};
    use borrowchecker_storage_git::repo;
    let repo = repo::open_or_init(repo_dir).unwrap();
    let manifest = DatasetManifest::new();
    let manifest_blob = repo::write_blob(&repo, &repo::manifest_bytes(&manifest).unwrap()).unwrap();
    let mut tree_entries = vec![(
        repo::MANIFEST_FILE.as_bytes().to_vec(),
        puregit::object::FileMode::Regular,
        manifest_blob,
    )];
    for entry in entries {
        let envelope = Envelope::from_entry(entry).expect("raw-valid envelope");
        let blob = repo::write_blob(&repo, envelope.canonical_bytes()).unwrap();
        tree_entries.push((
            repo::event_path(&envelope),
            puregit::object::FileMode::Regular,
            blob,
        ));
    }
    let tree = repo::build_tree(&repo, tree_entries).unwrap();
    let signature = repo::metadata_signature(repo::now_seconds());
    let commit = repo::write_commit(&repo, tree, vec![], &signature, b"raw log\n").unwrap();
    repo::conditional_ref(repo_dir, repo::LOG_REF, Some(commit), None).unwrap();
}

/// A raw-valid but structurally invalid log: one change whose two events
/// mix `by` actors (the Group itself has exactly one creation, so only the
/// change-consistency phase can fire).
fn mixed_actor_entries() -> Vec<borrowchecker_storage::HistoryEntry> {
    let change_id = Uuid::new_v4();
    let group_id = Uuid::new_v4();
    let mut created = testing::group_created(change_id, group_id, Uuid::new_v4());
    created.by = testing::ACTOR.to_string();
    let mut added = testing::member_added(change_id, group_id, Uuid::new_v4(), Uuid::new_v4());
    added.by = Uuid::new_v4().to_string();
    added.at = created.at.clone();
    vec![created, added]
}

/// A raw-valid but structurally invalid log: an event for a Group that has
/// no `group.created` anywhere in the log.
fn creationless_entries() -> Vec<borrowchecker_storage::HistoryEntry> {
    vec![testing::entry(
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        "member.renamed",
    )]
}

#[test]
fn initialize_dataset_rejects_structurally_invalid_local_log_before_publication() {
    // Case 135 / protocol section 7 step 1: a raw-valid but structurally
    // invalid local log is InvalidData before any manifest publication.
    for (tag, entries) in [
        ("mixed-by", mixed_actor_entries()),
        ("no-creation", creationless_entries()),
    ] {
        let dir = temp_dir(tag);
        let remote = init_remote(&dir);
        let repo_dir = dir.join("a");
        write_raw_log(&repo_dir, &entries);
        let a = bound_adapter(&repo_dir, &remote);

        // The log is raw-valid: it loads (every envelope decoded).
        let loaded = a.load().unwrap().expect("raw-valid log loads");
        assert_eq!(loaded.pending.len(), entries.len());

        // The explicit initializer refuses it before publishing anything.
        assert!(
            matches!(
                a.initialize_dataset().unwrap_err(),
                StorageError::InvalidData(_)
            ),
            "{tag}: expected InvalidData"
        );
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        assert!(
            borrowchecker_storage_git::repo::read_ref(
                &repo,
                borrowchecker_storage_git::repo::MAIN_REF
            )
            .unwrap()
            .is_none(),
            "{tag}: nothing may be published"
        );
        cleanup(&dir);
    }
}

#[test]
fn sync_empty_remote_rejects_structurally_invalid_local_log() {
    // Case 135: on an authoritatively empty remote the sync path validates
    // the local snapshot before the NoPublication/RemoteUninitialized
    // returns, so a structurally invalid local log is InvalidData, not
    // RemoteUninitialized — and nothing is published.
    for (tag, entries) in [
        ("mixed-by", mixed_actor_entries()),
        ("no-creation", creationless_entries()),
    ] {
        let dir = temp_dir(tag);
        let remote = init_remote(&dir);
        let repo_dir = dir.join("a");
        write_raw_log(&repo_dir, &entries);
        let a = bound_adapter(&repo_dir, &remote);

        let report = a.sync().unwrap();
        assert!(
            matches!(report.failure, Some(StorageError::InvalidData(_))),
            "{tag}: expected InvalidData, got {:?}",
            report.failure
        );
        assert!(!report.pushed);
        let repo = borrowchecker_storage_git::repo::open_or_init(&remote).unwrap();
        assert!(
            borrowchecker_storage_git::repo::read_ref(
                &repo,
                borrowchecker_storage_git::repo::MAIN_REF
            )
            .unwrap()
            .is_none(),
            "{tag}: ordinary sync must not create main"
        );
        cleanup(&dir);
    }
}

/// A reducer that reports open conflicts structurally: a record (payload `record`
/// field) with more than one causal head (event id not referenced by any other
/// event's `previous`). Stands in for the domain reducer, which derives expense
/// disputes the same way during replay.
fn conflict_counting_reducer() -> borrowchecker_storage::Reducer {
    use std::collections::{BTreeMap, BTreeSet};
    std::sync::Arc::new(|_state, events: &[borrowchecker_storage::Envelope]| {
        let mut referenced: BTreeSet<Uuid> = BTreeSet::new();
        let mut by_record: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
        for event in events {
            let header = event.header();
            referenced.extend(header.previous.iter().copied());
            if let Some(record) = event.payload().get("record").and_then(|v| v.as_str())
                && let Ok(record) = record.parse::<Uuid>()
            {
                by_record.entry(record).or_default().push(header.id);
            }
        }
        let open_conflicts = by_record
            .values()
            .filter(|ids| ids.iter().filter(|id| !referenced.contains(id)).count() > 1)
            .count();
        Ok(borrowchecker_storage::Fold {
            state: serde_json::json!({ "events": events.len() }),
            open_conflicts,
        })
    })
}

fn record_entry(
    id: Uuid,
    change_id: Uuid,
    group_id: Uuid,
    record: Uuid,
    previous: Vec<Uuid>,
    note: &str,
) -> borrowchecker_storage::HistoryEntry {
    let mut e = testing::entry(id, change_id, group_id, "expense.updated");
    e.payload = serde_json::json!({ "record": record.to_string(), "note": note });
    e.previous = previous;
    e
}

#[test]
fn sync_gates_push_on_open_conflicts_until_resolved() {
    let dir = temp_dir("conflict-gate");
    let remote = init_remote(&dir);
    let a = open(
        bound_config(&dir.join("a"), &remote),
        conflict_counting_reducer(),
    )
    .unwrap();
    let b = open(
        bound_config(&dir.join("b"), &remote),
        conflict_counting_reducer(),
    )
    .unwrap();

    a.initialize_dataset().unwrap();
    let report = b.sync().unwrap();
    assert!(report.failure.is_none(), "{:?}", report.failure);

    // A creates a shared group and pushes it; B adopts it.
    let group = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let ga = testing::create_group_change(Uuid::new_v4(), group, creator, 1);
    a.commit(&ga).unwrap();
    let ra = a.sync().unwrap();
    assert!(ra.pushed && ra.conflicts == 0, "{:?}", ra.failure);
    let rb = b.sync().unwrap();
    assert!(
        rb.failure.is_none() && rb.integrated > 0,
        "{:?}",
        rb.failure
    );

    // Both devices edit the same record offline: two causal heads.
    let record = Uuid::new_v4();
    let e1 = record_entry(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group,
        record,
        vec![],
        "from A",
    );
    let e2 = record_entry(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group,
        record,
        vec![],
        "from B",
    );
    a.commit(&testing::change(
        Uuid::new_v4(),
        a.current_version().unwrap(),
        vec![e1.clone()],
    ))
    .unwrap();
    b.commit(&testing::change(
        Uuid::new_v4(),
        b.current_version().unwrap(),
        vec![e2.clone()],
    ))
    .unwrap();

    // A syncs first: its version pushes cleanly.
    let ra = a.sync().unwrap();
    assert!(ra.pushed && ra.conflicts == 0, "{:?}", ra.failure);

    // B syncs: A's version is integrated, leaving two heads. The push is gated —
    // B's conflicting branch is retained locally but never published.
    let rb = b.sync().unwrap();
    assert!(rb.failure.is_none(), "{:?}", rb.failure);
    assert_eq!(rb.integrated, 1);
    assert!(!rb.pushed, "push must be gated while a conflict is open");
    assert_eq!(rb.conflicts, 1);
    assert!(
        !rb.pending.is_empty(),
        "B's conflicting change stays pending"
    );

    // The remote never received B's branch: a fresh device sees only A's.
    let c = open(
        bound_config(&dir.join("c"), &remote),
        conflict_counting_reducer(),
    )
    .unwrap();
    let rc = c.sync().unwrap();
    assert!(rc.failure.is_none(), "{:?}", rc.failure);
    let ids: std::collections::BTreeSet<Uuid> = c
        .read_history(HistoryScope::All)
        .unwrap()
        .iter()
        .map(|e| e.id())
        .collect();
    assert!(ids.contains(&e1.id) && !ids.contains(&e2.id));

    // B resolves: a new head linking both reviewed versions.
    let resolution = record_entry(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group,
        record,
        vec![e1.id, e2.id],
        "resolved",
    );
    b.commit(&testing::change(
        Uuid::new_v4(),
        b.current_version().unwrap(),
        vec![resolution],
    ))
    .unwrap();

    // The next sync re-checks after a fresh fetch: no open conflicts left, so
    // the resolution and B's branch are pushed.
    let rb = b.sync().unwrap();
    assert!(rb.failure.is_none(), "{:?}", rb.failure);
    assert!(rb.pushed, "after resolution the push goes through");
    assert_eq!(rb.conflicts, 0);

    // A converges onto the resolved state.
    let ra = a.sync().unwrap();
    assert!(ra.failure.is_none(), "{:?}", ra.failure);
    assert_eq!(canonical_set(&a), canonical_set(&b));
    cleanup(&dir);
}
