use std::fmt;
use std::fmt::Debug;
use std::marker::PhantomData;

use crate::log::LogSnapshot;
use crate::{Envelope, ErrorKind, StorageError};

/// An opaque token for one state of a non-Git remote. Local revisions and
/// remote tokens are deliberately different types and are never compared.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct RemoteToken(String);

impl RemoteToken {
    pub(crate) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl fmt::Debug for RemoteToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RemoteToken(..)")
    }
}

/// The exact remote state against which a conditional write is performed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExpectedRemote<T> {
    Absent,
    Present(T),
}

/// A complete fetched remote snapshot. `Absent` is distinct from a present
/// state whose event list is empty.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fetched<T> {
    expected: ExpectedRemote<T>,
    events: Vec<Envelope>,
}

impl<T> Fetched<T> {
    /// Adapter implementation seam. Hosts cannot turn this into an acceptance
    /// or push capability without passing the coordinator's core callback.
    #[doc(hidden)]
    pub fn new(expected: ExpectedRemote<T>, events: Vec<Envelope>) -> Self {
        Self { expected, events }
    }

    pub fn expected(&self) -> &ExpectedRemote<T> {
        &self.expected
    }

    pub fn events(&self) -> &[Envelope] {
        &self.events
    }

    pub fn token(&self) -> Option<&T> {
        match &self.expected {
            ExpectedRemote::Absent => None,
            ExpectedRemote::Present(token) => Some(token),
        }
    }

    pub fn is_absent(&self) -> bool {
        matches!(self.expected, ExpectedRemote::Absent)
    }
}

/// Immutable input to the core validation callback. The full fetched snapshot
/// is retained for integration conflict detection; `delta` excludes IDs that
/// were already local.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidationSnapshot<R, T> {
    local: LogSnapshot<R>,
    fetched: Fetched<T>,
    delta: Vec<Envelope>,
}

impl<R, T> ValidationSnapshot<R, T> {
    pub(crate) fn new(local: LogSnapshot<R>, fetched: Fetched<T>, delta: Vec<Envelope>) -> Self {
        Self {
            local,
            fetched,
            delta,
        }
    }

    pub fn local(&self) -> &LogSnapshot<R> {
        &self.local
    }

    pub fn local_events(&self) -> &[Envelope] {
        &self.local.events
    }

    pub fn pending_ids(&self) -> &[String] {
        &self.local.pending_ids
    }

    pub fn revision(&self) -> &R {
        &self.local.revision
    }

    pub fn fetched(&self) -> &Fetched<T> {
        &self.fetched
    }

    pub fn delta(&self) -> &[Envelope] {
        &self.delta
    }
}

/// Store, binding, and accepted-state identity sampled while the exclusive
/// adapter session is held.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Provenance {
    pub store_id: u64,
    pub binding_id: Option<u64>,
    pub acceptance_generation: u64,
}

impl Provenance {
    /// Adapter implementation seam.
    #[doc(hidden)]
    pub fn new(store_id: u64, binding_id: Option<u64>, acceptance_generation: u64) -> Self {
        Self {
            store_id,
            binding_id,
            acceptance_generation,
        }
    }
}

/// Proof that the coordinator, not a host caller, acquired an adapter session.
/// The constructor is crate-private, the token is linear, and its type is
/// invariant over the adapter so it cannot be forwarded to another adapter.
///
/// ```compile_fail
/// let access = storage::exchange::AdapterAccess::<storage::memory::MemoryStore>::new();
/// ```
///
/// ```compile_fail
/// use storage::exchange::{AdapterAccess, SyncAdapter};
/// fn forward<A, B: SyncAdapter>(access: AdapterAccess<A>, adapter: &B) {
///     let _ = adapter.acquire_sync(access);
/// }
/// ```
#[doc(hidden)]
pub struct AdapterAccess<A>(PhantomData<fn(A) -> A>);

impl<A> AdapterAccess<A> {
    pub(crate) fn new() -> Self {
        Self(PhantomData)
    }
}

impl<A> fmt::Debug for AdapterAccess<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AdapterAccess(..)")
    }
}

/// A linear authorization to integrate exactly one core-validated snapshot or
/// prepare its absent-remote publication. It is intentionally neither `Clone`
/// nor `Copy`, and its constructor is private to the coordinator.
///
/// ```compile_fail
/// fn integrate<R, T, S>(_: storage::Acceptance<R, T, S>) {}
/// fn reuse<R, T, S>(acceptance: storage::Acceptance<R, T, S>) {
///     integrate(acceptance);
///     integrate(acceptance);
/// }
/// ```
#[derive(Debug)]
pub struct Acceptance<R, T, S> {
    pub(crate) store_id: u64,
    pub(crate) binding_id: u64,
    pub(crate) attempt: S,
    pub(crate) revision: R,
    pub(crate) acceptance_generation: u64,
    pub(crate) validation: ValidationSnapshot<R, T>,
}

