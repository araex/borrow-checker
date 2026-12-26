//! Slint shell for BorrowChecker (MVP).
//!
//! The shell owns the Crux [`Core`] in-process (no FFI): UI callbacks send
//! [`Event`]s, the returned [`Effect`]s are executed here (persist goes through
//! the [`borrowchecker_storage`] backend, notify becomes a toast), and the
//! resulting [`ViewModel`] is pushed into the Slint UI.
//!
//! Desktop (Linux/macOS/Windows) enters through [`run`] from the `main` binary;
//! Android enters through `android_main` below (NativeActivity loads this crate
//! as a cdylib).

slint::include_modules!();

mod persist;

use std::cell::RefCell;
use std::rc::Rc;

use borrowchecker_core::domain::Screen;
use borrowchecker_core::{BorrowChecker, Effect, Event, ViewModel};
use borrowchecker_storage::JsonFile;
use crux_core::Core;
use uuid::Uuid;

type SharedCore = Rc<RefCell<Core<BorrowChecker>>>;

fn screen_int(screen: Screen) -> i32 {
    match screen {
        Screen::Onboarding => 0,
        Screen::Groups => 1,
        Screen::GroupDetail => 2,
        Screen::Editor => 3,
        Screen::Settle => 4,
        Screen::Me | Screen::Friends => 5,
        // Interim compatibility mapping for the old Slint pages. Dedicated
        // dispute/activity/friends pages arrive with the Slint rewrite.
        Screen::Dispute | Screen::Activity => 2,
    }
}

fn parse_id(text: &str) -> Option<Uuid> {
    Uuid::parse_str(text).ok()
}

fn retry_save_event() -> Event {
    Event::RetrySave
}

fn retry_load_event() -> Event {
    Event::RetryLoad
}

/// String → slint SharedString.
fn ss(s: impl Into<String>) -> slint::SharedString {
    slint::SharedString::from(s.into())
}

/// Vec → slint ModelRc (for array properties).
trait IntoModelRc<T> {
    fn into_mrc(self) -> slint::ModelRc<T>;
}
impl<T: 'static + Clone> IntoModelRc<T> for Vec<T> {
    fn into_mrc(self) -> slint::ModelRc<T> {
        slint::ModelRc::new(slint::VecModel::from(self))
    }
}
fn mrc<T: 'static + Clone>(v: Vec<T>) -> slint::ModelRc<T> {
    v.into_mrc()
}

