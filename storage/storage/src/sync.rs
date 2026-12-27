use crate::exchange::{
    delta_against, union_events, Acceptance, AdapterSession, ReadyToPush, StageError, SyncAdapter,
    ValidationSnapshot,
};
use crate::{ErrorKind, StorageError};

/// The host supplies its own core refusal type; storage does not erase it into
/// a storage error or impose a numerical resource limit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SyncFailure<R> {
    Storage(StorageError),
    Core(R),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncResult<R> {
    /// Actual events added to the local log, summed across movement restarts.
    pub integrated: usize,
    /// Delivery of every local event is confirmed.
    pub pushed: bool,
    pub failure: Option<SyncFailure<R>>,
}

impl<R> SyncResult<R> {
    fn success(integrated: usize) -> Self {
        Self {
            integrated,
            pushed: true,
            failure: None,
        }
    }

    fn storage(integrated: usize, error: StorageError) -> Self {
        Self {
            integrated,
            pushed: false,
            failure: Some(SyncFailure::Storage(error)),
        }
    }

    fn core(integrated: usize, refusal: R) -> Self {
        Self {
            integrated,
            pushed: false,
            failure: Some(SyncFailure::Core(refusal)),
        }
    }

    pub fn storage_error(&self) -> Option<&StorageError> {
        match &self.failure {
            Some(SyncFailure::Storage(error)) => Some(error),
            _ => None,
        }
    }

    pub fn core_refusal(&self) -> Option<&R> {
        match &self.failure {
            Some(SyncFailure::Core(refusal)) => Some(refusal),
            _ => None,
        }
    }
}

const MAX_RESTARTS: usize = 3;

enum AttemptOutcome<R> {
    Synced {
        integrated: usize,
    },
    Move {
        integrated: usize,
    },
    Failed {
        integrated: usize,
        result: SyncResult<R>,
    },
}

impl<R> AttemptOutcome<R> {
    fn failed(error: StorageError) -> Self {
        Self::Failed {
            integrated: 0,
            result: SyncResult::storage(0, error),
        }
    }

    fn stage(error: StageError) -> Self {
        match error {
            StageError::RemoteMoved | StageError::DidNotHold => Self::Move { integrated: 0 },
            StageError::Storage(error) => Self::failed(error),
        }
    }
}

/// Runs one exclusive coordinator session. Only this module constructs
/// acceptance and push capabilities, and only after the core accepts the exact
/// immutable input snapshot.
///
/// The callback runs while the store session is held and receives only shared
/// snapshots. It must not re-enter this store's load, append, bind, or sync
/// operations; doing so would violate the session's exclusive-stage contract.
pub fn sync<A, R>(
    adapter: &A,
    mut validate: impl FnMut(&ValidationSnapshot<A::Revision, A::Token>) -> Result<(), R>,
) -> SyncResult<R>
where
    A: SyncAdapter,
{
    let mut session = match adapter.acquire_sync(crate::exchange::AdapterAccess::<A>::new()) {
        Ok(session) => session,
        Err(error) => return SyncResult::storage(0, error),
    };

    let initial = match session.provenance() {
        Ok(provenance) => provenance,
        Err(error) => return SyncResult::storage(0, stage_storage_error(error)),
    };
    let Some(binding_id) = initial.binding_id else {
        // Local convention for an unbound store API: no contact and no pending
        // state change. This result shape is not imposed on portable adapters.
        return SyncResult {
            integrated: 0,
            pushed: false,
            failure: None,
        };
    };

    let mut integrated = 0;
    let mut restarts = 0;
    loop {
        let outcome = run_attempt::<A, R>(&mut session, binding_id, &mut validate);
        let attempt_integrated = match &outcome {
            AttemptOutcome::Synced { integrated }
            | AttemptOutcome::Move { integrated }
            | AttemptOutcome::Failed { integrated, .. } => *integrated,
        };
        integrated += attempt_integrated;

        match outcome {
            AttemptOutcome::Synced { .. } => return SyncResult::success(integrated),
            AttemptOutcome::Failed { result, .. } => {
                return SyncResult {
                    integrated,
                    pushed: false,
                    failure: result.failure,
                }
            }
            AttemptOutcome::Move { .. } => {
                if restarts == MAX_RESTARTS {
                    return SyncResult::storage(
                        integrated,
                        StorageError::new(
                            ErrorKind::RemoteBusy,
                            "the remote moved during three restarts",
                        ),
                    );
                }
                restarts += 1;
            }
        }
    }
}

