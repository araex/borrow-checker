//! Backend selection: the local-only app-state file `{"backend": …,
//! "backend_config": {…}}` read once at startup. Missing/invalid → the app
//! boots into the backend-setup screen. Never synced, never exported.
//!
//! Opening another backend never transfers the current dataset implicitly:
//! the destination is opened (bound, and initialized when fresh) and
//! validate-loaded BEFORE the current handle is replaced, and the old handle
//! is retained untouched when any step fails. Credentials never carry over
//! to a different endpoint.
//!
//! Locations: `$BORROWCHECKER_CONFIG` override (tests/e2e), else
//! `$XDG_CONFIG_HOME/borrowchecker/config.json` (or `~/.config/...`), else the
//! system temp dir. TODO(Android): app-private dir via the activity context.
//!
//! Credentials at rest: `GitConfig.credentials` (SSH key bytes, passphrase,
//! HTTPS token) live in the OS secret store (macOS Keychain, freedesktop
//! Secret Service, Android Keystore — see `secret_store.rs`), never in this
//! file: the app-state carries only a `credentials_ref` key derived from the
//! remote URL. When no OS store is reachable the store degrades to the file
//! fallback — credentials stay inline as plaintext JSON (mode 0600, the
//! pre-store behavior) and the shell shows a warning banner. Existing
//! plaintext app-state files are migrated into the OS store once at startup
//! ([`migrate_app_state`]). Mitigations in force either way: the app-state
//! file is 0600; private key material exists on disk only inside exclusively
//! created 0600 temporary files for the duration of a connection (storage-git
//! `creds::KeyFile`, removed afterwards and swept at next-start recovery) and
//! is never echoed to logs, URLs, config or journals.

use std::path::PathBuf;

use borrowchecker_storage::{Reducer, Storage, StorageError};
use borrowchecker_storage_git::creds::RemoteCredentials;
use borrowchecker_storage_git::{GitConfig, GitStorage, creds, store_lock};

use crate::secret_store::{self, SecretStore};
use borrowchecker_storage_json::JsonFile;
use serde::{Deserialize, Serialize};

/// `backend_config` for the local JSON-file backend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonBackendConfig {
    pub path: PathBuf,
    /// The previous Git backend's non-secret remainder, stashed when switching
    /// away from Git so the remote URL and its local repo dir survive a
    /// Git -> JSON -> Git round-trip — including across an app restart (the
    /// app-state file is the only carrier). Credentials are deliberately NOT
    /// stashed: they are never duplicated outside the Git backend config.
    /// Absent in app-state files written before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_git: Option<StashedGitConfig>,
}

/// The stashed remainder of a previous Git backend: only what the setup form
/// prefill and the switch-back reuse need — the remote URL and the local repo
/// dir (so an unchanged URL never re-downloads into a new hashed dir,
/// orphaning the existing clone). Never credentials.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StashedGitConfig {
    pub remote_url: String,
    pub repo_dir: PathBuf,
}

/// The typed app-state: `{"backend": <enum>, "backend_config": <object>}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "backend", content = "backend_config", rename_all = "lowercase")]
pub enum BackendConfig {
    Git(Box<GitConfig>),
    Json(JsonBackendConfig),
}

impl BackendConfig {
    /// A log-safe description of the chosen backend: the kind plus a
    /// non-secret identifier (the sha256-derived repo dir for git, the state
    /// file path for json). Credentials and the remote URL are never
    /// included — URLs can embed `user:token@` userinfo.
    pub fn describe(&self) -> String {
        match self {
            BackendConfig::Git(git) => format!("git repo_dir={}", git.repo_dir.display()),
            BackendConfig::Json(json) => format!("json path={}", json.path.display()),
        }
    }
}

pub fn app_state_path() -> PathBuf {
    if let Some(p) = std::env::var_os("BORROWCHECKER_CONFIG") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("borrowchecker").join("config.json")
}

/// Read the app-state file. Missing or invalid → `None` (first-run setup).
/// Git credentials are hydrated from the OS secret store when the file
/// carries a `credentials_ref` (see the module documentation).
pub fn read_app_state() -> Option<BackendConfig> {
    read_app_state_from(&app_state_path())
}

pub fn read_app_state_from(path: &std::path::Path) -> Option<BackendConfig> {
    read_app_state_from_with(path, secret_store::global())
}

/// [`read_app_state_from`] with an explicit store (tests; the production
/// readers use the process-wide [`secret_store::global`]).
pub fn read_app_state_from_with(
    path: &std::path::Path,
    store: &SecretStore,
) -> Option<BackendConfig> {
    let bytes = std::fs::read(path).ok()?;
    match decode_app_state(&bytes, store) {
        Some(config) => Some(config),
        None => {
            tracing::warn!("ignoring invalid app-state at {}", path.display());
            None
        }
    }
}

/// Write the app-state file with owner-only permissions. Git credentials go
/// to the OS secret store when one is available (the file then carries only
/// a `credentials_ref`); with the file fallback they stay inline (0600).
/// Never log the bytes written here.
pub fn write_app_state(config: &BackendConfig) -> Result<(), StorageError> {
    write_app_state_to(&app_state_path(), config)
}

