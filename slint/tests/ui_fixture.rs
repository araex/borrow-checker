#![cfg(debug_assertions)]

//! Headless fixture and shell regression tests for the PoC-derived UI.

#[path = "support/fixture.rs"]
mod fixture_support;

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use borrowchecker_core::domain::{Screen, SplitMode};
use borrowchecker_core::{ChoiceVm, DisputeVm, Event, HeaderKind, Model, SaveState};
use borrowchecker_slint::testing;
use borrowchecker_slint::{
    AppWindow, DisputeItem, FormContext, HeaderLineItem, SettlementTransferItem, SharedCore,
    SharedStorage,
};
use fixture_support::{fixture, model};
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use slint::{ComponentHandle as _, Model as _, ModelRc, VecModel};
use uuid::Uuid;

fn assert_label(app: &AppWindow, label: &str) {
    assert!(
        ElementHandle::find_by_accessible_label(app, label)
            .next()
            .is_some(),
        "missing accessible label {label:?}"
    );
}

fn button(app: &AppWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, label)
        .find(|element| element.accessible_role() == Some(AccessibleRole::Button))
        .unwrap_or_else(|| panic!("missing button {label:?}"))
}

fn radio(app: &AppWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, label)
        .find(|element| element.accessible_role() == Some(AccessibleRole::RadioButton))
        .unwrap_or_else(|| panic!("missing radio {label:?}"))
}

fn click(element: &ElementHandle) {
    element.mock_single_click(slint::platform::PointerEventButton::Left);
}

fn counter() -> Rc<Cell<usize>> {
    Rc::new(Cell::new(0))
}

fn bump(counter: &Rc<Cell<usize>>) -> impl FnMut() + 'static {
    let counter = counter.clone();
    move || counter.set(counter.get() + 1)
}

/// Simulate the shell/core roundtrip for split-mode picks in fixture tests:
/// the picked mode becomes the draft mode and the view re-renders with it
/// (mode property, equal-split flag and the chip label all follow), exactly
/// like `set_editor_view` + `on_change_mode` do against a real core.
fn wire_mode_roundtrip(app: &AppWindow) {
    let weak = app.as_weak();
    app.on_change_mode(move |mode| {
        if let Some(app) = weak.upgrade() {
            let name = if mode.as_str() == "equal" {
                "equally"
            } else {
                mode.as_str()
            };
            let name = name.to_string();
            app.set_split_mode(mode);
            app.set_equal_split(name == "equally");
            app.set_split_mode_button_label(format!("and split {name}").into());
        }
    });
}

// ---------------------------------------------------------------------------
// Fixture-driven tests (properties set directly; no core involved)
// ---------------------------------------------------------------------------

#[test]
fn editor_currency_dropdown_selects_every_allowed_currency() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("editor.json");
    // The currency is the teal prefix string in the amount field...
    assert_label(&app, "Currency: EUR");
    assert_eq!(app.get_sheet(), "", "dropdown is not a sheet/screen");
    // ...tapping it opens an inline dropdown listing every allowed currency.
    click(&button(&app, "Currency: EUR"));
    for code in ["EUR", "USD", "GBP", "CHF", "JPY"] {
        assert_label(&app, &format!("Currency {code}"));
    }
    // Every currency is selectable — cycle through all five (the dropdown
    // previously appeared to offer only CHF).
    let weak = app.as_weak();
    app.on_currency_picked(move |currency| {
        // Simulate the shell/core roundtrip: the picked currency becomes the
        // draft currency and the view re-renders with it.
        if let Some(app) = weak.upgrade() {
            app.set_form_currency(currency);
        }
    });
    for code in ["USD", "GBP", "CHF", "JPY", "EUR"] {
        click(&button(&app, &format!("Currency {code}")));
        assert_eq!(app.get_form_currency(), code, "picking {code}");
        assert_eq!(app.get_sheet(), "", "dropdown is not a sheet");
        if code != "EUR" {
            // Reopen the dropdown from the updated prefix for the next pick.
            click(&button(&app, &format!("Currency: {code}")));
        }
    }
}

#[test]
fn home_fx_balances_show_one_entry_per_person_with_estimated_totals() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home_fx.json");
    click(&button(&app, "Balances"));
    assert_eq!(app.get_tab(), 1);
    // One entry per person, listing every non-zero currency...
    assert_label(&app, "Ana");
    assert_label(&app, "+47.60 EUR");
    assert_label(&app, "+20.00 USD");
    assert_label(&app, "Bo");
    assert_label(&app, "-47.60 EUR");
    assert_label(&app, "-20.00 USD");
    // ...plus the estimated home-currency total line per person...
    assert_label(&app, "~ 66.00 EUR");
    assert_label(&app, "~ -66.00 EUR");
    // ...and the rate-date caption once.
    assert_label(&app, "Estimated totals use daily rates as of 2026-12-28");
    // Exactly two balance entries (one per person), not per currency.
    assert_eq!(app.get_balances().row_count(), 2);
}

#[test]
fn home_fixture_tabs_sync_ledger_and_debug_hook() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    assert_label(&app, "You are owed 6.00 EUR");
    assert_label(&app, "Ana paid, split equally");
    assert_label(&app, "12.00 EUR");
    assert_label(&app, "you lent 6.00 EUR");

    click(&button(&app, "Balances"));
    assert_eq!(app.get_tab(), 1);
    assert_label(&app, "-6.00 EUR");
    click(&button(&app, "Activity"));
    assert_eq!(app.get_tab(), 2);
    assert_label(&app, "Ana added Lunch, 12.00 EUR");
    assert_label(&app, "Pending");

    let syncs = counter();
    app.on_sync_clicked(bump(&syncs));
    click(&button(&app, "Sync"));
    assert_eq!(syncs.get(), 1);
    assert_eq!(app.get_last_event(), "sync");

    assert_eq!(
        ElementHandle::find_by_accessible_label(&app, "Choose group: Home group").count(),
        1,
        "the group name appears once, as the tappable title"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Choose group")
            .next()
            .is_none(),
        "the separate selector chip is removed"
    );
    click(&button(&app, "Choose group: Home group"));
    assert_eq!(app.get_sheet(), "ledger");
    let selected = Rc::new(RefCell::new(String::new()));
    let selected_clone = selected.clone();
    app.on_ledger_selected(move |id| *selected_clone.borrow_mut() = id.to_string());
    click(&button(&app, "Choose group: Second"));
    assert_eq!(&*selected.borrow(), "10000000-0000-0000-0000-000000000002");
    assert_eq!(app.get_sheet(), "");

    let injections = counter();
    app.on_inject_test_dispute(bump(&injections));
    click(&button(&app, "Inject test dispute"));
    assert_eq!(injections.get(), 1);
    assert_eq!(app.get_last_event(), "inject_test_dispute");
}

#[test]
fn home_empty_disputed_and_resume_states() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let app = fixture("home_empty.json");
        assert_label(&app, "No groups yet.");
        assert!(
            ElementHandle::find_by_accessible_label(&app, "Add expense")
                .next()
                .is_none()
        );
    }
    {
        let app = fixture("home_disputed.json");
        assert_label(&app, "Balances are hidden while a conflict is open");
        assert_label(&app, "1 expense needs review");
        click(&button(&app, "Balances"));
        assert_label(&app, "Review conflict");
        let reviews = counter();
        app.on_review_clicked(bump(&reviews));
        click(&button(&app, "Review conflict"));
        assert_eq!(reviews.get(), 1);
        let resumes = counter();
        app.on_resume_draft_clicked(bump(&resumes));
        click(&button(&app, "Resume draft"));
        assert_eq!(resumes.get(), 1);
    }
    {
        let app = fixture("ledger_loading.json");
        assert_label(&app, "Loading group…");
        assert_label(&app, "Last good group");
    }
}

