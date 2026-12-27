#![cfg(debug_assertions)]

//! Headless fixture and shell regression tests for the PoC-derived UI.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use borrowchecker_core::domain::{Screen, SplitMode};
use borrowchecker_core::{
    ChoiceVm, DisputeVm, EntityVm, Event, ManagementOutcome, Model, SaveState, Session,
};
use borrowchecker_slint::testing;
use borrowchecker_slint::{
    ActivityItem, AppWindow, BalanceItem, ChoiceItem, CustomShareItem, DisputeItem, EntityItem,
    ExpenseItem, FormContext, LedgerItem, NewGroupParticipantItem, ParticipantItem,
    SettingsMemberItem, SharedCore, SplitSegment, StagedPersonItem,
};
use borrowchecker_slint::SharedStorage;
use i_slint_backend_testing::{AccessibleLiveness, AccessibleRole, ElementHandle};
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

fn text_or(value: &Value, key: &str, default: String) -> SharedString {
    at(value, key)
        .as_str()
        .map(SharedString::from)
        .unwrap_or_else(|| SharedString::from(default))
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
    let name = text(value, "name");
    let removed = boolean(value, "removed");
    let display_label = text_or(
        value,
        "display_label",
        if removed {
            format!("{name} (removed)")
        } else {
            name.to_string()
        },
    );
    EntityItem {
        id: text(value, "id"),
        name,
        initial: text(value, "initial"),
        avatar_color: color(value),
        removed,
        selected: boolean(value, "selected"),
        action_label: text(value, "action_label"),
        accessible_label: text_or(value, "accessible_label", display_label.to_string()),
        display_label,
    }
}

fn participant(value: &Value) -> ParticipantItem {
    let name = text(value, "name");
    ParticipantItem {
        id: text(value, "id"),
        accessible_label: text_or(value, "accessible_label", name.to_string()),
        name,
        initial: text(value, "initial"),
        avatar_color: color(value),
        checked: boolean(value, "checked"),
        valid: if at(value, "valid").is_null() {
            true
        } else {
            boolean(value, "valid")
        },
        impact: text(value, "impact"),
    }
}

fn new_group_participant(value: &Value) -> NewGroupParticipantItem {
    let name = text(value, "name");
    NewGroupParticipantItem {
        id: text(value, "id"),
        label: at(value, "label")
            .as_str()
            .map(SharedString::from)
            .unwrap_or_else(|| name.clone()),
        name: name.clone(),
        initial: text(value, "initial"),
        avatar_color: color(value),
        checked: boolean(value, "checked"),
        locked: boolean(value, "locked"),
        is_self: boolean(value, "is_self"),
    }
}

fn staged_person(value: &Value) -> StagedPersonItem {
    StagedPersonItem {
        id: text(value, "id"),
        name: text(value, "name"),
        initial: text(value, "initial"),
        avatar_color: color(value),
        checked: boolean(value, "checked"),
        edit_label: text(value, "edit_label"),
    }
}