/// Delete the app-state file, unconfiguring the device (first-run setup on
/// the next launch). A missing file is already unconfigured: `Ok(())`.
/// The git credential entry referenced by the file is deleted from the OS
/// secret store as well (best-effort, after the file removal), so removing
/// the storage does not orphan the secret.
pub fn remove_app_state() -> Result<(), StorageError> {
    remove_app_state_with(&app_state_path(), secret_store::global())
}

/// [`remove_app_state`] with an explicit path and store (tests).
pub fn remove_app_state_with(
    path: &std::path::Path,
    store: &SecretStore,
) -> Result<(), StorageError> {
    // Read the previous file first: it names the credential entry to delete.
    let previous = std::fs::read(path).ok();
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(StorageError::Io(e)),
    }
    if let Some(bytes) = previous
        && let Some(key) = git_credentials_key_in(&bytes)
        && store.is_os_backed()
        && let Err(e) = store.delete(&key)
    {
        tracing::warn!(%e, "could not delete the credential entry from the OS store");
    }
    Ok(())
}

/// Delete the backend's local data without a live `Storage` handle — the
/// backend failed to open, so no adapter exists to `clear()`. Mirrors what
/// `clear()` removes for each backend kind: the git clone directory (under
/// the store lock, as `GitStorage::clear` does) or the JSON state file.
/// Missing data is already clear: `Ok(())`.
pub fn clear_local_data(config: &BackendConfig) -> Result<(), StorageError> {
    match config {
        BackendConfig::Git(git) => {
            // `StoreLock::acquire` fails on a missing directory before the
            // tolerant remove below is reached, so check first.
            if !git.repo_dir.exists() {
                return Ok(());
            }
            let _lock = store_lock::StoreLock::acquire(&git.repo_dir)?;
            match std::fs::remove_dir_all(&git.repo_dir) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(StorageError::Io(e)),
            }
        }
        BackendConfig::Json(json) => match std::fs::remove_file(&json.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StorageError::Io(e)),
        },
    }
}

pub fn write_app_state_to(
    path: &std::path::Path,
    config: &BackendConfig,
) -> Result<(), StorageError> {
    write_app_state_to_with(path, config, secret_store::global())
}

/// [`write_app_state_to`] with an explicit store (tests; the production
/// writers use the process-wide [`secret_store::global`]).
pub fn write_app_state_to_with(
    path: &std::path::Path,
    config: &BackendConfig,
    store: &SecretStore,
) -> Result<(), StorageError> {
    // The previous file informs the stale credential cleanup below.
    let previous = std::fs::read(path).ok();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = encode_app_state(config, store)?;
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    delete_stale_credentials(previous.as_deref(), config, store);
    Ok(())
}

/// Move legacy inline (plaintext) git credentials from the app-state file
/// into the OS store, rewriting the file with a `credentials_ref`. Runs once
/// at startup; a no-op when there is nothing to migrate or no OS store is
/// available (the file fallback keeps the inline copy and the shell warns in
/// the UI). Returns whether the file was rewritten.
pub fn migrate_app_state() -> Result<bool, StorageError> {
    migrate_app_state_at(&app_state_path(), secret_store::global())
}

/// [`migrate_app_state`] with an explicit path and store (tests).
pub fn migrate_app_state_at(
    path: &std::path::Path,
    store: &SecretStore,
) -> Result<bool, StorageError> {
    if !store.is_os_backed() {
        return Ok(false);
    }
    let Ok(bytes) = std::fs::read(path) else {
        return Ok(false);
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(false);
    };
    if value.get("backend").and_then(|b| b.as_str()) != Some("git") {
        return Ok(false);
    }
    let Some(config_value) = value.get("backend_config") else {
        return Ok(false);
    };
    let Ok(state) = serde_json::from_value::<GitAppState>(config_value.clone()) else {
        return Ok(false);
    };
    // Already migrated (or nothing to migrate): leave the file untouched.
    if state.credentials_ref.is_some() {
        return Ok(false);
    }
    let Some(credentials) = state.credentials.filter(|c| !c.is_empty()) else {
        return Ok(false);
    };
    let config = BackendConfig::Git(Box::new(GitConfig {
        repo_dir: state.repo_dir,
        remote_url: state.remote_url,
        credentials,
        home_dir: state.home_dir,
    }));
    tracing::info!(
        path = %path.display(),
        "migrating inline git credentials into the OS secret store"
    );
    write_app_state_to_with(path, &config, store)?;
    Ok(true)
}

/// The persisted shape of the git backend config. Field names match
/// `GitConfig`'s, so pre-store app-state files keep parsing. `credentials`
/// is the legacy inline copy (read always; written only with the file
/// fallback), `credentials_ref` the OS-store key (written when an OS store
/// is available).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GitAppState {
    repo_dir: PathBuf,
    #[serde(default)]
    remote_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credentials: Option<RemoteCredentials>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credentials_ref: Option<String>,
    #[serde(default)]
    home_dir: Option<PathBuf>,
}

