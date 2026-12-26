#![cfg(debug_assertions)]

//! Headless fixture and shell regression tests for the PoC-derived UI.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use borrowchecker_core::domain::Screen;
use borrowchecker_core::{ChoiceVm, DisputeVm, Event, Model, SaveState};
use borrowchecker_slint::testing;
use borrowchecker_slint::{
    ActivityItem, AppWindow, BalanceItem, ChoiceItem, CustomShareItem, DisputeItem, EntityItem,
    ExpenseItem, FormContext, LedgerItem, ParticipantItem, SharedCore, SplitSegment,
};
use borrowchecker_storage::JsonFile;
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use serde_json::Value;
use slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, VecModel};
use uuid::Uuid;

static NULL: Value = Value::Null;

fn at<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&NULL)
}

fn text(value: &Value, key: &str) -> SharedString {
    SharedString::from(at(value, key).as_str().unwrap_or(""))
}

fn int(value: &Value, key: &str) -> i32 {
    i32::try_from(at(value, key).as_i64().unwrap_or(0)).unwrap_or(0)
}

fn boolean(value: &Value, key: &str) -> bool {
    at(value, key).as_bool().unwrap_or(false)
}

fn float(value: &Value, key: &str) -> f32 {
    at(value, key).as_f64().unwrap_or(0.0) as f32
}

fn items(value: &Value, key: &str) -> Vec<Value> {
    at(value, key).as_array().cloned().unwrap_or_default()
}

fn model<T: Clone + 'static>(values: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(values))
}

fn color(value: &Value) -> slint::Color {
    let (red, green, blue) = match int(value, "color_index") {
        0 => (0xF2, 0xA6, 0x5A),
        1 => (0x6C, 0xB4, 0xEE),
        2 => (0xB4, 0x8B, 0xE0),
        3 => (0x7B, 0xD8, 0x8F),
        4 => (0xF2, 0x8B, 0x82),
        5 => (0xFF, 0xD1, 0x66),
        6 => (0x80, 0xCB, 0xC4),
        _ => (0xF4, 0x8F, 0xB1),
    };
    slint::Color::from_rgb_u8(red, green, blue)
}

fn entity(value: &Value) -> EntityItem {
    EntityItem {
        id: text(value, "id"),
        name: text(value, "name"),
        initial: text(value, "initial"),
        avatar_color: color(value),
        removed: boolean(value, "removed"),
        selected: boolean(value, "selected"),
    }
}

fn participant(value: &Value) -> ParticipantItem {
    ParticipantItem {
        id: text(value, "id"),
        name: text(value, "name"),
        initial: text(value, "initial"),
        avatar_color: color(value),
        checked: boolean(value, "checked"),
    }
}

fn ledger(value: &Value) -> LedgerItem {
    let name = text(value, "name");
    let current = boolean(value, "current");
    let accessible_label = at(value, "accessible_label")
        .as_str()
        .map(SharedString::from)
        .unwrap_or_else(|| {
            SharedString::from(if current {
                format!("Current group: {name}")
            } else {
                format!("Choose group: {name}")
            })
        });
    let detail_label = at(value, "detail_label")
        .as_str()
        .map(SharedString::from)
        .unwrap_or_else(|| SharedString::from(format!("{name}.")));
    LedgerItem {
        id: text(value, "id"),
        name,
        current,
        accessible_label,
        detail_label,
        secondary_detail: text(value, "secondary_detail"),
    }
}

fn expense(value: &Value) -> ExpenseItem {
    ExpenseItem {
        version: text(value, "version"),
        date: text(value, "date"),
        payer: text(value, "payer"),
        description: text(value, "description"),
        total: text(value, "total"),
        meta: text(value, "meta"),
        share_text: text(value, "share_text"),
        share_lent: boolean(value, "share_lent"),
        approximate: boolean(value, "approximate"),
    }
}

