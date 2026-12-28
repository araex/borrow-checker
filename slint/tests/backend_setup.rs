#![cfg(debug_assertions)]

//! Backend-setup credential round-trip tests, driven through the same
//! dispatch path and UI callbacks as the app. Core emits storage-git's
//! native credential shape — `{"ssh_key": {"private_key": <byte array>,
//! "passphrase": …}}` for ssh remotes (key CONTENTS, never a path) and
//! `{"https_token": …}` for https — and the shell deserializes it straight
//! into `RemoteCredentials`. Picking a key file in the setup form reads its
//! bytes into the setup secret so the emitted shape round-trips.
//!
//! These tests point the app-state and data home at per-test directories via
//! process environment, so they serialize on a file-local lock.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;

use borrowchecker_core::{Effect, Event};
use borrowchecker_slint::{AppWindow, FormContext, SharedCore, SharedStorage, config, testing};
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
            std::env::temp_dir().join(format!("borrowchecker-setup-{tag}-{}", Uuid::new_v4()));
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

struct SetupApp {
    app: AppWindow,
    core: SharedCore,
    storage: SharedStorage,
    context: Rc<RefCell<FormContext>>,
}

impl SetupApp {
    fn new() -> Self {
        let app = AppWindow::new().unwrap();
        app.show().unwrap();
        let core = testing::core();
        let storage: SharedStorage = Rc::new(RefCell::new(None));
        let context = testing::form_context();
        testing::wire(&app, &core, &storage, &context);
        SetupApp {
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
}

/// Core's emitted OpenBackend config for the current setup form state.
fn submitted_config(core: &SharedCore) -> serde_json::Value {
    let effects = core.borrow_mut().process_event(Event::SubmitBackendSetup);
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::OpenBackend(op) => Some(op.operation.config.clone()),
            _ => None,
        })
        .expect("OpenBackend effect")
}

#[test]
fn core_emitted_credentials_deserialize_into_remote_credentials() {
    let core = testing::core();
    core.borrow_mut()
        .process_event(Event::SetSetupBackendKind("git".to_string()));
    core.borrow_mut().process_event(Event::SetSetupRemoteUrl(
        "git@example.com:group/repo.git".to_string(),
    ));
    core.borrow_mut()
        .process_event(Event::SetSetupSecret("test-key-bytes".into()));
    core.borrow_mut()
        .process_event(Event::SetSetupPassphrase("test-passphrase".into()));
    let config_value = submitted_config(&core);
    assert_eq!(config_value["backend"], "git");
    // The emitted shape is storage-git's native SshKey serde shape exactly.
    assert_eq!(
        config_value["backend_config"]["credentials"]["ssh_key"],
        serde_json::json!({
            "private_key": b"test-key-bytes".to_vec(),
            "passphrase": "test-passphrase",
        })
    );
    let parsed = config::backend_config_from_setup("git", &config_value["backend_config"]).unwrap();
    match parsed {
        config::BackendConfig::Git(git) => {
            let key = git.credentials.ssh_key.expect("ssh key credentials");
            assert_eq!(key.private_key, b"test-key-bytes");
            assert_eq!(
                key.passphrase.expect("passphrase").expose(),
                "test-passphrase"
            );
            assert!(git.credentials.https_token.is_none());
        }
        _ => panic!("expected git backend"),
    }

    // https URL + secret → https_token, kept as-is.
    core.borrow_mut().process_event(Event::SetSetupRemoteUrl(
        "https://example.com/group/repo.git".to_string(),
    ));
    core.borrow_mut()
        .process_event(Event::SetSetupSecret("test-token".into()));
    core.borrow_mut()
        .process_event(Event::SetSetupPassphrase(String::new().into()));
    let config_value = submitted_config(&core);
    assert_eq!(
        config_value["backend_config"]["credentials"]["https_token"],
        "test-token"
    );
    let parsed = config::backend_config_from_setup("git", &config_value["backend_config"]).unwrap();
    match parsed {
        config::BackendConfig::Git(git) => {
            assert_eq!(
                git.credentials.https_token.expect("https token").expose(),
                "test-token"
            );
            assert!(git.credentials.ssh_key.is_none());
        }
        _ => panic!("expected git backend"),
    }

    // ssh URL without a passphrase omits the field; it deserializes as None.
    core.borrow_mut().process_event(Event::SetSetupRemoteUrl(
        "git@example.com:group/repo.git".to_string(),
    ));
    core.borrow_mut()
        .process_event(Event::SetSetupSecret("test-key-bytes".into()));
    let config_value = submitted_config(&core);
    assert_eq!(
        config_value["backend_config"]["credentials"]["ssh_key"],
        serde_json::json!({ "private_key": b"test-key-bytes".to_vec() })
    );
    let parsed = config::backend_config_from_setup("git", &config_value["backend_config"]).unwrap();
    match parsed {
        config::BackendConfig::Git(git) => {
            let key = git.credentials.ssh_key.expect("ssh key credentials");
            assert_eq!(key.private_key, b"test-key-bytes");
            assert!(key.passphrase.is_none());
        }
        _ => panic!("expected git backend"),
    }
}

