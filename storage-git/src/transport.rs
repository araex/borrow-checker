//! Remote transport selection and URL rules.
//!
//! - `ssh://[user@]host[:port]/path` and scp-style `[user@]host:path` use
//!   puregit's own SSH transport with direct connection coordinates (never
//!   `SshTransport::from_url`, which would read `~/.ssh/config`).
//! - `https://` uses the HTTP transport with a separate token; userinfo,
//!   query and fragment are refused as `InvalidData` (credential
//!   containment), and certificate validation is the library's own — a
//!   certificate failure surfaces as `Network` with the cause preserved.
//! - Plain `http://` and every other scheme are `Unsupported`.
//! - `file://` and plain paths use the loopback local transport (tests and
//!   local repositories).
//!
//! Ambiguous discovery (a transport or parse failure while reading the
//! advertisement) is `InvalidData` at the call site, never proof of absence.

use std::path::{Path, PathBuf};

use borrowchecker_storage::StorageError;
use puregit::server::LocalTransport;
use puregit::transport::Transport;
use puregit::transport::http::HttpTransport;
use puregit::transport::ssh::SshTransport;
use puregit::{HashAlgo, Repository};

use crate::creds::{self, RemoteCredentials};
use crate::repo::transport_error;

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

/// Maps a discovery-phase puregit error: protocol and parse failures are
/// ambiguous discovery (`InvalidData`, never proof of absence), unless their
/// text carries a deterministic refusal — an auth or host-key rejection keeps
/// its classification (the same text indicators [`transport_error`] uses), so
/// a deterministic sign-in failure is not retried or reported as ambiguity.
/// All other variants keep their [`transport_error`] classification.
pub fn map_discovery(e: puregit::error::Error) -> StorageError {
    use puregit::error::Error as E;
    match &e {
        E::Protocol(_) | E::Parse(_) => {
            let text = e.to_string();
            let lower = text.to_lowercase();
            if text.contains("ssh: HostKeyRejected") || lower.contains("host key") {
                StorageError::HostKeyChanged
            } else if lower.contains("auth")
                || lower.contains("permission denied")
                || lower.contains("401")
                || lower.contains("403")
            {
                StorageError::Auth
            } else {
                StorageError::InvalidData(format!("ambiguous remote discovery: {e}"))
            }
        }
        _ => transport_error(e),
    }
}

/// Runs `f` with a connected transport for the remote, under the connection
/// isolation rules: direct coordinates, the app-owned home for SSH material,
/// and no ambient SSH config, agent or credential helper. The closure maps
/// puregit errors itself ([`map_discovery`] for observation, [`transport_error`]
/// for data phases) so each phase classifies failures correctly.
pub fn with_transport<R>(
    remote: &Remote,
    creds: &RemoteCredentials,
    home: Option<&Path>,
    algo: HashAlgo,
    f: impl FnOnce(&mut dyn Transport) -> Result<R, StorageError>,
) -> Result<R, StorageError> {
    match remote {
        Remote::Local(path) => {
            let remote_repo = Repository::open(path).map_err(crate::repo::local_error)?;
            let mut transport = LocalTransport::new(&remote_repo);
            f(&mut transport)
        }
        Remote::Https(url) => {
            let mut transport = HttpTransport::new(url.clone(), algo);
            if let Some(token) = &creds.https_token {
                let user = creds
                    .https_user
                    .clone()
                    .unwrap_or_else(|| "x-access-token".to_string());
                transport = transport.with_basic_auth(&user, token.expose());
            }
            f(&mut transport)
        }
        Remote::Ssh(endpoint) => with_ssh(endpoint, creds, home, algo, f),
    }
}

/// Runs `f` with an SSH transport under the credential isolation rules:
/// verified host-key pin, exclusively created temporary 0600 key file removed
/// afterwards, and direct connection coordinates.
fn with_ssh<R>(
    endpoint: &SshEndpoint,
    creds: &RemoteCredentials,
    home: Option<&Path>,
    algo: HashAlgo,
    f: impl FnOnce(&mut dyn Transport) -> Result<R, StorageError>,
) -> Result<R, StorageError> {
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
    let key = creds
        .ssh_key
        .as_ref()
        .ok_or_else(|| invalid("SSH remotes require a private key handed over as credentials"))?;
    let key_file = creds::KeyFile::write(home, key)?;
    // `SshTransport::new`, not `from_url`: `from_url` also reads
    // `~/.ssh/config` of the home directory.
    let mut transport = SshTransport::new(
        &endpoint.user,
        &endpoint.host,
        endpoint.port,
        &endpoint.path,
        algo,
    )
    .with_key(
        key_file.path().to_path_buf(),
        key.passphrase.as_ref().map(|p| p.expose().to_string()),
    )
    // Explicit known_hosts from the app-owned credential home: the process
    // HOME is deliberately not mutated, so the transport must not fall back
    // to $HOME/.ssh/known_hosts.
    .with_known_hosts_path(home.join(".ssh/known_hosts"));
    let result = f(&mut transport);
    drop(transport);
    drop(key_file);
    result
}
