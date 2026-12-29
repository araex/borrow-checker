#![cfg(debug_assertions)]

//! QR invitation import (scan side), driven through the same UI callbacks as
//! the app: the scan button starts a capture session (a fake frame source
//! stands in for the camera in tests), a decoded payload imports through the
//! staged open, and every failure surfaces on the setup page's error line.
//!
//! These tests point the app-state at per-test directories via process
//! environment and install the debug frame source, so they serialize on a
//! file-local lock.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use borrowchecker_slint::{
    AppWindow, FormContext, SharedCore, SharedStorage, config, invitation, scan, testing,
};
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
            std::env::temp_dir().join(format!("borrowchecker-qr-import-{tag}-{}", Uuid::new_v4()));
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

/// Clears the debug frame source on drop so one test's camera never leaks
/// into the next.
struct SourceGuard;

impl Drop for SourceGuard {
    fn drop(&mut self) {
        scan::clear_test_frame_source();
        testing::stop_scan();
    }
}

/// A fake camera: yields the queued frames, then no frame forever.
struct FakeSource {
    frames: VecDeque<scan::GrayFrame>,
    delay: Duration,
}

impl scan::FrameSource for FakeSource {
    fn next_frame(&mut self) -> Result<Option<scan::GrayFrame>, String> {
        std::thread::sleep(self.delay);
        Ok(self.frames.pop_front())
    }
}

struct ScanApp {
    app: AppWindow,
    core: SharedCore,
    storage: SharedStorage,
    context: Rc<RefCell<FormContext>>,
}

impl ScanApp {
    fn new() -> Self {
        let app = AppWindow::new().unwrap();
        app.show().unwrap();
        let core = testing::core();
        let storage: SharedStorage = Rc::new(RefCell::new(None));
        let context = testing::form_context();
        testing::wire(&app, &core, &storage, &context);
        ScanApp {
            app,
            core,
            storage,
            context,
        }
    }

    /// Pump worker events into the UI until `predicate` holds or the timeout
    /// elapses (the production pump is a Slint timer, which never fires under
    /// the testing backend's no-event-loop init).
    fn pump_until(&self, predicate: impl Fn() -> bool, timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            testing::pump_scan_events(&self.app, &self.core, &self.storage, self.context.as_ref());
            if predicate() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

#[test]
fn scan_button_follows_capture_availability() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _env = EnvGuard::new("availability");
    let _source = SourceGuard;
    init_no_event_loop();

    // Desktop test hosts (macOS/Linux) compile in a capture backend, so the
    // button shows without any installed frame source: capture_available()
    // is a compile-time platform property, and hardware presence is checked
    // when a session starts (failing fast with a clear error when no camera
    // exists), not when the button is rendered.
    let app = ScanApp::new();
    assert!(
        scan::capture_available(),
        "desktop hosts have a capture backend"
    );
    assert!(app.app.get_scan_available());

    // An installed frame source drives sessions; it does not change button
    // visibility on hosts that already have a backend.
    scan::install_test_frame_source(Box::new(FakeSource {
        frames: VecDeque::new(),
        delay: Duration::from_millis(10),
    }));
    let app = ScanApp::new();
    assert!(app.app.get_scan_available());
}

#[test]
fn scan_overlay_opens_and_cancel_closes_it() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _env = EnvGuard::new("cancel");
    let _source = SourceGuard;
    init_no_event_loop();

    scan::install_test_frame_source(Box::new(FakeSource {
        frames: VecDeque::new(),
        delay: Duration::from_millis(10),
    }));
    let app = ScanApp::new();
    assert!(app.app.get_scan_available());

    app.app.invoke_scan_invite_clicked();
    assert!(app.app.get_scan_active(), "overlay opens on scan click");
    assert!(!app.app.get_scan_status().is_empty());

    app.app.invoke_scan_cancel_clicked();
    assert!(!app.app.get_scan_active(), "cancel closes the overlay");
    assert_eq!(app.app.get_scan_status(), "");
}

#[test]
fn malformed_invitation_qr_surfaces_the_codec_error() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _env = EnvGuard::new("malformed");
    let _source = SourceGuard;
    init_no_event_loop();

    // A scannable QR whose payload the invitation codec refuses (no URL).
    let payload = b"BC2{\"b\":\"git\"}";
    let mut frames = VecDeque::new();
    frames.push_back(scan::render_qr_gray_for_test(payload, 6));
    scan::install_test_frame_source(Box::new(FakeSource {
        frames,
        delay: Duration::from_millis(10),
    }));

    let app = ScanApp::new();
    app.app.invoke_scan_invite_clicked();
    assert!(app.app.get_scan_active());

    let closed = app.pump_until(|| !app.app.get_scan_active(), Duration::from_secs(5));
    assert!(closed, "the scan session ends after the decode");
    assert!(
        app.app.get_setup_error().contains("no remote URL"),
        "the codec error reaches the setup page, got: {:?}",
        app.app.get_setup_error()
    );
    // The failed import opened nothing and wrote no app-state.
    assert!(app.storage.borrow().is_none());
    assert!(config::read_app_state().is_none());
}

