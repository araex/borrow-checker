use std::sync::{Arc, MutexGuard};

use crate::exchange::{
    check_group_match, complete_set, contains_envelopes, delta_against, stale_capability,
    union_events, Acceptance, AdapterAccess, AdapterSession, ExpectedRemote, Fetched,
    IntegrationReport, Provenance, ReadyToPush, RemoteToken, StageError, SyncAdapter,
    ValidationSnapshot,
};
use crate::log::{AppendReport, EventLog, LogRevision, LogSnapshot};
use crate::memory::binding::{blocked_error, AcceptedState, UnsettledPush};
use crate::memory::log::{MemoryLog, StoreCounters, StoreOperation};
use crate::memory::remote::{MemoryRemote, WriteFailure};
use crate::recovery::ReconcileOutcome;
use crate::sync::SyncResult;
use crate::{Envelope, ErrorKind, StorageError};

static NEXT_BINDING_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A memory store with one exclusive session lock shared by local operations,
/// binding, recovery, and the complete sync coordinator.
#[derive(Clone, Debug)]
pub struct MemoryStore {
    pub(crate) log: Arc<MemoryLog>,
}

#[derive(Clone, Debug)]
pub(crate) struct PinnedAcceptance {
    pub(crate) store_id: u64,
    pub(crate) binding_id: u64,
    pub(crate) attempt: u64,
    pub(crate) revision: LogRevision,
    pub(crate) acceptance_generation: u64,
    pub(crate) validation: ValidationSnapshot<LogRevision, RemoteToken>,
}

#[derive(Clone, Debug)]
pub(crate) struct PinnedReady {
    pub(crate) store_id: u64,
    pub(crate) binding_id: u64,
    pub(crate) attempt: u64,
    pub(crate) revision: LogRevision,
    pub(crate) acceptance_generation: u64,
    pub(crate) expected: ExpectedRemote<RemoteToken>,
    pub(crate) outgoing: Vec<Envelope>,
}

#[derive(Clone, Debug)]
pub(crate) enum StageState {
    Acceptance(PinnedAcceptance),
    Ready(PinnedReady),
}

/// The public type is an opaque external-adapter seam; its fields and raw
/// constructors remain crate-private.
#[doc(hidden)]
#[derive(Debug)]
pub struct MemorySession<'a> {
    pub(crate) store: &'a MemoryStore,
    pub(crate) state: MutexGuard<'a, crate::memory::log::LogState>,
    pub(crate) in_sync: bool,
}

#[derive(Clone, Debug)]
pub struct AcceptedInspection {
    pub token: RemoteToken,
    pub baseline: Vec<Envelope>,
}

#[derive(Clone, Debug)]
pub struct BindingInspection {
    pub id: u64,
    pub remote_id: u64,
}

#[derive(Clone, Debug)]
pub struct UnsettledInspection {
    pub attempt: u64,
    pub binding_id: u64,
    pub remote_id: u64,
    pub expected: ExpectedRemote<RemoteToken>,
    pub outgoing: Vec<Envelope>,
}