fn settings_member(value: &Value) -> SettingsMemberItem {
    SettingsMemberItem {
        id: text(value, "id"),
        name: text(value, "name"),
        group_name: text(value, "group_name"),
        label: text(value, "label"),
        initial: text(value, "initial"),
        avatar_color: color(value),
        is_self: boolean(value, "is_self"),
        can_remove: boolean(value, "can_remove"),
        removal_reason: text(value, "removal_reason"),
        removal_scope: text(value, "removal_scope"),
        manage_label: text(value, "manage_label"),
        remove_label: text(value, "remove_label"),
        draft_warning: text(value, "draft_warning"),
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
    let description = text(value, "description");
    let meta = text(value, "meta");
    let total = text(value, "total");
    ExpenseItem {
        version: text(value, "version"),
        date: text(value, "date"),
        payer: text(value, "payer"),
        accessible_label: text_or(
            value,
            "accessible_label",
            format!("{description} · {meta} · {total}"),
        ),
        description,
        total,
        meta,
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
    let pending = boolean(value, "pending");
    ActivityItem {
        actor: text(value, "actor"),
        verb: text(value, "verb"),
        summary: text(value, "summary"),
        text: text(value, "text"),
        pending,
        pending_label: text_or(
            value,
            "pending_label",
            if pending {
                "Pending".to_string()
            } else {
                String::new()
            },
        ),
        pending_count_text: text_or(
            value,
            "pending_count_text",
            if pending {
                "1".to_string()
            } else {
                "0".to_string()
            },
        ),
    }
}

fn choice(value: &Value) -> ChoiceItem {
    let author = text(value, "author");
    let time = text(value, "time");
    let summary = text(value, "summary");
    let amount = text(value, "amount");
    let is_deleted = boolean(value, "is_deleted");
    let meta_label = text_or(value, "meta_label", format!("{author} · {time}"));
    let default_label = if is_deleted {
        format!("{meta_label} · {summary}")
    } else {
        format!("{meta_label} · {summary} · {amount}")
    };
    ChoiceItem {
        version: text(value, "version"),
        author,
        time,
        amount,
        summary,
        avatar_color: color(value),
        initial: text(value, "initial"),
        is_deleted,
        accessible_label: text_or(value, "accessible_label", default_label),
        meta_label,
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
    let name = text(value, "name");
    CustomShareItem {
        entity_id: text(value, "entity_id"),
        name: name.clone(),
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
        field_label: text_or(value, "field_label", format!("{name} share")),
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
    let initial_sheet = text(&value, "sheet");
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
    string_property!("groups-sheet-title", set_groups_sheet_title);
    string_property!("loading-group-label", set_loading_group_label);
    string_property!("retry-group-load-label", set_retry_group_load_label);
    string_property!("participant-overflow", set_participant_overflow);
    string_property!("new-group-action-label", set_new_group_action_label);
    string_property!("recovery-retry-label", set_recovery_retry_label);
    string_property!("recovery-operation-kind", set_recovery_operation_kind);
    string_property!("recovery-target-id", set_recovery_target_id);
    string_property!("recovery-entity-id", set_recovery_entity_id);
    string_property!("recovery-change-id", set_recovery_change_id);
    string_property!("selection-save-error", set_selection_save_error);
    bool_property!("initial-loading", set_initial_loading);
    string_property!("participant-overflow-label", set_participant_overflow_label);
    string_property!("empty-expenses-text", set_empty_expenses_text);
    string_property!("pending-label", set_pending_label);
    string_property!("pending-count-text", set_pending_count_text);
    string_property!("focus-target", set_focus_target);
    int_property!("focus-generation", set_focus_generation);
    string_property!("sheet-opener", set_sheet_opener);
    string_property!("amount-field-label", set_amount_field_label);
    string_property!("payer-button-label", set_payer_button_label);
    string_property!("split-mode-button-label", set_split_mode_button_label);
    string_property!(
        "editor-split-accessible-label",
        set_editor_split_accessible_label
    );
    string_property!("split-mode-equal-label", set_split_mode_equal_label);
    string_property!("split-mode-custom-label", set_split_mode_custom_label);
    string_property!("editor-split-equal-label", set_editor_split_equal_label);
    string_property!("editor-split-custom-label", set_editor_split_custom_label);
    bool_property!("has-groups", set_has_groups);
    bool_property!("save-pending", set_save_pending);
    bool_property!("write-locked", set_write_locked);
    bool_property!("expense-action-enabled", set_expense_action_enabled);
    bool_property!("has-new-group-draft", set_has_new_group_draft);
    bool_property!("cancel-save-visible", set_cancel_save_visible);
    string_property!("new-group-name", set_new_group_name);
    bool_property!("new-group-can-create", set_new_group_can_create);
    string_property!("new-group-name-error", set_new_group_name_error);
    string_property!("new-group-members-error", set_new_group_members_error);
    string_property!("new-group-person-error", set_new_group_person_error);
    string_property!(
        "new-group-duplicate-message",
        set_new_group_duplicate_message
    );
    string_property!(
        "new-group-duplicate-open-id",
        set_new_group_duplicate_open_id
    );
    bool_property!(
        "new-group-has-multiple-duplicates",
        set_new_group_has_multiple_duplicates
    );
    string_property!("new-group-members-hint", set_new_group_members_hint);
    string_property!("new-group-selection-hint", set_new_group_selection_hint);
    bool_property!(
        "new-group-person-editor-open",
        set_new_group_person_editor_open
    );
    bool_property!(
        "new-group-person-draft-active",
        set_new_group_person_draft_active
    );
    string_property!(
        "new-group-person-editing-id",
        set_new_group_person_editing_id
    );
    string_property!("new-group-person-name", set_new_group_person_name);
    bool_property!(
        "new-group-person-can-submit",
        set_new_group_person_can_submit
    );
    string_property!("new-group-person-match-id", set_new_group_person_match_id);
    string_property!(
        "new-group-person-match-label",
        set_new_group_person_match_label
    );
    string_property!("settings-group-id", set_settings_group_id);
    string_property!("settings-group-name", set_settings_group_name);
    string_property!("settings-rename-value", set_settings_rename_value);
    string_property!("settings-rename-error", set_settings_rename_error);
    bool_property!("settings-can-rename", set_settings_can_rename);
    bool_property!("settings-can-save-rename", set_settings_can_save_rename);
    string_property!("settings-duplicate-message", set_settings_duplicate_message);
    string_property!("settings-duplicate-open-id", set_settings_duplicate_open_id);
    bool_property!(
        "settings-has-multiple-duplicates",
        set_settings_has_multiple_duplicates
    );
    string_property!("settings-members-title", set_settings_members_title);
    string_property!("settings-add-subtitle", set_settings_add_subtitle);
    bool_property!("rename-editor-open", set_rename_editor_open);
    bool_property!("rename-draft-active", set_rename_draft_active);
    string_property!("rename-group-id", set_rename_group_id);
    string_property!("rename-draft-value", set_rename_draft_value);
    bool_property!("add-person-editor-open", set_add_person_editor_open);
    string_property!("add-person-group-id", set_add_person_group_id);
    string_property!("add-person-name", set_add_person_name);
    bool_property!("add-person-can-submit", set_add_person_can_submit);
    string_property!("add-person-match-id", set_add_person_match_id);
    string_property!("add-person-match-label", set_add_person_match_label);
    string_property!("add-person-error", set_add_person_error);
    string_property!("add-person-consequence", set_add_person_consequence);
    string_property!("add-person-search", set_add_person_search);
    string_property!("add-person-no-match", set_add_person_no_match);
    string_property!("add-person-empty", set_add_person_empty);
    int_property!("addable-people-count", set_addable_people_count);
    if value.get("home-scroll-offset").is_some() {
        app.set_home_scroll_offset(float(&value, "home-scroll-offset") as _);
    }
    if value.get("new-group-scroll-offset").is_some() {
        app.set_new_group_scroll_offset(float(&value, "new-group-scroll-offset") as _);
    }
    if value.get("settings-scroll-offset").is_some() {
        app.set_settings_scroll_offset(float(&value, "settings-scroll-offset") as _);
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
    if value.get("new-group-participants").is_some() {
        app.set_new_group_participants(model(
            items(&value, "new-group-participants")
                .iter()
                .map(new_group_participant)
                .collect(),
        ));
    }
    if value.get("staged-people").is_some() {
        app.set_staged_people(model(
            items(&value, "staged-people")
                .iter()
                .map(staged_person)
                .collect(),
        ));
    }
    if value.get("settings-members").is_some() {
        app.set_settings_members(model(
            items(&value, "settings-members")
                .iter()
                .map(settings_member)
                .collect(),
        ));
    }
    if value.get("past-members").is_some() {
        app.set_past_members(model(
            items(&value, "past-members").iter().map(entity).collect(),
        ));
    }
    if value.get("addable-people").is_some() {
        app.set_addable_people(model(
            items(&value, "addable-people").iter().map(entity).collect(),
        ));
    }
    if value.get("selected-member").is_some() {
        app.set_selected_member(settings_member(at(&value, "selected-member")));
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
        let options = model(
            items(&value, "payer-options")
                .iter()
                .map(participant)
                .collect(),
        );
        for (index, raw) in items(&value, "payer-options").iter().enumerate() {
            if at(raw, "accessible_label").is_null() {
                let mut option = options.row_data(index).unwrap();
                option.accessible_label = SharedString::from(format!("Payer {}", option.name));
                options.set_row_data(index, option);
            }
        }
        app.set_payer_options(options);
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
    if value.get("amount-field-label").is_none() {
        app.set_amount_field_label(SharedString::from(format!(
            "Amount in {}",
            app.get_form_currency()
        )));
    }
    if value.get("payer-button-label").is_none() {
        app.set_payer_button_label(SharedString::from(format!(
            "Paid by {}",
            app.get_form_payer()
        )));
    }
    let split_name = if app.get_equal_split() {
        "equally"
    } else {
        "custom"
    };
    if value.get("split-mode-button-label").is_none() {
        app.set_split_mode_button_label(SharedString::from(format!("and split {split_name}")));
    }
    if value.get("editor-split-accessible-label").is_none() {
        app.set_editor_split_accessible_label(SharedString::from(format!(
            "Paid by {} and split {}",
            app.get_form_payer(),
            split_name
        )));
    }
    if value.get("split-mode-equal-label").is_none() {
        app.set_split_mode_equal_label("and split equally".into());
    }
    if value.get("split-mode-custom-label").is_none() {
        app.set_split_mode_custom_label("and split custom".into());
    }
    if value.get("editor-split-equal-label").is_none() {
        app.set_editor_split_equal_label(SharedString::from(format!(
            "Paid by {} and split equally",
            app.get_form_payer()
        )));
    }
    if value.get("editor-split-custom-label").is_none() {
        app.set_editor_split_custom_label(SharedString::from(format!(
            "Paid by {} and split custom",
            app.get_form_payer()
        )));
    }
    if value.get("pending-label").is_none() {
        app.set_pending_label(SharedString::from(format!("{} pending", app.get_pending())));
    }
    if value.get("pending-count-text").is_none() {
        app.set_pending_count_text(SharedString::from(app.get_pending().to_string()));
    }
    app.show().unwrap();
    if !initial_sheet.is_empty() {
        app.set_sheet(initial_sheet);
    }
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

fn live_region_count(app: &AppWindow, label: &str, expected: AccessibleLiveness) -> usize {
    ElementHandle::find_by_accessible_label(app, label)
        .filter(|element| {
            element.accessible_live_region().is_some_and(|actual| {
                std::mem::discriminant(&actual) == std::mem::discriminant(&expected)
            })
        })
        .count()
}

fn assert_live_region(app: &AppWindow, label: &str, expected: AccessibleLiveness) {
    assert!(
        live_region_count(app, label, expected) > 0,
        "missing live region {expected:?} for {label:?}"
    );
}

fn button(app: &AppWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, label)
        .find(|element| element.accessible_role() == Some(AccessibleRole::Button))
        .unwrap_or_else(|| panic!("missing button {label:?}"))
}

fn last_button(app: &AppWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, label)
        .filter(|element| element.accessible_role() == Some(AccessibleRole::Button))
        .last()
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
    storage: SharedStorage,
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
        storage: &SharedStorage,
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

#[test]
fn new_group_fixture_copy_selection_editor_and_callbacks() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("new_group.json");
    assert_label(&app, "New group");
    assert_label(&app, "Group name");
    assert_label(&app, "Choose who shares expenses in this group.");
    assert_label(
        &app,
        "Only selected new people are saved when you create the group.",
    );
    assert_label(&app, "A group named Lisbon already exists.");
    let ana = button(&app, "Ana (you)");
    assert_eq!(ana.accessible_enabled(), Some(false));
    assert_eq!(ana.accessible_checked(), Some(true));
    assert_eq!(button(&app, "Bo").accessible_checked(), Some(false));
    assert_eq!(
        button(&app, "Create group").accessible_enabled(),
        Some(true)
    );

    let opened = Rc::new(RefCell::new(String::new()));
    let opened_clone = opened.clone();
    app.on_open_existing_group(move |id| *opened_clone.borrow_mut() = id.to_string());
    click(&button(&app, "Open existing group"));
    assert_eq!(&*opened.borrow(), "10000000-0000-0000-0000-000000000009");

    let toggled = Rc::new(RefCell::new(String::new()));
    let toggled_clone = toggled.clone();
    app.on_new_group_participant_toggled(move |id, checked| {
        *toggled_clone.borrow_mut() = format!("{id}:{checked}");
    });
    click(&button(&app, "Bo"));
    assert_eq!(
        &*toggled.borrow(),
        "20000000-0000-0000-0000-000000000002:true"
    );

    click(&button(&app, "Edit name for Cy"));
    assert!(app.get_new_group_person_editor_open());
    assert_label(&app, "Name");
    assert_eq!(button(&app, "Save").accessible_enabled(), Some(true));
    assert_eq!(
        button(&app, "Create group").accessible_enabled(),
        Some(false)
    );
    let submitted = Rc::new(RefCell::new(String::new()));
    let submitted_clone = submitted.clone();
    app.on_new_group_person_submitted(move |id, name| {
        *submitted_clone.borrow_mut() = format!("{id}:{name}");
    });
    click(&button(&app, "Save"));
    assert_eq!(
        &*submitted.borrow(),
        "50000000-0000-0000-0000-000000000001:Cy"
    );

    assert!(app.invoke_back_pressed());
    assert!(!app.get_new_group_person_editor_open());
    assert_eq!(app.get_page(), "group-new");
    assert!(
        app.get_new_group_person_draft_active(),
        "Back preserves the partial inline editor for this session"
    );
    assert_eq!(app.get_new_group_person_name(), "Cy");
    assert_eq!(
        button(&app, "Create group").accessible_enabled(),
        Some(false)
    );
    click(&button(&app, "Edit name for Cy"));
    click(&button(&app, "Cancel"));
    assert!(!app.get_new_group_person_draft_active());
    let creates = counter();
    app.on_create_group_clicked(bump(&creates));
    click(&button(&app, "Create group"));
    assert_eq!(creates.get(), 1);
    app.set_new_group_can_create(false);
    assert_eq!(
        button(&app, "Create group").accessible_enabled(),
        Some(false)
    );
    app.set_new_group_can_create(true);
    app.set_write_locked(true);
    assert_eq!(
        button(&app, "Create group").accessible_enabled(),
        Some(false)
    );
    app.set_write_locked(false);
    for label in [
        "Enter a group name.",
        "Select at least one member.",
        "Enter a name.",
    ] {
        match label {
            "Enter a group name." => app.set_new_group_name_error(label.into()),
            "Select at least one member." => app.set_new_group_members_error(label.into()),
            _ => app.set_new_group_person_error(label.into()),
        }
        assert_label(&app, label);
        assert_live_region(&app, label, AccessibleLiveness::Polite);
    }
    for label in ["Create group", "Bo", "Edit name for Cy", "New member"] {
        assert!(
            button(&app, label).size().height >= 48.0,
            "{label} must have a 48dp target"
        );
    }
    let self_only = app.get_new_group_participants().row_data(0).unwrap();
    app.set_new_group_participants(model(vec![self_only]));
    app.set_staged_people(model(Vec::new()));
    assert_label(&app, "Add someone now or later.");
    let scroller = ElementHandle::find_by_element_type_name(&app, "Flickable")
        .next()
        .unwrap();
    let old_height = scroller.size().height;
    app.set_keyboard_height(300.0);
    assert!(scroller.size().height < old_height);
}

#[test]
fn group_settings_fixture_rename_members_dispute_and_add_row() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("group_settings.json");
    assert_label(&app, "Group settings");
    assert_label(&app, "Members (2)");
    assert_label(&app, "Ana (you)");
    assert_label(&app, "Past members");
    assert_label(&app, "Removed");
    assert_label(&app, "Dee Removed");
    assert_label(&app, "Balances are hidden while a conflict is open");

    click(&button(&app, "Rename"));
    assert!(app.get_rename_editor_open());
    assert_eq!(button(&app, "Save").accessible_enabled(), Some(false));
    app.set_rename_draft_value("Apartment".into());
    app.set_settings_can_save_rename(true);
    let renamed = Rc::new(RefCell::new(String::new()));
    let renamed_clone = renamed.clone();
    app.on_rename_submitted(move |id, name| {
        *renamed_clone.borrow_mut() = format!("{id}:{name}");
    });
    click(&button(&app, "Save"));
    assert_eq!(
        &*renamed.borrow(),
        "10000000-0000-0000-0000-000000000001:Apartment"
    );

    click(&button(&app, "Manage Bo"));
    assert_eq!(app.get_sheet(), "member");
    assert_label(&app, "This removes Bo from Lisbon only.");
    assert_label(&app, "Bo is included in an expense in this group.");
    assert_eq!(
        button(&app, "Remove Bo from Lisbon").accessible_enabled(),
        Some(false)
    );
    click(&button(&app, "Close"));
    assert_eq!(app.get_sheet(), "");
    click(&button(&app, "Manage Ana"));
    assert!(
        ElementHandle::find_by_accessible_label(&app, "Remove Ana from Lisbon")
            .next()
            .is_none(),
        "self-removal is omitted rather than disabled"
    );
    click(&button(&app, "Close"));

    click(&button(&app, "Add member"));
    assert_eq!(app.get_sheet(), "add-member");
    assert_label(&app, "Add someone to Lisbon.");
    let added = Rc::new(RefCell::new(String::new()));
    let added_clone = added.clone();
    app.on_add_existing_person(move |id| *added_clone.borrow_mut() = id.to_string());
    click(&button(&app, "Add Jo to Lisbon"));
    assert_eq!(&*added.borrow(), "20000000-0000-0000-0000-000000000003");
    assert_eq!(
        app.get_sheet(),
        "add-member",
        "the row stays open until the core acknowledges the addition"
    );
    click(&last_button(&app, "Close"));

    let reviews = counter();
    app.on_review_clicked(bump(&reviews));
    click(&button(&app, "Review conflict"));
    assert_eq!(reviews.get(), 1);
}

#[test]
fn member_sheet_blocked_and_self_states_are_readable() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let app = fixture("member_sheet_blocked.json");
        assert_label(&app, "Bo");
        assert_label(&app, "Lisbon");
        assert_eq!(
            ElementHandle::find_by_accessible_label(&app, "This removes Bo from Lisbon only.")
                .count(),
            1
        );
        assert_label(&app, "Bo is included in an expense in this group.");
        assert_label(&app, "You'll need to update an unfinished expense.");
        assert_eq!(
            button(&app, "Remove Bo from Lisbon").accessible_enabled(),
            Some(false)
        );
        assert_eq!(button(&app, "Close").accessible_enabled(), Some(true));
        let removals = counter();
        app.on_member_remove_clicked({
            let removals = removals.clone();
            move |_| removals.set(removals.get() + 1)
        });
        click(&button(&app, "Remove Bo from Lisbon"));
        assert_eq!(removals.get(), 0);
    }
    {
        let app = fixture("member_sheet_self.json");
        assert_label(&app, "Ana");
        assert_label(&app, "This removes Ana from Lisbon only.");
        assert!(
            ElementHandle::find_by_accessible_label(&app, "Remove Ana from Lisbon")
                .next()
                .is_none()
        );
        assert_eq!(button(&app, "Close").accessible_enabled(), Some(true));
    }
}

#[test]
fn add_member_sheet_search_empty_editor_and_ack_gated_callbacks() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("add_member_sheet.json");
    assert_label(&app, "Add member");
    assert_label(&app, "Add someone to Lisbon.");
    assert_label(&app, "Search people");
    let added = Rc::new(RefCell::new(String::new()));
    let added_clone = added.clone();
    app.on_add_existing_person(move |id| *added_clone.borrow_mut() = id.to_string());
    click(&button(&app, "Add Jo to Lisbon"));
    assert_eq!(&*added.borrow(), "20000000-0000-0000-0000-000000000003");
    assert_eq!(app.get_sheet(), "add-member");

    click(&button(&app, "New member"));
    assert!(app.get_add_person_editor_open());
    assert_label(&app, "Name");
    assert_label(
        &app,
        "This adds a new person to Lisbon. You can add them to other groups later.",
    );
    assert_eq!(
        last_button(&app, "Add member").accessible_enabled(),
        Some(true),
        "blank submit remains available so core can surface Enter a name."
    );
    app.set_add_person_name("Cy".into());
    app.set_add_person_can_submit(true);
    app.set_add_person_consequence(
        "This adds Cy to Lisbon. You can add them to other groups later.".into(),
    );
    assert_label(
        &app,
        "This adds Cy to Lisbon. You can add them to other groups later.",
    );
    let submitted = Rc::new(RefCell::new(String::new()));
    let submitted_clone = submitted.clone();
    app.on_add_person_submitted(move |name| *submitted_clone.borrow_mut() = name.to_string());
    click(&last_button(&app, "Add member"));
    assert_eq!(&*submitted.borrow(), "Cy");
    assert_eq!(app.get_sheet(), "add-member");

    app.set_add_person_editor_open(false);
    app.set_addable_people(model(Vec::new()));
    app.set_add_person_search("Zo".into());
    app.set_add_person_no_match("No people match \"Zo\".".into());
    assert_label(&app, "No people match \"Zo\".");
    app.set_add_person_search("".into());
    app.set_add_person_no_match("".into());
    app.set_addable_people_count(0);
    assert_label(&app, "Everyone is already in this group.");
}

#[test]
fn groups_sheet_and_empty_home_have_management_actions() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let app = fixture("groups_sheet.json");
        assert_label(&app, "Groups");
        assert_label(&app, "Current group: Lisbon");
        assert_label(&app, "Choose group: Lisbon");
        assert_label(&app, "Ana · Bo · Dec 26, 2026 · 10:00:00 UTC");
        assert_label(&app, "Ana · Dee · Dec 26, 2026 · 11:00:00 UTC");
        let new_groups = counter();
        app.on_new_group_clicked(bump(&new_groups));
        click(&button(&app, "Resume new group"));
        assert_eq!(new_groups.get(), 1);
        assert_eq!(app.get_sheet(), "");
        app.set_sheet("ledger".into());
        let settings = counter();
        app.on_group_settings_clicked(bump(&settings));
        click(&button(&app, "Group settings"));
        assert_eq!(settings.get(), 1);
        app.set_sheet("ledger".into());
        let discards = counter();
        app.on_discard_group_draft(bump(&discards));
        click(&button(&app, "Discard draft"));
        assert_eq!(discards.get(), 1);
    }
    {
        let app = fixture("empty_home.json");
        assert_label(&app, "No groups yet.");
        assert_label(&app, "Create a group to start sharing expenses.");
        for absent in ["Balance header", "Expenses", "Add expense"] {
            assert!(
                ElementHandle::find_by_accessible_label(&app, absent)
                    .next()
                    .is_none(),
                "empty Home must not show {absent}"
            );
        }
        let new_groups = counter();
        app.on_new_group_clicked(bump(&new_groups));
        click(&button(&app, "New group"));
        assert_eq!(new_groups.get(), 1);
        app.set_new_group_action_label("Resume new group".into());
        app.set_has_new_group_draft(true);
        assert_label(&app, "Resume new group");
        assert_label(&app, "Discard draft");
    }
}

