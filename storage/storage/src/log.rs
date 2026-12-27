use std::fmt;
use std::fmt::Debug;

use crate::{Envelope, StorageError};

/// An opaque, store-scoped revision. Consumers obtain it from load or append.
///
/// ```compile_fail
/// let forged = storage::LogRevision::new("forged");
/// ```
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct LogRevision(String);

impl LogRevision {
    pub(crate) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl fmt::Debug for LogRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LogRevision(..)")
    }
}

/// Events, pending event IDs, and their revision, read at one point in time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LogSnapshot<R = LogRevision> {
    pub events: Vec<Envelope>,
    pub pending_ids: Vec<String>,
    pub revision: R,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppendReport<R = LogRevision> {
    pub added: usize,
    pub revision: R,
}

/// The blocking local event-log capability.
///
/// Adapters own their revision type; consumers cannot manufacture one.
pub trait EventLog: Send + Sync {
    type Revision: Clone + Debug + Eq + Send + Sync;

    fn load(&self) -> Result<LogSnapshot<Self::Revision>, StorageError>;

    /// Atomically and idempotently append, conditional on `revision`.
    fn append(
        &self,
        revision: &Self::Revision,
        events: &[Envelope],
    ) -> Result<AppendReport<Self::Revision>, StorageError>;
}
