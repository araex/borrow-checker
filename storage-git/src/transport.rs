//! Remote transport selection and URL rules.
//!
//! - `ssh://[user@]host[:port]/path` and scp-style `[user@]host:path` use
//!   git2's SSH transport (libssh2) with direct connection coordinates and
//!   in-memory credentials (`Cred::ssh_key_from_memory`); the host key is
//!   verified against the app-owned `known_hosts` pin in the certificate
//!   check callback — ambient `~/.ssh/known_hosts` may be read by libgit2 but
//!   is never trusted for authorization; ssh config and agents are not used.
//! - `https://` uses git2's HTTP transport with a separate token supplied
//!   through the credentials callback (`Cred::userpass_plaintext`); userinfo,
//!   query and fragment are refused as `InvalidData` (credential
//!   containment), and certificate validation is libgit2's own built-in X509
//!   check (the certificate callback returns `CertificatePassthrough`) — a
//!   certificate failure surfaces as `Network` with the cause preserved.
//! - Plain `http://` and every other scheme are `Unsupported`.
//! - `file://` and plain paths are `Local`: they MUST NOT use git2's local
//!   transport (it can exec `git-upload-pack`/`git-receive-pack`); the parent
//!   implements an in-process loopback elsewhere. [`network_url`] and
//!   [`callbacks`] reject `Local`.
//!
//! Ambiguous discovery (a transport or parse failure while reading the
//! advertisement) is `InvalidData` at the call site, never proof of absence.

use std::path::{Path, PathBuf};

use borrowchecker_storage::StorageError;
use git2::{CertificateCheckStatus, Cred, CredentialType, RemoteCallbacks};

use crate::creds::{self, RemoteCredentials};

/// Stable private marker embedded in the git2 error message when the SSH
/// host-key certificate check rejects a presented key. [`map_discovery`] and
/// [`transport_error`] match this marker to reliably produce
/// `HostKeyChanged`, taking precedence over all other classification.
pub const HOST_KEY_MISMATCH_MARKER: &str = "borrowchecker-host-key-mismatch";

/// Install the device's current system CA certificates directly into libgit2.
///
/// Rust reads the public system certificates and OpenSSL parses them from
/// memory, avoiding Android's incompatible directory hashes and `no-stdio`
/// file-loading failures. No roots or CA bundle are shipped, and chain and
/// hostname verification remain enabled. Returns the number of certificates
/// added to libgit2's trust store.
///
/// Call once during single-threaded process initialization, before Slint,
/// workers, or any other libgit2 operation starts. The app does this from
/// `android_main`; the `OnceLock` also prevents repeated global mutation.
#[cfg(target_os = "android")]
pub fn initialize_android_tls() -> Result<u32, StorageError> {
    use std::sync::OnceLock;

    static INIT: OnceLock<Result<u32, String>> = OnceLock::new();

    INIT.get_or_init(|| crate::android_tls::install_system().map_err(|error| error.to_string()))
        .clone()
        .map_err(StorageError::InvalidData)
}

/// Direct SSH connection coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshEndpoint {
    pub user: String,
    pub host: String,
    pub port: u16,
    pub path: String,
}

/// How to reach the remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Remote {
    /// A repository on disk (loopback transport; tests and local remotes).
    Local(PathBuf),
    /// An SSH endpoint with direct coordinates.
    Ssh(SshEndpoint),
    /// An HTTPS base URL (validated free of userinfo, query and fragment).
    Https(String),
}

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::InvalidData(message.into())
}

impl Remote {
    /// Parses and validates a remote URL or path.
    pub fn parse(url: &str) -> Result<Self, StorageError> {
        if let Some(rest) = url.strip_prefix("http://") {
            let _ = rest;
            return Err(StorageError::Unsupported(
                "plain http:// remotes are not supported; use https:// or ssh://".to_string(),
            ));
        }
        if let Some(rest) = url.strip_prefix("https://") {
            validate_https_rest(rest)?;
            return Ok(Remote::Https(url.to_string()));
        }
        if let Some(rest) = url.strip_prefix("ssh://") {
            return parse_ssh_rest(rest).map(Remote::Ssh);
        }
        if let Some(rest) = url.strip_prefix("file://") {
            return Ok(Remote::Local(PathBuf::from(rest)));
        }
        if url.contains("://") {
            return Err(StorageError::Unsupported(format!(
                "unsupported remote URL scheme in {url:?}"
            )));
        }
        // scp-style: [user@]host:path
        if let Some(endpoint) = parse_scp_style(url) {
            return Ok(Remote::Ssh(endpoint));
        }
        Ok(Remote::Local(PathBuf::from(url)))
    }