#[test]
fn recovery_banner_is_persistent_inside_and_outside_sheets() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("recovery_banner.json");
    let message = "Couldn't save locally — the change wasn't saved. Try again.";
    assert_label(&app, message);
    assert_live_region(&app, message, AccessibleLiveness::Assertive);
    let retries = counter();
    app.on_retry_save(bump(&retries));
    click(&button(&app, "Retry save"));
    assert_eq!(retries.get(), 1);
    let cancels = counter();
    app.on_cancel_save(bump(&cancels));
    click(&button(&app, "Cancel"));
    assert_eq!(cancels.get(), 1);

    app.set_sheet("member".into());
    assert_eq!(
        live_region_count(&app, message, AccessibleLiveness::Assertive),
        1
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&app, "Retry save").count(),
        1,
        "only the matching modal operation is actionable; background controls are hidden"
    );
    click(&button(&app, "Retry save"));
    assert_eq!(retries.get(), 2);
    app.set_sheet("".into());
    assert_label(&app, "Retry save");
    app.set_save_pending(true);
    assert_label(&app, "Saving…");
    assert_live_region(&app, "Saving…", AccessibleLiveness::Polite);
    app.set_sheet("member".into());
    assert_eq!(
        live_region_count(&app, "Saving…", AccessibleLiveness::Polite),
        1
    );
    app.set_sheet("".into());
    app.set_save_pending(false);
    app.set_error_text("Checking whether your change was saved…".into());
    app.set_recovery_retry_label("Retry".into());
    assert_label(&app, "Checking whether your change was saved…");
    assert_label(&app, "Retry");
    app.set_error_text("Saved data changed. Review your changes and try again.".into());
    assert_label(
        &app,
        "Saved data changed. Review your changes and try again.",
    );
}

