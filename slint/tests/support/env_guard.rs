//! Process-env isolation for integration tests that touch app-state or
//! data-home paths.
//!
//! Included via `#[path]` so Cargo does not treat this file as its own
//! integration test. [`EnvGuard::new`] points `BORROWCHECKER_CONFIG` and
//! `XDG_DATA_HOME` at a fresh per-test temp directory — which also makes
//! `secret_store::detect_auto` choose the file store, never a real OS
//! keychain — and restores the previous values on drop. The process-env
//! mutex is held for the guard's whole lifetime, so guard-using tests
//! serialize against each other within the test binary; a lock poisoned by
//! a panicking test is taken over, not propagated (the guard's drop still
//! restored the environment during the unwind).
//!
//! Unit tests inside `src/` must NOT mutate process env: tests in one
//! binary run in parallel and the path helpers read these vars. They use
//! explicit temp paths instead (see CONTRIBUTING.md).

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Points the app-state and data home at a per-test temp directory for the
/// guard's lifetime, holding the process-env mutex. Create at most one
/// guard per test: a second live guard on the same thread would deadlock
/// on the non-reentrant mutex.
pub struct EnvGuard {
    /// The per-test temp directory: app-state at `dir/config.json`, data
    /// home at `dir/data`.
    pub dir: PathBuf,
    old_config: Option<OsString>,
    old_data: Option<OsString>,
    _lock: MutexGuard<'static, ()>,
}

impl EnvGuard {
    /// Lock the process env and redirect the app-state and data home into a
    /// fresh temp directory tagged `tag`.
    pub fn new(tag: &str) -> Self {
        let lock = ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-test-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let old_config = std::env::var_os("BORROWCHECKER_CONFIG");
        let old_data = std::env::var_os("XDG_DATA_HOME");
        // SAFETY: the ENV_LOCK mutex is held for the guard's whole lifetime,
        // so no other thread in this test binary reads these vars
        // concurrently.
        unsafe {
            std::env::set_var("BORROWCHECKER_CONFIG", dir.join("config.json"));
            std::env::set_var("XDG_DATA_HOME", dir.join("data"));
        }
        EnvGuard {
            dir,
            old_config,
            old_data,
            _lock: lock,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: the ENV_LOCK mutex is still held (fields drop after this
        // body runs), as above.
        unsafe {
            match &self.old_config {
                Some(value) => std::env::set_var("BORROWCHECKER_CONFIG", value),
                None => std::env::remove_var("BORROWCHECKER_CONFIG"),
            }
            match &self.old_data {
                Some(value) => std::env::set_var("XDG_DATA_HOME", value),
                None => std::env::remove_var("XDG_DATA_HOME"),
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