fn run_attempt<A, R>(
    session: &mut A::Session<'_>,
    binding_id: u64,
    validate: &mut impl FnMut(&ValidationSnapshot<A::Revision, A::Token>) -> Result<(), R>,
) -> AttemptOutcome<R>
where
    A: SyncAdapter,
{
    let attempt = match session.begin_attempt() {
        Ok(attempt) => attempt,
        Err(error) => return AttemptOutcome::stage(error),
    };
    let loaded = match session.load() {
        Ok(loaded) => loaded,
        Err(error) => return AttemptOutcome::stage(error),
    };
    let fetched = match session.fetch(&loaded.revision, &attempt) {
        Ok(fetched) => fetched,
        Err(error) => return AttemptOutcome::stage(error),
    };

    if loaded.events.is_empty() && fetched.events().is_empty() {
        return AttemptOutcome::failed(StorageError::new(
            ErrorKind::NotFound,
            "neither local nor remote has events",
        ));
    }

    let delta = delta_against(&loaded.events, fetched.events());
    let validation = ValidationSnapshot::new(loaded, fetched.clone(), delta);
    if let Err(refusal) = validate(&validation) {
        return AttemptOutcome::Failed {
            integrated: 0,
            result: SyncResult::core(0, refusal),
        };
    }

    let provenance = match session.provenance() {
        Ok(provenance) => provenance,
        Err(error) => return AttemptOutcome::stage(error),
    };
    if provenance.binding_id != Some(binding_id) {
        return AttemptOutcome::failed(crate::exchange::stale_capability());
    }
    let acceptance = Acceptance::new(provenance, attempt.clone(), validation.clone());
    let publication = fetched.is_absent();

    let report = if publication {
        session.prepare_publication(acceptance)
    } else {
        session.integrate(acceptance)
    };
    let report = match report {
        Ok(report) => report,
        Err(StageError::RemoteMoved | StageError::DidNotHold) => {
            return AttemptOutcome::Move { integrated: 0 }
        }
        Err(StageError::Storage(error)) => {
            return AttemptOutcome::Failed {
                integrated: 0,
                result: SyncResult::storage(0, error),
            }
        }
    };
    let added = report.added;

    let outgoing = if publication {
        validation.local_events().to_vec()
    } else {
        match union_events(validation.local_events(), fetched.events()) {
            Ok((outgoing, actual_added)) => {
                if actual_added != added {
                    return AttemptOutcome::Failed {
                        integrated: added,
                        result: SyncResult::storage(
                            0,
                            StorageError::new(
                                ErrorKind::Io,
                                "adapter integration count differs from its atomic snapshot union",
                            ),
                        ),
                    };
                }
                outgoing
            }
            Err(error) => {
                return AttemptOutcome::Failed {
                    integrated: added,
                    result: SyncResult::storage(0, error),
                }
            }
        }
    };

    let ready = ReadyToPush::new(
        provenance.store_id,
        binding_id,
        attempt,
        report.revision,
        report.acceptance_generation,
        fetched.expected().clone(),
        outgoing,
    );
    match session.push(ready) {
        Ok(()) => AttemptOutcome::Synced { integrated: added },
        Err(StageError::RemoteMoved | StageError::DidNotHold) => {
            AttemptOutcome::Move { integrated: added }
        }
        Err(StageError::Storage(error)) => AttemptOutcome::Failed {
            integrated: added,
            result: SyncResult::storage(0, error),
        },
    }
}

fn stage_storage_error(error: StageError) -> StorageError {
    match error {
        StageError::Storage(error) => error,
        StageError::RemoteMoved => StorageError::new(
            ErrorKind::RemoteBusy,
            "remote movement escaped the coordinator retry path",
        ),
        StageError::DidNotHold => StorageError::new(
            ErrorKind::RemoteBusy,
            "push non-delivery escaped the coordinator retry path",
        ),
    }
}