#[test]
fn shell_group_creation_maps_draft_and_navigates_only_after_ack() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("group-create");
    fixture.dispatch(Event::Navigate(Screen::GroupNew));
    assert_eq!(fixture.app.get_page(), "group-new");
    fixture.dispatch(Event::SetNewGroupName("Third".to_string()));
    fixture.dispatch(Event::StageNewPerson {
        name: "Cy".to_string(),
    });
    assert_eq!(fixture.app.get_new_group_name(), "Third");
    assert_eq!(fixture.app.get_staged_people().row_count(), 1);
    assert_label(
        &fixture.app,
        "Only selected new people are saved when you create the group.",
    );
    let self_option = fixture
        .app
        .get_new_group_participants()
        .iter()
        .find(|participant| participant.is_self)
        .unwrap();
    assert!(self_option.checked);
    assert!(self_option.locked);

    fixture.wire();
    click(&button(&fixture.app, "Create group"));
    assert_eq!(fixture.app.get_page(), "home");
    assert_eq!(fixture.core.borrow().view().screen, Screen::GroupDetail);
    assert_eq!(fixture.app.get_group_title(), "Third");
    assert_eq!(fixture.app.get_staged_people().row_count(), 0);
    assert_eq!(fixture.app.get_toast(), "Third was created.");
    assert_live_region(
        &fixture.app,
        "Third was created.",
        AccessibleLiveness::Polite,
    );
    let group = fixture.core.borrow().view().group.unwrap();
    let names = group
        .participants
        .iter()
        .map(|participant| participant.display_name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"Ana"));
    assert!(names.contains(&"Cy"));
}

