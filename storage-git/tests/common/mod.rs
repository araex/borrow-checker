//! Shared helpers for the storage-git integration tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use borrowchecker_storage::testing;
use borrowchecker_storage_git::{GitConfig, GitStorage, open};
use uuid::Uuid;

pub fn temp_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("bc-storage-git-{tag}-{}", Uuid::new_v4()))
}

pub fn local_config(dir: &Path) -> GitConfig {
    GitConfig {
        repo_dir: dir.to_path_buf(),
        remote_url: None,
        credentials: Default::default(),
        home_dir: None,
    }
}

pub fn bound_config(dir: &Path, remote: &Path) -> GitConfig {
    GitConfig {
        repo_dir: dir.to_path_buf(),
        remote_url: Some(remote.to_string_lossy().to_string()),
        credentials: Default::default(),
        home_dir: None,
    }
}

pub fn local_adapter(dir: &Path) -> GitStorage {
    open(local_config(dir), testing::dummy_reducer()).expect("open local adapter")
}

pub fn bound_adapter(dir: &Path, remote: &Path) -> GitStorage {
    open(bound_config(dir, remote), testing::dummy_reducer()).expect("open bound adapter")
}

/// A bare remote repository on disk (loopback transport).
pub fn init_remote(dir: &Path) -> PathBuf {
    let remote = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote).expect("init bare remote");
    remote
}

pub fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}
