//! Device-local credentials and SSH connection isolation.
//!
//! - The host hands the SSH private key as bytes; because `puregit` 0.0.2's
//!   `SshTransport::with_key` accepts a file path only, the adapter writes the
//!   key to an exclusively created temporary 0600 file inside the app-owned
//!   home for each connection and removes it afterwards (normal, error and
//!   next-start cleanup).
//! - The QR invitation's host key material (endpoint, declared algorithm,
//!   complete public key line, fingerprint) is verified before any pin write
//!   or connection: the endpoint must match the bound URL after normalizing
//!   DNS case and the default port 22, the declared algorithm must match the
//!   algorithm decoded from the key blob, and the fingerprint must be the
//!   base64-without-padding SHA-256 of that blob. Only then is the
//!   host-specific entry written to the app-owned `known_hosts`. A conflicting
//!   existing pin is `HostKeyChanged` and is never silently replaced; a
//!   missing pin is `HostKeyChanged` too — there is no first-contact prompt.
//! - The app-owned home is established once at startup by
//!   [`initialize_credential_home`], which creates the directory, marker and
//!   `.ssh`, and removes `SSH_AUTH_SOCK` (no ambient agent) before workers
//!   start. The process `HOME` is deliberately NOT mutated: that would
//!   silently relocate the app's own XDG paths (config, data, cache) under
//!   the credential home. Instead the SSH transport is handed the app-owned
//!   `known_hosts` path explicitly (see `transport::with_ssh` and puregit's
//!   `SshTransport::with_known_hosts_path`).
//! - Passwords, tokens and private keys never appear in persisted URLs,
//!   config or journals; those carry only the sanitized bound URL.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use borrowchecker_storage::StorageError;
use sha2::{Digest, Sha256};

use crate::transport::SshEndpoint;

/// The marker file naming an app-owned credential home.
pub const HOME_MARKER: &str = ".borrowchecker-home";
/// The prefix of the temporary per-connection key files.
pub const KEY_FILE_PREFIX: &str = ".borrowchecker-key-";

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::InvalidData(message.into())
}

fn io_message(message: impl Into<String>) -> StorageError {
    StorageError::Io(std::io::Error::other(message.into()))
}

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

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// An SSH private key handed over as bytes, with an optional passphrase.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SshKey {
    /// The OpenSSH private key bytes.
    pub private_key: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<Secret>,
}

/// The host key material of a QR invitation, verified before any pin write or
/// connection.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HostKeyInvitation {
    /// The invitation's host name (compared case-insensitively).
    pub host: String,
    /// The invitation's port (22 when defaulted).
    pub port: u16,
    /// The declared key algorithm (e.g. `ssh-ed25519`).
    pub algorithm: String,
    /// The complete public key line: `<algorithm> <base64 blob>`.
    pub public_key: String,
    /// Base64 without padding of the SHA-256 over the decoded key blob.
    pub fingerprint: String,
}

/// Credentials for the configured remote, supplied by the host from the
/// device-local app-state. Exactly one transport's material is expected to
/// match the remote scheme.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RemoteCredentials {
    /// The SSH private key bytes (+ optional passphrase).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_key: Option<SshKey>,
    /// The QR invitation's host key material for the SSH endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<HostKeyInvitation>,
    /// HTTPS personal access token, used as the password with basic auth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_token: Option<Secret>,
    /// HTTPS user name (defaults to `x-access-token`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_user: Option<String>,
}

impl RemoteCredentials {
    pub fn is_empty(&self) -> bool {
        self.ssh_key.is_none()
            && self.host_key.is_none()
            && self.https_token.is_none()
            && self.https_user.is_none()
    }
}

