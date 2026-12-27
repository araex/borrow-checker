//! JSON-file adapter: the whole event-sourced document lives in one file,
//! written atomically (temp file + rename) so a crash never leaves a
//! half-written log. State is never stored — `load()` materializes it by
//! folding the history through the injected [`Reducer`], exactly like every
//! other backend.

use std::fs;
use std::path::PathBuf;

use uuid::Uuid;

use borrowchecker_storage::adapter_ops;
use borrowchecker_storage::{
    Change, Document, Envelope, HistoryScope, LookupOutcome, Reducer, Storage, StorageError,
    SyncReport, VersionedState,
};

/// A [`Storage`] backend persisting the event log to a single JSON file.
#[derive(Clone)]
pub struct JsonFile {
    path: PathBuf,
    reducer: Reducer,
}

impl JsonFile {
    pub fn open(path: impl Into<PathBuf>, reducer: Reducer) -> Self {
        JsonFile {
            path: path.into(),
            reducer,
        }
    }

    fn read_doc(&self) -> Result<Option<Document>, StorageError> {
        match fs::read(&self.path) {
            Ok(bytes) => Ok(Some(adapter_ops::decode_local_document(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    fn write_doc(&self, doc: &Document) -> Result<(), StorageError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("tmp");
        let bytes = adapter_ops::encode_local_document(doc)?;
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

impl Storage for JsonFile {
    fn load(&self) -> Result<Option<VersionedState>, StorageError> {
        let doc = self.read_doc()?;
        adapter_ops::versioned_state(&doc, &self.reducer, adapter_ops::no_pending())
    }

    fn commit(&self, change: &Change) -> Result<u64, StorageError> {
        let mut doc = self.read_doc()?;
        // Identical retry: return before creating a temp file or renaming.
        if let Some(document) = doc.as_ref()
            && let Some(existing) = document
                .changes
                .iter()
                .find(|committed| committed.change_id == change.change_id)
            && existing.content_hash == adapter_ops::hash_content(change)?
        {
            return Ok(document.version);
        }
        let version = adapter_ops::apply_commit(&mut doc, change)?;
        let doc = doc.expect("document exists after a successful commit");
        self.write_doc(&doc)?;
        Ok(version)
    }

    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError> {
        adapter_ops::lookup_change_from(&self.read_doc()?, change)
    }

    fn read_history(&self, scope: HistoryScope) -> Result<Vec<Envelope>, StorageError> {
        Ok(adapter_ops::read_history_from(&self.read_doc()?, scope))
    }

    fn sync(&self) -> Result<SyncReport, StorageError> {
        // Single-device backend: there is no remote to sync with.
        Ok(adapter_ops::local_sync_report())
    }

    fn export_group(&self, group_id: Uuid) -> Result<Vec<u8>, StorageError> {
        adapter_ops::export_group_from(&self.read_doc()?, group_id)
    }

    fn import_group(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        let mut doc = self.read_doc()?;
        let version =
            adapter_ops::import_group_into(&mut doc, bytes, expected_version, &self.reducer)?;
        if let Some(d) = doc {
            self.write_doc(&d)?;
        }
        Ok(version)
    }

    fn backup_dataset(&self) -> Result<Vec<u8>, StorageError> {
        adapter_ops::backup_dataset_from(&self.read_doc()?)
    }

    fn restore_dataset(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        let mut doc = self.read_doc()?;
        let version =
            adapter_ops::restore_dataset_into(&mut doc, bytes, expected_version, &self.reducer)?;
        if let Some(d) = doc {
            self.write_doc(&d)?;
        }
        Ok(version)
    }

    fn clear(&self) -> Result<(), StorageError> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StorageError::Io(e)),
        }
    }
}
