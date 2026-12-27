//! Backend selection: the local-only app-state file `{"backend": …,
//! "backend_config": {…}}` read once at startup. Missing/invalid → the app
//! boots into the backend-setup screen. Never synced, never exported.
//!
//! Locations: `$BORROWCHECKER_CONFIG` override (tests/e2e), else
//! `$XDG_CONFIG_HOME/borrowchecker/config.json` (or `~/.config/...`), else the
//! system temp dir. TODO(Android): app-private dir via the activity context.

use std::path::PathBuf;

use borrowchecker_storage::{Reducer, Storage, StorageError};
use borrowchecker_storage_git::{GitConfig, GitStorage};
use borrowchecker_storage_json::JsonFile;
use serde::{Deserialize, Serialize};

/// `backend_config` for the local JSON-file backend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonBackendConfig {
    pub path: PathBuf,
}

/// The typed app-state: `{"backend": <enum>, "backend_config": <object>}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "backend", content = "backend_config", rename_all = "lowercase")]
pub enum BackendConfig {
    Git(GitConfig),
    Json(JsonBackendConfig),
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
pub fn read_app_state() -> Option<BackendConfig> {
    read_app_state_from(&app_state_path())
}

pub fn read_app_state_from(path: &std::path::Path) -> Option<BackendConfig> {
    let bytes = std::fs::read(path).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(config) => Some(config),
        Err(e) => {
            eprintln!("ignoring invalid app-state at {}: {e}", path.display());
            None
        }
    }
}

/// Write the app-state file with owner-only permissions.
pub fn write_app_state(config: &BackendConfig) -> Result<(), StorageError> {
    write_app_state_to(&app_state_path(), config)
}

pub fn write_app_state_to(path: &std::path::Path, config: &BackendConfig) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(config)
        .map_err(|e| StorageError::Corrupt(e.to_string()))?;
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Default bare-repo directory for a git remote URL:
/// `<data>/repos/<sha256(url)[:16]>/`.
pub fn default_repo_dir(remote_url: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    remote_url.hash(&mut h);
    let hex = format!("{:016x}", h.finish());
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("borrowchecker").join("repos").join(hex)
}

/// Construct the backend selected by the app-state.
pub fn open_storage(config: &BackendConfig, reducer: Reducer) -> Result<Box<dyn Storage>, StorageError> {
    match config {
        BackendConfig::Git(git) => {
            Ok(Box::new(GitStorage::open(git.clone(), reducer)?))
        }
        BackendConfig::Json(json) => {
            Ok(Box::new(JsonFile::open(json.path.clone(), reducer)))
        }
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
            let credentials = backend_config
                .get("credentials")
                .cloned()
                .filter(|v| !v.is_null())
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| format!("invalid credentials: {e}"))?
                .unwrap_or_default();
            Ok(BackendConfig::Git(GitConfig {
                repo_dir: default_repo_dir(&remote_url),
                remote_url: Some(remote_url),
                branch: "main".to_string(),
                author_name: "BorrowChecker".to_string(),
                author_email: "borrowchecker@localhost".to_string(),
                credentials,
            }))
        }
        "json" => {
            // XDG_DATA_HOME (not XDG_RUNTIME_DIR): the runtime dir is tmpfs and
            // wiped on reboot — and inside a Flatpak sandbox — which would lose
            // all state. Persistent on desktop and under ~/.var/app/<id>/data
            // in a Flatpak.
            let base = json_state_base(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"));
            Ok(BackendConfig::Json(JsonBackendConfig {
                path: base.join("borrowchecker").join("state.json"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use borrowchecker_storage::testing as storage_testing;
    use uuid::Uuid;

    #[test]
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
        let cfg = backend_config_from_setup(
            "git",
            &serde_json::json!({
                "remote_url": "git@example.com:group/repo.git",
                "credentials": { "ssh_key": ["test-key-path", "test-passphrase"] }
            }),
        )
        .unwrap();
        match cfg {
            BackendConfig::Git(git) => {
                assert_eq!(git.remote_url.as_deref(), Some("git@example.com:group/repo.git"));
                assert_eq!(git.branch, "main");
                assert!(git.repo_dir.to_string_lossy().contains("repos"));
                let (path, pass) = git.credentials.ssh_key.unwrap();
                assert_eq!(path.to_string_lossy(), "test-key-path");
                assert_eq!(pass.unwrap().expose(), "test-passphrase");
            }
            _ => panic!("expected git backend"),
        }
        assert!(backend_config_from_setup("git", &serde_json::json!({ "remote_url": "  " })).is_err());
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
    }

    #[test]
    fn app_state_roundtrip_and_factory_switch_migrates_data() {
        let dir = std::env::temp_dir().join(format!("borrowchecker-config-test-{}", Uuid::new_v4()));
        let git_cfg = backend_config_from_setup(
            "git",
            &serde_json::json!({ "remote_url": dir.join("remote.git").to_str().unwrap() }),
        )
        .unwrap();
        // init the "remote" so the git backend can clone-less open locally
        borrowchecker_storage_git::repo::init_bare(&dir.join("remote.git")).unwrap();

        let git = open_storage(&git_cfg, storage_testing::dummy_reducer()).unwrap();
        let change = storage_testing::change(Uuid::new_v4(), 0, vec![storage_testing::entry(Uuid::new_v4(), "expense.created", None)]);
        assert_eq!(git.commit(&change).unwrap(), 1);

        // Switch backend: export from git, import into json.
        let json_path = dir.join("state.json");
        let json_cfg = BackendConfig::Json(JsonBackendConfig { path: json_path });
        let exported = git.export().unwrap();
        let json = open_storage(&json_cfg, storage_testing::dummy_reducer()).unwrap();
        json.import(exported).unwrap();
        let loaded = json.load().unwrap().unwrap();
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.state, serde_json::json!({ "events": 1 }));
        assert_eq!(
            json.lookup_change(&change).unwrap(),
            Some(borrowchecker_storage::LookupOutcome::CommittedIdentical)
        );

        // app-state file round-trips through the tagged enum shape.
        let path = dir.join("config.json");
        write_app_state_to(&path, &git_cfg).unwrap();
        let read_back = read_app_state_from(&path).expect("app-state written");
        match read_back {
            BackendConfig::Git(g) => assert_eq!(g.branch, "main"),
            _ => panic!("expected git"),
        }
        let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["backend"], "git");
        assert!(raw["backend_config"].is_object());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