impl<R: Clone, T, S> Acceptance<R, T, S> {
    pub(crate) fn new(
        provenance: Provenance,
        attempt: S,
        validation: ValidationSnapshot<R, T>,
    ) -> Self {
        Self {
            store_id: provenance.store_id,
            binding_id: provenance
                .binding_id
                .expect("coordinator issues acceptance only while bound"),
            attempt,
            revision: validation.local.revision.clone(),
            acceptance_generation: provenance.acceptance_generation,
            validation,
        }
    }

    pub fn store_id(&self) -> u64 {
        self.store_id
    }

    pub fn binding_id(&self) -> u64 {
        self.binding_id
    }

    pub fn attempt(&self) -> &S {
        &self.attempt
    }

    pub fn revision(&self) -> &R {
        &self.revision
    }

    pub fn acceptance_generation(&self) -> u64 {
        self.acceptance_generation
    }

    pub fn validation(&self) -> &ValidationSnapshot<R, T> {
        &self.validation
    }
}

/// The adapter's atomic integration result. The coordinator combines this
/// report with the exact validated input to issue the successor capability.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntegrationReport<R> {
    pub revision: R,
    pub acceptance_generation: u64,
    pub added: usize,
}

impl<R> IntegrationReport<R> {
    /// Adapter implementation seam.
    #[doc(hidden)]
    pub fn new(revision: R, acceptance_generation: u64, added: usize) -> Self {
        Self {
            revision,
            acceptance_generation,
            added,
        }
    }
}

/// A linear authorization to push one exact outgoing snapshot against one
/// expected remote state. It is issued only after integration or absent-
/// remote publication preparation succeeds.
///
/// ```compile_fail
/// fn push<R, T, S>(_: storage::ReadyToPush<R, T, S>) {}
/// fn reuse<R, T, S>(ready: storage::ReadyToPush<R, T, S>) {
///     push(ready);
///     push(ready);
/// }
/// ```
#[derive(Debug)]
pub struct ReadyToPush<R, T, S> {
    pub(crate) store_id: u64,
    pub(crate) binding_id: u64,
    pub(crate) attempt: S,
    pub(crate) revision: R,
    pub(crate) acceptance_generation: u64,
    pub(crate) expected: ExpectedRemote<T>,
    pub(crate) outgoing: Vec<Envelope>,
}

impl<R, T, S> ReadyToPush<R, T, S> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        store_id: u64,
        binding_id: u64,
        attempt: S,
        revision: R,
        acceptance_generation: u64,
        expected: ExpectedRemote<T>,
        outgoing: Vec<Envelope>,
    ) -> Self {
        Self {
            store_id,
            binding_id,
            attempt,
            revision,
            acceptance_generation,
            expected,
            outgoing,
        }
    }

    pub fn store_id(&self) -> u64 {
        self.store_id
    }

    pub fn binding_id(&self) -> u64 {
        self.binding_id
    }

    pub fn attempt(&self) -> &S {
        &self.attempt
    }

    pub fn revision(&self) -> &R {
        &self.revision
    }

    pub fn acceptance_generation(&self) -> u64 {
        self.acceptance_generation
    }

    pub fn expected(&self) -> &ExpectedRemote<T> {
        &self.expected
    }

    pub fn outgoing(&self) -> &[Envelope] {
        &self.outgoing
    }
}

/// Internal stage outcome. Movement is separate from stable storage failures
/// so only the coordinator can spend the restart budget.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StageError {
    Storage(StorageError),
    RemoteMoved,
    DidNotHold,
}

impl From<StorageError> for StageError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

/// The exclusive, coordinator-held adapter session. These raw stage methods
/// are an implementation seam, not host-facing sync APIs. Mutating stages
/// require linear capabilities that hosts cannot construct.
#[doc(hidden)]
pub trait AdapterSession<A: SyncAdapter> {
    fn provenance(&self) -> Result<Provenance, StageError>;
    fn begin_attempt(&mut self) -> Result<A::StageState, StageError>;
    fn load(&mut self) -> Result<LogSnapshot<A::Revision>, StageError>;
    fn fetch(
        &mut self,
        revision: &A::Revision,
        attempt: &A::StageState,
    ) -> Result<Fetched<A::Token>, StageError>;
    fn integrate(
        &mut self,
        acceptance: Acceptance<A::Revision, A::Token, A::StageState>,
    ) -> Result<IntegrationReport<A::Revision>, StageError>;
    fn prepare_publication(
        &mut self,
        acceptance: Acceptance<A::Revision, A::Token, A::StageState>,
    ) -> Result<IntegrationReport<A::Revision>, StageError>;
    fn push(
        &mut self,
        ready: ReadyToPush<A::Revision, A::Token, A::StageState>,
    ) -> Result<(), StageError>;
}

