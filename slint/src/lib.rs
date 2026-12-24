//! Slint shell for BorrowChecker (P1 POC).
//!
//! The shell owns the Crux [`Core`] in-process (no FFI): UI callbacks send
//! [`Event`]s, the returned [`Effect`]s are executed here, and the resulting
//! [`ViewModel`] is pushed into the Slint UI.
//!
//! Desktop (Linux/macOS/Windows) enters through [`run`] from the `main` binary;
//! Android enters through `android_main` below (NativeActivity loads this crate
//! as a cdylib).

slint::include_modules!();

mod persist;

use std::cell::RefCell;
use std::rc::Rc;

use borrowchecker_core::{Counter, Effect, Event, ViewModel};
use crux_core::Core;

type SharedCore = Rc<RefCell<Core<Counter>>>;

/// Create the window, wire it to a fresh (or restored) core, run the event loop.
pub fn run() {
    let ui = AppWindow::new().expect("failed to create the Slint window");
    // Restore the persisted model if a previous session left one behind.
    let model = persist::load().unwrap_or_default();
    let core: SharedCore = Rc::new(RefCell::new(Core::new_with(Counter, model)));

    fn dispatch(ui: &AppWindow, core: &SharedCore, event: Event) {
        let effects = core.borrow().process_event(event);
        for effect in effects {
            handle_effect(ui, core, effect);
        }
        let ViewModel { count } = core.borrow().view();
        ui.set_count(clamp_count(count));
    }

    fn handle_effect(ui: &AppWindow, core: &SharedCore, effect: Effect) {
        match effect {
            Effect::Render(_request) => {
                let ViewModel { count } = core.borrow().view();
                ui.set_count(clamp_count(count));
            }
            Effect::Persist(request) => {
                if let Err(err) = persist::save(&request.operation.model) {
                    eprintln!("failed to persist state: {err}");
                }
            }
        }
    }

    fn clamp_count(count: isize) -> i32 {
        i32::try_from(count).unwrap_or(i32::MAX)
    }

    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        ui.on_increment(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(&ui, &core, Event::Increment);
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        ui.on_decrement(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(&ui, &core, Event::Decrement);
            }
        });
    }

    // Initial render of the view model.
    let ViewModel { count } = core.borrow().view();
    ui.set_count(clamp_count(count));

    ui.run().expect("failed to run the Slint event loop");
}

/// Android entry point: `android.app.NativeActivity` dlopens this cdylib and
/// calls `android_main` (lib name configured in `android/app/src/main/AndroidManifest.xml`).
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    slint::android::init(app).expect("failed to initialize the Slint Android backend");
    run();
}