/// Independent, non-recovery inspection used by contract tests.
#[derive(Clone, Debug)]
pub struct StoreInspection {
    pub snapshot: LogSnapshot,
    pub accepted: Option<AcceptedInspection>,
    pub binding: Option<BindingInspection>,
    pub blocked: Option<ErrorKind>,
    pub unsettled: Option<UnsettledInspection>,
    pub acceptance_generation: u64,
    pub active_attempt: Option<u64>,
    pub counters: StoreCounters,
    #[cfg(feature = "test-controls")]
    pub operation_log: Vec<StoreOperation>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self {
            log: Arc::new(MemoryLog::new()),
        }
    }

    pub fn bound(remote: &MemoryRemote) -> Result<Self, StorageError> {
        let store = Self::new();
        store.bind(remote)?;
        Ok(store)
    }

    /// Runs one exclusive sync session. The callback must not re-enter this
    /// store's load, append, bind, or sync operations; doing so can deadlock.
    pub fn sync<R>(
        &self,
        validate: impl FnMut(&ValidationSnapshot<LogRevision, RemoteToken>) -> Result<(), R>,
    ) -> SyncResult<R> {
        crate::sync::sync(self, validate)
    }

    pub(crate) fn session(&self, in_sync: bool) -> Result<MemorySession<'_>, StorageError> {
        Ok(MemorySession {
            store: self,
            state: self.log.lock()?,
            in_sync,
        })
    }

    pub(crate) fn next_binding_id() -> u64 {
        NEXT_BINDING_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Inspects bytes, revisions, tokens, baselines, blocks, and pending IDs
    /// without invoking recovery or consuming any fault.
    #[cfg(feature = "test-controls")]
    #[doc(hidden)]
    pub fn inspect_unconditional(&self) -> Result<StoreInspection, StorageError> {
        let state = self.log.lock()?;
        Ok(StoreInspection {
            snapshot: self.log.snapshot(&state),
            accepted: state.accepted.as_ref().map(|accepted| AcceptedInspection {
                token: accepted.token.clone(),
                baseline: accepted.baseline.clone(),
            }),
            binding: state.binding.as_ref().map(|binding| BindingInspection {
                id: binding.id,
                remote_id: binding.remote.id(),
            }),
            blocked: state.blocked,
            unsettled: state
                .unsettled
                .as_ref()
                .map(|unsettled| UnsettledInspection {
                    attempt: unsettled.attempt,
                    binding_id: unsettled.binding_id,
                    remote_id: unsettled.remote.id(),
                    expected: unsettled.expected.clone(),
                    outgoing: unsettled.outgoing.clone(),
                }),
            acceptance_generation: state.acceptance_generation,
            active_attempt: state.active_attempt,
            counters: state.counters,
            #[cfg(feature = "test-controls")]
            operation_log: state.operation_log.clone(),
        })
    }
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> MemorySession<'a> {
    pub(crate) fn record(&mut self, operation: StoreOperation) {
        #[cfg(feature = "test-controls")]
        self.state.operation_log.push(operation);
        #[cfg(not(feature = "test-controls"))]
        let _ = operation;
    }

    pub(crate) fn binding_id(&self) -> Option<u64> {
        self.state.binding.as_ref().map(|binding| binding.id)
    }

    pub(crate) fn clear_unsettled(&mut self) {
        self.state.unsettled = None;
    }

    pub(crate) fn block(&mut self, kind: ErrorKind) {
        self.state.blocked = Some(kind);
        self.state.stage = None;
    }

    /// Accepted state has its own generation and never depends on a local
    /// revision change. Rebinding is the only route that clears the baseline.
    pub(crate) fn accept(&mut self, token: RemoteToken, baseline: Vec<Envelope>) -> u64 {
        self.state.accepted = Some(AcceptedState { token, baseline });
        self.state.acceptance_generation += 1;
        self.state.stage = None;
        self.state.acceptance_generation
    }

    fn check_acceptance(
        &self,
        acceptance: &Acceptance<LogRevision, RemoteToken, u64>,
    ) -> Result<(), StageError> {
        let Some(StageState::Acceptance(pinned)) = &self.state.stage else {
            return Err(stale_capability().into());
        };
        if pinned.store_id != acceptance.store_id
            || pinned.binding_id != acceptance.binding_id
            || pinned.attempt != acceptance.attempt
            || pinned.revision != acceptance.revision
            || pinned.acceptance_generation != acceptance.acceptance_generation
            || pinned.validation != acceptance.validation
            || self.state.binding.as_ref().map(|binding| binding.id) != Some(acceptance.binding_id)
            || self.state.active_attempt != Some(acceptance.attempt)
            || self.store.log.revision(&self.state) != acceptance.revision
            || self.state.acceptance_generation != acceptance.acceptance_generation
        {
            return Err(stale_capability().into());
        }
        Ok(())
    }

    fn check_ready(
        &self,
        ready: &ReadyToPush<LogRevision, RemoteToken, u64>,
    ) -> Result<(), StageError> {
        let Some(StageState::Ready(pinned)) = &self.state.stage else {
            return Err(stale_capability().into());
        };
        if pinned.store_id != ready.store_id
            || pinned.binding_id != ready.binding_id
            || pinned.attempt != ready.attempt
            || pinned.revision != ready.revision
            || pinned.acceptance_generation != ready.acceptance_generation
            || pinned.expected != ready.expected
            || pinned.outgoing != ready.outgoing
            || self.state.binding.as_ref().map(|binding| binding.id) != Some(ready.binding_id)
            || self.state.active_attempt != Some(ready.attempt)
            || self.store.log.revision(&self.state) != ready.revision
            || self.state.acceptance_generation != ready.acceptance_generation
        {
            return Err(stale_capability().into());
        }
        Ok(())
    }

    fn pin_acceptance(
        &mut self,
        attempt: u64,
        fetched: Fetched<RemoteToken>,
    ) -> Result<(), StageError> {
        let binding_id = self.binding_id().ok_or_else(stale_capability)?;
        let local = self.store.log.snapshot(&self.state);
        let delta = delta_against(&local.events, fetched.events());
        let validation = ValidationSnapshot::new(local.clone(), fetched, delta);
        self.state.stage = Some(StageState::Acceptance(PinnedAcceptance {
            store_id: self.store.log.store_id,
            binding_id,
            attempt,
            revision: local.revision,
            acceptance_generation: self.state.acceptance_generation,
            validation,
        }));
        Ok(())
    }

    fn pin_ready(
        &mut self,
        attempt: u64,
        revision: LogRevision,
        acceptance_generation: u64,
        expected: ExpectedRemote<RemoteToken>,
        outgoing: Vec<Envelope>,
    ) -> Result<(), StageError> {
        let binding_id = self.binding_id().ok_or_else(stale_capability)?;
        self.state.stage = Some(StageState::Ready(PinnedReady {
            store_id: self.store.log.store_id,
            binding_id,
            attempt,
            revision,
            acceptance_generation,
            expected,
            outgoing,
        }));
        Ok(())
    }

    fn append_local(
        &mut self,
        revision: &LogRevision,
        events: &[Envelope],
    ) -> Result<AppendReport, StorageError> {
        // Memory's only recoverable item is network reconciliation. Local work
        // remains available on observation errors and while blocked.
        let _ = self.recover();
        self.record(StoreOperation::Append);
        self.state.counters.appends += 1;
        self.store
            .log
            .append_locked(&mut self.state, revision, events)
    }

    fn parse_fetched(bytes: &[Vec<u8>]) -> Result<Vec<Envelope>, StorageError> {
        let mut events: Vec<Envelope> = Vec::new();
        for raw in bytes {
            let event = Envelope::from_canonical_bytes(raw)?;
            if events.iter().any(|item| item.id() == event.id()) {
                return Err(StorageError::new(
                    ErrorKind::InvalidData,
                    format!("remote event {} occurs more than once", event.id()),
                ));
            }
            events.push(event);
        }
        Ok(events)
    }
}

impl Drop for MemorySession<'_> {
    fn drop(&mut self) {
        self.state.active_attempt = None;
        self.state.stage = None;
    }
}

