//! Shared fixture-mapping support for the UI tests and the capture example.
//!
//! Included via `#[path]` so Cargo does not treat this file as its own
//! integration test.

use std::path::Path;

use borrowchecker_slint::{
    ActivityItem, AppWindow, BalanceAmountItem, BalanceItem, ChoiceItem, CustomShareItem,
    DisputeItem, EntityItem, ExpenseItem, HeaderLineItem, ImportMapRow, LedgerItem,
    NewGroupParticipantItem, ParticipantItem, RecordedPaymentItem, SettingsMemberItem,
    SettlementPlanErrorItem, SettlementTransferItem, SplitRowItem, StagedPersonItem,
};
use serde_json::Value;
use slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, VecModel};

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

/// Raw cents as a string, matching the string-typed model field (core amounts
/// are i64 and exceed Slint's i32 int). Accepts a JSON string (canonical) or a
/// number, which is formatted without decimals.
fn cents_text(value: &Value, key: &str) -> SharedString {
    match at(value, key) {
        Value::String(s) => SharedString::from(s.as_str()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                SharedString::from(i.to_string())
            } else if let Some(u) = n.as_u64() {
                SharedString::from(u.to_string())
            } else {
                SharedString::from(n.as_f64().unwrap_or(0.0).to_string())
            }
        }
        _ => SharedString::from(""),
    }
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

pub(super) fn model<T: Clone + 'static>(values: Vec<T>) -> ModelRc<T> {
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

