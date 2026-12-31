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
    AppWindow, DisputeItem, FormContext, HeaderLineItem, RecordedPaymentItem,
    SettlementPlanErrorItem, SharedCore, SharedStorage, SplitRowItem,
};
use fixture_support::{fixture, model};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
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

fn checkbox(app: &AppWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, label)
        .find(|element| element.accessible_role() == Some(AccessibleRole::Checkbox))
        .unwrap_or_else(|| panic!("missing checkbox {label:?}"))
}

fn switch(app: &AppWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, label)
        .find(|element| element.accessible_role() == Some(AccessibleRole::Switch))
        .unwrap_or_else(|| panic!("missing switch {label:?}"))
}

/// Find a split-screen row checkbox by member name: the accessible label
/// starts with the name and continues with the computed share and state
/// ("Ana, 6.00 EUR", "Bo, excluded", ...), so match by role + prefix.
fn split_row_checkbox(app: &AppWindow, name: &str) -> ElementHandle {
    let prefix = name.to_string();
    ElementQuery::from_root(app)
        .match_accessible_role(AccessibleRole::Checkbox)
        .match_predicate(move |element| {
            element
                .accessible_label()
                .is_some_and(|label| label.starts_with(prefix.as_str()))
        })
        .find_first()
        .unwrap_or_else(|| panic!("missing split row checkbox for {name:?}"))
}

/// Read one row of the split screen's rows model by member id.
fn split_row(app: &AppWindow, member_id: &str) -> SplitRowItem {
    app.get_split_rows()
        .iter()
        .find(|row| row.entity_id == member_id)
        .unwrap_or_else(|| panic!("missing split row {member_id:?}"))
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
/// like `set_editor_view` + `on_change_mode` do against a real core. Both
/// advanced choices read "custom" on the form chip (core split_mode_label);
/// the split-mode property keeps the exact choice for the screen's segments.
fn wire_mode_roundtrip(app: &AppWindow) {
    let weak = app.as_weak();
    app.on_change_mode(move |mode| {
        if let Some(app) = weak.upgrade() {
            let name = if mode.as_str() == "equal" {
                "equally"
            } else {
                "custom"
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
    // The Balances tab is organized in sections.
    assert_label(&app, "Member balances");
    assert_label(&app, "Who owes whom");
    // One entry per person, listing every non-zero currency...
    assert_label(&app, "Ana");
    assert_label(&app, "+47.60 EUR");
    assert_label(&app, "+20.00 USD");
    assert_label(&app, "Bo");
    assert_label(&app, "-47.60 EUR");
    assert_label(&app, "-20.00 USD");
    // ...plus the estimated home-currency total line per person...
    assert_label(&app, "66.00 EUR");
    assert_label(&app, "-66.00 EUR");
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
    // Row 05: one complete accessible label on the row button; the inner
    // texts carry no separate labels (no duplicate announcements).
    assert_label(
        &app,
        "Edit Lunch. December 25, 2026. Ana paid 12.00 EUR. Split equally. You lent 6.00 EUR.",
    );

    click(&button(&app, "Balances"));
    assert_eq!(app.get_tab(), 1);
    assert_label(&app, "-6.00 EUR");
    assert_label(&app, "Member balances");
    assert_label(&app, "Who owes whom");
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
    // Equal mode renders the member pills inline; they toggle membership.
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

    // The split chip opens the full split screen (not a sheet) with the
    // reviewed two-segment selector — there is no "Remainder" tab anymore.
    wire_mode_roundtrip(&app);
    click(&button(&app, "and split equally"));
    assert_eq!(app.get_sheet(), "");
    assert!(app.get_split_screen_open());
    assert_eq!(app.get_last_event(), "open_split_screen");
    assert_label(&app, "Split");
    assert_label(&app, "Equally");
    assert_label(&app, "Custom");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Remainder")
            .next()
            .is_none(),
        "the old Remainder tab is gone"
    );
    // Context row, equal hint, pinned footer and row checkboxes are
    // fixture-driven properties of the reviewed screen.
    assert_label(&app, "12.00 EUR");
    assert_label(&app, "Select who shares this expense.");
    assert_label(&app, "6.00 EUR each");
    assert_label(&app, "2 people included");
    assert_eq!(
        checkbox(&app, "Ana, 6.00 EUR").accessible_checked(),
        Some(true)
    );
    assert_eq!(
        checkbox(&app, "Bo, 6.00 EUR").accessible_checked(),
        Some(true)
    );
    // Equal mode: no leftover switch and no share inputs on the rows.
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Split leftover equally")
            .next()
            .is_none()
    );
    assert!(app.get_split_rows().iter().all(|row| !row.input_visible));

    // The Custom tab picks the last advanced choice (fixture default:
    // remainder); the roundtrip moves the form chip to the advanced label.
    click(&button(&app, "Custom"));
    assert_eq!(app.get_last_event(), "set_draft_split_mode");
    assert_eq!(app.get_split_mode(), "remainder");
    assert!(!app.get_equal_split());
    assert_eq!(app.get_split_mode_button_label(), "and split custom");
    assert!(app.get_split_screen_open());

    // Done closes the screen and returns focus to the chip that opened it.
    let dones = counter();
    app.on_split_screen_done(bump(&dones));
    click(&button(&app, "Done"));
    assert_eq!(dones.get(), 1);
    assert!(!app.get_split_screen_open());
    assert_eq!(app.get_last_event(), "split_screen_done");
    assert_eq!(app.get_focus_target(), "mode");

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

    // Advanced-mode form rendering (fixture-driven): one summary card opens
    // the split screen; no pills and no inline share editors anymore.
    let advanced = fixture("editor_split_advanced.json");
    assert_eq!(advanced.get_split_mode(), "remainder");
    assert_label(&advanced, "and split custom");
    assert_label(&advanced, "2 people · Fully assigned");
    assert_label(&advanced, "Ana 6.00 · Bo 6.00 EUR");
    assert!(
        ElementHandle::find_by_accessible_label(&advanced, "Ana")
            .all(|element| element.accessible_role() != Some(AccessibleRole::Button)),
        "advanced modes render no member pills (the payer chip's inner text is not a pill)"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&advanced, "Ana share")
            .next()
            .is_none(),
        "inline share editors moved to the split screen"
    );
    // The summary card opens the split screen and focus returns to it.
    click(&button(
        &advanced,
        "2 people · Fully assigned. Ana 6.00 · Bo 6.00 EUR. Open the split screen",
    ));
    assert!(advanced.get_split_screen_open());
    assert_eq!(advanced.get_split_screen_opener(), "split-summary");
    assert_eq!(advanced.get_last_event(), "open_split_screen");
    // The advanced screen: leftover switch ON, remainder hint, Amount/Auto
    // inputs and the pinned two-line footer.
    assert_eq!(
        switch(&advanced, "Split leftover equally").accessible_checked(),
        Some(true)
    );
    assert_label(
        &advanced,
        "Leave a field empty for Auto or enter a fixed amount.",
    );
    assert_label(&advanced, "6.00 EUR left after fixed shares");
    assert_label(&advanced, "Bo · 6.00 EUR");
    assert_eq!(
        checkbox(&advanced, "Ana, 6.00 EUR").accessible_checked(),
        Some(true)
    );
    assert_eq!(
        checkbox(&advanced, "Bo, 6.00 EUR, automatic share").accessible_checked(),
        Some(true)
    );
    let ana_row = split_row(&advanced, "20000000-0000-0000-0000-000000000001");
    assert_eq!(ana_row.input, "6");
    assert_eq!(ana_row.field_label, "Amount");
    assert_eq!(ana_row.placeholder, "Auto");
    assert!(ana_row.input_visible);
    let bo_row = split_row(&advanced, "20000000-0000-0000-0000-000000000002");
    assert_eq!(bo_row.input, "");
    assert!(bo_row.input_visible);
    click(&button(&advanced, "Done"));
    assert!(!advanced.get_split_screen_open());
    assert_eq!(advanced.get_focus_target(), "split-summary");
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

    // The chip opens the split screen: two segments (no "Remainder" tab),
    // the equal hint, the empty-selection footer and the "Set amount"
    // context total — all fixture-driven labels of the reviewed screen.
    wire_mode_roundtrip(&app);
    click(&button(&app, "and split equally"));
    assert!(app.get_split_screen_open());
    assert_eq!(app.get_sheet(), "");
    assert_label(&app, "Equally");
    assert_label(&app, "Custom");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Remainder")
            .next()
            .is_none()
    );
    assert_label(&app, "Set amount");
    assert_label(&app, "Select who shares this expense.");
    assert_label(&app, "Select at least one person.");
    // Every row is excluded and Equal mode shows no share inputs.
    assert_eq!(
        checkbox(&app, "Ana, excluded").accessible_checked(),
        Some(false)
    );
    assert_eq!(
        checkbox(&app, "Bo, excluded").accessible_checked(),
        Some(false)
    );
    assert!(app.get_split_rows().iter().all(|row| !row.input_visible));
    click(&button(&app, "Done"));
    assert!(!app.get_split_screen_open());

    // Picking the Custom tab moves the form to the advanced rendering: one
    // summary card instead of the pills and the preview line.
    click(&button(&app, "and split equally"));
    click(&button(&app, "Custom"));
    assert_eq!(app.get_split_mode(), "remainder");
    click(&button(&app, "Done"));
    assert!(!app.get_split_screen_open());
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Ana")
            .all(|element| element.accessible_role() != Some(AccessibleRole::Button)),
        "advanced modes render no member pills (the payer chip's inner text is not a pill)"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&app, "— each")
            .next()
            .is_none(),
        "the equal preview line stays hidden"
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
    let fixture = ShellFixture::new("split-checklist");
    fixture.open_editor();
    fixture.wire();
    fixture
        .app
        .window()
        .set_size(slint::LogicalSize::new(800.0, 1400.0));
    let ana = member_id(&fixture.core, "Ana");
    let bo = member_id(&fixture.core, "Bo");
    let ana_text = ana.to_string();
    let bo_text = bo.to_string();

    // The mode chip opens the split screen with the two reviewed segments.
    click(&button(&fixture.app, "and split equally"));
    assert!(fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_sheet(), "");
    assert_eq!(fixture.app.get_last_event(), "open_split_screen");
    assert_label(&fixture.app, "Split");
    assert_label(&fixture.app, "Equally");
    assert_label(&fixture.app, "Custom");
    assert!(
        ElementHandle::find_by_accessible_label(&fixture.app, "Remainder")
            .next()
            .is_none(),
        "the old Remainder tab is gone"
    );

    // The Custom tab opens the last advanced choice — remainder (switch ON)
    // by default — materializing Auto rows from the Equal selection.
    click(&button(&fixture.app, "Custom"));
    assert_eq!(fixture.app.get_last_event(), "set_draft_split_mode");
    assert_eq!(fixture.app.get_split_mode(), "remainder");
    assert!(fixture.app.get_split_switch_visible());
    assert!(fixture.app.get_split_switch_on());
    assert_eq!(split_row(&fixture.app, &ana_text).input, "");
    assert_eq!(split_row(&fixture.app, &bo_text).input, "");
    assert_label(
        &fixture.app,
        "Leave a field empty for Auto or enter a fixed amount.",
    );

    // Checklist rows toggle live through the wiring: a real click on the row
    // checkbox reaches core immediately and applies to the active choice.
    assert_eq!(
        split_row_checkbox(&fixture.app, "Bo").accessible_checked(),
        Some(true)
    );
    click(&split_row_checkbox(&fixture.app, "Bo"));
    assert_eq!(fixture.app.get_last_event(), "toggle_split_participant");
    assert_eq!(
        split_row_checkbox(&fixture.app, "Bo").accessible_checked(),
        Some(false)
    );
    {
        let core = fixture.core.borrow();
        let vm = core.view();
        let row = vm
            .editor
            .split_rows
            .iter()
            .find(|row| row.member_id == bo)
            .unwrap();
        assert!(!row.included, "the toggle reached core live");
        assert_eq!(row.computed_text, "Excluded");
        assert_eq!(vm.editor.split_mode, SplitMode::Remainder);
        // The Equal choice keeps its own memory: Bo is still included there.
        assert!(
            vm.editor
                .equal_participants
                .iter()
                .find(|participant| participant.id == bo)
                .unwrap()
                .checked
        );
    }
    // Rechecking restores the row (re-found: renders can rebuild rows).
    click(&split_row_checkbox(&fixture.app, "Bo"));
    assert_eq!(
        split_row_checkbox(&fixture.app, "Bo").accessible_checked(),
        Some(true)
    );

    // Done closes the screen, fires the done callback and returns focus to
    // the chip that opened it.
    let dones = counter();
    fixture.app.on_split_screen_done(bump(&dones));
    click(&button(&fixture.app, "Done"));
    assert_eq!(dones.get(), 1);
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_last_event(), "split_screen_done");
    assert_eq!(fixture.app.get_focus_target(), "mode");

    // The on-screen Back fires the cancel callback and returns focus to the
    // opener (core restores the visit snapshot through the wiring).
    click(&button(&fixture.app, "and split custom"));
    assert!(fixture.app.get_split_screen_open());
    let cancels = counter();
    fixture.app.on_split_screen_cancelled(bump(&cancels));
    click(&button(&fixture.app, "Back"));
    assert_eq!(cancels.get(), 1);
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_last_event(), "split_screen_cancelled");
    assert_eq!(fixture.app.get_focus_target(), "mode");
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
fn home_header_shows_three_currencies_without_a_toggle() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home_fx.json");
    assert_label(&app, "You are owed 47.60 EUR");
    assert_label(&app, "You are owed 20.00 USD");
    assert_label(&app, "You owe 5.00 JPY");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Balance header")
            .next()
            .unwrap()
            .query_descendants()
            .match_accessible_role(AccessibleRole::Button)
            .find_first()
            .is_none()
    );
}

