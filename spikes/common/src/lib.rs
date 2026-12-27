//! Shared types of the Git library spike.
//!
//! A backend is the smallest set of Git operations the probes need. Each
//! candidate library implements it once.

pub mod control;
pub mod probes;
pub mod runner;

use std::collections::BTreeMap;
use std::path::Path;

/// Forty lowercase hex characters.
pub type Oid = String;

pub const LOCAL_REF: &str = "refs/borrow-checker/log";
pub const REMOTE_BRANCH: &str = "main";

#[derive(Debug, Clone)]
pub struct SpikeError(pub String);

impl std::fmt::Display for SpikeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SpikeError {}

impl From<std::io::Error> for SpikeError {
    fn from(e: std::io::Error) -> Self {
        SpikeError(e.to_string())
    }
}

pub fn err<T, M: std::fmt::Display>(message: M) -> Result<T> {
    Err(SpikeError(message.to_string()))
}

pub type Result<T> = std::result::Result<T, SpikeError>;

/// Where the fixture listens, and which repository it serves.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Path of the bare repository on the host of the fixture.
    pub repo_path: String,
}

impl Endpoint {
    pub fn url(&self) -> String {
        format!(
            "ssh://{}@{}:{}/{}",
            self.user, self.host, self.port, self.repo_path
        )
    }

    /// The same repository at another port, for the URL rewrite probes.
    pub fn url_at_port(&self, port: u16) -> String {
        format!(
            "ssh://{}@{}:{}/{}",
            self.user, self.host, port, self.repo_path
        )
    }
}

/// What the client saw when it checked the key of the server.
#[derive(Clone, Debug)]
pub struct HostKeySeen {
    /// The public key as one line, without a trailing newline.
    pub public_key: String,
    /// SHA-256 of the key blob, base64, without padding.
    pub fingerprint: String,
    pub host: String,
    pub port: u16,
}

/// Everything a backend needs to reach the fixture.
pub struct Ssh<'a> {
    pub endpoint: &'a Endpoint,
    /// The private key of the user, as bytes. Unencrypted.
    pub user_private_key: &'a [u8],
    /// The public key of the user, as one line.
    pub user_public_key: &'a str,
    /// The pinned public key of the server, as one line. `None` at first contact.
    pub pinned_host_key: Option<&'a str>,
    /// Called for every host key the backend sees, before it compares the key
    /// or decides. For the probes.
    pub on_host_key_seen: Option<&'a dyn Fn(&HostKeySeen)>,
    /// Called at first contact, when no key is pinned. `true` accepts and pins.
    /// The backend must pass the key that the server presented.
    /// It is `Fn`, so that the backend can call it through a shared reference.
    pub on_first_contact: Option<Box<dyn Fn(&HostKeySeen) -> bool + Send + 'a>>,
}