fn import_map_row(value: &Value) -> ImportMapRow {
    let csv_name = text(value, "csv-name");
    let member_name = text(value, "member-name");
    let assigned = boolean(value, "assigned");
    let involved = if at(value, "involved").is_null() {
        true
    } else {
        boolean(value, "involved")
    };
    ImportMapRow {
        index: int(value, "index"),
        column: text(value, "column"),
        csv_name: csv_name.clone(),
        involved,
        member_name: member_name.clone(),
        initial: text(value, "initial"),
        avatar_color: color(value),
        assigned,
        accessible_label: text_or(
            value,
            "accessible-label",
            if !involved {
                format!(
                    "Column {}: {} — not in any expense, skipped",
                    text(value, "column"),
                    csv_name
                )
            } else if assigned {
                format!(
                    "Column {}: {} is {}",
                    text(value, "column"),
                    csv_name,
                    member_name
                )
            } else {
                format!(
                    "Column {}: {} — choose member",
                    text(value, "column"),
                    csv_name
                )
            },
        ),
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
    let paid_text = text(value, "paid_text");
    let position_label = text(value, "position_label");
    let position_amount = text(value, "position_amount");
    // Accept either an explicit integer direction or a kind string
    // ("lent"/"owe"/"uninvolved"/"no-net-change") and derive the direction.
    let position_direction = if at(value, "position_direction").is_null() {
        match text(value, "position_kind").as_str() {
            "lent" => 1,
            "owe" => -1,
            _ => 0,
        }
    } else {
        int(value, "position_direction")
    };
    let has_position = if at(value, "has_position").is_null() {
        // Default: a position exists when a label, amount, or kind is provided.
        !position_label.is_empty()
            || !position_amount.is_empty()
            || !text(value, "position_kind").is_empty()
    } else {
        boolean(value, "has_position")
    };
    ExpenseItem {
        version: text(value, "version"),
        month: text(value, "month"),
        date: if value.get("day").is_some() {
            text(value, "day")
        } else {
            text(value, "date")
        },
        description: description.clone(),
        paid_text: paid_text.clone(),
        tracked_text: text(value, "tracked_text"),
        has_position,
        position_label: position_label.clone(),
        position_amount: position_amount.clone(),
        position_direction,
        accessible_label: text_or(
            value,
            "accessible_label",
            format!("Edit {description}. {paid_text}."),
        ),
    }
}

fn balance(value: &Value) -> BalanceItem {
    // Fixture format: either the new per-person shape ("amounts": [{amount,
    // direction}], "estimated_total") or the legacy single "amount"/
    // "direction" pair, which maps to one amount line.
    let amounts = if value.get("amounts").is_some() {
        items(value, "amounts")
            .iter()
            .map(|item| BalanceAmountItem {
                amount: text(item, "amount"),
                direction: int(item, "direction"),
            })
            .collect::<Vec<_>>()
    } else {
        vec![BalanceAmountItem {
            amount: text(value, "amount"),
            direction: int(value, "direction"),
        }]
    };
    BalanceItem {
        person: text(value, "person"),
        amounts: model(amounts),
        estimated_total: text(value, "estimated_total"),
        avatar_color: color(value),
        initial: text(value, "initial"),
    }
}

fn settlement_transfer(value: &Value) -> SettlementTransferItem {
    let from_name = text(value, "from_name");
    let to_name = text(value, "to_name");
    let direction_text = text_or(
        value,
        "direction_text",
        format!("{from_name} owes {to_name}"),
    );
    let amount_text = text(value, "amount_text");
    let currency = text(value, "currency");
    SettlementTransferItem {
        from_id: text(value, "from_id"),
        to_id: text(value, "to_id"),
        amount_cents: cents_text(value, "amount_cents"),
        from_name: from_name.clone(),
        to_name: to_name.clone(),
        direction_text: direction_text.clone(),
        direction: int(value, "direction"),
        avatar_initial: text_or(
            value,
            "avatar_initial",
            from_name
                .chars()
                .next()
                .map(|c| c.to_uppercase().collect::<String>())
                .unwrap_or_default(),
        ),
        avatar_color_index: int(value, "avatar_color_index"),
        amount_text: amount_text.clone(),
        currency: currency.clone(),
        accessible_label: text_or(
            value,
            "accessible_label",
            format!("Record payment: {direction_text} {amount_text} {currency}"),
        ),
    }
}

fn recorded_payment(value: &Value) -> RecordedPaymentItem {
    let payer_name = text(value, "payer_name");
    let receiver_name = text(value, "receiver_name");
    let amount_text = text(value, "amount_text");
    let currency = text(value, "currency");
    RecordedPaymentItem {
        payer_name: payer_name.clone(),
        receiver_name: receiver_name.clone(),
        amount_text: amount_text.clone(),
        currency: currency.clone(),
        accessible_label: text_or(
            value,
            "accessible_label",
            format!("{payer_name} paid {receiver_name} {amount_text} {currency}"),
        ),
    }
}

fn settlement_plan_error(value: &Value) -> SettlementPlanErrorItem {
    SettlementPlanErrorItem {
        currency: text(value, "currency"),
        message: text(value, "message"),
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
    }
}

fn choice(value: &Value) -> ChoiceItem {
    let author = text(value, "author");
    let time = text(value, "time");
    let summary = text(value, "summary");
    let amount = text(value, "amount");
    let is_deleted = boolean(value, "is_deleted");
    let meta_label = text_or(value, "meta_label", format!("{author}, {time}"));
    let default_label = if is_deleted {
        format!("{meta_label}, {summary}")
    } else {
        format!("{meta_label}, {summary}, {amount}")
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

fn split_row(value: &Value) -> SplitRowItem {
    let name = text(value, "name");
    SplitRowItem {
        entity_id: text(value, "entity_id"),
        name: name.clone(),
        initial: text_or(
            value,
            "initial",
            name.chars().next().unwrap_or('?').to_string(),
        ),
        avatar_color: color(value),
        included: if at(value, "included").is_null() {
            true
        } else {
            boolean(value, "included")
        },
        computed_text: text(value, "computed_text"),
        input: text(value, "input"),
        input_visible: boolean(value, "input_visible"),
        field_label: text(value, "field_label"),
        placeholder: text(value, "placeholder"),
        error_text: text(value, "error_text"),
        valid: if at(value, "valid").is_null() {
            true
        } else {
            boolean(value, "valid")
        },
        impact: text(value, "impact"),
        remove_label: text(value, "remove_label"),
        previous_share_text: text(value, "previous_share_text"),
        accessible_label: text_or(value, "accessible_label", name.to_string()),
    }
}

pub(super) fn fixture(name: &str) -> AppWindow {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let value: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let initial_sheet = text(&value, "sheet");
    let app = AppWindow::new().unwrap();
    // The scan button's visibility comes from the real capture gate, so
    // captures show what the app actually renders on this host (a desktop
    // capture backend exists on macOS/Linux; none on other platforms)
    // instead of a fixture-forced value.
    app.set_scan_available(borrowchecker_slint::scan::capture_available());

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
    if value.get("balance-lines").is_some() {
        app.set_balance_lines(model(
            items(&value, "balance-lines")
                .iter()
                .map(|item| HeaderLineItem {
                    text: text(item, "text"),
                    direction: int(item, "direction"),
                })
                .collect(),
        ));
    }
    string_property!("fx-rates-date", set_fx_rates_date);
    string_property!("fx-rates-note", set_fx_rates_note);
    string_property!("form-description", set_form_description);
    string_property!("form-amount", set_form_amount);
    string_property!("form-currency", set_form_currency);
    if value.get("form-currencies").is_some() {
        app.set_form_currencies(model(
            items(&value, "form-currencies")
                .iter()
                .map(|item| SharedString::from(item.as_str().unwrap_or_default()))
                .collect::<Vec<_>>(),
        ));
    }
    string_property!("form-payer", set_form_payer);
    string_property!("form-payer-id", set_form_payer_id);
    string_property!("selected-member-id", set_selected_member_id);
    string_property!("editing-version", set_editing_version);
    string_property!("save-hint", set_save_hint);
    string_property!("editor-error", set_editor_error);
    string_property!("split-summary", set_split_summary);
    bool_property!("equal-preview-visible", set_equal_preview_visible);
    string_property!("remainder-text", set_remainder_text);
    string_property!("custom-share-hint", set_custom_share_hint);
    string_property!("last-event", set_last_event);
    string_property!("toast", set_toast);
    string_property!("new-member-name", set_new_member_name);
    string_property!("onboarding-title", set_onboarding_title);
    string_property!("onboarding-subtitle", set_onboarding_subtitle);
    string_property!(
        "onboarding-existing-heading",
        set_onboarding_existing_heading
    );
    string_property!("onboarding-action-label", set_onboarding_action_label);
    int_property!("tab", set_tab);
    int_property!("pending", set_pending);
    int_property!("balance-direction", set_balance_direction);
    bool_property!("loading-ledger", set_loading_ledger);
    bool_property!("has-group", set_has_group);
    bool_property!("disputed", set_disputed);
    bool_property!("can-resume-draft", set_can_resume_draft);
    bool_property!("editing", set_editing);
    bool_property!("equal-split", set_equal_split);
    string_property!("split-mode", set_split_mode);
    bool_property!("empty-split", set_empty_split);
    bool_property!("save-enabled", set_save_enabled);
    bool_property!("remainder-ok", set_remainder_ok);
    bool_property!("preview-valid", set_preview_valid);
    bool_property!("assigned-ok", set_assigned_ok);
    bool_property!("debug", set_debug);
    bool_property!("reduced-motion", set_reduced_motion);
    bool_property!("syncing", set_syncing);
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
    string_property!("focus-target", set_focus_target);
    int_property!("focus-generation", set_focus_generation);
    string_property!("sheet-opener", set_sheet_opener);
    string_property!("import-csv-path", set_import_csv_path);
    string_property!("import-error", set_import_error);
    string_property!("import-title", set_import_title);
    string_property!("import-pick-title", set_import_pick_title);
    string_property!("import-count-label", set_import_count_label);
    bool_property!("import-all-assigned", set_import_all_assigned);
    if value.get("import-map-rows").is_some() {
        app.set_import_map_rows(model(
            items(&value, "import-map-rows")
                .iter()
                .map(import_map_row)
                .collect(),
        ));
    }
    if value.get("import-pick-options").is_some() {
        app.set_import_pick_options(model(
            items(&value, "import-pick-options")
                .iter()
                .map(participant)
                .collect(),
        ));
    }
    string_property!("amount-field-label", set_amount_field_label);
    string_property!("payer-button-label", set_payer_button_label);
    string_property!("split-mode-button-label", set_split_mode_button_label);
    string_property!(
        "editor-split-accessible-label",
        set_editor_split_accessible_label
    );
    string_property!("split-mode-equal-label", set_split_mode_equal_label);
    string_property!("split-mode-custom-label", set_split_mode_custom_label);
    string_property!("split-mode-remainder-label", set_split_mode_remainder_label);
    string_property!("editor-split-equal-label", set_editor_split_equal_label);
    string_property!("editor-split-custom-label", set_editor_split_custom_label);
    string_property!(
        "editor-split-remainder-label",
        set_editor_split_remainder_label
    );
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
    string_property!("settings-home-currency", set_settings_home_currency);
    if value.get("settings-currencies").is_some() {
        app.set_settings_currencies(model(
            items(&value, "settings-currencies")
                .iter()
                .map(|item| SharedString::from(item.as_str().unwrap_or_default()))
                .collect::<Vec<_>>(),
        ));
    }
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
    bool_property!("settlement-plan-requested", set_settlement_plan_requested);
    bool_property!("has-settlement-plan", set_has_settlement_plan);
    if value.get("transfers").is_some() {
        app.set_settlement_transfers(model(
            items(&value, "transfers")
                .iter()
                .map(settlement_transfer)
                .collect(),
        ));
    }
    if value.get("settlement-plan-errors").is_some() {
        app.set_settlement_plan_errors(model(
            items(&value, "settlement-plan-errors")
                .iter()
                .map(settlement_plan_error)
                .collect(),
        ));
    }
    if value.get("recorded").is_some() {
        app.set_recorded_payments(model(
            items(&value, "recorded")
                .iter()
                .map(recorded_payment)
                .collect(),
        ));
    }
    // The record-payment sheet draft maps onto the flat settle-* props.
    // "accessible_label" is accepted and ignored: the sheet's accessible
    // label is its title ("Record payment").
    if let Some(settle) = value.get("record-payment") {
        app.set_settle_payer_name(text(settle, "payer_name"));
        app.set_settle_payer_initial(text(settle, "payer_initial"));
        app.set_settle_payer_color_index(int(settle, "payer_color_index"));
        app.set_settle_receiver_name(text(settle, "receiver_name"));
        app.set_settle_receiver_initial(text(settle, "receiver_initial"));
        app.set_settle_receiver_color_index(int(settle, "receiver_color_index"));
        app.set_settle_direction_text(text(settle, "direction_text"));
        app.set_settle_currency(text(settle, "currency"));
        app.set_settle_open_amount_text(text(settle, "open_amount_text"));
        app.set_settle_amount_text(text(settle, "amount_input"));
        app.set_settle_remaining_text(text(settle, "remaining_text"));
        app.set_settle_error(text(settle, "error_text"));
        app.set_settle_blocked(boolean(settle, "blocked"));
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
    if value.get("split-pills").is_some() {
        app.set_split_pills(model(
            items(&value, "split-pills")
                .iter()
                .map(participant)
                .collect(),
        ));
    } else if value.get("equal-participants").is_some() {
        // Default: pills mirror the equal-participant list (Equal mode).
        // Custom/Remainder fixtures that need participation derived from
        // share inputs carry an explicit "split-pills" array.
        let participants = app.get_equal_participants();
        let mut pills = Vec::new();
        for index in 0..participants.row_count() {
            if let Some(pill) = participants.row_data(index) {
                pills.push(pill);
            }
        }
        app.set_split_pills(model(pills));
    }
    bool_property!("split-screen-open", set_split_screen_open);
    if value.get("custom-shares").is_some() {
        app.set_custom_shares(model(
            items(&value, "custom-shares")
                .iter()
                .map(custom_share)
                .collect(),
        ));
    }
    if value.get("split-rows").is_some() {
        app.set_split_rows(model(
            items(&value, "split-rows").iter().map(split_row).collect(),
        ));
    }
    string_property!("split-context-description", set_split_context_description);
    string_property!("split-context-total", set_split_context_total);
    string_property!("split-custom-tab-target", set_split_custom_tab_target);
    bool_property!("split-switch-visible", set_split_switch_visible);
    bool_property!("split-switch-on", set_split_switch_on);
    string_property!("split-transition-notice", set_split_transition_notice);
    string_property!("split-footer-title", set_split_footer_title);
    string_property!("split-footer-detail", set_split_footer_detail);
    bool_property!("split-footer-ok", set_split_footer_ok);
    string_property!("split-form-summary-title", set_split_form_summary_title);
    string_property!("split-form-summary-detail", set_split_form_summary_detail);
    if value.get("amount-field-label").is_none() {
        app.set_amount_field_label(SharedString::from("Amount"));
    }
    if value.get("payer-button-label").is_none() {
        app.set_payer_button_label(SharedString::from(format!(
            "Paid by {}",
            app.get_form_payer()
        )));
    }
    let split_name = match app.get_split_mode().as_str() {
        "remainder" => "remainder",
        "custom" => "custom",
        _ => "equally",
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
    if value.get("split-mode-remainder-label").is_none() {
        app.set_split_mode_remainder_label("and split remainder".into());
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
    if value.get("editor-split-remainder-label").is_none() {
        app.set_editor_split_remainder_label(SharedString::from(format!(
            "Paid by {} and split remainder",
            app.get_form_payer()
        )));
    }
    if value.get("pending-label").is_none() {
        let pending = app.get_pending();
        app.set_pending_label(SharedString::from(format!(
            "{} unsynced {}",
            pending,
            if pending == 1 { "change" } else { "changes" }
        )));
    }
    app.on_repository_auth(borrowchecker_slint::repository_auth);
    string_property!("setup-backend", set_setup_backend);
    string_property!("setup-remote-url", set_setup_remote_url);
    bool_property!("has-storage", set_has_storage);
    if app.get_has_storage() || value.get("invite").is_some() {
        app.set_setup_return_page("home".into());
    }
    bool_property!("remove-storage-armed", set_remove_storage_armed);
    if value.get("window-width").is_some() || value.get("window-height").is_some() {
        let width = float(&value, "window-width");
        let height = float(&value, "window-height");
        app.window()
            .set_size(slint::WindowSize::Logical(slint::LogicalSize {
                width: if width > 0.0 { width } else { 420.0 },
                height: if height > 0.0 { height } else { 790.0 },
            }));
    }
    // Storage invitation export: an "invite" object runs the real invitation
    // codec (app-state → payload → QR path) so captures exercise the same
    // pipeline as the app instead of a hand-written image.
    if let Some(invite) = value.get("invite") {
        let remote_url = text(invite, "remote_url");
        let mut setup = serde_json::json!({ "remote_url": remote_url.as_str() });
        if let Some(token) = invite.get("https_token").and_then(|v| v.as_str()) {
            setup["credentials"] = serde_json::json!({ "https_token": token });
        }
        let app_state = borrowchecker_slint::config::backend_config_from_setup("git", &setup)
            .expect("fixture invite app-state");
        let payload = borrowchecker_slint::invitation::encode_invitation(&app_state)
            .expect("fixture invite payload");
        let qr = borrowchecker_slint::invitation::render_qr_path(&payload)
            .expect("fixture invite QR path");
        app.set_invite_available(true);
        app.set_invite_remote_label(SharedString::from(
            borrowchecker_core::logfmt::scrub_url_userinfo(remote_url.as_str()),
        ));
        if boolean(invite, "show_qr") {
            app.set_invite_qr_commands(SharedString::from(qr.commands));
            app.set_invite_qr_viewbox(qr.viewbox);
            app.set_invite_qr_visible(true);
        }
    }
    // Storage invitation import: a "scan" object renders a real invitation
    // payload into a grayscale frame — the same pixels a camera sees pointing
    // at the invite QR — and shows the scan overlay with it, so captures
    // exercise the same pipeline as the app instead of a hand-written image.
    if let Some(scan) = value.get("scan") {
        let remote_url = text(scan, "remote_url");
        let mut setup = serde_json::json!({ "remote_url": remote_url.as_str() });
        if let Some(token) = scan.get("https_token").and_then(|v| v.as_str()) {
            setup["credentials"] = serde_json::json!({ "https_token": token });
        }
        let app_state = borrowchecker_slint::config::backend_config_from_setup("git", &setup)
            .expect("fixture scan app-state");
        let payload = borrowchecker_slint::invitation::encode_invitation(&app_state)
            .expect("fixture scan payload");
        let frame = borrowchecker_slint::scan::render_qr_gray_for_test(&payload, 6);
        app.set_scan_status(text(scan, "status"));
        if boolean(scan, "active") {
            app.set_scan_frame(borrowchecker_slint::testing::scan_frame_image(&frame));
            app.set_scan_active(true);
        }
    }
    app.show().unwrap();
    if !initial_sheet.is_empty() {
        app.set_sheet(initial_sheet);
    }
    app
}