/// Serialize the app-state, moving git credentials into the OS store when
/// one is available. The store write happens here, before the file write, so
/// a store failure aborts the save instead of silently falling back to
/// plaintext.
fn encode_app_state(config: &BackendConfig, store: &SecretStore) -> Result<Vec<u8>, StorageError> {
    let (backend, backend_config) = match config {
        BackendConfig::Git(git) => {
            let mut state = GitAppState {
                repo_dir: git.repo_dir.clone(),
                remote_url: git.remote_url.clone(),
                credentials: None,
                credentials_ref: None,
                home_dir: git.home_dir.clone(),
            };
            if store.is_os_backed() {
                if !git.credentials.is_empty() {
                    let key = secret_store::credentials_key(git.remote_url.as_deref());
                    let blob = serde_json::to_vec(&git.credentials)
                        .map_err(|e| StorageError::Corrupt(e.to_string()))?;
                    store.put(&key, &blob).map_err(|e| {
                        StorageError::Io(std::io::Error::other(format!(
                            "could not save credentials to the OS secret store: {e}"
                        )))
                    })?;
                    state.credentials_ref = Some(key);
                }
            } else {
                // File fallback: inline, exactly the pre-store shape.
                state.credentials = Some(git.credentials.clone());
            }
            (
                "git",
                serde_json::to_value(state).map_err(|e| StorageError::Corrupt(e.to_string()))?,
            )
        }
        BackendConfig::Json(json) => (
            "json",
            serde_json::to_value(json).map_err(|e| StorageError::Corrupt(e.to_string()))?,
        ),
    };
    serde_json::to_vec_pretty(&serde_json::json!({
        "backend": backend,
        "backend_config": backend_config,
    }))
    .map_err(|e| StorageError::Corrupt(e.to_string()))
}

/// Parse the app-state bytes, hydrating git credentials from the OS store
/// when the file carries a `credentials_ref`. Lenient like the pre-store
/// reader: an unparseable file yields `None`; a credential hydration failure
/// yields the config with empty credentials (logged) so a transient store
/// failure cannot destroy the reference on the next save.
fn decode_app_state(bytes: &[u8], store: &SecretStore) -> Option<BackendConfig> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let backend = value.get("backend")?.as_str()?;
    let config_value = value.get("backend_config")?.clone();
    match backend {
        "git" => {
            let state: GitAppState = serde_json::from_value(config_value).ok()?;
            let credentials = hydrate_credentials(&state, store);
            Some(BackendConfig::Git(Box::new(GitConfig {
                repo_dir: state.repo_dir,
                remote_url: state.remote_url,
                credentials,
                home_dir: state.home_dir,
            })))
        }
        "json" => serde_json::from_value(config_value)
            .ok()
            .map(BackendConfig::Json),
        other => {
            tracing::warn!("ignoring app-state with unknown backend '{other}'");
            None
        }
    }
}

/// Resolve the credentials of a parsed git app-state: the OS-store reference
/// when present (hydrated), else the legacy inline copy.
fn hydrate_credentials(state: &GitAppState, store: &SecretStore) -> RemoteCredentials {
    if let Some(key) = &state.credentials_ref {
        if !store.is_os_backed() {
            tracing::warn!(
                "app-state references OS-store credentials ({key}) but no OS store is available; credentials read as empty"
            );
            return RemoteCredentials::default();
        }
        return match store.get(key) {
            Ok(Some(blob)) => match serde_json::from_slice(&blob) {
                Ok(credentials) => credentials,
                Err(e) => {
                    tracing::warn!("stored credentials under {key} are unreadable: {e}");
                    RemoteCredentials::default()
                }
            },
            Ok(None) => {
                tracing::warn!("no credentials stored under {key} in the OS store");
                RemoteCredentials::default()
            }
            Err(e) => {
                tracing::warn!("could not read credentials under {key} from the OS store: {e}");
                RemoteCredentials::default()
            }
        };
    }
    state.credentials.clone().unwrap_or_default()
}

/// Best-effort removal of the previous git credential entry when the new
/// app-state no longer references it: switching away from git, or to a
/// different remote URL (credentials never carry to a different endpoint).
/// Same-URL writes never delete — an empty credential set there means a
/// hydration failure, not an intentional clear (the setup form's empty
/// secret means "keep the stored credential"), and deleting would destroy a
/// still-valid store entry.
fn delete_stale_credentials(previous: Option<&[u8]>, config: &BackendConfig, store: &SecretStore) {
    if !store.is_os_backed() {
        return;
    }
    let Some(bytes) = previous else {
        return;
    };
    let Some(old_key) = git_credentials_key_in(bytes) else {
        return;
    };
    let keep = match config {
        BackendConfig::Git(git) => {
            secret_store::credentials_key(git.remote_url.as_deref()) == old_key
        }
        BackendConfig::Json(_) => false,
    };
    if !keep && let Err(e) = store.delete(&old_key) {
        tracing::warn!(%e, "could not delete the stale credential entry from the OS store");
    }
}

/// The store key of the git credentials a raw app-state file references
/// (via `credentials_ref`, or legacy non-empty inline credentials).
fn git_credentials_key_in(bytes: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if value.get("backend")?.as_str()? != "git" {
        return None;
    }
    let state: GitAppState = serde_json::from_value(value.get("backend_config")?.clone()).ok()?;
    if let Some(key) = state.credentials_ref {
        return Some(key);
    }
    if state.credentials.as_ref().is_some_and(|c| !c.is_empty()) {
        return Some(secret_store::credentials_key(state.remote_url.as_deref()));
    }
    None
}

