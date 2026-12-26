//! BorrowChecker shared core (MVP).
//!
//! A [Crux](https://redbadger.github.io/crux/) app: the shell sends [`Event`]s
//! in, the core folds them into the [`Model`] (the single source of truth —
//! domain state, event history and session/navigation all live here, per
//! Crux best practice) and returns [`Effect`]s for the shell to execute; the
//! shell then reads the [`ViewModel`] to render.
//!
//! MVP scope (see docs/spec/working/mvp-progress.md): identity, ledgers,
//! expenses (equal split), balances, manual settlements, entity management.
//! No QR, no FX, no sync, no conflict UI. Every domain change is recorded as
//! an [`EventEnvelope`] and persisted together with the state through the
//! [`PersistOperation`]; storage itself lives behind the `borrowchecker-storage`
//! trait and is executed by the shell.

pub mod accounting;
pub mod domain;
mod validation;

use std::collections::BTreeMap;

use chrono::Utc;
use crux_core::{
    App, Command,
    capability::Operation,
    macros::effect,
    render::{self, RenderOperation},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use domain::{
    DomainEvent, Entity, EventEnvelope, Expense, ExpenseDraft, Ledger, NewLedgerDraft, Screen,
    SettleDraft, Settlement,
};

/// Application state owned by the core.
///
/// Invariant: `expenses`/`settlements` hold only the *current* ledger's
/// records — everything else is loaded from storage on demand. Entities and
/// ledger metadata are group-level and always in memory.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Model {
    /// Storage version of the last committed state.
    #[serde(default)]
    pub version: u64,
    #[serde(default)]
    pub entities: Vec<Entity>,
    #[serde(default)]
    pub ledgers: Vec<Ledger>,
    #[serde(default)]
    pub expenses: Vec<Expense>,
    #[serde(default)]
    pub settlements: Vec<Settlement>,
    /// Index for envelope `previous` links: record ID → last event ID ("the
    /// version the author saw"). The event log itself lives in storage and is
    /// loaded on demand; this index is all the core needs to link correctly.
    #[serde(default)]
    pub last_event: BTreeMap<Uuid, Uuid>,
    #[serde(default)]
    pub session: Session,
}

impl Model {
    /// Keep only the current ledger's expenses/settlements (used when loading
    /// the full persisted state from storage).
    pub fn restrict_to_current_ledger(&mut self) {
        if let Some(lid) = self.session.current_ledger {
            self.expenses.retain(|e| e.ledger_id == lid);
            self.settlements.retain(|s| s.ledger_id == lid);
        } else {
            self.expenses.clear();
            self.settlements.clear();
        }
    }
}

/// Device-local session state (navigation, selection, form drafts).
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Session {
    /// History entries loaded on demand via `Event::LoadHistory`. Transient:
    /// never persisted — the event log lives in storage.
    #[serde(skip)]
    pub history: Vec<EventEnvelope>,
    pub screen: Screen,
    pub selected_entity: Option<Uuid>,
    pub current_ledger: Option<Uuid>,
    pub editing_expense: Option<Uuid>,
    pub draft: ExpenseDraft,
    pub settle: SettleDraft,
    pub new_ledger: NewLedgerDraft,
}

/// Events the shell can send to the core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    // Navigation / session
    Navigate(Screen),
    SelectEntity(Uuid),
    ResetUser,
    // Entities
    AddEntity {
        display_name: String,
    },
    RenameEntity {
        entity_id: Uuid,
        new_display_name: String,
    },
    RemoveEntity {
        entity_id: Uuid,
    },
    // Ledgers
    SwitchLedger(Uuid),
    SetNewLedgerName(String),
    ToggleNewLedgerParticipant {
        id: Uuid,
        checked: bool,
    },
    CreateLedger,
    RenameLedger {
        ledger_id: Uuid,
        new_display_name: String,
    },
    AddLedgerParticipant {
        ledger_id: Uuid,
        entity_id: Uuid,
    },
    RemoveLedgerParticipant {
        ledger_id: Uuid,
        entity_id: Uuid,
    },
    // Expenses
    OpenExpenseForm(Option<Uuid>),
    UpdateDraft(ExpenseDraft),
    SetDraftDescription(String),
    SetDraftAmount(String),
    SetDraftPayer(Option<Uuid>),
    ToggleDraftParticipant {
        id: Uuid,
        checked: bool,
    },
    SubmitExpense,
    DeleteExpense(Uuid),
    // History (loaded from storage on demand)
    LoadHistory,
    HistoryLoaded(Vec<EventEnvelope>),
    // Per-ledger records (loaded from storage on demand)
    LedgerLoaded {
        ledger_id: Uuid,
        data: LedgerData,
    },
    // Settlement
    OpenSettle,
    SetSettleFrom(Option<Uuid>),
    SetSettleTo(Option<Uuid>),
    SetSettleAmount(String),
    RecordSettlement,
}

/// Operation asking the shell to persist state + new history entries together.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistOperation {
    pub change_id: Uuid,
    pub expected_version: u64,
    pub model: Model,
    pub events: Vec<EventEnvelope>,
}

impl Operation for PersistOperation {
    /// The new storage version after a successful commit.
    type Output = u64;
}

/// The records of one ledger (expenses + settlements), loaded on demand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerData {
    pub expenses: Vec<Expense>,
    pub settlements: Vec<Settlement>,
}

/// Operation asking the shell to load one ledger's records from storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadLedgerOperation {
    pub ledger_id: Uuid,
}

impl Operation for ReadLedgerOperation {
    type Output = LedgerData;
}

/// Operation asking the shell to read history entries from storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadHistoryOperation;

impl Operation for ReadHistoryOperation {
    type Output = Vec<EventEnvelope>;
}

/// Operation asking the shell to surface a message to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifyOperation {
    pub message: String,
}

impl Operation for NotifyOperation {
    type Output = ();
}

