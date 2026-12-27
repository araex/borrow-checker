//! Byte-exactness at the memory/JSON boundary and across adapters: the JSON
//! file persists each envelope as one JSON string of its exact canonical
//! bytes, and the in-memory and JSON-file adapters agree byte-for-byte.

use borrowchecker_storage::testing;
use borrowchecker_storage::{Envelope, HistoryScope, Memory, Storage, StorageError};
use borrowchecker_storage_json::JsonFile;
use uuid::Uuid;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "borrowchecker-storage-json-bytes-{tag}-{}",
        Uuid::new_v4()
    ))
}

/// Sorted canonical bytes of the adapter's full history.
fn history_bytes(storage: &dyn Storage) -> Vec<Vec<u8>> {
    let mut bytes: Vec<Vec<u8>> = storage
        .read_history(HistoryScope::All)
        .unwrap()
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect();
    bytes.sort();
    bytes
}

/// Sorted content ids of the adapter's full history.
fn history_ids(storage: &dyn Storage) -> Vec<String> {
    let mut ids: Vec<String> = storage
        .read_history(HistoryScope::All)
        .unwrap()
        .iter()
        .map(|e| e.content_id().to_string())
        .collect();
    ids.sort();
    ids
}

/// Sorted canonical bytes of one Group's history.
fn group_bytes(storage: &dyn Storage, group_id: Uuid) -> Vec<Vec<u8>> {
    let mut bytes: Vec<Vec<u8>> = storage
        .read_history(HistoryScope::Group(group_id))
        .unwrap()
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect();
    bytes.sort();
    bytes
}

#[test]
fn json_file_persists_each_envelope_as_one_canonical_string() {
    let dir = temp_dir("format");
    let path = dir.join("state.json");
    let storage = JsonFile::open(&path, testing::dummy_reducer());
    let group_id = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let change = testing::create_group_change(Uuid::new_v4(), group_id, creator, 0);
    let event_count = change.events.len();
    storage.commit(&change).unwrap();

    // The file holds one JSON string per envelope, each carrying the exact
    // canonical bytes with the final LF.
    let raw = std::fs::read(&path).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    let history = value["history"].as_array().expect("history array");
    assert_eq!(history.len(), event_count);
    let mut file_bytes: Vec<Vec<u8>> = Vec::new();
    for item in history {
        let text = item.as_str().expect("one JSON string per envelope");
        assert!(text.ends_with('\n'), "canonical string keeps the final LF");
        let envelope =
            Envelope::from_canonical_bytes(text.as_bytes()).expect("valid canonical envelope");
        file_bytes.push(envelope.canonical_bytes().to_vec());
    }
    file_bytes.sort();

    // The persisted strings are exactly the bytes the adapter reads back.
    assert_eq!(file_bytes, history_bytes(&storage));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn memory_and_json_adapters_agree_byte_for_byte() {
    let dir = temp_dir("cross");
    let memory = Memory::new(testing::dummy_reducer());
    let json = JsonFile::open(dir.join("state.json"), testing::dummy_reducer());

    let group_a = Uuid::new_v4();
    let group_b = Uuid::new_v4();
    let creator = Uuid::new_v4();
    let first = testing::create_group_change(Uuid::new_v4(), group_a, creator, 0);
    let second = testing::create_group_change(Uuid::new_v4(), group_b, creator, 1);
    for storage in [&memory as &dyn Storage, &json as &dyn Storage] {
        storage.commit(&first).unwrap();
        storage.commit(&second).unwrap();
    }
    assert_eq!(history_bytes(&memory), history_bytes(&json));
    assert_eq!(history_ids(&memory), history_ids(&json));

    // Group export from Memory imports into JsonFile with exact bytes.
    let export = memory.export_group(group_a).unwrap();
    let fresh_json = JsonFile::open(dir.join("imported.json"), testing::dummy_reducer());
    fresh_json.import_group(&export, 0).unwrap();
    assert_eq!(history_bytes(&fresh_json), group_bytes(&memory, group_a));

    // And the reverse direction: JsonFile export imports into Memory.
    let export = json.export_group(group_b).unwrap();
    let fresh_memory = Memory::new(testing::dummy_reducer());
    fresh_memory.import_group(&export, 0).unwrap();
    assert_eq!(history_bytes(&fresh_memory), group_bytes(&json, group_b));

    // Dataset backup crosses adapters too, manifest identity included.
    let backup = json.backup_dataset().unwrap();
    let restored = Memory::new(testing::dummy_reducer());
    restored.restore_dataset(&backup, 0).unwrap();
    assert_eq!(history_bytes(&restored), history_bytes(&json));
    assert_eq!(history_ids(&restored), history_ids(&json));
    assert_eq!(
        restored
            .load()
            .unwrap()
            .unwrap()
            .manifest
            .unwrap()
            .dataset_id,
        json.load().unwrap().unwrap().manifest.unwrap().dataset_id
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn json_bytes_survive_restart_at_the_file_boundary() {
    let dir = temp_dir("restart");
    let path = dir.join("state.json");
    let storage = JsonFile::open(&path, testing::dummy_reducer());
    let group_id = Uuid::new_v4();
    let creator = Uuid::new_v4();
    storage
        .commit(&testing::create_group_change(
            Uuid::new_v4(),
            group_id,
            creator,
            0,
        ))
        .unwrap();
    let bytes_before = history_bytes(&storage);
    let ids_before = history_ids(&storage);

    // Reopening the file reproduces the exact bytes and content ids.
    let restarted = JsonFile::open(&path, testing::dummy_reducer());
    assert_eq!(history_bytes(&restarted), bytes_before);
    assert_eq!(history_ids(&restarted), ids_before);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_envelope_string_in_file_is_invalid_data_not_corrupt() {
    let dir = temp_dir("errors");
    let path = dir.join("state.json");
    let storage = JsonFile::open(&path, testing::dummy_reducer());
    storage
        .commit(&testing::create_group_change(
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            0,
        ))
        .unwrap();

    // A history string that fails canonical envelope validation surfaces as
    // InvalidData from load(), never remapped to Corrupt.
    let standalone = String::from_utf8(history_bytes(&storage)[0].clone()).unwrap();
    let raw = std::fs::read(&path).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    value["history"][0] = serde_json::json!("{\"a\":true}\n");
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    let error = JsonFile::open(&path, testing::dummy_reducer())
        .load()
        .unwrap_err();
    assert!(matches!(error, StorageError::InvalidData(_)), "{error}");

    // A non-canonical but valid-JSON event string is likewise InvalidData.
    let raw = std::fs::read(&path).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    value["history"][0] = serde_json::json!(standalone.replace(": ", ":"));
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    let error = JsonFile::open(&path, testing::dummy_reducer())
        .load()
        .unwrap_err();
    assert!(matches!(error, StorageError::InvalidData(_)), "{error}");

    // Broken JSON syntax is still Corrupt.
    std::fs::write(&path, b"{").unwrap();
    let error = JsonFile::open(&path, testing::dummy_reducer())
        .load()
        .unwrap_err();
    assert!(matches!(error, StorageError::Corrupt(_)), "{error}");

    let _ = std::fs::remove_dir_all(&dir);
}
