#![cfg(debug_assertions)]

//! Storage-removal tests, driven through the same dispatch path and UI
//! callbacks as the app. Removal unconfigures the device (app-state deleted)
//! and wipes the backend's local data — every group lives in the one dataset,
//! so all of them go. The remote is never touched: a git remote keeps its
//! files byte-for-byte while the local clone is deleted. A clear failure
//! rolls the app-state back; an unresolved save blocks removal entirely.
//! With no open handle — the backend failed to open — the local data is
//! still wiped, located from the saved app-state rather than a live adapter.
//!
//! These tests point the app-state and data home at per-test directories via
//! process environment, so they serialize on a file-local lock.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;

use borrowchecker_core::domain::Screen;
use borrowchecker_core::{Event, Model, SaveState};
use borrowchecker_slint::{AppWindow, FormContext, SharedCore, SharedStorage, config, testing};
use borrowchecker_storage_git::repo::init_bare;
use i_slint_backend_testing::init_no_event_loop;
use slint::ComponentHandle as _;
use uuid::Uuid;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    dir: PathBuf,
    old_config: Option<std::ffi::OsString>,
    old_data: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-remove-{tag}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let old_config = std::env::var_os("BORROWCHECKER_CONFIG");
        let old_data = std::env::var_os("XDG_DATA_HOME");
        // SAFETY: tests hold ENV_LOCK, so no other thread reads these vars
        // concurrently within this test process.
        unsafe {
            std::env::set_var("BORROWCHECKER_CONFIG", dir.join("config.json"));
            std::env::set_var("XDG_DATA_HOME", dir.join("data"));
        }
        EnvGuard {
            dir,
            old_config,
            old_data,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: tests hold ENV_LOCK, as above.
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

struct RemoveApp {
    app: AppWindow,
    core: SharedCore,
    storage: SharedStorage,
    context: Rc<RefCell<FormContext>>,
}

impl RemoveApp {
    fn new() -> Self {
        let app = AppWindow::new().unwrap();
        app.show().unwrap();
        let core = testing::core();
        let storage: SharedStorage = Rc::new(RefCell::new(None));
        let context = testing::form_context();
        testing::wire(&app, &core, &storage, &context);
        RemoveApp {
            app,
            core,
            storage,
            context,
        }
    }

    fn dispatch(&self, event: Event) {
        testing::dispatch(
            &self.app,
            &self.core,
            &self.storage,
            event,
            self.context.as_ref(),
        );
    }

    fn open_json_backend(&self) {
        self.dispatch(Event::SetSetupBackendKind("json".into()));
        self.dispatch(Event::SubmitBackendSetup);
        assert!(self.storage.borrow().is_some(), "JSON backend opened");
    }

    fn open_git_backend(&self, remote: &Path) {
        self.dispatch(Event::SetSetupBackendKind("git".into()));
        self.dispatch(Event::SetSetupRemoteUrl(
            remote.to_string_lossy().to_string(),
        ));
        self.dispatch(Event::SubmitBackendSetup);
        assert!(self.storage.borrow().is_some(), "git backend opened");
    }

    fn create_group(&self, name: &str) {
        self.dispatch(Event::SetNewGroupName(name.into()));
        self.dispatch(Event::SetCreatorName("Ana".into()));
        self.dispatch(Event::CreateGroup);
        assert_eq!(self.core.borrow().view().groups.len(), 1, "group created");
    }

    /// The setup screen's two-step confirm: arm, then press confirm.
    fn confirm_removal(&self) {
        self.app.invoke_storage_clicked();
        assert!(
            self.app.get_has_storage(),
            "removal offered when configured"
        );
        self.app.set_remove_storage_armed(true);
        self.app.invoke_confirm_remove_storage_clicked();
    }
}

/// The JSON state file path recorded in the saved app-state.
fn json_state_path(dir: &Path) -> PathBuf {
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("config.json")).unwrap()).unwrap();
    PathBuf::from(raw["backend_config"]["path"].as_str().unwrap())
}

/// Recursive regular-file count, to prove a remote directory is untouched.
fn count_files(dir: &Path) -> usize {
    let mut count = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            count += count_files(&path);
        } else {
            count += 1;
        }
    }
    count
}

#[test]
fn remove_storage_purges_local_data_and_unconfigures() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("json");
    let drive = RemoveApp::new();

    // First run: no app-state, so the destructive zone is not offered.
    drive.app.invoke_storage_clicked();
    assert!(
        !drive.app.get_has_storage(),
        "no storage configured on first run"
    );

    drive.open_json_backend();
    assert!(drive.app.get_has_storage(), "configured after setup");
    drive.create_group("Trip");
    let state_path = json_state_path(&env.dir);
    assert!(state_path.exists(), "local data exists before removal");

    drive.confirm_removal();

    // The device is unconfigured and every local byte of the dataset is gone.
    assert!(!env.dir.join("config.json").exists(), "app-state deleted");
    assert!(!state_path.exists(), "JSON state file deleted");
    assert!(drive.storage.borrow().is_none(), "storage handle dropped");
    assert!(
        drive.core.borrow().view().groups.is_empty(),
        "no groups left in memory"
    );
    assert_eq!(
        drive.core.borrow().view().screen,
        Screen::BackendSetup,
        "back to first-run setup"
    );
    assert_eq!(drive.app.get_page(), "backend-setup");
    assert!(!drive.app.get_has_storage(), "removal no longer offered");
    assert!(
        !drive.app.get_remove_storage_armed(),
        "confirm state disarmed"
    );
    assert_eq!(drive.app.get_setup_error(), "");
}

