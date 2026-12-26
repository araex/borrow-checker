//! Slint shell for BorrowChecker.
//!
//! The UI is a port of the PoC Home/Editor/Review screens. The Crux core owns
//! navigation, drafts, accounting, and every formatted display string; this
//! shell only maps its ViewModel and executes effects.

slint::include_modules!();

mod persist;

use std::cell::RefCell;
use std::rc::Rc;

use borrowchecker_core::domain::{Screen, SplitMode};
use borrowchecker_core::{
    BalanceDirection, BorrowChecker, Effect, EntityVm, Event, HeaderKind, SaveFailure, SaveOutcome,
    ViewModel, YourShareKind,
};
use borrowchecker_storage::{JsonFile, LookupOutcome, StorageError};
use crux_core::Core;
use slint::Model as _;
use uuid::Uuid;

#[doc(hidden)]
pub type SharedCore = Rc<RefCell<Core<BorrowChecker>>>;
#[doc(hidden)]
pub struct FormContext {
    page: String,
    editing: String,
    equal_split: bool,
    recovery_toast: Option<String>,
}

impl FormContext {
    fn initial() -> Self {
        Self {
            page: "onboarding".to_string(),
            editing: String::new(),
            equal_split: true,
            recovery_toast: None,
        }
    }
}

fn page_for_screen(screen: Screen) -> &'static str {
    match screen {
        Screen::Onboarding => "onboarding",
        Screen::Editor => "editor",
        Screen::Dispute => "review",
        // Groups/Me/Settle/Friends/Activity remain core-compatible headless
        // states, but have no product UI in the PoC surface.
        _ => "home",
    }
}

