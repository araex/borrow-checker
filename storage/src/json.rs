//! JSON-file adapter: the whole document lives in one file, written atomically
//! (temp file + rename) so a crash never leaves a half-written state.

use std::fs;
use std::path::PathBuf;

use super::{
    Change, Document, HistoryEntry, HistoryScope, PullResult, PushResult, Storage, StorageError,
    VersionedState,
};

/// A [`Storage`] backend persisting to a single JSON file.
#[derive(Clone)]
pub struct JsonFile {
    path: PathBuf,
}

impl JsonFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        JsonFile { path: path.into() }
    }

    fn read_doc(&self) -> Result<Option<Document>, StorageError> {
        match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| StorageError::Corrupt(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    fn write_doc(&self, doc: &Document) -> Result<(), StorageError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("tmp");
        let bytes =
            serde_json::to_vec_pretty(doc).map_err(|e| StorageError::Corrupt(e.to_string()))?;
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

impl Storage for JsonFile {
    fn load(&self) -> Result<Option<VersionedState>, StorageError> {
        Ok(self.read_doc()?.map(|d| VersionedState {
            version: d.version,
            state: d.state,
        }))
    }

    fn commit(&self, change: &Change) -> Result<u64, StorageError> {
        let mut doc = self.read_doc()?;
        let version = super::apply_commit(&mut doc, change)?;
        let doc = doc.expect("document exists after a successful commit");
        self.write_doc(&doc)?;
        Ok(version)
    }

    fn read_history(&self, scope: HistoryScope) -> Result<Vec<HistoryEntry>, StorageError> {
        Ok(super::read_history_from(&self.read_doc()?, scope))
    }

    fn pull(&self) -> Result<PullResult, StorageError> {
        // Single-device backend: there is no remote to pull from.
        Ok(PullResult {
            remote_changed: false,
        })
    }

    fn push(&self) -> Result<PushResult, StorageError> {
        Ok(PushResult { pushed: false })
    }

    fn export(&self) -> Result<serde_json::Value, StorageError> {
        let doc = self.read_doc()?.unwrap_or_else(Document::empty);
        serde_json::to_value(doc).map_err(|e| StorageError::Corrupt(e.to_string()))
    }

    fn import(&self, data: serde_json::Value) -> Result<(), StorageError> {
        let doc: Document =
            serde_json::from_value(data).map_err(|e| StorageError::Corrupt(e.to_string()))?;
        self.write_doc(&doc)
    }

    fn clear(&self) -> Result<(), StorageError> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StorageError::Io(e)),
        }
    }
}
