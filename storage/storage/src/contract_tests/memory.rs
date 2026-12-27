//! Memory instantiation of the adapter-neutral fixture interface.

use std::sync::{Arc, Barrier};

use crate::log::{EventLog, LogSnapshot};
use crate::memory::log::StoreCounters;
use crate::memory::{MemoryRemote, MemoryStore};
use crate::sync::SyncResult;
use crate::{Envelope, LogRevision, RemoteToken, StorageError};

use super::{
    AcceptedBaseline, Fixture, LocalState, ObservedRemote, RemoteCounters, StageCounters,
    UnsettledAttempt, Validator, WriteGate,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryFixture;

fn stage_counters(counters: StoreCounters) -> StageCounters {
    StageCounters {
        recoveries: counters.recoveries,
        loads: counters.loads,
        appends: counters.appends,
        fetches: counters.fetches,
        integrations: counters.integrations,
        publications: counters.publications,
        pushes: counters.pushes,
        movements: counters.movements,
        bindings: counters.bindings,
    }
}

impl Fixture for MemoryFixture {
    type Store = MemoryStore;
    type Remote = MemoryRemote;
    type Revision = LogRevision;
    type Token = RemoteToken;

    fn new_remote(&self) -> Self::Remote {
        MemoryRemote::new()
    }

    fn bind(&self, remote: &Self::Remote) -> Self::Store {
        MemoryStore::bound(remote).unwrap()
    }

    fn unbound(&self) -> Self::Store {
        MemoryStore::new()
    }

    fn load(&self, store: &Self::Store) -> Result<LogSnapshot<Self::Revision>, StorageError> {
        store.load()
    }

    fn append_at(
        &self,
        store: &Self::Store,
        revision: &Self::Revision,
        events: &[Envelope],
    ) -> Result<(), StorageError> {
        store.append(revision, events).map(|_| ())
    }

    fn sync(
        &self,
        store: &Self::Store,
        validate: &mut Validator<'_, Self::Revision, Self::Token>,
    ) -> SyncResult<String> {
        store.sync(validate)
    }

    fn inspect_local(
        &self,
        store: &Self::Store,
    ) -> Result<LocalState<Self::Revision, Self::Token>, StorageError> {
        let inspection = store.inspect_unconditional()?;
        Ok(LocalState {
            snapshot: inspection.snapshot,
            accepted: inspection.accepted.map(|accepted| AcceptedBaseline {
                token: accepted.token,
                baseline: accepted.baseline,
            }),
            unsettled: inspection.unsettled.map(|unsettled| UnsettledAttempt {
                expected: unsettled.expected,
                outgoing: unsettled.outgoing,
            }),
            blocked: inspection.blocked,
            acceptance_generation: inspection.acceptance_generation,
            counters: stage_counters(inspection.counters),
        })
    }

    fn inspect_remote(
        &self,
        remote: &Self::Remote,
    ) -> Result<Option<ObservedRemote<Self::Token>>, StorageError> {
        Ok(remote
            .inspect_unconditional()?
            .map(|observed| ObservedRemote {
                token: observed.token().clone(),
                event_bytes: observed.event_bytes().to_vec(),
            }))
    }

    fn seed_raw(
        &self,
        remote: &Self::Remote,
        event_bytes: Vec<Vec<u8>>,
    ) -> Result<Self::Token, StorageError> {
        remote.seed_raw(event_bytes)
    }

    fn seed_absent(&self, remote: &Self::Remote) -> Result<(), StorageError> {
        remote.seed_absent()
    }

    fn remote_counters(&self, remote: &Self::Remote) -> Result<RemoteCounters, StorageError> {
        let counters = remote.counters()?;
        Ok(RemoteCounters {
            observations: counters.observations,
            writes: counters.writes,
            movements: counters.movements,
            seeds: counters.seeds,
        })
    }

    fn pending_faults(&self, remote: &Self::Remote) -> Result<usize, StorageError> {
        remote.pending_faults()
    }

    fn fail_observation_after_successes(
        &self,
        remote: &Self::Remote,
        successes: usize,
        error: StorageError,
    ) -> Result<(), StorageError> {
        remote.fail_observation_after_successes(successes, error)
    }

    fn reject_next_write(
        &self,
        remote: &Self::Remote,
        error: StorageError,
    ) -> Result<(), StorageError> {
        remote.reject_next_write(error)
    }

    fn move_before_next_write(
        &self,
        remote: &Self::Remote,
        replacement: Vec<Vec<u8>>,
    ) -> Result<(), StorageError> {
        remote.move_before_next_write(replacement)
    }

    fn lose_next_write_reply(
        &self,
        remote: &Self::Remote,
        extras: Vec<Vec<u8>>,
    ) -> Result<(), StorageError> {
        remote.lose_next_write_reply(extras)
    }

    fn lose_next_write_reply_to(
        &self,
        remote: &Self::Remote,
        replacement: Vec<Vec<u8>>,
    ) -> Result<(), StorageError> {
        remote.lose_next_write_reply_to(replacement)
    }

    fn gate_next_writes(
        &self,
        remote: &Self::Remote,
        barrier: Arc<Barrier>,
        parties: usize,
        kind: WriteGate,
    ) -> Result<(), StorageError> {
        match kind {
            WriteGate::Atomic => remote.gate_next_writes(barrier, parties),
            WriteGate::NonAtomic => remote.gate_next_writes_non_atomic(barrier, parties),
        }
    }
}