/// The app-owned credential home (known_hosts, temporary key files), next to
/// the app-state file. `GitConfig::home_dir` must match this directory.
pub fn credential_home_dir() -> PathBuf {
    app_state_path()
        .parent()
        .map(|parent| parent.join("credentials"))
        .unwrap_or_else(|| std::env::temp_dir().join("borrowchecker-credentials"))
}

/// Establish the app-owned credential home once at startup, before any worker
/// or connection exists. Idempotent (checked via the ownership marker). The
/// process `HOME` is deliberately NOT mutated — that would silently relocate
/// the app's own XDG paths (config/data/cache) under the credential home; the
/// SSH transport is handed the known_hosts path explicitly instead.
pub fn initialize_credential_home() -> Result<(), StorageError> {
    let home = credential_home_dir();
    if creds::home_is_initialized(&home) {
        return Ok(());
    }
    creds::initialize_credential_home(&home)
}

/// Default bare-repo directory for a git remote URL:
/// `<data>/repos/<sha256(url)[:16]>/`.
pub fn default_repo_dir(remote_url: &str) -> PathBuf {
    use sha2::Digest;
    let hex = format!("{:x}", sha2::Sha256::digest(remote_url.as_bytes()));
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("borrowchecker").join("repos").join(&hex[..16])
}

/// Construct the backend selected by the app-state.
///
/// A git backend binds on open. A bound store without a dataset manifest is
/// initialized explicitly here — before trait erasure — which publishes the
/// manifest to a fresh remote or adopts the remote's existing dataset; an
/// established cached store (manifest present) skips this and reopens
/// offline.
pub fn open_storage(
    config: &BackendConfig,
    reducer: Reducer,
) -> Result<Box<dyn Storage>, StorageError> {
    match config {
        BackendConfig::Git(git) => {
            let mut git = (**git).clone();
            if git.home_dir.is_none() {
                git.home_dir = Some(credential_home_dir());
            }
            let storage = GitStorage::open(git, reducer)?;
            if storage.remote().is_some() {
                let initialized =
                    matches!(storage.load()?, Some(state) if state.manifest.is_some());
                if !initialized {
                    storage.initialize_dataset()?;
                }
            }
            Ok(Box::new(storage))
        }
        BackendConfig::Json(json) => Ok(Box::new(JsonFile::open(json.path.clone(), reducer))),
    }
}

/// In-app recovery for a `RemoteUninitialized` sync failure on an
/// ESTABLISHED store (protocol section 7, case 113): re-open the configured
/// backend and run the explicit dataset initializer, which publishes the
/// manifest alone through the conditional push (a lost initialization race
/// adopts the winner only when the local cache is fully pristine; a
/// structurally invalid local log is refused before anything is published).
///
/// Unlike [`open_storage`] — which skips initialization when the local cache
/// already carries a manifest, exactly the established-store case where
/// ordinary sync refuses to publish — this always runs the initializer.
/// Returns the recovered backend; the caller replaces its storage handle and
/// retries the sync.
pub fn recover_uninitialized_remote(
    config: &BackendConfig,
    reducer: Reducer,
) -> Result<Box<dyn Storage>, StorageError> {
    match config {
        BackendConfig::Git(git) => {
            let mut git = (**git).clone();
            if git.home_dir.is_none() {
                git.home_dir = Some(credential_home_dir());
            }
            let storage = GitStorage::open(git, reducer)?;
            storage.initialize_dataset()?;
            Ok(Box::new(storage))
        }
        // A local JSON-file backend has no remote; there is nothing to
        // recover — return it opened as-is.
        BackendConfig::Json(json) => Ok(Box::new(JsonFile::open(json.path.clone(), reducer))),
    }
}