#[test]
fn unscannable_frames_keep_the_session_running() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _env = EnvGuard::new("unscannable");
    let _source = SourceGuard;
    init_no_event_loop();

    // Blank frames only: no QR is ever found, so the session must stay up
    // until the user cancels.
    let mut frames = VecDeque::new();
    for _ in 0..3 {
        frames.push_back(scan::GrayFrame::new(64, 64, vec![255; 64 * 64]).unwrap());
    }
    scan::install_test_frame_source(Box::new(FakeSource {
        frames,
        delay: Duration::from_millis(10),
    }));

    let app = ScanApp::new();
    app.app.invoke_scan_invite_clicked();
    let decoded = app.pump_until(|| !app.app.get_scan_active(), Duration::from_millis(600));
    assert!(!decoded, "blank frames never end the session");
    assert!(app.app.get_scan_active());
    assert_eq!(app.app.get_setup_error(), "");

    app.app.invoke_scan_cancel_clicked();
    assert!(!app.app.get_scan_active());
}

#[test]
fn decoded_invitation_chain_reaches_a_backend_config() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _env = EnvGuard::new("chain");
    let _source = SourceGuard;
    init_no_event_loop();

    // The full pipeline short of opening: encode → render → scan-decode →
    // invitation decode, the exact chain the Decoded event walks.
    let app_state = config::backend_config_from_setup(
        "git",
        &serde_json::json!({
            "remote_url": "https://example.com/group/repo.git",
            "credentials": { "https_token": "test-pat" },
        }),
    )
    .unwrap();
    let payload = invitation::encode_invitation(&app_state).unwrap();
    let frame = scan::render_qr_gray_for_test(&payload, 6);

    let scanned = scan::decode_qr_payload(&frame).expect("QR decodes from the frame");
    assert_eq!(scanned, payload);
    match invitation::decode_invitation(&scanned).expect("invitation decodes") {
        config::BackendConfig::Git(git) => {
            assert_eq!(
                git.remote_url.as_deref(),
                Some("https://example.com/group/repo.git")
            );
            assert_eq!(
                git.credentials.https_token.as_ref().unwrap().expose(),
                "test-pat"
            );
        }
        other => panic!("expected git backend, got {other:?}"),
    }
}

#[test]
fn parsed_config_opens_through_the_import_seam() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _env = EnvGuard::new("seam");
    let _source = SourceGuard;
    init_no_event_loop();

    // The seam a decoded invitation uses: an already-parsed BackendConfig
    // goes through the staged open. A local bare remote keeps it offline.
    let dir = std::env::temp_dir().join(format!("bc-qr-import-seam-{}", Uuid::new_v4()));
    let remote = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote).unwrap();
    let parsed = config::backend_config_from_setup(
        "git",
        &serde_json::json!({ "remote_url": remote.to_string_lossy().to_string() }),
    )
    .unwrap();

    let app = ScanApp::new();
    testing::open_parsed(
        &app.app,
        &app.core,
        &app.storage,
        parsed,
        app.context.as_ref(),
    );

    assert!(
        app.storage.borrow().is_some(),
        "the staged open swapped in the storage"
    );
    assert!(
        config::read_app_state().is_some(),
        "the staged open wrote the app-state"
    );
    assert_eq!(app.app.get_setup_error(), "");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn back_while_scanning_cancels_instead_of_navigating() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _env = EnvGuard::new("back");
    let _source = SourceGuard;
    init_no_event_loop();

    scan::install_test_frame_source(Box::new(FakeSource {
        frames: VecDeque::new(),
        delay: Duration::from_millis(10),
    }));
    let app = ScanApp::new();
    // Enter the setup page the way the app bar does, then start a scan.
    app.app.invoke_storage_clicked();
    app.app.invoke_scan_invite_clicked();
    assert!(app.app.get_scan_active());

    let consumed = app.app.invoke_back_pressed();
    assert!(consumed, "back is consumed by the scan overlay");
    assert!(!app.app.get_scan_active(), "back cancels the scan");
}