#[test]
fn home_header_counts_hidden_currencies_and_toggles_them_together() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home_fx.json");
    let mut lines: Vec<_> = app.get_balance_lines().iter().collect();
    lines.push(HeaderLineItem {
        text: "You owe 10.00 CHF".into(),
        direction: -1,
    });
    app.set_balance_lines(model(lines));
    let assert_collapsed = || {
        assert_label(&app, "You are owed 47.60 EUR");
        assert_label(&app, "You are owed 20.00 USD");
        for label in ["You owe 5.00 JPY", "You owe 10.00 CHF"] {
            assert!(
                ElementHandle::find_by_accessible_label(&app, label)
                    .next()
                    .is_none()
            );
        }
    };
    let header = ElementHandle::find_by_accessible_label(&app, "Balance header")
        .next()
        .unwrap();
    assert_collapsed();
    let collapsed_height = header.size().height;
    click(&button(&app, "Show 2 more currencies"));
    assert!(header.size().height > collapsed_height);
    assert_label(&app, "You owe 5.00 JPY");
    assert_label(&app, "You owe 10.00 CHF");
    click(&button(&app, "Show fewer currencies"));
    assert_collapsed();
    assert_eq!(header.size().height, collapsed_height);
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
fn balances_tab_selection_fires_tab_selected_and_settle_up_action_is_gone() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    let tabs = Rc::new(RefCell::new(Vec::new()));
    let tabs_clone = tabs.clone();
    app.on_tab_selected(move |index| tabs_clone.borrow_mut().push(index));
    click(&button(&app, "Balances"));
    assert_eq!(app.get_tab(), 1);
    assert_eq!(
        &*tabs.borrow(),
        &[1],
        "selecting the tab fires tab-selected"
    );
    // The Σ "Settle up" app-bar action is removed: the Balances tab itself
    // proposes the plan (covered by the shell tests).
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Settle up")
            .next()
            .is_none(),
        "the settle-up action must not exist anymore"
    );
}

#[test]
fn balances_tab_shows_member_balances_and_who_owes_whom_sections() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("balances_settlement.json");
    // Tall window: the a11y tree only exposes rows inside the viewport.
    app.window()
        .set_size(slint::LogicalSize::new(420.0, 1600.0));
    assert_eq!(app.get_tab(), 1);
    // Section headings.
    assert_label(&app, "Member balances");
    assert_label(&app, "Who owes whom");
    // Member balances rows (flat list, per-person currency amounts).
    assert_label(&app, "You (Ana)");
    assert_label(&app, "+20.00 EUR");
    assert_label(&app, "-5.00 USD");
    assert_label(&app, "Bo");
    assert_label(&app, "-20.00 EUR");
    assert_label(&app, "-7.00 USD");
    assert_label(&app, "Cleo");
    assert_label(&app, "+12.00 USD");
    // Open transfer rows carry core's accessible labels.
    assert_label(&app, "Record payment: Bo owes you 20.00 EUR");
    assert_label(&app, "Record payment: You owe Cleo 5.00 USD");
    assert_label(&app, "Record payment: Bo owes Cleo 7.00 USD");
    // The Recorded section is hidden entirely while the list is empty.
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Recorded")
            .next()
            .is_none(),
        "the Recorded section must be hidden when empty"
    );
}

#[test]
fn transfer_row_tap_opens_record_payment_sheet_with_stable_ids() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("balances_settlement.json");
    let opened = Rc::new(RefCell::new(Vec::new()));
    let opened_clone = opened.clone();
    app.on_transfer_clicked(move |from_id, to_id, amount_cents, currency| {
        opened_clone.borrow_mut().push((
            from_id.to_string(),
            to_id.to_string(),
            amount_cents.to_string(),
            currency.to_string(),
        ));
    });
    click(&button(&app, "Record payment: You owe Cleo 5.00 USD"));
    assert_eq!(app.get_last_event(), "open_record_payment");
    assert_eq!(app.get_sheet(), "record-payment");
    assert_eq!(app.get_sheet_opener(), "transfer-1");
    // The callback carries the stable ids and raw cents (as a string: core
    // amounts are i64 and exceed Slint's i32 int), never names or positions.
    assert_eq!(
        &*opened.borrow(),
        &[(
            "20000000-0000-0000-0000-000000000001".to_string(),
            "20000000-0000-0000-0000-000000000003".to_string(),
            "500".to_string(),
            "USD".to_string()
        )]
    );
}

#[test]
fn fixture_transfers_accept_numeric_amount_cents() {
    i_slint_backend_testing::init_no_event_loop();
    // record_payment_sheet.json deliberately keeps numeric amount_cents (while
    // balances_settlement.json uses the canonical string form): the fixture
    // mapper must accept either and format a number without decimals.
    let app = fixture("record_payment_sheet.json");
    let transfers = app.get_settlement_transfers();
    assert_eq!(transfers.row_count(), 3);
    assert_eq!(transfers.row_data(0).unwrap().amount_cents, "2000");
    assert_eq!(transfers.row_data(1).unwrap().amount_cents, "500");
    assert_eq!(transfers.row_data(2).unwrap().amount_cents, "700");
}