impl AdapterSession<MemoryStore> for MemorySession<'_> {
    fn provenance(&self) -> Result<Provenance, StageError> {
        Ok(Provenance::new(
            self.store.log.store_id,
            self.binding_id(),
            self.state.acceptance_generation,
        ))
    }

    fn begin_attempt(&mut self) -> Result<u64, StageError> {
        self.state.next_attempt += 1;
        let attempt = self.state.next_attempt;
        self.state.active_attempt = Some(attempt);
        self.state.stage = None;
        Ok(attempt)
    }

    fn load(&mut self) -> Result<LogSnapshot, StageError> {
        if self.in_sync {
            self.recover_stage()?;
        } else {
            let _ = self.recover();
        }
        self.record(StoreOperation::Load);
        self.state.counters.loads += 1;
        Ok(self.store.log.load_locked(&self.state)?)
    }

    fn fetch(
        &mut self,
        revision: &LogRevision,
        attempt: &u64,
    ) -> Result<Fetched<RemoteToken>, StageError> {
        self.recover_stage()?;
        self.record(StoreOperation::Fetch);
        self.state.counters.fetches += 1;
        if self.state.active_attempt != Some(*attempt) {
            return Err(stale_capability().into());
        }
        if let Some(blocked) = self.state.blocked {
            return Err(blocked_error(blocked).into());
        }
        let remote = self
            .state
            .binding
            .as_ref()
            .map(|binding| binding.remote.clone())
            .ok_or_else(stale_capability)?;

        // The block check above is deliberately before this first contact.
        let observed = remote.observe()?;
        if observed.is_none() && self.state.accepted.is_some() {
            self.block(ErrorKind::RemoteRewritten);
            return Err(StorageError::new(
                ErrorKind::RemoteRewritten,
                "the accepted remote state disappeared",
            )
            .into());
        }
        if self.store.log.revision(&self.state) != *revision {
            return Err(StorageError::new(ErrorKind::StaleLog, "the log revision is stale").into());
        }

        let fetched = match observed {
            None => Fetched::new(ExpectedRemote::Absent, Vec::new()),
            Some(observed) => {
                let events = Self::parse_fetched(observed.event_bytes())?;
                if let Some(accepted) = &self.state.accepted {
                    if !contains_envelopes(&events, &accepted.baseline) {
                        self.block(ErrorKind::RemoteRewritten);
                        return Err(StorageError::new(
                            ErrorKind::RemoteRewritten,
                            "an accepted event is missing or changed",
                        )
                        .into());
                    }
                }
                complete_set(&events)?;
                check_group_match(&self.state.events, &events).inspect_err(|error| {
                    if error.kind() == ErrorKind::GroupMismatch {
                        self.block(ErrorKind::GroupMismatch);
                    }
                })?;
                Fetched::new(ExpectedRemote::Present(observed.token().clone()), events)
            }
        };
        self.pin_acceptance(*attempt, fetched.clone())?;
        Ok(fetched)
    }

    fn integrate(
        &mut self,
        acceptance: Acceptance<LogRevision, RemoteToken, u64>,
    ) -> Result<IntegrationReport<LogRevision>, StageError> {
        self.recover_stage()?;
        self.record(StoreOperation::Integrate);
        self.state.counters.integrations += 1;
        self.check_acceptance(&acceptance)?;
        let validation = acceptance.validation.clone();
        let ExpectedRemote::Present(token) = validation.fetched().expected() else {
            return Err(stale_capability().into());
        };
        let (outgoing, added) =
            union_events(validation.local_events(), validation.fetched().events())?;
        let token = token.clone();
        let baseline = validation.fetched().events().to_vec();
        let expected = validation.fetched().expected().clone();

        // All checks and staging precede this single critical-section commit.
        if added != 0 {
            self.state.revision += 1;
            self.state.events = outgoing.clone();
        }
        let revision = self.store.log.revision(&self.state);
        let generation = self.accept(token, baseline);
        self.pin_ready(
            acceptance.attempt,
            revision.clone(),
            generation,
            expected,
            outgoing,
        )?;
        Ok(IntegrationReport::new(revision, generation, added))
    }

    fn prepare_publication(
        &mut self,
        acceptance: Acceptance<LogRevision, RemoteToken, u64>,
    ) -> Result<IntegrationReport<LogRevision>, StageError> {
        self.recover_stage()?;
        self.record(StoreOperation::Publish);
        self.state.counters.publications += 1;
        self.check_acceptance(&acceptance)?;
        if !acceptance.validation.fetched().is_absent()
            || acceptance.validation.local_events().is_empty()
        {
            return Err(stale_capability().into());
        }
        let revision = self.store.log.revision(&self.state);
        let generation = self.state.acceptance_generation;
        let outgoing = acceptance.validation.local_events().to_vec();
        self.pin_ready(
            acceptance.attempt,
            revision.clone(),
            generation,
            ExpectedRemote::Absent,
            outgoing,
        )?;
        Ok(IntegrationReport::new(revision, generation, 0))
    }

    fn push(
        &mut self,
        ready: ReadyToPush<LogRevision, RemoteToken, u64>,
    ) -> Result<(), StageError> {
        self.recover_stage()?;
        self.record(StoreOperation::Push);
        self.state.counters.pushes += 1;
        self.check_ready(&ready)?;

        if self
            .state
            .accepted
            .as_ref()
            .is_some_and(|accepted| contains_envelopes(&accepted.baseline, &ready.outgoing))
        {
            self.state.stage = None;
            return Ok(());
        }

        let binding = self
            .state
            .binding
            .as_ref()
            .cloned()
            .ok_or_else(stale_capability)?;
        self.state.unsettled = Some(UnsettledPush {
            attempt: ready.attempt,
            binding_id: binding.id,
            remote: binding.remote.clone(),
            expected: ready.expected.clone(),
            outgoing: ready.outgoing.clone(),
        });
        let write = binding.remote.write(&ready.expected, &ready.outgoing);
        match write {
            Ok(token) => {
                self.clear_unsettled();
                self.accept(token, ready.outgoing.clone());
                Ok(())
            }
            Err(WriteFailure::Moved) => {
                self.clear_unsettled();
                self.state.counters.movements += 1;
                self.state.stage = None;
                Err(StageError::RemoteMoved)
            }
            Err(WriteFailure::Rejected(error)) => {
                self.clear_unsettled();
                self.state.stage = None;
                Err(error.into())
            }
            Err(WriteFailure::Unsettled) => {
                self.state.stage = None;
                match self.reconcile_unsettled() {
                    Ok(ReconcileOutcome::Settled) => Ok(()),
                    Ok(ReconcileOutcome::DidNotHold) => {
                        self.state.counters.movements += 1;
                        Err(StageError::DidNotHold)
                    }
                    Err(error) => Err(error.into()),
                }
            }
        }
    }
}

