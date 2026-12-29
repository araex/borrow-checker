//! OS secret store for git backend credentials (PAT, SSH key bytes,
//! passphrase), so they never rest as plaintext in the app-state file.
//!
//! Platform backends (all from the keyring-rs ecosystem's stable store
//! crates, target-gated in `slint/Cargo.toml`):
//!
//! - macOS: login Keychain (`apple-native-keyring-store`).
//! - Linux: freedesktop Secret Service over D-Bus, pure-Rust zbus
//!   (`zbus-secret-service-keyring-store`). Under Flatpak this needs the
//!   `--talk-name=org.freedesktop.secrets` finish-arg (see the manifest).
//! - Android: Android Keystore + SharedPreferences ciphertext
//!   (`android-native-keyring-store`), built on an owned `AndroidContext`
//!   over the running NativeActivity — no ndk-context init, no app Java code.
//!
//! When no OS store is reachable (headless Linux without a session bus, a
//! Flatpak without the D-Bus permission, …) the store degrades to
//! [`SecretStore::File`]: credentials stay inline in the app-state file
//! (mode 0600, the pre-existing behavior) and the shell surfaces
//! [`FALLBACK_WARNING`] in the UI. The degradation is decided once per
//! process at first use; operation-time failures of an OS store are NOT
//! silently downgraded — they surface as errors instead.
//!
//! Test/e2e isolation: the `BORROWCHECKER_SECRET_STORE` env override
//! (`file` | `os` | `memory`) wins; when unset, the `BORROWCHECKER_CONFIG`
//! override (tests/e2e) implies the file store so tests never touch a real
//! OS keychain. Otherwise the OS store is auto-detected once and cached.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use keyring_core::{CredentialStore, Entry, Error};

/// The keychain/Secret-Service service name for all app credentials.
/// Matches the Flatpak app ID; stable across releases so stored credentials
/// survive app updates.
pub const SERVICE: &str = "io.github.araex.BorrowChecker";

/// Probe entry user: a read of this absent entry proves the store is
/// reachable without creating anything.
const PROBE_USER: &str = "__borrowchecker_probe__";

/// User-visible warning shown when credentials rest in the app-state file
/// because no OS secret store was reachable.
pub const FALLBACK_WARNING: &str = "No OS secret store available — git credentials are stored unencrypted in the app config file (owner-only permissions).";

/// Where git credentials rest.
pub enum SecretStore {
    /// An OS secret store (Keychain / Secret Service / Android Keystore).
    Os(Arc<CredentialStore>),
    /// No OS store reachable: credentials stay inline in the app-state file.
    File,
    /// In-memory store with the OS-store semantics; for tests only.
    Memory(Mutex<HashMap<String, Vec<u8>>>),
}

impl SecretStore {
    /// An in-memory store behaving like an OS store (credentials kept out of
    /// the app-state file). Tests use this to exercise the store-reference
    /// config path without touching a real keychain.
    pub fn memory() -> Self {
        SecretStore::Memory(Mutex::new(HashMap::new()))
    }

    /// Whether credentials can be kept out of the app-state file (OS store or
    /// the in-memory test store).
    pub fn is_os_backed(&self) -> bool {
        matches!(self, SecretStore::Os(_) | SecretStore::Memory(_))
    }