#[test]
fn balances_tab_shows_all_settled_state_when_no_transfers() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("balances_settlement.json");
    app.set_settlement_transfers(ModelRc::new(VecModel::from(vec![])));
    app.set_has_settlement_plan(false);
    app.set_settlement_plan_requested(true);
    assert_label(&app, "All settled");
    assert_label(&app, "Nobody in Lisbon owes anything.");
    // Member balances above stay visible.
    assert_label(&app, "Member balances");
    assert_label(&app, "You (Ana)");

    // While a proposal is not yet requested (dispatch in flight), no empty
    // state and no spinner copy shows.
    app.set_settlement_plan_requested(false);
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Nobody in Lisbon owes anything.")
            .next()
            .is_none(),
        "no all-settled copy before a proposal was requested"
    );
}

#[test]
fn balances_tab_shows_plan_errors_alongside_valid_rows() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("balances_settlement.json");
    app.window()
        .set_size(slint::LogicalSize::new(420.0, 1600.0));
    app.set_settlement_plan_errors(model(vec![SettlementPlanErrorItem {
        currency: "GBP".into(),
        message: "GBP: too many nonzero balances to solve.".into(),
    }]));
    // A solver error never hides the valid currencies' rows.
    assert_label(&app, "GBP: too many nonzero balances to solve.");
    assert_label(&app, "Record payment: Bo owes you 20.00 EUR");
}

#[test]
fn dispute_hides_all_balances_tab_content() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("balances_settlement.json");
    app.set_disputed(true);
    assert_label(&app, "Balances are hidden while a conflict is open");
    assert_label(&app, "Review conflict");
    for hidden in [
        "Member balances",
        "Who owes whom",
        "You (Ana)",
        "Record payment: Bo owes you 20.00 EUR",
    ] {
        assert!(
            ElementHandle::find_by_accessible_label(&app, hidden)
                .next()
                .is_none(),
            "dispute must hide {hidden:?}"
        );
    }
}

#[test]
fn recorded_section_renders_newest_first() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("balances_settlement.json");
    app.window()
        .set_size(slint::LogicalSize::new(420.0, 1600.0));
    app.set_recorded_payments(model(vec![
        RecordedPaymentItem {
            payer_name: "Ana".into(),
            receiver_name: "Cleo".into(),
            amount_text: "5.00".into(),
            currency: "USD".into(),
            accessible_label: "Ana paid Cleo 5.00 USD".into(),
        },
        RecordedPaymentItem {
            payer_name: "Bo".into(),
            receiver_name: "Ana".into(),
            amount_text: "20.00".into(),
            currency: "EUR".into(),
            accessible_label: "Bo paid Ana 20.00 EUR".into(),
        },
    ]));
    assert_label(&app, "Recorded");
    assert_label(&app, "Ana paid Cleo 5.00 USD");
    assert_label(&app, "Bo paid Ana 20.00 EUR");
    // Newest first: document order in the accessibility tree.
    let labels: Vec<String> = ElementQuery::from_root(&app)
        .find_all()
        .into_iter()
        .filter_map(|element| element.accessible_label().map(|label| label.to_string()))
        .collect();
    let newest = labels
        .iter()
        .position(|label| label == "Ana paid Cleo 5.00 USD")
        .unwrap();
    let older = labels
        .iter()
        .position(|label| label == "Bo paid Ana 20.00 EUR")
        .unwrap();
    assert!(newest < older, "newest first: {labels:?}");
}

#[test]
fn record_payment_sheet_shows_draft_and_fires_confirm_and_dismiss() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("record_payment_sheet.json");
    assert_eq!(app.get_sheet(), "record-payment");
    // Fixed parties with the direction copy.
    assert_label(&app, "Ana");
    assert_label(&app, "Cleo");
    assert_label(&app, "You owe Cleo");
    // Amount input prefilled, open-amount context, live remaining.
    assert_eq!(app.get_settle_amount_text(), "2.00");
    assert_label(&app, "of 5.00 USD open");
    assert_label(&app, "3.00 USD remaining");
    assert_label(&app, "This updates the group balance. No money is sent.");

    // Confirm dispatches through the callback.
    let confirms = counter();
    app.on_record_payment_confirm(bump(&confirms));
    click(&button(&app, "Record payment"));
    assert_eq!(confirms.get(), 1);
    assert_eq!(app.get_last_event(), "record_payment");

    // An error blocks the confirm button.
    app.set_settle_error("The amount exceeds the open balance of 5.00 USD.".into());
    assert_eq!(
        button(&app, "Record payment").accessible_enabled(),
        Some(false),
        "confirm is disabled while the draft has an error"
    );
    assert_label(&app, "The amount exceeds the open balance of 5.00 USD.");
    app.set_settle_error("".into());

    // Close dismisses without saving.
    let dismissals = counter();
    app.on_dismiss_sheet(bump(&dismissals));
    click(&button(&app, "Close"));
    assert_eq!(dismissals.get(), 1);
    assert_eq!(app.get_last_event(), "dismiss_sheet");
    assert_eq!(app.get_sheet(), "", "close dismisses the sheet");
}

#[test]
fn record_payment_sheet_back_button_dismisses() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("record_payment_sheet.json");
    let dismissals = counter();
    app.on_dismiss_sheet(bump(&dismissals));
    click(&button(&app, "Back"));
    assert_eq!(dismissals.get(), 1);
    assert_eq!(app.get_sheet(), "");
}

#[test]
fn record_payment_sheet_body_spans_full_width() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("record_payment_sheet.json");
    app.window().set_size(slint::LogicalSize::new(420.0, 790.0));
    // The header row is known to span the full sheet content width; the body
    // must match it. Regression: nesting the fixed-width party avatars inside
    // VerticalLayout columns gave those columns a finite max-width that
    // clamped the whole body to content width (~124px instead of full width).
    let back = button(&app, "Back");
    let close = button(&app, "Close");
    let content_x = back.absolute_position().x;
    let content_width = close.absolute_position().x + close.size().width - content_x;
    assert!(
        content_width > 300.0,
        "header should span the sheet: {content_width}"
    );

    let confirm = button(&app, "Record payment");
    assert_eq!(
        confirm.absolute_position().x,
        content_x,
        "confirm left edge must align with the header content"
    );
    assert!(
        (confirm.size().width - content_width).abs() < 1.0,
        "confirm button must span the full sheet body: width {}, header content width {}",
        confirm.size().width,
        content_width
    );

    // The disclaimer text fills the body width too (it was clamped as well).
    let disclaimer = ElementHandle::find_by_accessible_label(
        &app,
        "This updates the group balance. No money is sent.",
    )
    .next()
    .expect("disclaimer present");
    assert!(
        (disclaimer.size().width - content_width).abs() < 1.0,
        "disclaimer must span the full sheet body: width {}",
        disclaimer.size().width
    );

    // The amount field spans the body width as well (its editor was ~31px
    // when the body was clamped, ~292px when full width).
    let amount = ElementHandle::find_by_accessible_label(&app, "Amount paid")
        .find(|el| el.accessible_role() == Some(AccessibleRole::TextInput))
        .expect("amount input present");
    assert!(
        amount.size().width > content_width / 2.0,
        "amount input must be wide, not content-packed: width {} vs content width {}",
        amount.size().width,
        content_width
    );
}

#[test]
fn balance_row_amounts_switch_orientation_at_the_width_threshold() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("balances_settlement.json");
    app.window()
        .set_size(slint::LogicalSize::new(420.0, 1600.0));
    let position = |label: &str| {
        ElementHandle::find_by_accessible_label(&app, label)
            .next()
            .unwrap_or_else(|| panic!("missing {label:?}"))
            .absolute_position()
    };
    // 420 logical px window → ~388px rows (≥ 360px threshold): the two
    // currency amounts sit side by side on one line.
    let first = position("+20.00 EUR");
    let second = position("-5.00 USD");
    assert!(
        (first.y - second.y).abs() < 1.0 && (first.x - second.x).abs() > 1.0,
        "amounts side by side at 420px: {first:?} {second:?}"
    );
    // 320 logical px window → ~288px rows (< threshold): amounts stack.
    app.window()
        .set_size(slint::LogicalSize::new(320.0, 1600.0));
    let first = position("+20.00 EUR");
    let second = position("-5.00 USD");
    assert!(
        second.y > first.y + 1.0,
        "amounts stacked at 320px: {first:?} {second:?}"
    );
    // 640 logical px window → 600px rows (capped): side by side again.
    app.window()
        .set_size(slint::LogicalSize::new(640.0, 1600.0));
    let first = position("+20.00 EUR");
    let second = position("-5.00 USD");
    assert!(
        (first.y - second.y).abs() < 1.0 && (first.x - second.x).abs() > 1.0,
        "amounts side by side at 640px: {first:?} {second:?}"
    );
}

#[test]
fn keyboard_return_and_space_activate_a_focused_transfer_row() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("balances_settlement.json");
    app.window()
        .set_size(slint::LogicalSize::new(420.0, 1600.0));
    for key in ["\n", " "] {
        app.set_sheet("".into());
        // Focus the first transfer row through the focus-target mechanism.
        app.set_focus_target("transfer-0".into());
        app.set_focus_generation(app.get_focus_generation() + 1);
        app.window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: key.into() });
        app.window()
            .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: key.into() });
        assert_eq!(
            app.get_sheet(),
            "record-payment",
            "key {key:?} activates the focused row"
        );
        assert_eq!(app.get_sheet_opener(), "transfer-0");
    }
}

