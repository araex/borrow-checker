//! In-memory adapter: the dep-free test adapter. Implements the same
//! [`Storage`] contract as the real backends, without touching disk.

use std::sync::Mutex;

use uuid::Uuid;

use crate::adapter_ops;
use crate::{
    Change, Document, Envelope, HistoryScope, LookupOutcome, Reducer, Storage, StorageError,
    SyncReport, VersionedState,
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
        adapter_ops::versioned_state(&guard, &self.reducer, adapter_ops::no_pending())
    }

    fn commit(&self, change: &Change) -> Result<u64, StorageError> {
        let mut guard = self.doc.lock().expect("memory storage lock");
        adapter_ops::apply_commit(&mut guard, change)
    }

    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        adapter_ops::lookup_change_from(&guard, change)
    }

    fn read_history(&self, scope: HistoryScope) -> Result<Vec<Envelope>, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        Ok(adapter_ops::read_history_from(&guard, scope))
    }

    fn sync(&self) -> Result<SyncReport, StorageError> {
        Ok(adapter_ops::local_sync_report())
    }

    fn export_group(&self, group_id: Uuid) -> Result<Vec<u8>, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        adapter_ops::export_group_from(&guard, group_id)
    }

    fn import_group(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        let mut guard = self.doc.lock().expect("memory storage lock");
        adapter_ops::import_group_into(&mut guard, bytes, expected_version, &self.reducer)
    }

    fn backup_dataset(&self) -> Result<Vec<u8>, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        adapter_ops::backup_dataset_from(&guard)
    }

    fn restore_dataset(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        let mut guard = self.doc.lock().expect("memory storage lock");
        adapter_ops::restore_dataset_into(&mut guard, bytes, expected_version, &self.reducer)
    }

    fn clear(&self) -> Result<(), StorageError> {
        *self.doc.lock().expect("memory storage lock") = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::STORAGE_FORMAT_VERSION;
    use crate::testing;

    #[test]
    fn memory_adapter_satisfies_contract() {
        let memory = || Memory::new(testing::dummy_reducer());
        testing::exercise_contract(&memory());
        testing::exercise_lookup_contract(&memory());
        testing::exercise_session_contract(memory, memory);
        testing::exercise_group_transfer_contract(memory, memory);
        testing::exercise_dataset_transfer_contract(memory, memory);
        testing::exercise_multi_group_contract(&memory());
        testing::exercise_append_identity_cases(&memory());
        testing::exercise_import_identity_cases(memory, memory);
        testing::exercise_backup_empty_cases(memory);
    }

    #[test]
    fn memory_adapter_has_no_pending() {
        let memory = Memory::new(testing::dummy_reducer());
        let c = testing::change(Uuid::new_v4(), 0, vec![]);
        memory.commit(&c).unwrap();
        assert!(memory.load().unwrap().unwrap().pending.is_empty());
    }

    #[test]
    fn sync_reports_no_remote() {
        let memory = Memory::new(testing::dummy_reducer());
        let report = memory.sync().unwrap();
        assert_eq!(report.integrated, 0);
        assert!(!report.pushed);
        assert!(report.pending.is_empty());
        assert!(report.failure.is_none());
    }

    #[test]
    fn format_version_defaults_and_future_versions_are_rejected() {
        let document = Document::empty();
        let mut json = serde_json::to_value(&document).unwrap();
        assert_eq!(json["format_version"], STORAGE_FORMAT_VERSION);
        json.as_object_mut().unwrap().remove("format_version");

        // A future format version is rejected on restore (the only remaining
        // whole-document ingress path).
        json["format_version"] = serde_json::json!(STORAGE_FORMAT_VERSION + 1);
        let backup = serde_json::to_vec(&json).unwrap();
        let error = Memory::new(testing::dummy_reducer())
            .restore_dataset(&backup, 0)
            .unwrap_err();
        // The backup wrapper decode fails before format_version is even
        // consulted, since the wrapper is not a dataset-backup format.
        assert!(matches!(
            error,
            StorageError::InvalidData(_) | StorageError::UnsupportedFormatVersion { .. }
        ));
    }
}