#[test]
fn remove_storage_git_deletes_local_clone_but_not_remote() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("git");
    let remote = env.dir.join("remote.git");
    init_bare(&remote).unwrap();
    let drive = RemoveApp::new();

    drive.open_git_backend(&remote);
    drive.create_group("Trip");
    let remote_url = remote.to_string_lossy().to_string();
    let repo_dir = config::default_repo_dir(&remote_url);
    assert!(repo_dir.exists(), "local clone exists before removal");
    let remote_files = count_files(&remote);
    assert!(remote_files > 0, "remote holds the dataset manifest");

    drive.confirm_removal();

    // Local: clone, sidecar and app-state all gone. Remote: byte-for-byte
    // untouched — nothing was pushed or deleted there.
    assert!(!repo_dir.exists(), "local clone deleted");
    assert!(!env.dir.join("config.json").exists(), "app-state deleted");
    assert_eq!(
        count_files(&remote),
        remote_files,
        "remote directory untouched"
    );
    assert!(drive.storage.borrow().is_none());
    assert!(drive.core.borrow().view().groups.is_empty());
    assert_eq!(drive.app.get_page(), "backend-setup");
}

#[test]
fn remove_storage_blocked_while_save_unresolved() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("guard");
    let drive = RemoveApp::new();

    drive.open_json_backend();
    drive.create_group("Trip");
    let state_path = json_state_path(&env.dir);

    // A core with an unresolved in-flight save: the frozen operation belongs
    // to the current backend, so removal must refuse (backend-switch guard).
    let mut model = Model::default();
    model.session.save_state = SaveState::Saving {
        change_id: Uuid::new_v4(),
    };
    let guarded_core = testing::core_with(model);
    testing::remove_storage(
        &drive.app,
        &guarded_core,
        &drive.storage,
        drive.context.as_ref(),
    );

    assert!(env.dir.join("config.json").exists(), "app-state retained");
    assert!(state_path.exists(), "local data retained");
    assert!(drive.storage.borrow().is_some(), "storage handle retained");
    assert!(
        drive
            .app
            .get_setup_error()
            .contains("Wait for the current save"),
        "guard error surfaced on the setup screen: {:?}",
        drive.app.get_setup_error()
    );
    // The dataset is still fully readable through the retained handle.
    let backend = drive.storage.borrow().clone().unwrap();
    let loaded = testing::load_strict(&*backend)
        .unwrap()
        .expect("state loads");
    assert_eq!(loaded.groups.len(), 1, "group survives the blocked removal");
}

#[test]
fn remove_storage_without_open_handle_still_unconfigures() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("no-handle");

    // A configured app-state whose backend failed to open at startup: no
    // handle exists, but removal must still unconfigure the device and wipe
    // the local data left on disk.
    let app_state = config::backend_config_from_setup("json", &serde_json::json!({})).unwrap();
    config::write_app_state(&app_state).unwrap();
    assert!(env.dir.join("config.json").exists());
    let state_path = json_state_path(&env.dir);
    std::fs::create_dir_all(state_path.parent().unwrap()).unwrap();
    std::fs::write(&state_path, b"{}").unwrap();
    assert!(state_path.exists(), "local data exists before removal");

    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    let core = testing::core();
    let storage: SharedStorage = Rc::new(RefCell::new(None));
    let context = testing::form_context();
    testing::remove_storage(&app, &core, &storage, context.as_ref());

    assert!(
        !env.dir.join("config.json").exists(),
        "app-state deleted without a handle"
    );
    assert!(
        !state_path.exists(),
        "JSON state file deleted without a handle"
    );
    assert_eq!(app.get_page(), "backend-setup");
    assert!(!app.get_has_storage());
}

#[test]
fn remove_storage_without_open_handle_deletes_git_clone() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("no-handle-git");
    let remote = env.dir.join("remote.git");
    init_bare(&remote).unwrap();
    let drive = RemoveApp::new();

    // A previously working session left a configured app-state and a local
    // clone on disk…
    drive.open_git_backend(&remote);
    drive.create_group("Trip");
    let remote_url = remote.to_string_lossy().to_string();
    let repo_dir = config::default_repo_dir(&remote_url);
    assert!(repo_dir.exists(), "local clone exists before removal");
    let remote_files = count_files(&remote);

    // …but the backend failed to open at the next startup (e.g. on data the
    // current build cannot parse): no handle holds the store. Removal must
    // still wipe the clone — otherwise the next onboarding of the same remote
    // reuses the stale data instead of a fresh checkout.
    *drive.storage.borrow_mut() = None;
    testing::remove_storage(
        &drive.app,
        &drive.core,
        &drive.storage,
        drive.context.as_ref(),
    );

    assert!(!repo_dir.exists(), "local clone deleted without a handle");
    assert!(!env.dir.join("config.json").exists(), "app-state deleted");
    assert_eq!(
        count_files(&remote),
        remote_files,
        "remote directory untouched"
    );
    assert!(drive.storage.borrow().is_none());
    assert_eq!(drive.app.get_page(), "backend-setup");
    assert!(!drive.app.get_has_storage());
    assert_eq!(drive.app.get_setup_error(), "");

    // Re-onboarding the same remote now gets a full fresh checkout.
    drive.open_git_backend(&remote);
    assert!(repo_dir.exists(), "fresh clone re-downloaded");
}
