//! The JSON-file adapter must satisfy the shared storage contract unchanged.

use borrowchecker_storage::testing;
use borrowchecker_storage::{Storage, StorageError};
use borrowchecker_storage_json::JsonFile;
use uuid::Uuid;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("borrowchecker-storage-json-{tag}-{}", Uuid::new_v4()))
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
    testing::exercise_session_contract(
        || JsonFile::open(dir.join("session-a.json"), testing::dummy_reducer()),
        || JsonFile::open(dir.join("session-b.json"), testing::dummy_reducer()),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn json_file_export_import_roundtrip() {
    let dir = temp_dir("export");
    let export_path = dir.join("export.json");
    let import_path = dir.join("import.json");
    testing::exercise_export_import(
        || JsonFile::open(&export_path, testing::dummy_reducer()),
        || JsonFile::open(&import_path, testing::dummy_reducer()),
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

    let error = JsonFile::open(&path, testing::dummy_reducer())
        .import(serde_json::json!({ "nope": true }))
        .unwrap_err();
    assert!(matches!(error, StorageError::Corrupt(_)));

    let _ = std::fs::remove_dir_all(&dir);
}