#[test]
fn editor_fixture_labels_save_payer_and_inline_splits() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("editor.json");
    assert_eq!(app.get_sheet(), "");
    assert_label(&app, "Amount");
    assert_label(&app, "Description");
    // The currency stays the teal prefix string in the amount field; tapping
    // it opens an inline dropdown (not a sheet/screen).
    assert_eq!(app.get_sheet(), "");
    assert_label(&app, "Currency: EUR");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Time")
            .next()
            .is_none()
    );
    assert_label(&app, "Paid by Ana");
    assert_label(&app, "and split equally");
    assert_label(&app, "Split equally");
    assert_label(&app, "6.00 EUR each");
    assert_label(&app, "Select at least one participant.");
    // The member pills stay on the form in every mode; in Equal mode they
    // toggle membership inline. This fixture checks both participants.
    assert_label(&app, "Ana");
    assert_label(&app, "Bo");
    assert_eq!(button(&app, "Save").accessible_enabled(), Some(false));
    assert!(app.get_preview_valid());
    assert!(app.get_assigned_ok());
    assert!(app.get_equal_preview_visible());

    // Equal-mode pills toggle inline and fire the live callback.
    let toggles = Rc::new(RefCell::new(Vec::new()));
    let toggles_clone = toggles.clone();
    app.on_participant_toggled(move |id, checked| {
        toggles_clone.borrow_mut().push((id.to_string(), checked));
    });
    let bo_pill = button(&app, "Bo");
    assert_eq!(bo_pill.accessible_checked(), Some(true));
    click(&bo_pill);
    assert_eq!(bo_pill.accessible_checked(), Some(false));
    assert_eq!(
        &*toggles.borrow(),
        &vec![("20000000-0000-0000-0000-000000000002".to_string(), false)]
    );
    assert_eq!(app.get_last_event(), "toggle_split_participant");
    click(&bo_pill);
    assert_eq!(bo_pill.accessible_checked(), Some(true));

    click(&button(&app, "Paid by Ana"));
    assert_eq!(app.get_sheet(), "payer");
    let payers = Rc::new(RefCell::new(String::new()));
    let payers_clone = payers.clone();
    app.on_payer_selected(move |id, name| {
        *payers_clone.borrow_mut() = format!("{id}:{name}");
    });
    click(&button(&app, "Payer Bo"));
    assert_eq!(&*payers.borrow(), "20000000-0000-0000-0000-000000000002:Bo");
    assert_eq!(app.get_form_payer(), "Bo");
    assert_eq!(app.get_sheet(), "");

    // The split chip opens the full split screen (not a sheet), which
    // carries the mode selector.
    wire_mode_roundtrip(&app);
    click(&button(&app, "and split equally"));
    assert_eq!(app.get_sheet(), "");
    assert!(app.get_split_screen_open());
    assert_eq!(app.get_last_event(), "open_split_screen");
    assert_label(&app, "Split");
    assert_label(&app, "Equally");
    assert_label(&app, "Custom");
    assert_label(&app, "Remainder");
    click(&button(&app, "Custom"));
    assert_eq!(app.get_split_mode(), "custom");
    assert!(!app.get_equal_split());
    assert!(app.get_split_screen_open());
    assert_label(&app, "Custom split");
    assert_label(&app, "Ana share");
    assert_label(&app, "Bo share");
    assert_label(
        &app,
        "Leave blank to exclude. Enter an amount (20 = EUR 20.00) or a ratio (1/2 = half the remainder).",
    );
    assert_label(&app, "0.00 EUR remaining");

    // Done closes the screen and returns focus to the chip that opened it.
    let dones = counter();
    app.on_split_screen_done(bump(&dones));
    click(&button(&app, "Done"));
    assert_eq!(dones.get(), 1);
    assert!(!app.get_split_screen_open());
    assert_eq!(app.get_last_event(), "split_screen_done");
    assert_eq!(app.get_focus_target(), "mode");
    assert_label(&app, "Custom split");

    // Back from the screen fires the cancel callback (core restores the
    // snapshot; fixture-level there is no core, so only the callback runs).
    click(&button(&app, "and split custom"));
    assert!(app.get_split_screen_open());
    let cancels = counter();
    app.on_split_screen_cancelled(bump(&cancels));
    click(&button(&app, "Back"));
    assert_eq!(cancels.get(), 1);
    assert!(!app.get_split_screen_open());
    assert_eq!(app.get_last_event(), "split_screen_cancelled");
    assert_eq!(app.get_focus_target(), "mode");

    // Back to Equal through the selector; the form pills are interactive
    // again and the preview line returns.
    click(&button(&app, "and split custom"));
    click(&button(&app, "Equally"));
    assert_eq!(app.get_split_mode(), "equal");
    assert!(app.get_equal_split());
    click(&button(&app, "Done"));
    assert!(!app.get_split_screen_open());
    assert_label(&app, "Split equally");
    assert_label(&app, "6.00 EUR each");
    assert!(app.get_equal_preview_visible());
    assert_eq!(app.get_form_currency(), "EUR");
}

#[test]
fn review_fixture_choice_enablement_revise_and_deleted_once() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let app = fixture("review.json");
        assert_label(&app, "Conflict review");
        assert_label(&app, "Ana, Dec 25 12:53");
        assert_label(&app, "Lunch");
        assert_label(&app, "Second expense");
        assert_eq!(app.get_review_disputes().row_count(), 2);
        assert_label(&app, "12.00 EUR");
        assert_eq!(
            ElementHandle::find_by_accessible_label(&app, "Deleted").count(),
            1,
            "Deleted must be rendered once, not once as summary and once as amount"
        );
        assert_eq!(
            button(&app, "Keep this version").accessible_enabled(),
            Some(false)
        );
        assert_eq!(
            button(&app, "Revise instead").accessible_enabled(),
            Some(false)
        );
        assert_eq!(
            button(&app, "Delete expense").accessible_enabled(),
            Some(true),
            "Delete expense never requires a pick"
        );
        let choice = radio(&app, "Ana, Dec 25 12:53, Lunch, 12.00 EUR");
        assert_eq!(choice.accessible_checked(), Some(false));
        let picks = Rc::new(RefCell::new(String::new()));
        let picks_clone = picks.clone();
        app.on_choice_selected(move |expense, version| {
            *picks_clone.borrow_mut() = format!("{expense}:{version}");
        });
        click(&choice);
        assert_eq!(
            &*picks.borrow(),
            "30000000-0000-0000-0000-000000000001:40000000-0000-0000-0000-000000000001"
        );
    }
    {
        let app = fixture("review_picked.json");
        assert_eq!(
            button(&app, "Keep this version").accessible_enabled(),
            Some(true)
        );
        assert_eq!(
            button(&app, "Revise instead").accessible_enabled(),
            Some(true)
        );
        assert_eq!(
            button(&app, "Delete expense").accessible_enabled(),
            Some(true)
        );
        let keeps = counter();
        app.on_keep_clicked({
            let keeps = keeps.clone();
            move |_, _| keeps.set(keeps.get() + 1)
        });
        click(&button(&app, "Keep this version"));
        assert_eq!(keeps.get(), 1);
        let revisions = counter();
        app.on_revise_clicked({
            let revisions = revisions.clone();
            move |_, _| revisions.set(revisions.get() + 1)
        });
        click(&button(&app, "Revise instead"));
        assert_eq!(revisions.get(), 1);
        let deletes = counter();
        app.on_dispute_delete_clicked({
            let deletes = deletes.clone();
            move |_| deletes.set(deletes.get() + 1)
        });
        click(&button(&app, "Delete expense"));
        assert_eq!(deletes.get(), 1);
    }
    {
        let app = fixture("review_deleted_picked.json");
        assert_eq!(
            button(&app, "Keep this version").accessible_enabled(),
            Some(false),
            "a deletion version cannot be kept as an expense"
        );
        assert_eq!(
            button(&app, "Revise instead").accessible_enabled(),
            Some(false),
            "a deletion version cannot be revised as an expense"
        );
        assert_eq!(
            button(&app, "Delete expense").accessible_enabled(),
            Some(true)
        );
    }
}

