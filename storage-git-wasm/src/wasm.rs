//! Emscripten-target adapter stub. Mirror of `storage-git`'s public shape:
//! a config struct, an `open(config, reducer)` constructor and a
//! [`Storage`] impl. All methods are `unimplemented!()` scaffold bodies.

use std::path::PathBuf;

use borrowchecker_storage::{
    Change, Envelope, HistoryScope, LookupOutcome, Reducer, Storage, StorageError, SyncReport,
    VersionedState,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Configuration for the wasm git adapter.
///
/// Mirrors `storage-git`'s `GitConfig` minus the SSH-specific fields:
/// browsers have no TCP sockets, so only `https://` remotes are reachable
/// (through wasm-git's fetch-based transport, which requires CORS on the
/// remote). `repo_dir` is a path inside the Emscripten filesystem (MEMFS by
/// default; the JS host mounts IDBFS/OPFS for persistence).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitWasmConfig {
    /// Directory of the bare repository, inside the Emscripten FS.
    pub repo_dir: PathBuf,
    /// Remote URL (`https://…` only in the browser). `None` means purely
    /// local storage.
    #[serde(default)]
    pub remote_url: Option<String>,
}

/// Open (or init) a wasm git-backed storage adapter.
pub fn open(config: GitWasmConfig, reducer: Reducer) -> Result<GitWasmStorage, StorageError> {
    GitWasmStorage::open(config, reducer)
}

/// The wasm git-backed [`Storage`] adapter (scaffold stub).
pub struct GitWasmStorage {
    config: GitWasmConfig,
    reducer: Reducer,
}

impl GitWasmStorage {
    pub fn open(config: GitWasmConfig, reducer: Reducer) -> Result<Self, StorageError> {
        let _ = (&config.repo_dir, &config.remote_url, &reducer);
        Ok(Self { config, reducer })
    }
}

impl Storage for GitWasmStorage {
    fn load(&self) -> Result<Option<VersionedState>, StorageError> {
        let _ = (&self.config, &self.reducer);
        unimplemented!("storage-git-wasm scaffold")
    }

    fn commit(&self, change: &Change) -> Result<u64, StorageError> {
        let _ = change;
        unimplemented!("storage-git-wasm scaffold")
    }

    fn lookup_change(&self, change: &Change) -> Result<Option<LookupOutcome>, StorageError> {
        let _ = change;
        unimplemented!("storage-git-wasm scaffold")
    }

    fn read_history(&self, scope: HistoryScope) -> Result<Vec<Envelope>, StorageError> {
        let _ = scope;
        unimplemented!("storage-git-wasm scaffold")
    }

    fn sync(&self) -> Result<SyncReport, StorageError> {
        unimplemented!("storage-git-wasm scaffold")
    }

    fn export_group(&self, group_id: Uuid) -> Result<Vec<u8>, StorageError> {
        let _ = group_id;
        unimplemented!("storage-git-wasm scaffold")
    }

    fn import_group(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        let _ = (bytes, expected_version);
        unimplemented!("storage-git-wasm scaffold")
    }

    fn backup_dataset(&self) -> Result<Vec<u8>, StorageError> {
        unimplemented!("storage-git-wasm scaffold")
    }

    fn restore_dataset(&self, bytes: &[u8], expected_version: u64) -> Result<u64, StorageError> {
        let _ = (bytes, expected_version);
        unimplemented!("storage-git-wasm scaffold")
    }

    fn clear(&self) -> Result<(), StorageError> {
        unimplemented!("storage-git-wasm scaffold")
    }
}