// ---------- base64 (crate-local; standard alphabet) ----------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Base64 decode accepting padded and unpadded input.
pub fn base64_decode(text: &str) -> Result<Vec<u8>, StorageError> {
    let mut table = [0xffu8; 256];
    for (i, &b) in B64.iter().enumerate() {
        table[b as usize] = i as u8;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &byte in text.as_bytes() {
        if byte == b'=' {
            break;
        }
        let value = table[byte as usize];
        if value == 0xff {
            return Err(invalid(format!(
                "invalid base64 character {:?}",
                byte as char
            )));
        }
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

/// Base64 without padding (fingerprint form).
pub fn base64_nopad_encode(bytes: &[u8]) -> String {
    base64_encode(bytes).trim_end_matches('=').to_string()
}

// ---------- invitation verification ----------

/// Decodes a public key line into (algorithm, blob).
fn decode_public_key_line(public_key: &str) -> Result<(String, Vec<u8>), StorageError> {
    let mut parts = public_key.split_whitespace();
    let kind = parts
        .next()
        .ok_or_else(|| invalid("the host key is not a public key line"))?;
    let encoded = parts
        .next()
        .ok_or_else(|| invalid("the host key is not a public key line"))?;
    let blob = base64_decode(encoded)?;
    Ok((kind.to_string(), blob))
}

/// Reads the algorithm string embedded at the start of an SSH key blob
/// (wire format: uint32 length + bytes).
fn blob_algorithm(blob: &[u8]) -> Result<String, StorageError> {
    if blob.len() < 4 {
        return Err(invalid("the host key blob is too short"));
    }
    let len = u32::from_be_bytes([blob[0], blob[1], blob[2], blob[3]]) as usize;
    if blob.len() < 4 + len {
        return Err(invalid("the host key blob is truncated"));
    }
    std::str::from_utf8(&blob[4..4 + len])
        .map(|s| s.to_string())
        .map_err(|_| invalid("the host key blob algorithm is not UTF-8"))
}

/// Verifies the QR invitation material against the bound endpoint. Returns
/// the verified (algorithm, blob) on success; any missing, malformed or
/// mismatched material is `InvalidData` and authorizes no pin write and no
/// connection.
pub fn verify_invitation(
    endpoint: &SshEndpoint,
    invitation: &HostKeyInvitation,
) -> Result<(String, Vec<u8>), StorageError> {
    if !invitation.host.eq_ignore_ascii_case(&endpoint.host) || invitation.port != endpoint.port {
        return Err(invalid(format!(
            "invitation endpoint {}:{} does not match the bound endpoint {}:{}",
            invitation.host, invitation.port, endpoint.host, endpoint.port
        )));
    }
    let (line_kind, blob) = decode_public_key_line(&invitation.public_key)?;
    let embedded = blob_algorithm(&blob)?;
    if line_kind != invitation.algorithm || embedded != invitation.algorithm {
        return Err(invalid(format!(
            "declared algorithm {:?} matches neither the key line {:?} nor the blob {:?}",
            invitation.algorithm, line_kind, embedded
        )));
    }
    let fingerprint = base64_nopad_encode(&Sha256::digest(&blob));
    if fingerprint != invitation.fingerprint {
        return Err(invalid(
            "invitation fingerprint does not match its key blob",
        ));
    }
    Ok((invitation.algorithm.clone(), blob))
}

// ---------- known_hosts ----------

fn require_real_directory(path: &Path, description: &str) -> Result<(), StorageError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => Ok(()),
        Ok(_) => Err(io_message(format!(
            "refusing {description} {}: not a real directory",
            path.display()
        ))),
        Err(e) => Err(StorageError::Io(e)),
    }
}

/// The known_hosts host field: `host` for port 22, `[host]:port` otherwise.
fn host_field(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_string()
    } else {
        format!("[{host}]:{port}")
    }
}

/// One parsed known_hosts line: (host field, algorithm, blob).
fn parse_known_hosts_line(line: &str) -> Option<(String, String, Vec<u8>)> {
    let mut parts = line.split_whitespace();
    let host = parts.next()?;
    let algorithm = parts.next()?;
    let encoded = parts.next()?;
    let blob = base64_decode(encoded).ok()?;
    Some((host.to_string(), algorithm.to_string(), blob))
}

/// Looks up the pinned key for an endpoint in known_hosts text.
/// Returns `Some(blob)` when a pin exists.
fn lookup_pin(text: &str, endpoint: &SshEndpoint) -> Option<Vec<u8>> {
    let field = host_field(&endpoint.host, endpoint.port);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((host, _algorithm, blob)) = parse_known_hosts_line(line)
            && host.eq_ignore_ascii_case(&field)
        {
            return Some(blob);
        }
    }
    None
}