impl SyncAdapter for MemoryStore {
    type Revision = LogRevision;
    type Token = RemoteToken;
    type StageState = u64;
    type Session<'a> = MemorySession<'a>;

    fn acquire(
        &self,
        _access: AdapterAccess<MemoryStore>,
    ) -> Result<Self::Session<'_>, StorageError> {
        self.session(false)
    }

    fn acquire_sync(
        &self,
        _access: AdapterAccess<MemoryStore>,
    ) -> Result<Self::Session<'_>, StorageError> {
        self.session(true)
    }
}

impl EventLog for MemoryStore {
    type Revision = LogRevision;

    fn load(&self) -> Result<LogSnapshot, StorageError> {
        let mut session = self.session(false)?;
        match session.load() {
            Ok(snapshot) => Ok(snapshot),
            Err(StageError::Storage(error)) => Err(error),
            Err(_) => Err(StorageError::new(
                ErrorKind::Io,
                "local load unexpectedly entered a sync movement path",
            )),
        }
    }

    fn append(
        &self,
        revision: &LogRevision,
        events: &[Envelope],
    ) -> Result<AppendReport, StorageError> {
        let mut session = self.session(false)?;
        session.append_local(revision, events)
    }
}

#[cfg(all(test, feature = "test-controls"))]
mod tests {
    use super::*;
    use crate::contract_tests::{event, group_created, EVENT_A, EVENT_B, EVENT_C};
    use crate::exchange::delta_against;

    fn append(store: &MemoryStore, events: &[Envelope]) {
        let revision = store.load().unwrap().revision;
        store.append(&revision, events).unwrap();
    }

    fn acceptance(
        session: &MemorySession<'_>,
        attempt: u64,
        loaded: LogSnapshot,
        fetched: Fetched<RemoteToken>,
    ) -> Acceptance<LogRevision, RemoteToken, u64> {
        let delta = delta_against(&loaded.events, fetched.events());
        let validation = ValidationSnapshot::new(loaded, fetched, delta);
        Acceptance::new(session.provenance().unwrap(), attempt, validation)
    }

    fn ready(
        session: &MemorySession<'_>,
        attempt: u64,
        report: &IntegrationReport<LogRevision>,
        expected: ExpectedRemote<RemoteToken>,
        outgoing: &[Envelope],
    ) -> ReadyToPush<LogRevision, RemoteToken, u64> {
        ReadyToPush::new(
            session.store.log.store_id,
            session.binding_id().unwrap(),
            attempt,
            report.revision.clone(),
            report.acceptance_generation,
            expected,
            outgoing.to_vec(),
        )
    }

    fn accepted_parts(session: &MemorySession<'_>) -> Option<(RemoteToken, Vec<Envelope>)> {
        session
            .state
            .accepted
            .as_ref()
            .map(|accepted| (accepted.token.clone(), accepted.baseline.clone()))
    }

    fn assert_acceptance_pinned(session: &MemorySession<'_>, attempt: u64) {
        let revision = session.store.log.revision(&session.state);
        match &session.state.stage {
            Some(StageState::Acceptance(pinned)) => {
                assert_eq!(pinned.attempt, attempt);
                assert_eq!(pinned.revision, revision);
                assert_eq!(
                    pinned.acceptance_generation,
                    session.state.acceptance_generation
                );
                assert_eq!(session.state.active_attempt, Some(attempt));
            }
            other => panic!("expected a pinned Acceptance, got {other:?}"),
        }
    }

    fn assert_ready_pinned(session: &MemorySession<'_>, attempt: u64) {
        let revision = session.store.log.revision(&session.state);
        match &session.state.stage {
            Some(StageState::Ready(pinned)) => {
                assert_eq!(pinned.attempt, attempt);
                assert_eq!(pinned.revision, revision);
                assert_eq!(
                    pinned.acceptance_generation,
                    session.state.acceptance_generation
                );
                assert_eq!(session.state.active_attempt, Some(attempt));
            }
            other => panic!("expected a pinned ReadyToPush, got {other:?}"),
        }
    }

    fn pin_fresh_acceptance(session: &mut MemorySession<'_>, attempt: u64) {
        let loaded = session.load().unwrap();
        let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
        let fresh = acceptance(session, attempt, loaded, fetched);
        session.check_acceptance(&fresh).unwrap();
        assert_acceptance_pinned(session, attempt);
    }

