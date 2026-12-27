//! Implementation of the spike backend on `git2` / libgit2.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs::File;
use std::os::raw::{c_char, c_int, c_uint};
use std::path::Path;
use std::ptr;
use std::rc::Rc;

use base64::Engine;
use git2::{
    AutotagOption, Binding, CertificateCheckStatus, Cred, Direction, ErrorClass, ErrorCode,
    FetchOptions, ObjectType, PushOptions, Remote, RemoteCallbacks, Repository, Signature, Time,
};
use spike_common::*;

pub struct Backend;

impl Backend {
    pub fn new() -> Self {
        Backend
    }

    fn classify_rejection(
        &self,
        ssh: &Ssh,
        branch: &str,
        expected: Option<&Oid>,
        message: String,
    ) -> PushOutcome {
        let destination = format!("refs/heads/{branch}");
        match spike_common::Backend::observe(self, ssh) {
            Ok(refs) => {
                let actual = refs
                    .into_iter()
                    .find(|(name, _)| name == &destination)
                    .and_then(|(_, oid)| oid);
                let moved = match expected {
                    Some(expected) => actual.as_deref() != Some(expected),
                    None => actual.is_some(),
                };
                if moved {
                    PushOutcome::Moved
                } else {
                    PushOutcome::Rejected(message)
                }
            }
            Err(e) if e.0.contains("HostKeyChanged") => PushOutcome::HostKeyChanged,
            Err(e) if e.0.contains("Cancelled") => PushOutcome::Cancelled,
            Err(e) => PushOutcome::Uncertain(format!(
                "the server rejected the update ({message}), and the tip could not be read back: {e}"
            )),
        }
    }
}

fn https_setup_failure(e: impl std::fmt::Display) -> HttpsError {
    HttpsError::Infrastructure(e.to_string())
}

fn https_failure(e: git2::Error) -> HttpsError {
    let message = e.to_string();
    if e.code() == ErrorCode::Certificate {
        HttpsError::Certificate(message)
    } else {
        HttpsError::Other(message)
    }
}

trait GitResultExt<T> {
    fn spike(self) -> Result<T>;
}

impl<T> GitResultExt<T> for std::result::Result<T, git2::Error> {
    fn spike(self) -> Result<T> {
        self.map_err(|e| SpikeError(e.to_string()))
    }
}

fn git_oid(oid: &Oid) -> Result<git2::Oid> {
    oid.parse()
        .map_err(|e: git2::Error| SpikeError(format!("invalid object ID {oid}: {e}")))
}

fn open_repo(repo: &Path) -> Result<Repository> {
    Repository::open(repo).spike()
}

fn fixed_signature() -> Result<Signature<'static>> {
    Signature::new(
        "Borrow Checker Spike",
        "spike@localhost",
        &Time::new(1_700_000_000, 0),
    )
    .spike()
}

fn empty_tree(repo: &Repository) -> Result<git2::Oid> {
    Ok(repo.treebuilder(None).spike()?.write().spike()?)
}

fn path_components(path: &str) -> Result<Vec<&str>> {
    let components: Vec<&str> = path.split('/').collect();
    if path.is_empty()
        || path.starts_with('/')
        || components
            .iter()
            .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return err(format!("invalid repository path {path:?}"));
    }
    Ok(components)
}

/// Remove one path, pruning trees which become empty. The root itself is
/// retained as an (empty) tree.
fn remove_from_tree(
    repo: &Repository,
    tree_oid: git2::Oid,
    components: &[&str],
    empty_oid: git2::Oid,
) -> Result<git2::Oid> {
    let tree = repo.find_tree(tree_oid).spike()?;
    let mut builder = repo.treebuilder(Some(&tree)).spike()?;
    let name = components[0];

    if components.len() == 1 {
        if builder.get(name).spike()?.is_some() {
            builder.remove(name).spike()?;
            return Ok(builder.write().spike()?);
        }
        return Ok(tree_oid);
    }

    let child = match builder.get(name).spike()? {
        Some(entry) if entry.kind() == Some(ObjectType::Tree) => entry.id(),
        _ => return Ok(tree_oid),
    };
    let new_child = remove_from_tree(repo, child, &components[1..], empty_oid)?;
    if new_child == child {
        return Ok(tree_oid);
    }
    if new_child == empty_oid {
        builder.remove(name).spike()?;
    } else {
        builder.insert(name, new_child, 0o040000).spike()?;
    }
    Ok(builder.write().spike()?)
}