#[test]
fn back_dismisses_the_record_payment_sheet_and_restores_opener_focus() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("balances_settlement.json");
    app.window()
        .set_size(slint::LogicalSize::new(420.0, 1600.0));
    click(&button(&app, "Record payment: Bo owes you 20.00 EUR"));
    assert_eq!(app.get_sheet(), "record-payment");
    assert_eq!(app.get_sheet_opener(), "transfer-0");
    // Back/Escape routes through back-pressed → dismiss-sheet + close-sheet.
    assert!(app.invoke_back_pressed());
    assert_eq!(app.get_sheet(), "");
    assert_eq!(
        app.get_focus_target(),
        "transfer-0",
        "focus returns to the opener row"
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
fn shell_balances_tab_proposes_and_records_payment_end_to_end() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("record-payment");
    // Assert the final accessibility tree without an event loop to advance animations.
    fixture.app.set_reduced_motion(true);
    fixture.wire();
    // Ana paid 12.00 split equally between Ana and Bo: Bo owes Ana 6.00.
    fixture.open_editor();
    fixture.dispatch(Event::SubmitExpense);
    assert_eq!(fixture.app.get_page(), "home");

    // Selecting the Balances tab proposes the plan (no Σ action anymore).
    click(&button(&fixture.app, "Balances"));
    assert_eq!(fixture.app.get_tab(), 1);
    assert!(fixture.app.get_settlement_plan_requested());
    assert!(fixture.app.get_has_settlement_plan());
    assert_eq!(fixture.app.get_settlement_transfers().row_count(), 1);
    assert_label(&fixture.app, "Record payment: Bo owes you 6.00 EUR");

    // Tapping the row opens the record-payment sheet, prefilled with the
    // full open amount and the fixed parties.
    click(&button(
        &fixture.app,
        "Record payment: Bo owes you 6.00 EUR",
    ));
    assert_eq!(fixture.app.get_sheet(), "record-payment");
    assert_eq!(fixture.app.get_settle_payer_name(), "Bo");
    assert_eq!(fixture.app.get_settle_receiver_name(), "Ana");
    assert_eq!(fixture.app.get_settle_direction_text(), "Bo owes you");
    assert_eq!(fixture.app.get_settle_amount_text(), "6.00");
    assert_eq!(fixture.app.get_settle_currency(), "EUR");
    assert_eq!(fixture.app.get_settle_open_amount_text(), "6.00 EUR");
    assert_eq!(
        fixture.app.get_settle_remaining_text(),
        "0.00 EUR remaining"
    );

    // Confirming records the payment; the ack clears the draft and the plans
    // and closes the sheet.
    click(&button(&fixture.app, "Record payment"));
    assert_eq!(fixture.app.get_sheet(), "");
    {
        let vm = fixture.core.borrow().view();
        assert!(
            vm.group
                .as_ref()
                .is_some_and(|group| group.header.kind == HeaderKind::AllSettled),
            "balances are settled after recording the payment"
        );
        assert!(vm.settle.payer_name.is_empty(), "the ack cleared the draft");
        assert!(
            vm.settlement_plans.is_empty(),
            "the recorded payment cleared the proposed plan"
        );
    }
    // The tab re-proposed after the ack: everything is settled now.
    assert!(fixture.app.get_settlement_plan_requested());
    assert!(!fixture.app.get_has_settlement_plan());
    let group_title = fixture.app.get_group_title().to_string();
    assert_label(
        &fixture.app,
        &format!("Nobody in {group_title} owes anything."),
    );
    // The recorded payment renders in the Recorded section (and stays in
    // the activity feed).
    assert_label(&fixture.app, "Bo paid Ana 6.00 EUR");
    // The opener row is gone (the plan was cleared and re-proposed empty):
    // focus fell back to the "Who owes whom" heading.
    assert_eq!(fixture.app.get_focus_target(), "who-owes-whom");
}

#[test]
fn shell_record_payment_amount_validation_and_dismiss() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("record-validation");
    fixture.wire();
    fixture.open_editor();
    fixture.dispatch(Event::SubmitExpense);
    click(&button(&fixture.app, "Balances"));
    click(&button(
        &fixture.app,
        "Record payment: Bo owes you 6.00 EUR",
    ));
    assert_eq!(fixture.app.get_sheet(), "record-payment");

    // Live validation through the real core, driven through the sheet's own
    // callback path (the same path the amount field's edits take).
    for (input, expect_error) in [
        ("0", true),
        ("7", true),
        ("0.001", true),
        ("abc", true),
        ("2,50", false),
    ] {
        fixture.app.invoke_settle_amount_changed(input.into());
        let error = fixture.app.get_settle_error().to_string();
        assert_eq!(
            !error.is_empty(),
            expect_error,
            "input {input:?} error state: {error:?}"
        );
        assert_eq!(fixture.app.get_sheet(), "record-payment");
    }
    // The raw input is preserved while typing (the editor's approach); core
    // normalized the comma for its own math, and remaining recomputes live.
    assert_eq!(fixture.app.get_settle_amount_text(), "2,50");
    assert_eq!(
        fixture.app.get_settle_remaining_text(),
        "3.50 EUR remaining"
    );

    // Dismissing discards the draft but keeps the proposed plans for the tab.
    click(&button(&fixture.app, "Close"));
    assert_eq!(fixture.app.get_sheet(), "");
    {
        let vm = fixture.core.borrow().view();
        assert!(vm.settle.payer_name.is_empty(), "dismiss cleared the draft");
        assert!(
            !vm.settlement_plans.is_empty(),
            "dismiss keeps the proposed plans"
        );
    }
    assert!(fixture.app.get_has_settlement_plan());
}

#[test]
fn shell_record_payment_confirm_blocks_duplicate_submits_while_saving() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("record-duplicate");
    fixture.wire();
    fixture.open_editor();
    fixture.dispatch(Event::SubmitExpense);
    click(&button(&fixture.app, "Balances"));
    click(&button(
        &fixture.app,
        "Record payment: Bo owes you 6.00 EUR",
    ));
    // While a save is in flight the confirm button is disabled (the shell
    // sets save-pending/write-locked from the core's save state).
    fixture.app.set_save_pending(true);
    fixture.app.set_write_locked(true);
    assert_eq!(
        button(&fixture.app, "Record payment").accessible_enabled(),
        Some(false),
        "duplicate submits are blocked while save-pending"
    );
    fixture.app.set_save_pending(false);
    fixture.app.set_write_locked(false);
    assert_eq!(
        button(&fixture.app, "Record payment").accessible_enabled(),
        Some(true)
    );
}

#[test]
fn shell_hardware_back_dismisses_the_record_payment_draft() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("record-hw-back");
    fixture.wire();
    fixture.open_editor();
    fixture.dispatch(Event::SubmitExpense);
    click(&button(&fixture.app, "Balances"));
    click(&button(
        &fixture.app,
        "Record payment: Bo owes you 6.00 EUR",
    ));
    assert_eq!(fixture.app.get_sheet(), "record-payment");
    // Platform Back routes through back_action: close + DismissSettle.
    assert!(testing::back(
        &fixture.app,
        &fixture.core,
        &fixture.storage,
        fixture.context.as_ref()
    ));
    assert_eq!(fixture.app.get_sheet(), "");
    {
        let vm = fixture.core.borrow().view();
        assert!(
            vm.settle.payer_name.is_empty(),
            "hardware back cleared the draft"
        );
        assert!(
            !vm.settlement_plans.is_empty(),
            "hardware back keeps the proposed plans"
        );
    }
}

#[test]
fn shell_open_settle_rejection_closes_the_empty_sheet() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("record-rejection");
    fixture.wire();
    fixture.open_editor();
    fixture.dispatch(Event::SubmitExpense);
    click(&button(&fixture.app, "Balances"));
    assert_label(&fixture.app, "Record payment: Bo owes you 6.00 EUR");
    let group_id = fixture.current_group();
    let from = member_id(&fixture.core, "Bo");
    let to = member_id(&fixture.core, "Ana");

    // A dispute hides the transfer rows entirely...
    fixture.dispatch(Event::InjectTestDispute);
    assert!(fixture.app.get_disputed());
    assert!(
        ElementHandle::find_by_accessible_label(
            &fixture.app,
            "Record payment: Bo owes you 6.00 EUR"
        )
        .next()
        .is_none(),
        "dispute hides the transfer rows"
    );

    // ...and blocks the sheet: OpenSettle is rejected, the draft stays empty,
    // and push_view closes the sheet the UI opened instead of lingering.
    fixture.app.set_sheet("record-payment".into());
    fixture.app.set_sheet_opener("transfer-0".into());
    fixture.dispatch(Event::OpenSettle {
        group_id,
        from,
        to,
        currency: "EUR".to_string(),
        open_amount_cents: 600,
    });
    assert_eq!(
        fixture.app.get_sheet(),
        "",
        "a rejected OpenSettle must not leave an empty sheet open"
    );
    assert!(
        fixture.core.borrow().view().settle.payer_name.is_empty(),
        "a rejected OpenSettle fills no draft"
    );
    assert_eq!(
        fixture.app.get_error_text(),
        "Resolve the open conflict before settling up."
    );
}