#[test]
fn shell_management_inline_inputs_survive_unrelated_renders() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("management-form-context");
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupNew));
    fixture.app.set_new_group_person_editor_open(true);
    fixture.app.set_new_group_person_draft_active(true);
    fixture
        .app
        .invoke_new_group_person_name_changed("Partial".into());
    fixture.dispatch(Event::SetNewGroupName(String::new()));
    assert!(fixture.app.get_has_new_group_draft());
    assert_eq!(fixture.app.get_new_group_action_label(), "Resume new group");
    fixture.dispatch(Event::Navigate(Screen::GroupDetail));
    fixture.app.invoke_new_group_clicked();
    assert_eq!(fixture.core.borrow().view().screen, Screen::GroupNew);
    fixture.dispatch(Event::SetNewGroupName("Draft".to_string()));
    assert_eq!(fixture.app.get_new_group_person_name(), "Partial");

    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    click(&button(&fixture.app, "Rename"));
    fixture.app.invoke_rename_value_changed("First".into());
    assert_eq!(
        fixture.app.get_settings_duplicate_message(),
        "A group named First already exists."
    );
    assert_eq!(
        fixture.app.get_settings_duplicate_open_id(),
        fixture.first_ledger.to_string()
    );
    fixture.app.invoke_rename_value_changed("Renamed".into());
    assert!(fixture.app.get_settings_can_save_rename());
    fixture.dispatch(Event::SetNewGroupName("Unrelated".to_string()));
    assert_eq!(fixture.app.get_rename_draft_value(), "Renamed");
    assert!(fixture.app.get_settings_can_save_rename());

    click(&button(&fixture.app, "Add member"));
    click(&button(&fixture.app, "New member"));
    fixture
        .app
        .invoke_add_person_name_changed("New person".into());
    fixture.dispatch(Event::SetNewGroupName("Again".to_string()));
    assert_eq!(fixture.app.get_add_person_name(), "New person");
    assert!(fixture.app.get_add_person_can_submit());
    assert_eq!(
        fixture.app.get_add_person_consequence(),
        "This adds New person to Second. You can add them to other groups later."
    );
}

#[test]
fn shell_rename_cancel_preserves_input_and_retry_publishes() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("rename-recovery");
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    click(&button(&fixture.app, "Rename"));
    fixture.app.invoke_rename_value_changed("Renamed".into());
    let state_path = fixture.state_path();
    let backup = break_store(&state_path);
    click(&button(&fixture.app, "Save"));
    assert!(fixture.app.get_rename_editor_open());
    assert_eq!(fixture.app.get_rename_draft_value(), "Renamed");
    assert_eq!(fixture.app.get_settings_group_name(), "Second");
    assert!(
        fixture
            .app
            .get_error_text()
            .contains("Couldn't save locally")
    );

    repair_store(&state_path, &backup);
    click(&button(&fixture.app, "Cancel"));
    assert_eq!(
        fixture
            .core
            .borrow()
            .view()
            .management_outcome
            .unwrap()
            .outcome,
        ManagementOutcome::Cancelled
    );
    assert!(fixture.app.get_rename_editor_open());
    assert_eq!(fixture.app.get_rename_draft_value(), "Renamed");
    assert_eq!(fixture.app.get_settings_group_name(), "Second");
    assert!(!fixture.app.get_write_locked());
    click(&button(&fixture.app, "Save"));
    assert!(!fixture.app.get_rename_editor_open());
    assert_eq!(fixture.app.get_settings_group_name(), "Renamed");
    assert_eq!(
        fixture
            .core
            .borrow()
            .view()
            .management_outcome
            .unwrap()
            .outcome,
        ManagementOutcome::Published
    );

    click(&button(&fixture.app, "Rename"));
    fixture.app.invoke_rename_value_changed("Final".into());
    let backup = break_store(&state_path);
    click(&button(&fixture.app, "Save"));
    assert!(fixture.app.get_rename_editor_open());
    repair_store(&state_path, &backup);
    click(&button(&fixture.app, "Retry save"));
    assert!(!fixture.app.get_rename_editor_open());
    assert_eq!(fixture.app.get_settings_group_name(), "Final");
    assert_eq!(fixture.app.get_toast(), "Group renamed to Final.");
}

#[test]
fn shell_membership_add_and_remove_retry_close_on_verified_ack() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("membership-recovery");
    fixture.dispatch(Event::AddEntity {
        display_name: "Cy".to_string(),
    });
    let cy = entity_id(&fixture.core, "Cy");
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupSettings));

    click(&button(&fixture.app, "Add member"));
    fixture.app.invoke_add_person_search_changed("cY".into());
    assert_eq!(fixture.app.get_addable_people().row_count(), 1);
    assert_eq!(
        fixture.app.get_addable_people().row_data(0).unwrap().name,
        "Cy"
    );
    fixture.app.invoke_add_person_search_changed("zz".into());
    assert_eq!(fixture.app.get_addable_people().row_count(), 0);
    assert_eq!(
        fixture.app.get_add_person_no_match(),
        "No people match \"zz\"."
    );
    fixture.app.invoke_add_person_search_changed("".into());
    click(&button(&fixture.app, "Add Cy to Second"));
    assert_eq!(fixture.app.get_sheet(), "");
    assert_eq!(fixture.app.get_focus_target(), cy.to_string());
    assert!(
        fixture
            .core
            .borrow()
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.display_name == "Cy")
    );

    click(&button(&fixture.app, "Add member"));
    click(&button(&fixture.app, "New member"));
    fixture.app.invoke_add_person_name_changed("Dee".into());
    let state_path = fixture.state_path();
    let backup = break_store(&state_path);
    click(&last_button(&fixture.app, "Add member"));
    assert_eq!(fixture.app.get_sheet(), "add-member");
    assert!(fixture.app.get_add_person_editor_open());
    assert!(
        !fixture
            .core
            .borrow()
            .view()
            .entities
            .iter()
            .any(|entity| entity.display_name == "Dee")
    );
    repair_store(&state_path, &backup);
    click(&last_button(&fixture.app, "Retry save"));
    assert_eq!(fixture.app.get_sheet(), "");
    assert!(!fixture.app.get_add_person_editor_open());
    assert_eq!(
        fixture.app.get_focus_target(),
        entity_id(&fixture.core, "Dee").to_string()
    );
    assert_eq!(fixture.app.get_toast(), "Dee was added to Second.");

    click(&button(&fixture.app, "Manage Bo"));
    let backup = break_store(&state_path);
    click(&button(&fixture.app, "Remove Bo from Second"));
    assert_eq!(fixture.app.get_sheet(), "member");
    assert!(
        fixture
            .core
            .borrow()
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.display_name == "Bo")
    );
    repair_store(&state_path, &backup);
    click(&last_button(&fixture.app, "Retry save"));
    assert_eq!(fixture.app.get_sheet(), "");
    assert!(
        !fixture
            .core
            .borrow()
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.display_name == "Bo")
    );
    assert_eq!(fixture.app.get_focus_target(), cy.to_string());
    assert_eq!(fixture.app.get_toast(), "Bo was removed from Second.");
}

#[test]
fn shell_management_form_context_is_scoped_to_group_id() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("management-group-context");
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    click(&button(&fixture.app, "Rename"));
    fixture.app.invoke_rename_value_changed("Renamed".into());
    click(&button(&fixture.app, "Add member"));
    click(&button(&fixture.app, "New member"));
    fixture
        .app
        .invoke_add_person_name_changed("New person".into());
    fixture.app.invoke_add_person_search_changed("New".into());

    fixture.dispatch(Event::SwitchLedger(fixture.first_ledger));
    assert!(!fixture.app.get_rename_draft_active());
    assert_eq!(fixture.app.get_add_person_name(), "");
    assert_eq!(fixture.app.get_add_person_search(), "");

    fixture.dispatch(Event::SwitchLedger(fixture.second_ledger));
    assert!(fixture.app.get_rename_draft_active());
    assert_eq!(fixture.app.get_rename_draft_value(), "Renamed");
    assert_eq!(fixture.app.get_add_person_name(), "New person");
    assert_eq!(fixture.app.get_add_person_search(), "New");
    assert!(fixture.app.get_add_person_editor_open());

    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    assert!(fixture.app.get_rename_editor_open());
    click(&button(&fixture.app, "Add member"));
    assert_eq!(fixture.app.get_sheet(), "add-member");
    assert_eq!(fixture.app.get_add_person_name(), "New person");
    assert!(fixture.app.get_add_person_editor_open());
}