/// Writes the verified host key pin into the app-owned `known_hosts`.
///
/// A valid key that conflicts with an existing pin is `HostKeyChanged`; the
/// existing pin is never silently replaced. Both the `.ssh` directory and the
/// `known_hosts` file are checked with `symlink_metadata` so no symlink is
/// ever followed, and the write goes through a temporary file plus rename.
pub fn pin_host_key(
    home: &Path,
    endpoint: &SshEndpoint,
    algorithm: &str,
    blob: &[u8],
) -> Result<(), StorageError> {
    require_real_directory(home, "the credential home")?;
    let ssh_dir = home.join(".ssh");
    match std::fs::symlink_metadata(&ssh_dir) {
        Ok(_) => require_real_directory(&ssh_dir, "the SSH directory")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&ssh_dir)?;
        }
        Err(e) => return Err(StorageError::Io(e)),
    }
    let path = ssh_dir.join("known_hosts");
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => {
            return Err(io_message(format!(
                "refusing known_hosts {}: not a regular file",
                path.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(StorageError::Io(e)),
    }
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    if let Some(pinned) = lookup_pin(&existing, endpoint) {
        if pinned != blob {
            return Err(StorageError::HostKeyChanged);
        }
        return Ok(());
    }
    // Recheck both path components before the write.
    require_real_directory(home, "the credential home")?;
    require_real_directory(&ssh_dir, "the SSH directory")?;
    let field = host_field(&endpoint.host, endpoint.port);
    let entry = format!("{field} {algorithm} {}\n", base64_encode(blob));
    let mut new_text = existing;
    if !new_text.is_empty() && !new_text.ends_with('\n') {
        new_text.push('\n');
    }
    new_text.push_str(&entry);
    crate::state::atomic_write(&path, new_text.as_bytes())
}

/// Whether a pin exists for the endpoint (used to refuse first contact
/// without an invitation).
pub fn has_pin(home: &Path, endpoint: &SshEndpoint) -> Result<bool, StorageError> {
    let path = home.join(".ssh").join("known_hosts");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(StorageError::Io(e)),
    };
    Ok(lookup_pin(&text, endpoint).is_some())
}

// ---------- temporary key files ----------

static KEY_COUNTER: AtomicU64 = AtomicU64::new(0);

/// An exclusively created temporary 0600 key file, removed on drop. Only the
/// exact path this process created is ever removed.
pub struct KeyFile {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl KeyFile {
    /// Writes the key bytes to a fresh exclusively created 0600 file in `home`.
    pub fn write(home: &Path, key: &SshKey) -> Result<Self, StorageError> {
        require_real_directory(home, "the credential home")?;
        for _ in 0..100 {
            let unique = KEY_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let path = home.join(format!(
                "{KEY_FILE_PREFIX}{}-{unique}-{nanos}",
                std::process::id()
            ));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(mut file) => {
                    file.write_all(&key.private_key)?;
                    file.sync_all()?;
                    let metadata = file.metadata()?;
                    return Ok(KeyFile {
                        path,
                        dev: metadata.dev(),
                        ino: metadata.ino(),
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(StorageError::Io(e)),
            }
        }
        Err(io_message("could not allocate a temporary key file name"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        // Remove only while the path is still the very file we created
        // (device and inode identity, not just file type); never unlink a
        // replacement.
        if let Ok(metadata) = std::fs::symlink_metadata(&self.path)
            && metadata.file_type().is_file()
            && metadata.dev() == self.dev
            && metadata.ino() == self.ino
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Next-start cleanup of temporary key files left behind by a crash. Only
/// regular files with our prefix inside the app-owned home are removed;
/// anything else (a symlink, a foreign file) is left untouched.
pub fn cleanup_startup_keys(home: &Path) -> Result<(), StorageError> {
    let entries = match std::fs::read_dir(home) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(StorageError::Io(e)),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(KEY_FILE_PREFIX) {
            continue;
        }
        let path = entry.path();
        if let Ok(metadata) = std::fs::symlink_metadata(&path)
            && metadata.file_type().is_file()
        {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

// ---------- startup initializer ----------

/// Establishes the app-owned credential home once at startup, before workers
/// start: validates (or creates) the directory, writes the ownership marker,
/// creates `.ssh`, and removes `SSH_AUTH_SOCK` once. The process `HOME` is
/// NOT mutated — mutating it would relocate the app's own XDG paths under the
/// credential home; the SSH transport receives the known_hosts path explicitly
/// instead. No per-connection global environment mutation is performed
/// anywhere else.
///
/// Also sweeps temporary key files left behind by a previous crash.
pub fn initialize_credential_home(home: &Path) -> Result<(), StorageError> {
    match std::fs::symlink_metadata(home) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(io_message(format!(
                "refusing credential home {}: not a real directory",
                home.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(home)?;
        }
        Err(e) => return Err(StorageError::Io(e)),
    }
    require_real_directory(home, "the credential home")?;
    let marker = home.join(HOME_MARKER);
    match std::fs::symlink_metadata(&marker) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => {
            return Err(io_message(format!(
                "refusing credential home marker {}: not a regular file",
                marker.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            crate::state::atomic_write(&marker, b"owned by borrowchecker\n")?;
        }
        Err(e) => return Err(StorageError::Io(e)),
    }
    let ssh_dir = home.join(".ssh");
    match std::fs::symlink_metadata(&ssh_dir) {
        Ok(_) => require_real_directory(&ssh_dir, "the SSH directory")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&ssh_dir)?;
        }
        Err(e) => return Err(StorageError::Io(e)),
    }
    cleanup_startup_keys(home)?;
    // Once, at startup, before workers start — never per connection.
    // NOTE: HOME is intentionally left alone (see the function docs); only the
    // ambient ssh-agent socket is dropped.
    // SAFETY: callers must invoke this during single-threaded app
    // initialization, before any worker threads read the environment; the
    // function documentation states this requirement.
    unsafe {
        std::env::remove_var("SSH_AUTH_SOCK");
    }
    Ok(())
}

/// Whether the process `HOME` currently points at the given app-owned home.
/// Whether the app-owned credential home has been initialized — checked via
/// the ownership marker file, NOT via the process `HOME` (which must stay
/// untouched so the app's XDG paths don't move).
pub fn home_is_initialized(home: &Path) -> bool {
    home.join(HOME_MARKER).is_file()
}