fn balance(value: &Value) -> BalanceItem {
    BalanceItem {
        person: text(value, "person"),
        amount: text(value, "amount"),
        direction: int(value, "direction"),
        avatar_color: color(value),
        initial: text(value, "initial"),
    }
}

fn activity(value: &Value) -> ActivityItem {
    ActivityItem {
        actor: text(value, "actor"),
        verb: text(value, "verb"),
        summary: text(value, "summary"),
        text: text(value, "text"),
        pending: boolean(value, "pending"),
    }
}

fn choice(value: &Value) -> ChoiceItem {
    ChoiceItem {
        version: text(value, "version"),
        author: text(value, "author"),
        time: text(value, "time"),
        amount: text(value, "amount"),
        summary: text(value, "summary"),
        avatar_color: color(value),
        initial: text(value, "initial"),
        is_deleted: boolean(value, "is_deleted"),
    }
}

fn dispute(value: &Value) -> DisputeItem {
    DisputeItem {
        expense_id: text(value, "expense_id"),
        choices: model(items(value, "choices").iter().map(choice).collect()),
        selected: text(value, "selected"),
        selected_is_deleted: boolean(value, "selected_is_deleted"),
    }
}

fn custom_share(value: &Value) -> CustomShareItem {
    CustomShareItem {
        entity_id: text(value, "entity_id"),
        name: text(value, "name"),
        initial: text(value, "initial"),
        avatar_color: color(value),
        input: text(value, "input"),
        valid: if at(value, "valid").is_null() {
            true
        } else {
            boolean(value, "valid")
        },
        impact: text(value, "impact"),
        remove_label: text(value, "remove_label"),
    }
}

fn segment(value: &Value) -> SplitSegment {
    SplitSegment {
        avatar_color: color(value),
        fraction: float(value, "fraction"),
    }
}