#[test]
fn ssh_key_file_roundtrips_through_the_setup_form_into_app_state() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("key-file");
    let remote = env.dir.join("remote.git");
    init_bare(&remote).unwrap();
    let key_path = env.dir.join("id_ed25519");
    std::fs::write(&key_path, b"test-key-bytes").unwrap();

    let setup = SetupApp::new();
    setup.dispatch(Event::SetSetupBackendKind("git".to_string()));
    setup.dispatch(Event::SetSetupRemoteUrl(
        remote.to_string_lossy().to_string(),
    ));

    // Picking the key file in the form reads its bytes into the setup secret.
    setup
        .app
        .invoke_setup_secret_changed(key_path.to_string_lossy().to_string().into());
    assert_eq!(
        setup.core.borrow().view().setup.secret.expose(),
        "test-key-bytes"
    );
    setup
        .app
        .invoke_setup_passphrase_changed("test-passphrase".into());

    setup.app.invoke_submit_backend_setup();
    assert!(
        setup.storage.borrow().is_some(),
        "backend opened from the setup form"
    );
    assert!(setup.app.get_setup_error().is_empty());

    // The opened backend's persisted credentials are the key file's bytes.
    let state = config::read_app_state().expect("app-state written");
    match state {
        config::BackendConfig::Git(git) => {
            assert_eq!(
                git.remote_url.as_deref(),
                Some(remote.to_string_lossy().as_ref())
            );
            let key = git.credentials.ssh_key.expect("ssh key credentials");
            assert_eq!(key.private_key, b"test-key-bytes");
            assert_eq!(
                key.passphrase.expect("passphrase").expose(),
                "test-passphrase"
            );
        }
        _ => panic!("expected git backend"),
    }
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(env.dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(
        raw["backend_config"]["credentials"]["ssh_key"]["private_key"],
        serde_json::json!(b"test-key-bytes".to_vec())
    );
    assert_eq!(
        raw["backend_config"]["credentials"]["ssh_key"]["passphrase"],
        "test-passphrase"
    );
}

#[test]
fn https_secret_passes_through_the_form_unchanged() {
    init_no_event_loop();
    let _lock = ENV_LOCK.lock().unwrap();
    let env = EnvGuard::new("https");
    // A file whose contents look like a token: https must never read it.
    let token_file = env.dir.join("token-file");
    std::fs::write(&token_file, b"test-token").unwrap();

    let setup = SetupApp::new();
    setup.dispatch(Event::SetSetupBackendKind("git".to_string()));
    setup.dispatch(Event::SetSetupRemoteUrl(
        "https://example.com/group/repo.git".to_string(),
    ));

    setup
        .app
        .invoke_setup_secret_changed(token_file.to_string_lossy().to_string().into());
    assert_eq!(
        setup.core.borrow().view().setup.secret.expose(),
        token_file.to_string_lossy().as_ref()
    );
    setup.app.invoke_setup_secret_changed("test-token".into());
    assert_eq!(
        setup.core.borrow().view().setup.secret.expose(),
        "test-token"
    );
}
