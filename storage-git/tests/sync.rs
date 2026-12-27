//! Two git adapters syncing through a shared bare "remote" repo on disk
//! (loopback LocalTransport, same code path as ssh/https remotes).

use borrowchecker_storage::testing;
use borrowchecker_storage::{HistoryScope, PullResult, PushResult, Storage, StorageError};
use borrowchecker_storage_git::{open, GitConfig, GitStorage};
use uuid::Uuid;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("borrowchecker-git-sync-{tag}-{}", Uuid::new_v4()))
}

fn config(repo_dir: std::path::PathBuf, remote: &std::path::Path) -> GitConfig {
    GitConfig {
        repo_dir,
        remote_url: Some(remote.to_string_lossy().to_string()),
        branch: "main".to_string(),
        author_name: "Test".to_string(),
        author_email: "test@localhost".to_string(),
        credentials: Default::default(),
    }
}

/// A bare remote plus two device clones pointing at it.
fn setup(tag: &str) -> (std::path::PathBuf, GitStorage, GitStorage) {
    let dir = temp_dir(tag);
    let remote_dir = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote_dir).unwrap();
    let d1 = open(config(dir.join("d1"), &remote_dir), testing::dummy_reducer()).unwrap();
    let d2 = open(config(dir.join("d2"), &remote_dir), testing::dummy_reducer()).unwrap();
    (dir, d1, d2)
}

