//! Device-local credentials for the git remote.
//!
//! TODO: replace plaintext storage with a proper credential helper / host
//! keystore bridge (Android Keystore, desktop secret service). For now the
//! secret lives only in the local app-state file (mode 0600) and is never
//! written into the repo, the exported document or any log.

use std::fmt;

/// A secret value whose `Debug`/`Display` never leaks it.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Secret(value.into())
    }

    /// Borrow the raw secret (only at the point of use, e.g. auth setup).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Credentials for the configured remote, supplied by the host from the
/// device-local app-state. Exactly one is expected to match the remote scheme.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RemoteCredentials {
    /// Path to the SSH private key (+ optional passphrase).
    pub ssh_key: Option<(std::path::PathBuf, Option<Secret>)>,
    /// HTTPS personal access token, used as the password with basic auth.
    pub https_token: Option<Secret>,
    /// HTTPS user name (defaults to the URL user or "x-access-token").
    pub https_user: Option<String>,
}

impl RemoteCredentials {
    pub fn is_empty(&self) -> bool {
        self.ssh_key.is_none() && self.https_token.is_none() && self.https_user.is_none()
    }
}