#[test]
fn onboarding_global_retries_and_identity_callbacks() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("onboarding.json");
    assert_label(&app, "Who are you?");
    assert_label(&app, "Display name");
    // Only the highest-priority error banner is shown at a time: with
    // error-text set, the load/ledger banners and their retry buttons are
    // suppressed, so a single banner never pushes the app bar away.
    assert_label(
        &app,
        "Couldn't save locally. The change wasn't saved. Try again.",
    );
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Something went wrong. Try again.")
            .next()
            .is_none()
    );
    assert_eq!(button(&app, "Retry save").accessible_enabled(), Some(true));
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Retry load")
            .next()
            .is_none()
    );
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Retry group load")
            .next()
            .is_none()
    );

    let saves = counter();
    app.on_retry_save(bump(&saves));
    click(&button(&app, "Retry save"));
    assert_eq!(saves.get(), 1);

    // Clearing error-text reveals the next banner in priority order.
    app.set_error_text("".into());
    assert_label(&app, "Something went wrong. Try again.");
    assert_eq!(button(&app, "Retry load").accessible_enabled(), Some(true));
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Retry save")
            .next()
            .is_none()
    );
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Retry group load")
            .next()
            .is_none()
    );
    let loads = counter();
    app.on_retry_load(bump(&loads));
    click(&button(&app, "Retry load"));
    assert_eq!(loads.get(), 1);

    // Clearing the load error reveals the ledger banner.
    app.set_load_error_text("".into());
    assert_eq!(
        button(&app, "Retry group load").accessible_enabled(),
        Some(true)
    );
    let group_loads = counter();
    app.on_retry_ledger_load(bump(&group_loads));
    click(&button(&app, "Retry group load"));
    assert_eq!(group_loads.get(), 1);

    let selections = counter();
    app.on_select_entity({
        let selections = selections.clone();
        move |_| selections.set(selections.get() + 1)
    });
    click(&button(&app, "Ana"));
    assert_eq!(selections.get(), 1);
    let additions = Rc::new(RefCell::new(String::new()));
    let additions_clone = additions.clone();
    app.on_add_entity(move |name| *additions_clone.borrow_mut() = name.to_string());
    click(&button(&app, "Create member"));
    assert_eq!(&*additions.borrow(), "New person");
    assert_eq!(app.get_new_member_name(), "New person");
}

#[test]
fn onboarding_gate_fixture_shows_join_prompt_and_existing_members() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("onboarding_gate.json");
    assert_label(&app, "Join Lisbon");
    assert_label(
        &app,
        "Set your name to join as a new member, or pick your name below if you're already a member.",
    );
    assert_label(&app, "Already a member of Lisbon? Pick your name:");
    assert_label(&app, "Display name");
    assert_label(&app, "Join as new member");
    assert_label(&app, "Ana");
    assert_label(&app, "Bo");
    // The join submit is disabled until a name is entered.
    assert_eq!(
        button(&app, "Join as new member").accessible_enabled(),
        Some(false)
    );
    app.set_new_member_name("Cy".into());
    assert_eq!(
        button(&app, "Join as new member").accessible_enabled(),
        Some(true)
    );

    let selections = counter();
    app.on_select_entity({
        let selections = selections.clone();
        move |_| selections.set(selections.get() + 1)
    });
    click(&button(&app, "Ana"));
    assert_eq!(selections.get(), 1);
    let additions = Rc::new(RefCell::new(String::new()));
    let additions_clone = additions.clone();
    app.on_add_entity(move |name| *additions_clone.borrow_mut() = name.to_string());
    click(&button(&app, "Join as new member"));
    assert_eq!(&*additions.borrow(), "Cy");
}

#[test]
fn back_closes_sheet_then_uses_platform_default_on_home() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("editor.json");
    app.set_sheet("payer".into());
    assert!(app.invoke_back_pressed());
    assert_eq!(app.get_sheet(), "");
    let cancels = counter();
    app.on_cancel_clicked(bump(&cancels));
    assert!(app.invoke_back_pressed());
    assert_eq!(cancels.get(), 1);
    app.set_page("home".into());
    assert!(!app.invoke_back_pressed());
}

#[test]
fn editor_keyboard_resizes_viewport() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("editor.json");
    let editor = ElementHandle::find_by_element_type_name(&app, "Flickable")
        .next()
        .unwrap();
    let old_height = editor.size().height;
    app.set_keyboard_height(300.0);
    let new_height = editor.size().height;
    assert!(
        new_height < old_height,
        "keyboard must resize the editor viewport: {old_height} -> {new_height}"
    );
}

#[test]
fn editor_equal_preview_hidden_until_a_real_preview_exists() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("editor_empty.json");
    assert_eq!(app.get_sheet(), "");
    app.window()
        .set_size(slint::LogicalSize::new(430.0, 1400.0));
    assert_label(&app, "Split equally");
    // The fixture still carries the placeholder text, but the equal editor
    // hides the per-person preview until an amount and a picked participant
    // produce a real preview.
    assert!(!app.get_equal_preview_visible());
    assert!(
        ElementHandle::find_by_accessible_label(&app, "— each")
            .next()
            .is_none()
    );
    assert_label(&app, "Select at least one participant.");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "0.00 EUR of 0.00 EUR")
            .next()
            .is_none()
    );
    // No participant is picked in this fixture: the pills show it and the
    // empty-selection warning stays on the form.
    let ana_pill = button(&app, "Ana");
    let bo_pill = button(&app, "Bo");
    assert_eq!(ana_pill.accessible_checked(), Some(false));
    assert_eq!(bo_pill.accessible_checked(), Some(false));

    // The chip opens the split screen; picking Custom there switches the
    // mode live (wire_mode_roundtrip simulates the shell/core roundtrip).
    wire_mode_roundtrip(&app);
    click(&button(&app, "and split equally"));
    assert!(app.get_split_screen_open());
    assert_eq!(app.get_sheet(), "");
    click(&button(&app, "Custom"));
    assert_label(&app, "Custom split");
    assert_label(&app, "— remaining");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "0.00 EUR remaining")
            .next()
            .is_none()
    );
    click(&button(&app, "Done"));
    assert!(!app.get_split_screen_open());
    // Back on the form, Custom mode shows the pills plus the live status
    // line instead of the inline share editors.
    assert_label(&app, "Custom split");
    assert_label(&app, "— remaining");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Ana share")
            .next()
            .is_none(),
        "share editors moved to the split screen"
    );

    let valid = fixture("editor.json");
    assert_eq!(valid.get_sheet(), "");
    assert!(!valid.get_split_screen_open());
    assert!(valid.get_equal_preview_visible());
    assert_label(&valid, "6.00 EUR each");
}

