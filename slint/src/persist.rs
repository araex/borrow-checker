//! Glue between the Crux core and the `borrowchecker-storage` backend.
//!
//! The MVP backend is a [`JsonFile`] in `$XDG_RUNTIME_DIR/borrowchecker/state.json`
//! (falls back to the system temp dir when `XDG_RUNTIME_DIR` is unset).
//! The core stays storage-agnostic: it hands the shell a [`PersistOperation`]
//! and this module translates it into a storage [`Change`].

use std::path::PathBuf;

use borrowchecker_core::Model;
use borrowchecker_core::domain::EventEnvelope;
use borrowchecker_storage::{
    Change, HistoryEntry, JsonFile, Storage, StorageError, VersionedState,
};
use uuid::Uuid;

/// The JSON-file backend used by the app.
pub fn storage() -> JsonFile {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    JsonFile::new(base.join("borrowchecker").join("state.json"))
}

/// Load the persisted model, if a valid state file exists.
pub fn load(storage: &JsonFile) -> Option<Model> {
    let VersionedState { state, .. } = storage.load().ok()??;
    serde_json::from_value(state).ok()
}

/// Commit state + new history entries through the storage backend.
pub fn commit(
    storage: &JsonFile,
    change_id: Uuid,
    expected_version: u64,
    model: &Model,
    events: &[EventEnvelope],
) -> Result<u64, StorageError> {
    let entries: Result<Vec<HistoryEntry>, StorageError> = events
        .iter()
        .map(|e| {
            Ok(HistoryEntry {
                id: e.id,
                event_type: e.event_type.clone(),
                at: e.at.to_rfc3339(),
                by: e.by,
                previous: e.previous.clone(),
                payload: serde_json::to_value(&e.payload)
                    .map_err(|err| StorageError::Corrupt(err.to_string()))?,
            })
        })
        .collect();
    let change = Change {
        change_id,
        expected_version,
        state: serde_json::to_value(model).map_err(|err| StorageError::Corrupt(err.to_string()))?,
        events: entries?,
    };
    storage.commit(&change)
}

#[cfg(test)]
mod tests {
    use super::*;
    use borrowchecker_core::{BorrowChecker, Event};
    use crux_core::Core;

    #[test]
    fn model_survives_a_storage_roundtrip() {
        let dir = std::env::temp_dir().join(format!("borrowchecker-shell-test-{}", Uuid::new_v4()));
        let storage = JsonFile::new(dir.join("state.json"));

        let core = Core::<BorrowChecker>::new();
        // Run both persist effects through the storage adapter, in order.
        for name in ["Ana", "Bo"] {
            let effects = core.process_event(Event::AddEntity {
                display_name: name.to_string(),
            });
            for effect in effects {
                if let borrowchecker_core::Effect::Persist(op) = effect {
                    let op = op.operation;
                    commit(
                        &storage,
                        op.change_id,
                        op.expected_version,
                        &op.model,
                        &op.events,
                    )
                    .unwrap();
                }
            }
        }

        let loaded = load(&storage).expect("state should load");
        assert_eq!(loaded.entities.len(), 2);
        assert_eq!(loaded.history.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
