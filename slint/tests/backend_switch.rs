#![cfg(debug_assertions)]

//! Backend-switch and transfer seam tests, driven through the same dispatch
//! path as the UI. Switching stages open + validated load of the destination
//! BEFORE replacing the current handle; a failed switch retains the old
//! backend and core; opening another backend never transfers data implicitly.
//!
//! These tests point the app-state and data home at per-test directories via
//! process environment, so they serialize on a file-local lock.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use borrowchecker_core::Event;
use borrowchecker_core::domain::ExpenseDraft;
use borrowchecker_slint::{AppWindow, SharedCore, SharedStorage, testing};
use borrowchecker_storage::{HistoryScope, Storage};
use borrowchecker_storage_git::repo::init_bare;
use i_slint_backend_testing::init_no_event_loop;
use slint::ComponentHandle as _;
use uuid::Uuid;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    dir: std::path::PathBuf,
    old_config: Option<std::ffi::OsString>,
    old_data: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-switch-{tag}-{}", Uuid::new_v4()));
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

    fn remote(&self, name: &str) -> std::path::PathBuf {
        let remote = self.dir.join(format!("{name}.git"));
        init_bare(&remote).unwrap();
        remote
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

fn open_backend(
    app: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    context: &RefCell<borrowchecker_slint::FormContext>,
    remote: &Path,
) {
    testing::dispatch(
        app,
        core,
        storage,
        Event::SetSetupBackendKind("git".into()),
        context,
    );
    testing::dispatch(
        app,
        core,
        storage,
        Event::SetSetupRemoteUrl(remote.to_string_lossy().to_string()),
        context,
    );
    testing::dispatch(app, core, storage, Event::SubmitBackendSetup, context);
}

fn create_group_with_expenses(
    app: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    context: &RefCell<borrowchecker_slint::FormContext>,
    name: &str,
    expenses: usize,
) {
    testing::dispatch(
        app,
        core,
        storage,
        Event::SetNewGroupName(name.into()),
        context,
    );
    testing::dispatch(
        app,
        core,
        storage,
        Event::SetCreatorName("Ana".into()),
        context,
    );
    testing::dispatch(app, core, storage, Event::CreateGroup, context);
    let ana = core.borrow().view().selected_member.unwrap();
    for index in 0..expenses {
        testing::dispatch(app, core, storage, Event::OpenExpenseForm(None), context);
        testing::dispatch(
            app,
            core,
            storage,
            Event::UpdateDraft(ExpenseDraft {
                amount_text: format!("{}", 10 + index),
                description: format!("Expense {index}"),
                paid_by: Some(ana),
                split_among: vec![ana],
                ..Default::default()
            }),
            context,
        );
        testing::dispatch(app, core, storage, Event::SubmitExpense, context);
    }
}

fn app_state_remote(dir: &Path) -> String {
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("config.json")).unwrap()).unwrap();
    raw["backend_config"]["remote_url"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn high_revision_backend_switch_to_fresh_dataset_resets_revision() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("high-revision");
    let remote_a = env.remote("a");
    let remote_b = env.remote("b");

    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    let core = testing::core();
    let context = testing::form_context();
    let storage: SharedStorage = Rc::new(RefCell::new(None));

    open_backend(&app, &core, &storage, context.as_ref(), &remote_a);
    assert!(storage.borrow().is_some(), "backend A opened");
    create_group_with_expenses(&app, &core, &storage, context.as_ref(), "Trip", 3);
    let version_a = storage.borrow().clone().unwrap().current_version().unwrap();
    assert!(
        version_a >= 4,
        "backend A is at a high revision: {version_a}"
    );
    assert_eq!(core.borrow().view().groups.len(), 1);

    // Switch to a fresh dataset at a much lower revision. The destination
    // must be accepted: dataset-specific revision resets with the core.
    open_backend(&app, &core, &storage, context.as_ref(), &remote_b);
    {
        let view = core.borrow().view();
        assert!(view.groups.is_empty(), "fresh dataset has no groups");
        assert_eq!(view.load_error, None, "no stale-revision load error");
        assert!(
            view.save_state == borrowchecker_core::SaveState::Idle,
            "no save left unresolved by the switch"
        );
    }
    assert_eq!(app.get_load_error_text(), "");
    assert_eq!(app_state_remote(&env.dir), remote_b.to_string_lossy());

    // The fresh backend is usable immediately.
    create_group_with_expenses(&app, &core, &storage, context.as_ref(), "New", 1);
    assert_eq!(core.borrow().view().groups.len(), 1);
}