/// Side effects the core requests from the shell.
#[effect]
pub enum Effect {
    Render(RenderOperation),
    Persist(PersistOperation),
    ReadHistory(ReadHistoryOperation),
    ReadLedger(ReadLedgerOperation),
    Notify(NotifyOperation),
}

// ---------------------------------------------------------------------------
// View model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityVm {
    pub id: Uuid,
    pub display_name: String,
    pub removed: bool,
    pub is_selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerSummaryVm {
    pub id: Uuid,
    pub display_name: String,
    pub is_current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareVm {
    pub entity_id: Uuid,
    pub entity_name: String,
    pub amount_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpenseVm {
    pub id: Uuid,
    pub description: String,
    pub amount_text: String,
    pub currency: String,
    pub paid_by_name: String,
    pub datetime_text: String,
    pub shares: Vec<ShareVm>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BalanceVm {
    pub entity_id: Uuid,
    pub entity_name: String,
    pub currency: String,
    pub exact_text: String,
    pub payable_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerDetailVm {
    pub id: Uuid,
    pub display_name: String,
    pub participants: Vec<EntityVm>,
    pub expenses: Vec<ExpenseVm>,
    pub balances: Vec<BalanceVm>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParticipantOptionVm {
    pub id: Uuid,
    pub display_name: String,
    pub checked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpenseDraftVm {
    pub editing: Option<Uuid>,
    pub description: String,
    pub amount_text: String,
    pub paid_by: Option<Uuid>,
    pub participants: Vec<ParticipantOptionVm>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewLedgerVm {
    pub name: String,
    pub participants: Vec<ParticipantOptionVm>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntryVm {
    pub id: Uuid,
    pub event_type: String,
    pub at: String,
    pub by: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettleVm {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
    pub amount_text: String,
    pub options: Vec<EntityVm>,
    pub error: Option<String>,
}

/// Everything the shell needs to render the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewModel {
    /// The effective screen (identity gate applied).
    pub screen: Screen,
    pub entities: Vec<EntityVm>,
    pub selected_entity: Option<Uuid>,
    pub ledgers: Vec<LedgerSummaryVm>,
    pub current_ledger: Option<LedgerDetailVm>,
    pub draft: ExpenseDraftVm,
    pub new_ledger: NewLedgerVm,
    pub settle: SettleVm,
    pub history: Vec<HistoryEntryVm>,
}

// ---------------------------------------------------------------------------
// The Crux app
// ---------------------------------------------------------------------------

/// The BorrowChecker core.
#[derive(Debug, Default)]
pub struct BorrowChecker;

/// Record a domain change: build the envelope, mutate, persist.
fn domain_change(
    model: &mut Model,
    payload: DomainEvent,
    mutate: impl FnOnce(&mut Model),
) -> Command<Effect, Event> {
    // `previous` = the last known version (event ID) of the record being
    // changed; empty on creation. The full chain lives in storage.
    let record_id = payload.record_id();
    let previous: Vec<Uuid> = record_id
        .and_then(|rid| model.last_event.get(&rid).copied())
        .into_iter()
        .collect();
    let by = model
        .session
        .selected_entity
        .or_else(|| payload.self_actor())
        .unwrap_or_default();
    let envelope = EventEnvelope {
        id: Uuid::new_v4(),
        event_type: payload.event_type().to_string(),
        payload,
        at: Utc::now(),
        by,
        previous,
        corrects: None,
    };
    mutate(model);
    if let Some(rid) = record_id {
        model.last_event.insert(rid, envelope.id);
    }
    let change_id = Uuid::new_v4();
    let expected_version = model.version;
    model.version += 1;
    render::render().then(
        Command::notify_shell(PersistOperation {
            change_id,
            expected_version,
            model: model.clone(),
            events: vec![envelope],
        })
        .into(),
    )
}

/// Persist a session-only change (no history entries).
fn persist_only(model: &mut Model) -> Command<Effect, Event> {
    let change_id = Uuid::new_v4();
    let expected_version = model.version;
    model.version += 1;
    render::render().then(
        Command::notify_shell(PersistOperation {
            change_id,
            expected_version,
            model: model.clone(),
            events: Vec::new(),
        })
        .into(),
    )
}

fn notify(message: String) -> Command<Effect, Event> {
    render::render().then(Command::notify_shell(NotifyOperation { message }).into())
}

fn entity_name(model: &Model, id: Uuid) -> String {
    model
        .entities
        .iter()
        .find(|e| e.id == id)
        .map(|e| e.display_name.clone())
        .unwrap_or_else(|| "?".to_string())
}

impl App for BorrowChecker {
    type Event = Event;
    type Model = Model;
    type ViewModel = ViewModel;
    type Effect = Effect;

    fn update(
        &self,
        event: Self::Event,
        model: &mut Self::Model,
    ) -> Command<Self::Effect, Self::Event> {
        match event {
            Event::LoadHistory => {
                Command::request_from_shell(ReadHistoryOperation).then_send(Event::HistoryLoaded)
            }
            Event::HistoryLoaded(entries) => {
                model.session.history = entries;
                render::render()
            }
            Event::Navigate(screen) => {
                model.session.screen = screen;
                render::render()
            }
            Event::SelectEntity(id) => {
                if model.entities.iter().any(|e| e.id == id && !e.removed) {
                    model.session.selected_entity = Some(id);
                    // Always navigate into the app after picking an identity —
                    // otherwise after "Switch identity" the screen would stay
                    // on Identity with no way forward.
                    model.session.screen = if model.session.current_ledger.is_some() {
                        Screen::LedgerDetail
                    } else {
                        Screen::Ledgers
                    };
                    persist_only(model)
                } else {
                    notify("Unknown or removed member".to_string())
                }
            }
            Event::ResetUser => {
                model.session.selected_entity = None;
                model.session.screen = Screen::Identity;
                persist_only(model)
            }

            Event::AddEntity { display_name } => {
                match validation::validate_entity_name(&model.entities, &display_name, None) {
                    Err(msg) => notify(msg),
                    Ok(name) => {
                        let entity = Entity {
                            id: Uuid::new_v4(),
                            display_name: name,
                            removed: false,
                        };
                        let new_id = entity.id;
                        let payload = DomainEvent::EntityAdded {
                            entity: entity.clone(),
                        };
                        domain_change(model, payload, move |m| {
                            m.entities.push(entity);
                            // Flow 2: after saving entity.added during onboarding,
                            // select the new person. When adding a member from
                            // settings (identity already chosen), keep the selection.
                            if m.session.selected_entity.is_none() {
                                m.session.selected_entity = Some(new_id);
                                m.session.screen = Screen::Ledgers;
                            }
                        })
                    }
                }
            }
            Event::RenameEntity {
                entity_id,
                new_display_name,
            } => {
                match validation::validate_entity_name(
                    &model.entities,
                    &new_display_name,
                    Some(entity_id),
                ) {
                    Err(msg) => notify(msg),
                    Ok(name) => {
                        let payload = DomainEvent::EntityRenamed {
                            entity_id,
                            new_display_name: name.clone(),
                        };
                        domain_change(model, payload, move |m| {
                            if let Some(e) = m.entities.iter_mut().find(|e| e.id == entity_id) {
                                e.display_name = name;
                            }
                        })
                    }
                }
            }
            Event::RemoveEntity { entity_id } => {
                if model.session.selected_entity == Some(entity_id) {
                    return notify("You cannot remove your own identity".to_string());
                }
                if !model.entities.iter().any(|e| e.id == entity_id) {
                    return notify("Unknown member".to_string());
                }
                let payload = DomainEvent::EntityRemoved { entity_id };
                domain_change(model, payload, move |m| {
                    if let Some(e) = m.entities.iter_mut().find(|e| e.id == entity_id) {
                        // Tombstone: the record stays so history keeps the name.
                        e.removed = true;
                    }
                })
            }

            Event::SwitchLedger(id) => {
                if model.ledgers.iter().any(|l| l.id == id) {
                    model.session.current_ledger = Some(id);
                    model.session.screen = Screen::LedgerDetail;
                    // Records of the newly opened ledger are loaded from storage
                    // on demand; the shell answers with LedgerLoaded, which swaps
                    // the records in and only then persists (so a commit never
                    // carries another ledger's records under the new current).
                    Command::request_from_shell(ReadLedgerOperation { ledger_id: id }).then_send(
                        move |data| Event::LedgerLoaded {
                            ledger_id: id,
                            data,
                        },
                    )
                } else {
                    notify("Unknown ledger".to_string())
                }
            }
            Event::LedgerLoaded { ledger_id, data } => {
                if model.session.current_ledger == Some(ledger_id) {
                    model.expenses = data
                        .expenses
                        .into_iter()
                        .filter(|e| e.ledger_id == ledger_id)
                        .collect();
                    model.settlements = data
                        .settlements
                        .into_iter()
                        .filter(|s| s.ledger_id == ledger_id)
                        .collect();
                    // Now that memory holds the new current ledger's records,
                    // persist the session change (the merge in the shell keeps
                    // every other ledger's records from disk).
                    persist_only(model)
                } else {
                    render::render()
                }
            }
            Event::SetNewLedgerName(name) => {
                model.session.new_ledger.name = name;
                render::render()
            }
            Event::ToggleNewLedgerParticipant { id, checked } => {
                if checked {
                    if !model.session.new_ledger.participants.contains(&id) {
                        model.session.new_ledger.participants.push(id);
                    }
                } else {
                    model.session.new_ledger.participants.retain(|p| *p != id);
                }
                render::render()
            }
            Event::CreateLedger => {
                let name = model.session.new_ledger.name.trim().to_string();
                let participants = model.session.new_ledger.participants.clone();
                if name.is_empty() {
                    return notify("The ledger needs a name".to_string());
                }
                if let Err(msg) = validation::validate_participants(model, &participants) {
                    return notify(msg);
                }
                let ledger = Ledger {
                    id: Uuid::new_v4(),
                    display_name: name,
                    participants,
                };
                let new_id = ledger.id;
                let payload = DomainEvent::LedgerCreated {
                    ledger: ledger.clone(),
                };
                domain_change(model, payload, move |m| {
                    m.ledgers.push(ledger);
                    m.session.current_ledger = Some(new_id);
                    m.session.screen = Screen::LedgerDetail;
                    m.session.new_ledger = NewLedgerDraft::default();
                })
            }
            Event::RenameLedger {
                ledger_id,
                new_display_name,
            } => {
                let name = new_display_name.trim().to_string();
                if name.is_empty() {
                    return notify("The ledger needs a name".to_string());
                }
                if !model.ledgers.iter().any(|l| l.id == ledger_id) {
                    return notify("Unknown ledger".to_string());
                }
                let payload = DomainEvent::LedgerRenamed {
                    ledger_id,
                    new_display_name: name.clone(),
                };
                domain_change(model, payload, move |m| {
                    if let Some(l) = m.ledgers.iter_mut().find(|l| l.id == ledger_id) {
                        l.display_name = name;
                    }
                })
            }
            Event::AddLedgerParticipant {
                ledger_id,
                entity_id,
            } => {
                let Some(ledger) = model.ledgers.iter().find(|l| l.id == ledger_id) else {
                    return notify("Unknown ledger".to_string());
                };
                if ledger.participants.contains(&entity_id) {
                    return notify("Already a participant".to_string());
                }
                if let Err(msg) = validation::validate_participants(model, &[entity_id]) {
                    return notify(msg);
                }
                let payload = DomainEvent::LedgerParticipantAdded {
                    ledger_id,
                    entity_id,
                };
                domain_change(model, payload, move |m| {
                    if let Some(l) = m.ledgers.iter_mut().find(|l| l.id == ledger_id) {
                        l.participants.push(entity_id);
                    }
                })
            }
            Event::RemoveLedgerParticipant {
                ledger_id,
                entity_id,
            } => {
                let referenced = model.expenses.iter().any(|e| {
                    e.ledger_id == ledger_id && e.splits.iter().any(|s| s.entity_id == entity_id)
                }) || model.settlements.iter().any(|s| {
                    s.ledger_id == ledger_id && (s.from == entity_id || s.to == entity_id)
                });
                if referenced {
                    return notify(
                        "This member is used in expenses or settlements of the ledger".to_string(),
                    );
                }
                let payload = DomainEvent::LedgerParticipantRemoved {
                    ledger_id,
                    entity_id,
                };
                domain_change(model, payload, move |m| {
                    if let Some(l) = m.ledgers.iter_mut().find(|l| l.id == ledger_id) {
                        l.participants.retain(|p| *p != entity_id);
                    }
                })
            }

            Event::OpenExpenseForm(editing) => {
                model.session.editing_expense = editing;
                model.session.draft = ExpenseDraft::default();
                if let Some(ledger_id) = model.session.current_ledger {
                    let participants: Vec<Uuid> = model
                        .ledgers
                        .iter()
                        .find(|l| l.id == ledger_id)
                        .map(|l| {
                            l.participants
                                .iter()
                                .copied()
                                .filter(|p| model.entities.iter().any(|e| e.id == *p && !e.removed))
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Some(id) = editing {
                        if let Some(expense) = model.expenses.iter().find(|e| e.id == id).cloned() {
                            model.session.draft = ExpenseDraft {
                                description: expense.description,
                                amount_text: expense.amount.to_string(),
                                paid_by: Some(expense.paid_by),
                                split_among: expense.splits.iter().map(|s| s.entity_id).collect(),
                                error: None,
                            };
                        }
                    } else {
                        model.session.draft.paid_by = model
                            .session
                            .selected_entity
                            .filter(|id| participants.contains(id))
                            .or_else(|| participants.first().copied());
                        model.session.draft.split_among = participants;
                    }
                }
                model.session.screen = Screen::ExpenseForm;
                render::render()
            }
            Event::UpdateDraft(draft) => {
                model.session.draft = draft;
                render::render()
            }
            Event::SetDraftDescription(text) => {
                model.session.draft.description = text;
                render::render()
            }
            Event::SetDraftAmount(text) => {
                model.session.draft.amount_text = text;
                render::render()
            }
            Event::SetDraftPayer(id) => {
                model.session.draft.paid_by = id;
                render::render()
            }
            Event::ToggleDraftParticipant { id, checked } => {
                if checked {
                    if !model.session.draft.split_among.contains(&id) {
                        model.session.draft.split_among.push(id);
                    }
                } else {
                    model.session.draft.split_among.retain(|p| *p != id);
                }
                render::render()
            }
            Event::SubmitExpense => {
                let Some(ledger_id) = model.session.current_ledger else {
                    return notify("No ledger selected".to_string());
                };
                let expense_id = model.session.editing_expense.unwrap_or_else(Uuid::new_v4);
                let draft = model.session.draft.clone();
                match validation::build_expense(model, ledger_id, expense_id, &draft) {
                    Err(msg) => {
                        model.session.draft.error = Some(msg);
                        render::render()
                    }
                    Ok(expense) => {
                        let payload = if model.session.editing_expense.is_some() {
                            DomainEvent::ExpenseUpdated {
                                expense_id,
                                expense: expense.clone(),
                            }
                        } else {
                            DomainEvent::ExpenseCreated {
                                expense: expense.clone(),
                            }
                        };
                        domain_change(model, payload, move |m| {
                            if m.session.editing_expense.is_some() {
                                if let Some(e) = m.expenses.iter_mut().find(|e| e.id == expense.id)
                                {
                                    *e = expense;
                                }
                            } else {
                                m.expenses.push(expense);
                            }
                            m.session.screen = Screen::LedgerDetail;
                            m.session.editing_expense = None;
                            m.session.draft = ExpenseDraft::default();
                        })
                    }
                }
            }
            Event::DeleteExpense(id) => {
                if !model.expenses.iter().any(|e| e.id == id) {
                    return notify("Unknown expense".to_string());
                }
                let payload = DomainEvent::ExpenseDeleted { expense_id: id };
                domain_change(model, payload, move |m| {
                    m.expenses.retain(|e| e.id != id);
                    m.session.screen = Screen::LedgerDetail;
                    m.session.editing_expense = None;
                    m.session.draft = ExpenseDraft::default();
                })
            }

            Event::OpenSettle => {
                let options: Vec<Uuid> = model
                    .session
                    .current_ledger
                    .and_then(|lid| {
                        model.ledgers.iter().find(|l| l.id == lid).map(|l| {
                            l.participants
                                .iter()
                                .copied()
                                .filter(|p| model.entities.iter().any(|e| e.id == *p && !e.removed))
                                .collect()
                        })
                    })
                    .unwrap_or_default();
                let mut settle = SettleDraft::default();
                settle.from = model
                    .session
                    .selected_entity
                    .filter(|id| options.contains(id));
                settle.to = options.iter().copied().find(|id| Some(*id) != settle.from);
                model.session.settle = settle;
                model.session.screen = Screen::Settle;
                render::render()
            }
            Event::SetSettleFrom(from) => {
                model.session.settle.from = from;
                render::render()
            }
            Event::SetSettleTo(to) => {
                model.session.settle.to = to;
                render::render()
            }
            Event::SetSettleAmount(amount_text) => {
                model.session.settle.amount_text = amount_text;
                render::render()
            }
            Event::RecordSettlement => {
                let Some(ledger_id) = model.session.current_ledger else {
                    return notify("No ledger selected".to_string());
                };
                let Some(ledger) = model.ledgers.iter().find(|l| l.id == ledger_id).cloned() else {
                    return notify("Unknown ledger".to_string());
                };
                let settle = model.session.settle.clone();
                let (Some(from), Some(to)) = (settle.from, settle.to) else {
                    model.session.settle.error = Some("Choose payer and receiver".to_string());
                    return render::render();
                };
                match validation::validate_settlement(model, &ledger, from, to, &settle.amount_text)
                {
                    Err(msg) => {
                        model.session.settle.error = Some(msg);
                        render::render()
                    }
                    Ok((amount, currency)) => {
                        let settlement = Settlement {
                            id: Uuid::new_v4(),
                            ledger_id,
                            from,
                            to,
                            amount,
                            currency,
                            datetime: Utc::now(),
                        };
                        let payload = DomainEvent::SettlementRecorded {
                            settlement: settlement.clone(),
                        };
                        domain_change(model, payload, move |m| {
                            m.settlements.push(settlement);
                            m.session.screen = Screen::LedgerDetail;
                            m.session.settle = SettleDraft::default();
                        })
                    }
                }
            }
        }
    }

    fn view(&self, model: &Self::Model) -> Self::ViewModel {
        // Identity gate: without a selected identity we always show Identity.
        let screen = if model.session.selected_entity.is_none() {
            Screen::Identity
        } else {
            model.session.screen
        };

        let entities: Vec<EntityVm> = model
            .entities
            .iter()
            .map(|e| EntityVm {
                id: e.id,
                display_name: e.display_name.clone(),
                removed: e.removed,
                is_selected: model.session.selected_entity == Some(e.id),
            })
            .collect();

        let ledgers: Vec<LedgerSummaryVm> = model
            .ledgers
            .iter()
            .map(|l| LedgerSummaryVm {
                id: l.id,
                display_name: l.display_name.clone(),
                is_current: model.session.current_ledger == Some(l.id),
            })
            .collect();

        let current_ledger = model.session.current_ledger.and_then(|lid| {
            let ledger = model.ledgers.iter().find(|l| l.id == lid)?;
            let mut expenses: Vec<ExpenseVm> = model
                .expenses
                .iter()
                .filter(|e| e.ledger_id == lid)
                .map(|e| ExpenseVm {
                    id: e.id,
                    description: e.description.clone(),
                    amount_text: e.amount.to_string(),
                    currency: e.currency.clone(),
                    paid_by_name: entity_name(model, e.paid_by),
                    datetime_text: e.datetime.to_rfc3339(),
                    shares: e
                        .splits
                        .iter()
                        .map(|s| ShareVm {
                            entity_id: s.entity_id,
                            entity_name: entity_name(model, s.entity_id),
                            amount_text: accounting::share_of(e, s.entity_id).to_string(),
                        })
                        .collect(),
                })
                .collect();
            expenses.sort_by(|a, b| b.datetime_text.cmp(&a.datetime_text).then(a.id.cmp(&b.id)));

            let exact = accounting::exact_balances(lid, &model.expenses, &model.settlements);
            let mut balances: Vec<BalanceVm> = Vec::new();
            let mut keys: Vec<(Uuid, String)> = exact.keys().cloned().collect();
            keys.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
            for (entity_id, currency) in keys {
                let exact_balance = &exact[&(entity_id, currency.clone())];
                let payable = accounting::payable_balances(&exact, &currency);
                let cents = payable
                    .iter()
                    .find(|(id, _)| *id == entity_id)
                    .map(|(_, c)| *c)
                    .unwrap_or(0);
                balances.push(BalanceVm {
                    entity_id,
                    entity_name: entity_name(model, entity_id),
                    payable_text: accounting::format_cents(cents),
                    currency: currency.clone(),
                    exact_text: exact_balance.to_string(),
                });
            }

            Some(LedgerDetailVm {
                id: ledger.id,
                display_name: ledger.display_name.clone(),
                participants: ledger
                    .participants
                    .iter()
                    .map(|p| {
                        let e = model.entities.iter().find(|e| e.id == *p);
                        EntityVm {
                            id: *p,
                            display_name: e.map(|e| e.display_name.clone()).unwrap_or_default(),
                            removed: e.is_some_and(|e| e.removed),
                            is_selected: model.session.selected_entity == Some(*p),
                        }
                    })
                    .collect(),
                expenses,
                balances,
            })
        });

        let draft = {
            let ledger_participants: Vec<(Uuid, String)> = model
                .session
                .current_ledger
                .and_then(|lid| model.ledgers.iter().find(|l| l.id == lid))
                .map(|l| {
                    l.participants
                        .iter()
                        .map(|p| (*p, entity_name(model, *p)))
                        .collect()
                })
                .unwrap_or_default();
            ExpenseDraftVm {
                editing: model.session.editing_expense,
                description: model.session.draft.description.clone(),
                amount_text: model.session.draft.amount_text.clone(),
                paid_by: model.session.draft.paid_by,
                participants: ledger_participants
                    .into_iter()
                    .map(|(id, display_name)| ParticipantOptionVm {
                        checked: model.session.draft.split_among.contains(&id),
                        id,
                        display_name,
                    })
                    .collect(),
                error: model.session.draft.error.clone(),
            }
        };

        let settle = {
            let options: Vec<EntityVm> = model
                .session
                .current_ledger
                .and_then(|lid| model.ledgers.iter().find(|l| l.id == lid))
                .map(|l| {
                    l.participants
                        .iter()
                        .filter(|p| model.entities.iter().any(|e| e.id == **p && !e.removed))
                        .map(|p| EntityVm {
                            id: *p,
                            display_name: entity_name(model, *p),
                            removed: false,
                            is_selected: false,
                        })
                        .collect()
                })
                .unwrap_or_default();
            SettleVm {
                from: model.session.settle.from,
                to: model.session.settle.to,
                amount_text: model.session.settle.amount_text.clone(),
                options,
                error: model.session.settle.error.clone(),
            }
        };

        let new_ledger = NewLedgerVm {
            name: model.session.new_ledger.name.clone(),
            participants: model
                .entities
                .iter()
                .filter(|e| !e.removed)
                .map(|e| ParticipantOptionVm {
                    id: e.id,
                    display_name: e.display_name.clone(),
                    checked: model.session.new_ledger.participants.contains(&e.id),
                })
                .collect(),
        };

        ViewModel {
            screen,
            entities,
            selected_entity: model.session.selected_entity,
            ledgers,
            current_ledger,
            draft,
            new_ledger,
            settle,
            history: model
                .session
                .history
                .iter()
                .map(|e| HistoryEntryVm {
                    id: e.id,
                    event_type: e.event_type.clone(),
                    at: e.at.to_rfc3339(),
                    by: e.by,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crux_core::Core;

    fn core() -> Core<BorrowChecker> {
        Core::new()
    }

    fn entity_id(core: &Core<BorrowChecker>, name: &str) -> Uuid {
        core.view()
            .entities
            .iter()
            .find(|e| e.display_name == name)
            .unwrap()
            .id
    }

    /// Set up Ana + Bo, a ledger with both, return the core.
    fn setup_two_entities() -> Core<BorrowChecker> {
        let core = core();
        core.process_event(Event::AddEntity {
            display_name: "Ana".to_string(),
        });
        core.process_event(Event::AddEntity {
            display_name: "Bo".to_string(),
        });
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SetNewLedgerName("Trip".to_string()));
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: ana,
            checked: true,
        });
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: bo,
            checked: true,
        });
        core.process_event(Event::CreateLedger);
        core
    }

    fn draft_from_vm(vm: &ExpenseDraftVm) -> ExpenseDraft {
        ExpenseDraft {
            description: vm.description.clone(),
            amount_text: vm.amount_text.clone(),
            paid_by: vm.paid_by,
            split_among: vm
                .participants
                .iter()
                .filter(|p| p.checked)
                .map(|p| p.id)
                .collect(),
            error: None,
        }
    }

    fn add_expense(core: &Core<BorrowChecker>, amount: &str) {
        core.process_event(Event::OpenExpenseForm(None));
        let mut draft = draft_from_vm(&core.view().draft);
        draft.amount_text = amount.to_string();
        core.process_event(Event::UpdateDraft(draft));
        core.process_event(Event::SubmitExpense);
    }

    fn persist_effects(core: &Core<BorrowChecker>, event: Event) -> Vec<PersistOperation> {
        core.process_event(event)
            .into_iter()
            .filter_map(|e| match e {
                Effect::Persist(op) => Some(op.operation),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn payer_can_be_switched_to_another_participant() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SelectEntity(ana));
        core.process_event(Event::OpenExpenseForm(None));
        // Default payer is the selected identity (Ana); switch to Bo.
        assert_eq!(core.view().draft.paid_by, Some(ana));
        core.process_event(Event::SetDraftPayer(Some(bo)));
        let mut draft = draft_from_vm(&core.view().draft);
        draft.amount_text = "12".to_string();
        core.process_event(Event::UpdateDraft(draft));
        core.process_event(Event::SubmitExpense);
        let ledger = core.view().current_ledger.unwrap();
        assert_eq!(ledger.expenses.len(), 1);
        assert_eq!(ledger.expenses[0].paid_by_name, "Bo");
    }

    #[test]
    fn participant_added_after_first_form_open_shows_up_on_reopen() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::SelectEntity(ana));
        // Open and cancel a form first (participants = Ana, Bo).
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::Navigate(Screen::LedgerDetail));
        // Add Cleo as member and as ledger participant.
        core.process_event(Event::AddEntity {
            display_name: "Cleo".into(),
        });
        let cleo = entity_id(&core, "Cleo");
        let ledger_id = core.view().ledgers[0].id;
        core.process_event(Event::AddLedgerParticipant {
            ledger_id,
            entity_id: cleo,
        });
        // Reopen the form: Cleo must be selectable as payer and in the split list.
        core.process_event(Event::OpenExpenseForm(None));
        let vm = core.view();
        let names: Vec<String> = vm
            .draft
            .participants
            .iter()
            .map(|p| p.display_name.clone())
            .collect();
        assert!(
            names.iter().any(|n| n == "Cleo"),
            "split list missing Cleo: {names:?}"
        );
        core.process_event(Event::SetDraftPayer(Some(cleo)));
        assert_eq!(core.view().draft.paid_by, Some(cleo));
    }

    #[test]
    fn shared_case_ana_pays_12_for_two_split_equally() {
        // The shared test case from docs/architecture.md: Ana pays 12 for
        // herself and Bo, split equally → Ana +6, Bo −6.
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::SelectEntity(ana)); // adding Bo auto-selected Bo
        add_expense(&core, "12");

        let vm = core.view();
        assert_eq!(vm.screen, Screen::LedgerDetail);
        let ledger = vm.current_ledger.as_ref().unwrap();
        assert_eq!(ledger.expenses.len(), 1);
        let balances: Vec<(&str, &str)> = ledger
            .balances
            .iter()
            .map(|b| (b.entity_name.as_str(), b.payable_text.as_str()))
            .collect();
        assert!(balances.contains(&("Ana", "6.00")));
        assert!(balances.contains(&("Bo", "-6.00")));

        // The event log is persisted via the storage backend; the core keeps
        // the last_event index (one entry per record: 2 entities + ledger + expense).
        let persists = persist_effects(&core, Event::SelectEntity(ana));
        let model = &persists.last().unwrap().model;
        assert_eq!(model.last_event.len(), 4);
        // The expense's creation event is the head of its chain.
        let expense_id = core.view().current_ledger.as_ref().unwrap().expenses[0].id;
        assert!(model.last_event.contains_key(&expense_id));
    }

    #[test]
    fn switching_ledger_requests_on_demand_load_and_swaps_records() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SelectEntity(ana));
        add_expense(&core, "12");
        let first_ledger = core.view().ledgers[0].id;

        // Create a second ledger (becomes current, no expenses yet).
        core.process_event(Event::SetNewLedgerName("Other".into()));
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: ana,
            checked: true,
        });
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: bo,
            checked: true,
        });
        core.process_event(Event::CreateLedger);
        let second_ledger = core.view().ledgers[1].id;
        assert!(core.view().current_ledger.unwrap().expenses.is_empty());

        // Switching back must request the first ledger's records on demand.
        let effects = core.process_event(Event::SwitchLedger(first_ledger));
        assert!(effects.iter().any(|e| matches!(e, Effect::ReadLedger(_))));
        assert_eq!(core.view().screen, Screen::LedgerDetail);

        // The shell answers with the stored records; the model swaps them in.
        let expense = Expense {
            id: Uuid::new_v4(),
            ledger_id: first_ledger,
            description: "stored".into(),
            paid_by: ana,
            amount: bigdecimal::BigDecimal::from(12),
            currency: "EUR".into(),
            datetime: chrono::Utc::now(),
            splits: vec![crate::domain::Split {
                entity_id: ana,
                kind: crate::domain::SplitKind::Ratio(
                    crate::domain::Ratio::equal_share(1).unwrap(),
                ),
            }],
        };
        let data = LedgerData {
            expenses: vec![expense],
            settlements: vec![],
        };
        core.process_event(Event::LedgerLoaded {
            ledger_id: first_ledger,
            data,
        });
        let vm = core.view();
        assert_eq!(vm.current_ledger.as_ref().unwrap().expenses.len(), 1);
        let _ = second_ledger;
    }

    #[test]
    fn load_history_requests_storage_and_exposes_entries_in_view() {
        let core = setup_two_entities();
        let effects = core.process_event(Event::LoadHistory);
        assert!(effects.iter().any(|e| matches!(e, Effect::ReadHistory(_))));
        // The shell would answer with storage contents; simulate that:
        let entry = EventEnvelope {
            id: Uuid::new_v4(),
            event_type: "expense.created".to_string(),
            payload: DomainEvent::ExpenseDeleted {
                expense_id: Uuid::new_v4(),
            },
            at: chrono::Utc::now(),
            by: Uuid::new_v4(),
            previous: vec![],
            corrects: None,
        };
        core.process_event(Event::HistoryLoaded(vec![entry]));
        let vm = core.view();
        assert_eq!(vm.history.len(), 1);
        assert_eq!(vm.history[0].event_type, "expense.created");
    }

    #[test]
    fn add_entity_rejects_duplicate_names_and_selects_the_new_one() {
        let core = core();
        core.process_event(Event::AddEntity {
            display_name: "Ana".to_string(),
        });
        assert_eq!(core.view().selected_entity, Some(entity_id(&core, "Ana")));

        // Duplicate name → notify, no state change, no persist.
        let effects = core.process_event(Event::AddEntity {
            display_name: "Ana".to_string(),
        });
        assert!(effects.iter().any(|e| matches!(e, Effect::Notify(_))));
        assert!(!effects.iter().any(|e| matches!(e, Effect::Persist(_))));
        assert_eq!(core.view().entities.len(), 1);
    }

    #[test]
    fn expense_validation_rejects_bad_amount_and_non_participant_payer() {
        let core = setup_two_entities();
        let outsider = {
            core.process_event(Event::AddEntity {
                display_name: "Cleo".to_string(),
            });
            entity_id(&core, "Cleo")
        };
        // Adding Cleo auto-selected her; switch back to a ledger participant.
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::SelectEntity(ana));
        core.process_event(Event::Navigate(Screen::LedgerDetail));

        // Amount not a number → inline error, nothing persisted.
        core.process_event(Event::OpenExpenseForm(None));
        let mut draft = draft_from_vm(&core.view().draft);
        draft.amount_text = "abc".to_string();
        core.process_event(Event::UpdateDraft(draft));
        let effects = core.process_event(Event::SubmitExpense);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Persist(_))));
        assert_eq!(
            core.view().draft.error.as_deref(),
            Some("'abc' is not a valid amount")
        );

        // Payer not in the ledger → rejected.
        let mut draft = draft_from_vm(&core.view().draft);
        draft.amount_text = "5".to_string();
        draft.paid_by = Some(outsider);
        core.process_event(Event::UpdateDraft(draft));
        core.process_event(Event::SubmitExpense);
        assert_eq!(
            core.view().draft.error.as_deref(),
            Some("The payer must be a participant of the ledger")
        );
        assert!(core.view().current_ledger.unwrap().expenses.is_empty());
    }

    #[test]
    fn delete_expense_removes_it_from_balances_but_keeps_history() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        let expense_id = core.view().current_ledger.as_ref().unwrap().expenses[0].id;

        let persists = persist_effects(&core, Event::DeleteExpense(expense_id));
        assert_eq!(persists.len(), 1);
        assert_eq!(persists[0].events.len(), 1);
        assert_eq!(persists[0].events[0].event_type, "expense.deleted");
        // The update envelope links to the creation envelope.
        assert_eq!(persists[0].events[0].previous.len(), 1);

        let ledger = core.view().current_ledger.unwrap();
        assert!(ledger.expenses.is_empty());
        assert!(ledger.balances.iter().all(|b| b.payable_text == "0.00"));
        // The log lives in storage; the core keeps one index entry per record
        // (2 entities + ledger + expense).
        assert_eq!(persists[0].model.last_event.len(), 4);
    }

    #[test]
    fn record_settlement_settles_balances() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        let bo = entity_id(&core, "Bo");
        let ana = entity_id(&core, "Ana");

        // Ana paid 12, so Bo owes Ana 6: Bo pays Ana.
        core.process_event(Event::OpenSettle);
        core.process_event(Event::SetSettleFrom(Some(bo)));
        core.process_event(Event::SetSettleTo(Some(ana)));
        core.process_event(Event::SetSettleAmount("6".to_string()));
        let persists = persist_effects(&core, Event::RecordSettlement);
        assert_eq!(persists[0].events[0].event_type, "settlement.recorded");

        let ledger = core.view().current_ledger.unwrap();
        assert!(ledger.balances.iter().all(|b| b.payable_text == "0.00"));
    }

    #[test]
    fn settlement_rejects_same_payer_and_receiver() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::OpenSettle);
        core.process_event(Event::SetSettleFrom(Some(ana)));
        core.process_event(Event::SetSettleTo(Some(ana)));
        core.process_event(Event::SetSettleAmount("1".to_string()));
        let effects = core.process_event(Event::RecordSettlement);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Persist(_))));
        assert_eq!(
            core.view().settle.error.as_deref(),
            Some("Payer and receiver must differ")
        );
    }

    #[test]
    fn removing_an_entity_tombstones_it_and_blocks_self_removal() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SelectEntity(ana)); // make Ana the current identity
        add_expense(&core, "12");

        // Self-removal rejected.
        let effects = core.process_event(Event::RemoveEntity { entity_id: ana });
        assert!(effects.iter().any(|e| matches!(e, Effect::Notify(_))));
        assert!(
            !core
                .view()
                .entities
                .iter()
                .find(|e| e.id == ana)
                .unwrap()
                .removed
        );

        // Removing Bo tombstones him: still listed, still named in the expense.
        core.process_event(Event::RemoveEntity { entity_id: bo });
        let bo_vm = core
            .view()
            .entities
            .iter()
            .find(|e| e.id == bo)
            .unwrap()
            .clone();
        assert!(bo_vm.removed);
        let ledger = core.view().current_ledger.unwrap();
        assert_eq!(ledger.expenses[0].shares.len(), 2);
        assert!(
            ledger.expenses[0]
                .shares
                .iter()
                .any(|s| s.entity_name == "Bo")
        );
    }

    #[test]
    fn identity_gate_forces_identity_screen_until_selection() {
        let core = core();
        assert_eq!(core.view().screen, Screen::Identity);
        core.process_event(Event::Navigate(Screen::Settings));
        assert_eq!(
            core.view().screen,
            Screen::Identity,
            "gate overrides navigation"
        );
        core.process_event(Event::AddEntity {
            display_name: "Ana".to_string(),
        });
        assert_eq!(core.view().screen, Screen::Ledgers);
    }

    #[test]
    fn model_serializes_for_storage_roundtrip() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        let ana = entity_id(&core, "Ana");
        let persists = persist_effects(&core, Event::SelectEntity(ana));
        let model = &persists.last().unwrap().model;
        let json = serde_json::to_string(model).unwrap();
        let back: Model = serde_json::from_str(&json).unwrap();
        assert_eq!(back.version, model.version);
        assert_eq!(back.entities.len(), 2);
        assert_eq!(back.expenses.len(), 1);
        assert_eq!(back.last_event.len(), model.last_event.len());
        // The persisted model carries no event log.
        assert!(json.contains("last_event"));
        assert!(!json.contains("\"history\":"));
    }
}