/// Create the window, wire it to a fresh (or restored) core, run the event loop.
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

    // Form fields are only pushed into the UI when the form context changes
    // (screen switch or different expense being edited), so re-renders don't
    // clobber text the user is typing.
    let last_form_context = Rc::new(RefCell::new((
        screen_int(Screen::Onboarding),
        String::new(),
    )));

    fn dispatch(
        ui: &AppWindow,
        core: &SharedCore,
        storage: &JsonFile,
        event: Event,
        last_form_context: &RefCell<(i32, String)>,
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
        for effect in effects {
            match effect {
                Effect::Render(_) => {}
                Effect::Persist(request) => {
                    let op = request.operation;
                    let result = persist::commit(
                        storage,
                        op.change_id,
                        op.expected_version,
                        &op.model,
                        &op.events,
                    );
                    match result {
                        Ok(_) => dispatch(
                            ui,
                            core,
                            storage,
                            Event::SaveSucceeded(op.change_id),
                            last_form_context,
                        ),
                        Err(error) => {
                            eprintln!("failed to persist state: {error}");
                            dispatch(ui, core, storage, Event::SaveFailed(op), last_form_context);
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
                Effect::ReadHistory(_) => match persist::read_history(storage) {
                    Ok(entries) => dispatch(
                        ui,
                        core,
                        storage,
                        Event::HistoryLoaded(entries),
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

    fn push_view(ui: &AppWindow, vm: &ViewModel, last_form_context: &RefCell<(i32, String)>) {
        ui.set_screen(screen_int(vm.screen));
        // The old Slint app has only a toast banner. Dedicated dismiss/Retry
        // controls are part of the later UI rewrite; keep failures visible here.
        if let Some(message) = vm.error.as_ref().or(vm.load_error.as_ref()) {
            ui.set_toast(ss(message.clone()));
        }
        ui.set_entities(
            vm.entities
                .iter()
                .map(|e| EntityEntry {
                    id: e.id.to_string().into(),
                    display_name: e.display_name.clone().into(),
                    removed: e.removed,
                    is_selected: e.is_selected,
                })
                .collect::<Vec<_>>()
                .into_mrc(),
        );
        ui.set_selected_entity(ss(vm
            .selected_entity
            .map(|u| u.to_string())
            .unwrap_or_default()));
        ui.set_selected_entity_name(ss(vm
            .selected_entity
            .and_then(|id| vm.entities.iter().find(|e| e.id == id))
            .map(|e| e.display_name.clone())
            .unwrap_or_default()));
        ui.set_ledgers(
            vm.ledgers
                .iter()
                .map(|l| LedgerEntry {
                    id: l.id.to_string().into(),
                    display_name: l.display_name.clone().into(),
                    is_current: l.is_current,
                })
                .collect::<Vec<_>>()
                .into_mrc(),
        );
        if let Some(l) = &vm.group {
            ui.set_ledger(LedgerDetailData {
                id: l.id.to_string().into(),
                display_name: l.display_name.clone().into(),
                expenses: l
                    .expenses
                    .iter()
                    .map(|e| ExpenseEntry {
                        id: e.id.to_string().into(),
                        description: e.description.clone().into(),
                        // The old Slint structs predate host-formatted rows.
                        // Keep their unused currency/share fields empty rather
                        // than parsing formatted text back into components.
                        amount_text: e.total_text.clone().into(),
                        currency: ss(""),
                        paid_by_name: e.meta.clone().into(),
                        datetime_text: e.date_text.clone().into(),
                        shares: e
                            .your_share
                            .iter()
                            .map(|share| ShareEntry {
                                entity_name: ss(""),
                                amount_text: share.text.clone().into(),
                            })
                            .collect::<Vec<_>>()
                            .into_mrc(),
                    })
                    .collect::<Vec<_>>()
                    .into_mrc(),
                balances: l
                    .balances
                    .iter()
                    .map(|b| BalanceEntry {
                        entity_name: b.name.clone().into(),
                        currency: ss(""),
                        exact_text: ss(""),
                        payable_text: b.amount_text.clone().into(),
                        is_negative: b.direction == borrowchecker_core::BalanceDirection::Negative,
                    })
                    .collect::<Vec<_>>()
                    .into_mrc(),
            });
            ui.set_ledger_participants(
                l.participants
                    .iter()
                    .map(|e| EntityEntry {
                        id: e.id.to_string().into(),
                        display_name: e.display_name.clone().into(),
                        removed: e.removed,
                        is_selected: e.is_selected,
                    })
                    .collect::<Vec<_>>()
                    .into_mrc(),
            );
        } else {
            ui.set_ledger(LedgerDetailData {
                id: ss(""),
                display_name: ss(""),
                expenses: mrc(Vec::new()),
                balances: mrc(Vec::new()),
            });
            ui.set_ledger_participants(mrc(Vec::new()));
        }

        // Free-text fields are only pushed when the form context changes, so
        // re-renders don't clobber text the user is typing. Errors are always
        // refreshed: validation fails without changing the form context.
        let editing_key = vm.editor.editing.map(|u| u.to_string()).unwrap_or_default();
        let context = (screen_int(vm.screen), editing_key);
        if *last_form_context.borrow() != context {
            *last_form_context.borrow_mut() = context;
            ui.set_draft_editing(vm.editor.editing.is_some());
            ui.set_draft_description(ss(vm.editor.description.clone()));
            ui.set_draft_amount(ss(vm.editor.amount_text.clone()));
        }
        ui.set_draft_error(ss(vm.editor.error.clone().unwrap_or_default()));
        // Payer options are not free-text fields, so always keep them fresh.
        ui.set_draft_payer_names(
            vm.editor
                .payer_options
                .iter()
                .map(|p| ss(p.display_name.clone()))
                .collect::<Vec<_>>()
                .into_mrc(),
        );
        ui.set_draft_payer_index(
            vm.editor
                .paid_by
                .and_then(|id| vm.editor.payer_options.iter().position(|p| p.id == id))
                .map(|i| i as i32)
                .unwrap_or(-1),
        );
        ui.set_draft_participants(
            vm.editor
                .equal_participants
                .iter()
                .map(|p| ParticipantEntry {
                    id: p.id.to_string().into(),
                    display_name: p.display_name.clone().into(),
                    checked: p.checked,
                })
                .collect::<Vec<_>>()
                .into_mrc(),
        );

        ui.set_new_ledger_name(ss(vm.new_ledger.name.clone()));
        ui.set_new_ledger_participants(
            vm.new_ledger
                .participants
                .iter()
                .map(|p| ParticipantEntry {
                    id: p.id.to_string().into(),
                    display_name: p.display_name.clone().into(),
                    checked: p.checked,
                })
                .collect::<Vec<_>>()
                .into_mrc(),
        );

        ui.set_settle_option_names(
            vm.settle
                .options
                .iter()
                .map(|e| ss(e.display_name.clone()))
                .collect::<Vec<_>>()
                .into_mrc(),
        );
        let settle_index = |id: Option<Uuid>| {
            id.and_then(|id| vm.settle.options.iter().position(|o| o.id == id))
                .map(|i| i as i32)
                .unwrap_or(-1)
        };
        ui.set_settle_from_index(settle_index(vm.settle.from));
        ui.set_settle_to_index(settle_index(vm.settle.to));
        ui.set_settle_amount(ss(vm.settle.amount_text.clone()));
        ui.set_settle_error(ss(vm.settle.error.clone().unwrap_or_default()));

        // Non-removed group members that are not yet participants of the current ledger.
        let participant_ids: Vec<Uuid> = vm
            .group
            .as_ref()
            .map(|l| l.participants.iter().map(|p| p.id).collect())
            .unwrap_or_default();
        ui.set_addable_names(
            vm.entities
                .iter()
                .filter(|e| !e.removed && !participant_ids.contains(&e.id))
                .map(|e| ss(e.display_name.clone()))
                .collect::<Vec<_>>()
                .into_mrc(),
        );
    }

    if let Some(message) = startup_error {
        dispatch(
            &ui,
            &core,
            &storage,
            Event::LoadFailed(message),
            &last_form_context,
        );
    } else {
        // Populate Activity after a successful startup load.
        dispatch(&ui, &core, &storage, Event::LoadHistory, &last_form_context);
    }

    // ------------------------------------------------------------------
    // Wire UI callbacks to core events.
    // ------------------------------------------------------------------

    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_navigate(move |screen| {
            if let Some(ui) = ui_handle.upgrade() {
                let screen = match screen {
                    1 => Screen::Groups,
                    2 => Screen::GroupDetail,
                    5 => Screen::Me,
                    _ => Screen::Onboarding,
                };
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::Navigate(screen),
                    &last_form_context,
                );
            }
        });
    }

    let storage = persist::storage();

    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_select_entity(move |id| {
            if let (Some(ui), Some(id)) = (ui_handle.upgrade(), parse_id(&id)) {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SelectEntity(id),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_add_entity(move |name| {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::AddEntity {
                        display_name: name.to_string(),
                    },
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_open_ledger(move |id| {
            if let (Some(ui), Some(id)) = (ui_handle.upgrade(), parse_id(&id)) {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SwitchLedger(id),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_set_new_ledger_name(move |name| {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetNewLedgerName(name.to_string()),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_toggle_new_ledger_participant(move |id, checked| {
            if let (Some(ui), Some(id)) = (ui_handle.upgrade(), parse_id(&id)) {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::ToggleNewLedgerParticipant { id, checked },
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_create_ledger(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::CreateLedger,
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_open_expense_form(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::OpenExpenseForm(None),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_edit_expense(move |id| {
            if let (Some(ui), Some(id)) = (ui_handle.upgrade(), parse_id(&id)) {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::OpenExpenseForm(Some(id)),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_open_settle(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(&ui, &core, &storage, Event::OpenSettle, &last_form_context);
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_set_draft_description(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetDraftDescription(text.to_string()),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_set_draft_amount(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetDraftAmount(text.to_string()),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_set_draft_payer_index(move |idx| {
            if let Some(ui) = ui_handle.upgrade() {
                let id = core
                    .borrow()
                    .view()
                    .editor
                    .payer_options
                    .get(idx as usize)
                    .map(|p| p.id);
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetDraftPayer(id),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_toggle_draft_participant(move |id, checked| {
            if let (Some(ui), Some(id)) = (ui_handle.upgrade(), parse_id(&id)) {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::ToggleDraftParticipant { id, checked },
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_submit_expense(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SubmitExpense,
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_delete_expense(move || {
            if let Some(ui) = ui_handle.upgrade() {
                // The expense being edited is tracked in the core; the form's
                // delete button maps to deleting that expense.
                let vm = core.borrow().view();
                if let Some(id) = vm.editor.editing {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::DeleteExpense(id),
                        &last_form_context,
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
        ui.on_cancel_form(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::Navigate(Screen::GroupDetail),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_set_settle_from_index(move |idx| {
            if let Some(ui) = ui_handle.upgrade() {
                let id = core
                    .borrow()
                    .view()
                    .settle
                    .options
                    .get(idx as usize)
                    .map(|o| o.id);
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetSettleFrom(id),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_set_settle_to_index(move |idx| {
            if let Some(ui) = ui_handle.upgrade() {
                let id = core
                    .borrow()
                    .view()
                    .settle
                    .options
                    .get(idx as usize)
                    .map(|o| o.id);
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetSettleTo(id),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_set_settle_amount(move |text| {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::SetSettleAmount(text.to_string()),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_record_settlement(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::RecordSettlement,
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_cancel_settle(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::Navigate(Screen::GroupDetail),
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_rename_entity(move |id, name| {
            if let (Some(ui), Some(id)) = (ui_handle.upgrade(), parse_id(&id)) {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::RenameEntity {
                        entity_id: id,
                        new_display_name: name.to_string(),
                    },
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_remove_entity(move |id| {
            if let (Some(ui), Some(id)) = (ui_handle.upgrade(), parse_id(&id)) {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::RemoveEntity { entity_id: id },
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_rename_ledger(move |id, name| {
            if let (Some(ui), Some(id)) = (ui_handle.upgrade(), parse_id(&id)) {
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::RenameLedger {
                        ledger_id: id,
                        new_display_name: name.to_string(),
                    },
                    &last_form_context,
                );
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_add_participant_index(move |idx| {
            if let Some(ui) = ui_handle.upgrade() {
                let vm = core.borrow().view();
                let participant_ids: Vec<Uuid> = vm
                    .group
                    .as_ref()
                    .map(|l| l.participants.iter().map(|p| p.id).collect())
                    .unwrap_or_default();
                let entity_id = vm
                    .entities
                    .iter()
                    .filter(|e| !e.removed && !participant_ids.contains(&e.id))
                    .nth(idx as usize)
                    .map(|e| e.id);
                if let Some(entity_id) = entity_id {
                    let ledger_id = core.borrow().view().group.map(|l| l.id);
                    if let Some(ledger_id) = ledger_id {
                        dispatch(
                            &ui,
                            &core,
                            &storage,
                            Event::AddLedgerParticipant {
                                ledger_id,
                                entity_id,
                            },
                            &last_form_context,
                        );
                    }
                }
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_remove_participant(move |entity_id| {
            if let (Some(ui), Some(entity_id)) = (ui_handle.upgrade(), parse_id(&entity_id)) {
                let ledger_id = core.borrow().view().group.map(|l| l.id);
                if let Some(ledger_id) = ledger_id {
                    dispatch(
                        &ui,
                        &core,
                        &storage,
                        Event::RemoveLedgerParticipant {
                            ledger_id,
                            entity_id,
                        },
                        &last_form_context,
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
        ui.on_reset_user(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(&ui, &core, &storage, Event::ResetUser, &last_form_context);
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
                ui.set_toast(ss(""));
                dispatch(
                    &ui,
                    &core,
                    &storage,
                    Event::DismissError,
                    &last_form_context,
                );
            }
        });
    }

    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_retry_save(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(&ui, &core, &storage, retry_save_event(), &last_form_context);
            }
        });
    }
    {
        let ui_handle = ui.as_weak();
        let core = core.clone();
        let storage = storage.clone();
        let last_form_context = last_form_context.clone();
        ui.on_retry_load(move || {
            if let Some(ui) = ui_handle.upgrade() {
                dispatch(&ui, &core, &storage, retry_load_event(), &last_form_context);
            }
        });
    }

    // Initial render of the view model.
    let vm = core.borrow().view();
    push_view(&ui, &vm, &last_form_context);

    ui.run().expect("failed to run the Slint event loop");
}

/// Android entry point: `android.app.NativeActivity` dlopens this cdylib and
/// calls `android_main` (lib name configured in `android/app/src/main/AndroidManifest.xml`).
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    slint::android::init(app).expect("failed to initialize the Slint Android backend");
    run();
}

#[cfg(test)]
mod retry_callback_tests {
    use super::*;

    #[test]
    fn retry_callbacks_map_to_core_events() {
        assert!(matches!(retry_save_event(), Event::RetrySave));
        assert!(matches!(retry_load_event(), Event::RetryLoad));
    }
}
