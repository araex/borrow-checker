#![cfg(debug_assertions)]

//! Storage invitation export, driven through the same UI callbacks as the
//! app: entering storage settings refreshes the invite card from the saved
//! app-state, "Show invite QR code" renders the QR path from the encoded
//! payload, and unshareable states surface an error instead of a QR.
//!
//! These tests point the app-state at per-test directories via process
//! environment, so they serialize on a file-local lock.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;

use borrowchecker_slint::{AppWindow, SharedStorage, config, invitation, testing};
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
            std::env::temp_dir().join(format!("borrowchecker-invite-{tag}-{}", Uuid::new_v4()));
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

struct InviteApp {
    app: AppWindow,
}

impl InviteApp {
    fn new() -> Self {
        let app = AppWindow::new().unwrap();
        app.show().unwrap();
        // The wired callbacks hold their own Rc clones of these, so only the
        // app window needs to outlive the drive.
        let core = testing::core();
        let storage: SharedStorage = Rc::new(RefCell::new(None));
        let context = testing::form_context();
        testing::wire(&app, &core, &storage, &context);
        InviteApp { app }
    }

    /// Enter storage settings through the same callback the AppBar uses.
    fn open_storage_settings(&self) {
        self.app.invoke_storage_clicked();
    }
}

fn write_app_state(app_state: &config::BackendConfig) {
    config::write_app_state(app_state).expect("app-state written");
}

#[test]
fn invite_qr_export_renders_from_the_saved_app_state() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _env = EnvGuard::new("export");
    init_no_event_loop();

    // A https remote whose URL embeds userinfo: the payload keeps the URL as
    // configured, but the display label must scrub the userinfo.
    let remote_url = "https://user:secret@example.com/group/repo.git";
    let app_state = config::backend_config_from_setup(
        "git",
        &serde_json::json!({
            "remote_url": remote_url,
            "credentials": { "https_token": "test-pat" },
        }),
    )
    .unwrap();
    write_app_state(&app_state);

    let drive = InviteApp::new();
    drive.open_storage_settings();
    assert!(
        drive.app.get_invite_available(),
        "a git https app-state is shareable"
    );

    drive.app.invoke_invite_qr_clicked();
    assert!(drive.app.get_invite_qr_visible(), "QR shown after click");
    assert_eq!(drive.app.get_invite_error(), "");
    assert_eq!(
        drive.app.get_invite_remote_label(),
        "https://<redacted>@example.com/group/repo.git",
        "display label scrubs URL userinfo"
    );

    // The UI state is exactly the codec's output for the saved app-state.
    let payload = invitation::encode_invitation(&app_state).unwrap();
    let expected = invitation::render_qr_path(&payload).unwrap();
    assert_eq!(
        drive.app.get_invite_qr_commands().as_str(),
        expected.commands.as_str()
    );
    assert_eq!(drive.app.get_invite_qr_viewbox(), expected.viewbox);

    drive.app.invoke_invite_qr_close();
    assert!(!drive.app.get_invite_qr_visible(), "QR hidden after close");
    assert_eq!(drive.app.get_invite_qr_commands(), "");
}

#[test]
fn invite_card_is_hidden_and_errors_for_unshareable_states() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _env = EnvGuard::new("unshareable");
    init_no_event_loop();

    // JSON backend: device-local file, nothing to share.
    let app_state = config::backend_config_from_setup("json", &serde_json::json!({})).unwrap();
    write_app_state(&app_state);

    let drive = InviteApp::new();
    drive.open_storage_settings();
    assert!(
        !drive.app.get_invite_available(),
        "the JSON backend is not shareable"
    );

    // Even if the callback fires (the button is hidden), it fails cleanly.
    drive.app.invoke_invite_qr_clicked();
    assert!(!drive.app.get_invite_qr_visible());
    assert!(
        drive.app.get_invite_error().contains("device-local"),
        "error explains the JSON backend cannot be shared, got: {}",
        drive.app.get_invite_error()
    );
}

#[test]
fn invite_export_without_app_state_errors_cleanly() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _env = EnvGuard::new("no-state");
    init_no_event_loop();

    let drive = InviteApp::new();
    drive.open_storage_settings();
    assert!(!drive.app.get_invite_available());

    drive.app.invoke_invite_qr_clicked();
    assert!(!drive.app.get_invite_qr_visible());
    assert_eq!(
        drive.app.get_invite_error(),
        "No storage is configured yet."
    );
}
