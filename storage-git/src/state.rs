//! Device-local sidecar state, kept next to the bare repository and never
//! committed or synced: the monotonic local version counter (the caller's
//! `expected_version` basis — deliberately not a Git commit count), the
//! device-local session value, and the durable change receipts used by
//! `lookup_change` (including session-only changes, which write no Git
//! commit).

use std::path::{Path, PathBuf};

use borrowchecker_storage::StorageError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The sidecar file name inside the repository directory.
pub const SIDECAR_FILE: &str = "borrowchecker-local.json";

/// A durable receipt for one committed change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub change_id: Uuid,
    pub content_hash: String,
}

/// The device-local state persisted in the sidecar.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalState {
    /// Monotonic local version. Incremented once per state transition
    /// (commit, import, restore, or a sync that changed the local log).
    #[serde(default)]
    pub version: u64,
    /// Device-local UI session, never synced or exported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<serde_json::Value>,
    /// Receipts of locally committed changes, in commit order.
    #[serde(default)]
    pub receipts: Vec<Receipt>,
}

impl LocalState {
    /// Whether the sidecar holds no device-local state at all.
    pub fn is_pristine(&self) -> bool {
        self.version == 0 && self.session.is_none() && self.receipts.is_empty()
    }

    pub fn receipt(&self, change_id: Uuid) -> Option<&Receipt> {
        self.receipts.iter().find(|r| r.change_id == change_id)
    }
}

/// The sidecar path for a repository directory.
pub fn sidecar_path(repo_dir: &Path) -> PathBuf {
    repo_dir.join(SIDECAR_FILE)
}

/// Loads the sidecar. A missing file is a pristine state; a malformed file is
/// `Corrupt`, never silently reset.
pub fn load(repo_dir: &Path) -> Result<LocalState, StorageError> {
    let path = sidecar_path(repo_dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LocalState::default()),
        Err(e) => return Err(StorageError::Io(e)),
    };
    serde_json::from_slice(&bytes)
        .map_err(|e| StorageError::Corrupt(format!("sidecar {}: {e}", path.display())))
}

/// Persists the sidecar atomically: write a temporary file in the same
/// directory, fsync it, rename over the target, fsync the directory.
pub fn save(repo_dir: &Path, state: &LocalState) -> Result<(), StorageError> {
    let path = sidecar_path(repo_dir);
    let bytes = serde_json::to_vec(state)
        .map_err(|e| StorageError::Corrupt(format!("sidecar serialization: {e}")))?;
    atomic_write(&path, &bytes)
}

/// Atomic write helper shared with the journal module.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    let parent = path
        .parent()
        .ok_or_else(|| StorageError::Io(std::io::Error::other("path has no parent")))?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}-{}",
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "state".to_string()),
        std::process::id(),
        unique_counter()
    ));
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn unique_counter() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Sweeps stale `atomic_write` temporary files left behind by a crash.
/// Only regular files matching this module's temp naming pattern
/// (`.<name>.tmp-<pid>-<counter>`) inside `repo_dir` are removed; anything
/// else is left untouched. Runs once at startup, before workers start.
pub fn sweep_temp_files(repo_dir: &Path) -> Result<(), StorageError> {
    let entries = match std::fs::read_dir(repo_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(StorageError::Io(e)),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with('.') || !name.contains(".tmp-") {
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