#[test]
fn shell_stale_confirm_reproposes_plan_while_sheet_still_open() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("record-stale-repropose");
    fixture.wire();
    // Ana paid 12.00 split equally between Ana and Bo: Bo owes Ana 6.00.
    fixture.open_editor();
    fixture.dispatch(Event::SubmitExpense);
    click(&button(&fixture.app, "Balances"));
    assert_eq!(fixture.app.get_settlement_transfers().row_count(), 1);
    let group_id = fixture.current_group();
    let from = member_id(&fixture.core, "Bo");
    let to = member_id(&fixture.core, "Ana");

    // Open the sheet with an open amount that no longer matches the live
    // obligation (999 vs the live 600) — the same mismatch the old i32 clamp
    // produced for large obligations. OpenSettle captures it without
    // re-checking; only the confirm path re-checks against live balances.
    fixture.app.set_sheet("record-payment".into());
    fixture.app.set_sheet_opener("transfer-0".into());
    fixture.dispatch(Event::OpenSettle {
        group_id,
        from,
        to,
        currency: "EUR".to_string(),
        open_amount_cents: 999,
    });
    assert_eq!(fixture.app.get_sheet(), "record-payment");
    assert_eq!(fixture.app.get_settle_open_amount_text(), "9.99 EUR");

    // Confirming hits the stale check: the plans are cleared and the draft
    // tells the user to review the refreshed plan. The sheet stays open.
    fixture.dispatch(Event::RecordSettlement);
    assert_eq!(
        fixture.app.get_sheet(),
        "record-payment",
        "a stale confirm keeps the sheet open"
    );
    assert!(
        fixture
            .app
            .get_settle_error()
            .contains("Review the refreshed plan"),
        "stale draft error: {:?}",
        fixture.app.get_settle_error()
    );

    // The shell re-proposed while the sheet was still open, so the refreshed
    // plan is already bound behind the scrim and visible the moment the sheet
    // closes. (With the old sheet-open bail this stayed empty until dismiss.)
    let transfers = fixture.app.get_settlement_transfers();
    assert_eq!(
        transfers.row_count(),
        1,
        "the plan must re-propose while the record-payment sheet is open"
    );
    let refreshed = transfers.row_data(0).expect("one refreshed transfer");
    assert_eq!(
        refreshed.accessible_label,
        "Record payment: Bo owes you 6.00 EUR"
    );
}

#[test]
fn shell_large_obligation_cents_round_trip_without_i32_clamp() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("record-large-cents");
    fixture.wire();
    // A 50,000,000.00 expense split equally between Ana and Bo leaves Bo
    // owing Ana 25,000,000.00 = 2_500_000_000 cents, which exceeds Slint's
    // i32 int (2_147_483_647). Core amounts are i64, so the value must reach
    // the sheet unclamped — a clamped value would prefill a wrong open amount
    // and confirm as a misleading "stale" rejection.
    fixture.dispatch(Event::OpenExpenseForm(None));
    fixture.dispatch(Event::SetDraftAmount("50000000".to_string()));
    fixture.dispatch(Event::SubmitExpense);
    click(&button(&fixture.app, "Balances"));
    let transfers = fixture.app.get_settlement_transfers();
    assert_eq!(transfers.row_count(), 1);
    let transfer = transfers.row_data(0).expect("one transfer");
    assert_eq!(
        transfer.amount_cents, "2500000000",
        "cents must be carried as a string, never clamped to i32"
    );
    // The round-trip: tapping the row opens the draft with the full i64 open
    // amount.
    let label = transfer.accessible_label.to_string();
    click(&button(&fixture.app, &label));
    assert_eq!(fixture.app.get_sheet(), "record-payment");
    assert_eq!(fixture.app.get_settle_open_amount_text(), "25000000.00 EUR");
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

    // SetCustomShare is a no-op while Equal is active: the share text
    // applies to the active advanced choice only.
    fixture.dispatch(Event::SetCustomShare {
        member_id: ana,
        input: "5".to_string(),
    });
    assert_eq!(split_row(&fixture.app, &ana_text).input, "");
    assert!(fixture.app.get_save_enabled());

    // Equal → Custom (first visit) materializes literal 1/N fractions for
    // the checked members.
    fixture.app.invoke_change_mode("custom".into());
    assert_eq!(fixture.app.get_split_mode(), "custom");
    assert!(fixture.app.get_split_switch_visible());
    assert!(!fixture.app.get_split_switch_on());
    assert_eq!(fixture.app.get_split_custom_tab_target(), "custom");
    assert_eq!(split_row(&fixture.app, &ana_text).input, "1/2");
    assert_eq!(split_row(&fixture.app, &bo_text).input, "1/2");
    assert_eq!(split_row(&fixture.app, &ana_text).field_label, "Share");
    assert_eq!(split_row(&fixture.app, &ana_text).placeholder, "e.g. 1/2");
    assert_eq!(fixture.app.get_split_footer_title(), "Fully assigned");
    assert!(fixture.app.get_save_enabled());

    // Editing the custom choice: a fixed 4 plus a 1/2 fraction leaves the
    // fractions short of 1 — invalid math disables Save.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "4".into());
    assert_eq!(fixture.app.get_split_footer_title(), "4.00 EUR unassigned");
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "Fractions of 8.00 EUR must add up to 1."
    );
    assert!(!fixture.app.get_save_enabled());

    // Custom → Remainder (first visit): the checked fixed amount copies
    // verbatim, the fraction row becomes Auto (blank).
    fixture.app.invoke_change_mode("remainder".into());
    assert_eq!(fixture.app.get_split_mode(), "remainder");
    assert!(fixture.app.get_split_switch_on());
    assert_eq!(fixture.app.get_split_custom_tab_target(), "remainder");
    assert_eq!(split_row(&fixture.app, &ana_text).input, "4");
    assert_eq!(split_row(&fixture.app, &bo_text).input, "");
    assert_eq!(split_row(&fixture.app, &ana_text).computed_text, "4.00 EUR");
    assert_eq!(split_row(&fixture.app, &bo_text).computed_text, "8.00 EUR");
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "8.00 EUR left after fixed shares"
    );
    assert_eq!(fixture.app.get_split_footer_detail(), "Bo · 8.00 EUR");
    assert!(fixture.app.get_save_enabled());

    // Edit the remainder choice, then switch back: each choice restores its
    // OWN memory exactly — custom keeps 4 + 1/2, not the remainder edits.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "6".into());
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "6.00 EUR left after fixed shares"
    );
    fixture.app.invoke_change_mode("custom".into());
    assert_eq!(split_row(&fixture.app, &ana_text).input, "4");
    assert_eq!(split_row(&fixture.app, &bo_text).input, "1/2");
    assert_eq!(
        fixture.app.get_split_transition_notice(),
        "",
        "same included set on both sides: no transition notice"
    );
    assert_eq!(fixture.app.get_split_footer_title(), "4.00 EUR unassigned");
    assert!(!fixture.app.get_save_enabled());

    // Remainder restores its own edited memory (6 + Auto).
    fixture.app.invoke_change_mode("remainder".into());
    assert_eq!(split_row(&fixture.app, &ana_text).input, "6");
    assert_eq!(split_row(&fixture.app, &bo_text).input, "");
    assert!(fixture.app.get_save_enabled());

    // Inclusion is per-choice memory too: unchecking Bo in Remainder does
    // not touch the Equal choice, and the restore that changes the
    // selection shows the transition notice.
    fixture
        .app
        .invoke_participant_toggled(bo_text.clone().into(), false);
    assert!(!split_row(&fixture.app, &bo_text).included);
    assert_eq!(fixture.app.get_split_footer_title(), "6.00 EUR unassigned");
    assert!(!fixture.app.get_save_enabled());
    fixture.app.invoke_change_mode("equal".into());
    assert!(participant_checked(&fixture.app, &ana_text));
    assert!(
        participant_checked(&fixture.app, &bo_text),
        "the Equal choice never saw the remainder uncheck"
    );
    assert_eq!(
        fixture.app.get_split_transition_notice(),
        "Restored your earlier selection for this split."
    );
    assert!(fixture.app.get_save_enabled());
    fixture.app.invoke_change_mode("remainder".into());
    assert!(
        !split_row(&fixture.app, &bo_text).included,
        "the unchecked Bo does not rejoin his choice"
    );
    assert_eq!(split_row(&fixture.app, &bo_text).computed_text, "Excluded");
    assert_eq!(
        fixture.app.get_split_transition_notice(),
        "Restored your earlier selection for this split."
    );

    // Save semantics follow the active choice's math: clearing Ana's fixed
    // amount makes the remainder valid again (Ana takes the whole total).
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "".into());
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "12.00 EUR shared equally"
    );
    assert_eq!(fixture.app.get_split_footer_detail(), "Ana · 12.00 EUR");
    assert!(fixture.app.get_save_enabled());
}

