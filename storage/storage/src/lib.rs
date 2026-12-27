#![forbid(unsafe_code)]

pub mod canonical;
pub mod envelope;
pub mod error;
pub mod log;
pub mod memory;
pub mod timestamp;

pub use envelope::Envelope;
pub use error::{ErrorKind, StorageError};
pub use log::{AppendReport, EventLog, LogRevision, LogSnapshot};