    fn pin_fresh_ready(session: &mut MemorySession<'_>) -> u64 {
        let attempt = session.begin_attempt().unwrap();
        let loaded = session.load().unwrap();
        let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
        let outgoing = union_events(&loaded.events, fetched.events()).unwrap().0;
        let capability = acceptance(session, attempt, loaded, fetched.clone());
        let report = session.integrate(capability).unwrap();
        let fresh = ready(
            session,
            attempt,
            &report,
            fetched.expected().clone(),
            &outgoing,
        );
        session.check_ready(&fresh).unwrap();
        assert_ready_pinned(session, attempt);
        attempt
    }

    fn inject_unsettled(
        session: &mut MemorySession<'_>,
        attempt: u64,
        expected: ExpectedRemote<RemoteToken>,
        outgoing: Vec<Envelope>,
    ) {
        let (binding_id, remote) = {
            let binding = session.state.binding.as_ref().unwrap();
            (binding.id, binding.remote.clone())
        };
        session.state.unsettled = Some(UnsettledPush {
            attempt,
            binding_id,
            remote,
            expected,
            outgoing,
        });
    }

    fn assert_stale<T: std::fmt::Debug>(result: Result<T, StageError>) {
        match result {
            Err(StageError::Storage(error)) => assert_eq!(error.kind(), ErrorKind::StaleLog),
            other => panic!("expected stale capability, got {other:?}"),
        }
    }

    fn assert_observation<T: std::fmt::Debug>(result: Result<T, StageError>, cause: &StorageError) {
        match result {
            Err(StageError::Storage(error)) => assert_eq!(&error, cause),
            other => panic!("expected original observation error, got {other:?}"),
        }
    }

    fn setup_unsettled() -> (MemoryStore, MemoryRemote) {
        let remote = MemoryRemote::new();
        let store = MemoryStore::bound(&remote).unwrap();
        append(&store, &[group_created(EVENT_A)]);
        remote.lose_next_write_reply(Vec::new()).unwrap();
        remote
            .fail_observation_after_successes(
                1,
                StorageError::new(ErrorKind::Network, "setup observation"),
            )
            .unwrap();
        let result = store.sync(|_| Ok::<(), String>(()));
        assert_eq!(result.storage_error().unwrap().kind(), ErrorKind::Network);
        assert!(store.inspect_unconditional().unwrap().unsettled.is_some());
        (store, remote)
    }

    #[test]
    fn cases_33_and_34_stale_fetch_checks_revision_before_empty_returns() {
        for present_empty in [false, true] {
            let remote = MemoryRemote::new();
            if present_empty {
                remote.seed(&[]).unwrap();
            }
            let store = MemoryStore::bound(&remote).unwrap();
            append(&store, &[group_created(EVENT_A)]);
            let old_revision = store.load().unwrap().revision;
            append(&store, &[event(EVENT_B, "entity.added", &[])]);
            let mut session = store.session(true).unwrap();
            let attempt = session.begin_attempt().unwrap();
            let error = session.fetch(&old_revision, &attempt).unwrap_err();
            match error {
                StageError::Storage(error) => assert_eq!(error.kind(), ErrorKind::StaleLog),
                other => panic!("stale fetch became a movement retry: {other:?}"),
            }
            assert_eq!(remote.counters().unwrap().observations, 1);
            assert_eq!(remote.counters().unwrap().writes, 0);
        }
    }

    #[test]
    fn case_33_stale_integration_is_not_a_movement_retry() {
        let remote = MemoryRemote::new();
        let created = group_created(EVENT_A);
        remote
            .seed(&[created.clone(), event(EVENT_B, "entity.added", &[])])
            .unwrap();
        let store = MemoryStore::bound(&remote).unwrap();
        append(&store, &[created]);
        let mut session = store.session(true).unwrap();
        let attempt = session.begin_attempt().unwrap();
        let loaded = session.load().unwrap();
        let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
        let capability = acceptance(&session, attempt, loaded.clone(), fetched);
        session
            .store
            .log
            .append_locked(
                &mut session.state,
                &loaded.revision,
                &[event(EVENT_C, "entity.added", &[])],
            )
            .unwrap();
        let before = session.store.log.snapshot(&session.state);
        assert_stale(session.integrate(capability));
        assert_eq!(session.store.log.snapshot(&session.state), before);
        assert!(session.state.accepted.is_none());
        assert_eq!(remote.counters().unwrap().writes, 0);
    }

    #[test]
    fn acceptance_replay_fails_after_acceptance_advances_with_unchanged_revision() {
        let remote = MemoryRemote::new();
        let created = group_created(EVENT_A);
        remote.seed(std::slice::from_ref(&created)).unwrap();
        let store = MemoryStore::bound(&remote).unwrap();
        append(&store, &[created]);
        let mut session = store.session(true).unwrap();
        let attempt = session.begin_attempt().unwrap();
        let loaded = session.load().unwrap();
        let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
        let valid = acceptance(&session, attempt, loaded.clone(), fetched.clone());
        let stale = acceptance(&session, attempt, loaded.clone(), fetched);
        let revision = loaded.revision;
        let generation = session.state.acceptance_generation;
        let report = session.integrate(valid).unwrap();
        assert_eq!(report.added, 0);
        assert_eq!(report.revision, revision);
        assert!(report.acceptance_generation > generation);

        pin_fresh_acceptance(&mut session, attempt);
        assert_stale(session.integrate(stale));
        assert_acceptance_pinned(&session, attempt);
        assert_eq!(session.store.log.revision(&session.state), revision);
        assert_eq!(remote.counters().unwrap().writes, 0);
    }

