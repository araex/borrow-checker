use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex, MutexGuard};

use crate::exchange::{ExpectedRemote, RemoteToken};
use crate::{Envelope, ErrorKind, StorageError};

static NEXT_REMOTE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub(crate) struct RemoteVersion {
    pub(crate) token: RemoteToken,
    pub(crate) event_bytes: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RemoteCounters {
    pub observations: usize,
    pub writes: usize,
    pub movements: usize,
    pub seeds: usize,
}

#[derive(Debug, Default)]
struct RemoteState {
    version: Option<RemoteVersion>,
    generation: u64,
    counters: RemoteCounters,
}

#[derive(Debug)]
struct ObservationFault {
    successes_before: usize,
    error: StorageError,
}

#[cfg_attr(not(feature = "test-controls"), allow(dead_code))]
#[derive(Debug)]
enum WriteFault {
    Reject(StorageError),
    Move(Vec<Vec<u8>>),
    LoseReply(Vec<Vec<u8>>),
    LoseReplyReplace(Vec<Vec<u8>>),
}

#[derive(Debug)]
struct WriteGate {
    barrier: Arc<Barrier>,
    remaining: usize,
    non_atomic: bool,
}

#[derive(Debug, Default)]
struct Controls {
    observation_faults: VecDeque<ObservationFault>,
    write_faults: VecDeque<WriteFault>,
    gate: Option<WriteGate>,
}

#[derive(Debug)]
struct RemoteInner {
    id: u64,
    state: Mutex<RemoteState>,
    controls: Mutex<Controls>,
}

/// A shared in-memory remote. Clones name the same endpoint and the same
/// atomic state; separately constructed remotes are different endpoints.
#[derive(Clone, Debug)]
pub struct MemoryRemote {
    inner: Arc<RemoteInner>,
}

/// Raw observed state. Observation performs no recovery and changes no store
/// state. Bytes remain raw so recovery does not integrate or validate extras.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteSnapshot {
    token: RemoteToken,
    event_bytes: Vec<Vec<u8>>,
}

impl RemoteSnapshot {
    pub fn token(&self) -> &RemoteToken {
        &self.token
    }

    pub fn event_bytes(&self) -> &[Vec<u8>] {
        &self.event_bytes
    }

    pub fn envelopes(&self) -> Result<Vec<Envelope>, StorageError> {
        self.event_bytes
            .iter()
            .map(|bytes| Envelope::from_canonical_bytes(bytes))
            .collect()
    }
}

#[derive(Clone, Debug)]
pub(crate) enum WriteFailure {
    Moved,
    Rejected(StorageError),
    Unsettled,
}

