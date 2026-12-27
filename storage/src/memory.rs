//! In-memory adapter: the dep-free test adapter. Implements the same
//! [`Storage`] contract as the real backends, without touching disk.

use std::sync::Mutex;

use crate::adapter_ops;
use crate::{
    Change, Document, HistoryEntry, HistoryScope, LookupOutcome, PullResult, PushResult, Reducer,
    Storage, StorageError, VersionedState,
};

/// A [`Storage`] backend keeping the event-sourced document in memory.
pub struct Memory {
    doc: Mutex<Option<Document>>,
    reducer: Reducer,
}

impl Memory {
    pub fn new(reducer: Reducer) -> Self {
        Memory {
            doc: Mutex::new(None),
            reducer,
        }
    }
}

impl Storage for Memory {
    fn load(&self) -> Result<Option<VersionedState>, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        if guard.is_none() {
            return Ok(None);
        }
        Ok(Some(VersionedState {
            version: guard.as_ref().expect("checked").version,
            state: adapter_ops::materialize(&guard, &self.reducer)?,
            pending: adapter_ops::no_pending(),
        }))
    }

    fn commit(&self, change: &Change) -> Result<u64, StorageError> {
        let mut guard = self.doc.lock().expect("memory storage lock");
        adapter_ops::apply_commit(&mut guard, change)
    }

    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        adapter_ops::lookup_change_from(&guard, change)
    }

    fn read_history(&self, scope: HistoryScope) -> Result<Vec<HistoryEntry>, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        Ok(adapter_ops::read_history_from(&guard, scope))
    }

    fn pull(&self) -> Result<PullResult, StorageError> {
        Ok(PullResult {
            remote_changed: false,
        })
    }

    fn push(&self) -> Result<PushResult, StorageError> {
        Ok(PushResult { pushed: false })
    }

    fn export(&self) -> Result<serde_json::Value, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        let doc = guard.clone().unwrap_or_else(Document::empty);
        serde_json::to_value(adapter_ops::exportable(&doc))
            .map_err(|e| StorageError::Corrupt(e.to_string()))
    }

    fn import(&self, data: serde_json::Value) -> Result<(), StorageError> {
        adapter_ops::validate_format_value(&data)?;
        let doc: Document =
            serde_json::from_value(data).map_err(|e| StorageError::Corrupt(e.to_string()))?;
        adapter_ops::validate_format(&doc)?;
        *self.doc.lock().expect("memory storage lock") = Some(doc);
        Ok(())
    }

    fn clear(&self) -> Result<(), StorageError> {
        *self.doc.lock().expect("memory storage lock") = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;
    use crate::STORAGE_FORMAT_VERSION;
    use uuid::Uuid;

    #[test]
    fn memory_adapter_satisfies_contract() {
        let memory = || Memory::new(testing::dummy_reducer());
        testing::exercise_contract(&memory());
        testing::exercise_lookup_contract(&memory());
        testing::exercise_export_import(memory, memory);
        testing::exercise_session_contract(memory, memory);
    }

    #[test]
    fn memory_adapter_has_no_pending() {
        let memory = Memory::new(testing::dummy_reducer());
        let c = testing::change(Uuid::new_v4(), 0, vec![]);
        memory.commit(&c).unwrap();
        assert!(memory.load().unwrap().unwrap().pending.is_empty());
    }

    #[test]
    fn format_version_defaults_and_future_versions_are_rejected() {
        let document = Document::empty();
        let mut json = serde_json::to_value(&document).unwrap();
        assert_eq!(json["format_version"], 2);
        json.as_object_mut().unwrap().remove("format_version");
        let memory = Memory::new(testing::dummy_reducer());
        memory.import(json.clone()).unwrap();
        assert_eq!(memory.load().unwrap().unwrap().version, 0);

        json["format_version"] = serde_json::json!(STORAGE_FORMAT_VERSION + 1);
        let error = Memory::new(testing::dummy_reducer()).import(json).unwrap_err();
        assert!(matches!(
            error,
            StorageError::UnsupportedFormatVersion { found: 3 }
        ));
    }

    #[test]
    fn format_version_is_checked_before_document_schema() {
        let future = serde_json::json!({
            "format_version": 99,
            "garbage": { "unknown_future_field": true }
        });
        let error = Memory::new(testing::dummy_reducer())
            .import(future.clone())
            .unwrap_err();
        assert!(matches!(
            error,
            StorageError::UnsupportedFormatVersion { found: 99 }
        ));
    }
}
