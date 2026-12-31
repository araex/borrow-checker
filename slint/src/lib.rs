//! Slint shell for BorrowChecker.
//!
//! The UI is a port of the PoC Home/Editor/Review screens. The Crux core owns
//! navigation, drafts, accounting, and every formatted display string; this
//! shell only maps its ViewModel and executes effects.

slint::include_modules!();

pub mod config;
mod csv_import;
pub mod invitation;
mod logging;
mod persist;
pub mod scan;
pub mod secret_store;

#[cfg(target_os = "android")]
mod android_jni;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;

use borrowchecker_core::domain::{Screen, SplitMode};
use borrowchecker_core::{
    BalanceDirection, BorrowChecker, Effect, Event, GroupSettingsMemberVm, GroupSummaryVm,
    HeaderKind, ManagementOperationKind, ManagementOutcome, ManagementOutcomeVm, MemberVm,
    RecoveryAction, SaveFailure, SaveOutcome, SaveState, StagedPersonVm, ViewModel,
};
use borrowchecker_storage::{LookupOutcome, Storage, StorageError};

/// Fetch the daily FX rate table for one base currency from
/// exchangerate-api.com — the provider the pre-rewrite PoC used (user
/// decision 2026-12-28, after frankfurter rates never appeared on device).
/// One call returns the full table for the base. Blocking on the dispatch
/// path like the existing git sync, with a global timeout so the UI cannot
/// hang indefinitely; async fetch is follow-up work. Failures are reported
/// to the core, never cached (fx-multi-currency design D8/D9).
///
/// Endpoint: api.exchangerate-api.com/v4/latest/{base}. The response carries
/// the same `date` + `rates` shape as the previous provider, so the parser
/// below is unchanged. Returns (rate date, rates as decimal strings
/// per 1 unit of base, error).
fn fetch_fx_rates(base: &str) -> (String, Vec<(String, String)>, Option<String>) {
    let url = format!("https://api.exchangerate-api.com/v4/latest/{base}");
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let fail = |error: String| (String::new(), Vec::new(), Some(error));
    let mut response = match agent.get(&url).call() {
        Ok(response) => response,
        Err(error) => {
            return fail(format!("Exchange rates unavailable: {error}"));
        }
    };
    if response.status() != 200 {
        return fail(format!(
            "Exchange rates unavailable: provider returned HTTP {}",
            response.status()
        ));
    }
    let json: serde_json::Value = match response.body_mut().read_json() {
        Ok(json) => json,
        Err(error) => {
            return fail(format!("Couldn't read exchange rates: {error}"));
        }
    };
    let date = json["date"].as_str().unwrap_or_default().to_string();
    let rates: Vec<(String, String)> = json["rates"]
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter_map(|(currency, rate)| {
                    // The shortest round-trip decimal of the provider's
                    // number; the core re-parses it as an exact decimal and
                    // freezes whatever the user confirms.
                    rate.as_f64()
                        .map(|rate| (currency.clone(), rate.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    if rates.is_empty() {
        return fail("Exchange rates unavailable: empty rate table".to_string());
    }
    (date, rates, None)
}
// Only used by the debug-only `testing` module below.
#[cfg(debug_assertions)]
use borrowchecker_storage_json::JsonFile;
use crux_core::Core;
use slint::Model as _;
use uuid::Uuid;

#[doc(hidden)]
pub type SharedCore = Rc<RefCell<Core<BorrowChecker>>>;
/// The shell's storage slot: empty until the backend-setup flow opens one.
#[doc(hidden)]
pub type SharedStorage = Rc<RefCell<Option<Arc<dyn Storage>>>>;
#[derive(Clone, Default)]
struct ManagementFormState {
    rename_value: String,
    rename_active: bool,
    rename_editor_open: bool,
    add_person_name: String,
    add_person_search: String,
    add_person_editor_open: bool,
}

#[doc(hidden)]
pub struct FormContext {
    page: String,
    editing: String,
    equal_split: bool,
    split_mode: String,
    recovery_toast: Option<String>,
    /// Shell-side flag: a sync failed with `RemoteUninitialized` on an
    /// established store, so the in-app recovery action (the explicit
    /// dataset initializer) is offered in the UI.
    remote_recovery: bool,
    management: HashMap<String, ManagementFormState>,
    group_id: String,
    custom_rows: Vec<String>,
    /// Set when a close path (Back from the split screen) must force a full
    /// raw-editor refresh even though page/mode/row IDs stayed unchanged.
    force_raw_editor: bool,
    handled_management_outcome: Option<Uuid>,
    /// Stable identity of the open record-payment draft, recorded by the
    /// transfer-row callback from the OpenSettle arguments (from_id/to_id/
    /// currency/open cents) — never display names, which are not unique, so
    /// two same-named pairs can never share a key. Cleared when the draft
    /// closes.
    settle_open_key: String,
    /// The draft identity the amount input's raw text was last synced to: the
    /// input is rewritten only when this differs from `settle_open_key`, so
    /// typing never fights the render loop over the caret.
    settle_draft_key: String,
    /// Shell-side Splitwise import error (file unreadable), shown in the
    /// import sheet alongside the core's validation errors.
    import_file_error: Option<String>,
    /// Pending auto-dismiss of the toast shown for `Effect::Notify`.
    /// Dropping the handle cancels the timer, so a newer toast simply
    /// replaces the entry.
    toast_timer: Option<slint::Timer>,
    /// In-flight sync worker state, per app instance (not a global): the
    /// worker sends its outcome into `sync_outcome_rx` and the UI thread
    /// drains it in [`drain_sync_outcomes`]. Keeping this on the form
    /// context means parallel tests/windows can never drain each other's
    /// outcomes.
    sync_outcome_rx: Option<std::sync::mpsc::Receiver<SyncOutcome>>,
    sync_worker: Option<std::thread::JoinHandle<()>>,
}

impl FormContext {
    fn initial() -> Self {
        Self {
            page: "onboarding".to_string(),
            editing: String::new(),
            equal_split: true,
            split_mode: "equal".to_string(),
            recovery_toast: None,
            remote_recovery: false,
            management: HashMap::new(),
            group_id: String::new(),
            custom_rows: Vec::new(),
            force_raw_editor: false,
            handled_management_outcome: None,
            settle_open_key: String::new(),
            settle_draft_key: String::new(),
            import_file_error: None,
            toast_timer: None,
            sync_outcome_rx: None,
            sync_worker: None,
        }
    }
}

fn page_for_screen(screen: Screen) -> &'static str {
    match screen {
        Screen::Onboarding => "onboarding",
        Screen::BackendSetup => "backend-setup",
        Screen::GroupNew => "group-new",
        Screen::GroupSettings => "group-settings",
        Screen::Editor => "editor",
        Screen::Dispute => "review",
        // Groups/Me/Friends/Activity remain core-compatible headless
        // states, but have no product UI in the PoC surface.
        _ => "home",
    }
}

fn management_kind_name(kind: ManagementOperationKind) -> &'static str {
    match kind {
        ManagementOperationKind::SelectIdentity => "SelectIdentity",
        ManagementOperationKind::CreateGroup => "CreateGroup",
        ManagementOperationKind::ImportSplitwise => "ImportSplitwise",
        ManagementOperationKind::RenameGroup => "RenameGroup",
        ManagementOperationKind::SetHomeCurrency => "SetHomeCurrency",
        ManagementOperationKind::AddMember => "AddMember",
        ManagementOperationKind::JoinAsNewMember => "JoinAsNewMember",
        ManagementOperationKind::RemoveMember => "RemoveMember",
    }
}

fn screen_for_page(page: &str) -> Screen {
    match page {
        "onboarding" => Screen::Onboarding,
        "backend-setup" => Screen::BackendSetup,
        "group-new" => Screen::GroupNew,
        "group-settings" => Screen::GroupSettings,
        "editor" => Screen::Editor,
        "review" => Screen::Dispute,
        _ => Screen::GroupDetail,
    }
}

fn parse_id(text: &str) -> Option<Uuid> {
    Uuid::parse_str(text).ok()
}

fn ss(s: impl Into<String>) -> slint::SharedString {
    slint::SharedString::from(s.into())
}

fn mrc<T: 'static + Clone>(values: Vec<T>) -> slint::ModelRc<T> {
    slint::ModelRc::new(slint::VecModel::from(values))
}

fn initial(name: &str) -> slint::SharedString {
    ss(name
        .chars()
        .next()
        .map(|character| character.to_uppercase().collect::<String>())
        .unwrap_or_default())
}

fn avatar_color(index: u8) -> slint::Color {
    let (red, green, blue) = match index % 8 {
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

fn entity_item(entity: &MemberVm) -> EntityItem {
    let display_label = if entity.removed {
        format!("{} (removed)", entity.display_name)
    } else {
        entity.display_name.clone()
    };
    EntityItem {
        id: ss(entity.id.to_string()),
        name: ss(entity.display_name.clone()),
        initial: initial(&entity.display_name),
        avatar_color: avatar_color(entity.color_index),
        removed: entity.removed,
        selected: entity.is_selected,
        action_label: ss(entity.action_label.clone()),
        display_label: ss(display_label.clone()),
        accessible_label: ss(display_label),
    }
}

fn participant_item(id: Uuid, name: &str, checked: bool, color_index: u8) -> ParticipantItem {
    ParticipantItem {
        id: ss(id.to_string()),
        name: ss(name),
        initial: initial(name),
        avatar_color: avatar_color(color_index),
        checked,
        accessible_label: ss(name),
        valid: true,
        impact: ss(""),
    }
}

fn staged_person_item(person: &StagedPersonVm) -> StagedPersonItem {
    StagedPersonItem {
        id: ss(person.temp_id.to_string()),
        name: ss(person.display_name.clone()),
        initial: initial(&person.display_name),
        avatar_color: avatar_color(person.color_index),
        checked: person.checked,
        edit_label: ss(person.edit_label.clone()),
    }
}

fn settings_member_item(vm: &ViewModel, member: &GroupSettingsMemberVm) -> SettingsMemberItem {
    SettingsMemberItem {
        id: ss(member.id.to_string()),
        name: ss(member.display_name.clone()),
        group_name: ss(vm
            .group_settings
            .group
            .as_ref()
            .map(|group| group.display_name.clone())
            .unwrap_or_default()),
        label: ss(member.label.clone()),
        initial: initial(&member.display_name),
        avatar_color: avatar_color(member.color_index),
        is_self: member.is_self,
        can_remove: member.can_remove,
        removal_reason: ss(member.removal_reason_text.clone().unwrap_or_default()),
        removal_scope: ss(member.removal_scope.clone()),
        manage_label: ss(member.manage_label.clone()),
        remove_label: ss(member.remove_label.clone()),
        draft_warning: ss(member.draft_warning.clone()),
    }
}

fn ledger_item(group: &GroupSummaryVm) -> LedgerItem {
    LedgerItem {
        id: ss(group.id.to_string()),
        name: ss(group.display_name.clone()),
        current: group.is_current,
        accessible_label: ss(group.accessible_label.clone()),
        detail_label: ss(group.detail_label.clone()),
        secondary_detail: ss(group.secondary_detail.clone()),
    }
}

fn expense_item(expense: &borrowchecker_core::ExpenseRowVm) -> ExpenseItem {
    let (has_position, position_label, position_amount, position_direction) =
        expense.position.as_ref().map_or_else(
            || (false, ss(""), ss(""), 0),
            |pos| {
                let direction = match pos.kind {
                    borrowchecker_core::PositionKind::Lent => 1,
                    borrowchecker_core::PositionKind::Owe => -1,
                    borrowchecker_core::PositionKind::NotInvolved
                    | borrowchecker_core::PositionKind::NoNetChange => 0,
                };
                (
                    true,
                    ss(pos.label.clone()),
                    ss(pos.amount.clone()),
                    direction,
                )
            },
        );
    ExpenseItem {
        version: ss(expense.id.to_string()),
        month: ss(expense.month_text.clone()),
        date: ss(expense.date_text.clone()),
        description: ss(expense.description.clone()),
        paid_text: ss(expense.paid_text.clone()),
        tracked_text: ss(expense.tracked_text.clone()),
        has_position,
        position_label,
        position_amount,
        position_direction,
        accessible_label: ss(expense.accessible_label.clone()),
    }
}

fn balance_item(balance: &borrowchecker_core::BalanceRowVm) -> BalanceItem {
    BalanceItem {
        person: ss(balance.name.clone()),
        amounts: mrc(balance
            .amounts
            .iter()
            .map(|amount| BalanceAmountItem {
                amount: ss(amount.amount_text.clone()),
                direction: match amount.direction {
                    BalanceDirection::Positive => 1,
                    BalanceDirection::Negative => -1,
                    BalanceDirection::Neutral => 0,
                },
            })
            .collect::<Vec<_>>()),
        estimated_total: ss(balance.estimated_total.clone().unwrap_or_default()),
        avatar_color: avatar_color(balance.color_index),
        initial: initial(&balance.name),
    }
}

fn activity_item(activity: &borrowchecker_core::ActivityVm) -> ActivityItem {
    ActivityItem {
        actor: ss(activity.actor.clone()),
        verb: ss(activity.verb.clone()),
        summary: ss(activity.summary.clone()),
        text: ss(activity.text.clone()),
        pending: activity.pending,
        pending_label: ss(if activity.pending { "Pending" } else { "" }),
    }
}

fn dispute_item(dispute: &borrowchecker_core::DisputeVm) -> DisputeItem {
    let selected_is_deleted = dispute
        .picked
        .and_then(|picked| {
            dispute
                .choices
                .iter()
                .find(|choice| choice.version_id == picked)
        })
        .is_some_and(|choice| choice.amount_text.is_none());
    DisputeItem {
        expense_id: ss(dispute.expense_id.to_string()),
        selected_is_deleted,
        choices: mrc(dispute
            .choices
            .iter()
            .map(|choice| {
                let meta_label = format!("{}, {}", choice.author_name, choice.time_text);
                let accessible_label = match &choice.amount_text {
                    Some(amount) => format!("{}, {}, {}", meta_label, choice.summary, amount),
                    None => format!("{}, {}", meta_label, choice.summary),
                };
                ChoiceItem {
                    version: ss(choice.version_id.to_string()),
                    author: ss(choice.author_name.clone()),
                    time: ss(choice.time_text.clone()),
                    amount: ss(choice.amount_text.clone().unwrap_or_default()),
                    summary: ss(choice.summary.clone()),
                    avatar_color: avatar_color(choice.color_index),
                    initial: initial(&choice.author_name),
                    is_deleted: choice.amount_text.is_none(),
                    accessible_label: ss(accessible_label),
                    meta_label: ss(meta_label),
                }
            })
            .collect()),
        selected: ss(dispute.picked.map(|id| id.to_string()).unwrap_or_default()),
    }
}

fn custom_share_item(share: &borrowchecker_core::CustomShareVm) -> CustomShareItem {
    CustomShareItem {
        entity_id: ss(share.member_id.to_string()),
        name: ss(share.name.clone()),
        initial: initial(&share.name),
        avatar_color: avatar_color(share.color_index),
        input: ss(share.input.clone()),
        valid: share.valid,
        impact: ss(share.impact.clone().unwrap_or_default()),
        remove_label: ss(share.remove_label.clone()),
        field_label: ss(format!("{} share", share.name)),
    }
}

fn split_row_item(row: &borrowchecker_core::SplitRowVm) -> SplitRowItem {
    SplitRowItem {
        entity_id: ss(row.member_id.to_string()),
        name: ss(row.name.clone()),
        initial: initial(&row.name),
        avatar_color: avatar_color(row.color_index),
        included: row.included,
        computed_text: ss(row.computed_text.clone()),
        input: ss(row.input.clone()),
        input_visible: row.input_visible,
        field_label: ss(row.field_label.clone()),
        placeholder: ss(row.placeholder.clone()),
        error_text: ss(row.error_text.clone()),
        valid: row.valid,
        impact: ss(row.impact.clone().unwrap_or_default()),
        remove_label: ss(row.remove_label.clone()),
        previous_share_text: ss(row.previous_share_text.clone()),
        accessible_label: ss(row.accessible_label.clone()),
    }
}

fn set_raw_editor(ui: &AppWindow, vm: &ViewModel) {
    let editor = &vm.editor;
    ui.set_form_description(ss(editor.description.clone()));
    ui.set_form_amount(ss(editor.amount_text.clone()));
    ui.set_custom_shares(mrc(editor
        .custom_shares
        .iter()
        .map(custom_share_item)
        .collect()));
    ui.set_split_rows(mrc(editor.split_rows.iter().map(split_row_item).collect()));
}

/// Refresh the split rows' derived state (computed amounts, errors, inclusion)
/// on every render while preserving the in-progress raw input text, so typing
/// never resets the focused field or caret. Full replacement (including raw
/// input) happens in `set_raw_editor` on form-context changes and forced
/// refreshes (Back from the split screen).
fn refresh_split_rows_derived(ui: &AppWindow, vm: &ViewModel) {
    let editor = &vm.editor;
    let rows = ui.get_split_rows();
    if rows.row_count() != editor.split_rows.len() {
        ui.set_split_rows(mrc(editor.split_rows.iter().map(split_row_item).collect()));
        return;
    }
    for (index, vm_row) in editor.split_rows.iter().enumerate() {
        let Some(mut row) = rows.row_data(index) else {
            continue;
        };
        if row.entity_id.as_str() != vm_row.member_id.to_string() {
            ui.set_split_rows(mrc(editor.split_rows.iter().map(split_row_item).collect()));
            return;
        }
        row.included = vm_row.included;
        row.computed_text = ss(vm_row.computed_text.clone());
        row.input_visible = vm_row.input_visible;
        row.field_label = ss(vm_row.field_label.clone());
        row.placeholder = ss(vm_row.placeholder.clone());
        row.error_text = ss(vm_row.error_text.clone());
        row.valid = vm_row.valid;
        row.impact = ss(vm_row.impact.clone().unwrap_or_default());
        row.remove_label = ss(vm_row.remove_label.clone());
        row.previous_share_text = ss(vm_row.previous_share_text.clone());
        row.accessible_label = ss(vm_row.accessible_label.clone());
        // Raw input is deliberately preserved here: core-side input changes
        // (mode materialization, Back restore) force a full refresh through
        // the form-context gate or the forced-refresh flag instead.
        rows.set_row_data(index, row);
    }
}

fn set_editor_view(ui: &AppWindow, vm: &ViewModel) {
    let editor = &vm.editor;
    let payer_name = editor
        .paid_by
        .and_then(|id| {
            editor
                .payer_options
                .iter()
                .find(|option| option.id == id)
                .map(|option| option.display_name.clone())
        })
        .unwrap_or_else(|| "Choose payer".to_string());
    // "You" only when the payer is the selected identity of this group; the
    // button text itself is computed in app.slint from the member ids.
    let payer_label = if editor.paid_by.is_some() && editor.paid_by == vm.selected_member {
        "You".to_string()
    } else {
        payer_name.clone()
    };
    let currency = if editor.currency.is_empty() {
        vm.group
            .as_ref()
            .map(|group| group.currency.clone())
            .unwrap_or_else(|| "EUR".to_string())
    } else {
        editor.currency.clone()
    };
    // Both advanced choices read "custom" on the form (core split_mode_label).
    let split_name = editor.split_mode_label.clone();
    let split_mode_str = match editor.split_mode {
        SplitMode::Equal => "equal",
        SplitMode::Custom => "custom",
        SplitMode::Remainder => "remainder",
    };
    ui.set_amount_field_label(ss("Amount"));
    // FX fields always refresh from the core VM (unlike raw typing fields,
    // which are preserved across re-renders): the currency prefix, the rate
    // and the preview are discrete picks / derived values that must reflect
    // core-side changes (currency picks, rate clearing on currency or home
    // change) even when the form context did not change. During typing the
    // core echoes the raw text back unchanged, so this is a no-op then.
    ui.set_form_currency(ss(currency));
    ui.set_form_currencies(mrc(editor
        .currencies
        .iter()
        .map(|currency| ss(currency.as_str()))
        .collect::<Vec<_>>()));
    ui.set_form_home_currency(ss(editor.home_currency.clone()));
    ui.set_form_rate(ss(editor.rate_text.clone()));
    ui.set_form_converted_preview(ss(editor.converted_preview.clone()));
    ui.set_payer_button_label(ss(format!("Paid by {payer_label}")));
    ui.set_split_mode_button_label(ss(format!("and split {split_name}")));
    ui.set_split_mode_equal_label(ss("and split equally"));
    ui.set_split_mode_custom_label(ss("and split custom"));
    ui.set_split_mode_remainder_label(ss("and split remainder"));
    ui.set_editor_split_accessible_label(ss(format!(
        "Paid by {payer_label} and split {split_name}"
    )));
    ui.set_editor_split_equal_label(ss(format!("Paid by {payer_label} and split equally")));
    ui.set_editor_split_custom_label(ss(format!("Paid by {payer_label} and split custom")));
    ui.set_editor_split_remainder_label(ss(format!("Paid by {payer_label} and split remainder")));
    ui.set_editing_version(ss(editor
        .editing
        .map(|id| id.to_string())
        .unwrap_or_default()));
    ui.set_editing(editor.editing.is_some());
    ui.set_payer_options(mrc(editor
        .payer_options
        .iter()
        .map(|option| {
            let mut item = participant_item(
                option.id,
                &option.display_name,
                option.checked,
                option.color_index,
            );
            item.accessible_label = ss(format!("Payer {}", option.display_name));
            item.valid = option.valid;
            item.impact = ss(option.impact.clone().unwrap_or_default());
            item
        })
        .collect()));
    ui.set_form_payer_id(ss(editor
        .paid_by
        .map(|id| id.to_string())
        .unwrap_or_default()));
    ui.set_selected_member_id(ss(vm
        .selected_member
        .map(|id| id.to_string())
        .unwrap_or_default()));
    ui.set_form_payer(ss(payer_name));
    ui.set_equal_split(editor.split_mode == SplitMode::Equal);
    ui.set_split_mode(ss(split_mode_str));
    ui.set_equal_participants(mrc(editor
        .equal_participants
        .iter()
        .map(|option| {
            let mut item = participant_item(
                option.id,
                &option.display_name,
                option.checked,
                option.color_index,
            );
            item.valid = option.valid;
            item.impact = ss(option.impact.clone().unwrap_or_default());
            item
        })
        .collect()));
    // The empty-selection warning is decoupled from the other save blockers:
    // it shows only for an empty Equal selection (advanced choices render the
    // summary card, which carries its own error copy).
    ui.set_empty_split(editor.split_mode == SplitMode::Equal && editor.selection_count == 0);
    ui.set_save_enabled(editor.can_save);
    ui.set_save_hint(ss(editor.save_hint.clone()));
    ui.set_custom_share_hint(ss(editor.custom_hint.clone()));
    ui.set_editor_error(ss(editor
        .error
        .clone()
        .or_else(|| {
            editor
                .draft_impacts
                .first()
                .map(|impact| impact.message.clone())
        })
        .unwrap_or_default()));
    ui.set_split_summary(ss(editor.each_text.clone()));
    ui.set_equal_preview_visible(editor.equal_preview_visible);
    // Member pills are mode-aware (core EditorVm.split_pills): Equal mirrors
    // the picked members; Custom/Remainder follow the share inputs. In
    // Equal mode a pill toggles membership inline; in Custom/Remainder it
    // opens the split screen, so its label says so.
    let opens_screen = editor.split_mode != SplitMode::Equal;
    ui.set_split_pills(mrc(editor
        .split_pills
        .iter()
        .map(|pill| {
            let mut item =
                participant_item(pill.id, &pill.display_name, pill.checked, pill.color_index);
            item.valid = pill.valid;
            item.impact = ss(pill.impact.clone().unwrap_or_default());
            if opens_screen {
                item.accessible_label = ss(format!(
                    "{}, {}. Open the split screen",
                    pill.display_name,
                    if pill.checked {
                        "in the split"
                    } else {
                        "not in the split"
                    }
                ));
            }
            item
        })
        .collect()));
    ui.set_remainder_text(ss(editor.remainder_text.clone()));
    ui.set_remainder_ok(editor.preview_valid);
    ui.set_preview_valid(editor.preview_valid);
    ui.set_assigned_ok(editor.assigned_ok);
    // Reviewed split editor bindings: rows refresh derived state every render
    // (raw input preserved), scalars always.
    refresh_split_rows_derived(ui, vm);
    ui.set_split_context_description(ss(editor.description.clone()));
    ui.set_split_context_total(ss(editor.context_total.clone()));
    ui.set_split_custom_tab_target(ss(editor.custom_tab_target.clone()));
    ui.set_split_switch_visible(editor.switch_visible);
    ui.set_split_switch_on(editor.switch_on);
    ui.set_split_transition_notice(ss(editor.transition_notice.clone()));
    ui.set_split_footer_title(ss(editor.footer_title.clone()));
    ui.set_split_footer_detail(ss(editor.footer_detail.clone()));
    ui.set_split_footer_ok(editor.footer_ok);
    ui.set_split_form_summary_title(ss(editor.form_summary_title.clone()));
    ui.set_split_form_summary_detail(ss(editor.form_summary_detail.clone()));
}

fn has_new_group_draft(ui: &AppWindow, vm: &ViewModel) -> bool {
    vm.group_new.has_meaningful_draft
        || ui.get_new_group_person_draft_active()
        || !ui.get_new_group_person_name().trim().is_empty()
}

fn sync_management_form_context(ui: &AppWindow, vm: &ViewModel, context: &RefCell<FormContext>) {
    let new_group_id = vm
        .group_settings
        .group
        .as_ref()
        .map(|group| group.id.to_string())
        .unwrap_or_default();
    if ui.get_settings_group_id().as_str() == new_group_id {
        return;
    }
    let old_rename_id = ui.get_rename_group_id().to_string();
    let old_add_person_id = ui.get_add_person_group_id().to_string();
    let restored = {
        let mut context = context.borrow_mut();
        if !old_rename_id.is_empty() && old_rename_id != new_group_id {
            let state = context.management.entry(old_rename_id).or_default();
            state.rename_value = ui.get_rename_draft_value().to_string();
            state.rename_active = ui.get_rename_draft_active();
            state.rename_editor_open = ui.get_rename_editor_open();
        }
        if !old_add_person_id.is_empty() && old_add_person_id != new_group_id {
            let state = context.management.entry(old_add_person_id).or_default();
            state.add_person_name = ui.get_add_person_name().to_string();
            state.add_person_search = ui.get_add_person_search().to_string();
            state.add_person_editor_open = ui.get_add_person_editor_open();
        }
        context.management.get(&new_group_id).cloned()
    };

    ui.set_rename_group_id(ss(new_group_id.clone()));
    ui.set_add_person_group_id(ss(new_group_id.clone()));
    ui.set_settings_rename_error(ss(""));
    ui.set_add_person_error(ss(""));
    if let Some(state) = restored {
        ui.set_rename_draft_value(ss(state.rename_value.clone()));
        ui.set_rename_draft_active(state.rename_active);
        ui.set_rename_editor_open(state.rename_active && state.rename_editor_open);
        if state.rename_active {
            update_rename_local(ui, vm, &state.rename_value);
        } else {
            ui.set_settings_can_save_rename(false);
            ui.set_settings_duplicate_message(ss(""));
            ui.set_settings_duplicate_open_id(ss(""));
            ui.set_settings_has_multiple_duplicates(false);
        }
        ui.set_add_person_editor_open(state.add_person_editor_open);
        ui.set_add_person_search(ss(state.add_person_search));
        update_add_person_name(ui, vm, &state.add_person_name);
    } else {
        ui.set_rename_draft_value(ss(vm
            .group_settings
            .group
            .as_ref()
            .map(|group| group.display_name.clone())
            .unwrap_or_default()));
        ui.set_rename_draft_active(false);
        ui.set_rename_editor_open(false);
        ui.set_settings_can_save_rename(false);
        ui.set_settings_duplicate_message(ss(""));
        ui.set_settings_duplicate_open_id(ss(""));
        ui.set_settings_has_multiple_duplicates(false);
        ui.set_add_person_editor_open(false);
        ui.set_add_person_search(ss(""));
        update_add_person_name(ui, vm, "");
    }
}

/// Show the file-fallback warning banner when git credentials rest in the
/// app-state file because no OS secret store is available. Hidden when an
/// OS store is in use or no git credentials are stored at all.
fn refresh_secret_store_warning(ui: &AppWindow) {
    let warning = match secret_store::global().warning() {
        Some(warning) => {
            let has_file_credentials = match config::read_app_state() {
                Some(config::BackendConfig::Git(git)) => !git.credentials.is_empty(),
                _ => false,
            };
            if has_file_credentials { warning } else { "" }
        }
        None => "",
    };
    ui.set_secret_store_warning(ss(warning));
}

/// Refresh the storage-settings invite card from the saved app-state:
/// available exactly when the invitation codec can encode it (git + HTTPS
/// remote in invitation v1). A visible QR is dropped when the saved state
/// stops being shareable.
fn refresh_invite_available(ui: &AppWindow) {
    let shareable = config::read_app_state()
        .as_ref()
        .is_some_and(invitation::is_shareable);
    ui.set_invite_available(shareable);
    if !shareable {
        ui.set_invite_qr_visible(false);
        ui.set_invite_qr_commands(ss(""));
        ui.set_invite_error(ss(""));
    }
}

/// Refresh the setup screen's storage-removal zone from the saved app-state:
/// the destructive action is offered exactly when a storage is configured.
fn refresh_has_storage(ui: &AppWindow) {
    ui.set_has_storage(config::read_app_state().is_some());
}

/// Project a staged Splitwise import into the sheet: the mapping rows, the
/// member-picker options, the heading and the confirm label. When a staged
/// export appears while the sheet is on the path step, move it to the
/// mapping step.
fn push_import_preview(ui: &AppWindow, vm: &ViewModel) {
    let sheet = ui.get_sheet().to_string();
    let preview = vm.import_preview.as_ref();
    let active_members: Vec<&MemberVm> =
        vm.members.iter().filter(|member| !member.removed).collect();

    // Heading depends on which import step the sheet is on. A freshly staged
    // export moves the sheet from the path step to the mapping step below, so
    // compute the title from the step the sheet will be on.
    let target_sheet = if sheet == "import" && preview.is_some() {
        "import-map"
    } else {
        sheet.as_str()
    };
    let pick_title = preview
        .and_then(|p| p.editing_row)
        .and_then(|row| preview.and_then(|p| p.rows.get(row)))
        .map(|row| format!("\"{}\" is…", row.csv_name))
        .unwrap_or_default();
    ui.set_import_pick_title(ss(pick_title.clone()));
    ui.set_import_title(ss(match target_sheet {
        "import-map" => "Match people".to_string(),
        "import-pick" => pick_title,
        _ => "Import Splitwise CSV".to_string(),
    }));

    match preview {
        Some(preview) => {
            ui.set_import_count_label(ss(format!(
                "Import {} expense{}",
                preview.expense_count,
                if preview.expense_count == 1 { "" } else { "s" }
            )));
            ui.set_import_all_assigned(
                preview
                    .rows
                    .iter()
                    .filter(|row| row.involved)
                    .all(|row| row.assigned),
            );
            ui.set_import_map_rows(mrc(preview
                .rows
                .iter()
                .map(|row| {
                    let member = row.member_id.and_then(|id| {
                        active_members
                            .iter()
                            .find(|member| member.id == id)
                            .copied()
                    });
                    let member_name = member
                        .map(|member| member.display_name.clone())
                        .unwrap_or_default();
                    ImportMapRow {
                        index: i32::try_from(row.column.saturating_sub(1)).unwrap_or(0),
                        column: ss(format!("#{}", row.column)),
                        csv_name: ss(row.csv_name.clone()),
                        involved: row.involved,
                        member_name: ss(member_name.clone()),
                        initial: ss(initial(&member_name)),
                        avatar_color: member
                            .map(|member| avatar_color(member.color_index))
                            .unwrap_or_else(|| avatar_color(0)),
                        assigned: row.assigned,
                        accessible_label: ss(if !row.involved {
                            format!(
                                "Column {}: {} — not in any expense, skipped",
                                row.column, row.csv_name
                            )
                        } else if row.assigned {
                            format!("Column {}: {} is {}", row.column, row.csv_name, member_name)
                        } else {
                            format!("Column {}: {} — choose member", row.column, row.csv_name)
                        }),
                    }
                })
                .collect()));
            let editing = preview.editing_row;
            ui.set_import_pick_options(mrc(active_members
                .iter()
                .map(|member| {
                    let taken = preview
                        .rows
                        .iter()
                        .enumerate()
                        .any(|(i, row)| Some(i) != editing && row.member_id == Some(member.id));
                    let selected = editing.is_some_and(|row| {
                        preview.rows.get(row).and_then(|row| row.member_id) == Some(member.id)
                    });
                    let csv_name = editing
                        .and_then(|row| preview.rows.get(row))
                        .map(|row| row.csv_name.clone())
                        .unwrap_or_default();
                    let mut item = participant_item(
                        member.id,
                        &member.display_name,
                        selected,
                        member.color_index,
                    );
                    item.valid = !taken;
                    item.accessible_label =
                        ss(format!("Match {} to {}", csv_name, member.display_name));
                    item
                })
                .collect()));
            // A freshly staged export moves the sheet from the path step to
            // the mapping step.
            if sheet == "import" {
                ui.set_sheet(ss("import-map"));
            }
        }
        None => {
            ui.set_import_map_rows(mrc(Vec::new()));
            ui.set_import_pick_options(mrc(Vec::new()));
            ui.set_import_all_assigned(false);
            ui.set_import_count_label(ss("Import"));
        }
    }
}

fn push_view(ui: &AppWindow, vm: &ViewModel, last_form_context: &RefCell<FormContext>) {
    let verified_group_id = vm
        .group
        .as_ref()
        .map(|group| group.id.to_string())
        .unwrap_or_default();
    {
        let mut context = last_form_context.borrow_mut();
        if !verified_group_id.is_empty() && context.group_id != verified_group_id {
            // Only a verified loaded/acknowledged destination resets Home.
            ui.set_tab(0);
            ui.set_home_scroll_offset(0.0);
            // Expanded balance lines are per-group-view state (fx design D11).
            ui.set_balance_lines_expanded(false);
        }
        context.group_id = verified_group_id;
    }
    sync_management_form_context(ui, vm, last_form_context);
    let page = page_for_screen(vm.screen);
    if ui.get_page().as_str() != page {
        ui.set_sheet(ss(""));
        ui.set_split_screen_open(false);
        ui.set_balance_lines_expanded(false);
    }
    ui.set_page(ss(page));
    ui.set_pending(i32::try_from(vm.pending).unwrap_or(i32::MAX));
    ui.set_syncing(vm.syncing);
    ui.set_setup_backend(ss(if vm.setup.backend.is_empty() {
        "git"
    } else {
        vm.setup.backend.as_str()
    }));
    ui.set_setup_remote_url(ss(&vm.setup.remote_url));
    ui.set_setup_secret(ss(vm.setup.secret.expose()));
    ui.set_setup_passphrase(ss(vm.setup.passphrase.expose()));
    ui.set_setup_error(ss(vm.setup.error.clone().unwrap_or_default()));
    ui.set_setup_busy(vm.setup.busy);
    let recovery_visible = vm.recovery_action.is_some()
        || matches!(
            vm.save_state,
            SaveState::CheckingOutcome { .. }
                | SaveState::Reconciling { .. }
                | SaveState::IntegrityError { .. }
        );
    let error_text = if recovery_visible {
        vm.recovery_message.clone().or_else(|| vm.error.clone())
    } else {
        vm.error.clone()
    };
    ui.set_error_text(ss(error_text.unwrap_or_default()));
    // The import sheet shows the shell-side file error first, then the core's
    // CSV validation error.
    let import_error = last_form_context
        .borrow()
        .import_file_error
        .clone()
        .or_else(|| vm.import_error.clone());
    ui.set_import_error(ss(import_error.unwrap_or_default()));
    push_import_preview(ui, vm);
    ui.set_error_retry_visible(vm.recovery_action.is_some());
    ui.set_save_pending(matches!(vm.save_state, SaveState::Saving { .. }));
    ui.set_write_locked(vm.save_state != SaveState::Idle || vm.loading_group);
    ui.set_remote_recovery_visible(last_form_context.borrow().remote_recovery);
    ui.set_recovery_retry_label(ss(match vm.recovery_action {
        Some(RecoveryAction::RetrySave) => "Retry save",
        Some(RecoveryAction::CheckSaveOutcome) | Some(RecoveryAction::ReloadModel) | None => {
            "Retry"
        }
    }));
    let operation = vm.management_operation.as_ref();
    ui.set_recovery_operation_kind(ss(operation
        .map(|operation| management_kind_name(operation.kind))
        .unwrap_or("")));
    ui.set_recovery_target_id(ss(operation
        .map(|operation| operation.target_id.to_string())
        .unwrap_or_default()));
    ui.set_recovery_entity_id(ss(operation
        .and_then(|operation| operation.member_id)
        .map(|id| id.to_string())
        .unwrap_or_default()));
    ui.set_recovery_change_id(ss(operation
        .map(|operation| operation.change_id.to_string())
        .unwrap_or_default()));

    // Status/review copy without an available action uses the toast, not a
    // stale Retry banner. Track it separately from ordinary notifications.
    {
        let mut context = last_form_context.borrow_mut();
        // A toast must never duplicate a global error banner: if any banner
        // slot is active, the message is already on screen.
        let banner_active = vm.error.is_some()
            || vm.load_error.is_some()
            || vm.sync_error.is_some()
            || vm.group_load_error.is_some();
        if !recovery_visible && !banner_active {
            match (&context.recovery_toast, &vm.recovery_message) {
                (Some(previous), Some(message)) if previous == message => {}
                (_, Some(message)) => {
                    ui.set_toast(ss(message.clone()));
                    context.recovery_toast = Some(message.clone());
                }
                (Some(_), None) => {
                    ui.set_toast(ss(""));
                    context.recovery_toast = None;
                }
                (None, None) => {}
            }
        } else if context.recovery_toast.is_some() {
            ui.set_toast(ss(""));
            context.recovery_toast = None;
        }
    }
    ui.set_load_error_text(ss(vm.load_error.clone().unwrap_or_default()));
    ui.set_sync_error_text(ss(vm.sync_error.clone().unwrap_or_default()));
    ui.set_ledger_error_text(ss(vm
        .group_load_error
        .as_ref()
        .map(|error| error.message.clone())
        .unwrap_or_default()));
    ui.set_ledger_error_id(ss(vm
        .group_load_error
        .as_ref()
        .map(|error| error.group_id.to_string())
        .unwrap_or_default()));
    ui.set_loading_ledger(vm.loading_group);
    ui.set_loading_group_label(ss(vm.loading_group_label.clone()));
    ui.set_retry_group_load_label(ss(vm.retry_group_load_label.clone()));
    ui.set_groups_sheet_title(ss(vm.groups_sheet_title.clone()));
    ui.set_group_chooser_label(ss(vm.group_chooser_label.clone()));
    ui.set_group_settings_label(ss(vm.group_settings_label.clone()));
    ui.set_identity_inputs_locked(vm.identity_save_pending);
    ui.set_cancel_save_visible(vm.can_cancel_save);
    ui.set_debug(cfg!(debug_assertions));
    ui.set_has_groups(!vm.groups.is_empty());
    let has_new_group_draft = has_new_group_draft(ui, vm);
    ui.set_new_group_action_label(ss(vm.group_new.action_label.clone()));
    ui.set_has_new_group_draft(has_new_group_draft);

    let group = vm.group.as_ref();
    ui.set_has_group(group.is_some());
    ui.set_expense_action_enabled(group.is_some_and(|group| !group.participants.is_empty()));
    ui.set_group_title(ss(group
        .map(|group| group.display_name.clone())
        .unwrap_or_else(|| "Choose group".to_string())));
    ui.set_disputed(group.is_some_and(|group| group.disputed));
    ui.set_can_resume_draft(vm.draft_open.is_some());
    ui.set_balance_caption(ss(""));
    ui.set_balance_amount(ss(group
        .map(|group| group.header.text.clone())
        .unwrap_or_else(|| "All settled".to_string())));
    ui.set_balance_direction(match group.map(|group| group.header.kind) {
        Some(HeaderKind::Owed) => 1,
        Some(HeaderKind::Owe) => -1,
        _ => 0,
    });
    ui.set_balance_lines(mrc(group
        .map(|group| {
            group
                .header
                .lines
                .iter()
                .map(|line| HeaderLineItem {
                    text: ss(line.text.clone()),
                    direction: match line.direction {
                        BalanceDirection::Positive => 1,
                        BalanceDirection::Negative => -1,
                        BalanceDirection::Neutral => 0,
                    },
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()));
    ui.set_participant_names(ss(group
        .map(|group| {
            group
                .participants
                .iter()
                .map(|participant| participant.display_name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()));
    let participant_count = group.map_or(0, |group| group.participants.len());
    let overflow = participant_count.saturating_sub(3);
    ui.set_participant_overflow(ss(if overflow > 0 {
        format!("+{overflow}")
    } else {
        String::new()
    }));
    ui.set_participant_overflow_label(ss(match overflow {
        0 => String::new(),
        1 => "1 more member".to_string(),
        count => format!("{count} more members"),
    }));
    ui.set_empty_expenses_text(ss(
        if group.is_some_and(|group| group.participants.is_empty()) {
            "No expenses yet."
        } else {
            "No expenses yet. Tap + to add one."
        },
    ));
    ui.set_pending_label(ss(format!(
        "{} unsynced {}",
        vm.pending,
        if vm.pending == 1 { "change" } else { "changes" }
    )));
    ui.set_selection_save_error(ss(vm.selection_save_error.clone().unwrap_or_default()));
    ui.set_participants(mrc(group
        .map(|group| {
            group
                .participants
                .iter()
                .take(3)
                .map(|participant| {
                    participant_item(
                        participant.id,
                        &participant.display_name,
                        false,
                        participant.color_index,
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()));
    if !ui.get_exiting_expense().is_empty() {
        ui.set_exiting_expense(ss(""));
        ui.set_visual_expenses(mrc(Vec::new()));
    }
    ui.set_expenses(mrc(group
        .map(|group| group.expenses.iter().map(expense_item).collect::<Vec<_>>())
        .unwrap_or_default()));
    ui.set_balances(mrc(group
        .map(|group| group.balances.iter().map(balance_item).collect::<Vec<_>>())
        .unwrap_or_default()));
    ui.set_fx_rates_date(ss(group
        .and_then(|group| group.fx_rates_date.clone())
        .unwrap_or_default()));
    ui.set_fx_rates_note(ss(group
        .and_then(|group| group.fx_rates_note.clone())
        .unwrap_or_default()));
    ui.set_fx_rates_note_error(
        group
            .map(|group| group.fx_rates_note_error)
            .unwrap_or(false),
    );
    ui.set_history(mrc(group
        .map(|group| group.activity.iter().map(activity_item).collect::<Vec<_>>())
        .unwrap_or_default()));
    // Recorded payments of the current group, newest first (core order);
    // the same entries remain in the activity feed.
    ui.set_recorded_payments(mrc(group
        .map(|group| {
            group
                .recorded_payments
                .iter()
                .map(|payment| RecordedPaymentItem {
                    payer_name: ss(payment.payer_name.clone()),
                    receiver_name: ss(payment.receiver_name.clone()),
                    amount_text: ss(payment.amount_text.clone()),
                    currency: ss(payment.currency.clone()),
                    accessible_label: ss(payment.accessible_label.clone()),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()));
    ui.set_disputes(mrc(vm.disputes.iter().map(dispute_item).collect()));
    ui.set_review_disputes(mrc(vm.disputes.iter().map(dispute_item).collect()));
    let dispute_count = vm.disputes.len();
    ui.set_dispute_text(ss(if dispute_count == 1 {
        "1 expense needs review".to_string()
    } else {
        format!("{dispute_count} expenses need review")
    }));
    // The Group-only model has no global person directory: the onboarding
    // list is the current group's member records.
    ui.set_entities(mrc(vm.members.iter().map(entity_item).collect()));
    ui.set_selected_entity_name(ss(vm.selected_member_name.clone()));
    // The identity gate doubles as the join prompt when a group is current
    // (invited to a group / switching identity): set a name to become a new
    // member, or pick an existing member to join without creating one. With
    // no current group yet it stays the first-run "Who are you?".
    let onboarding_group_name = group.map(|group| group.display_name.clone());
    let joining = onboarding_group_name.is_some();
    let group_name = onboarding_group_name.unwrap_or_default();
    ui.set_onboarding_title(ss(if joining {
        format!("Join {group_name}")
    } else {
        "Who are you?".to_string()
    }));
    ui.set_onboarding_subtitle(ss(if joining {
        "Set your name to join as a new member, or pick your name below if you're already a member."
            .to_string()
    } else {
        "Pick your name to continue, or create a new member.".to_string()
    }));
    ui.set_onboarding_existing_heading(ss(if joining {
        format!("Already a member of {group_name}? Pick your name:")
    } else {
        String::new()
    }));
    ui.set_onboarding_action_label(ss(if joining {
        "Join as new member".to_string()
    } else {
        "Create member".to_string()
    }));
    ui.set_ledgers(mrc(vm.groups.iter().map(ledger_item).collect()));
    // Proposed settlement transfers for the Balances tab's "Who owes whom"
    // section. Ids and raw cents travel with each row so row actions bind to
    // stable ids; the accessible label is core's verbatim.
    ui.set_settlement_plan_requested(vm.settlement_plan_requested);
    if !ui.get_exiting_transfer().is_empty() {
        ui.set_exiting_transfer(ss(""));
        ui.set_visual_settlement_transfers(mrc(Vec::new()));
    }
    ui.set_settlement_transfers(mrc(vm
        .settlement_plans
        .iter()
        .flat_map(|plan| {
            plan.transfers
                .iter()
                .map(|transfer| SettlementTransferItem {
                    from_id: ss(transfer.from.to_string()),
                    to_id: ss(transfer.to.to_string()),
                    amount_cents: ss(transfer.amount_cents.to_string()),
                    from_name: ss(transfer.from_name.clone()),
                    to_name: ss(transfer.to_name.clone()),
                    direction_text: ss(transfer.direction_text.clone()),
                    direction: transfer.direction,
                    avatar_initial: ss(transfer.avatar_initial.clone()),
                    avatar_color_index: i32::from(transfer.avatar_color_index),
                    amount_text: ss(transfer.amount_text.clone()),
                    currency: ss(transfer.currency.clone()),
                    accessible_label: ss(transfer.accessible_label.clone()),
                })
        })
        .collect()));
    ui.set_settlement_plan_errors(mrc(vm
        .settlement_plan_errors
        .iter()
        .map(|error| SettlementPlanErrorItem {
            currency: ss(error.currency.clone()),
            message: ss(error.message.clone()),
        })
        .collect()));
    ui.set_has_settlement_plan(!vm.settlement_plans.is_empty());

    // Record-payment sheet draft (core SettleVm). Empty when no draft is
    // open; the sheet auto-closes in that state (see the end of push_view).
    let settle = &vm.settle;
    let settle_open = !settle.payer_name.is_empty();
    ui.set_settle_payer_name(ss(settle.payer_name.clone()));
    ui.set_settle_payer_initial(ss(settle.payer_initial.clone()));
    ui.set_settle_payer_color_index(i32::from(settle.payer_color_index));
    ui.set_settle_receiver_name(ss(settle.receiver_name.clone()));
    ui.set_settle_receiver_initial(ss(settle.receiver_initial.clone()));
    ui.set_settle_receiver_color_index(i32::from(settle.receiver_color_index));
    ui.set_settle_direction_text(ss(settle.direction_text.clone()));
    ui.set_settle_currency(ss(settle.currency.clone()));
    ui.set_settle_open_amount_text(ss(if settle_open {
        settle.open_amount_text.clone()
    } else {
        String::new()
    }));
    // The amount input follows the editor's raw-input preservation: the text
    // is written when a different draft opens or the draft cleared; while
    // typing, the value the callback applied locally before dispatch is
    // preserved so the caret never jumps. The draft identity is the stable
    // id-key the transfer-row callback recorded from the OpenSettle arguments
    // (ids/currency/open cents) — display names are not unique, so they must
    // never key this sync. Empty when no draft is open.
    let open_key = if settle_open {
        last_form_context.borrow().settle_open_key.clone()
    } else {
        String::new()
    };
    let settle_draft_changed = {
        let mut context = last_form_context.borrow_mut();
        let changed = context.settle_draft_key != open_key;
        context.settle_draft_key = open_key;
        if !settle_open {
            context.settle_open_key.clear();
        }
        changed
    };
    if settle_draft_changed {
        ui.set_settle_amount_text(ss(settle.amount_text.clone()));
    }
    ui.set_settle_remaining_text(ss(if settle_open {
        format!("{} remaining", settle.remaining_text)
    } else {
        String::new()
    }));
    ui.set_settle_error(ss(settle.error.clone().unwrap_or_default()));
    ui.set_settle_blocked(settle.blocked);

    let new_group = &vm.group_new;
    ui.set_new_group_name(ss(new_group.name.clone()));
    ui.set_new_group_creator_name(ss(new_group.creator_name.clone()));
    ui.set_new_group_can_create(new_group.can_create);
    ui.set_new_group_name_error(ss(new_group.name_error.clone().unwrap_or_default()));
    ui.set_new_group_creator_error(ss(new_group.creator_error.clone().unwrap_or_default()));
    // No separate members error exists in the Group-only model; member
    // problems surface through the creator/person errors.
    ui.set_new_group_members_error(ss(""));
    ui.set_new_group_person_error(ss(new_group.person_error.clone().unwrap_or_default()));
    if !ui.get_new_group_person_editor_open() {
        ui.set_new_group_person_match_id(ss(""));
        ui.set_new_group_person_match_label(ss(""));
    }
    ui.set_new_group_members_hint(ss(new_group.members_hint.clone()));
    ui.set_new_group_selection_hint(ss(new_group.selection_hint.clone()));
    // There is no global person directory to offer as creation chips; the
    // creator name and staged people carry the new-group form.
    ui.set_new_group_participants(mrc(Vec::new()));
    ui.set_staged_people(mrc(new_group
        .staged_people
        .iter()
        .map(staged_person_item)
        .collect()));
    if let Some(duplicate) = &new_group.duplicate_group {
        ui.set_new_group_duplicate_message(ss(duplicate.message.clone()));
        ui.set_new_group_duplicate_open_id(ss(duplicate
            .open_existing_group
            .map(|id| id.to_string())
            .unwrap_or_default()));
        ui.set_new_group_has_multiple_duplicates(duplicate.matches.len() > 1);
    } else {
        ui.set_new_group_duplicate_message(ss(""));
        ui.set_new_group_duplicate_open_id(ss(""));
        ui.set_new_group_has_multiple_duplicates(false);
    }

    let settings = &vm.group_settings;
    let settings_group_id = settings
        .group
        .as_ref()
        .map(|group| group.id.to_string())
        .unwrap_or_default();
    let settings_group_name = settings
        .group
        .as_ref()
        .map(|group| group.display_name.clone())
        .unwrap_or_default();
    ui.set_settings_group_id(ss(settings_group_id.clone()));
    ui.set_settings_group_name(ss(settings_group_name.clone()));
    // Home currency setting (fx-multi-currency design D6/D7).
    ui.set_settings_home_currency(ss(settings.home_currency.clone()));
    ui.set_settings_currencies(mrc(borrowchecker_core::SUPPORTED_CURRENCIES
        .iter()
        .map(|currency| ss(*currency))
        .collect::<Vec<_>>()));
    ui.set_settings_rename_value(ss(settings.rename_value.clone()));
    ui.set_settings_can_rename(settings.can_rename);
    ui.set_settings_members_title(ss(format!("Members ({})", settings.members.len())));
    ui.set_settings_add_subtitle(ss(if settings.group.is_some() {
        format!("Add someone to {settings_group_name}.")
    } else {
        String::new()
    }));
    let rename_draft_here =
        ui.get_rename_draft_active() && ui.get_rename_group_id().as_str() == settings_group_id;
    ui.set_settings_rename_error(ss(
        if !rename_draft_here && settings.rename_value == settings_group_name {
            String::new()
        } else {
            settings.rename_error.clone().unwrap_or_default()
        },
    ));
    if !rename_draft_here {
        ui.set_settings_can_save_rename(settings.can_save_rename);
        if let Some(duplicate) = &settings.duplicate_group {
            ui.set_settings_duplicate_message(ss(duplicate.message.clone()));
            ui.set_settings_duplicate_open_id(ss(duplicate
                .open_existing_group
                .map(|id| id.to_string())
                .unwrap_or_default()));
            ui.set_settings_has_multiple_duplicates(duplicate.matches.len() > 1);
        } else {
            ui.set_settings_duplicate_message(ss(""));
            ui.set_settings_duplicate_open_id(ss(""));
            ui.set_settings_has_multiple_duplicates(false);
        }
    }
    let members = settings
        .members
        .iter()
        .map(|member| settings_member_item(vm, member))
        .collect::<Vec<_>>();
    let selected_member_id = ui.get_selected_member().id;
    if let Some(updated) = members
        .iter()
        .find(|member| member.id == selected_member_id)
    {
        ui.set_selected_member(updated.clone());
    }
    ui.set_settings_members(mrc(members));
    ui.set_past_members(mrc(settings
        .past_members
        .iter()
        .map(|entity| {
            let mut item = entity_item(entity);
            if entity.action_label.is_empty() {
                item.action_label = ss(format!("{} Removed", entity.display_name));
            }
            item
        })
        .collect::<Vec<_>>()));

    // Membership is group-local: there is no directory of existing people to
    // add, so the add-existing list stays empty and only new names submit.
    let query = ui.get_add_person_search();
    ui.set_addable_people_count(0);
    ui.set_addable_people(mrc(Vec::new()));
    ui.set_add_person_no_match(ss(if query.is_empty() {
        String::new()
    } else {
        format!("No people match \"{query}\".")
    }));
    ui.set_add_person_error(ss(settings.new_person_error.clone().unwrap_or_default()));
    if !ui.get_add_person_editor_open() {
        ui.set_add_person_name(ss(settings.new_person_name.clone()));
        ui.set_add_person_consequence(ss(settings.new_person_consequence.clone()));
        ui.set_add_person_can_submit(settings.can_rename && !ui.get_write_locked());
        ui.set_add_person_match_id(ss(""));
        ui.set_add_person_match_label(ss(""));
    } else {
        let draft_name = ui.get_add_person_name().to_string();
        update_add_person_name(ui, vm, &draft_name);
    }

    let editing = vm
        .editor
        .editing
        .map(|id| id.to_string())
        .unwrap_or_default();
    let equal_split = vm.editor.split_mode == SplitMode::Equal;
    let split_mode = match vm.editor.split_mode {
        SplitMode::Equal => "equal",
        SplitMode::Custom => "custom",
        SplitMode::Remainder => "remainder",
    }
    .to_string();
    let custom_rows = vm
        .editor
        .custom_shares
        .iter()
        .map(|share| share.member_id.to_string())
        .chain(
            vm.editor
                .split_rows
                .iter()
                .map(|row| row.member_id.to_string()),
        )
        .collect::<Vec<_>>();
    let form_changed = {
        let context = last_form_context.borrow();
        context.page != page
            || context.editing != editing
            || context.equal_split != equal_split
            || context.split_mode != split_mode
            || context.custom_rows != custom_rows
            || context.force_raw_editor
    };
    if form_changed {
        {
            let mut context = last_form_context.borrow_mut();
            context.page = page.to_string();
            context.editing = editing;
            context.equal_split = equal_split;
            context.split_mode = split_mode;
            context.custom_rows = custom_rows;
            context.force_raw_editor = false;
        }
        // This also covers non-text mode actions: the stored previous mode is
        // compared, not the already-updated local control, so materialized
        // shares and rebuilt selection cannot be hidden by raw preservation.
        ui.set_new_member_name(ss(""));
        set_raw_editor(ui, vm);
    }
    // Preview/selection/error fields always refresh. Ordinary raw text and
    // custom inputs are otherwise written only when the form context changes.
    set_editor_view(ui, vm);

    // The record-payment sheet never lingers on an empty draft: OpenSettle
    // rejections leave the draft empty (session.error surfaces instead), and
    // a successful confirm ack clears it. Dispatch is synchronous and the UI
    // opens the sheet immediately before dispatching OpenSettle, so no
    // render runs between the tap and the draft update — the only renders
    // that see an open sheet with an empty draft are exactly these cases.
    if ui.get_sheet().as_str() == "record-payment" && vm.settle.payer_name.is_empty() {
        let opener = ui.get_sheet_opener().to_string();
        ui.invoke_close_sheet();
        // The opener row may be gone (the recorded transfer left the plan):
        // restore focus to the "Who owes whom" heading instead of nowhere.
        if let Some(index) = opener
            .strip_prefix("transfer-")
            .and_then(|suffix| suffix.parse::<usize>().ok())
        {
            let remaining: usize = vm
                .settlement_plans
                .iter()
                .map(|plan| plan.transfers.len())
                .sum();
            if index >= remaining {
                ui.invoke_request_focus(ss("who-owes-whom"));
            }
        }
    }
}

fn complete_management_ui(ui: &AppWindow, completion: &ManagementOutcomeVm) -> Option<String> {
    if completion.outcome != ManagementOutcome::Published {
        return None;
    }
    let target_id = completion.target_id.to_string();
    let settings_target = ui.get_settings_group_id().as_str() == target_id;
    match completion.kind {
        ManagementOperationKind::CreateGroup => {
            ui.set_new_group_person_editor_open(false);
            ui.set_new_group_person_draft_active(false);
            ui.set_new_group_person_editing_id(ss(""));
            ui.set_new_group_person_name(ss(""));
            ui.set_new_group_person_error(ss(""));
            ui.set_new_group_person_can_submit(false);
            ui.set_new_group_person_match_id(ss(""));
            ui.set_new_group_person_match_label(ss(""));
            Some("group-chooser".to_string())
        }
        ManagementOperationKind::ImportSplitwise
            if matches!(
                ui.get_sheet().as_str(),
                "import" | "import-map" | "import-pick"
            ) =>
        {
            // The import landed: close the import sheet and clear its inputs.
            // No navigation and no focus change — the settings page stays
            // put. Guarded on the sheet so a sheet opened after the submit
            // (e.g. a member sheet) is not closed by this ack.
            ui.set_sheet(ss(""));
            ui.set_import_csv_path(ss(""));
            ui.set_import_error(ss(""));
            ui.set_import_map_rows(mrc(Vec::new()));
            ui.set_import_pick_options(mrc(Vec::new()));
            None
        }
        ManagementOperationKind::RenameGroup if settings_target => {
            ui.set_rename_editor_open(false);
            ui.set_rename_draft_active(false);
            ui.set_settings_can_save_rename(false);
            ui.set_settings_rename_error(ss(""));
            ui.set_settings_duplicate_message(ss(""));
            ui.set_settings_duplicate_open_id(ss(""));
            ui.set_settings_has_multiple_duplicates(false);
            Some("rename".to_string())
        }
        ManagementOperationKind::AddMember
            if settings_target && ui.get_sheet().as_str() == "add-member" =>
        {
            ui.set_add_person_editor_open(false);
            ui.set_add_person_name(ss(""));
            ui.set_add_person_can_submit(false);
            ui.set_add_person_error(ss(""));
            ui.set_add_person_search(ss(""));
            ui.set_add_person_no_match(ss(""));
            ui.set_add_person_match_id(ss(""));
            ui.set_add_person_match_label(ss(""));
            ui.set_sheet(ss(""));
            completion.member_id.map(|id| id.to_string())
        }
        ManagementOperationKind::RemoveMember
            if settings_target
                && ui.get_sheet().as_str() == "member"
                && completion
                    .member_id
                    .is_some_and(|id| ui.get_selected_member().id.as_str() == id.to_string()) =>
        {
            let members = ui.get_settings_members();
            let ids = (0..members.row_count())
                .filter_map(|index| members.row_data(index))
                .map(|member| member.id.to_string())
                .collect::<Vec<_>>();
            let removed_id = completion
                .member_id
                .map(|id| id.to_string())
                .unwrap_or_default();
            let position = ids.iter().position(|id| id == &removed_id);
            let next = position
                .and_then(|index| {
                    if index + 1 < ids.len() {
                        ids.get(index + 1)
                    } else if index > 0 {
                        ids.get(index - 1)
                    } else {
                        None
                    }
                })
                .cloned()
                .unwrap_or_else(|| "add-member".to_string());
            ui.set_sheet(ss(""));
            Some(next)
        }
        ManagementOperationKind::SelectIdentity
        | ManagementOperationKind::ImportSplitwise
        | ManagementOperationKind::RenameGroup
        | ManagementOperationKind::SetHomeCurrency
        | ManagementOperationKind::AddMember
        | ManagementOperationKind::JoinAsNewMember
        | ManagementOperationKind::RemoveMember => {
            // A gate join lands on home with a cleared name field.
            if completion.kind == ManagementOperationKind::JoinAsNewMember {
                ui.set_new_member_name(ss(""));
            }
            None
        }
    }
}

/// Entry point: resolves the current backend (if any) and delegates.
/// With no backend yet (first-run setup) only `OpenBackend` is meaningful.
fn dispatch(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    event: Event,
    last_form_context: &RefCell<FormContext>,
) {
    logging::log_event(&event);
    let current = storage.borrow().clone();
    let Some(backend) = current else {
        let effects = core.borrow_mut().process_event(event);
        for effect in &effects {
            logging::log_effect(effect);
        }
        for effect in effects {
            match effect {
                Effect::OpenBackend(request) => {
                    handle_open_backend(
                        ui,
                        core,
                        storage,
                        request.operation.config,
                        last_form_context,
                    );
                }
                // No backend is open, so no worker can run: answer the
                // attempt immediately with an error so `syncing` cannot
                // stick true (which would also block backend switching and
                // storage removal through the in-flight guards).
                Effect::Sync(request) => dispatch(
                    ui,
                    core,
                    storage,
                    Event::Synced {
                        attempt_id: request.operation.attempt_id,
                        integrated: 0,
                        pushed: false,
                        pending: Vec::new(),
                        version: 0,
                        model: None,
                        conflicts: 0,
                        error: Some("No storage is open.".to_string()),
                    },
                    last_form_context,
                ),
                _ => {}
            }
        }
        // Repaint like the with-backend path: on a fresh device (no backend
        // open yet) setup-form and QR-import errors must reach the setup
        // page's error line too, not just the core's view model.
        let vm = core.borrow().view();
        push_view(ui, &vm, last_form_context);
        return;
    };
    // Keep the pre-commit presentation only for local financial actions.
    // The synchronous backend publishes its authoritative view before feedback.
    let expense_action = matches!(event, Event::SubmitExpense | Event::DeleteExpense(_));
    let payment = matches!(event, Event::RecordSettlement);
    let old_expenses = expense_action.then(|| ui.get_expenses());
    let editing = expense_action.then(|| last_form_context.borrow().editing.clone());
    let old_transfers = payment.then(|| ui.get_settlement_transfers());
    let payment_count = ui.get_recorded_payments().row_count();
    let draft = payment.then(|| last_form_context.borrow().settle_open_key.clone());
    let currency = ui.get_settle_currency();
    dispatch_backend(ui, core, &backend, storage, event, last_form_context);
    if ui.get_reduced_motion() || ui.get_write_locked() || !ui.window().is_visible() {
        return;
    }
    if let Some(previous) = old_expenses {
        let current = ui.get_expenses();
        if current.row_count() < previous.row_count() {
            let ids: std::collections::HashSet<_> =
                current.iter().map(|row| row.version.to_string()).collect();
            if let Some((index, removed)) = previous
                .iter()
                .enumerate()
                .find(|(_, row)| !ids.contains(row.version.as_str()))
            {
                let mut rows: Vec<_> = current.iter().collect();
                ui.set_exiting_expense(removed.version.clone());
                rows.insert(index.min(rows.len()), removed);
                ui.set_visual_expenses(mrc(rows));
                let visual = ui.get_visual_expenses();
                let weak = ui.as_weak();
                slint::Timer::single_shot(std::time::Duration::from_millis(180), move || {
                    if let Some(ui) = weak.upgrade()
                        && ui.get_visual_expenses() == visual
                    {
                        ui.set_visual_expenses(mrc(Vec::new()));
                        ui.set_exiting_expense(ss(""));
                    }
                });
            }
        } else if ui.get_page() == "home" && ui.get_tab() == 0 {
            let id = editing.unwrap_or_default();
            let prior: std::collections::HashSet<_> =
                previous.iter().map(|row| row.version.to_string()).collect();
            if let Some(row) = current.iter().find(|row| {
                if id.is_empty() {
                    !prior.contains(row.version.as_str())
                } else {
                    row.version.as_str() == id
                }
            }) {
                ui.invoke_saved_row(row.version);
            }
        }
    }
    if let Some(previous) = old_transfers
        && ui.get_recorded_payments().row_count() > payment_count
    {
        ui.invoke_payment_saved();
        let current = ui.get_settlement_transfers();
        if let Some((index, old)) = previous.iter().enumerate().find(|(_, row)| {
            draft.as_deref()
                == Some(
                    format!(
                        "{}:{}:{}:{}",
                        row.from_id, row.to_id, row.currency, row.amount_cents
                    )
                    .as_str(),
                )
        }) {
            if let Some(remaining) = current.iter().find(|row| {
                row.from_id == old.from_id && row.to_id == old.to_id && row.currency == currency
            }) {
                ui.set_remaining_key(
                    format!("{}:{}:{}", remaining.from_id, remaining.to_id, currency).into(),
                );
            } else {
                let mut rows: Vec<_> = current.iter().collect();
                ui.set_exiting_transfer(
                    format!("{}:{}:{}", old.from_id, old.to_id, currency).into(),
                );
                rows.insert(index.min(rows.len()), old);
                ui.set_visual_settlement_transfers(mrc(rows));
                let visual = ui.get_visual_settlement_transfers();
                let weak = ui.as_weak();
                slint::Timer::single_shot(std::time::Duration::from_millis(180), move || {
                    if let Some(ui) = weak.upgrade()
                        && ui.get_visual_settlement_transfers() == visual
                    {
                        ui.set_visual_settlement_transfers(mrc(Vec::new()));
                        ui.set_exiting_transfer(ss(""));
                    }
                });
            }
        }
    }
}

/// Staged backend-switch outcome: the opened destination storage, its loaded
/// model and the storage-level pending list (used to seed the pending
/// indication on the fresh core).
type OpenedBackend = (
    Arc<dyn Storage>,
    Option<borrowchecker_core::Model>,
    Vec<Uuid>,
);

/// Open (or switch to) the backend named by the setup screen: parse the
/// form's config value, then run the shared staged open.
fn handle_open_backend(
    ui: &AppWindow,
    core: &SharedCore,
    shared: &SharedStorage,
    config_value: serde_json::Value,
    last_form_context: &RefCell<FormContext>,
) {
    let backend_kind = config_value
        .get("backend")
        .and_then(|v| v.as_str())
        .unwrap_or("git");
    let raw_backend_config = config_value
        .get("backend_config")
        .cloned()
        .unwrap_or(serde_json::json!({}));
    let parsed = match config::backend_config_from_setup(backend_kind, &raw_backend_config) {
        Ok(parsed) => parsed,
        Err(error) => {
            tracing::error!("failed to open backend: {error}");
            dispatch(
                ui,
                core,
                shared,
                Event::BackendOpened {
                    ok: false,
                    error: Some(error),
                },
                last_form_context,
            );
            return;
        }
    };
    open_parsed_backend(ui, core, shared, parsed, last_form_context);
}

/// Open (or switch to) an already-parsed backend config: the shared tail of
/// the setup-form submit path ([`handle_open_backend`]) and the QR-import
/// path — a scanned invitation decodes to the same `BackendConfig` the setup
/// form produces, so importing reuses the whole staged open unchanged.
///
/// The switch is staged: the destination is opened (bound, and initialized
/// when fresh) and validate-loaded BEFORE the current handle is replaced, so
/// a failed switch retains the old backend and core untouched. Opening
/// another backend never transfers the current dataset implicitly, and
/// credentials never carry over to a different endpoint. On success the core
/// is rebuilt on the destination dataset — revision, history, selection and
/// every in-flight attempt are dataset-specific and reset — and the shell's
/// form context is reset with it.
fn open_parsed_backend(
    ui: &AppWindow,
    core: &SharedCore,
    shared: &SharedStorage,
    mut parsed: config::BackendConfig,
    last_form_context: &RefCell<FormContext>,
) {
    // Block switching while a save is unresolved or a sync is computing: the
    // frozen operation belongs to the current backend.
    let view = core.borrow().view();
    if view.save_state != SaveState::Idle || view.syncing {
        let waiting = if view.syncing {
            "Wait for the current sync to finish before switching backends."
        } else {
            "Wait for the current save to finish before switching backends."
        };
        dispatch(
            ui,
            core,
            shared,
            Event::BackendOpened {
                ok: false,
                error: Some(waiting.to_string()),
            },
            last_form_context,
        );
        return;
    }
    let result: Result<OpenedBackend, String> = (|| {
        // The previous app-state informs the switch (read once, before the
        // staged open):
        // - credentials are kept only when the endpoint is unchanged (the
        //   secret field is never prefilled, so re-saving settings doesn't
        //   wipe the stored PAT/key); credentials never carry to a different
        //   endpoint and are never copied into the stash below;
        // - the local repo dir is REUSED when the remote URL is unchanged,
        //   so switching back to Git never re-downloads into a new hashed
        //   dir and orphans the existing clone;
        // - switching AWAY from Git stashes the previous Git remote URL and
        //   repo dir in the app-state file, so the setup form can be
        //   prefilled on re-entry — including after an app restart.
        let old_state = config::read_app_state();
        match (&mut parsed, old_state.as_ref()) {
            (config::BackendConfig::Git(new_git), Some(config::BackendConfig::Git(old)))
                if old.remote_url == new_git.remote_url =>
            {
                if new_git.credentials.is_empty() {
                    new_git.credentials = old.credentials.clone();
                }
                new_git.repo_dir = old.repo_dir.clone();
            }
            (config::BackendConfig::Git(new_git), Some(config::BackendConfig::Json(old_json))) => {
                if let Some(stash) = &old_json.previous_git
                    && stash.remote_url == new_git.remote_url.as_deref().unwrap_or("")
                {
                    new_git.repo_dir = stash.repo_dir.clone();
                }
            }
            (config::BackendConfig::Json(new_json), Some(config::BackendConfig::Git(old))) => {
                new_json.previous_git = Some(config::StashedGitConfig {
                    remote_url: old.remote_url.clone().unwrap_or_default(),
                    repo_dir: old.repo_dir.clone(),
                });
            }
            (
                config::BackendConfig::Json(new_json),
                Some(config::BackendConfig::Json(old_json)),
            ) => {
                // Re-saving JSON settings keeps the stash alive.
                new_json.previous_git = old_json.previous_git.clone();
            }
            _ => {}
        }
        // Stage: open (binds; initializes a fresh remote's dataset) and
        // validate-load the destination BEFORE replacing the current handle.
        let backend =
            config::open_storage(&parsed, persist::reducer()).map_err(|e| e.to_string())?;
        // F3: load with the storage-level pending list so the fresh core can
        // seed the pending indication (the session flags are #[serde(skip)]).
        let (loaded, pending) = persist::load_strict_with_pending(&*backend).map_err(|e| {
            tracing::error!("destination load failed: {e}");
            persist::load_error_message(&e).to_string()
        })?;
        config::write_app_state(&parsed).map_err(|e| e.to_string())?;
        tracing::info!(backend = %parsed.describe(), "backend opened");
        Ok((Arc::from(backend), loaded, pending))
    })();
    match result {
        Ok((backend, loaded, pending)) => {
            *shared.borrow_mut() = Some(backend);
            // Fresh core on the destination dataset. Callbacks see it through
            // the shared slot; stale in-flight responses cannot match the new
            // core's fresh attempt sequence.
            let mut model = loaded.unwrap_or_default();
            seed_pending_indication(&mut model, &pending);
            *core.borrow_mut() = Core::new_with(BorrowChecker, model);
            *last_form_context.borrow_mut() = FormContext::initial();
            refresh_secret_store_warning(ui);
            refresh_has_storage(ui);
            dispatch(ui, core, shared, Event::LoadHistory, last_form_context);
        }
        Err(error) => {
            // The old handle and core are retained untouched.
            tracing::error!("failed to open backend: {error}");
            dispatch(
                ui,
                core,
                shared,
                Event::BackendOpened {
                    ok: false,
                    error: Some(error),
                },
                last_form_context,
            );
        }
    }
}

/// Execute the confirmed storage removal: unconfigure the device (delete the
/// app-state) and delete the backend's local data. Every group lives in this
/// one dataset, so all of them are removed with it. The remote is never
/// touched; re-adding the same remote later re-downloads its data as an
/// explicit user action.
///
/// When no backend handle exists — the backend failed to open, e.g. on data
/// the current build cannot parse — the local data is located from the saved
/// app-state and deleted directly; otherwise a stale clone would survive the
/// removal and be reused by the next onboarding of the same remote.
///
/// Order matters: the app-state is deleted BEFORE the local data, so a failed
/// clear can never leave a configured backend pointing at deleted data (the
/// next sync would resurrect everything). A clear failure rolls the app-state
/// back and retains the old handle and core untouched. Blocked while a save is
/// unresolved, mirroring the backend-switch guard.
fn remove_storage(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    last_form_context: &RefCell<FormContext>,
) {
    let view = core.borrow().view();
    if view.save_state != SaveState::Idle || view.syncing {
        let waiting = if view.syncing {
            "Wait for the current sync to finish before removing the storage."
        } else {
            "Wait for the current save to finish before removing the storage."
        };
        dispatch(
            ui,
            core,
            storage,
            Event::StorageRemoveFailed(waiting.to_string()),
            last_form_context,
        );
        return;
    }
    let previous = config::read_app_state();
    let description = previous.as_ref().map(|config| config.describe());
    if let Err(error) = config::remove_app_state() {
        tracing::error!("failed to remove the app-state: {error}");
        dispatch(
            ui,
            core,
            storage,
            Event::StorageRemoveFailed(format!("Couldn't remove the storage: {error}")),
            last_form_context,
        );
        return;
    }
    // Wipe the local data through the live handle when one exists; without a
    // handle (the backend failed to open), locate it from the saved app-state
    // so a stale clone cannot survive and be reused on the next onboarding.
    let cleared = match storage.borrow().clone() {
        Some(backend) => backend.clear(),
        None => previous.as_ref().map_or(Ok(()), config::clear_local_data),
    };
    if let Err(error) = cleared {
        tracing::error!("failed to clear the storage: {error}");
        // Roll the config back so the device keeps a working backend.
        if let Some(config) = &previous {
            let _ = config::write_app_state(config);
        }
        dispatch(
            ui,
            core,
            storage,
            Event::StorageRemoveFailed(format!("Couldn't remove the storage: {error}")),
            last_form_context,
        );
        return;
    }
    // Success: drop the handle, rebuild a fresh core (the old model held every
    // group of the removed dataset), and land on first-run setup.
    *storage.borrow_mut() = None;
    *core.borrow_mut() = Core::new_with(BorrowChecker, borrowchecker_core::Model::default());
    *last_form_context.borrow_mut() = FormContext::initial();
    ui.set_setup_return_page(ss(""));
    ui.set_remove_storage_armed(false);
    refresh_has_storage(ui);
    refresh_invite_available(ui);
    if let Some(description) = description {
        tracing::info!(backend = %description, "storage removed");
    }
    dispatch(
        ui,
        core,
        storage,
        Event::EnterBackendSetup,
        last_form_context,
    );
}

/// Scan-session state shared between the scan worker thread and the UI
/// thread. Every field is `Send`: the worker only sends events into the
/// channel, and the UI thread pulls them in [`drain_scan_events`] — the
/// shell's `Rc` core never crosses to the worker thread.
static SCAN_STATE: Mutex<ScanState> = Mutex::new(ScanState {
    rx: None,
    stop: None,
    handle: None,
});

struct ScanState {
    rx: Option<std::sync::mpsc::Receiver<scan::ScanEvent>>,
    stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// A finished sync computation handed back from the sync worker thread to the
/// UI thread: the report event plus the shell-side remote-recovery flag
/// derived from the same report. Every field is `Send`. The channel lives on
/// the per-app [`FormContext`] (not a global): the worker only sends its
/// outcome into it, and the UI thread pulls it in [`drain_sync_outcomes`] —
/// the shell's `Rc` core never crosses to the worker thread.
struct SyncOutcome {
    event: Event,
    remote_recovery: bool,
}

// The form context wired in `wire_callbacks`, kept on the UI thread so the
// lazily started sync pump timer (created inside UI callbacks, where a window
// context exists) can reach the same context the dispatch path uses.
// The pump timer is started on the first sync; production only — under the
// testing backend's no-event-loop init a timer never fires, so tests pump via
// `testing::wait_for_sync` instead.
thread_local! {
    static WIRED_FORM_CONTEXT: RefCell<Option<Rc<RefCell<FormContext>>>> =
        const { RefCell::new(None) };
    static SYNC_PUMP_TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

/// Run one sync attempt against storage and build its report. Runs on the sync
/// worker thread: the UI event loop must stay free so the sync arrow keeps
/// spinning while the storage call computes.
fn compute_sync_outcome(backend: &dyn Storage, attempt_id: u64) -> SyncOutcome {
    let (integrated, pushed, pending, failure, conflicts) = match backend.sync() {
        Ok(report) => (
            report.integrated,
            report.pushed,
            report.pending,
            report.failure,
            report.conflicts,
        ),
        Err(error) => {
            let pending = backend
                .load()
                .ok()
                .flatten()
                .map(|state| state.pending)
                .unwrap_or_default();
            (0, false, pending, Some(error), 0)
        }
    };
    tracing::debug!(
        attempt_id,
        integrated,
        pushed,
        pending = pending.len(),
        failed = failure.is_some(),
        "sync executed"
    );
    // Hydrate whenever the sync integrated remote events — even
    // when a failure followed the retained integration (the
    // contract requires hydration on failed publication too).
    let model = if integrated > 0 {
        match persist::load_reconciliation(backend) {
            Ok(model) => model,
            Err(error) => {
                tracing::error!("failed to reload after sync: {error}");
                None
            }
        }
    } else {
        None
    };
    let version = backend.current_version().unwrap_or(0);
    // Offer the in-app recovery path when the remote is
    // authoritatively uninitialized but the local store is
    // established (protocol section 7): the explicit initializer
    // publishes the manifest alone and the sync can be retried.
    // Any other sync outcome clears the offer.
    let remote_recovery = match &failure {
        Some(StorageError::RemoteUninitialized) => backend
            .load()
            .ok()
            .flatten()
            .is_some_and(|state| state.manifest.is_some()),
        _ => false,
    };
    // The core hydrates the integrated model BEFORE recording any
    // error, so the real SyncReport failure passes through: core
    // records session.sync_error and notifies (surfaced as the
    // toast) instead of the shell masking the failure.
    let event = Event::Synced {
        attempt_id,
        integrated,
        pushed,
        pending,
        version,
        model: model.map(Box::new),
        conflicts,
        error: failure.map(|error| persist::sync_error_message(&error)),
    };
    SyncOutcome {
        event,
        remote_recovery,
    }
}

/// Spawn the sync worker for one attempt. The core admits at most one
/// in-flight sync, so any previous worker has already delivered its outcome;
/// joining it just reclaims its thread (outside the `FormContext` borrow,
/// like [`stop_scan_session`] joins outside its state lock).
fn spawn_sync_worker(
    backend: Arc<dyn Storage>,
    attempt_id: u64,
    last_form_context: &RefCell<FormContext>,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let outcome = compute_sync_outcome(&*backend, attempt_id);
        // If the UI side is gone (window closed), drop the outcome silently.
        let _ = tx.send(outcome);
    });
    let previous = {
        let mut context = last_form_context.borrow_mut();
        context.sync_outcome_rx = Some(rx);
        context.sync_worker.replace(handle)
    };
    if let Some(previous) = previous {
        let _ = previous.join();
    }
}

/// Start the sync pump timer once, on the first sync. Must run inside a UI
/// callback (a live window context) — a timer started before the event loop
/// would not register. Under the no-event-loop testing backend this no-ops;
/// tests pump via [`testing::wait_for_sync`] instead.
fn ensure_sync_pump_timer(ui: &AppWindow, core: &SharedCore, storage: &SharedStorage) {
    SYNC_PUMP_TIMER.with(|slot| {
        if slot.borrow().is_some() {
            return;
        }
        let timer = slint::Timer::default();
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(50),
            move || {
                let Some(ui) = ui_handle.upgrade() else {
                    // Window gone (e.g. Android activity hidden): stop the
                    // pump for good instead of firing a no-op forever.
                    SYNC_PUMP_TIMER.with(|slot| {
                        if let Some(timer) = slot.borrow().as_ref() {
                            timer.stop();
                        }
                        *slot.borrow_mut() = None;
                    });
                    return;
                };
                let Some(context) = WIRED_FORM_CONTEXT.with(|slot| slot.borrow().clone()) else {
                    return;
                };
                drain_sync_outcomes(&ui, &core, &storage, context.as_ref());
            },
        );
        *slot.borrow_mut() = Some(timer);
    });
}

/// Move finished sync outcomes from the worker's channel into the UI. The
/// production pump is the [`SYNC_PUMP_TIMER`] firing on the UI thread; tests
/// call this directly through [`testing::wait_for_sync`].
fn drain_sync_outcomes(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    last_form_context: &RefCell<FormContext>,
) {
    let outcomes: Vec<SyncOutcome> = {
        let context = last_form_context.borrow();
        match &context.sync_outcome_rx {
            Some(rx) => rx.try_iter().collect(),
            None => Vec::new(),
        }
    };
    for outcome in outcomes {
        last_form_context.borrow_mut().remote_recovery = outcome.remote_recovery;
        dispatch(ui, core, storage, outcome.event, last_form_context);
    }
}

/// Stop any running scan session and reap its worker thread. Called on
/// cancel, on decode/failure, and before starting a new session.
fn stop_scan_session() {
    let (stop, handle) = {
        let mut state = SCAN_STATE.lock().unwrap();
        // Drop the channel too: stale events from a finished session must
        // not drain into a later one (the worker's sends now fail silently).
        state.rx = None;
        (state.stop.take(), state.handle.take())
    };
    if let Some(stop) = stop {
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(handle) = handle {
        let _ = handle.join();
    }
}

/// Move pending scan events from the worker's channel into the UI. The
/// production pump is a Slint timer firing on the UI thread; tests call this
/// directly (the testing backend runs no event loop, so timers never fire).
fn drain_scan_events(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    last_form_context: &RefCell<FormContext>,
) {
    let events: Vec<scan::ScanEvent> = {
        let state = SCAN_STATE.lock().unwrap();
        match &state.rx {
            Some(rx) => rx.try_iter().collect(),
            None => Vec::new(),
        }
    };
    for event in events {
        apply_scan_event(ui, core, storage, last_form_context, event);
    }
}

/// Apply one scan event on the UI thread. `Decoded` imports through the same
/// staged open the setup form uses ([`open_parsed_backend`]); every failure
/// surfaces through `Event::BackendOpened { ok: false }`, which the core
/// renders into the setup page's error line.
fn apply_scan_event(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    last_form_context: &RefCell<FormContext>,
    event: scan::ScanEvent,
) {
    match event {
        scan::ScanEvent::Status(message) => ui.set_scan_status(ss(message)),
        scan::ScanEvent::Preview(frame) => ui.set_scan_frame(gray_frame_image(&frame)),
        scan::ScanEvent::Decoded(payload) => {
            // The payload is a secret (the QR image is the secret): never log it.
            stop_scan_session();
            ui.set_scan_status(ss("Opening storage…"));
            match invitation::decode_invitation(&payload) {
                Ok(config) => {
                    open_parsed_backend(ui, core, storage, config, last_form_context);
                }
                Err(error) => {
                    tracing::warn!(%error, "invitation import decode failed");
                    dispatch(
                        ui,
                        core,
                        storage,
                        Event::BackendOpened {
                            ok: false,
                            error: Some(error),
                        },
                        last_form_context,
                    );
                }
            }
            close_scan_overlay(ui);
        }
        scan::ScanEvent::Failed(error) => {
            stop_scan_session();
            tracing::warn!(%error, "invitation scan failed");
            dispatch(
                ui,
                core,
                storage,
                Event::BackendOpened {
                    ok: false,
                    error: Some(error),
                },
                last_form_context,
            );
            close_scan_overlay(ui);
        }
    }
}

/// Hide the scan overlay and drop the last preview frame.
fn close_scan_overlay(ui: &AppWindow) {
    ui.set_scan_active(false);
    ui.set_scan_status(ss(""));
    ui.set_scan_frame(slint::Image::default());
}

/// Convert a grayscale preview frame into a Slint image. The camera's Y
/// plane already is grayscale; it is expanded to RGB here because Slint's
/// gray8 image format is behind a non-default feature.
fn gray_frame_image(frame: &scan::GrayFrame) -> slint::Image {
    let mut buffer =
        slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(frame.width as u32, frame.height as u32);
    for (pixel, &gray) in buffer.make_mut_slice().iter_mut().zip(frame.pixels.iter()) {
        *pixel = slint::Rgb8Pixel {
            r: gray,
            g: gray,
            b: gray,
        };
    }
    slint::Image::from_rgb8(buffer)
}

fn dispatch_backend(
    ui: &AppWindow,
    core: &SharedCore,
    backend: &Arc<dyn Storage>,
    shared: &SharedStorage,
    event: Event,
    last_form_context: &RefCell<FormContext>,
) {
    if matches!(&event, Event::RetryLoad) {
        let event = match persist::load_strict_with_pending(backend) {
            Ok((model, pending)) => {
                // ModelLoaded replaces the whole model, session included, so
                // re-seed the pending indication the cold start would show.
                let mut model = model.unwrap_or_default();
                seed_pending_indication(&mut model, &pending);
                Event::ModelLoaded(Box::new(model))
            }
            Err(error) => {
                tracing::error!("failed to reload state: {error}");
                Event::LoadFailed(persist::load_error_message(&error).to_string())
            }
        };
        dispatch(ui, core, shared, event, last_form_context);
        return;
    }
    let screen_before = core.borrow().view().screen;
    let effects = core.borrow().process_event(event);
    for effect in &effects {
        logging::log_effect(effect);
    }
    let screen_after = core.borrow().view().screen;
    if screen_before != screen_after {
        tracing::debug!(from = ?screen_before, to = ?screen_after, "screen changed");
    }
    // Emit an in-flight read (group load, save, sync) before executing its
    // effect. Reads and saves are synchronous in this MVP, but the UI still
    // receives the in-progress state rather than only the completed
    // success/failure state; sync computes on a worker thread, so its
    // in-progress state — the spinning sync arrow — stays on screen for the
    // whole computation.
    let in_flight = core.borrow().view();
    if projects_in_flight_view(&in_flight) {
        push_view(ui, &in_flight, last_form_context);
    }
    for effect in effects {
        match effect {
            Effect::Render(_) => {}
            Effect::OpenBackend(request) => {
                // The switch replaces the core; any remaining effects from the
                // old core are stale and must not run against the new state.
                handle_open_backend(
                    ui,
                    core,
                    shared,
                    request.operation.config,
                    last_form_context,
                );
                return;
            }
            Effect::Sync(request) => {
                let attempt_id = request.operation.attempt_id;
                // Compute the sync on a worker thread so the UI event loop
                // stays free: the in-flight view pushed above already shows
                // the spinning sync arrow, and it keeps animating until the
                // report arrives. The report is pumped back into dispatch on
                // the UI thread by the sync pump timer (production) or
                // testing::wait_for_sync (tests).
                spawn_sync_worker(backend.clone(), attempt_id, last_form_context);
                ensure_sync_pump_timer(ui, core, shared);
            }
            Effect::Persist(request) => {
                let original = request.operation;
                let op = match persist::prepare_operation(backend, &original) {
                    Ok(op) => op,
                    Err(error) => {
                        tracing::error!("failed to prepare state: {error}");
                        let attempt_id = original.attempt_id;
                        let change_id = original.change_id;
                        dispatch(
                            ui,
                            core,
                            shared,
                            Event::SaveFailed {
                                attempt_id,
                                operation: original,
                                failure: persist::save_failure(&error, change_id),
                            },
                            last_form_context,
                        );
                        continue;
                    }
                };
                match persist::commit_prepared(backend, &op) {
                    Ok(version) => {
                        tracing::debug!(change_id = %op.change_id, version, "persisted");
                        dispatch(
                            ui,
                            core,
                            shared,
                            Event::SaveSucceeded {
                                change_id: op.change_id,
                                version,
                                attempt_id: op.attempt_id,
                            },
                            last_form_context,
                        )
                    }
                    Err(error) if persist::outcome_unknown(&error) => {
                        // The commit may have reached durable storage before
                        // the error. Check its durable ID; never blindly
                        // retry the write.
                        tracing::warn!("save outcome is unknown after error: {error}");
                        let change_id = op.change_id;
                        let attempt_id = op.attempt_id;
                        dispatch(
                            ui,
                            core,
                            shared,
                            Event::SaveUnknown {
                                operation: op,
                                attempt_id,
                            },
                            last_form_context,
                        );
                        dispatch(
                            ui,
                            core,
                            shared,
                            Event::CheckSaveOutcome { change_id },
                            last_form_context,
                        );
                    }
                    Err(error) => {
                        tracing::error!("failed to persist state: {error}");
                        let change_id = op.change_id;
                        dispatch(
                            ui,
                            core,
                            shared,
                            Event::SaveFailed {
                                attempt_id: op.attempt_id,
                                operation: op,
                                failure: persist::save_failure(&error, change_id),
                            },
                            last_form_context,
                        );
                    }
                }
            }
            Effect::LookupChange(request) => {
                let op = request.operation;
                let change_id = op.change_id;
                let attempt_id = op.attempt_id;
                match persist::lookup_change(backend, &op.operation) {
                    Ok((Some(LookupOutcome::CommittedIdentical), storage_version)) => dispatch(
                        ui,
                        core,
                        shared,
                        Event::SaveOutcomeChecked {
                            change_id,
                            outcome: SaveOutcome::Committed,
                            storage_version,
                            attempt_id,
                        },
                        last_form_context,
                    ),
                    Ok((None, storage_version)) => dispatch(
                        ui,
                        core,
                        shared,
                        Event::SaveOutcomeChecked {
                            change_id,
                            outcome: SaveOutcome::Absent,
                            storage_version,
                            attempt_id,
                        },
                        last_form_context,
                    ),
                    Ok((Some(LookupOutcome::CommittedDifferent), _)) => {
                        tracing::error!(
                            "save integrity error: change {change_id} was committed with different content"
                        );
                        dispatch(
                            ui,
                            core,
                            shared,
                            Event::SaveFailed {
                                attempt_id,
                                operation: op.operation,
                                failure: SaveFailure::IntegrityError { change_id },
                            },
                            last_form_context,
                        );
                    }
                    Err(error) => {
                        tracing::error!("failed to check save outcome: {error}");
                        dispatch(
                            ui,
                            core,
                            shared,
                            Event::SaveOutcomeCheckFailed {
                                change_id,
                                attempt_id,
                            },
                            last_form_context,
                        );
                    }
                }
            }
            Effect::ReloadModel(request) => {
                let change_id = request.operation.change_id;
                let attempt_id = request.operation.attempt_id;
                let allow_empty = request.operation.allow_empty;
                match persist::load_reconciliation(backend) {
                    Ok(Some(model)) => dispatch(
                        ui,
                        core,
                        shared,
                        Event::Reconciled(Box::new(model), attempt_id),
                        last_form_context,
                    ),
                    Ok(None) if allow_empty => dispatch(
                        ui,
                        core,
                        shared,
                        Event::Reconciled(Box::default(), attempt_id),
                        last_form_context,
                    ),
                    Ok(None) => dispatch(
                        ui,
                        core,
                        shared,
                        Event::ReconcileFailed {
                            change_id,
                            attempt_id,
                        },
                        last_form_context,
                    ),
                    Err(error) => {
                        tracing::error!("failed to refresh saved data: {error}");
                        dispatch(
                            ui,
                            core,
                            shared,
                            Event::ReconcileFailed {
                                change_id,
                                attempt_id,
                            },
                            last_form_context,
                        );
                    }
                }
            }
            Effect::FetchFxRates(request) => {
                let base = request.operation.base.clone();
                let (date, rates, error) = fetch_fx_rates(&base);
                dispatch(
                    ui,
                    core,
                    shared,
                    Event::FxRatesLoaded {
                        base,
                        date,
                        rates,
                        error,
                    },
                    last_form_context,
                );
            }
            Effect::ReadGroup(request) => {
                let op = request.operation;
                match persist::read_group(backend, op.group_id) {
                    Some(data) => dispatch(
                        ui,
                        core,
                        shared,
                        Event::GroupLoaded {
                            group_id: op.group_id,
                            generation: op.generation,
                            data,
                        },
                        last_form_context,
                    ),
                    None => {
                        tracing::error!("failed to load group {}", op.group_id);
                        dispatch(
                            ui,
                            core,
                            shared,
                            Event::GroupLoadFailed {
                                group_id: op.group_id,
                                generation: op.generation,
                            },
                            last_form_context,
                        );
                    }
                }
            }
            Effect::ReadHistory(request) => match persist::read_history(backend) {
                Ok(entries) => dispatch(
                    ui,
                    core,
                    shared,
                    Event::HistoryLoaded {
                        generation: request.operation.generation,
                        entries,
                    },
                    last_form_context,
                ),
                Err(error) => {
                    tracing::error!("failed to read history: {error}");
                    dispatch(
                        ui,
                        core,
                        shared,
                        Event::LoadFailed(persist::load_error_message(&error).to_string()),
                        last_form_context,
                    );
                }
            },
            Effect::Notify(request) => {
                let message = request.operation.message;
                ui.set_toast(ss(message.clone()));
                // Auto-dismiss the toast after a few seconds. The timer only
                // clears the toast if it is still the same message, and a newer
                // toast replaces (cancels) the pending timer.
                let ui_handle = ui.as_weak();
                let timer = slint::Timer::default();
                timer.start(
                    slint::TimerMode::SingleShot,
                    std::time::Duration::from_millis(4000),
                    move || {
                        if let Some(ui) = ui_handle.upgrade() {
                            // Only clear if this toast is still the one on screen.
                            if *ui.get_toast() == *message {
                                ui.set_toast(ss(""));
                            }
                        }
                    },
                );
                last_form_context.borrow_mut().toast_timer = Some(timer);
            }
        }
    }
    let vm = core.borrow().view();
    let focus_target = {
        let mut context = last_form_context.borrow_mut();
        match vm.management_outcome.as_ref() {
            Some(completion)
                if context.handled_management_outcome != Some(completion.change_id) =>
            {
                context.handled_management_outcome = Some(completion.change_id);
                logging::log_management_outcome(
                    &completion.kind,
                    &completion.outcome,
                    &completion.target_id,
                );
                complete_management_ui(ui, completion)
            }
            _ => None,
        }
    };
    push_view(ui, &vm, last_form_context);
    if let Some(target) = focus_target {
        ui.invoke_request_focus(ss(target));
    }
    // Re-propose the settlement plan when an event cleared it while the
    // Balances tab is active (recorded-payment ack, expense submit/delete
    // ack, sync/reconcile reload). Guarded inside so this never dispatches
    // on every render or loops against core's own blocks.
    maybe_propose_settlement_plan(ui, core, shared, last_form_context);
}

fn back_action(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    last_form_context: &RefCell<FormContext>,
) -> bool {
    if ui.get_keyboard_height() > 0.0 && !ui.get_ime_back_consumed() {
        ui.invoke_hide_ime();
        return true;
    }
    if ui.get_split_screen_open() {
        // Platform Back / Escape from the split screen discards the visit:
        // close the screen (focus returns to the opener) and route through
        // the same close path as the on-screen Back button, exactly once —
        // core restores the snapshot taken when the screen opened. The Rust
        // on_back_pressed handler replaces the inline .slint one, so this
        // branch must exist here; the open-flag check keeps the two paths
        // from ever double-handling.
        ui.invoke_close_split_screen();
        ui.set_last_event(ss("split_screen_cancelled"));
        ui.invoke_split_screen_cancelled();
        return true;
    }
    if !ui.get_sheet().is_empty() {
        let sheet = ui.get_sheet().to_string();
        ui.invoke_close_sheet();
        // Hardware Back dismisses the record-payment draft in core too (the
        // on-screen dismiss path routes through on_dismiss_sheet instead).
        if sheet == "record-payment" {
            dispatch(ui, core, storage, Event::DismissSettle, last_form_context);
        }
        return true;
    }
    if ui.get_page().as_str() == "group-new" && ui.get_new_group_person_editor_open() {
        ui.set_new_group_person_editor_open(false);
        if ui.get_new_group_person_name().is_empty()
            && ui.get_new_group_person_editing_id().is_empty()
        {
            ui.set_new_group_person_draft_active(false);
        }
        return true;
    }
    if ui.get_page().as_str() == "group-settings" && ui.get_rename_editor_open() {
        ui.set_rename_editor_open(false);
        return true;
    }
    let (core_screen, dispute_return_screen) = {
        let view = core.borrow().view();
        (view.screen, view.dispute_return_screen)
    };
    if core_screen == Screen::Dispute && dispute_return_screen == Some(Screen::GroupSettings) {
        dispatch(
            ui,
            core,
            storage,
            Event::Navigate(Screen::GroupSettings),
            last_form_context,
        );
        return true;
    }
    if matches!(core_screen, Screen::GroupNew | Screen::GroupSettings) {
        dispatch(
            ui,
            core,
            storage,
            Event::Navigate(Screen::GroupDetail),
            last_form_context,
        );
        return true;
    }
    let page_screen = screen_for_page(ui.get_page().as_str());
    match page_screen {
        Screen::BackendSetup if !ui.get_setup_return_page().is_empty() => {
            if ui.get_setup_busy() {
                return true;
            }
            if ui.get_editing_storage() {
                // Reload the saved selection, dropping the unsaved form.
                ui.invoke_storage_clicked();
            } else {
                ui.invoke_invite_qr_close();
                let destination = screen_for_page(ui.get_setup_return_page().as_str());
                dispatch(
                    ui,
                    core,
                    storage,
                    Event::Navigate(destination),
                    last_form_context,
                );
            }
            true
        }
        Screen::Editor | Screen::Dispute => {
            dispatch(
                ui,
                core,
                storage,
                Event::Navigate(Screen::GroupDetail),
                last_form_context,
            );
            // Back from the expense form discards the in-progress draft or
            // edit, so it cannot be resumed later.
            if page_screen == Screen::Editor {
                dispatch(ui, core, storage, Event::DiscardDraft, last_form_context);
            }
            true
        }
        // Home and onboarding have no parent screen in the PoC surface.
        _ => false,
    }
}

fn set_custom_share_local(ui: &AppWindow, entity_id: &str, input: &str) {
    let shares = ui.get_custom_shares();
    for index in 0..shares.row_count() {
        let Some(mut share) = shares.row_data(index) else {
            continue;
        };
        if share.entity_id.as_str() == entity_id {
            share.input = ss(input);
            shares.set_row_data(index, share);
        }
    }
    let rows = ui.get_split_rows();
    for index in 0..rows.row_count() {
        let Some(mut row) = rows.row_data(index) else {
            continue;
        };
        if row.entity_id.as_str() == entity_id {
            row.input = ss(input);
            rows.set_row_data(index, row);
        }
    }
}

fn set_participant_local(ui: &AppWindow, entity_id: &str, checked: bool) {
    let participants = ui.get_equal_participants();
    for index in 0..participants.row_count() {
        let Some(mut participant) = participants.row_data(index) else {
            continue;
        };
        if participant.id.as_str() == entity_id {
            participant.checked = checked;
            participants.set_row_data(index, participant);
        }
    }
    let rows = ui.get_split_rows();
    for index in 0..rows.row_count() {
        let Some(mut row) = rows.row_data(index) else {
            continue;
        };
        if row.entity_id.as_str() == entity_id {
            row.included = checked;
            rows.set_row_data(index, row);
        }
    }
    let pills = ui.get_split_pills();
    for index in 0..pills.row_count() {
        let Some(mut pill) = pills.row_data(index) else {
            continue;
        };
        if pill.id.as_str() == entity_id {
            pill.checked = checked;
            pills.set_row_data(index, pill);
        }
    }
}

fn update_new_group_person_name(ui: &AppWindow, text: &str) {
    ui.set_new_group_person_name(ss(text));
    ui.set_new_group_person_can_submit(!ui.get_write_locked() && !text.trim().is_empty());
    // There is no global person directory to match against; staged people are
    // always new group-local member records.
    ui.set_new_group_person_match_id(ss(""));
    ui.set_new_group_person_match_label(ss(""));
}

fn update_rename_local(ui: &AppWindow, vm: &ViewModel, text: &str) {
    ui.set_rename_draft_value(ss(text));
    let trimmed = text.trim();
    let group = vm.group_settings.group.as_ref();
    let group_name = group.map(|group| group.display_name.as_str()).unwrap_or("");
    let matches = vm
        .groups
        .iter()
        .filter(|group| {
            Some(group.id) != vm.group_settings.group.as_ref().map(|g| g.id)
                && group.display_name == trimmed
        })
        .collect::<Vec<_>>();
    ui.set_settings_can_save_rename(
        !trimmed.is_empty()
            && trimmed != group_name
            && matches.is_empty()
            && vm.group_settings.can_rename,
    );
    ui.set_settings_duplicate_message(ss(if trimmed.is_empty() || matches.is_empty() {
        String::new()
    } else {
        format!("A group named {trimmed} already exists.")
    }));
    ui.set_settings_duplicate_open_id(ss(if matches.len() == 1 {
        matches[0].id.to_string()
    } else {
        String::new()
    }));
    ui.set_settings_has_multiple_duplicates(matches.len() > 1);
}

fn update_add_person_name(ui: &AppWindow, vm: &ViewModel, text: &str) {
    ui.set_add_person_name(ss(text));
    let trimmed = text.trim();
    let group_name = vm
        .group_settings
        .group
        .as_ref()
        .map(|group| group.display_name.as_str())
        .unwrap_or("");
    ui.set_add_person_can_submit(
        !group_name.is_empty() && vm.group_settings.can_rename && !ui.get_write_locked(),
    );
    // Membership is group-local: no existing-person match is offered.
    ui.set_add_person_match_id(ss(""));
    ui.set_add_person_match_label(ss(""));
    ui.set_add_person_consequence(ss(if group_name.is_empty() {
        String::new()
    } else if trimmed.is_empty() {
        format!("This adds a new member to {group_name}. Membership is local to this group.")
    } else {
        format!("This adds {trimmed} to {group_name}. Membership is local to this group.")
    }));
}

fn update_add_person_search(ui: &AppWindow, text: &str) {
    ui.set_add_person_search(ss(text));
    // No directory of existing people exists in the Group-only model.
    ui.set_addable_people_count(0);
    ui.set_addable_people(mrc(Vec::new()));
    ui.set_add_person_no_match(ss(if text.is_empty() {
        String::new()
    } else {
        format!("No people match \"{text}\".")
    }));
}

fn projects_in_flight_view(vm: &ViewModel) -> bool {
    vm.loading_group || vm.syncing || matches!(vm.save_state, SaveState::Saving { .. })
}

fn recovery_matches_ui(ui: &AppWindow, vm: &ViewModel) -> bool {
    let sheet = ui.get_sheet();
    if sheet.is_empty() {
        return true;
    }
    let Some(operation) = vm.management_operation.as_ref() else {
        return false;
    };
    let target_matches =
        operation.target_id.to_string().as_str() == ui.get_settings_group_id().as_str();
    match sheet.as_str() {
        "member" => {
            operation.kind == ManagementOperationKind::RemoveMember
                && target_matches
                && operation
                    .member_id
                    .is_some_and(|id| ui.get_selected_member().id.as_str() == id.to_string())
        }
        "add-member" => target_matches && operation.kind == ManagementOperationKind::AddMember,
        _ => false,
    }
}

fn recovery_event(vm: &ViewModel) -> Option<Event> {
    match vm.recovery_action {
        Some(RecoveryAction::RetrySave) => Some(Event::RetrySave),
        Some(RecoveryAction::CheckSaveOutcome) => vm
            .save_state
            .change_id()
            .map(|change_id| Event::CheckSaveOutcome { change_id }),
        // The core's RetrySave event is also the typed entry point for its
        // authoritative reconciliation read.
        Some(RecoveryAction::ReloadModel) => Some(Event::RetrySave),
        None => None,
    }
}

/// The current group the shell acts on for member-scoped callbacks.
fn current_group_id(vm: &ViewModel) -> Option<Uuid> {
    vm.group.as_ref().map(|group| group.id).or_else(|| {
        vm.groups
            .iter()
            .find(|group| group.is_current)
            .map(|group| group.id)
    })
}

/// Propose a settlement plan when the Balances tab is showing and no proposal
/// is in effect for the current group (plans were cleared by a financial
/// change, an ack, a group switch or a reload — or never requested yet).
///
/// The guards mirror core's own blocks (dispute, unresolved save, no group)
/// so the proposal never raises a core error notification, and the
/// requested-flag check prevents dispatch loops: a proposal — even an empty
/// or failed one — marks the plan requested for the current group.
///
/// Re-proposal is allowed while the record-payment sheet is open: a stale
/// confirm clears the plans and tells the user to review the refreshed plan,
/// so the plan must refresh behind the scrim and be visible the moment the
/// sheet closes. The sheet shows the draft (not the plan), so a refresh behind
/// it never disturbs the open draft, and the requested-flag guard still
/// prevents loops.
fn maybe_propose_settlement_plan(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    last_form_context: &RefCell<FormContext>,
) {
    if ui.get_page().as_str() != "home" || ui.get_tab() != 1 {
        return;
    }
    let vm = core.borrow().view();
    if vm.group.is_none()
        || vm.group.as_ref().is_some_and(|group| group.disputed)
        || vm.save_state != SaveState::Idle
        || vm.loading_group
        || vm.settlement_plan_requested
    {
        return;
    }
    drop(vm);
    dispatch(
        ui,
        core,
        storage,
        Event::ProposeSettlementPlan,
        last_form_context,
    );
}

/// Use the transport parser for both live forms and screenshot fixtures.
pub fn repository_auth(url: slint::SharedString) -> slint::SharedString {
    use borrowchecker_storage_git::transport::Remote;
    match Remote::parse(url.trim()) {
        Ok(Remote::Ssh(_)) => ss("ssh"),
        Ok(Remote::Https(_)) => ss("https"),
        _ => ss(""),
    }
}

fn wire_callbacks(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    last_form_context: &Rc<RefCell<FormContext>>,
) {
    // Register the form context for the sync pump timer, which is started
    // lazily inside UI callbacks (see ensure_sync_pump_timer).
    WIRED_FORM_CONTEXT.with(|slot| *slot.borrow_mut() = Some(last_form_context.clone()));
    macro_rules! wire {
        ($method:ident, ($($arg:ident),*), $body:block) => {{
            let ui_handle = ui.as_weak();
            let core = core.clone();
            let storage = storage.clone();
            let last_form_context = last_form_context.clone();
            ui.$method(move |$($arg),*| {
                if let Some(ui) = ui_handle.upgrade() {
                    let event: Event = $body;
                    dispatch(&ui, &core, &storage, event, last_form_context.as_ref());
                }
            });
        }};
    }

    // The scan button shows only where a camera capture backend exists
    // (Android, macOS, Linux). Set here rather than in run() so UI tests
    // that wire callbacks directly see it too.
    ui.set_scan_available(scan::capture_available());

    wire!(on_sync_clicked, (), { Event::Sync });
    // A transfer row in the Balances tab's "Who owes whom" section: open the
    // record-payment draft for that exact obligation (parties and currency
    // fixed, full open amount prefilled). The sheet itself was opened by the
    // UI before this callback runs; rejections leave the draft empty and
    // surface session.error, and push_view closes the empty sheet.
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_transfer_clicked(move |from_id, to_id, amount_cents, currency| {
            if let Some(ui) = ui_handle.upgrade() {
                // Cents travel as a string end-to-end: core amounts are i64 and
                // large obligations (e.g. JPY) exceed Slint's i32 int, so the
                // value is parsed back losslessly here and never clamped. A
                // malformed value — only reachable from a hand-edited fixture,
                // since core always formats a valid i64 — rejects the open with
                // a surfaced error rather than a wrong, clamped amount.
                let cents = match amount_cents.as_str().parse::<i64>() {
                    Ok(cents) => cents,
                    Err(_) => {
                        tracing::error!(
                            amount_cents = %amount_cents,
                            "record-payment: unparseable amount_cents"
                        );
                        if ui.get_sheet().as_str() == "record-payment" {
                            ui.invoke_close_sheet();
                        }
                        ui.set_error_text(ss(format!(
                            "Could not open the payment: invalid amount \"{amount_cents}\"."
                        )));
                        return;
                    }
                };
                let event = if ui.get_write_locked() {
                    None
                } else {
                    match (
                        current_group_id(&core.borrow().view()),
                        parse_id(&from_id),
                        parse_id(&to_id),
                    ) {
                        (Some(group_id), Some(from), Some(to)) => Some(Event::OpenSettle {
                            group_id,
                            from,
                            to,
                            currency: currency.to_string(),
                            open_amount_cents: cents,
                        }),
                        _ => None,
                    }
                };
                match event {
                    Some(event) => {
                        // Record the draft's stable identity (ids/currency/open
                        // cents, never display names) before dispatch so the
                        // push_view it triggers re-syncs the raw amount input
                        // for this draft.
                        last_form_context.borrow_mut().settle_open_key =
                            format!("{}:{}:{}:{}", from_id, to_id, currency, cents);
                        dispatch(&ui, &core, &storage, event, last_form_context.as_ref())
                    }
                    // No dispatch means no push_view, so close the sheet the
                    // UI opened here rather than lingering on an empty draft.
                    None => {
                        if ui.get_sheet().as_str() == "record-payment" {
                            ui.invoke_close_sheet();
                        }
                    }
                }
            }
        });
    }
    // The record-payment amount input: apply the text locally before
    // dispatch so push_view's raw-input preservation cannot restore the
    // previous value (the same pattern as the editor's amount field).
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_settle_amount_changed(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_settle_amount_text(text.clone());
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetSettleAmount(text.to_string()),
                    last_form_context.as_ref(),
                );
            }
        });
    }
    wire!(on_record_payment_confirm, (), { Event::RecordSettlement });
    ui.on_repository_auth(repository_auth);
    wire!(on_setup_backend_changed, (kind), {
        Event::SetSetupBackendKind(kind.to_string())
    });
    wire!(on_setup_remote_url_changed, (text), {
        Event::SetSetupRemoteUrl(text.to_string())
    });
    // The secret field takes an https access token or an SSH key file path.
    // A picked key file is read here and its CONTENTS pass through the setup
    // secret, so core emits the key bytes in storage-git's native shape and
    // the credentials round-trip with no file bridge. An unreadable key file
    // keeps the typed text and surfaces the error on the setup screen.
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_setup_secret_changed(move |text| {
            let Some(ui) = ui_handle.upgrade() else {
                return;
            };
            let text = text.to_string();
            let remote_url = core.borrow().view().setup.remote_url.clone();
            match config::resolve_setup_secret(&remote_url, &text) {
                Ok(secret) => dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetSetupSecret(secret.into()),
                    last_form_context.as_ref(),
                ),
                Err(error) => {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::SetSetupSecret(text.into()),
                        last_form_context.as_ref(),
                    );
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::BackendOpened {
                            ok: false,
                            error: Some(error),
                        },
                        last_form_context.as_ref(),
                    );
                }
            }
        });
    }
    wire!(on_setup_passphrase_changed, (text), {
        Event::SetSetupPassphrase(text.to_string().into())
    });
    wire!(on_submit_backend_setup, (), { Event::SubmitBackendSetup });
    // Storage settings: reopen the setup screen, prefilled from the app-state
    // (the secret itself is never prefilled — re-enter it to change it). On
    // the JSON side the remote URL field is prefilled from the stashed
    // previous Git config, so toggling the kind back to "git" offers the old
    // URL instead of forgetting it; the stash lives in the app-state file and
    // therefore survives an app restart.
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_storage_clicked(move || {
            let Some(ui) = ui_handle.upgrade() else {
                return;
            };
            if storage.borrow().is_some() && ui.get_page() != "backend-setup" {
                ui.set_setup_return_page(ui.get_page());
            }
            ui.set_editing_storage(false);
            // Entering storage settings afresh: the invite card reflects the
            // saved app-state and any previously shown QR is dropped.
            refresh_invite_available(&ui);
            refresh_has_storage(&ui);
            ui.set_invite_qr_visible(false);
            ui.set_invite_qr_commands(ss(""));
            ui.set_invite_error(ss(""));
            if let Some(cfg) = config::read_app_state() {
                let (kind, remote_url) = match &cfg {
                    config::BackendConfig::Git(g) => {
                        ("git", g.remote_url.clone().unwrap_or_default())
                    }
                    config::BackendConfig::Json(j) => (
                        "json",
                        j.previous_git
                            .as_ref()
                            .map(|stash| stash.remote_url.clone())
                            .unwrap_or_default(),
                    ),
                };
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetSetupBackendKind(kind.to_string()),
                    last_form_context.as_ref(),
                );
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetSetupRemoteUrl(remote_url),
                    last_form_context.as_ref(),
                );
            }
            dispatch(
                &ui,
                &core,
                &storage,
                Event::EnterBackendSetup,
                last_form_context.as_ref(),
            );
        });
    }
    // Storage removal (destructive): the setup screen's two-step confirm arms
    // in pure UI state; the confirm press executes here — unconfigure plus
    // local data wipe, remote untouched (see remove_storage).
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_confirm_remove_storage_clicked(move || {
            if let Some(ui) = ui_handle.upgrade() {
                remove_storage(&ui, &core, &storage, last_form_context.as_ref());
            }
        });
    }
    // Storage invitation export (spec flow 9, `config.exported`): encode the
    // saved app-state's shareable subset and render it as a QR path for the
    // invite card. The payload carries the PAT in plaintext (the v1 design:
    // the QR image is itself the secret) and is never logged.
    {
        let ui_handle = ui.as_weak();
        ui.on_invite_qr_clicked(move || {
            let Some(ui) = ui_handle.upgrade() else {
                return;
            };
            let result = config::read_app_state()
                .ok_or_else(|| "No storage is configured yet.".to_string())
                .and_then(|app_state| {
                    let label = match &app_state {
                        config::BackendConfig::Git(git) => git
                            .remote_url
                            .as_deref()
                            .map(borrowchecker_core::logfmt::scrub_url_userinfo)
                            .unwrap_or_default(),
                        config::BackendConfig::Json(_) => String::new(),
                    };
                    invitation::encode_invitation(&app_state)
                        .and_then(|payload| invitation::render_qr_path(&payload))
                        .map(|qr| (qr, label))
                });
            match result {
                Ok((qr, label)) => {
                    ui.set_invite_remote_label(ss(label));
                    ui.set_invite_qr_commands(ss(qr.commands));
                    ui.set_invite_qr_viewbox(qr.viewbox);
                    ui.set_invite_error(ss(""));
                    ui.set_invite_qr_visible(true);
                }
                Err(error) => {
                    // Error strings are static and carry no secret material.
                    tracing::warn!(%error, "invitation export failed");
                    ui.set_invite_qr_visible(false);
                    ui.set_invite_qr_commands(ss(""));
                    ui.set_invite_error(ss(error));
                }
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        ui.on_invite_qr_close(move || {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_invite_qr_visible(false);
                ui.set_invite_qr_commands(ss(""));
            }
        });
    }
    // Storage invitation import (spec flow 9, `config.imported`): scan an
    // invite QR with the camera and open the storage it describes. The scan
    // runs on a worker thread (capture + decode); its events reach the UI
    // thread through a channel pumped by a Slint timer — the worker never
    // touches the shell's Rc core. Errors surface on the setup page like
    // form errors (Event::BackendOpened { ok: false }).
    let scan_timer: Rc<RefCell<Option<slint::Timer>>> = Rc::new(RefCell::new(None));
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        let scan_timer = scan_timer.clone();
        ui.on_scan_invite_clicked(move || {
            let Some(ui) = ui_handle.upgrade() else {
                return;
            };
            if ui.get_scan_active() {
                return;
            }
            stop_scan_session();
            let (tx, rx) = std::sync::mpsc::channel();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let handle = scan::start_platform_scan(
                move |event| {
                    let _ = tx.send(event);
                },
                stop.clone(),
            );
            {
                let mut state = SCAN_STATE.lock().unwrap();
                state.rx = Some(rx);
                state.stop = Some(stop);
                state.handle = Some(handle);
            }
            ui.set_scan_status(ss("Starting camera…"));
            ui.set_scan_frame(slint::Image::default());
            ui.set_scan_active(true);
            // Pump worker events into the UI thread. Created lazily on the
            // first scan: a timer started outside a window context would not
            // register, and this callback runs inside one.
            if scan_timer.borrow().is_none() {
                let timer = slint::Timer::default();
                let ui_handle = ui_handle.clone();
                let core = core.clone();
                let storage = storage.clone();
                let last_form_context = last_form_context.clone();
                timer.start(
                    slint::TimerMode::Repeated,
                    std::time::Duration::from_millis(50),
                    move || {
                        if let Some(ui) = ui_handle.upgrade() {
                            drain_scan_events(&ui, &core, &storage, last_form_context.as_ref());
                        }
                    },
                );
                *scan_timer.borrow_mut() = Some(timer);
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        ui.on_scan_cancel_clicked(move || {
            if let Some(ui) = ui_handle.upgrade() {
                stop_scan_session();
                close_scan_overlay(&ui);
            }
        });
    }
    wire!(on_resume_draft_clicked, (), { Event::ResumeDraft });
    wire!(on_save_clicked, (), { Event::SubmitExpense });
    wire!(on_dismiss_error, (), { Event::DismissError });
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_retry_save(move || {
            if let Some(ui) = ui_handle.upgrade() {
                let vm = core.borrow().view();
                if !recovery_matches_ui(&ui, &vm) {
                    return;
                }
                let event = recovery_event(&vm);
                let Some(event) = event else {
                    return;
                };
                dispatch(&ui, &core, &storage, event, last_form_context.as_ref());
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_cancel_save(move || {
            if let Some(ui) = ui_handle.upgrade()
                && core.borrow().view().can_cancel_save
            {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::CancelSave,
                    last_form_context.as_ref(),
                );
            }
        });
    }
    wire!(on_retry_load, (), { Event::RetryLoad });
    wire!(on_retry_ledger_load, (), { Event::RetryGroupLoad });
    {
        // In-app recovery for a RemoteUninitialized sync failure on an
        // established store (protocol section 7): re-open the configured
        // backend, run the explicit dataset initializer (which publishes the
        // manifest alone), replace the storage handle, and retry the sync.
        // A failed recovery leaves the offer in place so the user can retry.
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_recover_remote_clicked(move || {
            let Some(ui) = ui_handle.upgrade() else {
                return;
            };
            let recovered = config::read_app_state().and_then(|app_state| {
                config::recover_uninitialized_remote(&app_state, persist::reducer()).ok()
            });
            let Some(backend) = recovered else {
                eprintln!("remote recovery failed; the recovery action stays available");
                return;
            };
            *storage.borrow_mut() = Some(Arc::from(backend));
            last_form_context.borrow_mut().remote_recovery = false;
            dispatch(
                &ui,
                &core,
                &storage,
                Event::Sync,
                last_form_context.as_ref(),
            );
        });
    }
    wire!(on_inject_test_dispute, (), { Event::InjectTestDispute });
    {
        // Onboarding identity gate: pick who you are in the current group.
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_select_entity(move |id| {
            if let Some(ui) = ui_handle.upgrade() {
                let vm = core.borrow().view();
                let (Some(group_id), Some(member_id)) = (current_group_id(&vm), parse_id(&id))
                else {
                    return;
                };
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SelectIdentity {
                        group_id,
                        member_id,
                    },
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        // "Join as new member" on the onboarding identity gate: with a current
        // group this adds a group-local member record and selects it as this
        // device's identity in one change; on first run (no group yet) the
        // way to establish an identity is creating a group with its creator
        // name.
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_add_entity(move |name| {
            if let Some(ui) = ui_handle.upgrade() {
                let vm = core.borrow().view();
                let event = match current_group_id(&vm) {
                    Some(group_id) => Event::JoinGroupAsNewMember {
                        group_id,
                        name: name.to_string(),
                    },
                    None => Event::Navigate(Screen::GroupNew),
                };
                dispatch(&ui, &core, &storage, event, last_form_context.as_ref());
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_ledger_selected(move |id| {
            if let Some(ui) = ui_handle.upgrade() {
                if ui.get_settings_group_id() == id {
                    return;
                }
                let Some(id) = parse_id(&id) else {
                    return;
                };
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SwitchGroup(id),
                    last_form_context.as_ref(),
                );
            }
        });
    }
    wire!(on_group_settings_clicked, (), {
        Event::Navigate(Screen::GroupSettings)
    });
    {
        // "Switch identity" in group settings: clear the current group's
        // selected identity so the onboarding gate offers the member pick
        // again. No-op without a current group; core backstops the
        // save-unresolved case.
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_switch_identity_clicked(move || {
            if let Some(ui) = ui_handle.upgrade() {
                let vm = core.borrow().view();
                let Some(group_id) = current_group_id(&vm) else {
                    return;
                };
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::ResetIdentity { group_id },
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_add_member_clicked(move || {
            if let Some(ui) = ui_handle.upgrade() {
                if core.borrow().view().screen != Screen::GroupSettings {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::Navigate(Screen::GroupSettings),
                        last_form_context.as_ref(),
                    );
                }
                ui.invoke_show_add_member();
            }
        });
    }
    wire!(on_new_group_name_changed, (text), {
        Event::SetNewGroupName(text.to_string())
    });
    wire!(on_new_group_creator_name_changed, (text), {
        Event::SetCreatorName(text.to_string())
    });
    wire!(on_staged_person_toggled, (id, checked), {
        let Some(temp_id) = parse_id(&id) else {
            return;
        };
        Event::ToggleStagedPerson { temp_id, checked }
    });
    wire!(on_cancel_new_person_editor, (), {
        Event::CancelInlineEditor
    });
    wire!(on_open_existing_group, (id), {
        let Some(id) = parse_id(&id) else {
            return;
        };
        Event::SwitchGroup(id)
    });
    wire!(on_choice_selected, (expense_id, version_id), {
        let (Some(expense_id), Some(version_id)) = (parse_id(&expense_id), parse_id(&version_id))
        else {
            return;
        };
        Event::PickDisputeVersion {
            expense_id,
            version_id,
        }
    });
    wire!(on_keep_clicked, (expense_id, version_id), {
        let (Some(expense_id), Some(version_id)) = (parse_id(&expense_id), parse_id(&version_id))
        else {
            return;
        };
        Event::ResolveKeepVersion {
            expense_id,
            version_id,
        }
    });
    wire!(on_revise_clicked, (expense_id, version_id), {
        let (Some(expense_id), Some(version_id)) = (parse_id(&expense_id), parse_id(&version_id))
        else {
            return;
        };
        Event::ReviseDisputedVersion {
            expense_id,
            version_id,
        }
    });

    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_new_group_clicked(move || {
            if let Some(ui) = ui_handle.upgrade() {
                let event = if has_new_group_draft(&ui, &core.borrow().view()) {
                    Event::ResumeGroupDraft
                } else {
                    Event::Navigate(Screen::GroupNew)
                };
                dispatch(&ui, &core, &storage, event, last_form_context.as_ref());
            }
        });
    }
    // Splitwise CSV import: the sheet asks for the export file's path. The
    // shell reads the file (like the SSH key file in backend setup) and hands
    // the raw CSV text to the core, which imports it into the current group.
    // Opening the sheet or editing the path clears any previous import error.
    let clear_import_error = {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        move || {
            if let Some(ui) = ui_handle.upgrade() {
                last_form_context.borrow_mut().import_file_error = None;
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::DismissImportError,
                    last_form_context.as_ref(),
                );
            }
        }
    };
    ui.on_import_csv_opened({
        let ui_handle = ui.as_weak();
        let clear_import_error = clear_import_error.clone();
        move || {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_sheet(ss("import"));
                // Start each import attempt with a clean slate.
                ui.set_import_csv_path(ss(""));
            }
            clear_import_error();
        }
    });
    ui.on_import_csv_path_changed(move |_text| clear_import_error());
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_import_csv_submitted(move |path| {
            let Some(ui) = ui_handle.upgrade() else {
                return;
            };
            let path = path.trim().to_string();
            match csv_import::read_csv_file(&path) {
                Ok(csv) => {
                    last_form_context.borrow_mut().import_file_error = None;
                    // The import targets the currently open group.
                    let Some(group_id) = current_group_id(&core.borrow().view()) else {
                        // Shell-side failure (no group open): repaint with an
                        // inline error instead of dropping the import silently.
                        last_form_context.borrow_mut().import_file_error =
                            Some("Open a group before importing.".to_string());
                        let vm = core.borrow().view();
                        push_view(&ui, &vm, last_form_context.as_ref());
                        return;
                    };
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::PrepareSplitwiseImport { group_id, csv },
                        last_form_context.as_ref(),
                    );
                }
                Err(error) => {
                    // Unreadable file: a shell-side failure, so the core is
                    // not involved — repaint with the shell-side error.
                    last_form_context.borrow_mut().import_file_error = Some(error);
                    let vm = core.borrow().view();
                    push_view(&ui, &vm, last_form_context.as_ref());
                }
            }
        });
    }
    {
        // Tapping a mapping row opens the member picker for that column.
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_import_map_row_tapped(move |index| {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_sheet(ss("import-pick"));
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::ImportMapRowTapped {
                        row: usize::try_from(index).unwrap_or(0),
                    },
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        // Picking a member assigns it to the column being mapped and returns
        // to the mapping list.
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_import_pick_selected(move |id| {
            let Some(ui) = ui_handle.upgrade() else {
                return;
            };
            let Ok(member_id) = Uuid::parse_str(&id) else {
                return;
            };
            ui.set_sheet(ss("import-map"));
            dispatch(
                &ui,
                &core,
                &storage,
                Event::ImportMappingSelected { member_id },
                last_form_context.as_ref(),
            );
        });
    }
    {
        // Confirming the mapping lands the import in the current group.
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_import_confirmed(move || {
            if let Some(ui) = ui_handle.upgrade() {
                let group_id = core
                    .borrow()
                    .view()
                    .import_preview
                    .as_ref()
                    .map(|preview| preview.group_id);
                if let Some(group_id) = group_id {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::ImportSplitwiseCsv { group_id },
                        last_form_context.as_ref(),
                    );
                }
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_create_group_clicked(move || {
            if let Some(ui) = ui_handle.upgrade() {
                if ui.get_write_locked() || ui.get_new_group_person_draft_active() {
                    return;
                }
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::CreateGroup,
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_discard_group_draft(move || {
            if let Some(ui) = ui_handle.upgrade() {
                if ui.get_write_locked() {
                    return;
                }
                ui.set_new_group_person_editor_open(false);
                ui.set_new_group_person_draft_active(false);
                ui.set_new_group_person_editing_id(ss(""));
                ui.set_new_group_person_name(ss(""));
                ui.set_new_group_person_error(ss(""));
                ui.set_new_group_person_can_submit(false);
                ui.set_new_group_person_match_id(ss(""));
                ui.set_new_group_person_match_label(ss(""));
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::DiscardGroupDraft,
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        ui.on_new_group_person_name_changed(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                update_new_group_person_name(&ui, text.as_str());
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_new_group_person_submitted(move |id, name| {
            if let Some(ui) = ui_handle.upgrade() {
                if ui.get_write_locked() {
                    return;
                }
                let temp_id = if id.is_empty() {
                    None
                } else {
                    let Some(temp_id) = parse_id(&id) else {
                        return;
                    };
                    Some(temp_id)
                };
                let previous_count = core.borrow().view().group_new.staged_people.len();
                let event = match temp_id {
                    Some(temp_id) => Event::EditStagedPerson {
                        temp_id,
                        name: name.to_string(),
                    },
                    None => Event::StageNewPerson {
                        name: name.to_string(),
                    },
                };
                dispatch(&ui, &core, &storage, event, last_form_context.as_ref());
                let vm = core.borrow().view();
                let saved = match temp_id {
                    Some(temp_id) => vm.group_new.staged_people.iter().any(|person| {
                        person.temp_id == temp_id && person.display_name == name.trim()
                    }),
                    None => vm.group_new.staged_people.len() > previous_count,
                };
                if saved && vm.group_new.person_error.is_none() {
                    ui.set_new_group_person_editor_open(false);
                    ui.set_new_group_person_draft_active(false);
                    ui.set_new_group_person_editing_id(ss(""));
                    ui.set_new_group_person_name(ss(""));
                    ui.set_new_group_person_error(ss(""));
                    ui.set_new_group_person_can_submit(false);
                    ui.set_new_group_person_match_id(ss(""));
                    ui.set_new_group_person_match_label(ss(""));
                }
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        ui.on_rename_value_changed(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                let vm = core.borrow().view();
                update_rename_local(&ui, &vm, text.as_str());
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_rename_submitted(move |id, name| {
            if let Some(ui) = ui_handle.upgrade() {
                if ui.get_write_locked() {
                    return;
                }
                {
                    let vm = core.borrow().view();
                    update_rename_local(&ui, &vm, name.as_str());
                }
                if !name.trim().is_empty() && !ui.get_settings_can_save_rename() {
                    return;
                }
                let Some(group_id) = parse_id(&id) else {
                    return;
                };
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::RenameGroup {
                        group_id,
                        new_display_name: name.to_string(),
                    },
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_home_currency_picked(move |id, currency| {
            if let Some(ui) = ui_handle.upgrade() {
                if ui.get_write_locked() {
                    return;
                }
                let Some(group_id) = parse_id(&id) else {
                    return;
                };
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetHomeCurrency {
                        group_id,
                        home_currency: currency.to_string(),
                    },
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_member_remove_clicked(move |id| {
            if let Some(ui) = ui_handle.upgrade() {
                if ui.get_write_locked() {
                    return;
                }
                let (Some(group_id), Some(member_id)) =
                    (parse_id(&ui.get_settings_group_id()), parse_id(&id))
                else {
                    return;
                };
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::RemoveMember {
                        group_id,
                        member_id,
                    },
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        ui.on_add_person_name_changed(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                let vm = core.borrow().view();
                update_add_person_name(&ui, &vm, text.as_str());
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        ui.on_add_person_search_changed(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                update_add_person_search(&ui, text.as_str());
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_add_person_submitted(move |name| {
            if let Some(ui) = ui_handle.upgrade() {
                if ui.get_write_locked() {
                    return;
                }
                let Some(group_id) = parse_id(&ui.get_settings_group_id()) else {
                    return;
                };
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::AddMember {
                        group_id,
                        name: name.to_string(),
                    },
                    last_form_context.as_ref(),
                );
            }
        });
    }

    // Add/resume and row editing deliberately share the core's draft identity
    // rules; OpenExpenseForm itself remains the resetting operation.
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_add_clicked(move || {
            if let Some(ui) = ui_handle.upgrade() {
                let event = if core.borrow().view().draft_open.is_some() {
                    Event::ResumeDraft
                } else {
                    Event::OpenExpenseForm(None)
                };
                dispatch(&ui, &core, &storage, event, last_form_context.as_ref());
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_edit_clicked(move |id| {
            if let Some(ui) = ui_handle.upgrade() {
                let id = parse_id(&id);
                let vm = core.borrow().view();
                let event = match id {
                    Some(id) if vm.draft_open == Some(Some(id)) => Event::ResumeDraft,
                    Some(id) => Event::OpenExpenseForm(Some(id)),
                    None => return,
                };
                dispatch(&ui, &core, &storage, event, last_form_context.as_ref());
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_cancel_clicked(move || {
            if let Some(ui) = ui_handle.upgrade() {
                back_action(&ui, &core, &storage, last_form_context.as_ref());
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_review_clicked(move || {
            if let Some(ui) = ui_handle.upgrade() {
                let expense_id = core
                    .borrow()
                    .view()
                    .disputes
                    .first()
                    .map(|dispute| dispute.expense_id);
                if let Some(expense_id) = expense_id {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::OpenDisputeReview(expense_id),
                        last_form_context.as_ref(),
                    );
                }
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_delete_clicked(move |id| {
            if let Some(ui) = ui_handle.upgrade() {
                let id = parse_id(&id).or_else(|| core.borrow().view().editor.editing);
                if let Some(id) = id {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::DeleteExpense(id),
                        last_form_context.as_ref(),
                    );
                }
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_dispute_delete_clicked(move |expense_id| {
            if let Some(ui) = ui_handle.upgrade() {
                let expense_id = parse_id(&expense_id);
                if let Some(expense_id) = expense_id {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::ResolveDeleteExpense { expense_id },
                        last_form_context.as_ref(),
                    );
                }
            }
        });
    }

    // Local-only sheet/tab callbacks still have Rust entry points for fixture
    // spies and for hosts that invoke callbacks directly.
    ui.on_ime_dismiss(move || {
        // Platform hosts can add native IME dismissal here.
    });
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_tab_selected(move |index| {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_tab(index);
                // Selecting the Balances tab proposes a settlement plan for
                // the current group (guarded inside: no dispute, no
                // unresolved save, no proposal already in effect).
                if index == 1 {
                    maybe_propose_settlement_plan(&ui, &core, &storage, last_form_context.as_ref());
                }
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        ui.on_open_payer(move || {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_sheet(ss("payer"));
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_open_split_screen(move || {
            if let Some(ui) = ui_handle.upgrade() {
                // Core snapshots the draft so Back from the split screen can
                // restore it exactly (the shell cannot read the raw draft,
                // and custom-row existence affects save semantics).
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SnapshotSplitDraft,
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        ui.on_open_ledger(move || {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_sheet(ss("ledger"));
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_dismiss_sheet(move || {
            if let Some(ui) = ui_handle.upgrade() {
                // The UI calls this callback before close-sheet(), so the
                // sheet kind is still readable here.
                let sheet = ui.get_sheet().to_string();
                // Closing the record-payment sheet without confirming
                // discards the draft in core (plans stay for the tab).
                if sheet == "record-payment" {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::DismissSettle,
                        last_form_context.as_ref(),
                    );
                }
                // Closing any import sheet discards the staged export/mapping.
                if sheet.starts_with("import") {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::DismissImportError,
                        last_form_context.as_ref(),
                    );
                }
                // Close through the UI function so focus returns to the
                // opener (a plain set_sheet would skip the focus restore).
                ui.invoke_close_sheet();
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_dismiss_toast(move || {
            if let Some(ui) = ui_handle.upgrade() {
                let had_recovery_toast = last_form_context.borrow().recovery_toast.is_some();
                let mut context = last_form_context.borrow_mut();
                context.recovery_toast = None;
                context.toast_timer = None;
                drop(context);
                ui.set_toast(ss(""));
                if had_recovery_toast {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::DismissError,
                        last_form_context.as_ref(),
                    );
                }
            }
        });
    }

    // Apply non-text actions locally before dispatch so the form-context
    // preservation logic cannot restore the previous value.
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_payer_selected(move |id, name| {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_form_payer_id(id.clone());
                ui.set_form_payer(name);
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetDraftPayer(parse_id(&id)),
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_change_mode(move |mode| {
            if let Some(ui) = ui_handle.upgrade() {
                let split_mode = match mode.as_str() {
                    "custom" => SplitMode::Custom,
                    "remainder" => SplitMode::Remainder,
                    _ => SplitMode::Equal,
                };
                ui.set_split_mode(ss(mode.as_str()));
                ui.set_equal_split(split_mode == SplitMode::Equal);
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetDraftSplitMode(split_mode),
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_participant_toggled(move |id, checked| {
            if let Some(ui) = ui_handle.upgrade() {
                // Live dispatch: form pills (Equal mode) and the split
                // screen's checklist both apply to the draft immediately.
                set_participant_local(&ui, &id, checked);
                let entity_id = parse_id(&id);
                if let Some(entity_id) = entity_id {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::ToggleDraftParticipant {
                            id: entity_id,
                            checked,
                        },
                        last_form_context.as_ref(),
                    );
                }
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_split_screen_done(move || {
            if let Some(ui) = ui_handle.upgrade() {
                // Done keeps the live draft and drops the snapshot.
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::CloseSplitScreen { restore: false },
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_split_screen_cancelled(move || {
            if let Some(ui) = ui_handle.upgrade() {
                // Back discards the visit: core restores the snapshot taken
                // when the screen opened. Force a full raw refresh even when
                // mode and row IDs stayed unchanged (same-mode text edits).
                last_form_context.borrow_mut().force_raw_editor = true;
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::CloseSplitScreen { restore: true },
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_remove_custom_row(move |id| {
            if let Some(ui) = ui_handle.upgrade()
                && let Some(member_id) = parse_id(&id)
            {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::RemoveDraftCustomRow { member_id },
                    last_form_context.as_ref(),
                );
            }
        });
    }

    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_description_changed(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_form_description(text.clone());
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetDraftDescription(text.to_string()),
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_amount_changed(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_form_amount(text.clone());
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetDraftAmount(text.to_string()),
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_currency_picked(move |currency| {
            if let Some(ui) = ui_handle.upgrade() {
                if ui.get_write_locked() {
                    return;
                }
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetDraftCurrency(currency.to_string()),
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_rate_changed(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_form_rate(text.clone());
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetDraftRate(text.to_string()),
                    last_form_context.as_ref(),
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_custom_share_changed(move |id, text| {
            if let Some(ui) = ui_handle.upgrade() {
                set_custom_share_local(&ui, &id, &text);
                let member_id = parse_id(&id);
                if let Some(member_id) = member_id {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::SetCustomShare {
                            member_id,
                            input: text.to_string(),
                        },
                        last_form_context.as_ref(),
                    );
                }
            }
        });
    }

    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_back_pressed(move || {
            ui_handle.upgrade().is_some_and(|ui| {
                // Back while the scan overlay is up cancels the scan instead
                // of navigating away with the camera still running.
                if ui.get_scan_active() {
                    stop_scan_session();
                    close_scan_overlay(&ui);
                    return true;
                }
                back_action(&ui, &core, &storage, last_form_context.as_ref())
            })
        });
    }
}

fn clear_loading_after_first_render(ui: &AppWindow) {
    let notifier_ui = ui.as_weak();
    let fallback_ui = ui.as_weak();
    let notifier = ui.window().set_rendering_notifier(move |state, _| {
        if matches!(state, slint::RenderingState::AfterRendering)
            && let Some(ui) = notifier_ui.upgrade()
        {
            ui.set_initial_loading(false);
        }
    });
    if notifier.is_err() {
        // Backends without a rendering notifier still get at least one frame.
        slint::Timer::single_shot(std::time::Duration::from_millis(16), move || {
            if let Some(ui) = fallback_ui.upgrade() {
                ui.set_initial_loading(false);
            }
        });
    }
}

/// Seed the core's pending indication from the storage-level pending list at
/// cold start: the session's sync bookkeeping is `#[serde(skip)]`, so without
/// this a relaunch would hide unsynced local changes until the first sync
/// report arrives (F3).
fn seed_pending_indication(model: &mut borrowchecker_core::Model, pending: &[Uuid]) {
    model.session.pending_sync = pending.len() as u32;
    model.session.unsynced_local = !pending.is_empty();
}

/// Create the window, wire it to a fresh (or restored) core, and run Slint.
pub fn run() {
    // Logger first, so the startup line below is the earliest possible log
    // and even early startup failures are captured.
    logging::init();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        build = option_env!("BORROWCHECKER_GIT_SHA").unwrap_or("unknown"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        "borrowchecker starting"
    );
    // Once at startup, before any worker or connection: the app-owned
    // credential home (known_hosts) that GitConfig home_dir points at.
    if let Err(error) = config::initialize_credential_home() {
        tracing::error!("failed to initialize the credential home: {error}");
    }
    // Once at startup, before the first app-state read: move any legacy
    // inline (plaintext) git credentials into the OS secret store.
    if let Err(error) = config::migrate_app_state() {
        tracing::warn!("credential migration failed: {error}");
    }
    let ui = AppWindow::new().expect("failed to create the Slint window");
    #[cfg(target_os = "macos")]
    let reduce_motion = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "com.apple.universalaccess", "reduceMotion"])
        .output()
        .is_ok_and(|output| output.stdout.starts_with(b"1"));
    #[cfg(not(target_os = "macos"))]
    let reduce_motion = false;
    ui.set_reduced_motion(
        reduce_motion || std::env::var_os("BORROW_CHECKER_REDUCED_MOTION").is_some(),
    );
    ui.set_initial_loading(true);
    // The invite card on the storage-settings page reflects the saved
    // app-state from the start (first run without one → not available).
    refresh_invite_available(&ui);
    refresh_has_storage(&ui);
    // Backend selection from the local app-state; missing → setup screen.
    let shared: SharedStorage = Rc::new(RefCell::new(None));
    let (model, startup_error, needs_setup) = {
        let state_path = config::app_state_path();
        match config::read_app_state() {
            Some(backend_config) => {
                tracing::info!(path = %state_path.display(), backend = %backend_config.describe(), "local config found");
                match config::open_storage(&backend_config, persist::reducer()) {
                    Ok(backend) => {
                        let backend: Arc<dyn Storage> = Arc::from(backend);
                        // F3: also load the storage-level pending list so the
                        // fresh core can seed the pending indication (the
                        // session flags are #[serde(skip)] and reset on every
                        // relaunch).
                        let loaded = persist::load_strict_with_pending(&*backend);
                        *shared.borrow_mut() = Some(backend);
                        match loaded {
                            Ok((model, pending)) => {
                                let mut model = model.unwrap_or_default();
                                seed_pending_indication(&mut model, &pending);
                                tracing::info!(backend = %backend_config.describe(), "backend opened");
                                (model, None, false)
                            }
                            Err(error) => {
                                tracing::error!("failed to load state: {error}");
                                (
                                    Default::default(),
                                    Some(persist::load_error_message(&error).to_string()),
                                    false,
                                )
                            }
                        }
                    }
                    Err(error) => {
                        tracing::error!("failed to open configured backend: {error}");
                        (Default::default(), None, true)
                    }
                }
            }
            None => {
                tracing::info!(path = %state_path.display(), "no local config — entering backend setup");
                (Default::default(), None, true)
            }
        }
    };
    let core: SharedCore = Rc::new(RefCell::new(Core::new_with(BorrowChecker, model)));
    let last_form_context = Rc::new(RefCell::new(FormContext::initial()));
    refresh_secret_store_warning(&ui);

    if needs_setup {
        dispatch(
            &ui,
            &core,
            &shared,
            Event::EnterBackendSetup,
            last_form_context.as_ref(),
        );
    } else if let Some(message) = startup_error {
        dispatch(
            &ui,
            &core,
            &shared,
            Event::LoadFailed(message),
            last_form_context.as_ref(),
        );
    } else {
        dispatch(
            &ui,
            &core,
            &shared,
            Event::LoadHistory,
            last_form_context.as_ref(),
        );
    }
    wire_callbacks(&ui, &core, &shared, &last_form_context);

    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = shared.clone();
        let last_form_context = last_form_context.clone();
        ui.window().on_close_requested(move || {
            let Some(ui) = ui_handle.upgrade() else {
                return slint::CloseRequestResponse::HideWindow;
            };
            let keep_window = back_action(&ui, &core, &storage, last_form_context.as_ref());
            if !keep_window {
                // The window is going away: stop any running scan so the
                // camera does not keep running with no UI left to cancel it
                // (back_action does not know about scans; the back-pressed
                // handler covers in-window navigation only). No-op when no
                // scan is running.
                stop_scan_session();
                close_scan_overlay(&ui);
            }
            if keep_window {
                slint::CloseRequestResponse::KeepWindowShown
            } else {
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    let vm = core.borrow().view();
    push_view(&ui, &vm, last_form_context.as_ref());
    clear_loading_after_first_render(&ui);
    ui.show().expect("failed to show the Slint window");
    ui.set_spinner_started(true);
    ui.run().expect("failed to run the Slint event loop");
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    // Logger before Slint init so the earliest startup is captured; run()'s
    // own init is idempotent.
    logging::init();
    // Parse the device's current system CAs from memory and add them directly
    // to libgit2 before Slint or any worker starts. This avoids Android's
    // incompatible CA directory hashes and OpenSSL `no-stdio` file loading;
    // chain and hostname verification remain enabled.
    match borrowchecker_storage_git::transport::initialize_android_tls() {
        Ok(count) => tracing::info!(
            certificates = count,
            "configured Git HTTPS device system CA trust store"
        ),
        Err(error) => {
            tracing::error!("failed to configure Git HTTPS device system CA trust store: {error}")
        }
    }
    // Capture the VM/activity pointers for the scan camera's JNI permission
    // calls before the backend init consumes the app handle.
    scan::init_android(&app);
    slint::android::init(app).expect("failed to initialize the Slint Android backend");
    run();
}

/// Debug-only hooks used by slint/tests for shell-level regression tests.
/// They are excluded from release builds.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub mod testing {
    use super::*;
    use std::path::PathBuf;

    pub fn core_with(model: borrowchecker_core::Model) -> SharedCore {
        Rc::new(RefCell::new(Core::new_with(BorrowChecker, model)))
    }

    pub fn core() -> SharedCore {
        core_with(Default::default())
    }

    /// The app's storage reducer (rebuilds the model from the complete
    /// candidate through the core's full-candidate validator).
    pub fn reducer() -> borrowchecker_storage::Reducer {
        persist::reducer()
    }

    /// Hydrate a model from materialized storage state exactly like the
    /// shell's load path: replayed model fields plus the device-local session
    /// from the `local_session` overlay key.
    pub fn hydrate_model(
        version: u64,
        state: serde_json::Value,
    ) -> Result<borrowchecker_core::Model, String> {
        persist::hydrate_model(version, state)
    }

    /// Load the persisted model like `run()`'s cold start does
    /// (`persist::load_strict`): hydrated from storage, restricted to the
    /// current group's records, with a first group auto-selected when the
    /// device has no current group yet (`Model::ensure_current_group`).
    /// Unlike `run()`, this does NOT seed the pending indication from the
    /// storage-level pending list — use [`testing::load_strict_seeded`] when a
    /// drive must observe the pending badge state a real relaunch shows.
    pub fn load_strict(
        storage: &dyn borrowchecker_storage::Storage,
    ) -> Result<Option<borrowchecker_core::Model>, borrowchecker_storage::StorageError> {
        persist::load_strict(storage)
    }

    /// Load the persisted model exactly like `run()`'s cold start does today:
    /// [`testing::load_strict`] plus seeding the session's pending indication
    /// from the storage-level pending list (the session flags are
    /// `#[serde(skip)]`, so `run()` re-seeds them on every relaunch).
    pub fn load_strict_seeded(
        storage: &dyn borrowchecker_storage::Storage,
    ) -> Result<Option<borrowchecker_core::Model>, borrowchecker_storage::StorageError> {
        let (model, pending) = persist::load_strict_with_pending(storage)?;
        match model {
            Some(mut model) => {
                seed_pending_indication(&mut model, &pending);
                Ok(Some(model))
            }
            None => Ok(None),
        }
    }

    pub fn form_context() -> Rc<RefCell<FormContext>> {
        Rc::new(RefCell::new(FormContext::initial()))
    }

    /// A shared storage slot holding the JSON-file backend at `path`.
    pub fn storage(path: PathBuf) -> SharedStorage {
        Rc::new(RefCell::new(Some(Arc::from(JsonFile::open(
            path,
            persist::reducer(),
        )))))
    }

    pub fn dispatch(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &SharedStorage,
        event: Event,
        context: &RefCell<FormContext>,
    ) {
        super::dispatch(ui, core, storage, event, context);
    }

    pub fn push(ui: &AppWindow, vm: &ViewModel, context: &RefCell<FormContext>) {
        super::push_view(ui, vm, context);
    }

    pub fn clear_loading_after_first_render(ui: &AppWindow) {
        super::clear_loading_after_first_render(ui);
    }

    pub fn wire(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &SharedStorage,
        context: &Rc<RefCell<FormContext>>,
    ) {
        super::wire_callbacks(ui, core, storage, context);
    }

    /// Pump pending scan events into the UI synchronously. The production
    /// pump is a Slint timer, which never fires under the testing backend's
    /// no-event-loop init — tests call this in a poll loop while a scan
    /// session runs on its worker thread.
    pub fn pump_scan_events(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &SharedStorage,
        context: &RefCell<FormContext>,
    ) {
        super::drain_scan_events(ui, core, storage, context);
    }

    /// Pump the sync worker's outcome into the UI until the in-flight sync
    /// attempt finishes (`syncing` clears). The production pump is a Slint
    /// timer firing on the UI thread; the testing backend runs no event
    /// loop, so tests call this in a poll loop instead. Call after
    /// dispatching `Event::Sync` with a backend open.
    pub fn wait_for_sync(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &SharedStorage,
        context: &RefCell<FormContext>,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            super::drain_sync_outcomes(ui, core, storage, context);
            if !core.borrow().view().syncing {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "sync did not finish within 30s"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Stop any running scan session (test teardown).
    pub fn stop_scan() {
        super::stop_scan_session();
    }

    /// Convert a grayscale scan frame into a Slint image — the same
    /// conversion the scan overlay applies to camera previews. Exposed for
    /// fixture captures.
    pub fn scan_frame_image(frame: &scan::GrayFrame) -> slint::Image {
        super::gray_frame_image(frame)
    }

    /// Open an already-parsed backend config through the staged switch path —
    /// the seam a decoded QR invitation uses. Exposed for tests.
    pub fn open_parsed(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &SharedStorage,
        config: config::BackendConfig,
        context: &RefCell<FormContext>,
    ) {
        super::open_parsed_backend(ui, core, storage, config, context);
    }

    /// Execute the confirmed storage removal through the shell's own path —
    /// the seam the setup screen's confirm button uses. Exposed for tests.
    pub fn remove_storage(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &SharedStorage,
        context: &RefCell<FormContext>,
    ) {
        super::remove_storage(ui, core, storage, context);
    }

    pub fn back(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &SharedStorage,
        context: &RefCell<FormContext>,
    ) -> bool {
        super::back_action(ui, core, storage, context)
    }

    fn backend(storage: &SharedStorage) -> Result<Arc<dyn Storage>, String> {
        storage
            .borrow()
            .clone()
            .ok_or_else(|| "no backend is open".to_string())
    }

    /// UI-level transfer hooks: they operate on the shell's shared storage
    /// slot, the same handle every dispatch uses. There is deliberately no
    /// multi-connection or Group-transfer UI beyond these minimal hooks.
    pub fn export_group(storage: &SharedStorage, group_id: Uuid) -> Result<Vec<u8>, String> {
        backend(storage)?
            .export_group(group_id)
            .map_err(|e| e.to_string())
    }

    pub fn import_group(storage: &SharedStorage, bytes: &[u8]) -> Result<u64, String> {
        let backend = backend(storage)?;
        let version = backend.current_version().map_err(|e| e.to_string())?;
        backend
            .import_group(bytes, version)
            .map_err(|e| e.to_string())
    }

    pub fn backup_dataset(storage: &SharedStorage) -> Result<Vec<u8>, String> {
        backend(storage)?
            .backup_dataset()
            .map_err(|e| e.to_string())
    }

    pub fn restore_dataset(storage: &SharedStorage, bytes: &[u8]) -> Result<u64, String> {
        let backend = backend(storage)?;
        let version = backend.current_version().map_err(|e| e.to_string())?;
        backend
            .restore_dataset(bytes, version)
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poc_pages_map_to_core_screens_without_invented_destinations() {
        assert_eq!(page_for_screen(Screen::Onboarding), "onboarding");
        assert_eq!(page_for_screen(Screen::GroupDetail), "home");
        assert_eq!(page_for_screen(Screen::GroupNew), "group-new");
        assert_eq!(page_for_screen(Screen::GroupSettings), "group-settings");
        assert_eq!(page_for_screen(Screen::Editor), "editor");
        assert_eq!(page_for_screen(Screen::Dispute), "review");
        assert_eq!(page_for_screen(Screen::Groups), "home");
        assert_eq!(page_for_screen(Screen::Me), "home");
        assert_eq!(page_for_screen(Screen::Activity), "home");
        assert_eq!(screen_for_page("home"), Screen::GroupDetail);
        assert_eq!(screen_for_page("group-new"), Screen::GroupNew);
        assert_eq!(screen_for_page("group-settings"), Screen::GroupSettings);
        assert_eq!(screen_for_page("editor"), Screen::Editor);
        assert_eq!(screen_for_page("review"), Screen::Dispute);
        assert_eq!(screen_for_page("onboarding"), Screen::Onboarding);
    }

    #[test]
    fn recovery_actions_map_to_lookup_write_or_reconciliation() {
        let core = Core::new_with(BorrowChecker, borrowchecker_core::Model::default());
        let mut vm = core.view();
        let change_id = Uuid::new_v4();

        vm.recovery_action = Some(RecoveryAction::CheckSaveOutcome);
        vm.save_state = SaveState::CheckingOutcome { change_id };
        assert!(matches!(
            recovery_event(&vm),
            Some(Event::CheckSaveOutcome { change_id: actual }) if actual == change_id
        ));

        vm.recovery_action = Some(RecoveryAction::ReloadModel);
        vm.save_state = SaveState::Reconciling { change_id };
        assert!(matches!(recovery_event(&vm), Some(Event::RetrySave)));

        vm.recovery_action = Some(RecoveryAction::RetrySave);
        vm.save_state = SaveState::RetryRequired { change_id };
        assert!(matches!(recovery_event(&vm), Some(Event::RetrySave)));

        vm.recovery_action = None;
        vm.save_state = SaveState::Idle;
        assert!(recovery_event(&vm).is_none());
    }

    #[test]
    fn saving_is_projected_before_storage_effects() {
        let core = Core::new_with(BorrowChecker, borrowchecker_core::Model::default());
        let mut vm = core.view();
        assert!(!projects_in_flight_view(&vm));
        vm.save_state = SaveState::Saving {
            change_id: Uuid::new_v4(),
        };
        assert!(projects_in_flight_view(&vm));
        vm.save_state = SaveState::Idle;
        vm.loading_group = true;
        assert!(projects_in_flight_view(&vm));
    }

    #[test]
    fn syncing_is_projected_before_sync_effects() {
        let core = Core::new_with(BorrowChecker, borrowchecker_core::Model::default());
        let mut vm = core.view();
        assert!(!vm.syncing);
        assert!(!projects_in_flight_view(&vm));
        vm.syncing = true;
        assert!(projects_in_flight_view(&vm));
    }

    #[test]
    fn sync_without_backend_is_answered_immediately() {
        use i_slint_backend_testing::init_no_event_loop;
        init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let core = testing::core_with(borrowchecker_core::Model::default());
        // No backend open: no worker can run, so the shell answers the
        // attempt right away — `syncing` must not stick true (it would
        // otherwise also block backend switching/removal).
        let storage: SharedStorage = Rc::new(RefCell::new(None));
        let context = testing::form_context();
        testing::dispatch(&app, &core, &storage, Event::Sync, context.as_ref());
        assert!(!app.get_syncing());
        assert_eq!(app.get_sync_error_text(), "No storage is open.");
    }

    #[test]
    fn sync_computes_on_a_worker_until_pumped() {
        use i_slint_backend_testing::init_no_event_loop;
        init_no_event_loop();
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-sync-worker-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let storage = testing::storage(dir.join("state.json"));
        let app = AppWindow::new().unwrap();
        let core = testing::core_with(borrowchecker_core::Model::default());
        let context = testing::form_context();
        // With a backend open, Event::Sync spawns the worker: the UI flag
        // flips on immediately (the arrow spins) and clears only once the
        // report is pumped back in.
        testing::dispatch(&app, &core, &storage, Event::Sync, context.as_ref());
        assert!(app.get_syncing(), "sync is in flight after Event::Sync");
        testing::wait_for_sync(&app, &core, &storage, context.as_ref());
        assert!(!app.get_syncing(), "the pumped report cleared the flag");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