/// Add or replace one blob, creating intermediate trees and replacing a
/// non-tree entry when a nested path requires one.
fn upsert_in_tree(
    repo: &Repository,
    tree_oid: git2::Oid,
    components: &[&str],
    blob: git2::Oid,
    empty_oid: git2::Oid,
) -> Result<git2::Oid> {
    let tree = repo.find_tree(tree_oid).spike()?;
    let mut builder = repo.treebuilder(Some(&tree)).spike()?;
    let name = components[0];

    if components.len() == 1 {
        builder.insert(name, blob, 0o100644).spike()?;
        return Ok(builder.write().spike()?);
    }

    let child = match builder.get(name).spike()? {
        Some(entry) if entry.kind() == Some(ObjectType::Tree) => entry.id(),
        _ => empty_oid,
    };
    let new_child = upsert_in_tree(repo, child, &components[1..], blob, empty_oid)?;
    builder.insert(name, new_child, 0o040000).spike()?;
    Ok(builder.write().spike()?)
}

fn conditional_ref(
    repo: &Repository,
    name: &str,
    new: Option<git2::Oid>,
    expected: Option<&Oid>,
) -> Result<RefUpdate> {
    // The comparison happens only after libgit2 has locked the ref. The lock
    // remains held through set_target/remove and commit, so this is not a
    // check-then-write sequence on an unlocked ref.
    let mut transaction = repo.transaction().spike()?;
    transaction.lock_ref(name).spike()?;
    let actual = match repo.refname_to_id(name) {
        Ok(oid) => Some(oid.to_string()),
        Err(e) if e.code() == ErrorCode::NotFound => None,
        Err(e) => return Err(SpikeError(e.to_string())),
    };
    let matches = match expected {
        Some(expected) => actual.as_deref() == Some(expected),
        None => actual.is_none(),
    };
    if !matches {
        return Ok(RefUpdate::NotAtExpected);
    }

    let signature = fixed_signature()?;
    match new {
        Some(oid) => transaction
            .set_target(name, oid, Some(&signature), "spike conditional update")
            .spike()?,
        None => transaction.remove(name).spike()?,
    }
    transaction.commit().spike()?;
    Ok(RefUpdate::Done)
}

fn sync_entry(path: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_dir() {
        for entry in std::fs::read_dir(path)? {
            sync_entry(&entry?.path())?;
        }
    }
    // File::open also opens a directory on the Unix targets of this spike;
    // sync_all then calls fsync on that directory descriptor. Children are
    // synced before their parent directory.
    File::open(path)?.sync_all()?;
    Ok(())
}

// git2 0.22 does not expose git_remote_create_with_opts or
// GIT_REMOTE_CREATE_SKIP_INSTEADOF, although libgit2 2.0 provides both. These
// are the exact C layouts from libgit2's git2/remote.h.
#[repr(C)]
struct RemoteCreateOptions {
    version: c_uint,
    repository: *mut libgit2_sys::git_repository,
    name: *const c_char,
    fetchspec: *const c_char,
    flags: c_uint,
}

extern "C" {
    fn git_remote_create_with_opts(
        out: *mut *mut libgit2_sys::git_remote,
        url: *const c_char,
        options: *const RemoteCreateOptions,
    ) -> c_int;
}

fn isolated_remote<'repo>(repo: Option<&'repo Repository>, url: &str) -> Result<Remote<'repo>> {
    const GIT_REMOTE_CREATE_OPTIONS_VERSION: c_uint = 1;
    const GIT_REMOTE_CREATE_SKIP_INSTEADOF: c_uint = 1 << 0;

    unsafe {
        libgit2_sys::git_libgit2_init();
    }
    let url = CString::new(url)
        .map_err(|e| SpikeError(format!("the remote URL contains a zero byte: {e}")))?;
    let options = RemoteCreateOptions {
        version: GIT_REMOTE_CREATE_OPTIONS_VERSION,
        repository: repo.map(|r| r.raw()).unwrap_or(ptr::null_mut()),
        name: ptr::null(),
        fetchspec: ptr::null(),
        flags: GIT_REMOTE_CREATE_SKIP_INSTEADOF,
    };
    let mut raw = ptr::null_mut();
    let rc = unsafe { git_remote_create_with_opts(&mut raw, url.as_ptr(), &options) };
    if rc != 0 {
        return Err(SpikeError(git2::Error::last_error(rc).to_string()));
    }
    Ok(unsafe { Remote::from_raw(raw) })
}

