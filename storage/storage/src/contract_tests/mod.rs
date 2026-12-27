//! Adapter-neutral conformance fixtures and scenario execution.
//!
//! Adapters supply raw seeding, independent observation, counters, deterministic
//! faults, and barriers through [`Fixture`]. Scenario bodies use only that
//! interface; backend-specific controls live in the instantiation.

use std::fmt::Debug;
use std::sync::{Arc, Barrier};

use crate::log::LogSnapshot;
use crate::sync::SyncResult;
use crate::{Envelope, ExpectedRemote, StorageError, ValidationSnapshot};

pub mod domain;
pub mod memory;
pub mod scenarios;

pub type Validator<'a, R, T> = dyn FnMut(&ValidationSnapshot<R, T>) -> Result<(), String> + 'a;

pub use domain::{event, group_created, ACTOR, AT, EVENT_A, EVENT_B, EVENT_C, GROUP};

use std::collections::BTreeMap;

#[doc(hidden)]
pub fn byte_map(events: &[Envelope]) -> BTreeMap<String, Vec<u8>> {
    events
        .iter()
        .map(|event| (event.id().to_owned(), event.canonical_bytes().to_vec()))
        .collect()
}

#[doc(hidden)]
#[track_caller]
pub fn assert_same_bytes(left: &[Envelope], right: &[Envelope]) {
    assert_eq!(byte_map(left), byte_map(right));
    assert_eq!(left.len(), right.len(), "duplicate or missing event copies");
}

#[doc(hidden)]
pub fn contains_all_bytes(container: &[Envelope], required: &[Envelope]) -> bool {
    required.iter().all(|event| {
        container.iter().any(|candidate| {
            candidate.id() == event.id() && candidate.canonical_bytes() == event.canonical_bytes()
        })
    })
}

pub fn raw_bytes(events: &[Envelope]) -> Vec<Vec<u8>> {
    events
        .iter()
        .map(|event| event.canonical_bytes().to_vec())
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedRemote<T> {
    pub token: T,
    pub event_bytes: Vec<Vec<u8>>,
}

impl<T> ObservedRemote<T> {
    pub fn envelopes(&self) -> Result<Vec<Envelope>, StorageError> {
        self.event_bytes
            .iter()
            .map(|bytes| Envelope::from_canonical_bytes(bytes))
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct AcceptedBaseline<T> {
    pub token: T,
    pub baseline: Vec<Envelope>,
}

#[derive(Clone, Debug)]
pub struct UnsettledAttempt<T> {
    pub expected: ExpectedRemote<T>,
    pub outgoing: Vec<Envelope>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StageCounters {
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

#[derive(Clone, Debug)]
pub struct LocalState<R, T> {
    pub snapshot: LogSnapshot<R>,
    pub accepted: Option<AcceptedBaseline<T>>,
    pub unsettled: Option<UnsettledAttempt<T>>,
    pub blocked: Option<crate::ErrorKind>,
    pub acceptance_generation: u64,
    pub counters: StageCounters,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RemoteCounters {
    pub observations: usize,
    pub writes: usize,
    pub movements: usize,
    pub seeds: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteGate {
    Atomic,
    NonAtomic,
}

/// Raw adapter controls required by the reusable scenarios. Observation and
/// inspection methods are independent of store recovery. No method exposes a
/// coordinator session or a validation capability to the scenario body.
pub trait Fixture: Send + Sync {
    type Store: Clone + Send + Sync + 'static;
    type Remote: Clone + Send + Sync + 'static;
    type Revision: Clone + Debug + Eq + Send + Sync + 'static;
    type Token: Clone + Debug + Eq + Send + Sync + 'static;

    fn new_remote(&self) -> Self::Remote;
    fn bind(&self, remote: &Self::Remote) -> Self::Store;
    fn unbound(&self) -> Self::Store;

    fn load(&self, store: &Self::Store) -> Result<LogSnapshot<Self::Revision>, StorageError>;
    fn append_at(
        &self,
        store: &Self::Store,
        revision: &Self::Revision,
        events: &[Envelope],
    ) -> Result<(), StorageError>;

    fn append(&self, store: &Self::Store, events: &[Envelope]) {
        let revision = self.inspect_local(store).unwrap().snapshot.revision;
        self.append_at(store, &revision, events).unwrap();
    }

    fn sync(
        &self,
        store: &Self::Store,
        validate: &mut Validator<'_, Self::Revision, Self::Token>,
    ) -> SyncResult<String>;

    fn sync_accept(&self, store: &Self::Store) -> SyncResult<String> {
        self.sync(store, &mut |_| Ok(()))
    }

    /// Non-recovery local inspection for independent assertions.
    fn inspect_local(
        &self,
        store: &Self::Store,
    ) -> Result<LocalState<Self::Revision, Self::Token>, StorageError>;

    /// Non-faulting raw remote inspection for independent assertions.
    fn inspect_remote(
        &self,
        remote: &Self::Remote,
    ) -> Result<Option<ObservedRemote<Self::Token>>, StorageError>;

    fn seed_raw(
        &self,
        remote: &Self::Remote,
        event_bytes: Vec<Vec<u8>>,
    ) -> Result<Self::Token, StorageError>;

    fn seed(
        &self,
        remote: &Self::Remote,
        events: &[Envelope],
    ) -> Result<Self::Token, StorageError> {
        self.seed_raw(remote, raw_bytes(events))
    }

    fn seed_absent(&self, remote: &Self::Remote) -> Result<(), StorageError>;
    fn remote_counters(&self, remote: &Self::Remote) -> Result<RemoteCounters, StorageError>;
    fn pending_faults(&self, remote: &Self::Remote) -> Result<usize, StorageError>;

    fn fail_observation_after_successes(
        &self,
        remote: &Self::Remote,
        successes: usize,
        error: StorageError,
    ) -> Result<(), StorageError>;
    fn reject_next_write(
        &self,
        remote: &Self::Remote,
        error: StorageError,
    ) -> Result<(), StorageError>;
    fn move_before_next_write(
        &self,
        remote: &Self::Remote,
        replacement: Vec<Vec<u8>>,
    ) -> Result<(), StorageError>;
    fn lose_next_write_reply(
        &self,
        remote: &Self::Remote,
        extras: Vec<Vec<u8>>,
    ) -> Result<(), StorageError>;
    fn lose_next_write_reply_to(
        &self,
        remote: &Self::Remote,
        replacement: Vec<Vec<u8>>,
    ) -> Result<(), StorageError>;
    fn gate_next_writes(
        &self,
        remote: &Self::Remote,
        barrier: Arc<Barrier>,
        parties: usize,
        kind: WriteGate,
    ) -> Result<(), StorageError>;
}

#[track_caller]
pub fn assert_pushed<R>(result: &SyncResult<R>)
where
    R: Debug,
{
    assert!(result.pushed, "{:?}", result.failure);
}

#[track_caller]
pub fn assert_storage<R>(result: &SyncResult<R>, kind: crate::ErrorKind) {
    assert_eq!(result.storage_error().map(|error| error.kind()), Some(kind));
}
