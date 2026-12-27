#![forbid(unsafe_code)]

pub mod canonical;
#[cfg(feature = "test-controls")]
#[doc(hidden)]
pub mod contract_tests;
pub mod envelope;
pub mod error;
pub mod exchange;
pub mod log;
pub mod memory;
mod recovery;
pub mod sync;
pub mod timestamp;

pub use envelope::Envelope;
pub use error::{ErrorKind, StorageError};
pub use exchange::{
    Acceptance, AdapterSession, ExpectedRemote, Fetched, IntegrationReport, Provenance,
    ReadyToPush, RemoteToken, SyncAdapter, ValidationSnapshot,
};
pub use log::{AppendReport, EventLog, LogRevision, LogSnapshot};
pub use sync::{SyncFailure, SyncResult};