#[derive(Default)]
struct CallbackState {
    host_failure: Option<String>,
    credential_offered: bool,
    moved: bool,
    confirmed: bool,
    rejection: Option<String>,
}

fn host_outcome(state: &CallbackState) -> Option<PushOutcome> {
    let failure = state.host_failure.as_deref()?;
    if failure.contains("HostKeyChanged") {
        Some(PushOutcome::HostKeyChanged)
    } else if failure.contains("Cancelled") {
        Some(PushOutcome::Cancelled)
    } else {
        None
    }
}

fn ssh_error(state: &Rc<RefCell<CallbackState>>, error: git2::Error) -> SpikeError {
    if let Some(failure) = state.borrow().host_failure.clone() {
        return SpikeError(failure);
    }
    if error.code() == ErrorCode::Auth {
        SpikeError(format!("Auth: {error}"))
    } else {
        SpikeError(error.to_string())
    }
}

fn decode_public_key(public_key: &str) -> Result<Vec<u8>> {
    let encoded = public_key
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| SpikeError("the pinned host key is not a public key line".into()))?;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded))
        .map_err(|e| SpikeError(format!("invalid pinned host key base64: {e}")))
}

fn invoke_first_contact<'a>(
    callback: &Box<dyn Fn(&HostKeySeen) -> bool + Send + 'a>,
    seen: &HostKeySeen,
) -> Result<bool> {
    Ok(callback(seen))
}

fn remote_callbacks<'a, 'key: 'a>(
    ssh: &'a Ssh<'key>,
    state: &'a Rc<RefCell<CallbackState>>,
) -> RemoteCallbacks<'a> {
    let mut callbacks = RemoteCallbacks::new();

    let certificate_state = Rc::clone(state);
    callbacks.certificate_check(move |cert, _hostname| {
        let hostkey = cert
            .as_hostkey()
            .ok_or_else(|| git2::Error::from_str("the server did not present an SSH host key"))?;
        let raw = hostkey
            .hostkey()
            .ok_or_else(|| git2::Error::from_str("the SSH host key has no raw key blob"))?;
        let kind = hostkey
            .hostkey_type()
            .ok_or_else(|| git2::Error::from_str("the SSH host key has an unknown type"))?;
        let public_key = format!(
            "{} {}",
            kind.name(),
            base64::engine::general_purpose::STANDARD.encode(raw)
        );
        // Tell the probe which key the server presented, before any decision.
        if let Some(report) = ssh.on_host_key_seen {
            report(&HostKeySeen {
                public_key: public_key.clone(),
                fingerprint: spike_common::fingerprint(&public_key),
                host: ssh.endpoint.host.clone(),
                port: ssh.endpoint.port,
            });
        }

        if let Some(pinned) = ssh.pinned_host_key {
            let expected = decode_public_key(pinned).map_err(|e| git2::Error::from_str(&e.0))?;
            if expected != raw {
                let message = format!(
                    "HostKeyChanged: server presented {} at {}:{}",
                    spike_common::fingerprint(&public_key),
                    ssh.endpoint.host,
                    ssh.endpoint.port
                );
                certificate_state.borrow_mut().host_failure = Some(message.clone());
                return Err(git2::Error::from_str(&message));
            }
        } else {
            let seen = HostKeySeen {
                public_key: public_key.clone(),
                fingerprint: spike_common::fingerprint(&public_key),
                host: ssh.endpoint.host.clone(),
                port: ssh.endpoint.port,
            };
            let accepted = match ssh.on_first_contact.as_ref() {
                Some(callback) => match invoke_first_contact(callback, &seen) {
                    Ok(accepted) => accepted,
                    Err(e) => {
                        certificate_state.borrow_mut().host_failure = Some(e.0.clone());
                        return Err(git2::Error::from_str(&e.0));
                    }
                },
                None => false,
            };
            if !accepted {
                let message = format!(
                    "Cancelled: first contact declined {} at {}:{}",
                    seen.fingerprint, seen.host, seen.port
                );
                certificate_state.borrow_mut().host_failure = Some(message.clone());
                return Err(git2::Error::from_str(&message));
            }
        }
        Ok(CertificateCheckStatus::CertificateOk)
    });

    let credential_state = Rc::clone(state);
    callbacks.credentials(move |_url, username_from_url, allowed| {
        if let Some(failure) = credential_state.borrow().host_failure.clone() {
            return Err(git2::Error::from_str(&failure));
        }
        if !allowed.is_ssh_key() {
            return Err(git2::Error::new(
                ErrorCode::Auth,
                ErrorClass::Ssh,
                "Auth: the server did not allow an SSH key",
            ));
        }
        // Offering the same wrong key forever would not terminate. A second
        // request means the first offer was refused, so stop with Auth.
        if credential_state.borrow().credential_offered {
            return Err(git2::Error::new(
                ErrorCode::Auth,
                ErrorClass::Ssh,
                "Auth: the server refused the in-memory SSH key",
            ));
        }
        credential_state.borrow_mut().credential_offered = true;
        let private = std::str::from_utf8(ssh.user_private_key)
            .map_err(|e| git2::Error::from_str(&format!("the private key is not UTF-8: {e}")))?;
        Cred::ssh_key_from_memory(
            username_from_url.unwrap_or(&ssh.endpoint.user),
            Some(ssh.user_public_key),
            private,
            None,
        )
    });

    callbacks
}