#[test]
fn shell_split_screen_live_edits_done_keeps_back_restores() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("split-screen");
    fixture.open_editor();
    fixture.wire();
    fixture
        .app
        .window()
        .set_size(slint::LogicalSize::new(800.0, 1400.0));
    let ana = member_id(&fixture.core, "Ana");
    let bo = member_id(&fixture.core, "Bo");
    let ana_text = ana.to_string();
    let bo_text = bo.to_string();

    fn core_mode(core: &SharedCore) -> SplitMode {
        core.borrow().view().editor.split_mode
    }
    fn core_row(core: &SharedCore, id: Uuid) -> borrowchecker_core::SplitRowVm {
        core.borrow()
            .view()
            .editor
            .split_rows
            .iter()
            .find(|row| row.member_id == id)
            .unwrap()
            .clone()
    }

    // The default draft splits between everyone, in Equal mode.
    assert_eq!(core_mode(&fixture.core), SplitMode::Equal);
    assert!(core_row(&fixture.core, ana).included);
    assert!(core_row(&fixture.core, bo).included);

    // Opening the screen through the chip snapshots the draft in core.
    click(&button(&fixture.app, "and split equally"));
    assert!(fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_split_screen_opener(), "mode");

    // Edits apply LIVE: a checklist toggle moves core immediately.
    click(&split_row_checkbox(&fixture.app, "Bo"));
    assert!(!core_row(&fixture.core, bo).included);
    assert!(core_row(&fixture.core, ana).included);
    assert!(fixture.app.get_save_enabled());

    // The Custom tab opens the remainder choice (switch ON) live; the
    // excluded Bo stays excluded and materializes no Auto row.
    click(&button(&fixture.app, "Custom"));
    assert_eq!(core_mode(&fixture.core), SplitMode::Remainder);
    assert!(fixture.app.get_split_switch_on());
    assert!(core_row(&fixture.core, ana).included);
    assert!(!core_row(&fixture.core, bo).included);

    // Share inputs are live too; rechecking Bo enrolls him in this choice
    // (re-found: the mode switch rebuilt the rows model).
    click(&split_row_checkbox(&fixture.app, "Bo"));
    assert!(core_row(&fixture.core, bo).included);
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "6".into());
    assert_eq!(core_row(&fixture.core, ana).input, "6");
    assert_eq!(core_row(&fixture.core, bo).input, "");
    assert!(fixture.app.get_save_enabled());

    // Done keeps the live draft (clicked, so the full Slint wiring runs:
    // close + focus return + the core close event).
    click(&button(&fixture.app, "Done"));
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_focus_target(), "mode");
    assert_eq!(core_mode(&fixture.core), SplitMode::Remainder);
    assert_eq!(core_row(&fixture.core, ana).input, "6");
    assert!(core_row(&fixture.core, bo).included);

    // A new visit snapshots again; a same-mode text edit is live, and Back
    // restores the entry state exactly — including the displayed raw text
    // (the cancel path forces a full raw refresh).
    click(&button(&fixture.app, "and split custom"));
    assert!(fixture.app.get_split_screen_open());
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "abc".into());
    assert_eq!(core_row(&fixture.core, ana).input, "abc");
    assert_eq!(split_row(&fixture.app, &ana_text).input, "abc");
    assert!(!fixture.app.get_save_enabled());
    click(&button(&fixture.app, "Back"));
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(core_mode(&fixture.core), SplitMode::Remainder);
    assert_eq!(core_row(&fixture.core, ana).input, "6");
    assert_eq!(
        split_row(&fixture.app, &ana_text).input,
        "6",
        "Back forces a raw refresh: the displayed text is restored too"
    );
    assert!(core_row(&fixture.core, bo).included);
    assert!(fixture.app.get_save_enabled());

    // Cross-mode Back restores every choice and the visited flags: the
    // Custom visit below is rolled back, so re-entering Custom
    // re-materializes instead of restoring the edited text.
    click(&button(&fixture.app, "and split custom"));
    click(&switch(&fixture.app, "Split leftover equally"));
    assert_eq!(core_mode(&fixture.core), SplitMode::Custom);
    assert_eq!(core_row(&fixture.core, bo).input, "1/1");
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "1/2".into());
    assert_eq!(core_row(&fixture.core, bo).input, "1/2");
    click(&button(&fixture.app, "Back"));
    assert_eq!(core_mode(&fixture.core), SplitMode::Remainder);
    assert_eq!(
        fixture.app.get_split_custom_tab_target(),
        "remainder",
        "the visited flags and last advanced choice are restored too"
    );
    assert_eq!(core_row(&fixture.core, ana).input, "6");
    click(&button(&fixture.app, "and split custom"));
    click(&switch(&fixture.app, "Split leftover equally"));
    assert_eq!(core_mode(&fixture.core), SplitMode::Custom);
    assert_eq!(
        core_row(&fixture.core, bo).input,
        "1/1",
        "the rolled-back Custom visit re-materializes instead of restoring 1/2"
    );
    click(&button(&fixture.app, "Back"));
    assert!(!fixture.app.get_split_screen_open());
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
fn shell_remainder_first_visit_materializes_auto_rows_and_validates_input() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("remainder-rows");
    fixture.open_editor();
    fixture.wire();
    fixture
        .app
        .window()
        .set_size(slint::LogicalSize::new(800.0, 1400.0));
    let ana = member_id(&fixture.core, "Ana");
    let bo = member_id(&fixture.core, "Bo");
    let ana_text = ana.to_string();
    let bo_text = bo.to_string();

    // Equal → Custom tab opens the last advanced choice (remainder, switch
    // ON) and materializes Auto (blank) rows for the checked members.
    click(&button(&fixture.app, "and split equally"));
    click(&button(&fixture.app, "Custom"));
    assert_eq!(fixture.app.get_split_mode(), "remainder");
    assert!(!fixture.app.get_equal_split());
    assert!(fixture.app.get_split_switch_visible());
    assert!(fixture.app.get_split_switch_on());
    assert_eq!(fixture.app.get_split_custom_tab_target(), "remainder");
    let ana_row = split_row(&fixture.app, &ana_text);
    let bo_row = split_row(&fixture.app, &bo_text);
    assert_eq!(ana_row.input, "");
    assert_eq!(bo_row.input, "");
    assert!(ana_row.included && bo_row.included);
    assert!(ana_row.input_visible && bo_row.input_visible);
    assert_eq!(ana_row.field_label, "Amount");
    assert_eq!(ana_row.placeholder, "Auto");
    assert_eq!(ana_row.computed_text, "6.00 EUR");
    assert_eq!(bo_row.computed_text, "6.00 EUR");
    // All-blank remainder is valid: everyone shares the total.
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "12.00 EUR shared equally"
    );
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "2 people · 6.00 EUR each"
    );
    assert!(fixture.app.get_split_footer_ok());
    assert!(fixture.app.get_save_enabled());

    // An entered amount stays a fixed deduction; blanks keep the remainder.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "6".into());
    assert!(fixture.app.get_save_enabled());
    assert_eq!(split_row(&fixture.app, &ana_text).input, "6");
    assert_eq!(split_row(&fixture.app, &ana_text).computed_text, "6.00 EUR");
    assert_eq!(split_row(&fixture.app, &bo_text).computed_text, "6.00 EUR");
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "6.00 EUR left after fixed shares"
    );
    assert_eq!(fixture.app.get_split_footer_detail(), "Bo · 6.00 EUR");

    // Exclusion happens through the checkbox, never through a typed "0":
    // unchecking suspends the row and rechecking restores it.
    click(&split_row_checkbox(&fixture.app, "Bo"));
    assert_eq!(
        split_row_checkbox(&fixture.app, "Bo").accessible_checked(),
        Some(false)
    );
    let bo_row = split_row(&fixture.app, &bo_text);
    assert!(!bo_row.included);
    assert_eq!(bo_row.computed_text, "Excluded");
    assert!(!bo_row.input_visible);
    // Ana's fixed 6 alone leaves 6 unassigned: invalid math disables Save.
    assert_eq!(fixture.app.get_split_footer_title(), "6.00 EUR unassigned");
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "Clear a field to split the rest automatically."
    );
    assert!(!fixture.app.get_save_enabled());
    click(&split_row_checkbox(&fixture.app, "Bo"));
    assert_eq!(
        split_row_checkbox(&fixture.app, "Bo").accessible_checked(),
        Some(true)
    );
    assert!(split_row(&fixture.app, &bo_text).included);
    assert!(fixture.app.get_save_enabled());

    // A typed "0" on a checked row is an error, not a silent exclusion.
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "0".into());
    let bo_row = split_row(&fixture.app, &bo_text);
    assert!(bo_row.included, "a typed zero never excludes the row");
    assert_eq!(bo_row.error_text, "Uncheck Bo to exclude them.");
    assert_eq!(fixture.app.get_split_footer_title(), "Check Bo's share");
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "Uncheck Bo to exclude them."
    );
    assert!(!fixture.app.get_save_enabled());
    assert_label(&fixture.app, "Uncheck Bo to exclude them.");
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "".into());
    assert!(fixture.app.get_save_enabled());

    // Over-total fixed amounts are invalid math: Save stays disabled and a
    // direct SubmitExpense persists nothing.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "20".into());
    assert_eq!(fixture.app.get_split_footer_title(), "8.00 EUR over");
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "Reduce the fixed amounts to fit 12.00 EUR."
    );
    assert!(!fixture.app.get_save_enabled());
    fixture.dispatch(Event::SubmitExpense);
    assert_eq!(fixture.app.get_page(), "editor");
    assert!(
        fixture
            .core
            .borrow()
            .view()
            .group
            .as_ref()
            .is_some_and(|group| group.expenses.is_empty()),
        "invalid math persists nothing"
    );
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "6".into());
    assert!(fixture.app.get_save_enabled());
}

// ---------------------------------------------------------------------------
// Split editor shell acceptance tests (reviewed two-tab + leftover-switch
// behavior), driven through the real wiring with clicks and invokers.
// ---------------------------------------------------------------------------