#[test]
fn rename_back_reopens_the_same_unfinished_draft() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("rename-resume");
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    click(&button(&fixture.app, "Rename"));
    fixture
        .app
        .invoke_rename_value_changed("Unfinished name".into());

    assert!(fixture.app.invoke_back_pressed());
    assert!(!fixture.app.get_rename_editor_open());
    assert_eq!(fixture.app.get_rename_draft_value(), "Unfinished name");
    click(&button(&fixture.app, "Rename"));
    assert!(fixture.app.get_rename_editor_open());
    assert_eq!(fixture.app.get_rename_draft_value(), "Unfinished name");
    assert!(fixture.app.get_settings_can_save_rename());
}

#[test]
fn add_existing_preserves_an_unrelated_open_new_person_editor() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("add-existing-preserves-editor");
    fixture.dispatch(Event::AddEntity {
        display_name: "Cy".to_string(),
    });
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    click(&button(&fixture.app, "Add member"));
    click(&button(&fixture.app, "New member"));
    fixture
        .app
        .invoke_add_person_name_changed("Unfinished".into());

    click(&button(&fixture.app, "Add Cy to Second"));
    assert_eq!(fixture.app.get_sheet(), "add-member");
    assert!(fixture.app.get_add_person_editor_open());
    assert_eq!(fixture.app.get_add_person_name(), "Unfinished");
    assert_eq!(fixture.app.get_focus_target(), "add-person-name");
    assert!(
        fixture
            .core
            .borrow()
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.display_name == "Cy")
    );
}

#[test]
fn group_switch_checked_row_is_local_and_verified_switch_resets_home() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("switch-reset");
    fixture.wire();
    fixture.app.set_tab(2);
    fixture.app.set_home_scroll_offset(99.0);

    click(&button(&fixture.app, "Choose group: Second"));
    click(&button(&fixture.app, "Current group: Second"));
    assert_eq!(fixture.app.get_sheet(), "");
    assert_eq!(fixture.app.get_tab(), 2);
    assert_eq!(fixture.app.get_home_scroll_offset(), 99.0);
    assert_eq!(
        fixture.core.borrow().view().group.unwrap().id,
        fixture.second_ledger
    );

    click(&button(&fixture.app, "Choose group: Second"));
    click(&button(&fixture.app, "Choose group: First"));
    assert_eq!(
        fixture.core.borrow().view().group.unwrap().id,
        fixture.first_ledger
    );
    assert_eq!(fixture.app.get_tab(), 0);
    assert_eq!(fixture.app.get_home_scroll_offset(), 0.0);
}

#[test]
fn recovery_retry_is_scoped_to_the_frozen_member_operation() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("scoped-recovery");
    fixture.dispatch(Event::AddEntity {
        display_name: "Cy".to_string(),
    });
    let cy = entity_id(&fixture.core, "Cy");
    fixture.dispatch(Event::AddLedgerParticipant {
        ledger_id: fixture.second_ledger,
        entity_id: cy,
    });
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    click(&button(&fixture.app, "Manage Bo"));
    let state_path = fixture.state_path();
    let backup = break_store(&state_path);
    click(&button(&fixture.app, "Remove Bo from Second"));
    assert!(
        fixture
            .app
            .get_error_text()
            .contains("Couldn't save locally")
    );

    click(&button(&fixture.app, "Close"));
    click(&button(&fixture.app, "Manage Cy"));
    assert!(
        ElementHandle::find_by_accessible_label(&fixture.app, "Retry save")
            .next()
            .is_none(),
        "Cy's sheet must not offer Bo's frozen retry"
    );
    fixture.app.invoke_retry_save();
    assert!(
        fixture
            .core
            .borrow()
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.display_name == "Bo")
    );
    assert!(
        fixture
            .core
            .borrow()
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.display_name == "Cy")
    );

    click(&button(&fixture.app, "Close"));
    click(&button(&fixture.app, "Manage Bo"));
    repair_store(&state_path, &backup);
    click(&button(&fixture.app, "Retry save"));
    assert!(
        !fixture
            .core
            .borrow()
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.display_name == "Bo")
    );
    assert!(
        fixture
            .core
            .borrow()
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.display_name == "Cy")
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

#[test]
fn duplicate_person_offers_select_existing_in_creation_and_settings() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let fixture = ShellFixture::new("duplicate-create");
        fixture.wire();
        fixture.dispatch(Event::Navigate(Screen::GroupNew));
        click(&button(&fixture.app, "New member"));
        fixture
            .app
            .invoke_new_group_person_name_changed("Bo".into());
        assert_eq!(fixture.app.get_new_group_person_match_label(), "Select Bo");
        click(&button(&fixture.app, "Select Bo"));
        assert!(!fixture.app.get_new_group_person_editor_open());
        assert!(
            fixture
                .core
                .borrow()
                .view()
                .group_new
                .participants
                .iter()
                .any(|participant| participant.display_name == "Bo" && participant.checked)
        );
        assert_eq!(fixture.core.borrow().view().entities.len(), 2);
    }
    {
        let fixture = ShellFixture::new("duplicate-settings");
        fixture.dispatch(Event::AddEntity {
            display_name: "Cy".to_string(),
        });
        fixture.wire();
        fixture.dispatch(Event::Navigate(Screen::GroupSettings));
        click(&button(&fixture.app, "Add member"));
        click(&button(&fixture.app, "New member"));
        fixture.app.invoke_add_person_name_changed("Cy".into());
        assert_eq!(fixture.app.get_add_person_match_label(), "Add Cy to Second");
        click(&button(&fixture.app, "Add Cy to Second"));
        assert!(fixture.app.get_add_person_editor_open());
        assert_eq!(fixture.app.get_add_person_name(), "Cy");
        assert!(
            fixture
                .core
                .borrow()
                .view()
                .group_settings
                .members
                .iter()
                .any(|member| member.display_name == "Cy")
        );
    }
}

#[test]
fn blank_submits_surface_all_required_validation_copy() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("blank-validation");
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupNew));
    fixture.app.invoke_create_group_clicked();
    assert_label(&fixture.app, "Enter a group name.");

    click(&button(&fixture.app, "New member"));
    click(&button(&fixture.app, "Add member"));
    assert_label(&fixture.app, "Enter a name.");

    let mut session = Session::default();
    session.selected_entity = Some(Uuid::new_v4());
    session.screen = Screen::GroupNew;
    let model = Model {
        session,
        ..Model::default()
    };
    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    let core = testing::core_with(model);
    let context = testing::form_context();
    let root = std::env::temp_dir().join(format!("borrowchecker-blank-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let storage = testing::storage(root.join("state.json"));
    testing::wire(&app, &core, &storage, &context);
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::SetNewGroupName("Named".to_string()),
        context.as_ref(),
    );
    app.invoke_create_group_clicked();
    assert_label(&app, "Select at least one member.");
}

#[test]
fn removal_warning_is_core_projected_for_blank_rows_in_both_modes() {
    i_slint_backend_testing::init_no_event_loop();
    for mode in [SplitMode::Equal, SplitMode::Custom] {
        let fixture = ShellFixture::new("core-draft-warning");
        fixture.open_editor();
        let bo = entity_id(&fixture.core, "Bo");
        if mode == SplitMode::Custom {
            fixture.dispatch(Event::SetDraftSplitMode(SplitMode::Custom));
            fixture.dispatch(Event::SetCustomShare {
                entity_id: bo,
                input: String::new(),
            });
        }
        fixture.dispatch(Event::Navigate(Screen::GroupSettings));
        let member = fixture
            .core
            .borrow()
            .view()
            .group_settings
            .members
            .iter()
            .find(|member| member.id == bo)
            .unwrap()
            .clone();
        assert_eq!(
            member.draft_warning,
            "You'll need to update an unfinished expense."
        );
        let projected = fixture
            .app
            .get_settings_members()
            .iter()
            .find(|member| member.id == bo.to_string())
            .unwrap();
        assert_eq!(projected.draft_warning, member.draft_warning);
    }
}