#[test]
fn editor_split_screen_checklist_toggles_live_and_focus_returns() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("editor.json");
    wire_mode_roundtrip(&app);

    // The chip opens the split screen with the mode selector and the Equal
    // checklist.
    click(&button(&app, "and split equally"));
    assert!(app.get_split_screen_open());
    assert_eq!(app.get_sheet(), "");
    assert_eq!(app.get_last_event(), "open_split_screen");
    assert_label(&app, "Split");
    assert_label(&app, "Equally");
    assert_label(&app, "Custom");
    assert_label(&app, "Remainder");

    // Checklist rows toggle live and fire the participant callback.
    let toggles = Rc::new(RefCell::new(Vec::new()));
    let toggles_clone = toggles.clone();
    app.on_participant_toggled(move |id, checked| {
        toggles_clone.borrow_mut().push((id.to_string(), checked));
    });
    let bo_row = button(&app, "Bo");
    assert_eq!(bo_row.accessible_checked(), Some(true));
    click(&bo_row);
    assert_eq!(bo_row.accessible_checked(), Some(false));
    assert_eq!(app.get_last_event(), "toggle_split_participant");
    assert_eq!(
        &*toggles.borrow(),
        &vec![("20000000-0000-0000-0000-000000000002".to_string(), false)]
    );

    // Done closes the screen, fires the done callback and returns focus to
    // the chip that opened it.
    let dones = counter();
    app.on_split_screen_done(bump(&dones));
    click(&button(&app, "Done"));
    assert_eq!(dones.get(), 1);
    assert!(!app.get_split_screen_open());
    assert_eq!(app.get_last_event(), "split_screen_done");
    assert_eq!(app.get_focus_target(), "mode");

    // Switch to Custom through the screen selector; the form follows.
    click(&button(&app, "and split equally"));
    click(&button(&app, "Custom"));
    assert_eq!(app.get_split_mode(), "custom");
    click(&button(&app, "Done"));
    assert!(!app.get_split_screen_open());

    // In Custom mode the form pills open the screen instead of toggling,
    // and focus returns to the pill that opened it.
    let ana_pill = button(&app, "Ana");
    click(&ana_pill);
    assert!(app.get_split_screen_open());
    assert_eq!(app.get_last_event(), "open_split_screen");
    assert_eq!(
        app.get_split_screen_opener(),
        "split-pill-20000000-0000-0000-0000-000000000001"
    );
    assert_eq!(
        toggles.borrow().len(),
        1,
        "the pill opened the screen instead of toggling"
    );
    click(&button(&app, "Done"));
    assert!(!app.get_split_screen_open());
    assert_eq!(
        app.get_focus_target(),
        "split-pill-20000000-0000-0000-0000-000000000001"
    );

    // Hardware Back from the screen fires the cancel callback and returns
    // focus to the opener.
    click(&button(&app, "and split custom"));
    assert!(app.get_split_screen_open());
    let cancels = counter();
    app.on_split_screen_cancelled(bump(&cancels));
    assert!(app.invoke_back_pressed());
    assert_eq!(cancels.get(), 1);
    assert!(!app.get_split_screen_open());
    assert_eq!(app.get_last_event(), "split_screen_cancelled");
    assert_eq!(app.get_focus_target(), "mode");
}

#[test]
fn editor_payer_split_sentence_fits_one_line_and_wraps_between_phrases() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("editor.json");
    assert_eq!(app.get_sheet(), "");
    // No selected identity in this fixture: the payer chip shows the name.
    assert_eq!(app.get_payer_display(), "Ana");

    // Separate accessible tap targets survive the compaction.
    let payer = button(&app, "Paid by Ana");
    let mode = button(&app, "and split equally");

    // Element handles are live: read each measurement right after its change.
    app.window().set_size(slint::LogicalSize::new(600.0, 900.0));
    let payer_y = payer.absolute_position().y;
    let mode_y = mode.absolute_position().y;
    assert!(
        (payer_y - mode_y).abs() < 1.0,
        "wide enough: payer and split phrases share one line (payer y {payer_y}, mode y {mode_y})"
    );

    app.window().set_size(slint::LogicalSize::new(280.0, 800.0));
    let payer_y = payer.absolute_position().y;
    let mode_y = mode.absolute_position().y;
    assert!(
        mode_y > payer_y + 1.0,
        "narrow: the split phrase wraps below the payer phrase, never inside one (payer y {payer_y}, mode y {mode_y})"
    );

    // "You" only when the payer is the selected identity.
    app.set_selected_member_id("20000000-0000-0000-0000-000000000001".into());
    assert_eq!(app.get_payer_display(), "You");
    app.set_selected_member_id("20000000-0000-0000-0000-000000000002".into());
    assert_eq!(app.get_payer_display(), "Ana");
    app.set_selected_member_id("".into());
    assert_eq!(app.get_payer_display(), "Ana");
}

#[test]
fn home_header_height_is_fixed_when_dispute_appears() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    let header = ElementHandle::find_by_accessible_label(&app, "Balance header")
        .next()
        .unwrap();
    let normal_height = header.size().height;
    let normal_tabs_y = button(&app, "Expenses").absolute_position().y;

    app.set_disputed(true);
    app.set_balance_amount("Balances are hidden while a conflict is open".into());
    app.set_disputes(model(vec![DisputeItem {
        expense_id: "30000000-0000-0000-0000-000000000001".into(),
        ..Default::default()
    }]));

    let disputed_header = ElementHandle::find_by_accessible_label(&app, "Balance header")
        .next()
        .unwrap();
    assert_eq!(disputed_header.size().height, normal_height);
    assert_eq!(
        button(&app, "Expenses").absolute_position().y,
        normal_tabs_y
    );

    let header_y = disputed_header.absolute_position().y;
    let header_bottom = header_y + disputed_header.size().height;
    for label in [
        "Balances are hidden while a conflict is open",
        "Review conflict",
    ] {
        let element = ElementHandle::find_by_accessible_label(&app, label)
            .next()
            .unwrap();
        let y = element.absolute_position().y;
        assert!(y >= header_y, "{label} starts above the reserved header");
        assert!(
            y + element.size().height <= header_bottom + 0.01,
            "{label} escapes the reserved header: y={y}, bottom={header_bottom}"
        );
    }
}

#[test]
fn home_header_currency_lines_cap_at_two_and_toggle_expands() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    app.set_balance_lines(model(vec![
        HeaderLineItem {
            text: "You are owed 47.60 EUR".into(),
            direction: 1,
        },
        HeaderLineItem {
            text: "You are owed 20.00 USD".into(),
            direction: 1,
        },
        HeaderLineItem {
            text: "You owe 5.00 JPY".into(),
            direction: -1,
        },
    ]));
    // Collapsed: the first two lines render, the third waits behind the toggle.
    assert_label(&app, "You are owed 47.60 EUR");
    assert_label(&app, "You are owed 20.00 USD");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "You owe 5.00 JPY")
            .next()
            .is_none(),
        "third currency line must stay hidden while collapsed"
    );
    // The down-arrow toggle expands to all lines, the up-arrow collapses back.
    click(&button(&app, "Show all balance lines"));
    assert_label(&app, "You owe 5.00 JPY");
    click(&button(&app, "Collapse balance lines"));
    assert!(
        ElementHandle::find_by_accessible_label(&app, "You owe 5.00 JPY")
            .next()
            .is_none(),
        "third currency line must hide again after collapsing"
    );
}

