//! E2E seed helper for scripts/e2e-linux-camera.sh (Linux fake-camera QR
//! import run).
//!
//! The QR invitation codec only carries git HTTPS remotes (see
//! slint/src/invitation.rs), and opening a FRESH git backend publishes the
//! dataset manifest to the remote — a network operation. To keep the Linux
//! camera E2E offline and deterministic, this helper pre-seeds the
//! device-local repo dir the app would derive for the invitation URL
//! (`config::default_repo_dir`) with an already-initialized dataset, bound to
//! that same HTTPS URL:
//!
//! 1. `repo::init_bare` a local bare repo as the stand-in remote.
//! 2. `GitStorage::open` bound to that local path remote, then
//!    `initialize_dataset()` — publishes the dataset manifest through the
//!    real initializer over the loopback local transport (no network). This
//!    is the exact pattern of config.rs's
//!    `opening_a_fresh_bound_git_store_initializes_the_dataset` test.
//! 3. `journal::config_set(.., CONFIG_REMOTE_URL, ..)` — persists the
//!    invitation's HTTPS URL as the bound remote, so the app's import sees a
//!    same-URL reopen of an established cached store and stays offline
//!    (storage-git `apply_binding`: "Established cached backends reopen
//!    offline"; config.rs `open_storage` skips `initialize_dataset` when the
//!    manifest is present).
//!
//! Everything after the seed is real: the fake camera, the app's pipewiresrc
//! capture, the QR decode, the invitation codec, the staged open and the
//! app-state write. Only the remote round-trip is replaced by the seed.
//!
//! The reducer is a stub that mirrors the shell's `persist::reducer` for the
//! only case this seed can produce — an empty event log (manifest-only
//! dataset) — and fails loudly if any event ever shows up.
//!
//! The seed dir must live OUTSIDE any git working tree (the E2E script uses
//! `mktemp -d`): puregit's `Repository::open` discovers `<dir>/.git` walking
//! up before accepting a bare repo, so a seed dir inside a repository would
//! silently open that repository instead. The helper refuses such paths.
//!
//! Usage:
//! ```sh
//! cargo run --example e2e_camera_seed -- <repo_dir> <local_remote_dir> <https_url>
//! ```

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use borrowchecker_core::Model;
use borrowchecker_storage::{Fold, Reducer};
use borrowchecker_storage_git::{GitConfig, GitStorage, journal, repo};

/// The shell's reducer restricted to the empty-log case (see module docs).
fn empty_log_reducer() -> Reducer {
    Arc::new(|_state, envelopes| {
        if !envelopes.is_empty() {
            return Err(format!(
                "e2e_camera_seed: seed log must stay manifest-only, got {} envelopes",
                envelopes.len()
            ));
        }
        let model = Model::replay(&[])?;
        let open_conflicts = model.disputes.len();
        let mut value = serde_json::to_value(&model).map_err(|e| e.to_string())?;
        // Same as persist::reducer: the replay-derived session is device-local
        // and must never be emitted as model state.
        if let Some(object) = value.as_object_mut() {
            object.remove("session");
        }
        Ok(Fold {
            state: value,
            open_conflicts,
        })
    })
}

fn seed(repo_dir: &PathBuf, remote_dir: &PathBuf, https_url: &str) -> Result<(), String> {
    if !https_url.starts_with("https://") {
        return Err(format!("expected an https:// URL, got {https_url:?}"));
    }
    // puregit's Repository::open discovers `<dir>/.git` walking UP before it
    // accepts `path` itself as a bare repo, so a seed dir inside any git
    // working tree would silently open THAT repository instead. Refuse
    // loudly; the E2E script seeds under mktemp -d for exactly this reason.
    for ancestor in repo_dir.ancestors() {
        if ancestor.join(".git").is_dir() {
            return Err(format!(
                "refusing to seed inside the git working tree at {} (puregit Repository::open would discover it); use a temp dir outside any repository",
                ancestor.display()
            ));
        }
    }
    repo::init_bare(remote_dir).map_err(|e| format!("init_bare failed: {e}"))?;
    let config = GitConfig {
        repo_dir: repo_dir.clone(),
        // Bound to a LOCAL PATH remote: binding and initialization run over
        // the loopback transport, never a network.
        remote_url: Some(remote_dir.to_string_lossy().into_owned()),
        credentials: Default::default(),
        home_dir: None,
    };
    let storage = GitStorage::open(config, empty_log_reducer())
        .map_err(|e| format!("opening the seed store failed: {e}"))?;
    storage
        .initialize_dataset()
        .map_err(|e| format!("initializing the seed dataset failed: {e}"))?;
    // Bind the store to the invitation URL so the app's import reopens this
    // established cache offline (same-URL reopen keeps all state).
    journal::config_set(repo_dir, journal::CONFIG_REMOTE_URL, Some(https_url))
        .map_err(|e| format!("persisting the seed binding failed: {e}"))?;
    let bound = journal::bound_url(repo_dir)
        .map_err(|e| format!("reading the seed binding back failed: {e}"))?;
    if bound.as_deref() != Some(https_url) {
        return Err(format!(
            "seed binding mismatch: expected {https_url:?}, got {bound:?}"
        ));
    }
    println!(
        "SEED OK {} (manifest-only dataset bound to {})",
        repo_dir.display(),
        https_url
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let result = match (args.get(1), args.get(2), args.get(3)) {
        (Some(repo_dir), Some(remote_dir), Some(url)) => {
            seed(&PathBuf::from(repo_dir), &PathBuf::from(remote_dir), url)
        }
        _ => Err(
            "usage: e2e_camera_seed <repo_dir> <local_remote_dir> <https_url>".to_string(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("e2e_camera_seed: {error}");
            ExitCode::FAILURE
        }
    }
}
