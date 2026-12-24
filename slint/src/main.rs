//! Slint shell for BorrowChecker (P1 POC).
//!
//! The shell owns the Crux [`Core`] in-process (no FFI): UI callbacks send
//! [`Event`]s, the returned [`Effect`]s are executed here, and the resulting
//! [`ViewModel`] is pushed into the Slint UI.

slint::include_modules!();

use std::cell::RefCell;
use std::rc::Rc;

use borrowchecker_core::{Counter, Effect, Event, ViewModel};
use crux_core::Core;

type SharedCore = Rc<RefCell<Core<Counter>>>;

fn main() {
    let ui = AppWindow::new().expect("failed to create the Slint window");
    let core: SharedCore = Rc::new(RefCell::new(Core::<Counter>::new()));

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
                // TODO(commit: persistence): write request.operation to disk.
                eprintln!("persist requested: count = {}", request.operation.count);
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