    /// Short kind name for logs.
    pub fn kind(&self) -> &'static str {
        match self {
            SecretStore::Os(_) => "os",
            SecretStore::File => "file",
            SecretStore::Memory(_) => "memory",
        }
    }

    /// The user-visible warning when credentials would rest in the
    /// app-state file; `None` when an OS store is in use.
    pub fn warning(&self) -> Option<&'static str> {
        match self {
            SecretStore::File => Some(FALLBACK_WARNING),
            _ => None,
        }
    }

    /// Store `value` under `key`. Only valid on OS-backed stores; the file
    /// store keeps credentials inline (callers branch on [`is_os_backed`]).
    pub fn put(&self, key: &str, value: &[u8]) -> Result<(), String> {
        match self {
            SecretStore::Os(store) => Entry::new_in_store(store, SERVICE, key)
                .and_then(|entry| entry.set_secret(value))
                .map_err(|e| e.to_string()),
            SecretStore::Memory(map) => {
                map.lock().unwrap().insert(key.to_string(), value.to_vec());
                Ok(())
            }
            SecretStore::File => {
                Err("the file store keeps credentials inline in the app-state file".to_string())
            }
        }
    }

    /// Load the value stored under `key`; `Ok(None)` when absent.
    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        match self {
            SecretStore::Os(store) => {
                let entry = Entry::new_in_store(store, SERVICE, key).map_err(|e| e.to_string())?;
                match entry.get_secret() {
                    Ok(bytes) => Ok(Some(bytes)),
                    Err(Error::NoEntry) => Ok(None),
                    Err(e) => Err(e.to_string()),
                }
            }
            SecretStore::Memory(map) => Ok(map.lock().unwrap().get(key).cloned()),
            SecretStore::File => {
                Err("the file store keeps credentials inline in the app-state file".to_string())
            }
        }
    }

    /// Delete the value stored under `key`; absent entries are not an error.
    pub fn delete(&self, key: &str) -> Result<(), String> {
        match self {
            SecretStore::Os(store) => {
                let entry = Entry::new_in_store(store, SERVICE, key).map_err(|e| e.to_string())?;
                match entry.delete_credential() {
                    Ok(()) | Err(Error::NoEntry) => Ok(()),
                    Err(e) => Err(e.to_string()),
                }
            }
            SecretStore::Memory(map) => {
                map.lock().unwrap().remove(key);
                Ok(())
            }
            SecretStore::File => {
                Err("the file store keeps credentials inline in the app-state file".to_string())
            }
        }
    }
}

/// The store key for a git remote's credentials: derived from the remote URL
/// (same sha256[:16] hex as the default repo dir), so credentials never carry
/// over to a different endpoint — a changed URL reads a different key.
pub fn credentials_key(remote_url: Option<&str>) -> String {
    match remote_url {
        Some(url) => {
            use sha2::Digest;
            let hex = format!("{:x}", sha2::Sha256::digest(url.as_bytes()));
            format!("git-credentials:{}", &hex[..16])
        }
        // A git backend without a remote never authenticates; the constant
        // key keeps the "never plaintext when an OS store exists" invariant.
        None => "git-credentials:no-remote".to_string(),
    }
}

/// The process-wide store, resolved once from the environment (see the
/// module documentation) and cached.
pub fn global() -> &'static SecretStore {
    static STORE: OnceLock<SecretStore> = OnceLock::new();
    STORE.get_or_init(|| {
        let store = match std::env::var("BORROWCHECKER_SECRET_STORE").as_deref() {
            Ok("file") => SecretStore::File,
            Ok("memory") => SecretStore::memory(),
            Ok("os") => detect(),
            Ok(other) => {
                tracing::warn!(
                    "unknown BORROWCHECKER_SECRET_STORE value '{other}'; auto-detecting"
                );
                detect_auto()
            }
            Err(_) => detect_auto(),
        };
        tracing::info!(store = store.kind(), "secret store selected");
        store
    })
}

/// Auto-detection with the tests/e2e shortcut: a `BORROWCHECKER_CONFIG`
/// override implies the file store so test runs never touch a real OS
/// keychain (override with `BORROWCHECKER_SECRET_STORE=os` to combine them).
fn detect_auto() -> SecretStore {
    if std::env::var_os("BORROWCHECKER_CONFIG").is_some() {
        return SecretStore::File;
    }
    detect()
}

/// Detect the platform OS store, falling back to the file store (with a
/// logged warning) when none is reachable.
fn detect() -> SecretStore {
    match os_store() {
        Ok(store) => SecretStore::Os(store),
        Err(error) => {
            tracing::warn!(
                %error,
                "no OS secret store reachable; git credentials will rest in the app config file (mode 0600)"
            );
            SecretStore::File
        }
    }
}

