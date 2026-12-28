#![cfg(debug_assertions)]

//! Headless fixture and shell regression tests for the PoC-derived UI.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use borrowchecker_core::domain::Screen;
use borrowchecker_core::{ChoiceVm, DisputeVm, Event, HeaderKind, Model, SaveState};
use borrowchecker_slint::SharedStorage;
use borrowchecker_slint::testing;
use borrowchecker_slint::{
    ActivityItem, AppWindow, BalanceItem, ChoiceItem, CustomShareItem, DisputeItem, EntityItem,
    ExpenseItem, FormContext, LedgerItem, NewGroupParticipantItem, ParticipantItem,
    SettingsMemberItem, SettlementTransferItem, SharedCore, SplitSegment, StagedPersonItem,
};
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
    string_property!("sync-error-text", set_sync_error_text);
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
    string_property!("new-group-creator-name", set_new_group_creator_name);
    string_property!("new-group-creator-error", set_new_group_creator_error);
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

// ---------------------------------------------------------------------------
// Fixture-driven tests (properties set directly; no core involved)
// ---------------------------------------------------------------------------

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
    assert_label(&app, "Display name");
    // Only the highest-priority error banner is shown at a time: with
    // error-text set, the load/ledger banners and their retry buttons are
    // suppressed, so a single banner never pushes the app bar away.
    assert_label(
        &app,
        "Couldn't save locally — the change wasn't saved. Try again.",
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

    // Start a sync attempt without letting the fixture shell auto-run it:
    // the local JSON backend's sync always succeeds, and the shell answers
    // Effect::Sync immediately, which would clear the in-flight flag before
    // the failed report below arrives. With no backend in the shared slot,
    // dispatch only runs the core reducer (which records the attempt and
    // clears any previous sync_error) and drops the Sync effect.
    let backend = fixture.storage.borrow().clone();
    *fixture.storage.borrow_mut() = None;
    fixture.dispatch(Event::Sync);
    *fixture.storage.borrow_mut() = backend;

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
    // The shell runs the local JSON sync here; it succeeds and reports back
    // with no error, so the cleared state is what gets rendered.
    fixture.dispatch(Event::Sync);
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