#[test]
fn shell_split_screen_openers_and_focus_return() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("split-openers");
    fixture.open_editor();
    fixture.wire();
    fixture
        .app
        .window()
        .set_size(slint::LogicalSize::new(800.0, 1400.0));

    // The mode chip opens the screen; Done returns focus to the chip.
    click(&button(&fixture.app, "and split equally"));
    assert!(fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_split_screen_opener(), "mode");
    assert_eq!(fixture.app.get_last_event(), "open_split_screen");
    click(&button(&fixture.app, "Done"));
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_focus_target(), "mode");

    // Move to an advanced choice so the form renders the summary card.
    click(&button(&fixture.app, "and split equally"));
    click(&button(&fixture.app, "Custom"));
    click(&button(&fixture.app, "Done"));
    assert_eq!(fixture.app.get_split_mode(), "remainder");
    assert_eq!(
        fixture.app.get_split_mode_button_label(),
        "and split custom"
    );

    // The summary card opens the screen; Back returns focus to the card.
    let card = button(
        &fixture.app,
        "2 people · Fully assigned. Ana 6.00 · Bo 6.00 EUR. Open the split screen",
    );
    click(&card);
    assert!(fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_split_screen_opener(), "split-summary");
    assert_eq!(fixture.app.get_last_event(), "open_split_screen");
    click(&button(&fixture.app, "Back"));
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_last_event(), "split_screen_cancelled");
    assert_eq!(fixture.app.get_focus_target(), "split-summary");

    // Done from the card-opener returns focus to the card as well.
    click(&button(
        &fixture.app,
        "2 people · Fully assigned. Ana 6.00 · Bo 6.00 EUR. Open the split screen",
    ));
    assert_eq!(fixture.app.get_split_screen_opener(), "split-summary");
    click(&button(&fixture.app, "Done"));
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_focus_target(), "split-summary");

    // The chip still opens the screen in advanced mode; Back returns there.
    click(&button(&fixture.app, "and split custom"));
    assert_eq!(fixture.app.get_split_screen_opener(), "mode");
    click(&button(&fixture.app, "Back"));
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_focus_target(), "mode");
}

#[test]
fn shell_custom_tab_and_switch_keep_per_choice_text() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("split-switch");
    fixture.open_editor();
    fixture.wire();
    fixture
        .app
        .window()
        .set_size(slint::LogicalSize::new(800.0, 1400.0));
    let ana = member_id(&fixture.core, "Ana");
    let bo = member_id(&fixture.core, "Bo");
    let ana_text = ana.to_string();
    let bo_text = bo.to_string();

    // The Custom tab from Equal opens the switch-ON choice (remainder by
    // default) with Auto rows materialized.
    click(&button(&fixture.app, "and split equally"));
    click(&button(&fixture.app, "Custom"));
    assert_eq!(fixture.app.get_split_mode(), "remainder");
    assert!(fixture.app.get_split_switch_on());
    assert_eq!(
        switch(&fixture.app, "Split leftover equally").accessible_checked(),
        Some(true)
    );
    assert_eq!(split_row(&fixture.app, &ana_text).input, "");
    assert_eq!(split_row(&fixture.app, &bo_text).input, "");

    // Type in the remainder choice, then flip the switch to Custom: the
    // fixed amount copies verbatim, the Auto row materializes as 1/N.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "6".into());
    click(&switch(&fixture.app, "Split leftover equally"));
    assert_eq!(fixture.app.get_split_mode(), "custom");
    assert!(!fixture.app.get_split_switch_on());
    assert_eq!(
        switch(&fixture.app, "Split leftover equally").accessible_checked(),
        Some(false)
    );
    assert_eq!(fixture.app.get_split_custom_tab_target(), "custom");
    assert_eq!(split_row(&fixture.app, &ana_text).input, "6");
    assert_eq!(split_row(&fixture.app, &bo_text).input, "1/1");
    assert_eq!(split_row(&fixture.app, &bo_text).field_label, "Share");

    // Type in the custom choice, then switch back: each choice keeps its
    // OWN text — remainder still has Ana 6 + Auto, not the custom edit.
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "1/2".into());
    assert_eq!(fixture.app.get_split_footer_title(), "3.00 EUR unassigned");
    assert!(!fixture.app.get_save_enabled());
    click(&switch(&fixture.app, "Split leftover equally"));
    assert_eq!(fixture.app.get_split_mode(), "remainder");
    assert_eq!(split_row(&fixture.app, &ana_text).input, "6");
    assert_eq!(split_row(&fixture.app, &bo_text).input, "");
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "6.00 EUR left after fixed shares"
    );
    assert!(fixture.app.get_save_enabled());

    // And forward again: the custom text (6 + 1/2) is restored exactly.
    click(&switch(&fixture.app, "Split leftover equally"));
    assert_eq!(fixture.app.get_split_mode(), "custom");
    assert_eq!(split_row(&fixture.app, &ana_text).input, "6");
    assert_eq!(split_row(&fixture.app, &bo_text).input, "1/2");
    assert_eq!(fixture.app.get_split_footer_title(), "3.00 EUR unassigned");
    assert!(!fixture.app.get_save_enabled());
}

#[test]
fn shell_split_screen_back_restores_text_done_keeps_invalid() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("split-back-restores");
    fixture.open_editor();
    fixture.wire();
    fixture
        .app
        .window()
        .set_size(slint::LogicalSize::new(800.0, 1400.0));
    let ana = member_id(&fixture.core, "Ana");
    let ana_text = ana.to_string();

    fn core_input(core: &SharedCore, id: Uuid) -> String {
        core.borrow()
            .view()
            .editor
            .split_rows
            .iter()
            .find(|row| row.member_id == id)
            .unwrap()
            .input
            .clone()
    }

    // Enter the remainder choice and keep it with Done.
    click(&button(&fixture.app, "and split equally"));
    click(&button(&fixture.app, "Custom"));
    click(&button(&fixture.app, "Done"));
    assert_eq!(fixture.app.get_split_mode(), "remainder");

    // A same-mode text edit is live; Back restores the displayed text (the
    // cancel path forces a raw refresh, not just the core draft).
    click(&button(&fixture.app, "and split custom"));
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "abc".into());
    assert_eq!(core_input(&fixture.core, ana), "abc");
    assert_eq!(split_row(&fixture.app, &ana_text).input, "abc");
    assert_eq!(fixture.app.get_split_footer_title(), "Check Ana's share");
    assert!(!fixture.app.get_save_enabled());
    click(&button(&fixture.app, "Back"));
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(core_input(&fixture.core, ana), "");
    assert_eq!(
        split_row(&fixture.app, &ana_text).input,
        "",
        "Back restores the displayed raw text, not only the core draft"
    );
    assert_eq!(fixture.app.get_split_mode(), "remainder");
    assert!(fixture.app.get_save_enabled());

    // Done keeps the draft even when the raw text is invalid.
    click(&button(&fixture.app, "and split custom"));
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "abc".into());
    click(&button(&fixture.app, "Done"));
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(core_input(&fixture.core, ana), "abc");
    assert_eq!(split_row(&fixture.app, &ana_text).input, "abc");
    assert!(!fixture.app.get_save_enabled());
    assert_eq!(
        fixture.app.get_split_form_summary_title(),
        "Check Ana's share"
    );

    // Clean up: clear the invalid text so the draft is valid again.
    click(&button(&fixture.app, "and split custom"));
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "".into());
    click(&button(&fixture.app, "Done"));
    assert!(fixture.app.get_save_enabled());
}

#[test]
fn shell_split_footer_copy_covers_over_nothing_left_unassigned_assigned() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("split-footer");
    fixture.open_editor();
    fixture.wire();
    fixture
        .app
        .window()
        .set_size(slint::LogicalSize::new(800.0, 1400.0));
    let ana = member_id(&fixture.core, "Ana");
    let bo = member_id(&fixture.core, "Bo");
    let ana_text = ana.to_string();
    let bo_text = bo.to_string();

    fixture.dispatch(Event::SetDraftAmount("100".to_string()));
    // Equal baseline: per-person footer.
    assert_eq!(fixture.app.get_split_footer_title(), "50.00 EUR each");
    assert_eq!(fixture.app.get_split_footer_detail(), "2 people included");
    assert!(fixture.app.get_split_footer_ok());

    click(&button(&fixture.app, "and split equally"));
    assert_label(&fixture.app, "50.00 EUR each");
    assert_label(&fixture.app, "2 people included");

    // Custom tab → remainder with two Auto rows: the total shares equally.
    click(&button(&fixture.app, "Custom"));
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "100.00 EUR shared equally"
    );
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "2 people · 50.00 EUR each"
    );

    // Over-total fixed amount.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "150".into());
    assert_eq!(fixture.app.get_split_footer_title(), "50.00 EUR over");
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "Reduce the fixed amounts to fit 100.00 EUR."
    );
    assert!(!fixture.app.get_split_footer_ok());
    assert!(!fixture.app.get_save_enabled());
    assert_label(&fixture.app, "50.00 EUR over");

    // Fixed amount exactly covering the total while an Auto row remains.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "100".into());
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "Nothing left to share"
    );
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "Reduce a fixed amount or exclude the others."
    );
    assert!(!fixture.app.get_save_enabled());

    // Valid remainder: fixed deduction plus one Auto.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "20".into());
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "80.00 EUR left after fixed shares"
    );
    assert_eq!(fixture.app.get_split_footer_detail(), "Bo · 80.00 EUR");
    assert!(fixture.app.get_save_enabled());

    // Fixed-only with a remainder left: unassigned copy (remainder mode).
    fixture
        .app
        .invoke_participant_toggled(bo_text.clone().into(), false);
    assert_eq!(fixture.app.get_split_footer_title(), "80.00 EUR unassigned");
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "Clear a field to split the rest automatically."
    );
    assert!(!fixture.app.get_save_enabled());
    fixture
        .app
        .invoke_participant_toggled(bo_text.clone().into(), true);

    // Fully assigned: exact fixed amounts in the custom choice.
    click(&switch(&fixture.app, "Split leftover equally"));
    assert_eq!(fixture.app.get_split_mode(), "custom");
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "80".into());
    assert_eq!(fixture.app.get_split_footer_title(), "Fully assigned");
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "100.00 EUR across 2 people"
    );
    assert!(fixture.app.get_split_footer_ok());
    assert!(fixture.app.get_save_enabled());
    assert_label(&fixture.app, "Fully assigned");

    // Back to Equal: the equal choice kept its own memory all along.
    click(&button(&fixture.app, "Equally"));
    assert_eq!(fixture.app.get_split_mode(), "equal");
    assert_eq!(fixture.app.get_split_footer_title(), "50.00 EUR each");
    assert_eq!(fixture.app.get_split_footer_detail(), "2 people included");
    assert_eq!(fixture.app.get_split_transition_notice(), "");
    click(&button(&fixture.app, "Done"));
}

