#![cfg(debug_assertions)]

//! Shell-level recovery test: a sync that fails with `RemoteUninitialized`
//! on an established store offers the in-app recovery action (the explicit
//! dataset initializer, protocol section 7), and invoking it re-opens the
//! configured backend, publishes the manifest alone, and retries the sync
//! to convergence — driven through the same dispatch path and UI callback
//! as the app.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;

use borrowchecker_core::Event;
use borrowchecker_slint::{AppWindow, SharedStorage, config, testing};
use borrowchecker_storage::Storage;
use borrowchecker_storage_git::GitConfig;
use borrowchecker_storage_git::repo;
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
            std::env::temp_dir().join(format!("borrowchecker-recovery-{tag}-{}", Uuid::new_v4()));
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

#[test]
fn remote_uninitialized_on_established_store_recovers_through_the_ui() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("remote-uninitialized");
    let remote = env.dir.join("remote.git");
    repo::init_bare(&remote).unwrap();
    let repo_dir = env.dir.join("device");

    // The configured git backend, persisted as the app-state exactly like
    // the setup flow leaves it.
    let cfg = config::BackendConfig::Git(Box::new(GitConfig {
        repo_dir: repo_dir.clone(),
        remote_url: Some(remote.to_string_lossy().to_string()),
        credentials: Default::default(),
        home_dir: None,
    }));
    config::write_app_state(&cfg).unwrap();

    // Open through the shell's own path: a fresh bound store initializes
    // the dataset (the manifest is published to the remote).
    let backend = config::open_storage(&cfg, testing::reducer()).unwrap();
    let storage: SharedStorage = Rc::new(RefCell::new(Some(std::sync::Arc::from(backend))));

    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    let core = {
        let backend = storage.borrow().clone().unwrap();
        let loaded = backend.load().unwrap().unwrap();
        let model = testing::hydrate_model(loaded.version, loaded.state).unwrap();
        testing::core_with(model)
    };
    let context = testing::form_context();
    testing::wire(&app, &core, &storage, &context);

    // Establish local work through the real dispatch path.
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::SetNewGroupName("Trip".into()),
        context.as_ref(),
    );
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::SetCreatorName("Ana".into()),
        context.as_ref(),
    );
    testing::dispatch(&app, &core, &storage, Event::CreateGroup, context.as_ref());
    {
        let backend = storage.borrow().clone().unwrap();
        let loaded = backend.load().unwrap().unwrap();
        assert!(!loaded.pending.is_empty(), "local work is pending");
    }

    // The remote loses its dataset and the accepted tip is gone (the
    // post-rebind shape): the next sync faces an authoritatively empty
    // remote with an established local store.
    {
        let remote_repo = repo::open_or_init(&remote).unwrap();
        let main_tip = repo::read_ref(&remote_repo, repo::MAIN_REF)
            .unwrap()
            .unwrap();
        repo::conditional_ref(&remote, repo::MAIN_REF, None, Some(main_tip)).unwrap();
        let device_repo = repo::open_or_init(&repo_dir).unwrap();
        let accepted = repo::read_ref(&device_repo, repo::REMOTE_REF)
            .unwrap()
            .unwrap();
        repo::conditional_ref(&repo_dir, repo::REMOTE_REF, None, Some(accepted)).unwrap();
    }

    // Sync fails with RemoteUninitialized; the shell offers the recovery
    // action in the UI.
    testing::dispatch(&app, &core, &storage, Event::Sync, context.as_ref());
    assert!(
        app.get_remote_recovery_visible(),
        "the recovery action must be offered"
    );
    {
        let backend = storage.borrow().clone().unwrap();
        let loaded = backend.load().unwrap().unwrap();
        assert!(!loaded.pending.is_empty(), "local work is kept");
    }

    // Invoking the recovery action re-opens the configured backend, runs
    // the explicit initializer (manifest alone), and retries the sync.
    app.invoke_recover_remote_clicked();
    assert!(
        !app.get_remote_recovery_visible(),
        "the offer clears after recovery"
    );
    {
        let backend = storage.borrow().clone().unwrap();
        let loaded = backend.load().unwrap().unwrap();
        assert!(loaded.pending.is_empty(), "pending: {:?}", loaded.pending);
        assert!(loaded.manifest.is_some(), "dataset identity kept");
    }
    assert_eq!(core.borrow().view().pending, 0);

    // The remote now holds the manifest and the local events.
    let remote_repo = repo::open_or_init(&remote).unwrap();
    let main_tip = repo::read_ref(&remote_repo, repo::MAIN_REF)
        .unwrap()
        .unwrap();
    let snapshot = repo::read_snapshot(&remote_repo, &main_tip).unwrap();
    assert!(snapshot.manifest.is_some(), "manifest published");
    assert!(
        !snapshot.events.is_empty(),
        "local events converged to the remote"
    );

    // The store is a plain established store again: a further sync is a
    // no-op success and offers no recovery.
    testing::dispatch(&app, &core, &storage, Event::Sync, context.as_ref());
    assert!(!app.get_remote_recovery_visible());
}
