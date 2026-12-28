#![cfg(debug_assertions)]

//! Regression test for the storage-setup text-field overflow.
//!
//! A single-line `TextInput` reports its full unwrapped text width as its
//! layout min-width (i-slint-core `TextInput::layout_info`, `TextWrap::NoWrap`
//! arm), and that min-width propagates up through the `TextField` rectangle
//! into the page `VerticalLayout`. On the backend-setup page the `Flickable`
//! has no explicit `content-width`, so its auto-computed content width becomes
//! `max(viewport, content min-width)` (i-slint-compiler `flickable.rs`):
//! once the entered text is wider than the field, the content grows past the
//! viewport, the form is pushed out of view and the whole UI scrolls
//! sideways. The floating label `Text` has the same problem (default
//! `overflow: clip` keeps its min-width at the full label width).
//!
//! This test puts the backend-setup page on a phone-width window, fills the
//! git fields with over-long values, and asserts that (a) no element extends
//! past the window's right edge and (b) every labeled form element stays
//! visible inside the content column (measured off the full-width Continue
//! button).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use borrowchecker_slint::{AppWindow, FormContext, SharedCore, SharedStorage, testing};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, init_no_event_loop};
use slint::ComponentHandle as _;

#[test]
fn long_setup_text_stays_inside_the_content_column() {
    init_no_event_loop();
    let app = AppWindow::new().unwrap();
    // show() must come before the property sets: `if` branches materialize on
    // property change once the component is attached to the window.
    app.show().unwrap();
    let core: SharedCore = testing::core();
    let storage: SharedStorage = Rc::new(RefCell::new(None));
    let context: Rc<RefCell<FormContext>> = testing::form_context();
    testing::wire(&app, &core, &storage, &context);

    // Phone-width window, like the reported device.
    app.window().set_size(slint::LogicalSize::new(430.0, 932.0));
    app.set_page("backend-setup".into());
    app.set_setup_backend("git".into());
    // The URL from the bug report, then a token far longer than the field.
    app.set_setup_remote_url("https://github.com/Wuestenschiff/bc-40c3-test.git".into());
    app.set_setup_secret(
        "ghp_0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd".into(),
    );
    app.set_setup_passphrase("correct horse battery staple correct horse battery staple".into());
    // Run change handlers and the conditional-instantiation pass.
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));

    // The testing backend uses scale factor 1.0, so physical == logical px.
    let window_width = app.window().size().width as f32;

    // (a) Nothing may extend past the window's right edge — that is what makes
    // the whole page horizontally scrollable.
    let mut worst: Option<(f32, String)> = None;
    for el in ElementQuery::from_root(&app).find_all() {
        let right = el.absolute_position().x + el.size().width;
        if right > window_width + 1.0 {
            let desc = format!(
                "type={:?} id={:?} label={:?} right={right}px",
                el.type_name(),
                el.id(),
                el.accessible_label().map(|l| l.to_string())
            );
            if worst.as_ref().is_none_or(|(w, _)| right > *w) {
                worst = Some((right, desc));
            }
        }
    }
    assert!(
        worst.is_none(),
        "element extends past the {window_width}px window: {}",
        worst.unwrap().1
    );

    // (b) Every visible labeled element stays inside the content column,
    // and all three git-backend editors are visible (if the form scrolled
    // out of view, the clipped elements are not found at all). This is
    // deliberately label-copy-agnostic: the secret field's label text
    // varies with the entered URL scheme.
    let continue_btn = ElementHandle::find_by_accessible_label(&app, "Continue")
        .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
        .expect("Continue button must be visible");
    let content_right = continue_btn.absolute_position().x + continue_btn.size().width;

    let mut editors = 0;
    for el in ElementQuery::from_root(&app).find_all() {
        let Some(label) = el.accessible_label() else {
            continue;
        };
        if label.is_empty() {
            continue;
        }
        let right = el.absolute_position().x + el.size().width;
        assert!(
            right <= content_right + 1.0,
            "labeled element {label:?} overflows the content column: right edge \
             {right}px > content right edge {content_right}px (role {:?}, type {:?})",
            el.accessible_role(),
            el.type_name(),
        );
        if el.accessible_role() == Some(AccessibleRole::TextInput) {
            editors += 1;
        }
    }
    assert_eq!(
        editors, 3,
        "expected the 3 git-backend editors (remote URL, secret, passphrase) to be visible"
    );
}
