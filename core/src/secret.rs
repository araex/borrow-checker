//! A string that must never leak through `Debug`/`Display` (setup secrets,
//! passphrases). Mirrors the `Secret` newtype in `storage-git::creds`, but
//! lives in the core so the Crux [`Event`](crate::Event) / session / view
//! model can carry secrets with redacting `Debug` — making `tracing::debug!(?event)`
//! safe by construction once a field is a `SecretString`.

use serde::{Deserialize, Serialize};

/// A secret string whose `Debug`/`Display` never leak it.
///
/// Serializes transparently (as a plain string), so the Crux wire format of
/// events carrying it is unchanged. Use [`SecretString::expose`] only at the
/// boundary that actually needs the plaintext (filling the UI field,
/// building the credential wire format).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        SecretString(value.into())
    }

    /// Borrow the raw secret (only at the point of use).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        SecretString(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        SecretString(value.to_string())
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretString(<redacted>)")
    }
}

impl std::fmt::Display for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_display_never_leak_the_secret() {
        let secret = SecretString::new("canary-ssh-key-bytes");
        assert!(!format!("{secret:?}").contains("canary-ssh-key-bytes"));
        assert!(!format!("{secret}").contains("canary-ssh-key-bytes"));
        assert!(format!("{secret:?}").contains("<redacted>"));
        assert_eq!(secret.expose(), "canary-ssh-key-bytes");
    }

    #[test]
    fn serde_roundtrips_as_a_plain_string() {
        let secret = SecretString::new("canary-token");
        let json = serde_json::to_string(&secret).unwrap();
        assert_eq!(json, "\"canary-token\"");
        let back: SecretString = serde_json::from_str(&json).unwrap();
        assert_eq!(back, secret);
    }
}