#[test]
fn toast_is_below_navigation_and_hidden_during_sheets() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    app.set_toast("Home group was created.".into());
    let navigation = button(&app, "Choose group: Home group");
    let navigation_bottom = navigation.absolute_position().y + navigation.size().height;
    let toast = ElementHandle::find_by_accessible_label(&app, "Home group was created.")
        .next()
        .unwrap();
    assert!(toast.absolute_position().y >= navigation_bottom);
    app.set_sheet("ledger".into());
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Home group was created.")
            .next()
            .is_none()
    );
}

#[test]
fn group_chooser_is_content_sized_and_clears_sync() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    // Hide the settle-up action so the app bar keeps the three trailing
    // buttons (sync, storage, debug) this test's geometry is written for.
    app.set_has_group(false);
    app.set_group_title("Lisbon 2026".into());
    let chooser = |app: &AppWindow| button(app, "Choose group: Home group");
    let sync_left = button(&app, "Sync").absolute_position().x;

    // Element handles are live: read each measurement right after its change.
    let (short_x, short_width) = {
        let short = chooser(&app);
        (short.absolute_position().x, short.size().width)
    };
    let short_height = chooser(&app).size().height;
    assert!(
        short_x + short_width + 48.0 <= sync_left,
        "group chooser stretches across the app bar"
    );
    assert!(short_height >= 48.0, "touch target shrank");

    app.set_group_title(
        "A group name so long that it would otherwise stretch across the entire app bar"
            .repeat(2)
            .into(),
    );
    let (long_x, long_width) = {
        let long = chooser(&app);
        (long.absolute_position().x, long.size().width)
    };
    let long_right = long_x + long_width;
    assert!(long_width > short_width, "long name did not grow");
    assert!(
        long_right <= sync_left && long_right >= sync_left - 24.0,
        "long name must elide just before Sync: right {long_right}, sync at {sync_left}"
    );
}

#[test]
fn settle_up_action_is_shown_for_a_group_and_fires() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    let settles = counter();
    app.on_settle_clicked(bump(&settles));
    click(&button(&app, "Settle up"));
    assert_eq!(settles.get(), 1);
    assert_eq!(app.get_last_event(), "settle_up");
    // The icon opens the settlement confirm sheet.
    assert_eq!(app.get_sheet(), "settle");

    // No group loaded: the settle-up action is not offered.
    let app = fixture("home_empty.json");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Settle up")
            .next()
            .is_none(),
        "settle-up action must be hidden without a group"
    );
}

#[test]
fn settle_sheet_lists_transfers_and_confirms_or_dismisses() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    app.set_settlement_plan_requested(true);
    app.set_has_settlement_plan(true);
    app.set_settlement_plan_proven(true);
    app.set_settlement_transfers(ModelRc::new(VecModel::from(vec![
        SettlementTransferItem {
            from_name: "Bo".into(),
            to_name: "Ana".into(),
            amount_text: "6.00".into(),
            currency: "EUR".into(),
            accessible_label: "Bo pays Ana 6.00 EUR".into(),
        },
        SettlementTransferItem {
            from_name: "Cy".into(),
            to_name: "Ana".into(),
            amount_text: "4.00".into(),
            currency: "EUR".into(),
            accessible_label: "Cy pays Ana 4.00 EUR".into(),
        },
    ])));
    app.set_sheet("settle".into());

    assert_label(&app, "Settle up");
    assert_label(&app, "Fewest possible transfers");
    assert_label(&app, "Bo pays Ana 6.00 EUR");
    assert_label(&app, "Cy pays Ana 4.00 EUR");

    let records = counter();
    app.on_record_settlement_plan(bump(&records));
    click(&button(&app, "Record payments"));
    assert_eq!(records.get(), 1);
    assert_eq!(app.get_last_event(), "record_settlement_plan");
    assert_eq!(app.get_sheet(), "", "confirm closes the sheet");

    app.set_sheet("settle".into());
    let dismissals = counter();
    app.on_dismiss_settlement_plan(bump(&dismissals));
    click(&button(&app, "Close"));
    assert_eq!(dismissals.get(), 1);
    assert_eq!(app.get_last_event(), "dismiss_settlement_plan");
    assert_eq!(app.get_sheet(), "", "close dismisses the sheet");
}

#[test]
fn settle_sheet_shows_empty_state_when_all_settled() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    app.set_settlement_plan_requested(true);
    app.set_has_settlement_plan(false);
    app.set_sheet("settle".into());
    assert_label(&app, "All settled");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Record payments")
            .next()
            .is_none(),
        "no confirm button without a proposed plan"
    );
}

#[test]
fn focus_ring_is_shown_for_keyboard_input_only() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    assert!(
        !app.global::<borrowchecker_slint::Input>().get_keyboard(),
        "focus ring visible before any input"
    );

    // Touch: tapping, then focus handed back programmatically, shows no ring.
    click(&button(&app, "Choose group: Home group"));
    app.set_focus_target("group-chooser".into());
    app.set_focus_generation(app.get_focus_generation() + 1);
    assert!(
        !app.global::<borrowchecker_slint::Input>().get_keyboard(),
        "tap must not show the focus ring"
    );

    // Keyboard: Tab navigation shows the ring...
    app.set_sheet("".into());
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: "\t".into() });
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: "\t".into() });
    assert!(
        app.global::<borrowchecker_slint::Input>().get_keyboard(),
        "keyboard navigation must show the focus ring"
    );

    // ...until the next pointer press.
    click(&button(&app, "Sync"));
    assert!(
        !app.global::<borrowchecker_slint::Input>().get_keyboard(),
        "pointer press must hide the focus ring"
    );
}

// ---------------------------------------------------------------------------
// Shell-driven tests (core + storage through the real dispatch path)
// ---------------------------------------------------------------------------

struct ShellFixture {
    app: AppWindow,
    core: SharedCore,
    context: Rc<RefCell<FormContext>>,
    storage: SharedStorage,
    root: PathBuf,
    first_group: Uuid,
    second_group: Uuid,
}

impl ShellFixture {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "borrowchecker-poc-ui-{}-{}-{}",
            std::process::id(),
            label,
            Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap();
        let storage = testing::storage(root.join("state.json"));
        let app = AppWindow::new().unwrap();
        app.show().unwrap();
        let core = testing::core_with(Model::default());
        let context = testing::form_context();
        let first_group = Self::add_group(&app, &core, &storage, &context, "First");
        let second_group = Self::add_group(&app, &core, &storage, &context, "Second");
        Self {
            app,
            core,
            context,
            storage,
            root,
            first_group,
            second_group,
        }
    }

    /// Atomically create a group with creator Ana and staged member Bo
    /// through the core's creation flow, driven like the shell drives it.
    fn add_group(
        app: &AppWindow,
        core: &SharedCore,
        storage: &SharedStorage,
        context: &RefCell<FormContext>,
        name: &str,
    ) -> Uuid {
        testing::dispatch(
            app,
            core,
            storage,
            Event::SetNewGroupName(name.to_string()),
            context,
        );
        testing::dispatch(
            app,
            core,
            storage,
            Event::SetCreatorName("Ana".to_string()),
            context,
        );
        testing::dispatch(
            app,
            core,
            storage,
            Event::StageNewPerson {
                name: "Bo".to_string(),
            },
            context,
        );
        testing::dispatch(app, core, storage, Event::CreateGroup, context);
        core.borrow().view().groups.last().unwrap().id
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

    /// Dispatch a sync and pump the worker's report back in, so the in-flight
    /// flag clears exactly like the production pump timer would.
    fn sync(&self) {
        self.dispatch(Event::Sync);
        testing::wait_for_sync(&self.app, &self.core, &self.storage, self.context.as_ref());
    }

    fn wire(&self) {
        testing::wire(&self.app, &self.core, &self.storage, &self.context);
    }

    fn state_path(&self) -> PathBuf {
        self.root.join("state.json")
    }

    fn open_editor(&self) {
        self.dispatch(Event::OpenExpenseForm(None));
        self.dispatch(Event::SetDraftAmount("12".to_string()));
    }

    fn current_group(&self) -> Uuid {
        self.core
            .borrow()
            .view()
            .groups
            .iter()
            .find(|group| group.is_current)
            .unwrap()
            .id
    }
}