    #[test]
    fn push_replay_fails_after_acceptance_advances_with_unchanged_revision() {
        let remote = MemoryRemote::new();
        let created = group_created(EVENT_A);
        remote.seed(std::slice::from_ref(&created)).unwrap();
        let store = MemoryStore::bound(&remote).unwrap();
        append(&store, &[created, event(EVENT_B, "entity.added", &[])]);
        let mut session = store.session(true).unwrap();
        let attempt = session.begin_attempt().unwrap();
        let loaded = session.load().unwrap();
        let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
        let capability = acceptance(&session, attempt, loaded.clone(), fetched.clone());
        let report = session.integrate(capability).unwrap();
        assert_eq!(report.added, 0);
        let outgoing = union_events(&loaded.events, fetched.events()).unwrap().0;
        let valid = ready(
            &session,
            attempt,
            &report,
            fetched.expected().clone(),
            &outgoing,
        );
        let stale = ready(
            &session,
            attempt,
            &report,
            fetched.expected().clone(),
            &outgoing,
        );
        let revision = report.revision.clone();
        session.push(valid).unwrap();
        assert_eq!(session.store.log.revision(&session.state), revision);
        assert_eq!(remote.counters().unwrap().writes, 1);

        let fresh_attempt = pin_fresh_ready(&mut session);
        assert_ne!(fresh_attempt, attempt);
        assert_stale(session.push(stale));
        assert_ready_pinned(&session, fresh_attempt);
        assert_eq!(session.store.log.revision(&session.state), revision);
        assert_eq!(remote.counters().unwrap().writes, 1);
    }

    #[test]
    fn present_empty_stale_integration_and_absent_publication_replay_are_rejected() {
        let remote = MemoryRemote::new();
        remote.seed(&[]).unwrap();
        let store = MemoryStore::bound(&remote).unwrap();
        append(&store, &[group_created(EVENT_A)]);
        let mut session = store.session(true).unwrap();
        let attempt = session.begin_attempt().unwrap();
        let loaded = session.load().unwrap();
        let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
        let valid = acceptance(&session, attempt, loaded.clone(), fetched.clone());
        let stale = acceptance(&session, attempt, loaded.clone(), fetched);
        let revision = loaded.revision.clone();
        let report = session.integrate(valid).unwrap();
        assert_eq!(report.added, 0);
        pin_fresh_acceptance(&mut session, attempt);
        assert_stale(session.integrate(stale));
        assert_acceptance_pinned(&session, attempt);
        assert_eq!(session.store.log.revision(&session.state), revision);
        assert_eq!(remote.counters().unwrap().writes, 0);
        drop(session);

        let absent = MemoryRemote::new();
        let store = MemoryStore::bound(&absent).unwrap();
        append(&store, &[group_created(EVENT_A)]);
        let mut session = store.session(true).unwrap();
        let attempt = session.begin_attempt().unwrap();
        let loaded = session.load().unwrap();
        let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
        assert!(fetched.is_absent());
        let capability = acceptance(&session, attempt, loaded.clone(), fetched);
        let report = session.prepare_publication(capability).unwrap();
        let stale_retry = ready(
            &session,
            attempt,
            &report,
            ExpectedRemote::Absent,
            &loaded.events,
        );
        let stale_rebind = ready(
            &session,
            attempt,
            &report,
            ExpectedRemote::Absent,
            &loaded.events,
        );
        let stale_cross_store = ready(
            &session,
            attempt,
            &report,
            ExpectedRemote::Absent,
            &loaded.events,
        );
        let revision = loaded.revision.clone();
        drop(session);

        absent.seed(&[group_created(EVENT_A)]).unwrap();
        let mut session = store.session(true).unwrap();
        pin_fresh_ready(&mut session);
        assert_stale(session.push(stale_retry));
        assert_eq!(session.store.log.revision(&session.state), revision);
        assert_eq!(absent.counters().unwrap().writes, 0);
        drop(session);

        store.bind(&absent).unwrap();
        let mut session = store.session(true).unwrap();
        pin_fresh_ready(&mut session);
        assert_stale(session.push(stale_rebind));
        assert_eq!(session.store.log.revision(&session.state), revision);
        assert_eq!(absent.counters().unwrap().writes, 0);
        drop(session);

        let other_remote = MemoryRemote::new();
        other_remote.seed(&[group_created(EVENT_A)]).unwrap();
        let other = MemoryStore::bound(&other_remote).unwrap();
        append(&other, &[group_created(EVENT_A)]);
        let other_revision = other.load().unwrap().revision;
        let mut other_session = other.session(true).unwrap();
        pin_fresh_ready(&mut other_session);
        assert_stale(other_session.push(stale_cross_store));
        assert_eq!(
            other_session.store.log.revision(&other_session.state),
            other_revision
        );
        assert_eq!(other_remote.counters().unwrap().writes, 0);
    }

    #[test]
    fn stale_handles_fail_after_same_and_different_endpoint_rebind() {
        for same_endpoint in [true, false] {
            let first = MemoryRemote::new();
            let second = MemoryRemote::new();
            let created = group_created(EVENT_A);
            first.seed(std::slice::from_ref(&created)).unwrap();
            let store = MemoryStore::bound(&first).unwrap();
            append(&store, &[created]);
            let target = if same_endpoint { &first } else { &second };
            let revision = store.load().unwrap().revision;

            let mut session = store.session(true).unwrap();
            let attempt = session.begin_attempt().unwrap();
            let loaded = session.load().unwrap();
            let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
            let stale = acceptance(&session, attempt, loaded, fetched);
            drop(session);
            store.bind(target).unwrap();
            target.seed(&[group_created(EVENT_A)]).unwrap();
            let mut session = store.session(true).unwrap();
            let attempt = session.begin_attempt().unwrap();
            pin_fresh_acceptance(&mut session, attempt);
            assert_stale(session.integrate(stale));
            assert_acceptance_pinned(&session, attempt);
            assert_eq!(session.store.log.revision(&session.state), revision);
            assert_eq!(target.counters().unwrap().writes, 0);
            drop(session);

            let mut session = store.session(true).unwrap();
            let attempt = session.begin_attempt().unwrap();
            let loaded = session.load().unwrap();
            let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
            let capability = acceptance(&session, attempt, loaded.clone(), fetched.clone());
            let report = session.integrate(capability).unwrap();
            let outgoing = union_events(&loaded.events, fetched.events()).unwrap().0;
            let stale = ready(
                &session,
                attempt,
                &report,
                fetched.expected().clone(),
                &outgoing,
            );
            drop(session);
            store.bind(target).unwrap();
            let mut session = store.session(true).unwrap();
            let fresh_attempt = pin_fresh_ready(&mut session);
            assert_stale(session.push(stale));
            assert_ready_pinned(&session, fresh_attempt);
            assert_eq!(session.store.log.revision(&session.state), revision);
            assert_eq!(target.counters().unwrap().writes, 0);
        }
    }