    /// The sanitized URL persisted in config and journals: direct coordinates
    /// only, never passwords, tokens or keys. An SSH username is allowed.
    pub fn sanitized(&self) -> String {
        match self {
            Remote::Local(path) => format!("file://{}", path.display()),
            Remote::Ssh(endpoint) => {
                let default_port = if endpoint.port == 22 {
                    String::new()
                } else {
                    format!(":{}", endpoint.port)
                };
                format!(
                    "ssh://{}@{}{}/{}",
                    endpoint.user, endpoint.host, default_port, endpoint.path
                )
            }
            Remote::Https(url) => url.clone(),
        }
    }

    /// The endpoint used for host-key pin verification, for SSH remotes.
    pub fn ssh_endpoint(&self) -> Option<&SshEndpoint> {
        match self {
            Remote::Ssh(endpoint) => Some(endpoint),
            _ => None,
        }
    }
}

/// HTTPS URLs must not carry credentials or token material in userinfo,
/// query or fragment.
fn validate_https_rest(rest: &str) -> Result<(), StorageError> {
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.contains('@') {
        return Err(invalid(
            "HTTPS URLs must not contain userinfo; supply the token as credentials",
        ));
    }
    if rest.contains('?') {
        return Err(invalid(
            "HTTPS URLs must not contain query parameters; supply the token as credentials",
        ));
    }
    if rest.contains('#') {
        return Err(invalid(
            "HTTPS URLs must not contain fragments; supply the token as credentials",
        ));
    }
    if authority.is_empty() {
        return Err(invalid("HTTPS URL has no host"));
    }
    Ok(())
}

/// Parses the part after `ssh://`: `[user@]host[:port][/path]`.
fn parse_ssh_rest(rest: &str) -> Result<SshEndpoint, StorageError> {
    let (authority, path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash + 1..]),
        None => (rest, ""),
    };
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((user, host_port)) => {
            if user.contains(':') {
                return Err(invalid(
                    "SSH URLs must not contain passwords; supply the key as credentials",
                ));
            }
            (user.to_string(), host_port)
        }
        None => ("git".to_string(), authority),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((host, port)) => {
            let port = port
                .parse::<u16>()
                .map_err(|_| invalid(format!("invalid SSH port in {rest:?}")))?;
            (host.to_string(), port)
        }
        None => (host_port.to_string(), 22),
    };
    if host.is_empty() {
        return Err(invalid("SSH URL has no host"));
    }
    Ok(SshEndpoint {
        user,
        host,
        port,
        path: path.to_string(),
    })
}

/// Parses scp-style `[user@]host:path`. Returns `None` when the string does
/// not look like an scp-style remote (no colon before any slash).
fn parse_scp_style(url: &str) -> Option<SshEndpoint> {
    let colon = url.find(':')?;
    let slash = url.find('/').unwrap_or(usize::MAX);
    if colon > slash {
        return None;
    }
    let (user_host, path) = url.split_at(colon);
    let path = &path[1..];
    if path.is_empty() {
        return None;
    }
    let (user, host) = match user_host.rsplit_once('@') {
        Some((user, host)) => (user.to_string(), host.to_string()),
        None => ("git".to_string(), user_host.to_string()),
    };
    if host.is_empty() || host.contains(':') {
        return None;
    }
    Some(SshEndpoint {
        user,
        host,
        port: 22,
        path: path.to_string(),
    })
}

// ---------- git2 callback construction ----------

/// The URL to hand to `repo.remote_anonymous(url)` for a network remote.
///
/// `Local` is rejected: git2's local transport can exec
/// `git-upload-pack`/`git-receive-pack`, which violates the connection
/// isolation rules. The parent must implement an in-process loopback for
/// `Local` remotes instead.
pub fn network_url(remote: &Remote) -> Result<String, StorageError> {
    match remote {
        Remote::Local(_) => Err(invalid(
            "local file:// remotes must use the in-process loopback transport, not git2",
        )),
        Remote::Ssh(_) | Remote::Https(_) => Ok(remote.sanitized()),
    }
}

/// Builds the git2 `RemoteCallbacks` for a network remote under the
/// connection isolation rules: direct coordinates, the app-owned home for
/// SSH material, and in-memory credentials only. Ambient SSH config, agents,
/// credential helpers, and known_hosts are never trusted for authorization.
///
/// The returned callbacks own all credential material (cloned into `'static`
/// closures), so they can be stored in `FetchOptions`/`PushOptions` or passed
/// to `connect_auth` without lifetime ties to the caller.
///
/// `Local` is rejected (see [`network_url`]).
pub fn callbacks(
    remote: &Remote,
    creds: &RemoteCredentials,
    home: Option<&Path>,
) -> Result<RemoteCallbacks<'static>, StorageError> {
    match remote {
        Remote::Local(_) => Err(invalid(
            "local file:// remotes must use the in-process loopback transport, not git2",
        )),
        Remote::Https(_) => Ok(https_callbacks(creds)),
        Remote::Ssh(endpoint) => ssh_callbacks(endpoint, creds, home),
    }
}