fn screen_for_page(page: &str) -> Screen {
    match page {
        "onboarding" => Screen::Onboarding,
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

fn entity_item(entity: &EntityVm) -> EntityItem {
    EntityItem {
        id: ss(entity.id.to_string()),
        name: ss(entity.display_name.clone()),
        initial: initial(&entity.display_name),
        avatar_color: avatar_color(entity.color_index),
        removed: entity.removed,
        selected: entity.is_selected,
    }
}

fn participant_item(id: Uuid, name: &str, checked: bool, color_index: u8) -> ParticipantItem {
    ParticipantItem {
        id: ss(id.to_string()),
        name: ss(name),
        initial: initial(name),
        avatar_color: avatar_color(color_index),
        checked,
    }
}

fn ledger_item(ledger: &borrowchecker_core::LedgerSummaryVm) -> LedgerItem {
    LedgerItem {
        id: ss(ledger.id.to_string()),
        name: ss(ledger.display_name.clone()),
        current: ledger.is_current,
        accessible_label: ss(ledger.accessible_label.clone()),
        detail_label: ss(ledger.detail_label.clone()),
        secondary_detail: ss(ledger.secondary_detail.clone()),
    }
}

fn expense_item(expense: &borrowchecker_core::ExpenseRowVm) -> ExpenseItem {
    let (share_text, share_lent, approximate) = expense.your_share.as_ref().map_or_else(
        || (ss(""), false, false),
        |share| {
            (
                ss(if share.approximate {
                    format!("~{}", share.text)
                } else {
                    share.text.clone()
                }),
                share.kind == YourShareKind::Lent,
                share.approximate,
            )
        },
    );
    ExpenseItem {
        version: ss(expense.id.to_string()),
        date: ss(expense.date_text.clone()),
        // The core deliberately supplies `meta`, not a separate payer field.
        // No formatted meta string is parsed to reconstruct one here.
        payer: ss(""),
        description: ss(expense.description.clone()),
        total: ss(expense.total_text.clone()),
        meta: ss(expense.meta.clone()),
        share_text,
        share_lent,
        approximate,
    }
}

fn balance_item(balance: &borrowchecker_core::BalanceRowVm) -> BalanceItem {
    BalanceItem {
        person: ss(balance.name.clone()),
        amount: ss(balance.amount_text.clone()),
        direction: match balance.direction {
            BalanceDirection::Positive => 1,
            BalanceDirection::Negative => -1,
            BalanceDirection::Neutral => 0,
        },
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
            .map(|choice| ChoiceItem {
                version: ss(choice.version_id.to_string()),
                author: ss(choice.author_name.clone()),
                time: ss(choice.time_text.clone()),
                amount: ss(choice.amount_text.clone().unwrap_or_default()),
                summary: ss(choice.summary.clone()),
                avatar_color: avatar_color(choice.color_index),
                initial: initial(&choice.author_name),
                is_deleted: choice.amount_text.is_none(),
            })
            .collect()),
        selected: ss(dispute.picked.map(|id| id.to_string()).unwrap_or_default()),
    }
}

fn custom_share_item(share: &borrowchecker_core::CustomShareVm) -> CustomShareItem {
    CustomShareItem {
        entity_id: ss(share.entity_id.to_string()),
        name: ss(share.name.clone()),
        initial: initial(&share.name),
        avatar_color: avatar_color(share.color_index),
        input: ss(share.input.clone()),
        valid: share.valid,
        impact: ss(share.impact.clone().unwrap_or_default()),
        remove_label: ss(share.remove_label.clone()),
    }
}

fn set_raw_editor(ui: &AppWindow, vm: &ViewModel) {
    let editor = &vm.editor;
    ui.set_form_description(ss(editor.description.clone()));
    ui.set_form_amount(ss(editor.amount_text.clone()));
    let currency = if editor.currency.is_empty() {
        vm.group
            .as_ref()
            .map(|group| group.currency.clone())
            .unwrap_or_else(|| "EUR".to_string())
    } else {
        editor.currency.clone()
    };
    ui.set_form_currency(ss(currency));
    ui.set_custom_shares(mrc(editor
        .custom_shares
        .iter()
        .map(custom_share_item)
        .collect()));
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
    ui.set_editing_version(ss(editor
        .editing
        .map(|id| id.to_string())
        .unwrap_or_default()));
    ui.set_editing(editor.editing.is_some());
    ui.set_payer_options(mrc(editor
        .payer_options
        .iter()
        .map(|option| {
            participant_item(
                option.id,
                &option.display_name,
                option.checked,
                option.color_index,
            )
        })
        .collect()));
    ui.set_form_payer_id(ss(editor
        .paid_by
        .map(|id| id.to_string())
        .unwrap_or_default()));
    ui.set_form_payer(ss(payer_name));
    ui.set_equal_split(editor.split_mode == SplitMode::Equal);
    ui.set_equal_participants(mrc(editor
        .equal_participants
        .iter()
        .map(|option| {
            participant_item(
                option.id,
                &option.display_name,
                option.checked,
                option.color_index,
            )
        })
        .collect()));
    ui.set_empty_split(editor.split_mode == SplitMode::Equal && !editor.can_save);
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
    ui.set_running_total(ss(editor.assigned_text.clone()));
    ui.set_remainder_text(ss(editor.remainder_text.clone()));
    ui.set_running_ok(editor.assigned_ok);
    ui.set_remainder_ok(editor.preview_valid);
    ui.set_preview_valid(editor.preview_valid);
    ui.set_assigned_ok(editor.assigned_ok);
    ui.set_split_segments(mrc(editor
        .bar
        .iter()
        .map(|segment| SplitSegment {
            avatar_color: avatar_color(segment.color_index),
            // Deliberately unclamped here: SplitBar performs the visual clamp.
            fraction: segment.fraction,
        })
        .collect()));
}

fn push_view(ui: &AppWindow, vm: &ViewModel, last_form_context: &RefCell<FormContext>) {
    let page = page_for_screen(vm.screen);
    if ui.get_page().as_str() != page {
        ui.set_sheet(ss(""));
    }
    ui.set_page(ss(page));
    ui.set_pending(i32::try_from(vm.pending).unwrap_or(i32::MAX));
    let error_text = if vm.recovery_action.is_some() {
        vm.recovery_message.clone().or_else(|| vm.error.clone())
    } else {
        vm.error.clone()
    };
    ui.set_error_text(ss(error_text.unwrap_or_default()));
    ui.set_error_retry_visible(vm.recovery_action.is_some());

    // Status/review copy without an available action uses the toast, not a
    // stale Retry banner. Track it separately from ordinary notifications.
    {
        let mut context = last_form_context.borrow_mut();
        if vm.recovery_action.is_none() && vm.error.is_none() {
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
    ui.set_ledger_error_text(ss(vm
        .ledger_load_error
        .as_ref()
        .map(|error| error.message.clone())
        .unwrap_or_default()));
    ui.set_ledger_error_id(ss(vm
        .ledger_load_error
        .as_ref()
        .map(|error| error.ledger_id.to_string())
        .unwrap_or_default()));
    ui.set_loading_ledger(vm.loading_ledger);
    ui.set_loading_group_label(ss(vm.loading_group_label.clone()));
    ui.set_retry_group_load_label(ss(vm.retry_group_load_label.clone()));
    ui.set_groups_sheet_title(ss(vm.groups_sheet_title.clone()));
    ui.set_group_chooser_label(ss(vm.group_chooser_label.clone()));
    ui.set_group_settings_label(ss(vm.group_settings_label.clone()));
    ui.set_identity_inputs_locked(vm.identity_inputs_locked);
    ui.set_cancel_save_visible(vm.can_cancel_save);
    ui.set_debug(cfg!(debug_assertions));

    let group = vm.group.as_ref();
    ui.set_has_group(group.is_some());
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
    ui.set_participant_names(ss(group
        .map(|group| {
            group
                .participants
                .iter()
                .map(|participant| participant.display_name.clone())
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .unwrap_or_default()));
    ui.set_participants(mrc(group
        .map(|group| {
            group
                .participants
                .iter()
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
    ui.set_expenses(mrc(group
        .map(|group| group.expenses.iter().map(expense_item).collect::<Vec<_>>())
        .unwrap_or_default()));
    ui.set_balances(mrc(group
        .map(|group| group.balances.iter().map(balance_item).collect::<Vec<_>>())
        .unwrap_or_default()));
    ui.set_history(mrc(group
        .map(|group| group.activity.iter().map(activity_item).collect::<Vec<_>>())
        .unwrap_or_default()));
    ui.set_disputes(mrc(vm.disputes.iter().map(dispute_item).collect()));
    ui.set_review_disputes(mrc(vm.disputes.iter().map(dispute_item).collect()));
    let dispute_count = vm.disputes.len();
    ui.set_dispute_text(ss(if dispute_count == 1 {
        "1 expense needs review".to_string()
    } else {
        format!("{dispute_count} expenses need review")
    }));
    ui.set_entities(mrc(vm.entities.iter().map(entity_item).collect()));
    ui.set_selected_entity_name(ss(vm.selected_entity_name.clone()));
    ui.set_ledgers(mrc(vm.ledgers.iter().map(ledger_item).collect()));

    let editing = vm
        .editor
        .editing
        .map(|id| id.to_string())
        .unwrap_or_default();
    let equal_split = vm.editor.split_mode == SplitMode::Equal;
    let form_changed = {
        let context = last_form_context.borrow();
        context.page != page || context.editing != editing || context.equal_split != equal_split
    };
    if form_changed {
        {
            let mut context = last_form_context.borrow_mut();
            context.page = page.to_string();
            context.editing = editing;
            context.equal_split = equal_split;
        }
        // This also covers non-text mode actions: the stored previous mode is
        // compared, not the already-updated local control, so materialized
        // shares and rebuilt selection cannot be hidden by raw preservation.
        ui.set_new_member_name(ss(vm.identity_name.clone()));
        set_raw_editor(ui, vm);
    }
    // Preview/selection/error fields always refresh. Ordinary raw text and
    // custom inputs are otherwise written only when the form context changes.
    set_editor_view(ui, vm);
}

fn dispatch(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &JsonFile,
    event: Event,
    last_form_context: &RefCell<FormContext>,
) {
    if matches!(&event, Event::RetryLoad) {
        let event = match persist::load_strict(storage) {
            Ok(model) => Event::ModelLoaded(Box::new(model.unwrap_or_default())),
            Err(error) => {
                eprintln!("failed to reload state: {error}");
                Event::LoadFailed(persist::load_error_message(&error).to_string())
            }
        };
        dispatch(ui, core, storage, event, last_form_context);
        return;
    }
    let effects = core.borrow().process_event(event);
    // Emit an in-flight ledger read before executing its effect. Storage is
    // synchronous in this MVP, but the UI still receives the loading state
    // rather than only the completed success/failure state.
    let in_flight = core.borrow().view();
    if in_flight.loading_ledger {
        push_view(ui, &in_flight, last_form_context);
    }
    for effect in effects {
        match effect {
            Effect::Render(_) => {}
            Effect::Persist(request) => {
                let original = request.operation;
                let op = match persist::prepare_operation(storage, &original) {
                    Ok(op) => op,
                    Err(error) => {
                        eprintln!("failed to prepare state: {error}");
                        let attempt_id = original.attempt_id;
                        dispatch(
                            ui,
                            core,
                            storage,
                            Event::SaveFailed {
                                attempt_id,
                                operation: original,
                                failure: persist::save_failure(&error),
                            },
                            last_form_context,
                        );
                        continue;
                    }
                };
                match persist::commit_prepared(storage, &op) {
                    Ok(version) => dispatch(
                        ui,
                        core,
                        storage,
                        Event::SaveSucceeded {
                            change_id: op.change_id,
                            version,
                            attempt_id: op.attempt_id,
                        },
                        last_form_context,
                    ),
                    Err(StorageError::Io(error)) => {
                        // The commit may have reached disk before the error.
                        // Check its durable ID; never blindly retry the write.
                        eprintln!("save outcome is unknown after I/O error: {error}");
                        let change_id = op.change_id;
                        let attempt_id = op.attempt_id;
                        dispatch(
                            ui,
                            core,
                            storage,
                            Event::SaveUnknown {
                                operation: op,
                                attempt_id,
                            },
                            last_form_context,
                        );
                        dispatch(
                            ui,
                            core,
                            storage,
                            Event::CheckSaveOutcome { change_id },
                            last_form_context,
                        );
                    }
                    Err(error) => {
                        eprintln!("failed to persist state: {error}");
                        dispatch(
                            ui,
                            core,
                            storage,
                            Event::SaveFailed {
                                attempt_id: op.attempt_id,
                                operation: op,
                                failure: persist::save_failure(&error),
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
                match persist::lookup_change(storage, &op.operation) {
                    Ok((Some(LookupOutcome::CommittedIdentical), storage_version)) => dispatch(
                        ui,
                        core,
                        storage,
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
                        storage,
                        Event::SaveOutcomeChecked {
                            change_id,
                            outcome: SaveOutcome::Absent,
                            storage_version,
                            attempt_id,
                        },
                        last_form_context,
                    ),
                    Ok((Some(LookupOutcome::CommittedDifferent), _)) => {
                        eprintln!(
                            "save integrity error: change {change_id} was committed with different content"
                        );
                        dispatch(
                            ui,
                            core,
                            storage,
                            Event::SaveFailed {
                                attempt_id,
                                operation: op.operation,
                                failure: SaveFailure::IntegrityError { change_id },
                            },
                            last_form_context,
                        );
                    }
                    Err(error) => {
                        eprintln!("failed to check save outcome: {error}");
                        dispatch(
                            ui,
                            core,
                            storage,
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
                match persist::load_reconciliation(storage) {
                    Ok(Some(model)) => dispatch(
                        ui,
                        core,
                        storage,
                        Event::Reconciled(Box::new(model), attempt_id),
                        last_form_context,
                    ),
                    Ok(None) if allow_empty => dispatch(
                        ui,
                        core,
                        storage,
                        Event::Reconciled(Box::default(), attempt_id),
                        last_form_context,
                    ),
                    Ok(None) => dispatch(
                        ui,
                        core,
                        storage,
                        Event::ReconcileFailed {
                            change_id,
                            attempt_id,
                        },
                        last_form_context,
                    ),
                    Err(error) => {
                        eprintln!("failed to refresh saved data: {error}");
                        dispatch(
                            ui,
                            core,
                            storage,
                            Event::ReconcileFailed {
                                change_id,
                                attempt_id,
                            },
                            last_form_context,
                        );
                    }
                }
            }
            Effect::ReadLedger(request) => {
                let op = request.operation;
                match persist::read_ledger(storage, op.ledger_id) {
                    Some(data) => dispatch(
                        ui,
                        core,
                        storage,
                        Event::LedgerLoaded {
                            ledger_id: op.ledger_id,
                            generation: op.generation,
                            data,
                        },
                        last_form_context,
                    ),
                    None => {
                        eprintln!("failed to load ledger {}", op.ledger_id);
                        dispatch(
                            ui,
                            core,
                            storage,
                            Event::LedgerLoadFailed {
                                ledger_id: op.ledger_id,
                                generation: op.generation,
                            },
                            last_form_context,
                        );
                    }
                }
            }
            Effect::ReadHistory(request) => match persist::read_history(storage) {
                Ok(entries) => dispatch(
                    ui,
                    core,
                    storage,
                    Event::HistoryLoaded {
                        generation: request.operation.generation,
                        entries,
                    },
                    last_form_context,
                ),
                Err(error) => {
                    eprintln!("failed to read history: {error}");
                    dispatch(
                        ui,
                        core,
                        storage,
                        Event::LoadFailed(persist::load_error_message(&error).to_string()),
                        last_form_context,
                    );
                }
            },
            Effect::Notify(request) => {
                ui.set_toast(ss(request.operation.message));
            }
        }
    }
    let vm = core.borrow().view();
    push_view(ui, &vm, last_form_context);
}

fn back_action(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &JsonFile,
    last_form_context: &RefCell<FormContext>,
) -> bool {
    if !ui.get_sheet().is_empty() {
        ui.set_sheet(ss(""));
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
    match screen_for_page(ui.get_page().as_str()) {
        Screen::Editor | Screen::Dispute => {
            dispatch(
                ui,
                core,
                storage,
                Event::Navigate(Screen::GroupDetail),
                last_form_context,
            );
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
}

fn wire_callbacks(
    ui: &AppWindow,
    core: &SharedCore,
    storage: &JsonFile,
    last_form_context: &Rc<RefCell<FormContext>>,
) {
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

    wire!(on_sync_clicked, (), { Event::Sync });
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
                if core.borrow().view().recovery_action.is_none() {
                    return;
                }
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::RetrySave,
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
    wire!(on_retry_ledger_load, (), { Event::RetryLedgerLoad });
    wire!(on_inject_test_dispute, (), { Event::InjectTestDispute });
    wire!(on_select_entity, (id), {
        let Some(id) = parse_id(&id) else {
            return;
        };
        Event::SelectEntity(id)
    });
    wire!(on_add_entity, (name), {
        Event::AddEntity {
            display_name: name.to_string(),
        }
    });
    wire!(on_ledger_selected, (id), {
        let Some(id) = parse_id(&id) else {
            return;
        };
        Event::SwitchLedger(id)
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
    {
        let ui_handle = ui.as_weak();
        ui.on_tab_selected(move |index| {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_tab(index);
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
        ui.on_open_mode(move || {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_sheet(ss("mode"));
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
        ui.on_dismiss_sheet(move || {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_sheet(ss(""));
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
                last_form_context.borrow_mut().recovery_toast = None;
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
        ui.on_change_mode(move |equal| {
            if let Some(ui) = ui_handle.upgrade() {
                ui.set_equal_split(equal);
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetDraftSplitMode(if equal {
                        SplitMode::Equal
                    } else {
                        SplitMode::Custom
                    }),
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
        ui.on_remove_custom_row(move |id| {
            if let Some(ui) = ui_handle.upgrade()
                && let Some(entity_id) = parse_id(&id)
            {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::RemoveDraftCustomRow { entity_id },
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
        ui.on_custom_share_changed(move |id, text| {
            if let Some(ui) = ui_handle.upgrade() {
                set_custom_share_local(&ui, &id, &text);
                let entity_id = parse_id(&id);
                if let Some(entity_id) = entity_id {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::SetCustomShare {
                            entity_id,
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
            ui_handle
                .upgrade()
                .is_some_and(|ui| back_action(&ui, &core, &storage, last_form_context.as_ref()))
        });
    }
}

/// Create the window, wire it to a fresh (or restored) core, and run Slint.
pub fn run() {
    let ui = AppWindow::new().expect("failed to create the Slint window");
    let storage = persist::storage();
    let (model, startup_error) = match persist::load_strict(&storage) {
        Ok(model) => (model.unwrap_or_default(), None),
        Err(error) => {
            eprintln!("failed to load state: {error}");
            (
                Default::default(),
                Some(persist::load_error_message(&error).to_string()),
            )
        }
    };
    let core: SharedCore = Rc::new(RefCell::new(Core::new_with(BorrowChecker, model)));
    let last_form_context = Rc::new(RefCell::new(FormContext::initial()));

    if let Some(message) = startup_error {
        dispatch(
            &ui,
            &core,
            &storage,
            Event::LoadFailed(message),
            last_form_context.as_ref(),
        );
    } else {
        dispatch(
            &ui,
            &core,
            &storage,
            Event::LoadHistory,
            last_form_context.as_ref(),
        );
    }
    wire_callbacks(&ui, &core, &storage, &last_form_context);

    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.window().on_close_requested(move || {
            let Some(ui) = ui_handle.upgrade() else {
                return slint::CloseRequestResponse::HideWindow;
            };
            if back_action(&ui, &core, &storage, last_form_context.as_ref()) {
                slint::CloseRequestResponse::KeepWindowShown
            } else {
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    let vm = core.borrow().view();
    push_view(&ui, &vm, last_form_context.as_ref());
    ui.run().expect("failed to run the Slint event loop");
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    slint::android::init(app).expect("failed to initialize the Slint Android backend");
    run();
}

/// Debug-only hooks used by slint/tests/ui_fixture.rs for shell-level
/// regression tests. They are excluded from release builds.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub mod testing {
    use super::*;
    use std::path::PathBuf;

    pub fn core_with(model: borrowchecker_core::Model) -> SharedCore {
        Rc::new(RefCell::new(Core::new_with(BorrowChecker, model)))
    }

    pub fn form_context() -> Rc<RefCell<FormContext>> {
        Rc::new(RefCell::new(FormContext::initial()))
    }

    pub fn storage(path: PathBuf) -> JsonFile {
        JsonFile::new(path)
    }

    pub fn dispatch(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &JsonFile,
        event: Event,
        context: &RefCell<FormContext>,
    ) {
        super::dispatch(ui, core, storage, event, context);
    }

    pub fn push(ui: &AppWindow, vm: &ViewModel, context: &RefCell<FormContext>) {
        super::push_view(ui, vm, context);
    }

    pub fn wire(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &JsonFile,
        context: &Rc<RefCell<FormContext>>,
    ) {
        super::wire_callbacks(ui, core, storage, context);
    }

    pub fn back(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &JsonFile,
        context: &RefCell<FormContext>,
    ) -> bool {
        super::back_action(ui, core, storage, context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poc_pages_map_to_core_screens_without_invented_destinations() {
        assert_eq!(page_for_screen(Screen::Onboarding), "onboarding");
        assert_eq!(page_for_screen(Screen::GroupDetail), "home");
        assert_eq!(page_for_screen(Screen::GroupNew), "home");
        assert_eq!(page_for_screen(Screen::GroupSettings), "home");
        assert_eq!(page_for_screen(Screen::Editor), "editor");
        assert_eq!(page_for_screen(Screen::Dispute), "review");
        assert_eq!(page_for_screen(Screen::Groups), "home");
        assert_eq!(page_for_screen(Screen::Me), "home");
        assert_eq!(page_for_screen(Screen::Settle), "home");
        assert_eq!(screen_for_page("home"), Screen::GroupDetail);
        assert_eq!(screen_for_page("editor"), Screen::Editor);
        assert_eq!(screen_for_page("review"), Screen::Dispute);
        assert_eq!(screen_for_page("onboarding"), Screen::Onboarding);
    }
}