impl MemoryRemote {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RemoteInner {
                id: NEXT_REMOTE_ID.fetch_add(1, Ordering::Relaxed),
                state: Mutex::new(RemoteState::default()),
                controls: Mutex::new(Controls::default()),
            }),
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.inner.id
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, RemoteState>, StorageError> {
        self.inner
            .state
            .lock()
            .map_err(|_| StorageError::new(ErrorKind::Io, "memory remote lock poisoned"))
    }

    fn lock_controls(&self) -> Result<MutexGuard<'_, Controls>, StorageError> {
        self.inner
            .controls
            .lock()
            .map_err(|_| StorageError::new(ErrorKind::Io, "memory remote controls poisoned"))
    }

    fn next_token(remote_id: u64, generation: u64) -> RemoteToken {
        RemoteToken::new(format!("remote-{remote_id}:state-{generation}"))
    }

    fn install_locked(&self, state: &mut RemoteState, event_bytes: Vec<Vec<u8>>) -> RemoteToken {
        state.generation += 1;
        let token = Self::next_token(self.id(), state.generation);
        state.version = Some(RemoteVersion {
            token: token.clone(),
            event_bytes,
        });
        token
    }

    /// Observes the endpoint without entering store recovery. Injected
    /// observation failures are consumed here, not by inspection helpers.
    pub fn observe(&self) -> Result<Option<RemoteSnapshot>, StorageError> {
        let fault = {
            let mut controls = self.lock_controls()?;
            match controls.observation_faults.front_mut() {
                Some(fault) if fault.successes_before != 0 => {
                    fault.successes_before -= 1;
                    None
                }
                Some(_) => controls
                    .observation_faults
                    .pop_front()
                    .map(|fault| fault.error),
                None => None,
            }
        };
        let mut state = self.lock_state()?;
        state.counters.observations += 1;
        if let Some(error) = fault {
            return Err(error);
        }
        Ok(state.version.as_ref().map(|version| RemoteSnapshot {
            token: version.token.clone(),
            event_bytes: version.event_bytes.clone(),
        }))
    }

    /// Non-recovery, non-faulting inspection for independent test assertions.
    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn inspect_unconditional(&self) -> Result<Option<RemoteSnapshot>, StorageError> {
        let state = self.lock_state()?;
        Ok(state.version.as_ref().map(|version| RemoteSnapshot {
            token: version.token.clone(),
            event_bytes: version.event_bytes.clone(),
        }))
    }

    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn counters(&self) -> Result<RemoteCounters, StorageError> {
        Ok(self.lock_state()?.counters.clone())
    }

    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn pending_faults(&self) -> Result<usize, StorageError> {
        let controls = self.lock_controls()?;
        Ok(controls.observation_faults.len()
            + controls.write_faults.len()
            + controls.gate.as_ref().map_or(0, |gate| gate.remaining))
    }

    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn fail_next_observation(&self, error: StorageError) -> Result<(), StorageError> {
        self.fail_observation_after_successes(0, error)
    }

    /// Allows exactly `successes` observations before consuming the fault.
    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn fail_observation_after_successes(
        &self,
        successes: usize,
        error: StorageError,
    ) -> Result<(), StorageError> {
        self.lock_controls()?
            .observation_faults
            .push_back(ObservationFault {
                successes_before: successes,
                error,
            });
        Ok(())
    }

    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn reject_next_write(&self, error: StorageError) -> Result<(), StorageError> {
        self.lock_controls()?
            .write_faults
            .push_back(WriteFault::Reject(error));
        Ok(())
    }

    /// Replaces the remote before the next conditional write and reports
    /// movement. The supplied bytes are the complete replacement state.
    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn move_before_next_write(&self, event_bytes: Vec<Vec<u8>>) -> Result<(), StorageError> {
        self.lock_controls()?
            .write_faults
            .push_back(WriteFault::Move(event_bytes));
        Ok(())
    }

    /// Commits the conditional write, then loses its reply. Optional raw
    /// extras are committed as a later observed state before reconciliation.
    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn lose_next_write_reply(&self, extras: Vec<Vec<u8>>) -> Result<(), StorageError> {
        self.lock_controls()?
            .write_faults
            .push_back(WriteFault::LoseReply(extras));
        Ok(())
    }

    /// Commits and loses the reply, then replaces the observed state before
    /// immediate reconciliation. This drives present non-delivery inside sync.
    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn lose_next_write_reply_to(&self, replacement: Vec<Vec<u8>>) -> Result<(), StorageError> {
        self.lock_controls()?
            .write_faults
            .push_back(WriteFault::LoseReplyReplace(replacement));
        Ok(())
    }

    /// Pauses the next `parties` writes after they read the expected state and
    /// before the atomic compare-and-set. This is the cross-device test gate.
    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn gate_next_writes(
        &self,
        barrier: Arc<Barrier>,
        parties: usize,
    ) -> Result<(), StorageError> {
        self.lock_controls()?.gate = Some(WriteGate {
            barrier,
            remaining: parties,
            non_atomic: false,
        });
        Ok(())
    }

    /// Deliberately broken read-then-write fixture. It has the same barrier but
    /// intentionally omits the second expected-state check under the write
    /// lock. Contract tests use it to prove that the barrier can detect a
    /// non-atomic implementation; production writes never select this mode.
    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn gate_next_writes_non_atomic(
        &self,
        barrier: Arc<Barrier>,
        parties: usize,
    ) -> Result<(), StorageError> {
        self.lock_controls()?.gate = Some(WriteGate {
            barrier,
            remaining: parties,
            non_atomic: true,
        });
        Ok(())
    }

    /// Raw seeding replaces the complete state and does not run recovery.
    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn seed_raw(&self, event_bytes: Vec<Vec<u8>>) -> Result<RemoteToken, StorageError> {
        let mut state = self.lock_state()?;
        state.counters.seeds += 1;
        Ok(self.install_locked(&mut state, event_bytes))
    }

    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn seed(&self, events: &[Envelope]) -> Result<RemoteToken, StorageError> {
        self.seed_raw(
            events
                .iter()
                .map(|event| event.canonical_bytes().to_vec())
                .collect(),
        )
    }

    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn seed_absent(&self) -> Result<(), StorageError> {
        let mut state = self.lock_state()?;
        state.counters.seeds += 1;
        state.generation += 1;
        state.version = None;
        Ok(())
    }

    pub(crate) fn write(
        &self,
        expected: &ExpectedRemote<RemoteToken>,
        outgoing: &[Envelope],
    ) -> Result<RemoteToken, WriteFailure> {
        let (fault, gate) = {
            let mut controls = match self.lock_controls() {
                Ok(controls) => controls,
                Err(error) => return Err(WriteFailure::Rejected(error)),
            };
            let fault = controls.write_faults.pop_front();
            let gate = controls.gate.as_mut().and_then(|gate| {
                if gate.remaining == 0 {
                    return None;
                }
                gate.remaining -= 1;
                Some((Arc::clone(&gate.barrier), gate.non_atomic))
            });
            (fault, gate)
        };

        {
            let mut state = match self.lock_state() {
                Ok(state) => state,
                Err(error) => return Err(WriteFailure::Rejected(error)),
            };
            state.counters.writes += 1;
        }

        // Check the original expectation before the barrier. The atomic path
        // checks again under the state lock; the broken fixture omits only that
        // second check.
        let matches_before = match self.lock_state() {
            Ok(state) => match (expected, state.version.as_ref()) {
                (ExpectedRemote::Absent, None) => true,
                (ExpectedRemote::Present(expected), Some(actual)) => expected == &actual.token,
                _ => false,
            },
            Err(error) => return Err(WriteFailure::Rejected(error)),
        };
        if let Some((barrier, _)) = &gate {
            barrier.wait();
        }

        if let Some(WriteFault::Reject(error)) = fault {
            return Err(WriteFailure::Rejected(error));
        }
        if let Some(WriteFault::Move(event_bytes)) = fault {
            let mut state = match self.lock_state() {
                Ok(state) => state,
                Err(error) => return Err(WriteFailure::Rejected(error)),
            };
            self.install_locked(&mut state, event_bytes);
            state.counters.movements += 1;
            return Err(WriteFailure::Moved);
        }

        let non_atomic = gate.as_ref().is_some_and(|(_, non_atomic)| *non_atomic);
        let mut state = match self.lock_state() {
            Ok(state) => state,
            Err(error) => return Err(WriteFailure::Rejected(error)),
        };
        if !matches_before {
            state.counters.movements += 1;
            return Err(WriteFailure::Moved);
        }
        if !non_atomic {
            let matches = match (expected, state.version.as_ref()) {
                (ExpectedRemote::Absent, None) => true,
                (ExpectedRemote::Present(expected), Some(actual)) => expected == &actual.token,
                _ => false,
            };
            if !matches {
                state.counters.movements += 1;
                return Err(WriteFailure::Moved);
            }
        }

        let event_bytes = outgoing
            .iter()
            .map(|event| event.canonical_bytes().to_vec())
            .collect();
        let token = self.install_locked(&mut state, event_bytes);
        match fault {
            Some(WriteFault::LoseReply(extras)) => {
                if !extras.is_empty() {
                    let mut with_extras = state
                        .version
                        .as_ref()
                        .expect("the write just installed a version")
                        .event_bytes
                        .clone();
                    with_extras.extend(extras);
                    self.install_locked(&mut state, with_extras);
                }
                Err(WriteFailure::Unsettled)
            }
            Some(WriteFault::LoseReplyReplace(replacement)) => {
                self.install_locked(&mut state, replacement);
                Err(WriteFailure::Unsettled)
            }
            _ => Ok(token),
        }
    }
}

impl Default for MemoryRemote {
    fn default() -> Self {
        Self::new()
    }
}
