use std::fmt;

/// Stable storage failure codes from the storage design.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    NotFound,
    InvalidData,
    IdConflict,
    GroupMismatch,
    Auth,
    Network,
    HostKeyChanged,
    Unsupported,
    Io,
    StaleLog,
    RemoteRewritten,
    Cancelled,
    Rejected,
    RemoteBusy,
    Uncertain,
}

/// An error with a stable kind and an adapter-specific human-readable message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageError {
    kind: ErrorKind,
    message: String,
}

impl StorageError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for StorageError {}

impl From<std::io::Error> for StorageError {
    fn from(error: std::io::Error) -> Self {
        Self::new(ErrorKind::Io, error.to_string())
    }
}