fn fixture(name: &str) -> AppWindow {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let value: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let app = AppWindow::new().unwrap();

    macro_rules! string_property {
        ($key:literal, $setter:ident) => {
            if value.get($key).is_some() {
                app.$setter(text(&value, $key));
            }
        };
    }
    macro_rules! int_property {
        ($key:literal, $setter:ident) => {
            if value.get($key).is_some() {
                app.$setter(int(&value, $key));
            }
        };
    }
    macro_rules! bool_property {
        ($key:literal, $setter:ident) => {
            if value.get($key).is_some() {
                app.$setter(boolean(&value, $key));
            }
        };
    }

    string_property!("page", set_page);
    string_property!("sheet", set_sheet);
    string_property!("error-text", set_error_text);
    bool_property!("error-retry-visible", set_error_retry_visible);
    string_property!("load-error-text", set_load_error_text);
    string_property!("ledger-error-text", set_ledger_error_text);
    string_property!("ledger-error-id", set_ledger_error_id);
    string_property!("dispute-text", set_dispute_text);
    string_property!("group-title", set_group_title);
    if value.get("group-chooser-label").is_none() {
        app.set_group_chooser_label(SharedString::from(format!(
            "Choose group: {}",
            text(&value, "group-title")
        )));
    } else {
        string_property!("group-chooser-label", set_group_chooser_label);
    }
    if value.get("group-settings-label").is_none() {
        app.set_group_settings_label(SharedString::from(format!(
            "Group settings for {}. {}.",
            text(&value, "group-title"),
            text(&value, "participant-names")
        )));
    } else {
        string_property!("group-settings-label", set_group_settings_label);
    }
    string_property!("participant-names", set_participant_names);
    string_property!("selected-entity-name", set_selected_entity_name);
    string_property!("balance-caption", set_balance_caption);
    string_property!("balance-amount", set_balance_amount);
    string_property!("form-description", set_form_description);
    string_property!("form-amount", set_form_amount);
    string_property!("form-currency", set_form_currency);
    string_property!("form-payer", set_form_payer);
    string_property!("form-payer-id", set_form_payer_id);
    string_property!("editing-version", set_editing_version);
    string_property!("save-hint", set_save_hint);
    string_property!("editor-error", set_editor_error);
    string_property!("split-summary", set_split_summary);
    string_property!("running-total", set_running_total);
    string_property!("remainder-text", set_remainder_text);
    string_property!("last-event", set_last_event);
    string_property!("toast", set_toast);
    string_property!("new-member-name", set_new_member_name);
    int_property!("tab", set_tab);
    int_property!("pending", set_pending);
    int_property!("balance-direction", set_balance_direction);
    bool_property!("loading-ledger", set_loading_ledger);
    bool_property!("has-group", set_has_group);
    bool_property!("disputed", set_disputed);
    bool_property!("can-resume-draft", set_can_resume_draft);
    bool_property!("editing", set_editing);
    bool_property!("equal-split", set_equal_split);
    bool_property!("empty-split", set_empty_split);
    bool_property!("save-enabled", set_save_enabled);
    bool_property!("running-ok", set_running_ok);
    bool_property!("remainder-ok", set_remainder_ok);
    bool_property!("preview-valid", set_preview_valid);
    bool_property!("assigned-ok", set_assigned_ok);
    bool_property!("debug", set_debug);
    bool_property!("reduced-motion", set_reduced_motion);
    if value.get("home-scroll-offset").is_some() {
        app.set_home_scroll_offset(float(&value, "home-scroll-offset") as _);
    }
    if value.get("keyboard-height").is_some() {
        app.set_keyboard_height(float(&value, "keyboard-height") as _);
    }
    if value.get("entities").is_some() {
        app.set_entities(model(
            items(&value, "entities").iter().map(entity).collect(),
        ));
    }
    if value.get("ledgers").is_some() {
        app.set_ledgers(model(items(&value, "ledgers").iter().map(ledger).collect()));
    }
    if value.get("participants").is_some() {
        app.set_participants(model(
            items(&value, "participants")
                .iter()
                .map(participant)
                .collect(),
        ));
    }
    if value.get("expenses").is_some() {
        app.set_expenses(model(
            items(&value, "expenses").iter().map(expense).collect(),
        ));
    }
    if value.get("balances").is_some() {
        app.set_balances(model(
            items(&value, "balances").iter().map(balance).collect(),
        ));
    }
    if value.get("history").is_some() {
        app.set_history(model(
            items(&value, "history").iter().map(activity).collect(),
        ));
    }
    if value.get("disputes").is_some() {
        app.set_disputes(model(
            items(&value, "disputes").iter().map(dispute).collect(),
        ));
    }
    if value.get("review-disputes").is_some() {
        app.set_review_disputes(model(
            items(&value, "review-disputes")
                .iter()
                .map(dispute)
                .collect(),
        ));
    }
    if value.get("payer-options").is_some() {
        app.set_payer_options(model(
            items(&value, "payer-options")
                .iter()
                .map(participant)
                .collect(),
        ));
    }
    if value.get("equal-participants").is_some() {
        app.set_equal_participants(model(
            items(&value, "equal-participants")
                .iter()
                .map(participant)
                .collect(),
        ));
    }
    if value.get("custom-shares").is_some() {
        app.set_custom_shares(model(
            items(&value, "custom-shares")
                .iter()
                .map(custom_share)
                .collect(),
        ));
    }
    if value.get("split-segments").is_some() {
        app.set_split_segments(model(
            items(&value, "split-segments")
                .iter()
                .map(segment)
                .collect(),
        ));
    }
    app.show().unwrap();
    app
}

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