#[test]
fn stale_custom_row_remove_refreshes_the_displayed_editor() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("stale-row-refresh");
    fixture.wire();
    fixture.open_editor();
    let bo = entity_id(&fixture.core, "Bo");
    fixture.dispatch(Event::SetDraftSplitMode(SplitMode::Custom));
    fixture.dispatch(Event::SetCustomShare {
        entity_id: bo,
        input: String::new(),
    });
    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    fixture.dispatch(Event::RemoveLedgerParticipant {
        ledger_id: fixture.second_ledger,
        entity_id: bo,
    });
    fixture.dispatch(Event::Navigate(Screen::Editor));

    let stale = fixture
        .app
        .get_custom_shares()
        .iter()
        .find(|share| share.entity_id == bo.to_string())
        .unwrap();
    assert!(!stale.valid);
    assert_eq!(stale.input, "");
    click(&button(&fixture.app, "Remove Bo from the split."));
    assert!(
        fixture
            .app
            .get_custom_shares()
            .iter()
            .all(|share| share.entity_id != bo.to_string()),
        "the displayed rows refresh after explicit stale-row removal"
    );
    assert!(
        fixture
            .core
            .borrow()
            .view()
            .editor
            .custom_shares
            .iter()
            .all(|share| share.entity_id != bo)
    );
}

#[test]
fn initial_loading_modal_sheets_and_ime_back_are_enforced() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let app = fixture("empty_home.json");
        app.set_initial_loading(true);
        assert_label(&app, "Loading…");
        assert!(
            ElementHandle::find_by_accessible_label(&app, "New group")
                .next()
                .is_none(),
            "empty Home must not flash through the initial loading overlay"
        );
        app.set_initial_loading(false);
        assert_label(&app, "New group");
    }
    {
        let app = fixture("editor.json");
        app.set_error_text("Couldn't save locally — the change wasn't saved. Try again.".into());
        app.set_error_retry_visible(true);
        app.set_cancel_save_visible(true);
        app.set_save_pending(true);
        for sheet in ["payer", "mode"] {
            app.set_sheet(sheet.into());
            assert!(
                ElementHandle::find_by_accessible_label(&app, "Retry save")
                    .next()
                    .is_none()
            );
            assert!(
                ElementHandle::find_by_accessible_label(&app, "Saving…")
                    .next()
                    .is_none()
            );
            assert!(
                ElementHandle::find_by_accessible_label(&app, "Cancel")
                    .next()
                    .is_none()
            );
        }
        app.set_sheet("ledger".into());
        assert!(
            ElementHandle::find_by_accessible_label(&app, "Sync")
                .next()
                .is_none(),
            "background controls are not actionable while a sheet is open"
        );
    }
    {
        let app = fixture("member_sheet_blocked.json");
        app.set_keyboard_height(300.0);
        let dismissals = counter();
        app.on_ime_dismiss(bump(&dismissals));
        assert!(app.invoke_back_pressed());
        assert_eq!(app.get_sheet(), "member");
        assert_eq!(app.get_keyboard_height(), 300.0);
        assert!(app.get_ime_back_consumed());
        assert_eq!(dismissals.get(), 1);
        assert!(app.invoke_back_pressed());
        assert_eq!(app.get_sheet(), "");
    }
}

#[test]
fn sheet_dismiss_restores_opener_and_narrow_create_falls_below_form() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let app = fixture("home.json");
        app.set_sheet_opener("group-chooser".into());
        app.set_sheet("ledger".into());
        let generation = app.get_focus_generation();
        app.invoke_close_sheet();
        assert_eq!(app.get_focus_target(), "group-chooser");
        assert_eq!(app.get_focus_generation(), generation + 1);
    }
    {
        let app = fixture("new_group.json");
        app.window().set_size(slint::LogicalSize::new(320.0, 790.0));
        let create = button(&app, "Create group");
        let group_name = ElementHandle::find_by_accessible_label(&app, "Group name")
            .next()
            .unwrap();
        assert!(create.absolute_position().y > group_name.absolute_position().y);
        assert_eq!(
            ElementHandle::find_by_accessible_label(&app, "Create group")
                .filter(|element| element.accessible_role() == Some(AccessibleRole::Button))
                .count(),
            1
        );
        app.window().set_size(slint::LogicalSize::new(420.0, 790.0));
        let create = button(&app, "Create group");
        assert!(create.absolute_position().y < group_name.absolute_position().y);
    }
}

#[test]
fn legacy_empty_home_cta_fab_copy_and_missing_group_action_are_consistent() {
    i_slint_backend_testing::init_no_event_loop();
    let shell = ShellFixture::new("legacy-empty-home");
    shell.wire();
    let mut vm = shell.core.borrow().view();
    let group = vm.group.as_mut().unwrap();
    group.participants.clear();
    group.expenses.clear();
    testing::push(&shell.app, &vm, shell.context.as_ref());
    assert!(!shell.app.get_expense_action_enabled());
    assert_eq!(shell.app.get_empty_expenses_text(), "No expenses yet.");
    assert!(
        ElementHandle::find_by_accessible_label(&shell.app, "Add expense")
            .next()
            .is_none()
    );
    click(&button(&shell.app, "Add member"));
    assert_eq!(shell.app.get_page(), "group-settings");
    assert_eq!(shell.app.get_sheet(), "add-member");

    let app = fixture("group_settings.json");
    app.set_settings_group_id("".into());
    click(&button(&app, "Choose group"));
    assert_eq!(app.get_sheet(), "ledger");
}

#[test]
fn spoken_overflow_self_state_and_single_dispute_action_are_exposed() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let fixture = ShellFixture::new("spoken-overflow");
        let mut vm = fixture.core.borrow().view();
        for (index, name) in ["Cy", "Dee"].into_iter().enumerate() {
            vm.group.as_mut().unwrap().participants.push(EntityVm {
                id: Uuid::new_v4(),
                display_name: name.to_string(),
                removed: false,
                is_selected: false,
                color_index: index as u8,
                action_label: String::new(),
            });
        }
        testing::push(&fixture.app, &vm, fixture.context.as_ref());
        assert_eq!(fixture.app.get_participant_overflow(), "+1");
        assert_eq!(
            fixture.app.get_participant_overflow_label(),
            "1 more member"
        );
        vm.group.as_mut().unwrap().participants.push(EntityVm {
            id: Uuid::new_v4(),
            display_name: "Eli".to_string(),
            removed: false,
            is_selected: false,
            color_index: 3,
            action_label: String::new(),
        });
        testing::push(&fixture.app, &vm, fixture.context.as_ref());
        assert_eq!(fixture.app.get_participant_overflow(), "+2");
        assert_eq!(
            fixture.app.get_participant_overflow_label(),
            "2 more members"
        );
    }
    {
        let app = fixture("group_settings.json");
        assert_eq!(
            button(&app, "Manage Ana").accessible_description(),
            Some("Ana (you)".into())
        );
        assert_eq!(
            ElementHandle::find_by_accessible_label(&app, "Review conflict").count(),
            1
        );
        let self_sheet = fixture("member_sheet_self.json");
        assert!(
            ElementHandle::find_by_accessible_label(&self_sheet, "Ana (you)")
                .any(|element| element.accessible_description() == Some("Ana (you)".into()))
        );
    }
}

#[test]
fn selection_save_error_is_projected_with_retry() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("selection-error-projection");
    let mut vm = fixture.core.borrow().view();
    let message = "Opened First, but couldn't save your selection. Try again.";
    vm.selection_save_error = Some(message.to_string());
    vm.recovery_message = Some(message.to_string());
    vm.recovery_action = Some(borrowchecker_core::RecoveryAction::RetrySave);
    testing::push(&fixture.app, &vm, fixture.context.as_ref());
    assert_eq!(fixture.app.get_selection_save_error(), message);
    assert_eq!(fixture.app.get_error_text(), message);
    assert_label(&fixture.app, "Retry save");
}