/// HTTPS callbacks: the credentials callback returns
/// `Cred::userpass_plaintext` with the configured user (default
/// `x-access-token`) and token; ambient credential helpers are never
/// consulted. The certificate callback returns `CertificatePassthrough` so
/// libgit2's built-in X509 validation remains authoritative; invalid
/// certificates surface as `Network` with the cause preserved.
fn https_callbacks(creds: &RemoteCredentials) -> RemoteCallbacks<'static> {
    let user = creds
        .https_user
        .clone()
        .unwrap_or_else(|| "x-access-token".to_string());
    let token = creds.https_token.as_ref().map(|t| t.expose().to_string());

    let mut cb = RemoteCallbacks::new();
    cb.credentials(move |_url, _username_from_url, allowed_types| {
        if !allowed_types.contains(CredentialType::USER_PASS_PLAINTEXT) {
            return Err(git2::Error::new(
                git2::ErrorCode::Auth,
                git2::ErrorClass::Net,
                "borrowchecker: HTTPS requires userpass-plaintext credentials; other credential types are refused",
            ));
        }
        let token = token.as_ref().ok_or_else(|| {
            git2::Error::new(
                git2::ErrorCode::Auth,
                git2::ErrorClass::Net,
                "borrowchecker: no HTTPS token configured",
            )
        })?;
        Cred::userpass_plaintext(&user, token)
    });
    cb.certificate_check(|_cert, _hostname| Ok(CertificateCheckStatus::CertificatePassthrough));
    cb
}

/// SSH callbacks under the credential isolation rules.
///
/// Preflight (before any connection): requires an initialized app-owned home,
/// verifies/pins the invitation exactly as before, and refuses a missing pin
/// with `HostKeyChanged`. The credentials callback returns
/// `Cred::ssh_key_from_memory` — never an agent, ambient ssh config, or a
/// temp key file. The certificate callback compares BOTH the presented
/// algorithm name and the raw key blob against the app-owned `known_hosts`
/// pin; a mismatch returns a git2 error carrying [`HOST_KEY_MISMATCH_MARKER`]
/// so error mapping reliably produces `HostKeyChanged`.
fn ssh_callbacks(
    endpoint: &SshEndpoint,
    creds: &RemoteCredentials,
    home: Option<&Path>,
) -> Result<RemoteCallbacks<'static>, StorageError> {
    let home = home.ok_or_else(|| {
        invalid("SSH remotes require an app-owned credential home; call initialize_credential_home at startup")
    })?;
    if !creds::home_is_initialized(home) {
        return Err(invalid(
            "the app-owned credential home is not initialized; call initialize_credential_home once at startup before workers start",
        ));
    }
    // Host key: verify the invitation material, then pin. Without an
    // invitation an existing pin must already be present — there is no
    // first-contact prompt.
    match &creds.host_key {
        Some(invitation) => {
            let (algorithm, blob) = creds::verify_invitation(endpoint, invitation)?;
            creds::pin_host_key(home, endpoint, &algorithm, &blob)?;
        }
        None => {
            if !creds::has_pin(home, endpoint)? {
                return Err(StorageError::HostKeyChanged);
            }
        }
    }
    // Load the pinned algorithm+blob for the certificate check.
    let (pinned_algorithm, pinned_blob) =
        creds::load_pinned_host_key(home, endpoint)?.ok_or(StorageError::HostKeyChanged)?;

    // Private key: in-memory credentials require UTF-8 key material.
    let key = creds
        .ssh_key
        .as_ref()
        .ok_or_else(|| invalid("SSH remotes require a private key handed over as credentials"))?;
    let private_key_utf8 = std::str::from_utf8(&key.private_key)
        .map_err(|_| {
            invalid("the SSH private key is not valid UTF-8; in-memory credentials require UTF-8 key material")
        })?
        .to_string();
    let passphrase = key.passphrase.as_ref().map(|p| p.expose().to_string());
    let username = endpoint.user.clone();

    let mut cb = RemoteCallbacks::new();
    cb.credentials(move |_url, username_from_url, allowed_types| {
        let user = username_from_url.unwrap_or(&username);
        // Answer a bare username query; never fall back to agent, default,
        // interactive, or path-based key auth.
        if allowed_types.contains(CredentialType::USERNAME)
            && !allowed_types.contains(CredentialType::SSH_MEMORY)
        {
            return Cred::username(user);
        }
        if !allowed_types.contains(CredentialType::SSH_MEMORY) {
            return Err(git2::Error::new(
                git2::ErrorCode::Auth,
                git2::ErrorClass::Net,
                "borrowchecker: only in-memory SSH key credentials are supported; agent, path and interactive auth are refused",
            ));
        }
        Cred::ssh_key_from_memory(user, None, &private_key_utf8, passphrase.as_deref())
    });
    cb.certificate_check(move |cert, _hostname| {
        let hostkey = cert.as_hostkey().ok_or_else(|| {
            git2::Error::new(
                git2::ErrorCode::GenericError,
                git2::ErrorClass::Net,
                "borrowchecker: expected an SSH host-key certificate",
            )
        })?;
        let presented_blob = hostkey.hostkey().ok_or_else(|| {
            git2::Error::new(
                git2::ErrorCode::GenericError,
                git2::ErrorClass::Net,
                format!("{HOST_KEY_MISMATCH_MARKER}: SSH host key has no raw blob"),
            )
        })?;
        // Decode the algorithm from the wire-format blob ourselves. git2
        // 0.22's `hostkey_type()` panics on raw key types it does not know.
        let presented_algorithm = creds::blob_algorithm(presented_blob).map_err(|error| {
            git2::Error::new(
                git2::ErrorCode::GenericError,
                git2::ErrorClass::Net,
                format!(
                    "{HOST_KEY_MISMATCH_MARKER}: cannot decode presented host key algorithm: {error}"
                ),
            )
        })?;
        if presented_algorithm == pinned_algorithm && presented_blob == pinned_blob.as_slice() {
            Ok(CertificateCheckStatus::CertificateOk)
        } else {
            Err(git2::Error::new(
                git2::ErrorCode::GenericError,
                git2::ErrorClass::Net,
                format!(
                    "{HOST_KEY_MISMATCH_MARKER}: presented host key ({presented_algorithm}) does not match the pinned key ({pinned_algorithm})"
                ),
            ))
        }
    });
    Ok(cb)
}