#[cfg(test)]
mod repro_tests {
    use super::*;
    use crux_core::Core;

    #[test]
    fn adding_a_member_from_settings_keeps_the_current_identity() {
        let core = Core::<BorrowChecker>::new();
        core.process_event(Event::AddEntity {
            display_name: "Ana".into(),
        });
        let ana = core
            .view()
            .entities
            .iter()
            .find(|e| e.display_name == "Ana")
            .unwrap()
            .id;
        // Ana is auto-selected during onboarding.
        assert_eq!(core.view().selected_entity, Some(ana));
        // Adding another member afterwards must NOT switch identity.
        core.process_event(Event::AddEntity {
            display_name: "Cleo".into(),
        });
        assert_eq!(core.view().selected_entity, Some(ana));
    }

    #[test]
    fn selecting_identity_with_existing_ledger_leaves_identity_screen() {
        let core = Core::<BorrowChecker>::new();
        core.process_event(Event::AddEntity {
            display_name: "Ana".into(),
        });
        let ana = core
            .view()
            .entities
            .iter()
            .find(|e| e.display_name == "Ana")
            .unwrap()
            .id;
        // Create a ledger, then switch identity (back to the identity screen)...
        core.process_event(Event::SetNewLedgerName("Trip".into()));
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: ana,
            checked: true,
        });
        core.process_event(Event::CreateLedger);
        core.process_event(Event::ResetUser);
        assert_eq!(core.view().screen, Screen::Identity);
        // ...and picking the identity again must land in the app, not on Identity.
        core.process_event(Event::SelectEntity(ana));
        assert_eq!(core.view().screen, Screen::LedgerDetail);
    }

    #[test]
    fn new_ledger_participant_appears_as_payer_option() {
        let core = Core::<BorrowChecker>::new();
        core.process_event(Event::AddEntity {
            display_name: "Ana".into(),
        });
        core.process_event(Event::AddEntity {
            display_name: "Bo".into(),
        });
        let ana = core
            .view()
            .entities
            .iter()
            .find(|e| e.display_name == "Ana")
            .unwrap()
            .id;
        let bo = core
            .view()
            .entities
            .iter()
            .find(|e| e.display_name == "Bo")
            .unwrap()
            .id;
        core.process_event(Event::SetNewLedgerName("Trip".into()));
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: ana,
            checked: true,
        });
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: bo,
            checked: true,
        });
        core.process_event(Event::CreateLedger);
        let ledger_id = core.view().ledgers[0].id;

        // Add a new member and add them to the ledger (what settings does).
        core.process_event(Event::AddEntity {
            display_name: "Cleo".into(),
        });
        let cleo = core
            .view()
            .entities
            .iter()
            .find(|e| e.display_name == "Cleo")
            .unwrap()
            .id;
        core.process_event(Event::SelectEntity(ana));
        core.process_event(Event::AddLedgerParticipant {
            ledger_id,
            entity_id: cleo,
        });

        // Open a new expense form: payer options should include Cleo.
        core.process_event(Event::OpenExpenseForm(None));
        let vm = core.view();
        let names: Vec<String> = vm
            .draft
            .participants
            .iter()
            .map(|p| p.display_name.clone())
            .collect();
        eprintln!("payer options: {names:?}");
        assert!(
            names.iter().any(|n| n == "Cleo"),
            "new participant missing from payer options: {names:?}"
        );
    }
}