fn collect_events(
    repo: &Repository,
    tree: &git2::Tree<'_>,
    prefix: &str,
    out: &mut BTreeMap<String, git2::Oid>,
) -> Result<()> {
    for entry in tree.iter() {
        let name = entry.name().spike()?;
        let path = format!("{prefix}{name}");
        match entry.kind() {
            Some(ObjectType::Tree) => {
                let child = repo.find_tree(entry.id()).spike()?;
                collect_events(repo, &child, &format!("{path}/"), out)?;
            }
            Some(ObjectType::Blob) if path.starts_with("events/") => {
                out.insert(path, entry.id());
            }
            _ => {}
        }
    }
    Ok(())
}

fn events_at(repo: &Repository, commit: git2::Oid) -> Result<BTreeMap<String, git2::Oid>> {
    let commit = repo.find_commit(commit).spike()?;
    let tree = commit.tree().spike()?;
    let mut events = BTreeMap::new();
    collect_events(repo, &tree, "", &mut events)?;
    Ok(events)
}

impl spike_common::Backend for Backend {
    fn name(&self) -> &'static str {
        "git2"
    }

    fn init_bare(&self, repo: &Path) -> Result<()> {
        Repository::init_bare(repo).spike()?;
        Ok(())
    }

    fn commit(
        &self,
        repo: &Path,
        parents: &[&Oid],
        remove: &[&str],
        files: &BTreeMap<String, Vec<u8>>,
        message: &str,
    ) -> Result<Oid> {
        let repo = open_repo(repo)?;
        let parent_commits: Vec<git2::Commit<'_>> = parents
            .iter()
            .map(|oid| repo.find_commit(git_oid(oid)?).spike())
            .collect::<Result<_>>()?;
        let empty_oid = empty_tree(&repo)?;
        let mut tree_oid = match parent_commits.first() {
            Some(parent) => parent.tree_id(),
            None => empty_oid,
        };

        for path in remove {
            let components = path_components(path)?;
            tree_oid = remove_from_tree(&repo, tree_oid, &components, empty_oid)?;
        }
        for (path, contents) in files {
            let components = path_components(path)?;
            let blob = repo.blob(contents).spike()?;
            tree_oid = upsert_in_tree(&repo, tree_oid, &components, blob, empty_oid)?;
        }

        let tree = repo.find_tree(tree_oid).spike()?;
        let parent_refs: Vec<&git2::Commit<'_>> = parent_commits.iter().collect();
        let signature = fixed_signature()?;
        Ok(repo
            .commit(None, &signature, &signature, message, &tree, &parent_refs)
            .spike()?
            .to_string())
    }

    fn read_ref(&self, repo: &Path, name: &str) -> Result<Option<Oid>> {
        let repo = open_repo(repo)?;
        match repo.refname_to_id(name) {
            Ok(oid) => Ok(Some(oid.to_string())),
            Err(e) if e.code() == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(SpikeError(e.to_string())),
        }
    }

    fn set_ref(
        &self,
        repo: &Path,
        name: &str,
        new: &Oid,
        expected: Option<&Oid>,
    ) -> Result<RefUpdate> {
        conditional_ref(&open_repo(repo)?, name, Some(git_oid(new)?), expected)
    }

    fn delete_ref(&self, repo: &Path, name: &str, expected: &Oid) -> Result<RefUpdate> {
        conditional_ref(&open_repo(repo)?, name, None, Some(expected))
    }

    fn set_config(&self, repo: &Path, key: &str, value: Option<&str>) -> Result<()> {
        let repo = open_repo(repo)?;
        let mut config = git2::Config::open(&repo.path().join("config")).spike()?;
        match value {
            Some(value) => config.set_str(key, value).spike()?,
            None => config.remove(key).spike()?,
        }
        Ok(())
    }

    fn sync(&self, repo: &Path, _step: SyncStep) -> Result<SyncMechanism> {
        sync_entry(repo)?;
        Ok(SyncMechanism::AdapterSync)
    }

    fn observe(&self, ssh: &Ssh) -> Result<Vec<(String, Option<Oid>)>> {
        let state = Rc::new(RefCell::new(CallbackState::default()));
        let mut remote = isolated_remote(None, &ssh.url())?;
        let connection = remote
            .connect_auth(Direction::Fetch, Some(remote_callbacks(ssh, &state)), None)
            .map_err(|e| ssh_error(&state, e))?;
        let heads = connection.list().map_err(|e| ssh_error(&state, e))?;
        Ok(heads
            .iter()
            .map(|head| {
                let oid = head.oid();
                (
                    head.name().to_string(),
                    if oid.is_zero() {
                        None
                    } else {
                        Some(oid.to_string())
                    },
                )
            })
            .collect())
    }

    fn fetch_counts(
        &self,
        repo: &Path,
        ssh: &Ssh,
        branch: &str,
        baseline: Option<&Oid>,
    ) -> Result<FetchCounts> {
        let repo = open_repo(repo)?;
        let state = Rc::new(RefCell::new(CallbackState::default()));
        let mut remote = isolated_remote(Some(&repo), &ssh.url())?;
        let mut options = FetchOptions::new();
        options
            .remote_callbacks(remote_callbacks(ssh, &state))
            .update_fetchhead(false)
            .download_tags(AutotagOption::None);
        let source = format!("refs/heads/{branch}");
        remote
            .download(&[source.as_str()], Some(&mut options))
            .map_err(|e| ssh_error(&state, e))?;
        drop(options);

        let destination = format!("refs/heads/{branch}");
        let tip = remote
            .list()
            .map_err(|e| ssh_error(&state, e))?
            .iter()
            .find(|head| head.name() == destination)
            .map(|head| head.oid());
        let Some(tip) = tip else {
            return Ok(FetchCounts {
                tip: None,
                new_commits: 0,
                new_events: 0,
            });
        };
        if tip.is_zero() {
            return Ok(FetchCounts {
                tip: None,
                new_commits: 0,
                new_events: 0,
            });
        }

        let mut walk = repo.revwalk().spike()?;
        walk.push(tip).spike()?;
        let baseline_oid = baseline.map(git_oid).transpose()?;
        if let Some(baseline) = baseline_oid {
            walk.hide(baseline).spike()?;
        }
        let mut new_commits = 0u64;
        for oid in walk {
            oid.spike()?;
            new_commits += 1;
        }

        let new_events_map = events_at(&repo, tip)?;
        let old_events_map = match baseline_oid {
            Some(baseline) => events_at(&repo, baseline)?,
            None => BTreeMap::new(),
        };
        let paths: BTreeSet<&str> = new_events_map
            .keys()
            .map(String::as_str)
            .chain(old_events_map.keys().map(String::as_str))
            .collect();
        let new_events = paths
            .into_iter()
            .filter(|path| new_events_map.get(*path) != old_events_map.get(*path))
            .count() as u64;

        Ok(FetchCounts {
            tip: Some(tip.to_string()),
            new_commits,
            new_events,
        })
    }

    fn push(
        &self,
        repo: &Path,
        ssh: &Ssh,
        oid: &Oid,
        branch: &str,
        expected: Option<&Oid>,
    ) -> Result<PushOutcome> {
        let repo = open_repo(repo)?;
        let new_oid = git_oid(oid)?;
        repo.find_commit(new_oid).spike()?;
        let expected_oid = expected.map(git_oid).transpose()?;
        let destination = format!("refs/heads/{branch}");
        // A raw object ID is the source, not LOCAL_REF or any other ref.
        let refspec = format!("{oid}:{destination}");
        let state = Rc::new(RefCell::new(CallbackState::default()));
        let mut remote = isolated_remote(Some(&repo), &ssh.url())?;
        let mut callbacks = remote_callbacks(ssh, &state);

        let negotiation_state = Rc::clone(&state);
        let negotiation_destination = destination.clone();
        callbacks.push_negotiation(move |updates| {
            let update = updates
                .iter()
                .find(|update| update.dst_refname() == Ok(negotiation_destination.as_str()))
                .ok_or_else(|| {
                    git2::Error::from_str("the push had no update for the requested branch")
                })?;
            // libgit2 names the advertised remote (old) ID `src` and the new
            // local ID `dst` in git_push_update.
            let old_matches = match expected_oid {
                Some(expected) => update.src() == expected,
                None => update.src().is_zero(),
            };
            if update.dst() != new_oid {
                return Err(git2::Error::from_str(
                    "the push update did not contain the requested object ID",
                ));
            }
            if !old_matches {
                negotiation_state.borrow_mut().moved = true;
                return Err(git2::Error::from_str(
                    "Moved: the advertised remote tip differs from expected",
                ));
            }
            Ok(())
        });

        let status_state = Rc::clone(&state);
        let status_destination = destination.clone();
        callbacks.push_update_reference(move |refname, status| {
            if refname == status_destination {
                let mut state = status_state.borrow_mut();
                match status {
                    Some(message) => state.rejection = Some(message.to_string()),
                    None => state.confirmed = true,
                }
            }
            Ok(())
        });

        let mut options = PushOptions::new();
        options.remote_callbacks(callbacks);
        let result = remote.push(&[refspec.as_str()], Some(&mut options));
        drop(options);

        if let Some(outcome) = host_outcome(&state.borrow()) {
            return Ok(outcome);
        }
        if let Some(failure) = state.borrow().host_failure.clone() {
            return Err(SpikeError(failure));
        }
        if state.borrow().moved {
            return Ok(PushOutcome::Moved);
        }
        if let Some(message) = state.borrow().rejection.clone() {
            return Ok(self.classify_rejection(ssh, branch, expected, message));
        }

        match result {
            Ok(()) if state.borrow().confirmed => Ok(PushOutcome::Confirmed),
            Ok(()) => Ok(PushOutcome::Uncertain(
                "the push returned without a per-ref status for the requested branch".into(),
            )),
            Err(e) if e.code() == ErrorCode::Auth => Ok(PushOutcome::Auth),
            Err(e) if e.code() == ErrorCode::NotFastForward => {
                Ok(PushOutcome::Rejected(e.to_string()))
            }
            Err(e)
                if matches!(
                    e.class(),
                    ErrorClass::Net | ErrorClass::Ssh | ErrorClass::Os
                ) || matches!(e.code(), ErrorCode::Eof | ErrorCode::Timeout) =>
            {
                Ok(PushOutcome::Network)
            }
            Err(e) => Ok(PushOutcome::Uncertain(e.to_string())),
        }
    }

    fn https_observe(
        &self,
        url: &str,
        user: Option<&str>,
        token: Option<&str>,
    ) -> std::result::Result<Vec<(String, Option<Oid>)>, HttpsError> {
        // The certificate of the server is left to libgit2, which checks it
        // against the trust store of the platform before any credentials.
        // The remote belongs to an exclusively created temporary repository:
        // git2 registers its TLS streams when a repository is opened. tempfile
        // removes only the directory it created, after the connection and
        // repository have been dropped, on success or error.
        let dir = tempfile::Builder::new()
            .prefix("spike-git2-https-")
            .tempdir()
            .map_err(https_setup_failure)?;
        let owner = Repository::init_bare(dir.path()).map_err(https_setup_failure)?;
        let mut remote = isolated_remote(Some(&owner), url).map_err(https_setup_failure)?;
        let mut callbacks = RemoteCallbacks::new();
        let user = user.map(str::to_string);
        let token = token.map(str::to_string);
        callbacks.credentials(move |_url, _name, allowed| match (&user, &token) {
            (Some(user), Some(token)) if allowed.is_user_pass_plaintext() => {
                Cred::userpass_plaintext(user, token)
            }
            _ => Err(git2::Error::from_str(
                "Auth: the server asked for credentials that were not given",
            )),
        });
        let connection = remote
            .connect_auth(Direction::Fetch, Some(callbacks), None)
            .map_err(https_failure)?;
        let heads = connection.list().map_err(https_failure)?;
        Ok(heads
            .iter()
            .map(|head| {
                let oid = head.oid();
                (
                    head.name().to_string(),
                    if oid.is_zero() {
                        None
                    } else {
                        Some(oid.to_string())
                    },
                )
            })
            .collect())
    }

    fn key_path(&self) -> &'static str {
        "RemoteCallbacks::credentials calls Cred::ssh_key_from_memory with the supplied OpenSSH private-key bytes and public-key line; no key file, agent, or credential helper is used."
    }

    fn config_isolation(&self) -> &'static str {
        "Every remote is created with git_remote_create_with_opts and GIT_REMOTE_CREATE_SKIP_INSTEADOF (through a small FFI binding missing from git2 0.22), so repository, global, and system insteadOf/pushInsteadOf rules are not applied to the supplied URL."
    }

    fn conditional_update_api(&self) -> &'static str {
        "git2::Transaction::lock_ref holds the ref lock while its target is compared with expected; set_target or remove followed by Transaction::commit performs the update under that same lock."
    }

    fn push_classification(&self) -> &'static str {
        "push_negotiation checks PushUpdate::src, the old object ID copied from the server's advertised tip, against expected before any update is sent. A per-ref refusal is classified by a fresh observe and an exact tip comparison, not by parsing server text; local non-fast-forward errors are Rejected."
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spike_common::Backend as _;
    use std::path::PathBuf;
    use std::process::Output;

    /// An exclusively allocated test directory, removed when dropped. The
    /// guard owns only the directory tempfile allocated; pre-existing data in
    /// the shared temporary directory is never touched.
    struct TestDir {
        path: PathBuf,
        _guard: tempfile::TempDir,
    }

    impl TestDir {
        fn new() -> Self {
            let guard = tempfile::TempDir::new()
                .expect("could not allocate the test directory exclusively");
            let path = guard.path().to_path_buf();
            Self {
                path,
                _guard: guard,
            }
        }
    }

    fn git(repo: &Path, args: &[&str]) -> Output {
        println!("$ git --git-dir {} {}", repo.display(), args.join(" "));
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        print!("{stdout}");
        if !stdout.ends_with('\n') {
            println!();
        }
        eprint!("{stderr}");
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            eprintln!();
        }
        output
    }

    fn git_ok(repo: &Path, args: &[&str]) -> String {
        let output = git(repo, args);
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn files(items: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
        items
            .iter()
            .map(|(path, contents)| (path.to_string(), contents.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn https_setup_failures_are_infrastructure() {
        let missing_tmpdir = std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the configured TMPDIR does not exist",
        );
        assert!(matches!(
            https_setup_failure(missing_tmpdir),
            HttpsError::Infrastructure(_)
        ));

        // A URL which cannot be converted to a C string fails while creating
        // the isolated remote, before any connection is attempted.
        let result =
            Backend::new().https_observe("https://example.invalid/\0/repository", None, None);
        assert!(matches!(result, Err(HttpsError::Infrastructure(_))));
    }

    #[test]
    fn https_transport_classification_uses_the_native_certificate_code() {
        let certificate = git2::Error::new(
            ErrorCode::Certificate,
            ErrorClass::Ssl,
            "server certificate is invalid",
        );
        assert!(matches!(
            https_failure(certificate),
            HttpsError::Certificate(_)
        ));

        for code in [ErrorCode::GenericError, ErrorCode::Auth] {
            let transport = git2::Error::new(code, ErrorClass::Ssl, "the transport failed");
            assert!(matches!(https_failure(transport), HttpsError::Other(_)));
        }
    }

    #[test]
    fn remote_creation_ignores_repository_url_rewrites() {
        let temp = TestDir::new();
        let repo_path = temp.path.join("bare");
        std::fs::create_dir(&repo_path).unwrap();
        let backend = Backend::new();
        backend.init_bare(&repo_path).unwrap();
        let bound = "ssh://spike@127.0.0.1:2222/repository";
        let decoy = "ssh://spike@127.0.0.1:2223/";
        for kind in ["insteadOf", "pushInsteadOf"] {
            backend
                .set_config(&repo_path, &format!("url.{decoy:?}.{kind}"), Some(bound))
                .unwrap();
        }

        let repo = open_repo(&repo_path).unwrap();
        let remote = isolated_remote(Some(&repo), bound).unwrap();
        assert_eq!(remote.url().unwrap(), bound);
        assert_eq!(remote.pushurl().unwrap(), None);
        println!("repository insteadOf and pushInsteadOf left the remote URL unchanged");
    }

    #[test]
    fn local_operations_match_git_cli() {
        let temp = TestDir::new();
        let repo_path = temp.path.join("bare");
        std::fs::create_dir(&repo_path).unwrap();
        let backend = Backend::new();
        backend.init_bare(&repo_path).unwrap();

        let a_files = files(&[
            ("README", "root\n"),
            ("events/expense.created/a.json", "{\"id\":\"a\"}\n"),
            ("events/obsolete.json", "obsolete\n"),
        ]);
        let a = backend
            .commit(&repo_path, &[], &[], &a_files, "root")
            .unwrap();
        let b_files = files(&[
            ("README", "replacement\n"),
            ("events/expense.created/b.json", "{\"id\":\"b\"}\n"),
        ]);
        let b = backend
            .commit(
                &repo_path,
                &[&a],
                &["events/obsolete.json"],
                &b_files,
                "second",
            )
            .unwrap();
        let x = backend
            .commit(
                &repo_path,
                &[&a],
                &[],
                &files(&[("side.txt", "other parent\n")]),
                "side",
            )
            .unwrap();
        let merge = backend
            .commit(
                &repo_path,
                &[&b, &x],
                &["events/expense.created/a.json"],
                &files(&[("events/group.created/g.json", "{\"id\":\"g\"}\n")]),
                "merge",
            )
            .unwrap();

        let commit_text = git_ok(&repo_path, &["cat-file", "-p", &merge]);
        assert!(
            commit_text.contains("author Borrow Checker Spike <spike@localhost> 1700000000 +0000")
        );
        assert!(commit_text
            .contains("committer Borrow Checker Spike <spike@localhost> 1700000000 +0000"));
        let parent_line = git_ok(&repo_path, &["log", "--format=%P", "-1", &merge]);
        assert_eq!(parent_line.trim(), format!("{b} {x}"));
        let tree_listing = git_ok(&repo_path, &["ls-tree", "-r", "--name-only", &merge]);
        let paths: Vec<&str> = tree_listing.lines().collect();
        assert_eq!(
            paths,
            vec![
                "README",
                "events/expense.created/b.json",
                "events/group.created/g.json",
            ]
        );
        assert_eq!(
            git_ok(
                &repo_path,
                &["show", &format!("{merge}:events/expense.created/b.json")],
            ),
            "{\"id\":\"b\"}\n"
        );

        const REF: &str = "refs/borrow-checker/log";
        assert_eq!(backend.read_ref(&repo_path, REF).unwrap(), None);
        assert_eq!(
            backend.set_ref(&repo_path, REF, &a, None).unwrap(),
            RefUpdate::Done
        );
        assert_eq!(
            backend.set_ref(&repo_path, REF, &b, None).unwrap(),
            RefUpdate::NotAtExpected
        );
        assert_eq!(backend.read_ref(&repo_path, REF).unwrap(), Some(a.clone()));
        assert_eq!(
            backend.set_ref(&repo_path, REF, &b, Some(&a)).unwrap(),
            RefUpdate::Done
        );
        assert_eq!(
            backend.set_ref(&repo_path, REF, &a, Some(&a)).unwrap(),
            RefUpdate::NotAtExpected
        );
        assert_eq!(backend.read_ref(&repo_path, REF).unwrap(), Some(b.clone()));
        let refs = git_ok(&repo_path, &["for-each-ref"]);
        assert!(refs.contains(REF));
        assert_eq!(
            backend.delete_ref(&repo_path, REF, &a).unwrap(),
            RefUpdate::NotAtExpected
        );
        assert_eq!(
            backend.delete_ref(&repo_path, REF, &b).unwrap(),
            RefUpdate::Done
        );
        assert_eq!(backend.read_ref(&repo_path, REF).unwrap(), None);
        assert_eq!(
            backend.delete_ref(&repo_path, REF, &b).unwrap(),
            RefUpdate::NotAtExpected
        );
        assert_eq!(
            backend.set_ref(&repo_path, REF, &a, Some(&b)).unwrap(),
            RefUpdate::NotAtExpected
        );

        backend
            .set_config(&repo_path, "borrowchecker.test", Some("x y z"))
            .unwrap();
        assert_eq!(
            git_ok(&repo_path, &["config", "--get", "borrowchecker.test"]).trim(),
            "x y z"
        );
        backend
            .set_config(&repo_path, "borrowchecker.test", None)
            .unwrap();
        assert!(!git(&repo_path, &["config", "--get", "borrowchecker.test"])
            .status
            .success());

        for step in [
            SyncStep::Objects,
            SyncStep::ConfigSet,
            SyncStep::RefSet,
            SyncStep::RefSetSecond,
            SyncStep::RefDelete,
            SyncStep::ConfigRemove,
        ] {
            assert_eq!(
                backend.sync(&repo_path, step).unwrap(),
                SyncMechanism::AdapterSync
            );
        }
        assert!(free_bytes(&repo_path).unwrap() > 0);
        println!(
            "local git2 operations and git CLI checks passed in {}",
            repo_path.display()
        );
    }
}