#[test]
fn shell_stale_member_row_remove_repairs_and_back_restores() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("split-stale");
    fixture.open_editor();
    fixture.wire();
    fixture
        .app
        .window()
        .set_size(slint::LogicalSize::new(800.0, 1400.0));
    let ana = member_id(&fixture.core, "Ana");
    let bo = member_id(&fixture.core, "Bo");
    let ana_text = ana.to_string();
    let group = fixture.current_group();

    // Enter remainder with a fixed 6 for Ana and keep it with Done.
    click(&button(&fixture.app, "and split equally"));
    click(&button(&fixture.app, "Custom"));
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "6".into());
    click(&button(&fixture.app, "Done"));
    assert!(fixture.app.get_save_enabled());

    // Removing Bo from the group leaves his UUID in the draft's choices:
    // every visited choice projects an impact and Save is blocked.
    fixture.dispatch(Event::RemoveMember {
        group_id: group,
        member_id: bo,
    });
    assert!(!fixture.app.get_save_enabled());
    assert_eq!(
        fixture.app.get_editor_error(),
        "Bo is no longer in this group. Review the split before saving."
    );
    assert_eq!(fixture.app.get_split_footer_title(), "Bo left this group");
    assert_eq!(
        fixture.core.borrow().view().editor.draft_impacts.len(),
        2,
        "the equal and remainder choices both hold a stale Bo row"
    );

    // The split screen shows the stale row with its warning and Remove
    // button instead of a checkbox.
    click(&button(&fixture.app, "and split custom"));
    assert!(fixture.app.get_split_screen_open());
    assert_label(&fixture.app, "No longer in this group");
    assert_label(&fixture.app, "Previous share · 6.00 EUR");
    assert_label(&fixture.app, "Bo left this group");
    assert_label(
        &fixture.app,
        "Remove Bo from the split and review the shares.",
    );
    assert_label(
        &fixture.app,
        "Remove stale rows and review the split before saving.",
    );
    assert!(
        ElementQuery::from_root(&fixture.app)
            .match_accessible_role(AccessibleRole::Checkbox)
            .match_predicate(|element| {
                element
                    .accessible_label()
                    .is_some_and(|label| label.starts_with("Bo"))
            })
            .find_first()
            .is_none(),
        "a stale row renders no checkbox"
    );

    // The explicit Remove repairs every choice at once.
    click(&button(&fixture.app, "Remove Bo from the split."));
    assert!(
        fixture.core.borrow().view().editor.draft_impacts.is_empty(),
        "RemoveDraftCustomRow repairs all choices"
    );
    assert_eq!(fixture.app.get_split_footer_title(), "6.00 EUR unassigned");
    assert!(
        ElementHandle::find_by_accessible_label(&fixture.app, "No longer in this group")
            .next()
            .is_none()
    );

    // Back restores the visit snapshot — the warning comes back.
    click(&button(&fixture.app, "Back"));
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_split_footer_title(), "Bo left this group");
    assert!(
        !fixture.core.borrow().view().editor.draft_impacts.is_empty(),
        "Back restores the stale snapshot"
    );

    // Reopen, remove again and keep the repair with Done.
    click(&button(&fixture.app, "and split custom"));
    click(&button(&fixture.app, "Remove Bo from the split."));
    click(&button(&fixture.app, "Done"));
    assert!(!fixture.app.get_split_screen_open());
    assert!(fixture.core.borrow().view().editor.draft_impacts.is_empty());
    assert_eq!(fixture.app.get_split_footer_title(), "6.00 EUR unassigned");

    // With the stale row gone the draft can be made valid and saved.
    click(&button(&fixture.app, "and split custom"));
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "".into());
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "12.00 EUR shared equally"
    );
    assert_eq!(fixture.app.get_split_footer_detail(), "Ana · 12.00 EUR");
    assert!(fixture.app.get_save_enabled());
    click(&button(&fixture.app, "Done"));
    click(&button(&fixture.app, "Save"));
    assert_eq!(fixture.app.get_page(), "home");
    assert_eq!(
        fixture
            .core
            .borrow()
            .view()
            .group
            .as_ref()
            .map(|group| group.expenses.len()),
        Some(1)
    );
}

#[test]
fn shell_save_disabled_on_invalid_math_enabled_when_valid() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("split-save-gate");
    fixture.open_editor();
    fixture.wire();
    let ana = member_id(&fixture.core, "Ana");
    let bo = member_id(&fixture.core, "Bo");
    let ana_text = ana.to_string();
    let bo_text = bo.to_string();

    fn expense_count(core: &SharedCore) -> usize {
        core.borrow()
            .view()
            .group
            .as_ref()
            .map(|group| group.expenses.len())
            .unwrap_or(0)
    }

    // Valid equal draft: Save enabled.
    assert!(fixture.app.get_save_enabled());

    // Empty selection: footer copy, warning and Save disabled; a direct
    // SubmitExpense persists nothing.
    fixture
        .app
        .invoke_participant_toggled(ana_text.clone().into(), false);
    fixture
        .app
        .invoke_participant_toggled(bo_text.clone().into(), false);
    assert_eq!(
        fixture.app.get_split_footer_title(),
        "Select at least one person."
    );
    assert!(fixture.app.get_empty_split());
    assert_eq!(
        fixture.app.get_save_hint(),
        "Select at least one participant."
    );
    assert!(!fixture.app.get_save_enabled());
    fixture.dispatch(Event::SubmitExpense);
    assert_eq!(fixture.app.get_page(), "editor");
    assert_eq!(expense_count(&fixture.core), 0);

    // One participant again: valid.
    fixture
        .app
        .invoke_participant_toggled(ana_text.clone().into(), true);
    assert_eq!(fixture.app.get_split_footer_title(), "12.00 EUR each");
    assert_eq!(fixture.app.get_split_footer_detail(), "1 person included");
    assert!(fixture.app.get_save_enabled());

    // Custom first visit materializes 1/1 for the only checked member.
    fixture.app.invoke_change_mode("custom".into());
    assert_eq!(split_row(&fixture.app, &ana_text).input, "1/1");
    assert_eq!(fixture.app.get_split_footer_title(), "Fully assigned");
    assert!(fixture.app.get_save_enabled());

    // Invalid raw text disables Save and a direct SubmitExpense persists
    // nothing.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "abc".into());
    assert_eq!(fixture.app.get_split_footer_title(), "Check Ana's share");
    assert!(!fixture.app.get_save_enabled());
    fixture.dispatch(Event::SubmitExpense);
    assert_eq!(fixture.app.get_page(), "editor");
    assert_eq!(expense_count(&fixture.core), 0);

    // An exact fixed amount is fully assigned: Save enabled and the submit
    // persists.
    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "12".into());
    assert_eq!(fixture.app.get_split_footer_title(), "Fully assigned");
    assert_eq!(
        fixture.app.get_split_footer_detail(),
        "12.00 EUR across 1 person"
    );
    assert!(fixture.app.get_save_enabled());
    fixture.dispatch(Event::SubmitExpense);
    assert_eq!(fixture.app.get_page(), "home");
    assert_eq!(expense_count(&fixture.core), 1);
}

#[test]
fn shell_hardware_back_restores_split_visit_snapshot() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("split-hw-back");
    fixture.open_editor();
    fixture.wire();
    fixture
        .app
        .window()
        .set_size(slint::LogicalSize::new(800.0, 1400.0));
    let bo = member_id(&fixture.core, "Bo");
    let bo_text = bo.to_string();
    click(&button(&fixture.app, "and split equally"));
    assert!(fixture.app.get_split_screen_open());
    // Live edit during the visit: exclude Bo.
    fixture
        .app
        .invoke_participant_toggled(bo_text.clone().into(), false);
    assert!(!participant_checked(&fixture.app, &bo_text));
    // Platform Back / Escape routes through the split-screen close path:
    // the visit is discarded and the snapshot restored, exactly once.
    fixture.app.invoke_back_pressed();
    assert!(!fixture.app.get_split_screen_open());
    assert_eq!(fixture.app.get_last_event(), "split_screen_cancelled");
    assert_eq!(fixture.app.get_page(), "editor");
    assert!(participant_checked(&fixture.app, &bo_text));
    assert_eq!(fixture.core.borrow().view().editor.amount_text, "12");
    // Back again (screen closed) leaves the editor as usual.
    fixture.app.invoke_back_pressed();
    assert_eq!(fixture.app.get_page(), "home");
}