fn break_store(path: &Path) -> PathBuf {
    let backup = path.with_extension("backup");
    fs::rename(path, &backup).unwrap();
    fs::create_dir_all(path).unwrap();
    backup
}

fn repair_store(path: &Path, backup: &Path) {
    fs::remove_dir_all(path).unwrap();
    fs::rename(backup, path).unwrap();
}

fn member_id(core: &SharedCore, name: &str) -> Uuid {
    core.borrow()
        .view()
        .members
        .iter()
        .find(|member| member.display_name == name)
        .unwrap()
        .id
}

fn manual_dispute_vm(expense_id: Uuid, version_id: Uuid, summary: &str) -> DisputeVm {
    DisputeVm {
        expense_id,
        picked: None,
        choices: vec![ChoiceVm {
            version_id,
            author_name: "Ana".to_string(),
            color_index: 0,
            time_text: "Dec 25 12:53".to_string(),
            summary: summary.to_string(),
            amount_text: Some("12.00 EUR".to_string()),
        }],
    }
}

fn share_input(app: &AppWindow, member_id: &str) -> String {
    app.get_custom_shares()
        .iter()
        .find(|share| share.entity_id == member_id)
        .map(|share| share.input.to_string())
        .unwrap()
}

fn participant_checked(app: &AppWindow, member_id: &str) -> bool {
    app.get_equal_participants()
        .iter()
        .find(|participant| participant.id == member_id)
        .map(|participant| participant.checked)
        .unwrap()
}

#[test]
fn shell_currency_and_rate_roundtrip_through_core_updates_the_prefix() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("fx-roundtrip");
    fixture.wire();
    fixture.open_editor();
    // The user's exact scenario: the core processes SetDraftCurrency and
    // emits Render — the teal prefix must follow, without any form-context
    // change (regression: the FX setters lived in the form-changed-only
    // path, so the prefix stayed stale).
    fixture.dispatch(Event::SetDraftCurrency("JPY".to_string()));
    assert_eq!(fixture.app.get_form_currency(), "JPY");
    // Rate roundtrip: typing a rate updates the field and the live preview.
    fixture.dispatch(Event::SetDraftRate("0.5".to_string()));
    assert_eq!(fixture.app.get_form_rate(), "0.5");
    // 12 JPY at 0.5 to home EUR → tracked as EUR 6.00.
    assert_eq!(
        fixture.app.get_form_converted_preview(),
        "→ tracked as 6.00 EUR"
    );
    // Changing the currency clears the rate in the UI as well.
    fixture.dispatch(Event::SetDraftCurrency("USD".to_string()));
    assert_eq!(fixture.app.get_form_currency(), "USD");
    assert_eq!(fixture.app.get_form_rate(), "");
    assert_eq!(fixture.app.get_form_converted_preview(), "");
}

#[test]
fn shell_save_failure_retries_same_operation_and_preserves_scroll() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("save-retry");
    fixture.open_editor();
    fixture.app.set_home_scroll_offset(123.0);
    let state_path = fixture.state_path();
    let backup = break_store(&state_path);
    fixture.dispatch(Event::SubmitExpense);
    assert_eq!(fixture.app.get_page(), "editor");
    assert!(
        fixture
            .app
            .get_error_text()
            .contains("Couldn't save locally")
    );

    fixture.wire();
    repair_store(&state_path, &backup);
    click(&button(&fixture.app, "Retry save"));
    assert_eq!(fixture.app.get_error_text(), "");
    assert_eq!(fixture.app.get_page(), "home");
    assert_eq!(fixture.app.get_home_scroll_offset(), 123.0);
    assert_eq!(fixture.core.borrow().view().screen, Screen::GroupDetail);
}

#[test]
fn shell_group_failure_retries_with_last_good_view() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("group-retry");
    let state_path = fixture.state_path();
    let backup = break_store(&state_path);
    fixture.dispatch(Event::SwitchGroup(fixture.first_group));
    assert!(!fixture.app.get_loading_ledger());
    assert_eq!(
        fixture.app.get_ledger_error_text(),
        "Couldn't open First. Try again."
    );
    assert_eq!(
        fixture.current_group(),
        fixture.second_group,
        "the last good group remains visible after failure"
    );

    fixture.wire();
    repair_store(&state_path, &backup);
    click(&button(&fixture.app, "Retry group load"));
    assert_eq!(fixture.app.get_ledger_error_text(), "");
    assert!(!fixture.app.get_loading_ledger());
    assert_eq!(fixture.current_group(), fixture.first_group);
}

#[test]
fn shell_startup_retry_and_back_paths() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("startup-back");
    let state_path = fixture.state_path();
    let backup = break_store(&state_path);
    fixture.dispatch(Event::RetryLoad);
    assert_eq!(
        fixture.app.get_load_error_text(),
        "Something went wrong. Try again."
    );
    fixture.wire();
    repair_store(&state_path, &backup);
    click(&button(&fixture.app, "Retry load"));
    assert_eq!(fixture.app.get_load_error_text(), "");

    fixture.app.set_page("editor".into());
    fixture.app.set_sheet("payer".into());
    assert!(testing::back(
        &fixture.app,
        &fixture.core,
        &fixture.storage,
        fixture.context.as_ref()
    ));
    assert_eq!(fixture.app.get_sheet(), "");
    assert!(testing::back(
        &fixture.app,
        &fixture.core,
        &fixture.storage,
        fixture.context.as_ref()
    ));
    assert_eq!(fixture.app.get_page(), "home");
    assert!(!testing::back(
        &fixture.app,
        &fixture.core,
        &fixture.storage,
        fixture.context.as_ref()
    ));
}