#[test]
fn opening_backend_b_leaves_backend_a_untouched() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("untouched");
    let remote_a = env.remote("a");
    let remote_b = env.remote("b");

    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    let core = testing::core();
    let context = testing::form_context();
    let storage: SharedStorage = Rc::new(RefCell::new(None));

    open_backend(&app, &core, &storage, context.as_ref(), &remote_a);
    create_group_with_expenses(&app, &core, &storage, context.as_ref(), "Trip", 2);

    // Keep the old handle: switching must not mutate backend A's store.
    let backend_a = storage.borrow().clone().unwrap();
    let history_a = backend_a.read_history(HistoryScope::All).unwrap().len();
    let version_a = backend_a.current_version().unwrap();
    assert!(history_a > 0);

    open_backend(&app, &core, &storage, context.as_ref(), &remote_b);
    assert!(core.borrow().view().groups.is_empty());

    // Backend A's store is byte-for-byte where it was: same history, same
    // version, same materialized groups. Nothing was exported or migrated.
    assert_eq!(
        backend_a.read_history(HistoryScope::All).unwrap().len(),
        history_a
    );
    assert_eq!(backend_a.current_version().unwrap(), version_a);
    let loaded_a = backend_a.load().unwrap().unwrap();
    let model_a = testing::hydrate_model(loaded_a.version, loaded_a.state).unwrap();
    assert_eq!(model_a.groups.len(), 1);
    assert_eq!(model_a.groups[0].display_name, "Trip");

    // The new slot holds backend B's fresh, empty dataset.
    let backend_b = storage.borrow().clone().unwrap();
    assert!(!Arc::ptr_eq(&backend_a, &backend_b));
    assert_eq!(backend_b.read_history(HistoryScope::All).unwrap().len(), 0);
}

#[test]
fn staged_failed_switch_retains_old_backend() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("failed-switch");
    let remote_a = env.remote("a");

    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    let core = testing::core();
    let context = testing::form_context();
    let storage: SharedStorage = Rc::new(RefCell::new(None));

    open_backend(&app, &core, &storage, context.as_ref(), &remote_a);
    create_group_with_expenses(&app, &core, &storage, context.as_ref(), "Trip", 1);
    let backend_a = storage.borrow().clone().unwrap();
    let version_a = backend_a.current_version().unwrap();

    // A destination whose "remote" is a plain file: opening it must fail
    // during the staged open/initialize, before any handle is replaced.
    let broken = env.dir.join("broken-remote");
    std::fs::write(&broken, b"not a git repository").unwrap();
    open_backend(&app, &core, &storage, context.as_ref(), &broken);

    // The old backend and core are retained untouched.
    assert!(Arc::ptr_eq(
        &backend_a,
        &storage.borrow().clone().expect("old handle retained")
    ));
    assert_eq!(backend_a.current_version().unwrap(), version_a);
    assert_eq!(core.borrow().view().groups.len(), 1);
    assert_eq!(
        core.borrow().view().groups[0].display_name,
        "Trip",
        "the old dataset is still loaded"
    );
    assert_eq!(app_state_remote(&env.dir), remote_a.to_string_lossy());
    assert!(
        !app.get_setup_error().is_empty(),
        "the failed switch surfaces a setup error"
    );

    // The retained backend still accepts writes.
    let group_id = core.borrow().view().groups[0].id;
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::AddMember {
            group_id,
            name: "Bo".into(),
        },
        context.as_ref(),
    );
    assert_eq!(
        core.borrow().view().save_state,
        borrowchecker_core::SaveState::Idle
    );
    assert!(backend_a.current_version().unwrap() > version_a);
}

#[test]
fn transfer_bytes_roundtrip_through_ui_level_calls() {
    init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("borrowchecker-transfer-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    let core = testing::core();
    let context = testing::form_context();
    let source = testing::storage(dir.join("source.json"));
    create_group_with_expenses(&app, &core, &source, context.as_ref(), "Trip", 1);
    let group_id = core.borrow().view().groups[0].id;

    // Group export → import through the shell's shared storage slot.
    let bytes = testing::export_group(&source, group_id).expect("group export");
    let target = testing::storage(dir.join("target.json"));
    let version = testing::import_group(&target, &bytes).expect("group import");
    assert_eq!(version, 1);
    let source_history = source
        .borrow()
        .clone()
        .unwrap()
        .read_history(HistoryScope::Group(group_id))
        .unwrap();
    let target_history = target
        .borrow()
        .clone()
        .unwrap()
        .read_history(HistoryScope::All)
        .unwrap();
    let source_bytes: std::collections::BTreeSet<&[u8]> =
        source_history.iter().map(|e| e.canonical_bytes()).collect();
    let target_bytes: std::collections::BTreeSet<&[u8]> =
        target_history.iter().map(|e| e.canonical_bytes()).collect();
    assert_eq!(
        target_bytes, source_bytes,
        "import retains exact bytes and IDs"
    );

    // Dataset backup → restore through the shell's shared storage slot.
    let backup = testing::backup_dataset(&source).expect("dataset backup");
    let restored = testing::storage(dir.join("restored.json"));
    testing::restore_dataset(&restored, &backup).expect("dataset restore");
    let source_manifest = source
        .borrow()
        .clone()
        .unwrap()
        .load()
        .unwrap()
        .unwrap()
        .manifest;
    let restored_manifest = restored
        .borrow()
        .clone()
        .unwrap()
        .load()
        .unwrap()
        .unwrap()
        .manifest;
    assert_eq!(
        restored_manifest, source_manifest,
        "restore preserves manifest identity"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