#[test]
fn home_fixture_tabs_sync_ledger_and_debug_hook() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    assert_label(&app, "You are owed 6.00 EUR");
    assert_label(&app, "Ana paid · split equally");
    assert_label(&app, "12.00 EUR");
    assert_label(&app, "you lent 6.00 EUR");

    click(&button(&app, "Balances"));
    assert_eq!(app.get_tab(), 1);
    assert_label(&app, "-6.00 EUR");
    click(&button(&app, "Activity"));
    assert_eq!(app.get_tab(), 2);
    assert_label(&app, "Ana · added · Lunch · 12.00 EUR");
    assert_label(&app, "Pending");

    let syncs = counter();
    app.on_sync_clicked(bump(&syncs));
    click(&button(&app, "Sync"));
    assert_eq!(syncs.get(), 1);
    assert_eq!(app.get_last_event(), "sync");

    assert_eq!(
        ElementHandle::find_by_accessible_label(&app, "Choose group: Home group").count(),
        1,
        "the ledger name appears once, as the tappable title"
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
    assert_label(&app, "Amount in EUR");
    assert_label(&app, "EUR");
    assert_label(&app, "Description");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Currency")
            .next()
            .is_none()
    );
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Time")
            .next()
            .is_none()
    );
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Choose currency")
            .next()
            .is_none()
    );
    assert_label(&app, "Paid by Ana");
    assert_label(&app, "and split equally");
    assert_label(&app, "Split equally");
    assert_label(&app, "Split proportions");
    assert_label(&app, "6.00 EUR each");
    assert_label(&app, "12.00 EUR of 12.00 EUR ✓");
    assert_label(&app, "Select at least one participant.");
    assert_eq!(button(&app, "Save").accessible_enabled(), Some(false));
    assert!(app.get_preview_valid());
    assert!(app.get_assigned_ok());
    assert_eq!(
        app.get_split_segments().row_data(0).unwrap().avatar_color,
        slint::Color::from_rgb_u8(0xF2, 0xA6, 0x5A)
    );
    assert_eq!(
        app.get_split_segments().row_data(1).unwrap().avatar_color,
        slint::Color::from_rgb_u8(0x6C, 0xB4, 0xEE)
    );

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

    click(&button(&app, "and split equally"));
    assert_eq!(app.get_sheet(), "mode");
    let modes = Rc::new(RefCell::new(true));
    let modes_clone = modes.clone();
    app.on_change_mode(move |equal| *modes_clone.borrow_mut() = equal);
    click(&button(&app, "Mode Custom"));
    assert!(!*modes.borrow());
    assert!(!app.get_equal_split());
    assert_eq!(app.get_sheet(), "");
    assert_label(&app, "Custom split");
    app.window()
        .set_size(slint::LogicalSize::new(430.0, 1400.0));
    assert_label(&app, "Ana share");
    assert_label(&app, "Bo share");
    assert_label(
        &app,
        "Leave blank to exclude. Enter an amount (20 = EUR 20.00) or a ratio (1/2 = half the remainder).",
    );
    assert_label(&app, "0.00 EUR remaining");

    click(&button(&app, "and split custom"));
    assert_eq!(app.get_sheet(), "mode");
    click(&button(&app, "Mode Equally"));
    assert!(*modes.borrow());
    assert!(app.get_equal_split());
    assert_eq!(app.get_sheet(), "");
    assert_label(&app, "Split equally");
    assert_label(&app, "Select at least one participant.");
    assert_label(&app, "6.00 EUR each");
    assert_label(&app, "12.00 EUR of 12.00 EUR ✓");
    assert_label(&app, "Split proportions");
    assert_eq!(app.get_form_currency(), "EUR");
}

