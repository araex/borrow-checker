#![cfg(debug_assertions)]

//! Regression test for the storage-setup text-field overflow and scrolling.
//!
//! A single-line `TextInput` reports its full unwrapped text width as its
//! layout min-width (i-slint-core `TextInput::layout_info`, `TextWrap::NoWrap`
//! arm), and that min-width propagates up through the `TextField` rectangle
//! into the page `VerticalLayout`. On the backend-setup page the `Flickable`
//! has no explicit `content-width`, so its auto-computed content width becomes
//! `max(viewport, content min-width)` (i-slint-compiler `flickable.rs`):
//! once the entered text is wider than the field, the content grows past the
//! viewport, the form is pushed out of view and the whole page scrolls
//! sideways.
//!
//! The fix has two parts, both covered here:
//! - `TextField` wraps the editor in a clipped viewport rectangle with an
//!   explicit `min-width: 0px`, so the editor's text width no longer
//!   propagates into the page layout; the page `Flickable`s pin
//!   `content-width: self.width`.
//! - Slint's `TextInput` does not scroll on its own (its docs delegate that
//!   to the enclosing widget via `cursor-position-changed`), so `TextField`
//!   implements the documented pattern: the editor is as wide as its text
//!   (`width: max(parent.width, self.preferred-width)`) inside the clipped
//!   viewport, and a `cursor-position-changed` handler shifts it so the
//!   cursor stays visible.
//!
//! This test puts the backend-setup page on a phone-width window, fills the
//! git fields with over-long values, and asserts that (a) the page content is
//! not pushed sideways out of the window, (b) every labeled element and every
//! editor viewport stays inside the content column (measured off the
//! full-width Continue button), (c) all relevant editors are visible, and (d)
//! moving the cursor to the end of an overflowing editor scrolls it left so
//! the previously cut-off text becomes reachable.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use borrowchecker_slint::{AppWindow, FormContext, SharedCore, SharedStorage, testing};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, init_no_event_loop};
use slint::ComponentHandle as _;

#[test]
fn long_setup_text_stays_inside_the_content_column() {
    check_setup_fields("https://github.com/Wuestenschiff/bc-40c3-test.git", 2);
}

#[test]
fn long_ssh_setup_text_stays_inside_the_content_column() {
    check_setup_fields("git@github.com:Wuestenschiff/bc-40c3-test.git", 3);
}

#[test]
fn local_repository_needs_only_the_path() {
    check_setup_fields("/Users/example/my-long-local-repository-path.git", 1);
}

fn check_setup_fields(url: &str, field_count: usize) {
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
    app.set_setup_remote_url(url.into());
    app.set_setup_secret(
        "ghp_0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd".into(),
    );
    app.set_setup_passphrase("correct horse battery staple correct horse battery staple".into());
    // Run change handlers and the conditional-instantiation pass.
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));

    // The testing backend uses scale factor 1.0, so physical == logical px.
    let window_width = app.window().size().width as f32;

    // (a) The page content must not be pushed sideways out of the window.
    // Before the fix the grown min-width made the Flickable content 1279px
    // wide and shifted the whole form to x=424.5.
    let setup_body = ElementHandle::find_by_element_id(&app, "AppWindow::setup-body")
        .next()
        .expect("setup-body must exist");
    assert!(
        setup_body.absolute_position().x <= 1.0,
        "setup form pushed sideways: x={} (window {window_width}px)",
        setup_body.absolute_position().x
    );
    assert!(
        setup_body.size().width <= window_width + 1.0,
        "setup form wider than the window: {}px > {window_width}px",
        setup_body.size().width
    );

    // The Continue button stretches across the content column; its right
    // edge is the reference no form element may cross.
    let continue_btn = ElementHandle::find_by_accessible_label(&app, "Continue")
        .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
        .expect("Continue button must be visible");
    let content_right = continue_btn.absolute_position().x + continue_btn.size().width;

    // (b) Every labeled element stays inside the content column. Editors
    // (role TextInput) are exempt: their element is as wide as their text by
    // design and is clipped by the viewport rectangle — what must stay inside
    // the column is the viewport, checked below.
    for el in ElementQuery::from_root(&app).find_all() {
        let Some(label) = el.accessible_label() else {
            continue;
        };
        if label.is_empty() || el.accessible_role() == Some(AccessibleRole::TextInput) {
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
    }

    // (c) The editor viewports stay inside the content column, and all
    // relevant editors are visible (if the form scrolled out of view, the
    // clipped elements are not found at all).
    let viewports: Vec<ElementHandle> =
        ElementHandle::find_by_element_id(&app, "TextField::editor-viewport").collect();
    let editors: Vec<ElementHandle> = ElementQuery::from_root(&app)
        .find_all()
        .into_iter()
        .filter(|e| e.accessible_role() == Some(AccessibleRole::TextInput))
        .collect();
    assert_eq!(viewports.len(), field_count);
    assert_eq!(editors.len(), field_count);
    for vp in &viewports {
        let right = vp.absolute_position().x + vp.size().width;
        assert!(
            right <= content_right + 1.0,
            "editor viewport overflows the content column: right edge {right}px > \
             content right edge {content_right}px"
        );
    }

    // (d) Moving the cursor to the end of an overflowing editor scrolls it
    // left (Slint's TextInput does not scroll on its own; TextField shifts
    // the editor via cursor-position-changed). Short text must not scroll.
    // Viewports and editors appear in the same document order (one pair per
    // TextField), so they can be zipped.
    for (vp, ed) in viewports.iter().zip(editors.iter()) {
        let overflowing = ed.size().width > vp.size().width + 1.0;
        let x_before = ed.absolute_position().x;
        // Clamped to the text end; fires cursor-position-changed.
        ed.set_accessible_selection_offsets(0, 1_000_000);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
        let x_after = ed.absolute_position().x;
        if overflowing {
            assert!(
                x_after < x_before - 1.0,
                "overflowing editor did not scroll to reveal its end: \
                 x {x_before}px -> {x_after}px (viewport {}px, editor {}px)",
                vp.size().width,
                ed.size().width
            );
        } else {
            assert!(
                (x_after - x_before).abs() <= 1.0,
                "short text must not scroll: x {x_before}px -> {x_after}px"
            );
        }
    }
}