/// External adapter extension seam. The coordinator owns the session and all
/// validation-gated transitions; raw backend primitives stay out of the host
/// API. `StageState` is the adapter's attempt/stage identity type.
///
/// After recovery, every mutating implementation must check the capability's
/// store, binding, attempt, revision, acceptance generation, and complete
/// snapshot against its current stage before mutation or remote write. Stale
/// or cross-store capabilities are storage failures, never movement retries.
pub trait SyncAdapter: Send + Sync + Sized {
    type Revision: Clone + Debug + Eq + Send + Sync + 'static;
    type Token: Clone + Debug + Eq + Send + Sync + 'static;
    type StageState: Clone + Debug + Eq + Send + Sync + 'static;
    type Session<'a>: AdapterSession<Self>
    where
        Self: 'a;

    #[doc(hidden)]
    fn acquire(&self, access: AdapterAccess<Self>) -> Result<Self::Session<'_>, StorageError>
    where
        Self: Sized;

    #[doc(hidden)]
    fn acquire_sync(&self, access: AdapterAccess<Self>) -> Result<Self::Session<'_>, StorageError>
    where
        Self: Sized,
    {
        self.acquire(access)
    }

    /// Runs the coordinator. The callback must not re-enter this adapter's
    /// public operations while the exclusive session is held; doing so can
    /// deadlock.
    fn sync<R>(
        &self,
        validate: impl FnMut(&ValidationSnapshot<Self::Revision, Self::Token>) -> Result<(), R>,
    ) -> crate::sync::SyncResult<R> {
        crate::sync::sync(self, validate)
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::new(ErrorKind::InvalidData, message)
}

pub(crate) fn stale_capability() -> StorageError {
    StorageError::new(
        ErrorKind::StaleLog,
        "the sync capability is stale or belongs to another stage",
    )
}

pub(crate) fn complete_set(events: &[Envelope]) -> Result<(), StorageError> {
    let creations = events
        .iter()
        .filter(|event| event.event_type() == "group.created")
        .count();
    if !events.is_empty() && creations != 1 {
        return Err(invalid(format!(
            "a nonempty event set needs one group.created, found {creations}"
        )));
    }
    Ok(())
}

pub(crate) fn check_group_match(
    local: &[Envelope],
    fetched: &[Envelope],
) -> Result<(), StorageError> {
    fn group(events: &[Envelope]) -> Option<&str> {
        events
            .iter()
            .find(|event| event.event_type() == "group.created")
            .and_then(Envelope::group_id)
    }
    if let (Some(local), Some(fetched)) = (group(local), group(fetched)) {
        if local != fetched {
            return Err(StorageError::new(
                ErrorKind::GroupMismatch,
                format!("local group {local} differs from remote group {fetched}"),
            ));
        }
    }
    Ok(())
}

/// Stages the ID union without mutating either side. Equal duplicates are
/// dropped; equal IDs with unequal bytes and invalid complete sets are errors.
pub(crate) fn union_events(
    local: &[Envelope],
    fetched: &[Envelope],
) -> Result<(Vec<Envelope>, usize), StorageError> {
    let mut union = local.to_vec();
    for event in fetched {
        if let Some(existing) = union.iter().find(|item| item.id() == event.id()) {
            if existing.canonical_bytes() != event.canonical_bytes() {
                return Err(StorageError::new(
                    ErrorKind::IdConflict,
                    format!("event {} has different content", event.id()),
                ));
            }
            continue;
        }
        union.push(event.clone());
    }
    complete_set(&union)?;
    let added = union.len() - local.len();
    Ok((union, added))
}

pub(crate) fn contains_envelopes(container: &[Envelope], required: &[Envelope]) -> bool {
    required.iter().all(|event| {
        container.iter().any(|candidate| {
            candidate.id() == event.id() && candidate.canonical_bytes() == event.canonical_bytes()
        })
    })
}

pub(crate) fn contains_raw(container: &[Vec<u8>], required: &[Envelope]) -> bool {
    required.iter().all(|event| {
        container
            .iter()
            .any(|candidate| candidate.as_slice() == event.canonical_bytes())
    })
}

pub(crate) fn delta_against(local: &[Envelope], fetched: &[Envelope]) -> Vec<Envelope> {
    fetched
        .iter()
        .filter(|event| !local.iter().any(|item| item.id() == event.id()))
        .cloned()
        .collect()
}