#[test]
fn review_fixture_choice_enablement_revise_and_deleted_once() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let app = fixture("review.json");
        assert_label(&app, "Conflict review");
        assert_label(&app, "Ana · Dec 25 12:53");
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
        let choice = radio(&app, "Ana · Dec 25 12:53 · Lunch · 12.00 EUR");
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
    assert_label(&app, "Something went wrong. Try again.");
    assert_label(&app, "Display name");
    assert_eq!(button(&app, "Retry save").accessible_enabled(), Some(true));
    assert_eq!(button(&app, "Retry load").accessible_enabled(), Some(true));
    assert_eq!(
        button(&app, "Retry group load").accessible_enabled(),
        Some(true)
    );

    let saves = counter();
    app.on_retry_save(bump(&saves));
    click(&button(&app, "Retry save"));
    assert_eq!(saves.get(), 1);
    let loads = counter();
    app.on_retry_load(bump(&loads));
    click(&button(&app, "Retry load"));
    assert_eq!(loads.get(), 1);
    let ledger_loads = counter();
    app.on_retry_ledger_load(bump(&ledger_loads));
    click(&button(&app, "Retry group load"));
    assert_eq!(ledger_loads.get(), 1);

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

struct ShellFixture {
    app: AppWindow,
    core: SharedCore,
    context: Rc<RefCell<FormContext>>,
    storage: JsonFile,
    root: PathBuf,
    first_ledger: Uuid,
    second_ledger: Uuid,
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
        for name in ["Ana", "Bo"] {
            testing::dispatch(
                &app,
                &core,
                &storage,
                Event::AddEntity {
                    display_name: name.to_string(),
                },
                context.as_ref(),
            );
        }
        let first_ledger = Self::add_ledger(&app, &core, &storage, &context, "First");
        let second_ledger = Self::add_ledger(&app, &core, &storage, &context, "Second");
        Self {
            app,
            core,
            context,
            storage,
            root,
            first_ledger,
            second_ledger,
        }
    }

    fn add_ledger(
        app: &AppWindow,
        core: &SharedCore,
        storage: &JsonFile,
        context: &RefCell<FormContext>,
        name: &str,
    ) -> Uuid {
        testing::dispatch(
            app,
            core,
            storage,
            Event::SetNewLedgerName(name.to_string()),
            context,
        );
        let participant_ids: Vec<Uuid> = core
            .borrow()
            .view()
            .entities
            .iter()
            .map(|entity| entity.id)
            .collect();
        for id in participant_ids {
            testing::dispatch(
                app,
                core,
                storage,
                Event::ToggleNewLedgerParticipant { id, checked: true },
                context,
            );
        }
        testing::dispatch(app, core, storage, Event::CreateLedger, context);
        core.borrow().view().ledgers.last().unwrap().id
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
fn shell_ledger_failure_retries_with_last_good_view() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("ledger-retry");
    let state_path = fixture.state_path();
    let backup = break_store(&state_path);
    fixture.dispatch(Event::SwitchLedger(fixture.first_ledger));
    assert!(!fixture.app.get_loading_ledger());
    assert_eq!(
        fixture.app.get_ledger_error_text(),
        "Couldn't open First. Try again."
    );
    assert_eq!(
        fixture
            .core
            .borrow()
            .view()
            .ledgers
            .iter()
            .find(|ledger| ledger.is_current)
            .unwrap()
            .id,
        fixture.second_ledger,
        "the last good ledger remains visible after failure"
    );

    fixture.wire();
    repair_store(&state_path, &backup);
    click(&button(&fixture.app, "Retry group load"));
    assert_eq!(fixture.app.get_ledger_error_text(), "");
    assert!(!fixture.app.get_loading_ledger());
    assert_eq!(
        fixture
            .core
            .borrow()
            .view()
            .ledgers
            .iter()
            .find(|ledger| ledger.is_current)
            .unwrap()
            .id,
        fixture.first_ledger
    );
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
fn editor_split_clamp_and_keyboard_viewport() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("editor_clamp.json");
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

    assert_eq!(app.get_sheet(), "");
    app.window()
        .set_size(slint::LogicalSize::new(430.0, 1400.0));
    let bar = ElementHandle::find_by_accessible_label(&app, "Split proportions")
        .next()
        .unwrap();
    let bar_width = bar.size().width;
    let segment_widths: Vec<f32> = bar
        .query_descendants()
        .match_type_name("Rectangle")
        .find_all()
        .iter()
        .map(|element| element.size())
        .filter(|size| (size.height - 16.0).abs() < 0.01)
        .map(|size| size.width)
        .collect();
    assert!(!segment_widths.is_empty());
    assert!(
        segment_widths
            .iter()
            .all(|width| *width >= 0.0 && *width <= bar_width + 0.01)
    );
    assert!(
        segment_widths
            .iter()
            .any(|width| (*width - bar_width).abs() < 0.01),
        "the >1 fraction is clamped to the full bar: {segment_widths:?} vs {bar_width}"
    );
}