#[test]
fn shell_failed_sync_shows_persistent_banner_until_next_attempt() {
    use borrowchecker_storage::Storage as _;
    const SYNC_ERROR: &str = "Sign-in failed. Check your credentials and try again.";
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("sync-error");
    assert_eq!(fixture.app.get_sync_error_text(), "");

    // Start a sync attempt but don't pump the worker: the local JSON
    // backend's worker succeeds, but its outcome stays queued (the fixture
    // only pumps via sync()), so the failed report below is the one that
    // lands while the attempt is in flight.
    fixture.dispatch(Event::Sync);
    assert!(fixture.app.get_syncing(), "attempt is in flight");

    // The failed sync report arrives through the real dispatch path. The
    // fixture never synced before, so the attempt started above is id 1.
    let version = fixture
        .storage
        .borrow()
        .clone()
        .unwrap()
        .current_version()
        .unwrap_or(0);
    fixture.dispatch(Event::Synced {
        attempt_id: 1,
        integrated: 0,
        pushed: false,
        pending: vec![],
        version,
        model: None,
        conflicts: 0,
        error: Some(SYNC_ERROR.to_string()),
    });
    assert!(!fixture.app.get_syncing(), "the report cleared the flag");
    // The failure leaves a persistent banner, and the same message is not
    // duplicated as a transient toast overlay.
    assert_eq!(fixture.app.get_sync_error_text(), SYNC_ERROR);
    assert_ne!(
        fixture.app.get_toast(),
        SYNC_ERROR,
        "the sync failure must not be duplicated as a toast"
    );
    // Clear the transient toast (it carries the same accessible label) so the
    // only remaining element with this label is the persistent banner.
    fixture.app.set_toast("".into());
    assert!(
        ElementHandle::find_by_accessible_label(&fixture.app, SYNC_ERROR)
            .next()
            .is_some(),
        "the failed sync renders a persistent error banner"
    );

    // A new sync attempt clears session.sync_error, so the banner goes away.
    // The shell runs the local JSON sync on its worker here; it succeeds
    // and the pumped report carries no error, so the cleared state is what
    // gets rendered.
    fixture.sync();
    assert_eq!(fixture.app.get_sync_error_text(), "");
    assert!(
        ElementHandle::find_by_accessible_label(&fixture.app, SYNC_ERROR)
            .next()
            .is_none(),
        "the banner is gone once the next sync attempt starts"
    );
}

#[test]
fn shell_settle_up_proposes_and_records_plan() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("settle-plan");
    fixture.wire();
    // Ana paid 12.00 split equally between Ana and Bo: Bo owes Ana 6.00.
    fixture.open_editor();
    fixture.dispatch(Event::SubmitExpense);
    assert_eq!(fixture.app.get_page(), "home");

    // The equals icon proposes the plan (settlement.rs) and opens the sheet.
    click(&button(&fixture.app, "Settle up"));
    assert_eq!(fixture.app.get_sheet(), "settle");
    assert!(fixture.app.get_settlement_plan_requested());
    assert!(fixture.app.get_has_settlement_plan());
    assert!(fixture.app.get_settlement_plan_proven());
    assert_eq!(fixture.app.get_settlement_transfers().row_count(), 1);
    assert_label(&fixture.app, "Bo pays Ana 6.00 EUR");

    // Confirming records the transfer as a settlement and closes the sheet.
    click(&button(&fixture.app, "Record payments"));
    assert_eq!(fixture.app.get_sheet(), "");
    let vm = fixture.core.borrow().view();
    assert!(
        vm.group
            .as_ref()
            .is_some_and(|group| group.header.kind == HeaderKind::AllSettled),
        "balances are settled after recording the plan"
    );
    assert!(
        vm.settlement_plans.is_empty(),
        "the proposed plan is cleared once recorded"
    );
}

#[test]
fn shell_settle_up_dismiss_clears_plan() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("settle-dismiss");
    fixture.wire();
    fixture.open_editor();
    fixture.dispatch(Event::SubmitExpense);

    click(&button(&fixture.app, "Settle up"));
    assert_eq!(fixture.app.get_sheet(), "settle");
    assert!(fixture.app.get_has_settlement_plan());

    click(&button(&fixture.app, "Close"));
    assert_eq!(fixture.app.get_sheet(), "");
    assert!(
        fixture.core.borrow().view().settlement_plans.is_empty(),
        "dismissing the sheet clears the proposed plan"
    );
}

#[test]
fn shell_successful_save_keeps_scroll_offset() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("scroll-save");
    fixture.open_editor();
    fixture.app.set_home_scroll_offset(77.0);
    fixture.dispatch(Event::SubmitExpense);
    assert_eq!(fixture.app.get_page(), "home");
    assert_eq!(fixture.app.get_home_scroll_offset(), 77.0);
    assert_eq!(fixture.core.borrow().view().screen, Screen::GroupDetail);
}

#[test]
fn shell_review_maps_all_disputes_and_deleted_pick_flag() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("review-all");
    let first_id = Uuid::new_v4();
    let second_id = Uuid::new_v4();
    let first = manual_dispute_vm(first_id, Uuid::new_v4(), "Lunch");
    let second = manual_dispute_vm(second_id, Uuid::new_v4(), "Second expense");
    let mut vm = fixture.core.borrow().view();
    vm.disputes = vec![first.clone(), second];
    vm.dispute_review = Some(first);
    testing::push(&fixture.app, &vm, fixture.context.as_ref());
    assert_eq!(fixture.app.get_review_disputes().row_count(), 2);

    let mut deleted = manual_dispute_vm(Uuid::new_v4(), Uuid::new_v4(), "Deleted");
    deleted.picked = Some(deleted.choices[0].version_id);
    deleted.choices[0].amount_text = None;
    vm.disputes = vec![deleted];
    vm.dispute_review = None;
    testing::push(&fixture.app, &vm, fixture.context.as_ref());
    assert!(
        fixture
            .app
            .get_review_disputes()
            .row_data(0)
            .unwrap()
            .selected_is_deleted
    );
}

#[test]
fn idle_generic_error_has_no_retry_button() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("idle-error");
    let mut vm = fixture.core.borrow().view();
    vm.save_state = SaveState::Idle;
    vm.recovery_action = None;
    vm.recovery_message = None;
    vm.error = Some("Something went wrong. Try again.".into());

    testing::push(&fixture.app, &vm, fixture.context.as_ref());
    assert_eq!(
        fixture.app.get_error_text(),
        "Something went wrong. Try again."
    );
    assert!(!fixture.app.get_error_retry_visible());
    assert!(
        ElementHandle::find_by_accessible_label(&fixture.app, "Retry save")
            .next()
            .is_none()
    );
}

#[test]
fn idle_recovery_message_has_no_retry_banner() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("idle-recovery");
    let mut vm = fixture.core.borrow().view();
    vm.save_state = SaveState::Idle;
    vm.recovery_action = None;
    vm.error = None;
    vm.recovery_message = Some("Saved data changed. Review your changes and try again.".into());

    testing::push(&fixture.app, &vm, fixture.context.as_ref());
    assert_eq!(fixture.app.get_error_text(), "");
    assert!(!fixture.app.get_error_retry_visible());
    assert!(
        ElementHandle::find_by_accessible_label(&fixture.app, "Retry save")
            .next()
            .is_none()
    );
    assert_eq!(
        fixture.app.get_toast(),
        "Saved data changed. Review your changes and try again."
    );
}

