use crate::exchange::{contains_raw, StageError};
use crate::memory::binding::blocked_error;
use crate::memory::log::StoreOperation;
use crate::memory::store::MemorySession;
use crate::{ErrorKind, StorageError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReconcileOutcome {
    Settled,
    DidNotHold,
}

impl MemorySession<'_> {
    /// Shared nonrecursive recovery entry for load, append, fetch, integrate,
    /// and push. The boolean is the internal present-non-delivery outcome.
    /// Observation errors retain the exact unsettled attempt.
    pub(crate) fn recover(&mut self) -> Result<bool, StorageError> {
        self.record(StoreOperation::Recover);
        self.state.counters.recoveries += 1;

        if let Some(blocked) = self.state.blocked {
            self.clear_unsettled();
            return Err(blocked_error(blocked));
        }
        let Some(unsettled) = self.state.unsettled.clone() else {
            return Ok(false);
        };
        let current_endpoint = self.state.binding.as_ref().is_some_and(|binding| {
            unsettled.binding_id == binding.id && unsettled.remote.id() == binding.remote.id()
        });
        if !current_endpoint {
            // A journal for a superseded binding is abandoned without any
            // contact with its old endpoint.
            self.clear_unsettled();
            return Ok(false);
        }
        self.reconcile(unsettled)
            .map(|outcome| outcome == ReconcileOutcome::DidNotHold)
    }

    pub(crate) fn recover_stage(&mut self) -> Result<(), StageError> {
        match self.recover()? {
            false => Ok(()),
            true => {
                self.state.counters.movements += 1;
                Err(StageError::DidNotHold)
            }
        }
    }

    /// Reconciles the current attempt immediately after a lost write reply.
    /// This uses raw observation and never calls fetch, integrate, or push.
    pub(crate) fn reconcile_unsettled(&mut self) -> Result<ReconcileOutcome, StorageError> {
        let Some(unsettled) = self.state.unsettled.clone() else {
            return Ok(ReconcileOutcome::Settled);
        };
        self.reconcile(unsettled)
    }

    fn reconcile(
        &mut self,
        unsettled: crate::memory::binding::UnsettledPush,
    ) -> Result<ReconcileOutcome, StorageError> {
        let observed = unsettled.remote.observe()?;
        match observed {
            None => {
                self.clear_unsettled();
                self.block(ErrorKind::Uncertain);
                Err(StorageError::new(
                    ErrorKind::Uncertain,
                    "the remote state is absent while push delivery is unsettled",
                ))
            }
            Some(observed) if contains_raw(observed.event_bytes(), &unsettled.outgoing) => {
                self.clear_unsettled();
                // Observed extras are intentionally excluded from this
                // baseline. Only a later fetch and core validation can accept
                // them into the local log.
                self.accept(observed.token().clone(), unsettled.outgoing);
                Ok(ReconcileOutcome::Settled)
            }
            Some(_) => {
                self.clear_unsettled();
                // The old accepted baseline and all local work remain. Outside
                // sync this is settled non-delivery; inside sync the caller
                // maps it to one coordinator movement outcome.
                Ok(ReconcileOutcome::DidNotHold)
            }
        }
    }
}