#[test]
fn editor_empty_amount_uses_exact_em_dashes_and_valid_amount_has_color() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("editor_empty.json");
    assert_eq!(app.get_sheet(), "");
    app.window()
        .set_size(slint::LogicalSize::new(430.0, 1400.0));
    assert_label(&app, "Split equally");
    assert_label(&app, "— each");
    assert_label(&app, "— of —");
    assert_label(&app, "Select at least one participant.");
    assert_label(&app, "Split proportions");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "0.00 EUR of 0.00 EUR")
            .next()
            .is_none()
    );
    assert!(
        app.get_split_segments()
            .iter()
            .all(|segment| segment.fraction == 0.0)
    );

    click(&button(&app, "and split equally"));
    assert_eq!(app.get_sheet(), "mode");
    click(&button(&app, "Mode Custom"));
    assert_eq!(app.get_sheet(), "");
    assert_label(&app, "Custom split");
    assert_label(&app, "— remaining");
    assert!(
        ElementHandle::find_by_accessible_label(&app, "0.00 EUR remaining")
            .next()
            .is_none()
    );

    let valid = fixture("editor.json");
    assert_eq!(valid.get_sheet(), "");
    assert!(
        valid
            .get_split_segments()
            .iter()
            .any(|segment| segment.fraction > 0.0)
    );
    assert_eq!(
        valid.get_split_segments().row_data(0).unwrap().avatar_color,
        slint::Color::from_rgb_u8(0xF2, 0xA6, 0x5A)
    );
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

fn entity_id(core: &SharedCore, name: &str) -> Uuid {
    core.borrow()
        .view()
        .entities
        .iter()
        .find(|entity| entity.display_name == name)
        .unwrap()
        .id
}

fn share_input(app: &AppWindow, entity_id: &str) -> String {
    app.get_custom_shares()
        .iter()
        .find(|share| share.entity_id == entity_id)
        .map(|share| share.input.to_string())
        .unwrap()
}

fn participant_checked(app: &AppWindow, entity_id: &str) -> bool {
    app.get_equal_participants()
        .iter()
        .find(|participant| participant.id == entity_id)
        .map(|participant| participant.checked)
        .unwrap()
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
    let fixture = ShellFixture::new("save-retry");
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
    let fixture = ShellFixture::new("save-retry");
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
    let ana = entity_id(&fixture.core, "Ana");
    let bo = entity_id(&fixture.core, "Bo");
    let ana_text = ana.to_string();
    let bo_text = bo.to_string();

    fixture
        .app
        .invoke_participant_toggled(bo_text.clone().into(), false);
    fixture.app.invoke_change_mode(false);
    assert_eq!(share_input(&fixture.app, &ana_text), "1/1");
    assert_eq!(share_input(&fixture.app, &bo_text), "");

    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "6".into());
    fixture
        .app
        .invoke_custom_share_changed(bo_text.clone().into(), "6".into());
    fixture.app.invoke_change_mode(true);
    assert!(participant_checked(&fixture.app, &ana_text));
    assert!(participant_checked(&fixture.app, &bo_text));
    assert_eq!(share_input(&fixture.app, &ana_text), "6");
    assert_eq!(share_input(&fixture.app, &bo_text), "6");

    fixture
        .app
        .invoke_participant_toggled(bo_text.clone().into(), false);
    fixture.app.invoke_change_mode(false);
    assert_eq!(share_input(&fixture.app, &ana_text), "1/1");
    assert_eq!(share_input(&fixture.app, &bo_text), "");

    fixture
        .app
        .invoke_custom_share_changed(ana_text.clone().into(), "4".into());
    fixture.app.invoke_change_mode(true);
    assert!(participant_checked(&fixture.app, &ana_text));
    assert!(!participant_checked(&fixture.app, &bo_text));
    fixture.app.invoke_change_mode(false);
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

    fixture.app.invoke_change_mode(true);
    fixture
        .app
        .invoke_participant_toggled(ana_text.clone().into(), false);
    assert!(!fixture.app.get_save_enabled());
}