    #[test]
    fn stale_handles_fail_across_stores_and_superseded_retries() {
        let remote_a = MemoryRemote::new();
        let remote_b = MemoryRemote::new();
        let created = group_created(EVENT_A);
        remote_a.seed(std::slice::from_ref(&created)).unwrap();
        remote_b.seed(std::slice::from_ref(&created)).unwrap();
        let a = MemoryStore::bound(&remote_a).unwrap();
        let b = MemoryStore::bound(&remote_b).unwrap();
        append(&a, std::slice::from_ref(&created));
        append(&b, &[created]);

        let mut session_a = a.session(true).unwrap();
        let attempt = session_a.begin_attempt().unwrap();
        let loaded = session_a.load().unwrap();
        let fetched = session_a.fetch(&loaded.revision, &attempt).unwrap();
        let cross_store = acceptance(&session_a, attempt, loaded.clone(), fetched.clone());
        let retry = acceptance(&session_a, attempt, loaded.clone(), fetched.clone());
        let capability = acceptance(&session_a, attempt, loaded.clone(), fetched.clone());
        let revision = loaded.revision.clone();
        let report = session_a.integrate(capability).unwrap();
        let outgoing = union_events(&loaded.events, fetched.events()).unwrap().0;
        let old_ready = ready(
            &session_a,
            attempt,
            &report,
            fetched.expected().clone(),
            &outgoing,
        );

        pin_fresh_acceptance(&mut session_a, attempt);
        assert_stale(session_a.integrate(retry));
        assert_acceptance_pinned(&session_a, attempt);
        let fresh_attempt = pin_fresh_ready(&mut session_a);
        assert_stale(session_a.push(old_ready));
        assert_ready_pinned(&session_a, fresh_attempt);
        assert_eq!(session_a.store.log.revision(&session_a.state), revision);
        assert_eq!(remote_a.counters().unwrap().writes, 0);
        drop(session_a);

        let mut session_b = b.session(true).unwrap();
        let attempt_b = session_b.begin_attempt().unwrap();
        let loaded_b = session_b.load().unwrap();
        session_b.fetch(&loaded_b.revision, &attempt_b).unwrap();
        assert_acceptance_pinned(&session_b, attempt_b);
        let before = session_b.store.log.snapshot(&session_b.state);
        assert_stale(session_b.integrate(cross_store));
        assert_acceptance_pinned(&session_b, attempt_b);
        assert_eq!(session_b.store.log.snapshot(&session_b.state), before);
        assert!(session_b.state.accepted.is_none());
        assert_eq!(remote_b.counters().unwrap().writes, 0);
    }

    enum RecoveryCapability {
        Acceptance(Acceptance<LogRevision, RemoteToken, u64>),
        Ready(ReadyToPush<LogRevision, RemoteToken, u64>),
    }

