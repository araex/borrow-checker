//! The JSON-file adapter must satisfy the shared storage contract unchanged.

use borrowchecker_storage::testing;
use borrowchecker_storage::{Storage, StorageError};
use borrowchecker_storage_json::JsonFile;
use uuid::Uuid;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "borrowchecker-storage-json-{tag}-{}",
        Uuid::new_v4()
    ))
}

#[test]
fn json_file_adapter_satisfies_contract() {
    let dir = temp_dir("contract");
    testing::exercise_contract(&JsonFile::open(
        dir.join("contract.json"),
        testing::dummy_reducer(),
    ));
    testing::exercise_lookup_contract(&JsonFile::open(
        dir.join("lookup.json"),
        testing::dummy_reducer(),
    ));
    testing::exercise_multi_group_contract(&JsonFile::open(
        dir.join("multigroup.json"),
        testing::dummy_reducer(),
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn json_file_adapter_satisfies_identity_cases() {
    let dir = temp_dir("identity");
    // Each factory call gets its own fresh file: the suites may call a
    // factory more than once and expect a pristine adapter every time.
    let fresh = || {
        JsonFile::open(
            dir.join(format!("id-{}.json", Uuid::new_v4())),
            testing::dummy_reducer(),
        )
    };
    testing::exercise_append_identity_cases(&fresh());
    testing::exercise_import_identity_cases(fresh, fresh);
    testing::exercise_backup_empty_cases(fresh);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn json_file_session_contract() {
    let dir = temp_dir("session");
    testing::exercise_session_contract(
        || JsonFile::open(dir.join("session-a.json"), testing::dummy_reducer()),
        || JsonFile::open(dir.join("session-b.json"), testing::dummy_reducer()),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn json_file_group_transfer_contract() {
    let dir = temp_dir("group-transfer");
    testing::exercise_group_transfer_contract(
        || {
            JsonFile::open(
                dir.join(format!("gt-{}.json", Uuid::new_v4())),
                testing::dummy_reducer(),
            )
        },
        || {
            JsonFile::open(
                dir.join(format!("gt-{}.json", Uuid::new_v4())),
                testing::dummy_reducer(),
            )
        },
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn json_file_dataset_transfer_contract() {
    let dir = temp_dir("dataset-transfer");
    testing::exercise_dataset_transfer_contract(
        || {
            JsonFile::open(
                dir.join(format!("dt-{}.json", Uuid::new_v4())),
                testing::dummy_reducer(),
            )
        },
        || {
            JsonFile::open(
                dir.join(format!("dt-{}.json", Uuid::new_v4())),
                testing::dummy_reducer(),
            )
        },
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn json_lookup_contract_survives_restart() {
    let dir = temp_dir("lookup");
    let path = dir.join("state.json");
    let storage = JsonFile::open(&path, testing::dummy_reducer());
    let (original, session_only) = testing::exercise_lookup_contract(&storage);

    let restarted = JsonFile::open(&path, testing::dummy_reducer());
    assert_eq!(restarted.current_version().unwrap(), 2);
    assert_eq!(
        restarted.lookup_change(&original).unwrap(),
        Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
    );
    assert_eq!(
        restarted.lookup_change(&session_only).unwrap(),
        Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
    );
    assert_eq!(restarted.commit(&original).unwrap(), 2);
    assert_eq!(restarted.current_version().unwrap(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn identical_retry_returns_before_rewriting_the_file() {
    let dir = temp_dir("noop");
    let path = dir.join("state.json");
    let storage = JsonFile::open(&path, testing::dummy_reducer());
    let change = testing::change(Uuid::new_v4(), 0, vec![]);
    assert_eq!(storage.commit(&change).unwrap(), 1);

    // write_doc uses this path for its temporary file. If the identical
    // retry attempted a write, creating the temp file would fail here.
    let temporary = path.with_extension("tmp");
    std::fs::create_dir(&temporary).unwrap();
    assert_eq!(storage.commit(&change).unwrap(), 1);
    assert!(temporary.is_dir());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_and_future_documents_are_rejected() {
    let dir = temp_dir("schema");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.json");

    let future = serde_json::json!({
        "format_version": 99,
        "garbage": { "unknown_future_field": true }
    });
    std::fs::write(&path, serde_json::to_vec(&future).unwrap()).unwrap();
    let error = JsonFile::open(&path, testing::dummy_reducer())
        .load()
        .unwrap_err();
    assert!(matches!(
        error,
        StorageError::UnsupportedFormatVersion { found: 99 }
    ));

    std::fs::write(&path, b"{").unwrap();
    assert!(matches!(
        JsonFile::open(&path, testing::dummy_reducer())
            .load()
            .unwrap_err(),
        StorageError::Corrupt(_)
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transfer_survives_restart() {
    let dir = temp_dir("transfer-restart");
    let source_path = dir.join("source.json");
    let target_path = dir.join("target.json");

    let source = JsonFile::open(&source_path, testing::dummy_reducer());
    let group_id = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let ca = testing::create_group_change(Uuid::new_v4(), group_id, creator, 0);
    source.commit(&ca).unwrap();

    let export = source.export_group(group_id).unwrap();
    let backup = source.backup_dataset().unwrap();

    // Fresh target imports the group export.
    let target = JsonFile::open(&target_path, testing::dummy_reducer());
    target.import_group(&export, 0).unwrap();

    // Restart both and verify durability.
    let source_restarted = JsonFile::open(&source_path, testing::dummy_reducer());
    let target_restarted = JsonFile::open(&target_path, testing::dummy_reducer());
    assert_eq!(
        source_restarted
            .read_history(borrowchecker_storage::HistoryScope::All)
            .unwrap()
            .len(),
        target_restarted
            .read_history(borrowchecker_storage::HistoryScope::All)
            .unwrap()
            .len()
    );

    // Restore onto another pristine target from the backup.
    let restore_path = dir.join("restored.json");
    let restored = JsonFile::open(&restore_path, testing::dummy_reducer());
    restored.restore_dataset(&backup, 0).unwrap();
    let restored_restarted = JsonFile::open(&restore_path, testing::dummy_reducer());
    assert_eq!(restored_restarted.current_version().unwrap(), 1);
    assert!(
        restored_restarted
            .load()
            .unwrap()
            .unwrap()
            .manifest
            .is_some()
    );

    let _ = std::fs::remove_dir_all(&dir);
}