#[test]
fn create_group_action_exists_at_width_probe_boundaries() {
    i_slint_backend_testing::init_no_event_loop();
    let app = fixture("new_group.json");
    for width in [359.0, 360.0, 375.0, 390.0, 391.0, 430.0] {
        app.window().set_size(slint::LogicalSize::new(width, 790.0));
        let create_buttons = ElementHandle::find_by_accessible_label(&app, "Create group")
            .filter(|element| element.accessible_role() == Some(AccessibleRole::Button))
            .count();
        assert_eq!(create_buttons, 1, "Create group missing at width {width}");
        let create = button(&app, "Create group");
        let group_name = ElementHandle::find_by_accessible_label(&app, "Group name")
            .next()
            .unwrap();
        if width < 392.0 {
            assert!(
                create.absolute_position().y > group_name.absolute_position().y,
                "Create group must move below the form at width {width}"
            );
        } else {
            assert!(
                create.absolute_position().y < group_name.absolute_position().y,
                "Create group must remain in the header at width {width}"
            );
        }
    }
}

#[test]
fn existing_add_preserves_duplicate_select_existing_action() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("preserve-duplicate-action");
    for name in ["Cy", "Dee"] {
        fixture.dispatch(Event::AddEntity {
            display_name: name.to_string(),
        });
    }
    let dee = entity_id(&fixture.core, "Dee");
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    click(&button(&fixture.app, "Add member"));
    click(&button(&fixture.app, "New member"));
    fixture.app.invoke_add_person_name_changed("Dee".into());
    assert_eq!(
        fixture.app.get_add_person_match_label(),
        "Add Dee to Second"
    );

    click(&button(&fixture.app, "Add Cy to Second"));
    assert!(fixture.app.get_add_person_editor_open());
    assert_eq!(fixture.app.get_add_person_name(), "Dee");
    assert_eq!(fixture.app.get_add_person_match_id(), dee.to_string());
    assert_eq!(
        fixture.app.get_add_person_match_label(),
        "Add Dee to Second"
    );
}

#[test]
fn blank_direct_submit_surfaces_validation() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("blank-direct-validation");
    fixture.wire();
    fixture.dispatch(Event::Navigate(Screen::GroupNew));
    fixture.dispatch(Event::SetNewGroupName(String::new()));
    assert_eq!(
        button(&fixture.app, "Create group").accessible_enabled(),
        Some(false)
    );
    fixture.app.invoke_create_group_clicked();
    assert_label(&fixture.app, "Enter a group name.");

    fixture.dispatch(Event::Navigate(Screen::GroupSettings));
    click(&button(&fixture.app, "Rename"));
    fixture.app.invoke_rename_value_changed("".into());
    assert_eq!(
        button(&fixture.app, "Save").accessible_enabled(),
        Some(false)
    );
    fixture
        .app
        .invoke_rename_submitted(fixture.second_ledger.to_string().into(), "".into());
    assert_label(&fixture.app, "Enter a group name.");
}

#[test]
fn draft_repairs_in_either_mode_submit_without_deadlock() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let fixture = ShellFixture::new("equal-mode-repair");
        fixture.wire();
        fixture.open_editor();
        let bo = entity_id(&fixture.core, "Bo");
        fixture.dispatch(Event::Navigate(Screen::GroupSettings));
        fixture.dispatch(Event::RemoveLedgerParticipant {
            ledger_id: fixture.second_ledger,
            entity_id: bo,
        });
        fixture.dispatch(Event::Navigate(Screen::Editor));
        let impacted = button(&fixture.app, "Bo");
        assert_eq!(
            impacted.accessible_description(),
            Some("Bo is no longer in this group. Review the split before saving.".into())
        );
        assert_eq!(impacted.accessible_enabled(), Some(true));

        fixture.app.invoke_change_mode(false);
        assert!(!fixture.app.get_equal_split());
        assert!(!fixture.app.get_save_enabled());
        fixture.app.invoke_change_mode(true);
        assert!(fixture.app.get_equal_split());
        assert!(!fixture.app.get_save_enabled());
        click(&button(&fixture.app, "Bo"));
        assert!(fixture.core.borrow().view().editor.draft_impacts.is_empty());
        assert!(fixture.app.get_save_enabled());
        click(&button(&fixture.app, "Save"));
        let group = fixture.core.borrow().view().group.unwrap();
        assert_eq!(group.expenses.len(), 1);
        assert!(group.expenses[0].meta.contains("Ana paid"));
    }
    {
        let fixture = ShellFixture::new("custom-mode-repair");
        fixture.wire();
        fixture.open_editor();
        let ana = entity_id(&fixture.core, "Ana");
        let bo = entity_id(&fixture.core, "Bo");
        fixture.dispatch(Event::SetDraftSplitMode(SplitMode::Custom));
        fixture.dispatch(Event::SetCustomShare {
            entity_id: bo,
            input: String::new(),
        });
        fixture.dispatch(Event::Navigate(Screen::GroupSettings));
        fixture.dispatch(Event::RemoveLedgerParticipant {
            ledger_id: fixture.second_ledger,
            entity_id: bo,
        });
        fixture.dispatch(Event::Navigate(Screen::Editor));
        assert!(!fixture.app.get_equal_split());
        assert!(!fixture.app.get_save_enabled());
        fixture.app.invoke_change_mode(true);
        assert!(fixture.app.get_equal_split());
        assert!(!fixture.app.get_save_enabled());
        fixture.app.invoke_change_mode(false);
        assert!(!fixture.app.get_equal_split());

        click(&button(&fixture.app, "Remove Bo from the split."));
        assert!(fixture.core.borrow().view().editor.draft_impacts.is_empty());
        fixture
            .app
            .invoke_custom_share_changed(ana.to_string().into(), "12".into());
        assert!(fixture.app.get_save_enabled());
        click(&button(&fixture.app, "Save"));
        let group = fixture.core.borrow().view().group.unwrap();
        assert_eq!(group.expenses.len(), 1);
        assert!(group.expenses[0].meta.contains("Ana paid"));
    }
}

#[test]
fn shell_keep_own_version_clears_home_conflict_banner() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = ShellFixture::new("keep-own-clears-banner");
    fixture.open_editor();
    fixture.dispatch(Event::SubmitExpense);
    fixture.dispatch(Event::InjectTestDispute);
    fixture.wire();
    assert_eq!(fixture.app.get_disputes().row_count(), 1);
    assert!(fixture.app.get_disputed());
    assert_eq!(fixture.app.get_page(), "review");

    // Tap the first choice row (the user's own version), then "Keep this version".
    let own_label = fixture.app.get_review_disputes().row_data(0).unwrap().choices
        .row_data(0)
        .unwrap()
        .accessible_label;
    let row = ElementHandle::find_by_accessible_label(&fixture.app, own_label.as_str())
        .find(|element| element.accessible_role() == Some(AccessibleRole::RadioButton))
        .expect("own version choice row");
    click(&row);
    let selected = fixture.app.get_review_disputes().row_data(0).unwrap().selected;
    assert!(!selected.is_empty(), "row click must select the version");
    click(&button(&fixture.app, "Keep this version"));

    // The acknowledged Keep must clear the conflict everywhere on home.
    let vm = fixture.core.borrow().view();
    assert!(vm.disputes.is_empty(), "VM disputes must clear after Keep ack");
    assert_eq!(vm.screen, Screen::GroupDetail);
    assert!(!fixture.app.get_disputed(), "disputed flag must clear");
    assert_eq!(fixture.app.get_disputes().row_count(), 0);
    assert_eq!(fixture.app.get_page(), "home");
    assert!(!vm.group.unwrap().disputed, "group must not be flagged disputed");
}