#[test]
fn shell_mode_switch_preserves_selection_text_and_save_semantics() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("mode-switch");
    fixture.open_editor();
    fixture.wire();
    let ana = member_id(&fixture.core, "Ana");
    let bo = member_id(&fixture.core, "Bo");
    let ana_text = ana.to_string();
    let bo_text = bo.to_string();

    // Membership changes now reach core only through the split sheet's Done
    // (row 03 staging); this test drives core mode-switch semantics directly.
    fixture.dispatch(Event::ToggleDraftParticipant {
        id: bo,
        checked: false,
    });
    fixture.app.invoke_change_mode("custom".into());
    assert_eq!(share_input(&fixture.app, &ana_text), "1/1");
    assert_eq!(share_input(&fixture.app, &bo_text), "");

    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "6".into());
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "6".into());
    fixture.app.invoke_change_mode("equal".into());
    assert!(participant_checked(&fixture.app, &ana_text));
    assert!(participant_checked(&fixture.app, &bo_text));
    assert_eq!(share_input(&fixture.app, &ana_text), "6");
    assert_eq!(share_input(&fixture.app, &bo_text), "6");

    fixture.dispatch(Event::ToggleDraftParticipant {
        id: bo,
        checked: false,
    });
    fixture.app.invoke_change_mode("custom".into());
    assert_eq!(share_input(&fixture.app, &ana_text), "1/1");
    assert_eq!(share_input(&fixture.app, &bo_text), "");

    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "4".into());
    fixture.app.invoke_change_mode("equal".into());
    assert!(participant_checked(&fixture.app, &ana_text));
    assert!(!participant_checked(&fixture.app, &bo_text));
    fixture.app.invoke_change_mode("custom".into());
    assert_eq!(
        share_input(&fixture.app, &ana_text),
        "4",
        "matching custom/equal sets keep custom text instead of re-materializing 1/N"
    );

    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "".into());
    assert!(!fixture.app.get_save_enabled());
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "1".into());
    assert!(fixture.app.get_save_enabled());

    fixture.app.invoke_change_mode("equal".into());
    fixture.dispatch(Event::ToggleDraftParticipant {
        id: ana,
        checked: false,
    });
    assert!(!fixture.app.get_save_enabled());
}

#[test]
fn shell_split_screen_live_edits_done_keeps_back_restores() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("split-screen");
    fixture.open_editor();
    fixture.wire();
    let ana = member_id(&fixture.core, "Ana");
    let bo = member_id(&fixture.core, "Bo");
    let bo_text = bo.to_string();

    fn core_checked(core: &SharedCore, id: Uuid) -> bool {
        core.borrow()
            .view()
            .editor
            .equal_participants
            .iter()
            .find(|participant| participant.id == id)
            .map(|participant| participant.checked)
            .unwrap()
    }
    fn core_mode(core: &SharedCore) -> SplitMode {
        core.borrow().view().editor.split_mode
    }
    fn core_share(core: &SharedCore, id: Uuid) -> String {
        core.borrow()
            .view()
            .editor
            .custom_shares
            .iter()
            .find(|share| share.member_id == id)
            .map(|share| share.input.clone())
            .unwrap()
    }

    // The default draft splits between everyone, in Equal mode.
    assert!(core_checked(&fixture.core, ana));
    assert!(core_checked(&fixture.core, bo));
    assert_eq!(core_mode(&fixture.core), SplitMode::Equal);

    // Opening the screen through the chip snapshots the draft in core.
    click(&button(&fixture.app, "and split equally"));
    assert!(fixture.app.get_split_screen_open());

    // Edits apply LIVE: a checklist toggle moves core immediately.
    fixture
        .app
        .invoke_participant_toggled(bo_text.clone().into(), false);
    assert!(core_checked(&fixture.core, ana));
    assert!(!core_checked(&fixture.core, bo));
    assert!(fixture.app.get_save_enabled());

    // Mode switches and share inputs are live too.
    fixture.app.invoke_change_mode("custom".into());
    assert_eq!(core_mode(&fixture.core), SplitMode::Custom);
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "6".into());
    assert_eq!(core_share(&fixture.core, bo), "6");

    // Done keeps the live draft (clicked, so the full Slint wiring runs:
    // close + focus return + the core close event).
    click(&button(&fixture.app, "Done"));
    assert!(!fixture.app.get_split_screen_open());
    assert!(!core_checked(&fixture.core, bo));
    assert_eq!(core_mode(&fixture.core), SplitMode::Custom);
    assert_eq!(core_share(&fixture.core, bo), "6");

    // A new visit snapshots again; Back restores the entry state exactly.
    click(&button(&fixture.app, "and split custom"));
    assert!(fixture.app.get_split_screen_open());
    let entry_mode = core_mode(&fixture.core);
    let entry_bo_checked = core_checked(&fixture.core, bo);
    let entry_bo_share = core_share(&fixture.core, bo);
    fixture.app.invoke_change_mode("remainder".into());
    fixture
        .app
        .invoke_participant_toggled(bo_text.clone().into(), true);
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "3".into());
    assert_eq!(core_mode(&fixture.core), SplitMode::Remainder);
    click(&button(&fixture.app, "Back"));
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(core_mode(&fixture.core), entry_mode);
    assert_eq!(core_checked(&fixture.core, bo), entry_bo_checked);
    assert_eq!(core_share(&fixture.core, bo), entry_bo_share);
}

#[test]
fn shell_group_creation_maps_draft_and_navigates_only_after_ack() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("group-create");
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupNew));
    fixture.app.invoke_new_group_name_changed("Lisbon".into());
    fixture
        .app
        .invoke_new_group_creator_name_changed("Cy".into());
    assert_eq!(fixture.app.get_page(), "group-new");
    assert!(fixture.app.get_new_group_can_create());

    click(&button(&fixture.app, "Create group"));
    // The acknowledged creation navigates to the new group's detail.
    assert_eq!(fixture.core.borrow().view().screen, Screen::GroupDetail);
    assert_eq!(fixture.app.get_page(), "home");
    assert_eq!(
        fixture.core.borrow().view().group.unwrap().display_name,
        "Lisbon"
    );
    let members = &fixture.core.borrow().view().group.unwrap().participants;
    assert!(
        members
            .iter()
            .any(|member| member.display_name == "Cy" && member.is_selected),
        "the creator is the selected identity in the new group"
    );
}
#[test]
fn shell_remainder_mode_switch_blanks_rows_and_keeps_save_enabled() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("mode-switch");
    fixture.open_editor();
    fixture.wire();
    let ana = member_id(&fixture.core, "Ana");
    let bo = member_id(&fixture.core, "Bo");
    let ana_text = ana.to_string();
    let bo_text = bo.to_string();

    fixture.app.invoke_change_mode("remainder".into());
    assert_eq!(fixture.app.get_split_mode(), "remainder");
    assert!(!fixture.app.get_equal_split());
    // Equal → remainder blanks every row: all participants share the remainder.
    assert_eq!(share_input(&fixture.app, &ana_text), "");
    assert_eq!(share_input(&fixture.app, &bo_text), "");
    // All-blank remainder is valid: everyone participates.
    assert!(fixture.app.get_save_enabled());

    // An entered amount stays a fixed deduction; blanks keep the remainder.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "6".into());
    assert!(fixture.app.get_save_enabled());
    assert_eq!(share_input(&fixture.app, &ana_text), "6");
    assert_eq!(share_input(&fixture.app, &bo_text), "");

    // An explicit 0 excludes the member but keeps the draft saveable.
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "0".into());
    assert!(fixture.app.get_save_enabled());
    assert_eq!(share_input(&fixture.app, &bo_text), "0");
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "".into());

    // remainder → custom keeps the rows; remainder → equal picks every row.
    fixture.app.invoke_change_mode("custom".into());
    assert_eq!(share_input(&fixture.app, &ana_text), "6");
    assert_eq!(share_input(&fixture.app, &bo_text), "");
    fixture.app.invoke_change_mode("remainder".into());
    fixture.app.invoke_change_mode("equal".into());
    assert!(participant_checked(&fixture.app, &ana_text));
    assert!(participant_checked(&fixture.app, &bo_text));
}