#[test]
fn offline_changes_on_both_sides_merge_cleanly_and_converge() {
    let (dir, d1, d2) = setup("merge");

    // Both devices commit offline at version 0.
    let a = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.created", None)]);
    let b = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.updated", None)]);
    assert_eq!(d1.commit(&a).unwrap(), 1);
    assert_eq!(d2.commit(&b).unwrap(), 1);

    // Pending reflects unpushed local changes.
    assert_eq!(d1.load().unwrap().unwrap().pending, vec![a.change_id]);
    assert_eq!(d2.load().unwrap().unwrap().pending, vec![b.change_id]);

    // D1 pushes, D2 pulls (union merge), D2 pushes, D1 pulls (fast-forward).
    assert_eq!(d1.push().unwrap(), PushResult { pushed: true });
    assert_eq!(d2.pull().unwrap(), PullResult { remote_changed: true });
    assert_eq!(d2.load().unwrap().unwrap().version, 2);
    assert_eq!(d2.push().unwrap(), PushResult { pushed: true });
    assert_eq!(d1.pull().unwrap(), PullResult { remote_changed: true });

    // Both devices converge: same version, same history, no pending.
    let l1 = d1.load().unwrap().unwrap();
    let l2 = d2.load().unwrap().unwrap();
    assert_eq!(l1.version, 2);
    assert_eq!(l2.version, 2);
    assert_eq!(l1.state, l2.state);
    assert!(l1.pending.is_empty());
    assert!(l2.pending.is_empty());
    let h1 = d1.read_history(HistoryScope::All).unwrap();
    let h2 = d2.read_history(HistoryScope::All).unwrap();
    assert_eq!(h1.len(), 2);
    assert_eq!(h1, h2);

    // Idempotent retry after sync: no version bump.
    assert_eq!(d1.commit(&a).unwrap(), 2);
    assert_eq!(d2.commit(&b).unwrap(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn push_is_rejected_non_fast_forward_until_pull() {
    let (dir, d1, d2) = setup("reject");
    let a = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.created", None)]);
    let b = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "settlement.recorded", None)]);
    d1.commit(&a).unwrap();
    d2.commit(&b).unwrap();
    d1.push().unwrap();

    // D2 has not pulled: its push must be rejected, not silently lost.
    assert!(matches!(d2.push().unwrap_err(), StorageError::PushRejected));
    // After pull + push it succeeds and both converge.
    assert!(d2.pull().unwrap().remote_changed);
    assert!(d2.push().unwrap().pushed);
    assert!(d1.pull().unwrap().remote_changed);
    assert_eq!(d1.load().unwrap().unwrap().version, 2);
    assert_eq!(d2.load().unwrap().unwrap().version, 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn repeated_sync_is_a_noop() {
    let (dir, d1, d2) = setup("noop");
    let a = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "ledger.created", None)]);
    d1.commit(&a).unwrap();
    d1.push().unwrap();
    d2.pull().unwrap();
    // Second sync on both sides changes nothing.
    assert!(!d2.pull().unwrap().remote_changed);
    assert!(!d2.push().unwrap().pushed);
    assert!(!d1.pull().unwrap().remote_changed);
    assert!(!d1.push().unwrap().pushed);
    assert_eq!(d1.load().unwrap().unwrap().version, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_expense_versions_both_survive_sync() {
    // Spec acceptance: Ana edits CHF 12 to 15, Bo to 18 offline; after sync in
    // either order both devices show both versions.
    let (dir, d1, d2) = setup("conflict");
    let expense_id = Uuid::new_v4();
    // The record ID lives in the payload, which is what Record scope matches on.
    let ana = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.updated", Some(expense_id))]);
    let bo = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.updated", Some(expense_id))]);
    d1.commit(&ana).unwrap();
    d2.commit(&bo).unwrap();
    d1.push().unwrap();
    d2.pull().unwrap();
    d2.push().unwrap();
    d1.pull().unwrap();

    // Both versions present on both devices, scoped to the record.
    for d in [&d1, &d2] {
        let scoped = d.read_history(HistoryScope::Record(expense_id)).unwrap();
        assert_eq!(scoped.len(), 2, "both disputed versions survive sync");
        assert_eq!(d.load().unwrap().unwrap().version, 2);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pending_after_union_merge_pull_counts_only_locally_introduced_changes() {
    // After a union-merge pull, change files absorbed from the remote parent
    // are already synced and must not be reported as pending.
    let (dir, d1, d2) = setup("pending-merge");
    let a = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.created", None)]);
    let b = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.created", None)]);
    d1.commit(&a).unwrap();
    d2.commit(&b).unwrap();
    d1.push().unwrap();
    d2.pull().unwrap(); // union merge: HEAD = merge(b, a), tracking = a

    assert_eq!(d2.load().unwrap().unwrap().pending, vec![b.change_id]);

    // After pushing the merge, nothing is pending.
    assert!(d2.push().unwrap().pushed);
    assert!(d2.load().unwrap().unwrap().pending.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_with_primed_remote_adopts_remote_state_without_manual_pull() {
    let dir = temp_dir("open-primed");
    let remote_dir = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote_dir).unwrap();

    // First device primes the remote.
    let d1 = open(config(dir.join("d1"), &remote_dir), testing::dummy_reducer()).unwrap();
    let a = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.created", None)]);
    assert_eq!(d1.commit(&a).unwrap(), 1);
    assert!(d1.push().unwrap().pushed);

    // Second device joins: open must pull the primed remote by itself.
    let d2 = open(config(dir.join("d2"), &remote_dir), testing::dummy_reducer()).unwrap();
    let loaded = d2.load().unwrap().unwrap();
    assert_eq!(loaded.version, 1);
    assert!(loaded.pending.is_empty());
    assert!(matches!(
        d2.lookup_change(&a).unwrap(),
        Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_import_switches_between_git_and_git() {
    let (dir, d1, _d2) = setup("switch");
    let a = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.created", None)]);
    d1.commit(&a).unwrap();
    d1.push().unwrap();

    let exported = d1.export().unwrap();
    let fresh_dir = dir.join("fresh");
    let fresh = open(config(fresh_dir.clone(), &dir.join("remote.git")), testing::dummy_reducer()).unwrap();
    fresh.import(exported).unwrap();
    let loaded = fresh.load().unwrap().unwrap();
    assert_eq!(loaded.version, 1);
    assert_eq!(loaded.state, serde_json::json!({ "events": 1 }));
    assert_eq!(fresh.read_history(HistoryScope::All).unwrap().len(), 1);
    assert_eq!(
        fresh.lookup_change(&a).unwrap(),
        Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
