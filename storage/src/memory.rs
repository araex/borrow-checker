//! In-memory adapter: the test adapter. Implements the same [`Storage`]
//! contract as the JSON-file backend, without touching disk.

use std::sync::Mutex;

use super::{
    Change, Document, HistoryEntry, HistoryScope, LookupOutcome, PullResult, PushResult, Storage,
    StorageError, VersionedState,
};

/// A [`Storage`] backend keeping the document in memory.
#[derive(Default)]
pub struct Memory {
    doc: Mutex<Option<Document>>,
}

impl Memory {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Storage for Memory {
    fn load(&self) -> Result<Option<VersionedState>, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        if let Some(document) = guard.as_ref() {
            super::validate_format(document)?;
        }
        Ok(guard.as_ref().map(|d| VersionedState {
            version: d.version,
            state: d.state.clone(),
        }))
    }

    fn commit(&self, change: &Change) -> Result<u64, StorageError> {
        let mut guard = self.doc.lock().expect("memory storage lock");
        super::apply_commit(&mut guard, change)
    }

    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        super::lookup_change_from(&guard, change)
    }

    fn read_history(&self, scope: HistoryScope) -> Result<Vec<HistoryEntry>, StorageError> {
        let guard = self.doc.lock().expect("memory storage lock");
        Ok(super::read_history_from(&guard, scope))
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
        serde_json::to_value(doc).map_err(|e| StorageError::Corrupt(e.to_string()))
    }

    fn import(&self, data: serde_json::Value) -> Result<(), StorageError> {
        super::validate_format_value(&data)?;
        let doc: Document =
            serde_json::from_value(data).map_err(|e| StorageError::Corrupt(e.to_string()))?;
        super::validate_format(&doc)?;
        *self.doc.lock().expect("memory storage lock") = Some(doc);
        Ok(())
    }

    fn clear(&self) -> Result<(), StorageError> {
        *self.doc.lock().expect("memory storage lock") = None;
        Ok(())
    }
}
