//! Cross-handle serialization of store mutation.
//!
//! Each [`GitStorage`] handle has its own in-process mutex, which cannot
//! serialize two handles (or two processes) opened on one `repo_dir`. The
//! sidecar read-modify-write and the save transaction span several files, so
//! every public operation holds this exclusive lock file for its whole
//! duration — a single-writer check across handles.
//!
//! The lock file records the holder's process ID. A lock whose holder process
//! is gone is stale (a crash) and is broken; a lock held by a live process is
//! respected, and acquisition fails closed after a bounded wait rather than
//! mutating state under a concurrent writer.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use borrowchecker_storage::StorageError;

/// The lock file name inside the repository directory.
pub const STORE_LOCK_FILE: &str = "borrowchecker.store.lock";

const RETRY_DELAY: Duration = Duration::from_millis(10);
const MAX_ATTEMPTS: u32 = 200;

/// An held store lock. Released on drop.
pub struct StoreLock {
    path: PathBuf,
    _file: File,
}

impl StoreLock {
    /// Acquires the store lock, breaking stale locks left by dead processes
    /// and waiting briefly for live holders. Fails closed with `Io` when the
    /// lock stays contended.
    pub fn acquire(repo_dir: &Path) -> Result<Self, StorageError> {
        Self::acquire_bounded(repo_dir, MAX_ATTEMPTS)
    }

    /// [`StoreLock::acquire`] with an explicit attempt bound (tests).
    pub fn acquire_bounded(repo_dir: &Path, max_attempts: u32) -> Result<Self, StorageError> {
        let path = repo_dir.join(STORE_LOCK_FILE);
        for _ in 0..max_attempts {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let _ = write!(file, "{}", std::process::id());
                    let _ = file.sync_all();
                    return Ok(StoreLock { path, _file: file });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if lock_holder_alive(&path) {
                        std::thread::sleep(RETRY_DELAY);
                        continue;
                    }
                    // Stale lock from a crashed holder: break it and retry.
                    match std::fs::remove_file(&path) {
                        Ok(()) => continue,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(StorageError::Io(e)),
                    }
                }
                Err(e) => return Err(StorageError::Io(e)),
            }
        }
        Err(StorageError::Io(std::io::Error::other(format!(
            "storage is busy: {} is held by another live process",
            path.display()
        ))))
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        // Remove only while the path is still the file we created; a
        // replacement is never unlinked.
        if let Ok(metadata) = std::fs::symlink_metadata(&self.path)
            && metadata.file_type().is_file()
            && let Ok(content) = std::fs::read_to_string(&self.path)
            && content.trim() == std::process::id().to_string()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Whether the process recorded in the lock file is still alive. An
/// unreadable lock is treated as alive (fail closed); our own PID is always
/// alive (another handle in this process).
fn lock_holder_alive(path: &Path) -> bool {
    let Ok(content) = std::fs::read_to_string(path) else {
        return true;
    };
    let Ok(pid) = content.trim().parse::<u32>() else {
        return true;
    };
    pid_alive(pid)
}

#[cfg(target_os = "linux")]
fn pid_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(target_os = "linux"))]
fn pid_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    // No /proc off Linux: ask the OS. A spawn failure fails closed (alive).
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(true)
}