/// A read of an absent probe entry proves the store is reachable without
/// creating anything: `NoEntry` (or a value) means available, any other
/// error means unavailable.
fn probe(store: &Arc<CredentialStore>) -> Result<(), String> {
    let entry = Entry::new_in_store(store, SERVICE, PROBE_USER).map_err(|e| e.to_string())?;
    match entry.get_secret() {
        Ok(_) | Err(Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(target_os = "macos")]
fn os_store() -> Result<Arc<CredentialStore>, String> {
    let store = apple_native_keyring_store::keychain::Store::new().map_err(|e| e.to_string())?;
    let store: Arc<CredentialStore> = store;
    probe(&store)?;
    Ok(store)
}

#[cfg(target_os = "linux")]
fn os_store() -> Result<Arc<CredentialStore>, String> {
    let store = zbus_secret_service_keyring_store::Store::new().map_err(|e| e.to_string())?;
    let store: Arc<CredentialStore> = store;
    probe(&store)?;
    Ok(store)
}

#[cfg(target_os = "android")]
fn os_store() -> Result<Arc<CredentialStore>, String> {
    crate::android_jni::with_jni_err(|env, activity| {
        // An owned context over the running NativeActivity: no ndk-context
        // initialization and no app Java code are needed.
        let context = android_native_keyring_store::AndroidContext::new(env, activity)
            .map_err(|e| format!("Android context: {e}"))?;
        // StoreConfig is #[non_exhaustive]: build it from Default and set the
        // fields (a dedicated SharedPreferences file + Keystore alias).
        let mut config = android_native_keyring_store::by_store::store::StoreConfig::default();
        config.name = "borrowchecker".to_string();
        config.filename = "borrowchecker-secrets".to_string();
        let store = android_native_keyring_store::Store::new_with_context(context, config)
            .map_err(|e| format!("Android keystore store: {e}"))?;
        let store: Arc<CredentialStore> = store;
        probe(&store)?;
        Ok(store)
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
fn os_store() -> Result<Arc<CredentialStore>, String> {
    Err("no OS secret store support on this platform".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_roundtrips_and_deletes() {
        let store = SecretStore::memory();
        assert!(store.is_os_backed());
        assert_eq!(store.get("k").unwrap(), None);
        store.put("k", b"secret-bytes").unwrap();
        assert_eq!(store.get("k").unwrap(), Some(b"secret-bytes".to_vec()));
        store.delete("k").unwrap();
        assert_eq!(store.get("k").unwrap(), None);
        // Deleting an absent key is not an error.
        store.delete("k").unwrap();
    }

    #[test]
    fn file_store_rejects_put_get_delete_and_warns() {
        let store = SecretStore::File;
        assert!(!store.is_os_backed());
        assert_eq!(store.warning(), Some(FALLBACK_WARNING));
        assert!(store.put("k", b"v").is_err());
        assert!(store.get("k").is_err());
        assert!(store.delete("k").is_err());
    }

    #[test]
    fn credentials_key_derives_from_the_remote_url() {
        use sha2::Digest;
        let expected = format!(
            "git-credentials:{}",
            &format!(
                "{:x}",
                sha2::Sha256::digest(b"git@example.com:group/repo.git")
            )[..16]
        );
        assert_eq!(
            credentials_key(Some("git@example.com:group/repo.git")),
            expected
        );
        assert_eq!(
            credentials_key(Some("git@example.com:group/repo.git")),
            credentials_key(Some("git@example.com:group/repo.git")),
            "same URL hashes to the same key"
        );
        assert_ne!(
            credentials_key(Some("git@example.com:group/repo.git")),
            credentials_key(Some("git@example.com:group/other.git")),
            "different URLs hash to different keys"
        );
        assert_eq!(credentials_key(None), "git-credentials:no-remote");
    }
}
