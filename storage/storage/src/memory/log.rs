use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::log::{AppendReport, EventLog, LogRevision, LogSnapshot};
use crate::memory::binding::{AcceptedState, BindingState, UnsettledPush};
use crate::memory::store::StageState;
use crate::{Envelope, ErrorKind, StorageError};

static NEXT_STORE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StoreCounters {
    pub recoveries: usize,
    pub loads: usize,
    pub appends: usize,
    pub fetches: usize,
    pub integrations: usize,
    pub publications: usize,
    pub pushes: usize,
    pub movements: usize,
    pub bindings: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreOperation {
    Recover,
    Load,
    Append,
    Fetch,
    Integrate,
    Publish,
    Push,
    Bind,
}

#[derive(Debug)]
pub(crate) struct LogState {
    pub(crate) revision: u128,
    pub(crate) events: Vec<Envelope>,
    pub(crate) accepted: Option<AcceptedState>,
    pub(crate) binding: Option<BindingState>,
    pub(crate) blocked: Option<ErrorKind>,
    pub(crate) unsettled: Option<UnsettledPush>,
    pub(crate) acceptance_generation: u64,
    pub(crate) next_attempt: u64,
    pub(crate) active_attempt: Option<u64>,
    pub(crate) stage: Option<StageState>,
    pub(crate) counters: StoreCounters,
    #[cfg(feature = "test-controls")]
    pub(crate) operation_log: Vec<StoreOperation>,
}

/// An in-memory event log. Remote acceptance and recovery are added by the
/// memory store; a standalone log has no binding and therefore no remote work.
#[derive(Debug)]
pub struct MemoryLog {
    pub(crate) store_id: u64,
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
                binding: None,
                blocked: None,
                unsettled: None,
                acceptance_generation: 0,
                next_attempt: 0,
                active_attempt: None,
                stage: None,
                counters: StoreCounters::default(),
                #[cfg(feature = "test-controls")]
                operation_log: Vec::new(),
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
                    accepted.baseline.iter().any(|candidate| {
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

    pub(crate) fn load_locked(&self, state: &LogState) -> Result<LogSnapshot, StorageError> {
        Ok(self.snapshot(state))
    }

    pub(crate) fn append_locked(
        &self,
        state: &mut LogState,
        revision: &LogRevision,
        events: &[Envelope],
    ) -> Result<AppendReport, StorageError> {
        let current_revision = self.revision(state);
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

        crate::exchange::complete_set(&staged)?;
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
            revision: self.revision(state),
        })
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
        self.load_locked(&state)
    }

    fn append(
        &self,
        revision: &LogRevision,
        events: &[Envelope],
    ) -> Result<AppendReport, StorageError> {
        let mut state = self.lock()?;
        self.append_locked(&mut state, revision, events)
    }
}
