use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::log::{AppendReport, EventLog, LogRevision, LogSnapshot};
use crate::{Envelope, ErrorKind, StorageError};

static NEXT_STORE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub(crate) struct LogState {
    pub(crate) revision: u128,
    pub(crate) events: Vec<Envelope>,
    pub(crate) accepted: Option<Vec<Envelope>>,
}

/// An in-memory event log. Remote acceptance is added by the memory store.
#[derive(Debug)]
pub struct MemoryLog {
    store_id: u64,
    pub(crate) state: Mutex<LogState>,
}

impl MemoryLog {
    pub fn new() -> Self {
        Self {
            store_id: NEXT_STORE_ID.fetch_add(1, Ordering::Relaxed),
            state: Mutex::new(LogState {
                revision: 0,
                events: Vec::new(),
                accepted: None,
            }),
        }
    }

    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, LogState>, StorageError> {
        self.state
            .lock()
            .map_err(|_| StorageError::new(ErrorKind::Io, "memory log lock poisoned"))
    }

    pub(crate) fn revision(&self, state: &LogState) -> LogRevision {
        LogRevision::new(format!("{}:{}", self.store_id, state.revision))
    }

    pub(crate) fn snapshot(&self, state: &LogState) -> LogSnapshot {
        let pending_ids = state
            .events
            .iter()
            .filter(|event| {
                !state.accepted.as_ref().is_some_and(|accepted| {
                    accepted.iter().any(|candidate| {
                        candidate.id() == event.id()
                            && candidate.canonical_bytes() == event.canonical_bytes()
                    })
                })
            })
            .map(|event| event.id().to_owned())
            .collect();

        LogSnapshot {
            events: state.events.clone(),
            pending_ids,
            revision: self.revision(state),
        }
    }
}

impl Default for MemoryLog {
    fn default() -> Self {
        Self::new()
    }
}

impl EventLog for MemoryLog {
    type Revision = LogRevision;

    fn load(&self) -> Result<LogSnapshot, StorageError> {
        let state = self.lock()?;
        Ok(self.snapshot(&state))
    }

    fn append(
        &self,
        revision: &LogRevision,
        events: &[Envelope],
    ) -> Result<AppendReport, StorageError> {
        let mut state = self.lock()?;
        let current_revision = self.revision(&state);
        if revision != &current_revision {
            return Err(StorageError::new(
                ErrorKind::StaleLog,
                "the log revision is stale",
            ));
        }

        let mut staged = state.events.clone();
        for event in events {
            if let Some(existing) = staged.iter().find(|item| item.id() == event.id()) {
                if existing.canonical_bytes() != event.canonical_bytes() {
                    return Err(StorageError::new(
                        ErrorKind::IdConflict,
                        format!("event {} has different content", event.id()),
                    ));
                }
                continue;
            }
            staged.push(event.clone());
        }

        let creations = staged
            .iter()
            .filter(|event| event.event_type() == "group.created")
            .count();
        if !staged.is_empty() && creations != 1 {
            return Err(StorageError::new(
                ErrorKind::InvalidData,
                format!("a nonempty log needs one group.created, found {creations}"),
            ));
        }

        let added = staged.len() - state.events.len();
        if added == 0 {
            return Ok(AppendReport {
                added: 0,
                revision: current_revision,
            });
        }

        state.revision += 1;
        state.events = staged;
        Ok(AppendReport {
            added,
            revision: self.revision(&state),
        })
    }
}