// ---------- error mapping ----------

/// Maps a git2 error from the discovery phase. The host-key mismatch marker
/// takes precedence over all other classification. Auth refusals keep their
/// deterministic `Auth` classification (never retried); certificate failures
/// are `Network` with the cause preserved; everything else during discovery
/// is ambiguous (`InvalidData`, never proof of absence).
pub fn map_discovery(e: git2::Error) -> StorageError {
    let text = e.message().to_string();
    if text.contains(HOST_KEY_MISMATCH_MARKER) {
        return StorageError::HostKeyChanged;
    }
    if e.code() == git2::ErrorCode::Auth {
        return StorageError::Auth;
    }
    if e.code() == git2::ErrorCode::Certificate {
        return StorageError::Network(text);
    }
    let lower = text.to_lowercase();
    if lower.contains("auth")
        || lower.contains("permission denied")
        || lower.contains("401")
        || lower.contains("403")
    {
        return StorageError::Auth;
    }
    if lower.contains("host key") || lower.contains("hostkey") {
        return StorageError::HostKeyChanged;
    }
    // Network-class errors during discovery are retryable Network failures,
    // not ambiguous discovery.
    if e.class() == git2::ErrorClass::Net
        || e.class() == git2::ErrorClass::Ssl
        || e.class() == git2::ErrorClass::Os
    {
        return StorageError::Network(text);
    }
    StorageError::InvalidData(format!("ambiguous remote discovery: {text}"))
}

/// Maps a git2 error from a data phase (fetch/push). The host-key mismatch
/// marker takes precedence; auth and certificate failures keep their
/// classification; everything else is `Network` with the cause preserved.
pub fn transport_error(e: git2::Error) -> StorageError {
    let text = e.message().to_string();
    if text.contains(HOST_KEY_MISMATCH_MARKER) {
        return StorageError::HostKeyChanged;
    }
    if e.code() == git2::ErrorCode::Auth {
        return StorageError::Auth;
    }
    if e.code() == git2::ErrorCode::Certificate {
        return StorageError::Network(text);
    }
    let lower = text.to_lowercase();
    if lower.contains("auth")
        || lower.contains("permission denied")
        || lower.contains("401")
        || lower.contains("403")
    {
        return StorageError::Auth;
    }
    if lower.contains("host key") || lower.contains("hostkey") {
        return StorageError::HostKeyChanged;
    }
    StorageError::Network(text)
}
