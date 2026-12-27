//! The git adapter must satisfy the shared storage contract unchanged.

use borrowchecker_storage::testing;
use borrowchecker_storage::Storage;
use borrowchecker_storage_git::{open, GitConfig};
use uuid::Uuid;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("borrowchecker-storage-git-{tag}-{}", Uuid::new_v4()))
}

fn git_adapter(dir: &std::path::Path) -> borrowchecker_storage_git::GitStorage {
    open(
        GitConfig {
            repo_dir: dir.to_path_buf(),
            remote_url: None,
            branch: "main".to_string(),
            author_name: "Test".to_string(),
            author_email: "test@localhost".to_string(),
            credentials: Default::default(),
        },
        testing::dummy_reducer(),
    )
    .unwrap()
}

#[test]
fn git_adapter_satisfies_contract() {
    let dir = temp_dir("contract");
    testing::exercise_contract(&git_adapter(&dir.join("a")));
    testing::exercise_lookup_contract(&git_adapter(&dir.join("b")));
    testing::exercise_export_import(
        || git_adapter(&dir.join("c")),
        || git_adapter(&dir.join("d")),
    );
    testing::exercise_session_contract(
        || git_adapter(&dir.join("e")),
        || git_adapter(&dir.join("f")),
    );

    // Without a remote, every committed change is pending.
    let s = git_adapter(&dir.join("g"));
    let c = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.created", None)]);
    s.commit(&c).unwrap();
    assert_eq!(s.load().unwrap().unwrap().pending, vec![c.change_id]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn git_lookup_contract_survives_reopen() {
    let dir = temp_dir("lookup");
    let repo = dir.join("repo");
    let storage = git_adapter(&repo);
    let (original, session_only) = testing::exercise_lookup_contract(&storage);

    let reopened = git_adapter(&repo);
    assert_eq!(reopened.current_version().unwrap(), 2);
    assert_eq!(
        reopened.lookup_change(&original).unwrap(),
        Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
    );
    assert_eq!(
        reopened.lookup_change(&session_only).unwrap(),
        Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
    );
    assert_eq!(reopened.commit(&original).unwrap(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn version_mismatch_and_duplicate_are_typed() {
    use borrowchecker_storage::StorageError;
    let dir = temp_dir("errors");
    let storage = git_adapter(&dir.join("repo"));
    let a = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.created", None)]);
    storage.commit(&a).unwrap();
    // stale version
    let b = testing::change(Uuid::new_v4(), 5, vec![]);
    assert!(matches!(
        storage.commit(&b).unwrap_err(),
        StorageError::VersionMismatch { expected: 5, actual: 1 }
    ));
    // same id, different content
    let a2 = testing::change(a.change_id, 1, vec![]);
    assert!(matches!(
        storage.commit(&a2).unwrap_err(),
        StorageError::DuplicateChange { differing_content: true, .. }
    ));
    let _ = std::fs::remove_dir_all(&dir);
}
