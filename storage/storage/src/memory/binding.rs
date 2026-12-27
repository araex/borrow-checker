use crate::exchange::{ExpectedRemote, RemoteToken};
use crate::memory::log::StoreOperation;
use crate::memory::remote::MemoryRemote;
use crate::memory::store::MemoryStore;
use crate::{Envelope, ErrorKind, StorageError};

#[cfg_attr(not(feature = "test-controls"), allow(dead_code))]
#[derive(Clone, Debug)]
pub(crate) struct AcceptedState {
    pub(crate) token: RemoteToken,
    /// Exactly the events accepted at this token. Reconciliation deliberately
    /// uses only the pushed subset, never unvalidated observed extras.
    pub(crate) baseline: Vec<Envelope>,
}

#[derive(Clone, Debug)]
pub(crate) struct BindingState {
    pub(crate) id: u64,
    pub(crate) remote: MemoryRemote,
}

#[cfg_attr(not(feature = "test-controls"), allow(dead_code))]
#[derive(Clone, Debug)]
pub(crate) struct UnsettledPush {
    pub(crate) attempt: u64,
    pub(crate) binding_id: u64,
    pub(crate) remote: MemoryRemote,
    pub(crate) expected: ExpectedRemote<RemoteToken>,
    pub(crate) outgoing: Vec<Envelope>,
}

pub(crate) fn blocked_error(kind: ErrorKind) -> StorageError {
    StorageError::new(kind, format!("the bound remote is blocked with {kind:?}"))
}

impl MemoryStore {
    /// Replaces the binding while preserving every local event and the local
    /// revision. A successful reset performs no remote contact and always
    /// issues a fresh binding identity, including for the same endpoint.
    pub fn bind(&self, remote: &MemoryRemote) -> Result<(), StorageError> {
        let mut session = self.session(false)?;
        let same_endpoint = session
            .state
            .binding
            .as_ref()
            .is_some_and(|binding| binding.remote.id() == remote.id());

        // Recovery removes a journal left behind by an already blocked remote.
        // This is what permits an explicit rebind to clear every block kind.
        if session.state.blocked.is_some() {
            session.clear_unsettled();
        }

        if session.state.unsettled.is_some() {
            if same_endpoint {
                // Observation errors and Uncertain stop a same-endpoint bind.
                // Confirmed delivery and definite non-delivery both settle.
                session.recover()?;
            } else {
                // A different endpoint may abandon the old attempt without
                // contacting the old endpoint, even when observation fails.
                session.clear_unsettled();
            }
        }

        session.record(StoreOperation::Bind);
        session.state.counters.bindings += 1;
        session.state.accepted = None;
        session.state.blocked = None;
        session.state.unsettled = None;
        session.state.stage = None;
        session.state.active_attempt = None;
        session.state.acceptance_generation += 1;
        session.state.binding = Some(BindingState {
            id: MemoryStore::next_binding_id(),
            remote: remote.clone(),
        });
        Ok(())
    }
}