    #[test]
    fn recovery_precedes_all_five_operation_entries_and_is_nonrecursive() {
        for operation in ["load", "append", "fetch", "integrate", "push"] {
            for fault in [false, true] {
                let (store, remote) = if matches!(operation, "integrate" | "push") {
                    let remote = MemoryRemote::new();
                    let created = group_created(EVENT_A);
                    if operation == "integrate" {
                        remote
                            .seed(&[created.clone(), event(EVENT_C, "entity.added", &[])])
                            .unwrap();
                    } else {
                        remote.seed(std::slice::from_ref(&created)).unwrap();
                    }
                    let store = MemoryStore::bound(&remote).unwrap();
                    if operation == "push" {
                        append(&store, &[created, event(EVENT_B, "entity.added", &[])]);
                    } else {
                        append(&store, &[created]);
                    }
                    (store, remote)
                } else {
                    setup_unsettled()
                };
                let mut session = store
                    .session(matches!(operation, "fetch" | "integrate" | "push"))
                    .unwrap();
                let mut attempt = 0;
                let mut capability = None;

                match operation {
                    "load" | "append" => {}
                    "fetch" => {
                        attempt = session.begin_attempt().unwrap();
                    }
                    "integrate" => {
                        attempt = session.begin_attempt().unwrap();
                        let loaded = session.load().unwrap();
                        let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
                        let outgoing = union_events(&loaded.events, fetched.events()).unwrap().0;
                        let valid = acceptance(&session, attempt, loaded, fetched.clone());
                        inject_unsettled(
                            &mut session,
                            attempt,
                            fetched.expected().clone(),
                            outgoing,
                        );
                        session.check_acceptance(&valid).unwrap();
                        assert_acceptance_pinned(&session, attempt);
                        capability = Some(RecoveryCapability::Acceptance(valid));
                    }
                    "push" => {
                        attempt = session.begin_attempt().unwrap();
                        let loaded = session.load().unwrap();
                        let fetched = session.fetch(&loaded.revision, &attempt).unwrap();
                        let valid = acceptance(&session, attempt, loaded.clone(), fetched.clone());
                        let report = session.integrate(valid).unwrap();
                        assert_eq!(report.added, 0);
                        let outgoing = union_events(&loaded.events, fetched.events()).unwrap().0;
                        let valid = ready(
                            &session,
                            attempt,
                            &report,
                            fetched.expected().clone(),
                            &outgoing,
                        );
                        remote.seed(&outgoing).unwrap();
                        inject_unsettled(
                            &mut session,
                            attempt,
                            fetched.expected().clone(),
                            outgoing.clone(),
                        );
                        session.check_ready(&valid).unwrap();
                        assert_ready_pinned(&session, attempt);
                        capability = Some(RecoveryCapability::Ready(valid));
                    }
                    _ => unreachable!(),
                }

                let cause = StorageError::new(
                    ErrorKind::HostKeyChanged,
                    format!("{operation} fault={fault}"),
                );
                if fault {
                    remote.fail_next_observation(cause.clone()).unwrap();
                }
                let before = session.store.log.snapshot(&session.state);
                let before_accepted = accepted_parts(&session);
                let before_generation = session.state.acceptance_generation;
                let before_attempt = session.state.unsettled.as_ref().unwrap().attempt;
                let recovery_outgoing = session.state.unsettled.as_ref().unwrap().outgoing.clone();
                let before_counters = session.state.counters;
                let log_len = session.state.operation_log.len();
                let observations = remote.counters().unwrap().observations;
                let writes = remote.counters().unwrap().writes;
                let remote_before = remote.inspect_unconditional().unwrap();

                match operation {
                    "load" => {
                        session.load().unwrap();
                    }
                    "append" => {
                        let report = session
                            .append_local(&before.revision, &[event(EVENT_B, "entity.added", &[])])
                            .unwrap();
                        assert_eq!(report.added, 1);
                    }
                    "fetch" => {
                        let result = session.fetch(&before.revision, &attempt);
                        if fault {
                            assert_observation(result, &cause);
                        } else {
                            result.unwrap();
                        }
                    }
                    "integrate" => {
                        let Some(RecoveryCapability::Acceptance(valid)) = capability else {
                            panic!("missing valid Acceptance");
                        };
                        let result = session.integrate(valid);
                        if fault {
                            assert_observation(result, &cause);
                        } else {
                            assert_stale(result);
                        }
                    }
                    "push" => {
                        let Some(RecoveryCapability::Ready(valid)) = capability else {
                            panic!("missing valid ReadyToPush");
                        };
                        let result = session.push(valid);
                        if fault {
                            assert_observation(result, &cause);
                        } else {
                            assert_stale(result);
                        }
                    }
                    _ => unreachable!(),
                }

                let expected: &[StoreOperation] = match (operation, fault) {
                    ("load", _) => &[StoreOperation::Recover, StoreOperation::Load],
                    ("append", _) => &[StoreOperation::Recover, StoreOperation::Append],
                    ("fetch", true) => &[StoreOperation::Recover],
                    ("fetch", false) => &[StoreOperation::Recover, StoreOperation::Fetch],
                    ("integrate", true) => &[StoreOperation::Recover],
                    ("integrate", false) => &[StoreOperation::Recover, StoreOperation::Integrate],
                    ("push", true) => &[StoreOperation::Recover],
                    ("push", false) => &[StoreOperation::Recover, StoreOperation::Push],
                    _ => unreachable!(),
                };
                assert_eq!(
                    &session.state.operation_log[log_len..],
                    expected,
                    "wrong ordered stages for {operation}, fault={fault}"
                );
                assert_eq!(
                    session.state.counters.recoveries,
                    before_counters.recoveries + 1
                );
                assert_eq!(
                    remote.counters().unwrap().observations,
                    observations + 1 + usize::from(!fault && operation == "fetch")
                );
                assert_eq!(remote.counters().unwrap().writes, writes);
                assert_eq!(remote.inspect_unconditional().unwrap(), remote_before);
                assert_eq!(remote.pending_faults().unwrap(), 0);

                let after = session.store.log.snapshot(&session.state);
                if operation == "append" {
                    assert_ne!(after.revision, before.revision);
                    assert_eq!(after.events.len(), before.events.len() + 1);
                    assert!(after.events.iter().any(|event| event.id() == EVENT_B));
                } else {
                    assert_eq!(after.revision, before.revision);
                    assert_eq!(after.events, before.events);
                }

                if fault {
                    assert_eq!(
                        session.state.unsettled.as_ref().unwrap().attempt,
                        before_attempt
                    );
                    assert_eq!(session.state.acceptance_generation, before_generation);
                    assert_eq!(accepted_parts(&session), before_accepted);
                    match operation {
                        "integrate" => assert_acceptance_pinned(&session, attempt),
                        "push" => assert_ready_pinned(&session, attempt),
                        _ => assert!(session.state.stage.is_none()),
                    }
                } else {
                    assert!(session.state.unsettled.is_none());
                    assert_eq!(session.state.acceptance_generation, before_generation + 1);
                    let (token, baseline) = accepted_parts(&session).unwrap();
                    assert_eq!(baseline, recovery_outgoing);
                    assert_eq!(token, remote_before.as_ref().unwrap().token().clone());
                    if operation == "fetch" {
                        assert_acceptance_pinned(&session, attempt);
                    } else {
                        assert!(session.state.stage.is_none());
                    }
                }
            }
        }
    }
}