impl<'a> Ssh<'a> {
    pub fn url(&self) -> String {
        self.endpoint.url()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    Confirmed,
    Moved,
    Rejected(String),
    Auth,
    Network,
    HostKeyChanged,
    Cancelled,
    Uncertain(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefUpdate {
    Done,
    NotAtExpected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncStep {
    Objects,
    ConfigSet,
    RefSet,
    RefSetSecond,
    RefDelete,
    ConfigRemove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncMechanism {
    /// The backend synced every changed file and directory itself.
    AdapterSync,
    /// The backend relies on an option of the library.
    LibraryOption(String),
    /// Nothing synced this step.
    None,
}

#[derive(Clone, Debug)]
pub struct FetchCounts {
    pub tip: Option<Oid>,
    pub new_commits: u64,
    pub new_events: u64,
}

/// The operations a candidate library must provide.
pub trait Backend: Send {
    fn name(&self) -> &'static str;

    /// Create a bare repository.
    fn init_bare(&self, repo: &Path) -> Result<()>;

    /// Write `files` as blobs. Build a tree from the tree of the first parent,
    /// or an empty tree, with `remove` dropped and `files` added or replaced.
    /// Commit it with a fixed author, time and message. Return the object ID.
    fn commit(
        &self,
        repo: &Path,
        parents: &[&Oid],
        remove: &[&str],
        files: &BTreeMap<String, Vec<u8>>,
        message: &str,
    ) -> Result<Oid>;

    fn read_ref(&self, repo: &Path, name: &str) -> Result<Option<Oid>>;

    /// Move a ref to `new`, only from `expected`. `None` means: only if the
    /// ref is absent. The backend must use the conditional update of its
    /// library. It must not read the ref and then write it.
    fn set_ref(
        &self,
        repo: &Path,
        name: &str,
        new: &Oid,
        expected: Option<&Oid>,
    ) -> Result<RefUpdate>;

    /// Delete a ref, only if it is at `expected`.
    fn delete_ref(&self, repo: &Path, name: &str, expected: &Oid) -> Result<RefUpdate>;

    /// Set a config key of the repository. `None` removes it.
    fn set_config(&self, repo: &Path, key: &str, value: Option<&str>) -> Result<()>;

    /// Make the given step durable. Called right after the step happened.
    fn sync(&self, repo: &Path, step: SyncStep) -> Result<SyncMechanism>;

    /// List the refs of the remote. Each with its object ID, or `None`.
    fn observe(&self, ssh: &Ssh) -> Result<Vec<(String, Option<Oid>)>>;

    /// Fetch the branch into the object database of `repo`. Count the commits
    /// reachable from the fetched tip and not from `baseline`, or all of them
    /// without a baseline. Count the files under `events/` whose path or bytes
    /// differ between the fetched tree and the tree of `baseline`.
    fn fetch_counts(
        &self,
        repo: &Path,
        ssh: &Ssh,
        branch: &str,
        baseline: Option<&Oid>,
    ) -> Result<FetchCounts>;

    /// Push one commit, by object ID, to the branch of the remote.
    ///
    /// With `expected`, the remote must confirm the update from exactly that
    /// tip, and the pushed commit must descend from it. Without, the remote
    /// must confirm the creation of the branch, and must refuse when it exists.
    /// `Moved` is for a tip that is not the expected one. `Rejected` is for
    /// every other refusal.
    fn push(
        &self,
        repo: &Path,
        ssh: &Ssh,
        oid: &Oid,
        branch: &str,
        expected: Option<&Oid>,
    ) -> Result<PushOutcome>;

    /// How the backend gets from the key bytes to an authenticated connection.
    /// One or two sentences. Names the functions of the library.
    fn key_path(&self) -> &'static str;

    /// Which Git configuration the backend reads when it connects. One or two
    /// sentences. Names how URLs could be rewritten and how that is prevented.
    fn config_isolation(&self) -> &'static str;

    /// Which conditional primitive the backend uses for `set_ref`.
    fn conditional_update_api(&self) -> &'static str;

    /// How the backend tells `Moved` from `Rejected` after a push.
    fn push_classification(&self) -> &'static str;
}

/// Fingerprint of a public key line: SHA-256 over the key blob, base64.
pub fn fingerprint(public_key: &str) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let blob = public_key
        .split_whitespace()
        .nth(1)
        .map(|b| {
            base64::engine::general_purpose::STANDARD
                .decode(b.trim_end_matches('='))
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let digest = Sha256::digest(blob);
    base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
}

/// A fresh Ed25519 key pair for a user. The private key is in the OpenSSH
/// format, unencrypted.
pub struct UserKey {
    pub private: Vec<u8>,
    pub public: String,
}

pub fn fresh_user_key() -> Result<UserKey> {
    use ssh_key::LineEnding;
    let private =
        ssh_key::PrivateKey::random(&mut ssh_key::rand_core::OsRng, ssh_key::Algorithm::Ed25519)?;
    let public = private.public_key().to_openssh()?;
    let private = private.to_openssh(LineEnding::LF)?.to_string();
    let private = private.trim_end_matches('\n').to_string() + "\n";
    Ok(UserKey {
        private: private.into_bytes(),
        public: public.trim_end().to_string(),
    })
}

impl From<ssh_key::Error> for SpikeError {
    fn from(e: ssh_key::Error) -> Self {
        SpikeError(e.to_string())
    }
}

/// Free bytes at a directory. Works on Linux, Android and macOS.
pub fn free_bytes(path: &Path) -> Result<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| SpikeError("path contains a zero byte".into()))?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(SpikeError(format!(
            "statvfs failed for {}: rc {rc}",
            path.display()
        )));
    }
    Ok(stat.f_bavail as u64 * stat.f_frsize as u64)
}

/// Read a whole file, if it is there.
pub fn read_file(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}