/// Build a `BackendConfig` from the setup screen's raw `backend_config` value
/// (`remote_url` + optional `credentials`).
pub fn backend_config_from_setup(
    backend: &str,
    backend_config: &serde_json::Value,
) -> Result<BackendConfig, String> {
    match backend {
        "git" => {
            let remote_url = backend_config
                .get("remote_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if remote_url.is_empty() {
                return Err("Enter a remote URL or a local repository path.".to_string());
            }
            let credentials = credentials_from_setup(backend_config.get("credentials"))?;
            Ok(BackendConfig::Git(Box::new(GitConfig {
                repo_dir: default_repo_dir(&remote_url),
                remote_url: Some(remote_url),
                credentials,
                home_dir: Some(credential_home_dir()),
            })))
        }
        "json" => {
            // XDG_DATA_HOME (not XDG_RUNTIME_DIR): the runtime dir is tmpfs and
            // wiped on reboot — and inside a Flatpak sandbox — which would lose
            // all state. Persistent on desktop and under ~/.var/app/<id>/data
            // in a Flatpak.
            let base = json_state_base(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"));
            Ok(BackendConfig::Json(JsonBackendConfig {
                path: base.join("borrowchecker").join("state.json"),
                // The stash is attached by the shell's switch path, which
                // reads the previous app-state; a bare setup build has none.
                previous_git: None,
            }))
        }
        other => Err(format!("unknown backend: {other}")),
    }
}

/// Base directory for the default JSON state file: `$XDG_DATA_HOME`, else
/// `~/.local/share`, else the temp dir. Pure so tests don't touch the env.
fn json_state_base(
    xdg_data_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    xdg_data_home
        .map(PathBuf::from)
        .or_else(|| home.map(|h| PathBuf::from(h).join(".local").join("share")))
        .unwrap_or_else(std::env::temp_dir)
}

/// Resolve the setup form's secret field before it reaches core.
///
/// An https remote takes an access token: surrounding whitespace is trimmed
/// (a token copied from a file or terminal often carries a trailing newline,
/// which would otherwise fail auth with a misleading 401; PATs never contain
/// whitespace). The token is never read from a file — paste the token itself.
/// For any other remote the field accepts a path to an SSH key file: the file
/// is read here and its CONTENTS are passed through the setup secret, so core
/// emits the key bytes in storage-git's native shape and the credentials
/// round-trip with no file bridge on the way back. Key contents pasted
/// directly (anything that is not a path to an existing file) pass through
/// unchanged.
pub fn resolve_setup_secret(remote_url: &str, text: &str) -> Result<String, String> {
    if remote_url.trim().starts_with("https://") {
        return Ok(text.trim().to_string());
    }
    let path = std::path::Path::new(text);
    if text.is_empty() || !path.is_file() {
        return Ok(text.to_string());
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Couldn't read the SSH key file at {}: {e}", path.display()))?;
    String::from_utf8(bytes)
        .map_err(|_| format!("The SSH key file at {} is not valid UTF-8.", path.display()))
}

/// Translate the setup form's credentials value into the storage-git
/// credential shape. Core emits storage-git's native serde shape exactly —
/// `{"https_token": <pat>}` for https remotes or
/// `{"ssh_key": {"private_key": <byte array>, "passphrase": <optional>}}`
/// for ssh remotes (key contents, never a path) — so the value deserializes
/// straight into `RemoteCredentials` with no file bridge.
fn credentials_from_setup(value: Option<&serde_json::Value>) -> Result<RemoteCredentials, String> {
    let Some(value) = value else {
        return Ok(RemoteCredentials::default());
    };
    if value.is_null() {
        return Ok(RemoteCredentials::default());
    }
    serde_json::from_value(value.clone()).map_err(|e| format!("Invalid credentials: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn json_state_base_prefers_xdg_data_home_and_is_persistent() {
        use std::ffi::OsString;
        let base = json_state_base(
            Some(OsString::from("/run/user/1000/app-data")),
            Some(OsString::from("/home/u")),
        );
        assert_eq!(base, PathBuf::from("/run/user/1000/app-data"));
        // HOME fallback: ~/.local/share, never the tmpfs runtime dir
        let base = json_state_base(None, Some(OsString::from("/home/u")));
        assert_eq!(base, PathBuf::from("/home/u/.local/share"));
        // last resort: temp dir (Android e2e seeding relies on this)
        let base = json_state_base(None, None);
        assert_eq!(base, std::env::temp_dir());
    }

    #[test]
    fn setup_fields_build_a_git_config_with_hashed_repo_dir() {
        // Core's emitted ssh shape: key contents as a byte array + optional
        // passphrase, deserialized straight into RemoteCredentials.
        let cfg = backend_config_from_setup(
            "git",
            &serde_json::json!({
                "remote_url": "git@example.com:group/repo.git",
                "credentials": { "ssh_key": {
                    "private_key": b"test-key-bytes".to_vec(),
                    "passphrase": "test-passphrase",
                } }
            }),
        )
        .unwrap();
        match cfg {
            BackendConfig::Git(git) => {
                assert_eq!(
                    git.remote_url.as_deref(),
                    Some("git@example.com:group/repo.git")
                );
                assert!(git.repo_dir.to_string_lossy().contains("repos"));
                assert_eq!(git.home_dir, Some(credential_home_dir()));
                let key = git.credentials.ssh_key.unwrap();
                assert_eq!(key.private_key, b"test-key-bytes");
                assert_eq!(key.passphrase.unwrap().expose(), "test-passphrase");
            }
            _ => panic!("expected git backend"),
        }
        assert!(
            backend_config_from_setup("git", &serde_json::json!({ "remote_url": "  " })).is_err()
        );
        assert!(backend_config_from_setup("nope", &serde_json::json!({})).is_err());
        assert!(matches!(
            backend_config_from_setup("json", &serde_json::json!({})),
            Ok(BackendConfig::Json(_))
        ));
        // https token parses too
        let cfg = backend_config_from_setup(
            "git",
            &serde_json::json!({
                "remote_url": "https://example.com/g/r.git",
                "credentials": { "https_token": "test-token" }
            }),
        )
        .unwrap();
        match cfg {
            BackendConfig::Git(git) => {
                assert_eq!(git.credentials.https_token.unwrap().expose(), "test-token")
            }
            _ => panic!("expected git backend"),
        }
        // An omitted passphrase (core skips the field when empty) deserializes
        // as None, matching SshKey's skip_serializing_if.
        let cfg = backend_config_from_setup(
            "git",
            &serde_json::json!({
                "remote_url": "git@example.com:group/repo.git",
                "credentials": { "ssh_key": { "private_key": b"test-key-bytes".to_vec() } }
            }),
        )
        .unwrap();
        match cfg {
            BackendConfig::Git(git) => {
                assert!(git.credentials.ssh_key.unwrap().passphrase.is_none())
            }
            _ => panic!("expected git backend"),
        }
        // The legacy [path, passphrase] pair shape is rejected: there is no
        // file bridge anymore, and a malformed shape is a setup error.
        assert!(
            backend_config_from_setup(
                "git",
                &serde_json::json!({
                    "remote_url": "git@example.com:group/repo.git",
                    "credentials": { "ssh_key": ["/tmp/id_ed25519", "pw"] }
                }),
            )
            .is_err()
        );
        assert!(
            backend_config_from_setup(
                "git",
                &serde_json::json!({
                    "remote_url": "git@example.com:group/repo.git",
                    "credentials": { "ssh_key": { "private_key": "not-a-byte-array" } }
                }),
            )
            .is_err()
        );
    }

    #[test]
    fn default_repo_dir_uses_sha256_of_the_remote_url() {
        use sha2::Digest;
        let expected = format!(
            "{:x}",
            sha2::Sha256::digest(b"git@example.com:group/repo.git")
        );
        let dir = default_repo_dir("git@example.com:group/repo.git");
        assert!(
            dir.to_string_lossy().ends_with(&expected[..16]),
            "repo dir {} ends with sha256[:16] {expected}",
            dir.display()
        );
        assert_eq!(
            default_repo_dir("git@example.com:group/repo.git"),
            dir,
            "same URL hashes to the same dir"
        );
        assert_ne!(
            default_repo_dir("git@example.com:group/other.git"),
            dir,
            "different URLs hash to different dirs"
        );
    }

    #[test]
    fn setup_secret_reads_a_picked_key_file_into_contents() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-secret-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let key_path = dir.join("id_ed25519");
        std::fs::write(&key_path, b"test-key-bytes").unwrap();
        let key = key_path.to_str().unwrap();

        // ssh remote: a key file path is read and its contents pass through.
        assert_eq!(
            resolve_setup_secret("git@example.com:group/repo.git", key).unwrap(),
            "test-key-bytes"
        );
        // Pasted contents (not a path to an existing file) pass through.
        assert_eq!(
            resolve_setup_secret("git@example.com:group/repo.git", "test-key-bytes").unwrap(),
            "test-key-bytes"
        );
        assert!(
            resolve_setup_secret("git@example.com:group/repo.git", "")
                .unwrap()
                .is_empty()
        );
        // https remotes never read the secret as a file, even when the text
        // names an existing file.
        assert_eq!(
            resolve_setup_secret("https://example.com/g/r.git", key).unwrap(),
            key
        );
        // A key file that is not valid UTF-8 is a setup error.
        let bad_path = dir.join("bad-key");
        std::fs::write(&bad_path, [0xff, 0xfe]).unwrap();
        assert!(
            resolve_setup_secret("git@example.com:group/repo.git", bad_path.to_str().unwrap())
                .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn https_secret_is_trimmed_but_never_read_from_a_file() {
        // A token copied from a file or terminal often carries a trailing
        // newline; it must not reach the credential (GitHub answers 401).
        assert_eq!(
            resolve_setup_secret("https://example.com/g/r.git", "  tok-en\t\n").unwrap(),
            "tok-en"
        );
        assert_eq!(
            resolve_setup_secret("https://example.com/g/r.git", "\r\n").unwrap(),
            ""
        );
        // Whitespace-free input is unchanged.
        assert_eq!(
            resolve_setup_secret("https://example.com/g/r.git", "tok-en").unwrap(),
            "tok-en"
        );
        // The token is still never read from a file, even when the text
        // names an existing file (documented decision; the field label says
        // to paste the token itself).
        let dir = std::env::temp_dir().join(format!("borrowchecker-trim-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let key_path = dir.join("pat.txt");
        std::fs::write(&key_path, "file-contents\n").unwrap();
        let key = key_path.to_str().unwrap();
        assert_eq!(
            resolve_setup_secret("https://example.com/g/r.git", key).unwrap(),
            key
        );
        // The SSH branch is untouched: key file contents pass through as-is.
        assert_eq!(
            resolve_setup_secret("git@example.com:group/repo.git", key).unwrap(),
            "file-contents\n"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_state_roundtrips_through_the_tagged_enum_shape() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let git_cfg = backend_config_from_setup(
            "git",
            &serde_json::json!({ "remote_url": dir.join("remote.git").to_str().unwrap() }),
        )
        .unwrap();

        let path = dir.join("config.json");
        write_app_state_to_with(&path, &git_cfg, &SecretStore::File).unwrap();
        let read_back =
            read_app_state_from_with(&path, &SecretStore::File).expect("app-state written");
        match read_back {
            BackendConfig::Git(g) => {
                assert_eq!(
                    g.remote_url.as_deref(),
                    Some(dir.join("remote.git").to_str().unwrap())
                );
                assert_eq!(g.home_dir, Some(credential_home_dir()));
            }
            _ => panic!("expected git"),
        }
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["backend"], "git");
        assert!(raw["backend_config"].is_object());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_app_state_without_the_stash_field_still_reads() {
        // App-state files written before the previous_git field existed must
        // keep reading (Option + serde default; read_app_state is lenient).
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"backend":"json","backend_config":{"path":"/tmp/state.json"}}"#,
        )
        .unwrap();
        let read_back =
            read_app_state_from_with(&path, &SecretStore::File).expect("old app-state still reads");
        match read_back {
            BackendConfig::Json(json) => {
                assert_eq!(json.path, PathBuf::from("/tmp/state.json"));
                assert!(json.previous_git.is_none());
            }
            _ => panic!("expected json"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn previous_git_stash_roundtrips_through_the_app_state_file() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let cfg = BackendConfig::Json(JsonBackendConfig {
            path: dir.join("state.json"),
            previous_git: Some(StashedGitConfig {
                remote_url: "git@example.com:group/repo.git".to_string(),
                repo_dir: dir.join("repo.git"),
            }),
        });
        write_app_state_to_with(&path, &cfg, &SecretStore::File).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            raw["backend_config"]["previous_git"]["remote_url"],
            "git@example.com:group/repo.git"
        );
        let read_back =
            read_app_state_from_with(&path, &SecretStore::File).expect("app-state written");
        match read_back {
            BackendConfig::Json(json) => {
                let stash = json.previous_git.expect("stash persisted");
                assert_eq!(stash.remote_url, "git@example.com:group/repo.git");
                assert_eq!(stash.repo_dir, dir.join("repo.git"));
            }
            _ => panic!("expected json"),
        }
        // Without a stash the field is not written at all, so files stay in
        // the old shape.
        let plain = BackendConfig::Json(JsonBackendConfig {
            path: dir.join("state.json"),
            previous_git: None,
        });
        write_app_state_to_with(&path, &plain, &SecretStore::File).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(raw["backend_config"].get("previous_git").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_a_fresh_bound_git_store_initializes_the_dataset() {
        let dir = std::env::temp_dir().join(format!("borrowchecker-open-test-{}", Uuid::new_v4()));
        let remote = dir.join("remote.git");
        borrowchecker_storage_git::repo::init_bare(&remote).unwrap();
        let mut git_cfg = backend_config_from_setup(
            "git",
            &serde_json::json!({ "remote_url": remote.to_str().unwrap() }),
        )
        .unwrap();
        // Keep the clone and the credential home inside the test's temp
        // dir: the derived defaults resolve against the real XDG data and
        // config home, which every test run would pollute. Unit tests must
        // not mutate process env (parallel tests read it), so override the
        // paths explicitly instead.
        if let BackendConfig::Git(git) = &mut git_cfg {
            git.repo_dir = dir.join("clone");
            git.home_dir = Some(dir.join("credentials"));
        }

        let storage = open_storage(&git_cfg, crate::persist::reducer()).unwrap();
        assert!(
            dir.join("clone").exists(),
            "clone stays inside the test's temp dir"
        );
        let loaded = storage.load().unwrap().expect("initialized dataset");
        assert!(
            loaded.manifest.is_some(),
            "initialize_dataset published a manifest"
        );
        assert_eq!(loaded.version, 1);

        // Reopening the established store keeps the dataset identity.
        let reopened = open_storage(&git_cfg, crate::persist::reducer()).unwrap();
        let again = reopened.load().unwrap().expect("dataset still present");
        assert_eq!(again.manifest, loaded.manifest);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn git_config_with_token(url: &str, token: &str) -> BackendConfig {
        backend_config_from_setup(
            "git",
            &serde_json::json!({
                "remote_url": url,
                "credentials": { "https_token": token }
            }),
        )
        .unwrap()
    }

    fn read_raw(path: &std::path::Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn os_backed_store_keeps_credentials_out_of_the_file() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        let store = SecretStore::memory();
        let url = "https://example.com/group/repo.git";
        let cfg = git_config_with_token(url, "test-token");
        write_app_state_to_with(&path, &cfg, &store).unwrap();

        // The file carries only the reference, never the token.
        let key = secret_store::credentials_key(Some(url));
        let raw = read_raw(&path);
        assert_eq!(
            raw["backend_config"]["credentials_ref"].as_str(),
            Some(key.as_str())
        );
        assert!(raw["backend_config"].get("credentials").is_none());
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(
            !written.contains("test-token"),
            "token must not rest in the file"
        );

        // The blob lives in the store; a read hydrates it back.
        let blob = store.get(&key).unwrap().expect("credentials in the store");
        let stored: RemoteCredentials = serde_json::from_slice(&blob).unwrap();
        assert_eq!(stored.https_token.unwrap().expose(), "test-token");
        let read_back = read_app_state_from_with(&path, &store).expect("app-state written");
        match read_back {
            BackendConfig::Git(git) => {
                assert_eq!(git.credentials.https_token.unwrap().expose(), "test-token");
            }
            _ => panic!("expected git"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_fallback_writes_credentials_inline() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        let url = "https://example.com/group/repo.git";
        let cfg = git_config_with_token(url, "test-token");
        write_app_state_to_with(&path, &cfg, &SecretStore::File).unwrap();

        // The pre-store shape: inline credentials, no reference.
        let raw = read_raw(&path);
        assert_eq!(
            raw["backend_config"]["credentials"]["https_token"].as_str(),
            Some("test-token")
        );
        assert!(raw["backend_config"].get("credentials_ref").is_none());
        let read_back =
            read_app_state_from_with(&path, &SecretStore::File).expect("app-state written");
        match read_back {
            BackendConfig::Git(git) => {
                assert_eq!(git.credentials.https_token.unwrap().expose(), "test-token");
            }
            _ => panic!("expected git"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pre-store app-state file (inline plaintext credentials).
    fn write_legacy_file(path: &std::path::Path, url: &str, token: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "backend": "git",
                "backend_config": {
                    "repo_dir": "/tmp/repo",
                    "remote_url": url,
                    "credentials": { "https_token": token },
                    "home_dir": null
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn legacy_inline_credentials_still_read() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        let url = "https://example.com/group/repo.git";
        write_legacy_file(&path, url, "legacy-token");

        let read_back =
            read_app_state_from_with(&path, &SecretStore::memory()).expect("legacy file reads");
        match read_back {
            BackendConfig::Git(git) => {
                assert_eq!(
                    git.credentials.https_token.unwrap().expose(),
                    "legacy-token"
                );
            }
            _ => panic!("expected git"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrate_moves_inline_credentials_into_the_store() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        let url = "https://example.com/group/repo.git";
        write_legacy_file(&path, url, "legacy-token");
        let store = SecretStore::memory();

        assert!(migrate_app_state_at(&path, &store).unwrap());
        // The file now carries only the reference; the token is in the store.
        let key = secret_store::credentials_key(Some(url));
        let raw = read_raw(&path);
        assert_eq!(
            raw["backend_config"]["credentials_ref"].as_str(),
            Some(key.as_str())
        );
        assert!(raw["backend_config"].get("credentials").is_none());
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("legacy-token")
        );
        assert!(store.get(&key).unwrap().is_some());
        // The migrated file hydrates on read.
        match read_app_state_from_with(&path, &store).expect("migrated file reads") {
            BackendConfig::Git(git) => {
                assert_eq!(
                    git.credentials.https_token.unwrap().expose(),
                    "legacy-token"
                );
            }
            _ => panic!("expected git"),
        }
        // Idempotent: a second run changes nothing.
        assert!(!migrate_app_state_at(&path, &store).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrate_is_a_no_op_with_the_file_fallback() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        write_legacy_file(&path, "https://example.com/group/repo.git", "legacy-token");
        let before = std::fs::read(&path).unwrap();

        assert!(!migrate_app_state_at(&path, &SecretStore::File).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), before, "file untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_endpoints_replaces_the_store_entry() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        let store = SecretStore::memory();
        let url_a = "https://example.com/a/repo.git";
        let url_b = "https://example.com/b/repo.git";
        write_app_state_to_with(&path, &git_config_with_token(url_a, "token-a"), &store).unwrap();
        write_app_state_to_with(&path, &git_config_with_token(url_b, "token-b"), &store).unwrap();

        let key_a = secret_store::credentials_key(Some(url_a));
        let key_b = secret_store::credentials_key(Some(url_b));
        assert_eq!(store.get(&key_a).unwrap(), None, "stale entry deleted");
        assert!(store.get(&key_b).unwrap().is_some());
        assert_eq!(
            read_raw(&path)["backend_config"]["credentials_ref"].as_str(),
            Some(key_b.as_str())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_url_rewrite_with_empty_credentials_keeps_the_store_entry() {
        // An empty credential set on a same-URL write means a hydration
        // failure, not an intentional clear: the store entry must survive.
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        let store = SecretStore::memory();
        let url = "https://example.com/group/repo.git";
        write_app_state_to_with(&path, &git_config_with_token(url, "test-token"), &store).unwrap();
        let key = secret_store::credentials_key(Some(url));

        let empty =
            backend_config_from_setup("git", &serde_json::json!({ "remote_url": url })).unwrap();
        write_app_state_to_with(&path, &empty, &store).unwrap();
        assert!(
            store.get(&key).unwrap().is_some(),
            "store entry survives a same-URL empty write"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_to_json_deletes_the_store_entry() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        let store = SecretStore::memory();
        let url = "https://example.com/group/repo.git";
        write_app_state_to_with(&path, &git_config_with_token(url, "test-token"), &store).unwrap();
        let key = secret_store::credentials_key(Some(url));
        assert!(store.get(&key).unwrap().is_some());

        let json = BackendConfig::Json(JsonBackendConfig {
            path: dir.join("state.json"),
            previous_git: None,
        });
        write_app_state_to_with(&path, &json, &store).unwrap();
        assert_eq!(
            store.get(&key).unwrap(),
            None,
            "entry deleted on switch-away"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ref_without_an_os_store_reads_empty_credentials() {
        // Fail closed: a referenced credential is never copied into the file.
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        let url = "https://example.com/group/repo.git";
        let store = SecretStore::memory();
        write_app_state_to_with(&path, &git_config_with_token(url, "test-token"), &store).unwrap();

        match read_app_state_from_with(&path, &SecretStore::File).expect("file still parses") {
            BackendConfig::Git(git) => {
                assert!(git.credentials.is_empty(), "no plaintext copy is made");
            }
            _ => panic!("expected git"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_app_state_deletes_the_file_and_the_store_entry() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        let url = "https://example.com/group/repo.git";
        let store = SecretStore::memory();
        write_app_state_to_with(&path, &git_config_with_token(url, "test-token"), &store).unwrap();
        let key = secret_store::credentials_key(Some(url));
        assert!(store.get(&key).unwrap().is_some());

        remove_app_state_with(&path, &store).unwrap();
        assert!(!path.exists(), "app-state file deleted");
        assert_eq!(
            store.get(&key).unwrap(),
            None,
            "credential entry deleted from the store"
        );
        // A missing file is already unconfigured: not an error.
        remove_app_state_with(&path, &store).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