#[test]
fn shell_remove_stale_custom_row_callback_and_hint() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("editor.json");
    app.set_equal_split(false);
    let shares = app.get_custom_shares();
    let mut stale = shares.row_data(1).unwrap();
    stale.valid = false;
    stale.impact = "Bo is no longer in this group. Review the split before saving.".into();
    stale.remove_label = "Remove Bo from the split.".into();
    shares.set_row_data(1, stale);
    app.set_custom_share_hint("Remove stale rows and review the split before saving.".into());
    assert_label(
        &app,
        "Bo is no longer in this group. Review the split before saving.",
    );
    assert_label(
        &app,
        "Remove stale rows and review the split before saving.",
    );

    let removed = Rc::new(RefCell::new(String::new()));
    let removed_clone = removed.clone();
    app.on_remove_custom_row(move |id| *removed_clone.borrow_mut() = id.to_string());
    click(&button(&app, "Remove Bo from the split."));
    assert_eq!(&*removed.borrow(), "20000000-0000-0000-0000-000000000002");
}

#[test]
fn shell_onboarding_lock_and_cancel_save_are_wired() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("onboarding.json");
    app.set_identity_inputs_locked(true);
    assert_eq!(
        button(&app, "Create member").accessible_enabled(),
        Some(false)
    );
    assert_eq!(button(&app, "Ana").accessible_enabled(), Some(false));
    app.set_cancel_save_visible(true);
    let cancels = counter();
    app.on_cancel_save(bump(&cancels));
    click(&button(&app, "Cancel"));
    assert_eq!(cancels.get(), 1);
}

#[test]
fn shell_review_back_button_and_platform_back_share_origin() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("review-back-origin");
    fixture.open_editor();
    fixture.dispatch(Event::SubmitExpense);
    let expense_id = fixture.core.borrow().view().group.unwrap().expenses[0].id;
    fixture.dispatch(Event::InjectTestDispute);
    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    fixture.dispatch(Event::OpenDisputeReview(expense_id));
    fixture.wire();

    click(&button(&fixture.app, "Back"));
    assert_eq!(fixture.core.borrow().view().screen, Screen::GroupSettings);
    fixture.dispatch(Event::OpenDisputeReview(expense_id));
    assert!(fixture.app.invoke_back_pressed());
    assert_eq!(fixture.core.borrow().view().screen, Screen::GroupSettings);
}

#[test]
fn shell_duplicate_secondary_details_are_visible() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("home.json");
    app.set_sheet("ledger".into());
    let ledgers = app.get_ledgers();
    let mut first = ledgers.row_data(0).unwrap();
    first.name = "Same".into();
    first.secondary_detail = "Ana · Bo · Creation 1".into();
    ledgers.set_row_data(0, first);
    let mut second = ledgers.row_data(1).unwrap();
    second.name = "Same".into();
    second.secondary_detail = "Ana · Bo · Creation 2".into();
    ledgers.set_row_data(1, second);
    assert_label(&app, "Ana · Bo · Creation 1");
    assert_label(&app, "Ana · Bo · Creation 2");
}
