//! BorrowChecker shared core (MVP).
//!
//! A [Crux](https://redbadger.github.io/crux/) app: the shell sends [`Event`]s
//! in, the core folds them into the [`Model`] and returns [`Effect`]s for the
//! shell. The spec-shaped [`ViewModel`] contains only host-formatted display
//! strings plus raw editor inputs.
//!
//! This interim milestone keeps the Crux core, JSON storage and domain event
//! behavior. Sync and durable `expense.resolved` conflict resolution arrive
//! with the sync/git milestone; disputes here are transient e2e fixtures.

pub mod accounting;
pub mod domain;
#[cfg(test)]
mod management_tests;
pub mod settlement;
mod validation;
mod view;

pub use validation::{RemoveBlockReason, remove_block_reason, remove_block_reason_copy};
pub use view::*;

use std::collections::{BTreeMap, BTreeSet};

use bigdecimal::BigDecimal;
use chrono::Utc;
use crux_core::{
    App, Command,
    capability::Operation,
    macros::effect,
    render::{self, RenderOperation},
};
use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use domain::{
    CustomShareDraft, Dispute, DisputeChoice, DomainEvent, Entity, EventEnvelope, Expense,
    ExpenseDraft, Ledger, NewLedgerDraft, Screen, SettleDraft, Settlement, SplitKind, SplitMode,
    StagedPerson,
};

/// Application state owned by the core.
///
/// Invariant: `expenses`/`settlements` hold only the *current* ledger's
/// records — everything else is loaded from storage on demand. Entities and
/// ledger metadata are group-level and always in memory.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Rebuild the domain model from a persisted event log. Uses the same
    /// [`apply_domain_event`] path as live events, so replay and live processing
    /// cannot drift. Session state is device-local and stays default; the shell
    /// stamps the authoritative storage version afterwards.
    pub fn replay(envelopes: &[EventEnvelope]) -> Model {
        let mut model = Model::default();
        apply_envelopes(&mut model, envelopes);
        model
    }

    /// Shared removal predicate for management projections and commands.
    pub fn remove_block_reason(
        &self,
        ledger_id: Uuid,
        entity_id: Uuid,
    ) -> Option<RemoveBlockReason> {
        remove_block_reason(self, ledger_id, entity_id)
    }

    /// Storage is trusted, but hydration sanitizes identity duplicates so a
    /// hand-crafted or older document cannot subtract one entity twice.
    pub fn sanitize_expense_splits(expenses: &mut [Expense]) {
        for expense in expenses {
            let mut seen = BTreeSet::new();
            expense.splits.retain(|split| seen.insert(split.entity_id));
        }
    }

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
        self.session.records_loaded_for = self.session.current_ledger;
        Self::sanitize_expense_splits(&mut self.expenses);
    }

    /// Hydrate from the storage envelope, not the possibly stale version inside
    /// the serialized model. The high-water mark is transient session state.
    pub fn set_authoritative_version(&mut self, version: u64) {
        self.version = version;
        self.session.observed_storage_version = self.session.observed_storage_version.max(version);
    }
}

/// Recovery state for the single frozen save operation, when one exists.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SaveState {
    #[default]
    Idle,
    Saving {
        change_id: Uuid,
    },
    RetryRequired {
        change_id: Uuid,
    },
    CheckingOutcome {
        change_id: Uuid,
    },
    Reconciling {
        change_id: Uuid,
    },
    /// The same change ID names different durable content. Only an
    /// authoritative re-read may resolve this state; blind retry is forbidden.
    IntegrityError {
        change_id: Uuid,
    },
}

impl SaveState {
    pub fn change_id(self) -> Option<Uuid> {
        match self {
            SaveState::Idle => None,
            SaveState::Saving { change_id }
            | SaveState::RetryRequired { change_id }
            | SaveState::CheckingOutcome { change_id }
            | SaveState::Reconciling { change_id }
            | SaveState::IntegrityError { change_id } => Some(change_id),
        }
    }
}

/// Typed storage failures. `SaveFailed::Io` is a confirmed pre-commit read
/// failure; I/O from the commit attempt itself is represented by
/// `Event::SaveUnknown` instead of being misreported as confirmed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SaveFailure {
    Io,
    Corrupt,
    VersionMismatch {
        expected: u64,
        actual: u64,
    },
    DuplicateChange {
        change_id: Uuid,
        differing_content: bool,
    },
    UnsupportedFormatVersion {
        found: u32,
    },
    /// A committed change ID whose durable content hash does not match the
    /// frozen operation. This is an integrity failure, not a retryable save.
    IntegrityError {
        change_id: Uuid,
    },
}

/// Whether cancellation may retire an uncommitted operation. Legacy commands
/// mutate the live model optimistically and therefore cannot be cancelled as
/// though they were staged drafts.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SaveStaging {
    Staged,
    #[default]
    LegacyOptimistic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttemptPhase {
    Persist,
    Lookup,
    Reload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Attempt {
    pub id: u64,
    pub phase: AttemptPhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RecordAttempt {
    pub record_id: Uuid,
    pub attempt_id: u64,
}

/// Authoritative answer to a durable change-ID lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SaveOutcome {
    Committed,
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReconcileAction {
    Retire,
    Publish,
    Cancel,
    Integrity,
}

/// Navigation held until the matching save is acknowledged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeferredNavigation {
    pub change_id: Uuid,
    pub screen: Screen,
    pub clear_editor: bool,
    pub clear_settle: bool,
    pub clear_new_ledger: bool,
    pub draft_revision: u64,
    pub settle_revision: u64,
    pub new_ledger_revision: u64,
}

/// A dispute resolution held until the matching save is acknowledged. The
/// dispute remains visible while the save is in flight and after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolveKind {
    Keep,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeferredResolve {
    pub change_id: Uuid,
    pub dispute: Dispute,
    pub reviewed_version_ids: BTreeSet<Uuid>,
    /// Keep requires this exact non-deletion pick. Delete may be unpicked;
    /// its protection is the reviewed_version_ids set captured at submit.
    pub picked_version_id: Option<Uuid>,
    pub kind: ResolveKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ManagementOperationKind {
    SelectIdentity,
    CreateIdentity,
    CreateGroup,
    RenameGroup,
    AddMember,
    AddPersonToGroup,
    RemoveMember,
}

/// Core-owned outcome continuation. It is keyed to the original target and
/// editable revision, retained across sheet navigation, and consumed once by
/// the matching acknowledgment.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ManagementContinuation {
    pub change_id: Uuid,
    pub kind: ManagementOperationKind,
    pub target_id: Uuid,
    pub entity_id: Option<Uuid>,
    pub created_entity_ids: Vec<Uuid>,
    pub name: String,
    pub draft_revision: u64,
}

fn record_management_outcome(
    model: &mut Model,
    pending: &ManagementContinuation,
    outcome: ManagementOutcome,
) {
    model.session.management_outcome = Some(ManagementOutcomeVm {
        change_id: pending.change_id,
        kind: pending.kind,
        target_id: pending.target_id,
        entity_id: pending.entity_id,
        created_entity_ids: pending.created_entity_ids.clone(),
        draft_revision: pending.draft_revision,
        outcome,
    });
}

fn clear_selection_save(model: &mut Model, change_id: Uuid) {
    if model
        .session
        .selection_save
        .is_some_and(|pending| pending.change_id == change_id)
    {
        model.session.selection_save = None;
        model.session.selection_save_error = None;
    }
}

fn confirmed_save_error(model: &mut Model, operation: &PersistOperation) -> String {
    let selection = model
        .session
        .selection_save
        .filter(|pending| pending.change_id == operation.change_id);
    if let Some(selection) = selection {
        let name = operation
            .model
            .ledgers
            .iter()
            .find(|ledger| ledger.id == selection.ledger_id)
            .map(|ledger| ledger.display_name.as_str())
            .unwrap_or("Unknown group");
        let message = format!("Opened {name}, but couldn't save your selection. Try again.");
        model.session.selection_save_error = Some(message.clone());
        message
    } else {
        SAVE_ERROR.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoveRejection {
    pub ledger_id: Uuid,
    pub entity_id: Uuid,
    pub reason: RemoveBlockReason,
}

enum DeferredAction {
    Editor,
    Settlement,
    Management(ManagementContinuation),
    Resolve {
        dispute: Dispute,
        picked_version_id: Option<Uuid>,
        kind: ResolveKind,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SelectionSave {
    pub change_id: Uuid,
    pub ledger_id: Uuid,
}

/// Device-local session state (navigation, selection, form drafts).
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    /// History entries loaded on demand via `Event::LoadHistory`. Transient:
    /// never persisted — the event log lives in storage.
    #[serde(skip)]
    pub history: Vec<EventEnvelope>,
    /// Monotonic request generation used to reject delayed history responses.
    #[serde(skip)]
    pub history_generation: u64,
    pub screen: Screen,
    pub selected_entity: Option<Uuid>,
    pub current_ledger: Option<Uuid>,
    pub editing_expense: Option<Uuid>,
    pub draft: ExpenseDraft,
    pub settle: SettleDraft,
    /// Proposed settlement plans from `Event::ProposeSettlementPlan`, one per
    /// currency with nonzero balances. Transient: holds the computed plans
    /// until the user confirms or dismisses them.
    #[serde(skip)]
    pub settlement_plans: Vec<settlement::SettlementPlan>,
    /// The ledger these plans were computed for. Used to reject stale plans
    /// after a ledger switch.
    #[serde(skip)]
    pub settlement_plans_ledger: Option<Uuid>,
    /// Per-currency errors from the last `ProposeSettlementPlan`. Currencies
    /// that failed are excluded from `settlement_plans` but their errors are
    /// shown alongside successful plans.
    #[serde(skip)]
    pub settlement_plan_errors: Vec<(String, String)>,
    /// Entire management draft is transient, including staged people and IDs.
    #[serde(skip)]
    pub new_ledger: NewLedgerDraft,
    /// Onboarding input is retained until its matching identity save is acked.
    #[serde(skip)]
    pub identity_name: String,
    #[serde(skip)]
    pub identity_selection: Option<Uuid>,
    #[serde(skip)]
    pub identity_revision: u64,
    /// Settings' atomic new-person input and its continuation revision.
    #[serde(skip)]
    pub add_person_name: String,
    #[serde(skip)]
    pub add_person_ledger: Option<Uuid>,
    #[serde(skip)]
    pub add_person_revision: u64,
    #[serde(skip)]
    pub management_revision: u64,
    #[serde(skip)]
    pub rename_ledger: Option<Uuid>,
    #[serde(skip)]
    pub rename_name: String,
    #[serde(skip)]
    pub rename_revision: u64,
    #[serde(skip)]
    pub rename_error: Option<String>,
    #[serde(skip)]
    pub remove_rejection: Option<RemoveRejection>,
    /// Open disputes (e2e fixture only — transient, never persisted; durable
    /// `expense.resolved` arrives with sync).
    #[serde(skip)]
    pub disputes: Vec<Dispute>,
    /// The dispute shown on Screen::Dispute (also transient).
    #[serde(skip)]
    pub reviewing_dispute: Option<Uuid>,
    /// Full-screen destination to restore after review Back/resolution.
    #[serde(skip)]
    pub dispute_return_screen: Option<Screen>,
    /// Dismissible general error banner, independent of save recovery.
    #[serde(skip)]
    pub error: Option<String>,
    /// Recovery copy is projected from typed save state, not generic errors.
    #[serde(skip)]
    pub(crate) recovery_error: Option<String>,
    /// Startup load failure — the whole screen shows Retry.
    #[serde(skip)]
    pub load_error: Option<String>,
    /// Sync bookkeeping (arrives from storage via the shell).
    #[serde(skip)]
    pub pending_sync: u32,
    #[serde(skip)]
    pub syncing: bool,
    #[serde(skip)]
    pub sync_error: Option<String>,
    #[serde(skip)]
    pub sync_retries: u32,
    #[serde(skip)]
    pub sync_attempt: u64,
    /// Last finished sync (remote_changed, pushed) — the `data.synced` event.
    #[serde(skip)]
    pub last_sync: Option<(bool, bool)>,
    /// Backend-setup form state (first run / change backend).
    #[serde(skip)]
    pub setup_backend: String,
    #[serde(skip)]
    pub setup_remote_url: String,
    /// PAT for https remotes, or SSH private-key path for ssh remotes.
    #[serde(skip)]
    pub setup_secret: String,
    #[serde(skip)]
    pub setup_passphrase: String,
    #[serde(skip)]
    pub setup_error: Option<String>,
    #[serde(skip)]
    pub setup_busy: bool,
    /// The frozen save candidate. Confirmed retries re-send the SAME change;
    /// unknown outcomes are looked up and stale candidates are reconciled,
    /// never replayed. Boxing breaks the Model → Session → operation cycle.
    #[serde(skip)]
    pub pending_retry: Option<Box<PersistOperation>>,
    /// Destination of an in-flight atomic ledger switch. The current ledger
    /// and its records do not change until the matching LedgerLoaded arrives.
    #[serde(skip)]
    pub pending_ledger: Option<Uuid>,
    /// Change ID with a Persist effect currently in flight. Failure results
    /// are accepted only for this ID; failed operations live in pending_retry.
    #[serde(skip)]
    pub active_save: Option<Uuid>,
    /// Editor navigation/cleanup deferred until save acknowledgement.
    #[serde(skip)]
    pub pending_nav: Option<DeferredNavigation>,
    /// Identity/group/membership publication deferred until matching ack.
    #[serde(skip)]
    pub(crate) pending_management: Option<ManagementContinuation>,
    /// Last correlated management completion, consumed by the shell by change ID.
    #[serde(skip)]
    pub(crate) management_outcome: Option<ManagementOutcomeVm>,
    /// Destination whose session-selection write is in flight or recovering.
    #[serde(skip)]
    pub(crate) selection_save: Option<SelectionSave>,
    #[serde(skip)]
    pub(crate) selection_save_error: Option<String>,
    /// Dispute removal deferred until save acknowledgement.
    #[serde(skip)]
    pub pending_resolve: Option<DeferredResolve>,
    /// Exact operation for the active attempt, including its candidate version.
    #[serde(skip)]
    pub(crate) active_operation: Option<Box<PersistOperation>>,
    /// Typed recovery projection; transient like the operation it describes.
    #[serde(skip)]
    pub save_state: SaveState,
    /// Monotonic dispatch IDs and the one response phase currently accepted.
    #[serde(skip)]
    pub(crate) next_attempt_id: u64,
    #[serde(skip)]
    pub(crate) active_attempt: Option<Attempt>,
    /// Highest authoritative storage version observed in this running session.
    #[serde(skip)]
    pub(crate) observed_storage_version: u64,
    #[serde(skip)]
    pub(crate) reconcile_action: Option<ReconcileAction>,
    /// Identifies the ledger whose records are actually loaded in memory.
    #[serde(skip)]
    pub(crate) records_loaded_for: Option<Uuid>,
    /// Record/attempt pairs whose update/delete targets must be checked again.
    #[serde(skip)]
    pub(crate) target_revalidations: BTreeSet<RecordAttempt>,
    /// Latest hydration attempt used when clearing one record's markers.
    #[serde(skip)]
    pub(crate) revalidation_attempt_id: u64,
    /// Set by the shell after merging the partial in-memory model with the
    /// full disk snapshot. Skipped in storage so the document format is
    /// unchanged; it lets lookup/retry hash the exact frozen snapshot.
    #[serde(skip)]
    #[doc(hidden)]
    pub storage_snapshot_complete: bool,
    /// Generation of the latest ledger-load request (ABA protection).
    #[serde(skip)]
    pub ledger_generation: u64,
    /// Retained destination for RetryLedgerLoad after a failed on-demand read.
    #[serde(skip)]
    pub failed_ledger: Option<Uuid>,
    /// A draft left by navigating away from the editor. Transient interim
    /// state: outer Some = show Resume draft; inner = editing expense (None =
    /// new expense). `draft_ledger` prevents resuming it in another ledger.
    #[serde(skip)]
    pub draft_open: Option<Option<Uuid>>,
    #[serde(skip)]
    pub draft_ledger: Option<Uuid>,
    /// Allows the explicit Flow 11 revise path to submit an ExpenseUpdated
    /// while the ordinary disputed-edit guard remains in force.
    #[serde(skip)]
    pub revising_dispute: Option<Uuid>,
    /// Revisions of the editable forms, used to reject stale acknowledgements.
    #[serde(skip)]
    pub draft_revision: u64,
    #[serde(skip)]
    pub settle_revision: u64,
    #[serde(skip)]
    pub(crate) new_ledger_revision: u64,
}

/// Events the shell can send to the core.
// Keep save failures by value. The large variant is infrequent and boxing it
// would needlessly change the public shell API.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    // Navigation / session
    Navigate(Screen),
    SelectEntity(Uuid),
    ResetUser,
    DismissError,
    // Startup load (failure → Retry)
    RetryLoad,
    ModelLoaded(Box<Model>),
    /// Authoritative hydration for one specific reconciliation attempt.
    Reconciled(Box<Model>, u64),
    LoadFailed(String),
    // Typed save outcomes + recovery with the SAME frozen change ID.
    SaveFailed {
        operation: PersistOperation,
        failure: SaveFailure,
        attempt_id: u64,
    },
    SaveSucceeded {
        change_id: Uuid,
        version: u64,
        attempt_id: u64,
    },
    SaveUnknown {
        operation: PersistOperation,
        attempt_id: u64,
    },
    CheckSaveOutcome {
        change_id: Uuid,
    },
    SaveOutcomeChecked {
        change_id: Uuid,
        outcome: SaveOutcome,
        storage_version: u64,
        attempt_id: u64,
    },
    SaveOutcomeCheckFailed {
        change_id: Uuid,
        attempt_id: u64,
    },
    ReconcileFailed {
        change_id: Uuid,
        attempt_id: u64,
    },
    RetrySave,
    CancelSave,
    // Sync: pull → reconcile → push, with one re-pull on PushRejected.
    Sync,
    SyncPulled {
        attempt_id: u64,
        remote_changed: bool,
        version: u64,
        pending: Vec<Uuid>,
        model: Option<Box<Model>>,
        error: Option<String>,
    },
    SyncPushed {
        attempt_id: u64,
        pushed: bool,
        rejected: bool,
        pending: Vec<Uuid>,
        error: Option<String>,
    },
    /// `data.synced` — a sync finished (possibly with unresolved conflicts).
    DataSynced {
        remote_changed: bool,
        pushed: bool,
    },
    // Backend setup (first run / change backend)
    EnterBackendSetup,
    SetSetupBackendKind(String),
    SetSetupRemoteUrl(String),
    SetSetupSecret(String),
    SetSetupPassphrase(String),
    SubmitBackendSetup,
    BackendOpened {
        ok: bool,
        error: Option<String>,
    },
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
    SetNewGroupName(String),
    ToggleNewLedgerParticipant {
        id: Uuid,
        checked: bool,
    },
    ToggleNewGroupMember {
        id: Uuid,
        checked: bool,
    },
    StageNewPerson {
        name: String,
    },
    EditStagedPerson {
        temp_id: Uuid,
        name: String,
    },
    ToggleStagedPerson {
        temp_id: Uuid,
        checked: bool,
    },
    /// Cancel the new-group inline name editor without changing staged chips.
    CancelInlineEditor,
    DiscardGroupDraft,
    ResumeGroupDraft,
    CreateLedger,
    CreateGroup,
    RenameLedger {
        ledger_id: Uuid,
        new_display_name: String,
    },
    AddLedgerParticipant {
        ledger_id: Uuid,
        entity_id: Uuid,
    },
    AddPersonToGroup {
        ledger_id: Uuid,
        name: String,
    },
    RemoveLedgerParticipant {
        ledger_id: Uuid,
        entity_id: Uuid,
    },
    // Expenses
    OpenExpenseForm(Option<Uuid>),
    ResumeDraft,
    UpdateDraft(ExpenseDraft),
    SetDraftDescription(String),
    SetDraftAmount(String),
    SetDraftCurrency(String),
    SetDraftDatetime(String),
    SetDraftPayer(Option<Uuid>),
    SetDraftSplitMode(SplitMode),
    ToggleDraftParticipant {
        id: Uuid,
        checked: bool,
    },
    SetCustomShare {
        entity_id: Uuid,
        input: String,
    },
    /// Explicitly remove a stale custom row after its member was removed.
    RemoveDraftCustomRow {
        entity_id: Uuid,
    },
    SubmitExpense,
    DeleteExpense(Uuid),
    // History (loaded from storage on demand)
    LoadHistory,
    HistoryLoaded {
        generation: u64,
        entries: Vec<EventEnvelope>,
    },
    // Per-ledger records (loaded from storage on demand)
    LedgerLoaded {
        ledger_id: Uuid,
        generation: u64,
        data: LedgerData,
    },
    LedgerLoadFailed {
        ledger_id: Uuid,
        generation: u64,
    },
    RetryLedgerLoad,
    // Settlement
    OpenSettle,
    SetSettleFrom(Option<Uuid>),
    SetSettleTo(Option<Uuid>),
    SetSettleAmount(String),
    RecordSettlement,
    /// Compute a proven-minimum (or heuristic fallback) settlement plan for
    /// the current ledger, across all currencies with nonzero balances.
    ProposeSettlementPlan,
    /// Persist every transfer in the proposed plan as Settlement records in
    /// one atomic batch.
    RecordSettlementPlan,
    /// Clear the proposed plan without recording anything.
    DismissSettlementPlan,
    // Disputes (transient e2e fixture; durable resolution comes with sync)
    InjectTestDispute,
    OpenDisputeReview(Uuid),
    ReviseDisputedVersion {
        expense_id: Uuid,
        version_id: Uuid,
    },
    PickDisputeVersion {
        expense_id: Uuid,
        version_id: Uuid,
    },
    ResolveKeepVersion {
        expense_id: Uuid,
        version_id: Uuid,
    },
    ResolveDeleteExpense {
        expense_id: Uuid,
    },
}

/// Operation asking the shell to persist state + new history entries together.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistOperation {
    pub change_id: Uuid,
    /// Fresh per dispatch; not part of the durable content hash.
    #[serde(default)]
    pub attempt_id: u64,
    #[serde(default)]
    pub staging: SaveStaging,
    pub expected_version: u64,
    pub model: Model,
    pub events: Vec<EventEnvelope>,
}

impl Operation for PersistOperation {
    /// The new storage version after a successful commit.
    type Output = u64;
}

/// Operation asking the shell to look up the exact frozen change in storage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LookupChangeOperation {
    pub change_id: Uuid,
    pub attempt_id: u64,
    pub operation: PersistOperation,
}

impl Operation for LookupChangeOperation {
    type Output = ();
}

/// Operation asking the shell to re-read authoritative storage during recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReloadModelOperation {
    pub change_id: Uuid,
    pub attempt_id: u64,
    /// Only a first-ever staged-write cancellation may hydrate an empty model.
    pub allow_empty: bool,
}

impl Operation for ReloadModelOperation {
    type Output = ();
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
    pub generation: u64,
}

impl Operation for ReadLedgerOperation {
    type Output = LedgerData;
}

/// Operation asking the shell to read history entries from storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadHistoryOperation {
    pub generation: u64,
}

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

/// Operation asking the shell to pull remote changes and re-read storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPullOperation {
    pub attempt_id: u64,
}

impl Operation for SyncPullOperation {
    type Output = ();
}

/// Operation asking the shell to push queued local changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPushOperation {
    pub attempt_id: u64,
}

impl Operation for SyncPushOperation {
    type Output = ();
}

/// Operation asking the shell to create/open the configured backend and write
/// the app-state file. `config` is the `{"backend", "backend_config"}` value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenBackendOperation {
    pub config: serde_json::Value,
}

impl Operation for OpenBackendOperation {
    type Output = ();
}

/// Side effects the core requests from the shell.
#[effect]
pub enum Effect {
    Render(RenderOperation),
    Persist(PersistOperation),
    LookupChange(LookupChangeOperation),
    ReloadModel(ReloadModelOperation),
    ReadHistory(ReadHistoryOperation),
    ReadLedger(ReadLedgerOperation),
    Notify(NotifyOperation),
    SyncPull(SyncPullOperation),
    SyncPush(SyncPushOperation),
    OpenBackend(OpenBackendOperation),
}

// ---------------------------------------------------------------------------
// The Crux app
// ---------------------------------------------------------------------------

/// The BorrowChecker core.
#[derive(Debug, Default)]
pub struct BorrowChecker;

pub(crate) const SAVE_ERROR: &str = "Couldn't save locally — the change wasn't saved. Try again.";
pub(crate) const CHECKING_SAVE_OUTCOME: &str = "Checking whether your change was saved…";
pub(crate) const SAVE_OUTCOME_CHECK_FAILED: &str = "Couldn't check whether your change was saved.";
pub(crate) const SAVED_DATA_CHANGED: &str =
    "Saved data changed. Review your changes and try again.";
pub(crate) const REFRESH_SAVE_ERROR: &str = "Couldn't refresh saved data. Try again.";
pub(crate) const SAVE_INTEGRITY_ERROR: &str =
    "Saved data doesn't match this change. Refresh saved data and try again.";
pub(crate) const EXPENSE_CHANGED: &str =
    "This expense changed since you opened it. Review the conflict, then try again.";
const LEDGER_SWITCH_BUSY: &str = "Wait for the group to finish loading before making changes.";
const VERSIONS_CHANGED: &str = "The versions changed while saving — review again.";
const DRAFT_GROUP_MISMATCH: &str =
    "This draft belongs to another group. Return to that group before saving.";

fn unresolved_save_id(model: &Model) -> Option<Uuid> {
    model.session.active_save.or_else(|| {
        model
            .session
            .pending_retry
            .as_ref()
            .map(|operation| operation.change_id)
    })
}

fn allocate_attempt_id(model: &mut Model) -> u64 {
    let mut attempt_id = model.session.next_attempt_id.wrapping_add(1);
    if attempt_id == 0 {
        attempt_id = 1;
    }
    model.session.next_attempt_id = attempt_id;
    attempt_id
}

fn start_attempt(model: &mut Model, phase: AttemptPhase) -> u64 {
    let attempt_id = allocate_attempt_id(model);
    model.session.active_attempt = Some(Attempt {
        id: attempt_id,
        phase,
    });
    attempt_id
}

fn clear_attempt(model: &mut Model) {
    model.session.active_attempt = None;
}

fn response_matches(model: &Model, phase: AttemptPhase, change_id: Uuid, attempt_id: u64) -> bool {
    let attempt_matches = model
        .session
        .active_attempt
        .is_some_and(|attempt| attempt.id == attempt_id && attempt.phase == phase);
    let phase_matches = matches!(
        (phase, model.session.save_state),
        (AttemptPhase::Persist, SaveState::Saving { .. })
            | (AttemptPhase::Lookup, SaveState::CheckingOutcome { .. })
            | (AttemptPhase::Reload, SaveState::Reconciling { .. })
    );
    attempt_matches && phase_matches && model.session.save_state.change_id() == Some(change_id)
}

fn observe_authoritative_version(model: &mut Model, version: u64) {
    model.session.observed_storage_version = model.session.observed_storage_version.max(version);
}

fn bump_draft_revision(model: &mut Model) {
    model.session.draft_revision = model.session.draft_revision.wrapping_add(1);
}

fn bump_settle_revision(model: &mut Model) {
    model.session.settle_revision = model.session.settle_revision.wrapping_add(1);
}

/// Clear any proposed settlement plans. Called when the underlying financial
/// state changes (ledger switch, expense edit, manual settlement) so a stale
/// plan cannot be recorded against outdated balances.
fn clear_settlement_plans(model: &mut Model) {
    model.session.settlement_plans.clear();
    model.session.settlement_plans_ledger = None;
    model.session.settlement_plan_errors.clear();
}

/// Check whether the proposed plans are still valid for the current state.
/// Returns an error message if stale, None if valid.
fn settlement_plans_stale_error(model: &Model, ledger_id: Uuid) -> Option<String> {
    if model.session.settlement_plans.is_empty() {
        return None;
    }
    // Plans must belong to the current ledger.
    if model.session.settlement_plans_ledger != Some(ledger_id) {
        return Some("Balances changed. Generate a new plan.".to_string());
    }
    // Recompute current balances and compare against the plan's input snapshot.
    let exact = accounting::exact_balances(ledger_id, &model.expenses, &model.settlements);
    for plan in &model.session.settlement_plans {
        let current = accounting::payable_balances(&exact, &plan.currency);
        // Build a comparable snapshot: nonzero balances sorted by UUID.
        // Any balance that cannot be represented as i64 means the financial
        // state has changed in a way the plan cannot account for — treat as
        // stale rather than silently dropping the row.
        let mut current_snapshot: Vec<(Uuid, BigInt)> = current
            .iter()
            .filter(|(_, cents)| *cents != BigInt::from(0))
            .map(|(id, cents)| (*id, cents.clone()))
            .collect();
        current_snapshot.sort_by_key(|a| a.0);
        // Convert plan's i64 snapshot to BigInt for comparison.
        let plan_snapshot: Vec<(Uuid, BigInt)> = plan
            .input_balances
            .iter()
            .map(|(id, cents)| (*id, BigInt::from(*cents)))
            .collect();
        if current_snapshot != plan_snapshot {
            return Some("Balances changed. Generate a new plan.".to_string());
        }
    }
    None
}

fn bump_new_ledger_revision(model: &mut Model) {
    model.session.new_ledger_revision = model.session.new_ledger_revision.wrapping_add(1);
}

fn bump_identity_revision(model: &mut Model) {
    model.session.identity_revision = model.session.identity_revision.wrapping_add(1);
}

fn bump_management_revision(model: &mut Model) {
    model.session.management_revision = model.session.management_revision.wrapping_add(1);
}

pub(crate) fn staged_people_for_name_check(
    model: &Model,
    include_add_person: bool,
) -> Vec<StagedPerson> {
    let mut staged = model.session.new_ledger.staged_people.clone();
    if include_add_person
        && model.session.add_person_ledger.is_some()
        && !model.session.add_person_name.trim().is_empty()
    {
        staged.push(StagedPerson {
            temp_id: Uuid::from_u128(u128::MAX),
            name: model.session.add_person_name.trim().to_string(),
            selected: true,
        });
    }
    staged
}

fn recompute_new_group_person_error(model: &mut Model) {
    let draft = model.session.new_ledger.clone();
    let staged = staged_people_for_name_check(model, true);
    model.session.new_ledger.person_error = draft
        .staged_people
        .iter()
        .filter(|person| person.selected)
        .find_map(|person| {
            validation::validate_staged_person_name(
                model,
                None,
                &staged,
                &person.name,
                Some(person.temp_id),
            )
            .err()
            .map(|error| error.copy())
        });
}

fn lock_new_group_self(model: &mut Model) {
    let self_id = model.session.selected_entity.filter(|id| {
        model
            .entities
            .iter()
            .any(|entity| entity.id == *id && !entity.removed)
    });
    if let Some(self_id) = self_id
        && !model.session.new_ledger.participants.contains(&self_id)
    {
        model.session.new_ledger.participants.insert(0, self_id);
    }
}

fn dedup_draft(draft: &mut ExpenseDraft) {
    let mut participants = BTreeSet::new();
    draft.split_among.retain(|id| participants.insert(*id));
    let mut shares = BTreeSet::new();
    draft.custom.retain(|share| shares.insert(share.entity_id));
}

fn nonblank_custom_ids(draft: &ExpenseDraft) -> BTreeSet<Uuid> {
    draft
        .custom
        .iter()
        .filter(|share| !share.input.trim().is_empty())
        .map(|share| share.entity_id)
        .collect()
}

/// PoC mode switching: Custom materializes 1/N only when the nonblank custom
/// set differs from the equal selection. Equal rebuilds its selection from
/// nonblank custom fields. Otherwise both representations keep their text.
fn materialize_custom_from_equal(draft: &mut ExpenseDraft) {
    let selected: BTreeSet<Uuid> = draft.split_among.iter().copied().collect();
    if selected == nonblank_custom_ids(draft) {
        return;
    }
    let count = selected.len();
    let mut seen = BTreeSet::new();
    for share in &mut draft.custom {
        seen.insert(share.entity_id);
        share.input = if selected.contains(&share.entity_id) {
            format!("1/{count}")
        } else {
            String::new()
        };
    }
    for id in selected.difference(&seen) {
        draft.custom.push(CustomShareDraft {
            entity_id: *id,
            input: format!("1/{count}"),
        });
    }
    dedup_draft(draft);
}

fn restore_equal_from_custom(draft: &mut ExpenseDraft) {
    draft.split_among = draft
        .custom
        .iter()
        .filter(|share| !share.input.trim().is_empty())
        .map(|share| share.entity_id)
        .collect();
    dedup_draft(draft);
}

fn read_history_command(model: &mut Model) -> Command<Effect, Event> {
    if save_unresolved(model) {
        return render::render();
    }
    model.session.history_generation = model.session.history_generation.wrapping_add(1);
    let generation = model.session.history_generation;
    Command::request_from_shell(ReadHistoryOperation { generation }).then_send(move |entries| {
        Event::HistoryLoaded {
            generation,
            entries,
        }
    })
}

fn persist_command(operation: PersistOperation) -> Command<Effect, Event> {
    Command::notify_shell(operation).into()
}

fn lookup_change_command(operation: PersistOperation, attempt_id: u64) -> Command<Effect, Event> {
    let change_id = operation.change_id;
    Command::notify_shell(LookupChangeOperation {
        change_id,
        attempt_id,
        operation,
    })
    .into()
}

fn reload_model_command(
    change_id: Uuid,
    attempt_id: u64,
    allow_empty: bool,
) -> Command<Effect, Event> {
    Command::notify_shell(ReloadModelOperation {
        change_id,
        attempt_id,
        allow_empty,
    })
    .into()
}

fn event_would_persist(event: &Event) -> bool {
    matches!(
        event,
        Event::SelectEntity(_)
            | Event::ResetUser
            | Event::AddEntity { .. }
            | Event::RenameEntity { .. }
            | Event::RemoveEntity { .. }
            | Event::SwitchLedger(_)
            | Event::RetryLedgerLoad
            | Event::LedgerLoaded { .. }
            | Event::CreateLedger
            | Event::CreateGroup
            | Event::RenameLedger { .. }
            | Event::AddLedgerParticipant { .. }
            | Event::AddPersonToGroup { .. }
            | Event::RemoveLedgerParticipant { .. }
            | Event::SubmitExpense
            | Event::DeleteExpense(_)
            | Event::RecordSettlement
            | Event::RecordSettlementPlan
            | Event::ResolveKeepVersion { .. }
            | Event::ResolveDeleteExpense { .. }
    )
}

fn save_unresolved(model: &Model) -> bool {
    model.session.active_save.is_some()
        || model.session.pending_retry.is_some()
        || model.session.save_state != SaveState::Idle
}

fn management_save_unresolved(model: &Model, kind: ManagementOperationKind) -> bool {
    save_unresolved(model)
        && model
            .session
            .pending_management
            .as_ref()
            .is_some_and(|pending| pending.kind == kind)
}

fn identity_save_unresolved(model: &Model) -> bool {
    save_unresolved(model)
        && model
            .session
            .pending_management
            .as_ref()
            .is_some_and(|pending| {
                matches!(
                    pending.kind,
                    ManagementOperationKind::SelectIdentity
                        | ManagementOperationKind::CreateIdentity
                )
            })
}

fn save_error(model: &mut Model) -> Command<Effect, Event> {
    if model.session.recovery_error.is_none() {
        model.session.recovery_error = Some(
            match model.session.save_state {
                SaveState::CheckingOutcome { .. } => CHECKING_SAVE_OUTCOME,
                SaveState::Reconciling { .. } => SAVED_DATA_CHANGED,
                SaveState::IntegrityError { .. } => SAVE_INTEGRITY_ERROR,
                SaveState::Idle | SaveState::Saving { .. } | SaveState::RetryRequired { .. } => {
                    SAVE_ERROR
                }
            }
            .to_string(),
        );
    }
    render::render()
}

fn mark_saving(model: &mut Model, operation: &mut PersistOperation) {
    let change_id = operation.change_id;
    operation.attempt_id = start_attempt(model, AttemptPhase::Persist);
    model.session.active_save = Some(change_id);
    model.session.active_operation = Some(Box::new(operation.clone()));
    model.session.save_state = SaveState::Saving { change_id };
    model.session.recovery_error = None;
    model.session.selection_save_error = None;
}

fn save_candidate(model: &Model, change_id: Uuid) -> Option<PersistOperation> {
    model
        .session
        .active_operation
        .as_ref()
        .filter(|operation| operation.change_id == change_id)
        .or_else(|| {
            model
                .session
                .pending_retry
                .as_ref()
                .filter(|operation| operation.change_id == change_id)
        })
        .map(|operation| (**operation).clone())
}

fn install_unknown_outcome(model: &mut Model, operation: PersistOperation) {
    let change_id = operation.change_id;
    clear_attempt(model);
    model.session.active_save = None;
    model.session.active_operation = None;
    model.session.pending_retry = Some(Box::new(operation));
    model.session.save_state = SaveState::CheckingOutcome { change_id };
    model.session.recovery_error = Some(CHECKING_SAVE_OUTCOME.to_string());
}

fn check_outcome_command(model: &mut Model, change_id: Uuid) -> Command<Effect, Event> {
    if model.session.save_state != (SaveState::CheckingOutcome { change_id })
        || model.session.active_attempt.is_some()
    {
        return render::render();
    }
    let Some(operation) = save_candidate(model, change_id) else {
        return render::render();
    };
    let attempt_id = start_attempt(model, AttemptPhase::Lookup);
    model.session.recovery_error = Some(CHECKING_SAVE_OUTCOME.to_string());
    render::render().then(lookup_change_command(operation, attempt_id))
}

fn begin_reconcile(
    model: &mut Model,
    operation: PersistOperation,
    action: ReconcileAction,
) -> Command<Effect, Event> {
    let change_id = operation.change_id;
    let allow_empty = action == ReconcileAction::Cancel
        && operation.staging == SaveStaging::Staged
        && operation.expected_version == 0
        && model.session.observed_storage_version == 0;
    clear_attempt(model);
    let attempt_id = start_attempt(model, AttemptPhase::Reload);
    model.session.active_save = None;
    model.session.active_operation = None;
    model.session.reconcile_action = Some(action);
    model.session.pending_retry = Some(Box::new(operation));
    model.session.save_state = SaveState::Reconciling { change_id };
    model.session.recovery_error = Some(
        match action {
            ReconcileAction::Integrity => SAVE_INTEGRITY_ERROR,
            ReconcileAction::Retire | ReconcileAction::Publish | ReconcileAction::Cancel => {
                SAVED_DATA_CHANGED
            }
        }
        .to_string(),
    );
    render::render().then(reload_model_command(change_id, attempt_id, allow_empty))
}

fn begin_integrity_error(model: &mut Model, operation: PersistOperation) -> Command<Effect, Event> {
    let change_id = operation.change_id;
    clear_attempt(model);
    model.session.active_save = None;
    model.session.active_operation = None;
    model.session.pending_retry = Some(Box::new(operation));
    model.session.reconcile_action = None;
    model.session.save_state = SaveState::IntegrityError { change_id };
    model.session.recovery_error = Some(SAVE_INTEGRITY_ERROR.to_string());
    render::render()
}

fn fail_reconcile(model: &mut Model) -> Command<Effect, Event> {
    clear_attempt(model);
    model.session.recovery_error = Some(REFRESH_SAVE_ERROR.to_string());
    render::render()
}

/// The single domain apply path: every persisted domain mutation funnels
/// through here, both for live events (via [`domain_change_with_id`]) and for
/// rebuilding from history (via [`Model::replay`]), so the two can never drift.
/// Only domain state is touched — session state is device-local and is applied
/// separately by the call site.
pub fn apply_domain_event(model: &mut Model, payload: &DomainEvent) {
    match payload {
        DomainEvent::EntityAdded { entity } => {
            if !model.entities.iter().any(|e| e.id == entity.id) {
                model.entities.push(entity.clone());
            }
        }
        DomainEvent::EntityRenamed {
            entity_id,
            new_display_name,
        } => {
            if let Some(e) = model.entities.iter_mut().find(|e| e.id == *entity_id) {
                e.display_name = new_display_name.clone();
            }
        }
        DomainEvent::EntityRemoved { entity_id } => {
            if let Some(e) = model.entities.iter_mut().find(|e| e.id == *entity_id) {
                // Tombstone: the record stays so history keeps the name.
                e.removed = true;
            }
        }
        DomainEvent::LedgerCreated { ledger } => {
            if !model.ledgers.iter().any(|l| l.id == ledger.id) {
                model.ledgers.push(ledger.clone());
            }
        }
        DomainEvent::LedgerRenamed {
            ledger_id,
            new_display_name,
        } => {
            if let Some(l) = model.ledgers.iter_mut().find(|l| l.id == *ledger_id) {
                l.display_name = new_display_name.clone();
            }
        }
        DomainEvent::LedgerParticipantAdded {
            ledger_id,
            entity_id,
        } => {
            if let Some(l) = model.ledgers.iter_mut().find(|l| l.id == *ledger_id)
                && !l.participants.contains(entity_id)
            {
                l.participants.push(*entity_id);
            }
        }
        DomainEvent::LedgerParticipantRemoved {
            ledger_id,
            entity_id,
        } => {
            if let Some(l) = model.ledgers.iter_mut().find(|l| l.id == *ledger_id) {
                l.participants.retain(|id| id != entity_id);
            }
        }
        DomainEvent::ExpenseCreated { expense } => {
            if let Some(existing) = model.expenses.iter_mut().find(|e| e.id == expense.id) {
                *existing = expense.clone();
            } else {
                model.expenses.push(expense.clone());
            }
        }
        DomainEvent::ExpenseUpdated { expense_id, expense } => {
            if let Some(index) = model.expenses.iter().position(|e| e.id == *expense_id) {
                model.expenses[index] = expense.clone();
            } else {
                // A deletion may have won the in-memory race; keep restores it.
                model.expenses.push(expense.clone());
            }
        }
        DomainEvent::ExpenseDeleted { expense_id } => {
            model.expenses.retain(|e| e.id != *expense_id);
        }
        DomainEvent::SettlementRecorded { settlement } => {
            model.settlements.push(settlement.clone());
        }
    }
}

/// Apply a batch of envelopes to a model, maintaining the `last_event` index.
/// Shared by [`Model::replay`] and the shell's storage reducer.
pub fn apply_envelopes(model: &mut Model, envelopes: &[EventEnvelope]) {
    for envelope in envelopes {
        apply_domain_event(model, &envelope.payload);
        if let Some(record_id) = envelope.payload.record_id() {
            model.last_event.insert(record_id, envelope.id);
        }
    }
}

/// Record a domain change: build the envelope, mutate, persist, then refresh
/// history so the Activity tab includes the committed change. `session`
/// applies device-local session mutations only; domain state goes through
/// [`apply_domain_event`].
fn domain_change(model: &mut Model, payload: DomainEvent) -> Command<Effect, Event> {
    domain_change_batch(model, vec![payload], None).0
}

/// Batch variant for call sites with no device-local session side effects.
fn domain_change_batch(
    model: &mut Model,
    payloads: Vec<DomainEvent>,
    deferred: Option<DeferredAction>,
) -> (Command<Effect, Event>, Uuid) {
    domain_change_with_id(model, payloads, |_| {}, deferred)
}

/// Variant used when navigation, management publication or dispute cleanup
/// must wait for the matching ack. A batch has one change ID and version bump.
fn domain_change_with_id(
    model: &mut Model,
    payloads: Vec<DomainEvent>,
    session: impl FnOnce(&mut Model),
    deferred: Option<DeferredAction>,
) -> (Command<Effect, Event>, Uuid) {
    // Allocate every envelope ID once. Each record links to its own prior
    // last event; later envelopes in the same batch see earlier updates.
    let mut next_last_event = model.last_event.clone();
    let envelopes: Vec<EventEnvelope> = payloads
        .into_iter()
        .map(|payload| {
            let record_id = payload.record_id();
            let previous: Vec<Uuid> = record_id
                .and_then(|rid| next_last_event.get(&rid).copied())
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
            if let Some(record_id) = record_id {
                next_last_event.insert(record_id, envelope.id);
            }
            envelope
        })
        .collect();
    let change_id = match &deferred {
        Some(DeferredAction::Management(continuation)) => continuation.change_id,
        _ => Uuid::new_v4(),
    };
    let expected_version = model.version;
    let staging = if matches!(&deferred, Some(DeferredAction::Management(_))) {
        SaveStaging::Staged
    } else {
        SaveStaging::LegacyOptimistic
    };
    let mut operation = PersistOperation {
        change_id,
        attempt_id: 0,
        staging,
        expected_version,
        model: model.clone(),
        events: envelopes,
    };
    if staging == SaveStaging::Staged {
        // Management intent mutates only the frozen candidate. Committed live
        // state and its version change solely on a matching acknowledgment.
        // Domain state goes through the single apply path; the call site's
        // `session` closure adds device-local session mutations only.
        for envelope in &operation.events {
            apply_domain_event(&mut operation.model, &envelope.payload);
        }
        session(&mut operation.model);
        operation.model.last_event = next_last_event;
        operation.model.version = expected_version + 1;
    } else {
        for envelope in &operation.events {
            apply_domain_event(model, &envelope.payload);
        }
        session(model);
        model.last_event = next_last_event;
        model.version += 1;
        operation.model = model.clone();
    }
    if let Some(deferred) = deferred {
        match deferred {
            DeferredAction::Editor => {
                // The live model keeps the editor until the ack, but the
                // storage snapshot already contains the acknowledged state so
                // a restart cannot resurrect a successfully saved draft.
                let return_screen = if model.session.revising_dispute.is_some() {
                    dispute_return_screen(model)
                } else {
                    Screen::GroupDetail
                };
                operation.model.session.screen = return_screen;
                operation.model.session.dispute_return_screen = None;
                operation.model.session.editing_expense = None;
                operation.model.session.reviewing_dispute = None;
                operation.model.session.draft = ExpenseDraft::default();
                operation.model.session.draft_open = None;
                operation.model.session.draft_ledger = None;
                operation.model.session.revising_dispute = None;
                model.session.pending_nav = Some(DeferredNavigation {
                    change_id,
                    screen: return_screen,
                    clear_editor: true,
                    clear_settle: false,
                    clear_new_ledger: false,
                    draft_revision: model.session.draft_revision,
                    settle_revision: model.session.settle_revision,
                    new_ledger_revision: model.session.new_ledger_revision,
                });
            }
            DeferredAction::Settlement => {
                operation.model.session.screen = Screen::GroupDetail;
                operation.model.session.settle = SettleDraft::default();
                model.session.pending_nav = Some(DeferredNavigation {
                    change_id,
                    screen: Screen::GroupDetail,
                    clear_editor: false,
                    clear_settle: true,
                    clear_new_ledger: false,
                    draft_revision: model.session.draft_revision,
                    settle_revision: model.session.settle_revision,
                    new_ledger_revision: model.session.new_ledger_revision,
                });
            }
            DeferredAction::Management(continuation) => {
                model.session.management_outcome = None;
                if continuation.kind == ManagementOperationKind::CreateGroup {
                    // The live creation draft remains editable until ack; only
                    // the persisted candidate starts with a clean draft.
                    operation.model.session.screen = Screen::GroupDetail;
                    operation.model.session.new_ledger = NewLedgerDraft::default();
                    model.session.pending_nav = Some(DeferredNavigation {
                        change_id,
                        screen: Screen::GroupDetail,
                        clear_editor: false,
                        clear_settle: false,
                        clear_new_ledger: true,
                        draft_revision: model.session.draft_revision,
                        settle_revision: model.session.settle_revision,
                        new_ledger_revision: model.session.new_ledger_revision,
                    });
                }
                model.session.pending_management = Some(continuation);
            }
            DeferredAction::Resolve {
                dispute,
                picked_version_id,
                kind,
            } => {
                let reviewed_version_ids = dispute
                    .choices
                    .iter()
                    .map(|choice| choice.version_id)
                    .collect();
                operation
                    .model
                    .session
                    .disputes
                    .retain(|open| open.expense_id != dispute.expense_id);
                // Persist the same navigation the live ack will compute:
                // review while any dispute remains, then restore the origin.
                let next_review = next_review_for_ledger(&operation.model, dispute.ledger_id);
                operation.model.session.reviewing_dispute = next_review;
                let return_screen = dispute_return_screen(&operation.model);
                operation.model.session.screen = if next_review.is_some() {
                    Screen::Dispute
                } else {
                    return_screen
                };
                if next_review.is_none() {
                    operation.model.session.dispute_return_screen = None;
                }
                model.session.pending_resolve = Some(DeferredResolve {
                    change_id,
                    dispute,
                    reviewed_version_ids,
                    picked_version_id,
                    kind,
                });
            }
        }
    }
    mark_saving(model, &mut operation);
    let command = render::render().then(persist_command(operation));
    (command, change_id)
}

/// Build one atomic group-creation candidate from the transient draft. New
/// people and the group share a change ID/version; only selected staged chips
/// receive permanent IDs, in stable draft order.
fn create_group(model: &mut Model) -> Command<Effect, Event> {
    lock_new_group_self(model);
    let draft = model.session.new_ledger.clone();
    let name = draft.name.trim().to_string();
    if draft.person_error.is_some() {
        model.session.new_ledger.show_errors = true;
        return render::render();
    }
    if name.is_empty() {
        model.session.new_ledger.show_errors = true;
        return render::render();
    }
    let Some(self_id) = model.session.selected_entity.filter(|id| {
        model
            .entities
            .iter()
            .any(|entity| entity.id == *id && !entity.removed)
    }) else {
        model.session.new_ledger.show_errors = true;
        return render::render();
    };
    if !draft.participants.contains(&self_id) {
        model.session.new_ledger.show_errors = true;
        return render::render();
    }
    if let Some(id) = draft.participants.iter().find(|id| {
        !model
            .entities
            .iter()
            .any(|entity| entity.id == **id && !entity.removed)
    }) {
        let name = model
            .entities
            .iter()
            .find(|entity| entity.id == *id)
            .map(|entity| entity.display_name.as_str())
            .unwrap_or("Unknown member");
        model.session.error = Some(format!(
            "{name} is no longer available. Choose another person."
        ));
        return render::render();
    }
    if validation::validate_participants(model, &draft.participants).is_err() {
        model.session.new_ledger.show_errors = true;
        return render::render();
    }
    let selected_staged: Vec<StagedPerson> = draft
        .staged_people
        .iter()
        .filter(|person| person.selected)
        .cloned()
        .collect();
    let name_check_staged = staged_people_for_name_check(model, true);
    for person in &selected_staged {
        if let Err(error) = validation::validate_staged_person_name(
            model,
            None,
            &name_check_staged,
            &person.name,
            Some(person.temp_id),
        ) {
            model.session.new_ledger.person_error = Some(error.copy());
            model.session.new_ledger.show_errors = true;
            return render::render();
        }
    }
    if draft.participants.is_empty() && selected_staged.is_empty() {
        model.session.new_ledger.show_errors = true;
        return render::render();
    }

    let new_entities: Vec<Entity> = selected_staged
        .iter()
        .map(|person| Entity {
            id: Uuid::new_v4(),
            display_name: person.name.trim().to_string(),
            removed: false,
        })
        .collect();
    let mut participants = draft.participants.clone();
    participants.extend(new_entities.iter().map(|entity| entity.id));
    let ledger = Ledger {
        id: Uuid::new_v4(),
        display_name: name,
        participants,
    };
    let ledger_id = ledger.id;
    let created_entity_ids: Vec<Uuid> = new_entities.iter().map(|entity| entity.id).collect();
    let mut payloads: Vec<DomainEvent> = new_entities
        .iter()
        .cloned()
        .map(|entity| DomainEvent::EntityAdded { entity })
        .collect();
    payloads.push(DomainEvent::LedgerCreated {
        ledger: ledger.clone(),
    });
    let continuation = ManagementContinuation {
        change_id: Uuid::new_v4(),
        kind: ManagementOperationKind::CreateGroup,
        target_id: ledger_id,
        entity_id: None,
        created_entity_ids,
        name: ledger.display_name.clone(),
        draft_revision: model.session.new_ledger_revision,
    };
    domain_change_with_id(
        model,
        payloads,
        move |candidate| {
            candidate.session.current_ledger = Some(ledger_id);
            candidate.session.records_loaded_for = Some(ledger_id);
            candidate.session.screen = Screen::GroupDetail;
            // The destination starts empty in memory. The shell's disk merge
            // retains every other group's records in the serialized snapshot.
            candidate.expenses.clear();
            candidate.settlements.clear();
        },
        Some(DeferredAction::Management(continuation)),
    )
    .0
}

/// Persist a session-only change (no history entries).
fn persist_only(model: &mut Model) -> Command<Effect, Event> {
    let change_id = Uuid::new_v4();
    let expected_version = model.version;
    model.version += 1;
    let mut operation = PersistOperation {
        change_id,
        attempt_id: 0,
        staging: SaveStaging::LegacyOptimistic,
        expected_version,
        model: model.clone(),
        events: Vec::new(),
    };
    mark_saving(model, &mut operation);
    render::render().then(persist_command(operation))
}

/// Persist only the session selection after a verified destination read.
fn persist_selection(model: &mut Model, ledger_id: Uuid) -> Command<Effect, Event> {
    let command = persist_only(model);
    let change_id = model
        .session
        .active_save
        .expect("persist_only installs an active change ID");
    model.session.selection_save = Some(SelectionSave {
        change_id,
        ledger_id,
    });
    model.session.selection_save_error = None;
    command
}

fn publish_staged_candidate(model: &mut Model, operation: &PersistOperation) {
    let ledger_changed = model.session.current_ledger != operation.model.session.current_ledger;
    model.entities = operation.model.entities.clone();
    model.ledgers = operation.model.ledgers.clone();
    model.expenses = operation.model.expenses.clone();
    model.settlements = operation.model.settlements.clone();
    model.last_event = operation.model.last_event.clone();
    model.session.selected_entity = operation.model.session.selected_entity;
    model.session.current_ledger = operation.model.session.current_ledger;
    model.restrict_to_current_ledger();
    if ledger_changed {
        clear_settlement_plans(model);
    }
}

/// Consume a matching acknowledgment once and run its deferred publication.
/// `Err(())` denotes a stale/duplicate callback; `Ok` carries optional copy to
/// announce once. Reconciliation passes `publish_staged = false` because its
/// authoritative model already contains the verified commit and newer writes.
fn acknowledge_save(
    model: &mut Model,
    change_id: Uuid,
    version: u64,
    publish_staged: bool,
) -> Result<Option<String>, ()> {
    if unresolved_save_id(model) != Some(change_id) {
        return Err(());
    }
    let staged_candidate = save_candidate(model, change_id)
        .filter(|operation| operation.staging == SaveStaging::Staged);
    let nav_matches = model
        .session
        .pending_nav
        .as_ref()
        .is_some_and(|pending| pending.change_id == change_id);
    let resolve_matches = model
        .session
        .pending_resolve
        .as_ref()
        .is_some_and(|pending| pending.change_id == change_id);
    let management_matches = model
        .session
        .pending_management
        .as_ref()
        .is_some_and(|pending| pending.change_id == change_id);
    clear_selection_save(model, change_id);
    model.version = version;
    observe_authoritative_version(model, version);
    if publish_staged && let Some(operation) = staged_candidate {
        publish_staged_candidate(model, &operation);
    }
    clear_attempt(model);
    model.session.active_save = None;
    model.session.active_operation = None;
    model.session.pending_retry = None;
    model.session.reconcile_action = None;
    model.session.save_state = SaveState::Idle;
    model.session.recovery_error = None;
    if nav_matches {
        let pending = model.session.pending_nav.take().expect("matched above");
        // Settlement plans are cleared on any matching ack, independent of
        // draft revision checks. The plans were already invalidated by any
        // intermediate mutation; if they still exist, they are the ones just
        // recorded and must be cleared. Manual draft cleanup remains gated by
        // revision checks to avoid destroying newer user input.
        if pending.clear_settle {
            clear_settlement_plans(model);
        }
        let editor_changed =
            pending.clear_editor && pending.draft_revision != model.session.draft_revision;
        let settle_changed =
            pending.clear_settle && pending.settle_revision != model.session.settle_revision;
        let new_ledger_changed = pending.clear_new_ledger
            && pending.new_ledger_revision != model.session.new_ledger_revision;
        if editor_changed {
            model.session.screen = Screen::Editor;
        } else if settle_changed {
            model.session.screen = Screen::Settle;
        } else if new_ledger_changed {
            // A newer creation revision keeps both its screen and its draft;
            // the acknowledged operation must not navigate or clean it up.
        } else {
            model.session.screen = pending.screen;
            if pending.clear_editor {
                model.session.editing_expense = None;
                model.session.reviewing_dispute = None;
                model.session.draft = ExpenseDraft::default();
                model.session.draft_open = None;
                model.session.draft_ledger = None;
                model.session.revising_dispute = None;
                model.session.dispute_return_screen = None;
                bump_draft_revision(model);
            }
            if pending.clear_settle {
                model.session.settle = SettleDraft::default();
                bump_settle_revision(model);
            }
            if pending.clear_new_ledger && !new_ledger_changed {
                model.session.new_ledger = NewLedgerDraft::default();
                model.session.new_ledger_revision =
                    model.session.new_ledger_revision.wrapping_add(1);
            }
        }
    }
    let mut announcement = None;
    if management_matches {
        let pending = model
            .session
            .pending_management
            .take()
            .expect("matched above");
        let group_name = model
            .ledgers
            .iter()
            .find(|ledger| ledger.id == pending.target_id)
            .map(|ledger| ledger.display_name.clone())
            .unwrap_or_else(|| pending.name.clone());
        let person_name = pending
            .entity_id
            .and_then(|id| {
                model
                    .entities
                    .iter()
                    .find(|entity| entity.id == id)
                    .map(|entity| entity.display_name.clone())
            })
            .unwrap_or_else(|| pending.name.clone());
        match pending.kind {
            ManagementOperationKind::SelectIdentity | ManagementOperationKind::CreateIdentity => {
                if pending.draft_revision == model.session.identity_revision {
                    model.session.screen = Screen::GroupDetail;
                    model.session.identity_name.clear();
                    model.session.identity_selection = None;
                }
            }
            ManagementOperationKind::CreateGroup => {
                announcement = Some(format!("{} was created.", group_name));
            }
            ManagementOperationKind::RenameGroup => {
                model.session.rename_error = None;
                if pending.draft_revision == model.session.rename_revision
                    && model.session.rename_ledger == Some(pending.target_id)
                {
                    model.session.rename_name.clear();
                    model.session.rename_ledger = None;
                }
                announcement = Some(format!("Group renamed to {}.", group_name));
            }
            ManagementOperationKind::AddMember | ManagementOperationKind::AddPersonToGroup => {
                if pending.kind == ManagementOperationKind::AddPersonToGroup
                    && pending.draft_revision == model.session.add_person_revision
                    && model.session.add_person_ledger == Some(pending.target_id)
                {
                    model.session.add_person_name.clear();
                    model.session.add_person_ledger = None;
                }
                announcement = Some(format!("{} was added to {}.", person_name, group_name));
            }
            ManagementOperationKind::RemoveMember => {
                model.session.remove_rejection = None;
                announcement = Some(format!("{} was removed from {}.", person_name, group_name));
            }
        }
        record_management_outcome(model, &pending, ManagementOutcome::Published);
    }
    if resolve_matches {
        let pending = model.session.pending_resolve.take().expect("matched above");
        let unchanged = model
            .session
            .disputes
            .iter()
            .find(|dispute| {
                dispute.expense_id == pending.dispute.expense_id
                    && dispute.ledger_id == pending.dispute.ledger_id
            })
            .is_some_and(|current| {
                let current_ids: BTreeSet<Uuid> = current
                    .choices
                    .iter()
                    .map(|choice| choice.version_id)
                    .collect();
                if current_ids != pending.reviewed_version_ids {
                    return false;
                }
                match pending.kind {
                    ResolveKind::Keep => {
                        current.picked == pending.picked_version_id
                            && pending.picked_version_id.is_some()
                    }
                    ResolveKind::Delete => true,
                }
            });
        if unchanged {
            model
                .session
                .disputes
                .retain(|dispute| dispute.expense_id != pending.dispute.expense_id);
            let next_review = next_review_for_ledger(model, pending.dispute.ledger_id);
            model.session.reviewing_dispute = next_review;
            let return_screen = dispute_return_screen(model);
            model.session.screen = if next_review.is_some() {
                Screen::Dispute
            } else {
                return_screen
            };
            if next_review.is_none() {
                model.session.dispute_return_screen = None;
            }
        } else {
            if let Some(current) = model.session.disputes.iter_mut().find(|dispute| {
                dispute.expense_id == pending.dispute.expense_id
                    && dispute.ledger_id == pending.dispute.ledger_id
            }) {
                current.picked = None;
            }
            model.session.reviewing_dispute = Some(pending.dispute.expense_id);
            model.session.screen = Screen::Dispute;
            model.session.error = Some(VERSIONS_CHANGED.to_string());
        }
    }
    Ok(announcement)
}

fn acknowledgment_command(model: &mut Model, message: Option<String>) -> Command<Effect, Event> {
    let command = render::render();
    let command = match message {
        Some(message) => command.then(Command::notify_shell(NotifyOperation { message }).into()),
        None => command,
    };
    command.then(read_history_command(model))
}

fn notify(message: String) -> Command<Effect, Event> {
    render::render().then(Command::notify_shell(NotifyOperation { message }).into())
}

fn editable_participants(model: &Model, ledger_id: Uuid) -> Vec<Uuid> {
    model
        .ledgers
        .iter()
        .find(|ledger| ledger.id == ledger_id)
        .map(|ledger| {
            ledger
                .participants
                .iter()
                .copied()
                .filter(|id| {
                    model
                        .entities
                        .iter()
                        .any(|entity| entity.id == *id && !entity.removed)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn revalidation_record_ids(model: &Model, operation: Option<&PersistOperation>) -> BTreeSet<Uuid> {
    let mut ids: BTreeSet<Uuid> = model.expenses.iter().map(|expense| expense.id).collect();
    ids.extend(model.settlements.iter().map(|settlement| settlement.id));
    ids.extend(
        model
            .session
            .disputes
            .iter()
            .map(|dispute| dispute.expense_id),
    );
    ids.extend(model.session.editing_expense);
    ids.extend(model.session.revising_dispute);
    ids.extend(model.session.reviewing_dispute);
    ids.extend(model.session.draft_open.flatten());
    ids.extend(
        model
            .session
            .pending_resolve
            .as_ref()
            .map(|pending| pending.dispute.expense_id),
    );
    if let Some(operation) = operation {
        ids.extend(
            operation
                .events
                .iter()
                .filter_map(|envelope| envelope.payload.record_id()),
        );
    }
    ids
}

fn mark_target_revalidation(model: &mut Model, record_ids: BTreeSet<Uuid>, attempt_id: u64) {
    for record_id in record_ids {
        model.session.target_revalidations.insert(RecordAttempt {
            record_id,
            attempt_id,
        });
    }
    model.session.revalidation_attempt_id = model.session.revalidation_attempt_id.max(attempt_id);
}

fn target_revalidation_required(model: &Model, record_id: Uuid) -> bool {
    model
        .session
        .target_revalidations
        .iter()
        .any(|marker| marker.record_id == record_id)
}

fn clear_target_revalidation(model: &mut Model, record_id: Uuid, attempt_id: u64) {
    model
        .session
        .target_revalidations
        .retain(|marker| marker.record_id != record_id || marker.attempt_id > attempt_id);
}

fn clear_current_target_revalidation(model: &mut Model, record_id: Uuid) {
    let attempt_id = model.session.revalidation_attempt_id;
    clear_target_revalidation(model, record_id, attempt_id);
}

fn expense_target_available(model: &Model, ledger_id: Uuid, expense_id: Uuid) -> bool {
    model.session.records_loaded_for == Some(ledger_id)
        && model.ledgers.iter().any(|ledger| ledger.id == ledger_id)
        && model
            .expenses
            .iter()
            .any(|expense| expense.id == expense_id && expense.ledger_id == ledger_id)
}

fn reject_expense_target(model: &mut Model, expense_id: Uuid) -> Command<Effect, Event> {
    if target_revalidation_required(model, expense_id)
        || model.session.editing_expense == Some(expense_id)
        || model.session.screen == Screen::Dispute
    {
        model.session.recovery_error = Some(EXPENSE_CHANGED.to_string());
        if model.session.editing_expense == Some(expense_id) {
            model.session.screen = Screen::Editor;
        }
        render::render()
    } else {
        notify("Unknown expense".to_string())
    }
}

fn next_review_for_ledger(model: &Model, ledger_id: Uuid) -> Option<Uuid> {
    model
        .session
        .disputes
        .iter()
        .find(|dispute| dispute.ledger_id == ledger_id)
        .map(|dispute| dispute.expense_id)
}

fn current_dispute(model: &Model, expense_id: Uuid) -> Option<Dispute> {
    let ledger_id = model.session.current_ledger?;
    model
        .session
        .disputes
        .iter()
        .find(|dispute| dispute.expense_id == expense_id && dispute.ledger_id == ledger_id)
        .cloned()
}

fn ledger_has_dispute(model: &Model) -> bool {
    model.session.current_ledger.is_some_and(|ledger_id| {
        model
            .session
            .disputes
            .iter()
            .any(|dispute| dispute.ledger_id == ledger_id)
    })
}

fn open_draft_membership_error(model: &Model) -> Option<String> {
    let ledger_id = model.session.draft_ledger?;
    validation::draft_membership_error(model, ledger_id, &model.session.draft)
}

fn refresh_open_draft_error(model: &mut Model) {
    let error = open_draft_membership_error(model);
    model.session.draft.error = error;
}

fn mark_draft_open(model: &mut Model) {
    if model.session.screen == Screen::Editor {
        model.session.draft_open = Some(model.session.editing_expense);
        model.session.draft_ledger = model.session.current_ledger;
    }
}

fn dispute_return_screen(model: &Model) -> Screen {
    model
        .session
        .dispute_return_screen
        .unwrap_or(Screen::GroupDetail)
}

fn show_dispute(model: &mut Model, expense_id: Uuid) -> Command<Effect, Event> {
    mark_draft_open(model);
    if model.session.screen != Screen::Dispute {
        model.session.dispute_return_screen =
            Some(if model.session.screen == Screen::GroupSettings {
                Screen::GroupSettings
            } else {
                Screen::GroupDetail
            });
    }
    model.session.reviewing_dispute = Some(expense_id);
    model.session.screen = Screen::Dispute;
    render::render()
}

/// Start an on-demand read without changing the current ledger or its records.
/// The retained last-good view stays visible until the matching response.
fn read_ledger_command(model: &mut Model, ledger_id: Uuid) -> Command<Effect, Event> {
    model.session.ledger_generation = model.session.ledger_generation.wrapping_add(1);
    let generation = model.session.ledger_generation;
    model.session.pending_ledger = Some(ledger_id);
    model.session.failed_ledger = None;
    Command::request_from_shell(ReadLedgerOperation {
        ledger_id,
        generation,
    })
    .then_send(move |data| Event::LedgerLoaded {
        ledger_id,
        generation,
        data,
    })
}

/// Replace domain state from authoritative storage while retaining editable
/// intent and transient review context during an active reconciliation.
fn reconcile_loaded_model(model: &mut Model, loaded: Model, attempt_id: u64) -> Option<String> {
    let SaveState::Reconciling { change_id } = model.session.save_state else {
        return None;
    };
    let (Some(operation), Some(action)) = (
        model.session.pending_retry.clone(),
        model.session.reconcile_action,
    ) else {
        // An invalid recovery response must not strand or clear the candidate.
        return None;
    };
    if operation.change_id != change_id {
        return None;
    }
    let record_ids = revalidation_record_ids(model, Some(&operation));
    mark_target_revalidation(model, record_ids, attempt_id);
    let preserve_first_ever_intent = action == ReconcileAction::Cancel
        && operation.staging == SaveStaging::Staged
        && operation.expected_version == 0
        && model.session.observed_storage_version == 0
        && loaded.version == 0;

    let previous_entities = model.entities.clone();
    let previous = model.session.clone();
    let publish_group = if action == ReconcileAction::Publish {
        previous
            .pending_management
            .as_ref()
            .filter(|pending| {
                pending.change_id == change_id
                    && pending.kind == ManagementOperationKind::CreateGroup
            })
            .map(|pending| pending.target_id)
    } else {
        None
    };
    *model = loaded;
    let loaded_version = model.version;
    model.session.next_attempt_id = previous.next_attempt_id;
    model.session.observed_storage_version = previous.observed_storage_version.max(loaded_version);
    model.session.target_revalidations = previous.target_revalidations.clone();
    model.session.revalidation_attempt_id = previous.revalidation_attempt_id;
    model.session.history = previous.history.clone();
    model.session.history_generation = previous.history_generation;

    // Selection and navigation are editable intent. Keep them when the target
    // still exists; otherwise retain the authoritative fallback.
    if previous.selected_entity.is_none()
        || previous.selected_entity.is_some_and(|id| {
            model
                .entities
                .iter()
                .any(|entity| entity.id == id && !entity.removed)
        })
    {
        model.session.selected_entity = previous.selected_entity;
    }
    if let Some(target) =
        publish_group.filter(|id| model.ledgers.iter().any(|ledger| ledger.id == *id))
    {
        // Publication selects the destination before the one and only record
        // restriction, so newer records for that destination are retained.
        model.session.current_ledger = Some(target);
    } else if previous.current_ledger.is_none()
        || previous
            .current_ledger
            .is_some_and(|id| model.ledgers.iter().any(|ledger| ledger.id == id))
    {
        model.session.current_ledger = previous.current_ledger;
    }
    if preserve_first_ever_intent {
        // Empty storage is valid only for this cancellation path. Keep the
        // staged people so their IDs and selector intent remain projectable.
        model.entities = previous_entities;
        model.session.selected_entity = previous.selected_entity;
    }
    model.restrict_to_current_ledger();
    model.session.screen = previous.screen;
    model.session.editing_expense = previous.editing_expense;
    model.session.draft = previous.draft;
    model.session.settle = previous.settle;
    model.session.new_ledger = previous.new_ledger;
    model.session.identity_name = previous.identity_name;
    model.session.identity_selection = previous.identity_selection;
    model.session.identity_revision = previous.identity_revision;
    model.session.add_person_name = previous.add_person_name;
    model.session.add_person_ledger = previous.add_person_ledger;
    model.session.add_person_revision = previous.add_person_revision;
    model.session.management_revision = previous.management_revision;
    model.session.rename_ledger = previous.rename_ledger;
    model.session.rename_name = previous.rename_name;
    model.session.rename_revision = previous.rename_revision;
    model.session.rename_error = previous.rename_error;
    model.session.remove_rejection = previous.remove_rejection;
    model.session.disputes = previous.disputes;
    model.session.reviewing_dispute = previous.reviewing_dispute;
    model.session.dispute_return_screen = previous.dispute_return_screen;
    model.session.draft_open = previous.draft_open;
    model.session.draft_ledger = previous.draft_ledger;
    model.session.revising_dispute = previous.revising_dispute;
    model.session.draft_revision = previous.draft_revision;
    model.session.settle_revision = previous.settle_revision;
    model.session.new_ledger_revision = previous.new_ledger_revision;
    model.session.pending_nav = previous.pending_nav;
    model.session.pending_management = previous.pending_management;
    model.session.management_outcome = previous.management_outcome;
    model.session.selection_save = previous.selection_save;
    model.session.selection_save_error = previous.selection_save_error;
    model.session.pending_resolve = previous.pending_resolve;
    model.session.pending_ledger = previous.pending_ledger;
    model.session.failed_ledger = previous.failed_ledger;
    model.session.ledger_generation = previous.ledger_generation;
    model.session.load_error = None;
    model.session.storage_snapshot_complete = false;

    clear_attempt(model);
    model.session.active_save = None;
    model.session.active_operation = None;
    model.session.pending_retry = Some(operation);
    model.session.save_state = SaveState::Reconciling { change_id };
    model.session.reconcile_action = Some(action);

    match action {
        ReconcileAction::Publish => {
            // Selection is operation-specific publication, not editable intent
            // to roll back to the pre-save group after authoritative hydration.
            if let Some(pending) = model.session.pending_management.as_ref()
                && pending.change_id == change_id
            {
                match pending.kind {
                    ManagementOperationKind::SelectIdentity
                    | ManagementOperationKind::CreateIdentity
                        if model
                            .entities
                            .iter()
                            .any(|entity| entity.id == pending.target_id && !entity.removed) =>
                    {
                        model.session.selected_entity = Some(pending.target_id);
                    }
                    _ => {}
                }
            }
            let version = model.version;
            acknowledge_save(model, change_id, version, false)
                .ok()
                .flatten()
        }
        ReconcileAction::Retire | ReconcileAction::Cancel | ReconcileAction::Integrity => {
            model.session.pending_nav = model
                .session
                .pending_nav
                .take()
                .filter(|pending| pending.change_id != change_id);
            let retired_management = model
                .session
                .pending_management
                .as_ref()
                .filter(|pending| pending.change_id == change_id)
                .cloned();
            model.session.pending_management = model
                .session
                .pending_management
                .take()
                .filter(|pending| pending.change_id != change_id);
            if let Some(pending) = retired_management {
                record_management_outcome(
                    model,
                    &pending,
                    if action == ReconcileAction::Cancel {
                        ManagementOutcome::Cancelled
                    } else {
                        ManagementOutcome::Retired
                    },
                );
            }
            clear_selection_save(model, change_id);
            model.session.pending_resolve = model
                .session
                .pending_resolve
                .take()
                .filter(|pending| pending.change_id != change_id);
            model.session.pending_retry = None;
            model.session.reconcile_action = None;
            model.session.save_state = SaveState::Idle;
            model.session.recovery_error = match action {
                ReconcileAction::Retire => Some(SAVED_DATA_CHANGED.to_string()),
                ReconcileAction::Cancel => None,
                ReconcileAction::Integrity => Some(SAVE_INTEGRITY_ERROR.to_string()),
                ReconcileAction::Publish => unreachable!("handled above"),
            };
            None
        }
    }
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
        // A switch is atomic: only its matching LedgerLoaded/LedgerLoadFailed
        // may finish it. Other commits would merge partial records using the
        // wrong current ledger. A newer SwitchLedger may replace the pending
        // destination; stale load responses are ignored by ID and generation.
        if model.session.pending_ledger.is_some()
            && event_would_persist(&event)
            && !matches!(&event, Event::SwitchLedger(_) | Event::LedgerLoaded { .. })
        {
            model.session.error = Some(LEDGER_SWITCH_BUSY.to_string());
            return render::render();
        }
        // Serialize saves until the in-flight/failed operation is acknowledged.
        // Draft edits and navigation remain available, but no second command
        // can mutate domain state or strand the first operation's version.
        if save_unresolved(model) && event_would_persist(&event) {
            return save_error(model);
        }
        if management_save_unresolved(model, ManagementOperationKind::CreateGroup)
            && matches!(
                &event,
                Event::SetNewLedgerName(_)
                    | Event::SetNewGroupName(_)
                    | Event::ToggleNewLedgerParticipant { .. }
                    | Event::ToggleNewGroupMember { .. }
                    | Event::StageNewPerson { .. }
                    | Event::EditStagedPerson { .. }
                    | Event::ToggleStagedPerson { .. }
                    | Event::DiscardGroupDraft
            )
        {
            return save_error(model);
        }
        match event {
            Event::LoadHistory => read_history_command(model),
            Event::HistoryLoaded {
                generation,
                entries,
            } => {
                if !save_unresolved(model) && generation == model.session.history_generation {
                    model.session.history = entries;
                }
                render::render()
            }
            Event::DismissError => {
                model.session.error = None;
                // Recovery remains visible while unresolved. Once Idle, the
                // dedicated review message is explicitly dismissible.
                if !save_unresolved(model) {
                    model.session.recovery_error = None;
                }
                render::render()
            }
            Event::LoadFailed(message) => {
                // Keep the last good model/view; only the typed load error and
                // its Retry action replace the loading state.
                model.session.load_error = Some(message);
                render::render()
            }
            Event::RetryLoad => {
                // The shell intercepts this event, re-reads storage, and sends
                // ModelLoaded or LoadFailed. There is deliberately no domain
                // command re-run here.
                render::render()
            }
            Event::ModelLoaded(loaded) => {
                // Startup/history hydration is never a recovery response.
                if save_unresolved(model) {
                    return render::render();
                }
                let observed = model.session.observed_storage_version;
                if loaded.version < observed {
                    model.session.load_error = Some(REFRESH_SAVE_ERROR.to_string());
                    return render::render();
                }
                let record_ids = revalidation_record_ids(model, None);
                let hydration_attempt_id = allocate_attempt_id(model);
                mark_target_revalidation(model, record_ids, hydration_attempt_id);
                let next_attempt_id = model.session.next_attempt_id;
                let target_revalidations = model.session.target_revalidations.clone();
                let revalidation_attempt_id = model.session.revalidation_attempt_id;
                let history = model.session.history.clone();
                let history_generation = model.session.history_generation;
                *model = *loaded;
                model.session.history = history;
                model.session.history_generation = history_generation;
                model.restrict_to_current_ledger();
                model.session.target_revalidations = target_revalidations;
                model.session.revalidation_attempt_id = revalidation_attempt_id;
                model.session.next_attempt_id = next_attempt_id;
                model.session.observed_storage_version = observed.max(model.version);
                model.session.recovery_error = None;
                model.session.load_error = None;
                render::render().then(read_history_command(model))
            }
            Event::Reconciled(loaded, attempt_id) => {
                let Some(change_id) = model.session.save_state.change_id() else {
                    return render::render();
                };
                if !response_matches(model, AttemptPhase::Reload, change_id, attempt_id) {
                    return render::render();
                }
                if loaded.version < model.session.observed_storage_version {
                    return fail_reconcile(model);
                }
                let announcement = reconcile_loaded_model(model, *loaded, attempt_id);
                acknowledgment_command(model, announcement)
            }
            Event::SaveFailed {
                operation,
                failure,
                attempt_id,
            } => {
                let change_id = operation.change_id;
                let persist_response =
                    response_matches(model, AttemptPhase::Persist, change_id, attempt_id);
                let lookup_response =
                    response_matches(model, AttemptPhase::Lookup, change_id, attempt_id);
                if !persist_response && !lookup_response {
                    return render::render();
                }
                if let SaveFailure::VersionMismatch { actual, .. } = &failure {
                    observe_authoritative_version(model, *actual);
                }
                match failure {
                    SaveFailure::IntegrityError { .. }
                    | SaveFailure::DuplicateChange {
                        differing_content: true,
                        ..
                    } => begin_integrity_error(model, operation),
                    SaveFailure::VersionMismatch { .. } => {
                        begin_reconcile(model, operation, ReconcileAction::Retire)
                    }
                    SaveFailure::DuplicateChange {
                        differing_content: false,
                        ..
                    } => {
                        install_unknown_outcome(model, operation);
                        check_outcome_command(model, change_id)
                    }
                    _ if lookup_response => {
                        clear_attempt(model);
                        model.session.recovery_error = Some(SAVE_OUTCOME_CHECK_FAILED.to_string());
                        render::render()
                    }
                    _ => {
                        clear_attempt(model);
                        model.session.active_save = None;
                        model.session.active_operation = None;
                        let message = confirmed_save_error(model, &operation);
                        model.session.recovery_error = Some(message);
                        model.session.pending_retry = Some(Box::new(operation));
                        model.session.save_state = SaveState::RetryRequired { change_id };
                        // Resolve mutations leave the dispute visible while pending.
                        let restore = model
                            .session
                            .pending_resolve
                            .as_ref()
                            .filter(|pending| pending.change_id == change_id)
                            .cloned();
                        if let Some(pending) = restore {
                            if !model
                                .session
                                .disputes
                                .iter()
                                .any(|dispute| dispute.expense_id == pending.dispute.expense_id)
                            {
                                model.session.disputes.push(pending.dispute.clone());
                            }
                            model.session.reviewing_dispute = Some(pending.dispute.expense_id);
                            model.session.screen = Screen::Dispute;
                        }
                        render::render()
                    }
                }
            }
            Event::SaveSucceeded {
                change_id,
                version,
                attempt_id,
            } => {
                if !response_matches(model, AttemptPhase::Persist, change_id, attempt_id) {
                    return render::render();
                }
                observe_authoritative_version(model, version);
                let Some(candidate) = save_candidate(model, change_id) else {
                    return render::render();
                };
                if version > candidate.model.version {
                    // The change committed, but newer authoritative state must
                    // be hydrated before its continuation is published.
                    begin_reconcile(model, candidate, ReconcileAction::Publish)
                } else if version < candidate.model.version {
                    begin_reconcile(model, candidate, ReconcileAction::Retire)
                } else {
                    match acknowledge_save(model, change_id, version, true) {
                        Ok(announcement) => acknowledgment_command(model, announcement),
                        Err(()) => render::render(),
                    }
                }
            }
            Event::SaveUnknown {
                operation,
                attempt_id,
            } => {
                let change_id = operation.change_id;
                if !response_matches(model, AttemptPhase::Persist, change_id, attempt_id) {
                    return render::render();
                }
                install_unknown_outcome(model, operation);
                render::render()
            }
            Event::CheckSaveOutcome { change_id } => check_outcome_command(model, change_id),
            Event::SaveOutcomeChecked {
                change_id,
                outcome,
                storage_version,
                attempt_id,
            } => {
                if !response_matches(model, AttemptPhase::Lookup, change_id, attempt_id) {
                    return render::render();
                }
                let Some(candidate) = save_candidate(model, change_id) else {
                    return render::render();
                };
                clear_attempt(model);
                observe_authoritative_version(model, storage_version);
                match outcome {
                    SaveOutcome::Committed if storage_version == candidate.model.version => {
                        match acknowledge_save(model, change_id, storage_version, true) {
                            Ok(announcement) => acknowledgment_command(model, announcement),
                            Err(()) => render::render(),
                        }
                    }
                    SaveOutcome::Committed if storage_version > candidate.model.version => {
                        begin_reconcile(model, candidate, ReconcileAction::Publish)
                    }
                    SaveOutcome::Committed => {
                        begin_reconcile(model, candidate, ReconcileAction::Retire)
                    }
                    SaveOutcome::Absent if storage_version == candidate.expected_version => {
                        model.session.save_state = SaveState::RetryRequired { change_id };
                        let message = confirmed_save_error(model, &candidate);
                        model.session.recovery_error = Some(message);
                        render::render()
                    }
                    SaveOutcome::Absent => {
                        begin_reconcile(model, candidate, ReconcileAction::Retire)
                    }
                }
            }
            Event::SaveOutcomeCheckFailed {
                change_id,
                attempt_id,
            } => {
                if response_matches(model, AttemptPhase::Lookup, change_id, attempt_id) {
                    clear_attempt(model);
                    model.session.recovery_error = Some(SAVE_OUTCOME_CHECK_FAILED.to_string());
                }
                render::render()
            }
            Event::ReconcileFailed {
                change_id,
                attempt_id,
            } => {
                if response_matches(model, AttemptPhase::Reload, change_id, attempt_id) {
                    return fail_reconcile(model);
                }
                render::render()
            }
            Event::RetrySave => match model.session.save_state {
                SaveState::RetryRequired { change_id }
                    if model.session.active_attempt.is_none() =>
                {
                    let Some(mut operation) = save_candidate(model, change_id) else {
                        return render::render();
                    };
                    // Only a confirmed absent/unchanged candidate reaches this
                    // write retry. Unknown and stale candidates never replay.
                    mark_saving(model, &mut operation);
                    render::render().then(persist_command(operation))
                }
                SaveState::CheckingOutcome { change_id } => check_outcome_command(model, change_id),
                SaveState::Reconciling { change_id } if model.session.active_attempt.is_none() => {
                    let Some(operation) = save_candidate(model, change_id) else {
                        return render::render();
                    };
                    let action = model
                        .session
                        .reconcile_action
                        .unwrap_or(ReconcileAction::Retire);
                    begin_reconcile(model, operation, action)
                }
                SaveState::IntegrityError { change_id } => {
                    let Some(operation) = save_candidate(model, change_id) else {
                        return render::render();
                    };
                    begin_reconcile(model, operation, ReconcileAction::Integrity)
                }
                _ => render::render(),
            },
            Event::CancelSave => {
                let SaveState::RetryRequired { change_id } = model.session.save_state else {
                    // In particular, never cancel an unknown outcome as failed.
                    return render::render();
                };
                if model.session.active_attempt.is_some() {
                    return render::render();
                }
                let Some(operation) = save_candidate(model, change_id) else {
                    return render::render();
                };
                if operation.staging != SaveStaging::Staged {
                    return render::render();
                }
                // Only staged intent can be cancelled. The authoritative reload
                // retires the candidate without discarding the editable draft.
                let command = begin_reconcile(model, operation, ReconcileAction::Cancel);
                model.session.recovery_error = Some(SAVE_ERROR.to_string());
                command
            }
            Event::Sync => {
                if model.session.syncing {
                    return render::render();
                }
                model.session.syncing = true;
                model.session.sync_error = None;
                model.session.sync_retries = 0;
                model.session.sync_attempt = model.session.sync_attempt.wrapping_add(1);
                let attempt_id = model.session.sync_attempt;
                Command::notify_shell(SyncPullOperation { attempt_id }).into()
            }
            Event::SyncPulled {
                attempt_id,
                remote_changed,
                version,
                pending,
                model: pulled,
                error,
            } => {
                if !model.session.syncing || attempt_id != model.session.sync_attempt {
                    return render::render();
                }
                if let Some(error) = error {
                    model.session.syncing = false;
                    model.session.sync_error = Some(error.clone());
                    return notify(error);
                }
                model.session.pending_sync = pending.len() as u32;
                if remote_changed
                    && let Some(pulled) = pulled
                {
                    // Storage is authoritative after a clean merge; the core
                    // validates the combined result. Session stays device-local.
                    model.entities = pulled.entities;
                    model.ledgers = pulled.ledgers;
                    model.expenses = pulled.expenses;
                    model.settlements = pulled.settlements;
                    model.last_event = pulled.last_event;
                    model.set_authoritative_version(version);
                }
                let attempt_id = model.session.sync_attempt;
                Command::notify_shell(SyncPushOperation { attempt_id }).into()
            }
            Event::SyncPushed {
                attempt_id,
                rejected,
                pending,
                error,
                ..
            } => {
                if !model.session.syncing || attempt_id != model.session.sync_attempt {
                    return render::render();
                }
                // The queue shrank (or was confirmed empty) after the push.
                model.session.pending_sync = pending.len() as u32;
                if let Some(error) = error {
                    model.session.syncing = false;
                    model.session.sync_error = Some(error.clone());
                    return notify(error);
                }
                if rejected {
                    // PushRejected: pull once more, then push again.
                    if model.session.sync_retries == 0 {
                        model.session.sync_retries += 1;
                        let attempt_id = model.session.sync_attempt;
                        return Command::notify_shell(SyncPullOperation { attempt_id }).into();
                    }
                    model.session.syncing = false;
                    model.session.sync_error =
                        Some("The remote moved again; sync once more.".to_string());
                    return notify("The remote moved again; sync once more.".to_string());
                }
                model.session.syncing = false;
                render::render()
            }
            Event::DataSynced {
                remote_changed,
                pushed,
            } => {
                model.session.last_sync = Some((remote_changed, pushed));
                render::render()
            }
            Event::EnterBackendSetup => {
                model.session.screen = Screen::BackendSetup;
                model.session.setup_error = None;
                render::render()
            }
            Event::SetSetupBackendKind(kind) => {
                model.session.setup_backend = kind;
                render::render()
            }
            Event::SetSetupRemoteUrl(url) => {
                model.session.setup_remote_url = url;
                render::render()
            }
            Event::SetSetupSecret(secret) => {
                model.session.setup_secret = secret;
                render::render()
            }
            Event::SetSetupPassphrase(passphrase) => {
                model.session.setup_passphrase = passphrase;
                render::render()
            }
            Event::SubmitBackendSetup => {
                let backend = if model.session.setup_backend.is_empty() {
                    "git"
                } else {
                    model.session.setup_backend.as_str()
                };
                let remote_url = model.session.setup_remote_url.trim().to_string();
                if backend == "git" && remote_url.is_empty() {
                    model.session.setup_error =
                        Some("Enter a remote URL or a local repository path.".to_string());
                    return render::render();
                }
                model.session.setup_busy = true;
                model.session.setup_error = None;
                let backend_config = if backend == "git" {
                    // Credentials: PAT for https, key path + passphrase for ssh.
                    // Stored only in the local app-state (TODO: credential helper).
                    let secret = model.session.setup_secret.trim().to_string();
                    let passphrase = model.session.setup_passphrase.trim().to_string();
                    let credentials = if remote_url.starts_with("https://") {
                        if secret.is_empty() {
                            serde_json::Value::Null
                        } else {
                            serde_json::json!({ "https_token": secret })
                        }
                    } else if secret.is_empty() {
                        serde_json::Value::Null
                    } else {
                        serde_json::json!({
                            "ssh_key": [secret, if passphrase.is_empty() { serde_json::Value::Null } else { serde_json::json!(passphrase) }]
                        })
                    };
                    let mut config = serde_json::json!({ "remote_url": remote_url });
                    if !credentials.is_null() {
                        config["credentials"] = credentials;
                    }
                    config
                } else {
                    serde_json::json!({})
                };
                let config =
                    serde_json::json!({ "backend": backend, "backend_config": backend_config });
                Command::notify_shell(OpenBackendOperation { config }).into()
            }
            Event::BackendOpened { ok, error } => {
                model.session.setup_busy = false;
                if ok {
                    model.session.screen = Screen::Onboarding;
                    model.session.setup_error = None;
                } else {
                    model.session.setup_error = error;
                }
                render::render()
            }
            Event::Navigate(screen) => {
                if model.session.screen == Screen::Dispute && screen != Screen::Dispute {
                    model.session.dispute_return_screen = None;
                }
                if screen != Screen::Editor {
                    mark_draft_open(model);
                }
                if screen == Screen::GroupNew {
                    lock_new_group_self(model);
                }
                bump_management_revision(model);
                model.session.screen = screen;
                if screen == Screen::Activity {
                    render::render().then(read_history_command(model))
                } else {
                    render::render()
                }
            }
            Event::SelectEntity(id) => {
                if !model.entities.iter().any(|e| e.id == id && !e.removed) {
                    return notify("Unknown or removed member".to_string());
                }
                if model.session.selected_entity == Some(id)
                    && model.session.screen != Screen::Onboarding
                {
                    return persist_only(model);
                }
                model.session.identity_selection = Some(id);
                bump_identity_revision(model);
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::SelectIdentity,
                    target_id: id,
                    entity_id: Some(id),
                    created_entity_ids: Vec::new(),
                    name: String::new(),
                    draft_revision: model.session.identity_revision,
                };
                domain_change_with_id(
                    model,
                    Vec::new(),
                    move |candidate| {
                        candidate.session.selected_entity = Some(id);
                        candidate.session.screen = Screen::GroupDetail;
                    },
                    Some(DeferredAction::Management(continuation)),
                )
                .0
            }
            Event::ResetUser => {
                model.session.selected_entity = None;
                model.session.screen = Screen::Onboarding;
                model.session.identity_name.clear();
                model.session.identity_selection = None;
                bump_identity_revision(model);
                persist_only(model)
            }

            Event::AddEntity { display_name } => {
                let onboarding = model.session.selected_entity.is_none();
                if onboarding {
                    model.session.identity_name = display_name.clone();
                }
                match validation::validate_staged_person_name(
                    model,
                    None,
                    &staged_people_for_name_check(model, true),
                    &display_name,
                    None,
                ) {
                    Err(error) => {
                        let message = error.copy();
                        if onboarding {
                            model.session.error = Some(message);
                            render::render()
                        } else {
                            notify(message)
                        }
                    }
                    Ok(name) if onboarding => {
                        bump_identity_revision(model);
                        let entity = Entity {
                            id: Uuid::new_v4(),
                            display_name: name,
                            removed: false,
                        };
                        let new_id = entity.id;
                        let continuation = ManagementContinuation {
                            change_id: Uuid::new_v4(),
                            kind: ManagementOperationKind::CreateIdentity,
                            target_id: new_id,
                            entity_id: Some(new_id),
                            created_entity_ids: vec![new_id],
                            name: entity.display_name.clone(),
                            draft_revision: model.session.identity_revision,
                        };
                        domain_change_with_id(
                            model,
                            vec![DomainEvent::EntityAdded {
                                entity: entity.clone(),
                            }],
                            move |candidate| {
                                candidate.session.selected_entity = Some(new_id);
                                candidate.session.screen = Screen::GroupDetail;
                            },
                            Some(DeferredAction::Management(continuation)),
                        )
                        .0
                    }
                    Ok(name) => {
                        // Legacy headless directory creation remains available;
                        // product UI uses AddPersonToGroup for atomic membership.
                        let entity = Entity {
                            id: Uuid::new_v4(),
                            display_name: name,
                            removed: false,
                        };
                        domain_change(
                            model,
                            DomainEvent::EntityAdded {
                                entity: entity.clone(),
                            },
                        )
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
                        domain_change(model, payload)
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
                domain_change_with_id(model, vec![payload], |m| clear_settlement_plans(m), None).0
            }

            Event::SwitchLedger(id) => {
                if model.ledgers.iter().any(|l| l.id == id) {
                    // Do not touch current_ledger or its records until the read
                    // succeeds. The generation also rejects ABA responses when
                    // the same ledger is selected again before an old reply.
                    read_ledger_command(model, id)
                } else {
                    notify("This group is no longer available. Choose another group.".to_string())
                }
            }
            Event::LedgerLoaded {
                ledger_id,
                generation,
                data,
            } => {
                if model.session.pending_ledger == Some(ledger_id)
                    && model.session.ledger_generation == generation
                {
                    model.session.current_ledger = Some(ledger_id);
                    model.session.records_loaded_for = Some(ledger_id);
                    model.session.pending_ledger = None;
                    model.session.failed_ledger = None;
                    model.expenses = data
                        .expenses
                        .into_iter()
                        .filter(|e| e.ledger_id == ledger_id)
                        .collect();
                    Model::sanitize_expense_splits(&mut model.expenses);
                    model.settlements = data
                        .settlements
                        .into_iter()
                        .filter(|s| s.ledger_id == ledger_id)
                        .collect();
                    clear_settlement_plans(model);
                    model.session.screen = Screen::GroupDetail;
                    // Only now is the partial model safe to merge and persist.
                    // Keep the destination even if this session-only write fails.
                    persist_selection(model, ledger_id)
                } else {
                    // A newer switch superseded this response.
                    render::render()
                }
            }
            Event::LedgerLoadFailed {
                ledger_id,
                generation,
            } => {
                if model.session.pending_ledger == Some(ledger_id)
                    && model.session.ledger_generation == generation
                {
                    model.session.pending_ledger = None;
                    model.session.failed_ledger = Some(ledger_id);
                }
                // Stale failures are ignored; either way the old ledger and its
                // records were never changed.
                render::render()
            }
            Event::RetryLedgerLoad => {
                // A retry is single-flight just like the original read. The
                // failed destination is retained separately from the last good
                // current ledger, and every attempt gets a fresh generation.
                if model.session.pending_ledger.is_some() {
                    return render::render();
                }
                if let Some(ledger_id) = model.session.failed_ledger {
                    read_ledger_command(model, ledger_id)
                } else {
                    render::render()
                }
            }
            Event::SetNewLedgerName(name) | Event::SetNewGroupName(name) => {
                lock_new_group_self(model);
                model.session.new_ledger.name = name;
                bump_new_ledger_revision(model);
                render::render()
            }
            Event::ToggleNewLedgerParticipant { id, checked }
            | Event::ToggleNewGroupMember { id, checked } => {
                lock_new_group_self(model);
                let is_self = model.session.selected_entity == Some(id);
                if !is_self || checked {
                    if checked {
                        let active = model
                            .entities
                            .iter()
                            .any(|entity| entity.id == id && !entity.removed);
                        if active && !model.session.new_ledger.participants.contains(&id) {
                            model.session.new_ledger.participants.push(id);
                        }
                    } else {
                        model.session.new_ledger.participants.retain(|p| *p != id);
                    }
                    bump_new_ledger_revision(model);
                }
                render::render()
            }
            Event::StageNewPerson { name } => {
                lock_new_group_self(model);
                let staged = staged_people_for_name_check(model, true);
                match validation::validate_staged_person_name(model, None, &staged, &name, None) {
                    Ok(name) => {
                        model.session.new_ledger.staged_people.push(StagedPerson {
                            temp_id: Uuid::new_v4(),
                            name,
                            selected: true,
                        });
                        recompute_new_group_person_error(model);
                        bump_new_ledger_revision(model);
                    }
                    Err(error) => {
                        model.session.new_ledger.person_error = Some(error.copy());
                    }
                }
                render::render()
            }
            Event::EditStagedPerson { temp_id, name } => {
                let staged = staged_people_for_name_check(model, true);
                if staged.iter().any(|person| person.temp_id == temp_id) {
                    match validation::validate_staged_person_name(
                        model,
                        None,
                        &staged,
                        &name,
                        Some(temp_id),
                    ) {
                        Ok(name) => {
                            if let Some(person) = model
                                .session
                                .new_ledger
                                .staged_people
                                .iter_mut()
                                .find(|person| person.temp_id == temp_id)
                            {
                                // Editing never changes the chip ID or selection.
                                person.name = name;
                            }
                            recompute_new_group_person_error(model);
                            bump_new_ledger_revision(model);
                        }
                        Err(error) => {
                            model.session.new_ledger.person_error = Some(error.copy());
                        }
                    }
                }
                render::render()
            }
            Event::ToggleStagedPerson { temp_id, checked } => {
                if let Some(person) = model
                    .session
                    .new_ledger
                    .staged_people
                    .iter_mut()
                    .find(|person| person.temp_id == temp_id)
                {
                    person.selected = checked;
                    recompute_new_group_person_error(model);
                    bump_new_ledger_revision(model);
                }
                render::render()
            }
            Event::CancelInlineEditor => {
                model.session.new_ledger.person_error = None;
                bump_new_ledger_revision(model);
                render::render()
            }
            Event::DiscardGroupDraft => {
                model.session.new_ledger = NewLedgerDraft::default();
                if model.session.screen == Screen::GroupNew {
                    lock_new_group_self(model);
                }
                bump_new_ledger_revision(model);
                render::render()
            }
            Event::ResumeGroupDraft => {
                mark_draft_open(model);
                lock_new_group_self(model);
                bump_management_revision(model);
                model.session.screen = Screen::GroupNew;
                render::render()
            }
            Event::CreateLedger | Event::CreateGroup => create_group(model),
            Event::RenameLedger {
                ledger_id,
                new_display_name,
            } => {
                model.session.rename_ledger = Some(ledger_id);
                model.session.rename_name = new_display_name;
                model.session.rename_revision = model.session.rename_revision.wrapping_add(1);
                let name = model.session.rename_name.trim().to_string();
                if name.is_empty() {
                    model.session.rename_error = Some("Enter a group name.".to_string());
                    return render::render();
                }
                let Some(ledger) = model.ledgers.iter().find(|l| l.id == ledger_id) else {
                    model.session.rename_error = Some(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                    return render::render();
                };
                if ledger.display_name == name {
                    return render::render();
                }
                model.session.rename_error = None;
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::RenameGroup,
                    target_id: ledger_id,
                    entity_id: None,
                    created_entity_ids: Vec::new(),
                    name: name.clone(),
                    draft_revision: model.session.rename_revision,
                };
                domain_change_batch(
                    model,
                    vec![DomainEvent::LedgerRenamed {
                        ledger_id,
                        new_display_name: name.clone(),
                    }],
                    Some(DeferredAction::Management(continuation)),
                )
                .0
            }
            Event::AddLedgerParticipant {
                ledger_id,
                entity_id,
            } => {
                let Some(ledger) = model.ledgers.iter().find(|l| l.id == ledger_id) else {
                    model.session.error = Some(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                    return render::render();
                };
                let name = model
                    .entities
                    .iter()
                    .find(|entity| entity.id == entity_id && !entity.removed)
                    .map(|entity| entity.display_name.clone());
                let Some(name) = name else {
                    model.session.error = Some(
                        "Unknown member is no longer available. Choose another person.".to_string(),
                    );
                    return render::render();
                };
                if ledger.participants.contains(&entity_id) {
                    model.session.error = Some(format!("{name} is already in this group."));
                    return render::render();
                }
                model.session.error = None;
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::AddMember,
                    target_id: ledger_id,
                    entity_id: Some(entity_id),
                    created_entity_ids: Vec::new(),
                    name,
                    draft_revision: model.session.management_revision,
                };
                domain_change_batch(
                    model,
                    vec![DomainEvent::LedgerParticipantAdded {
                        ledger_id,
                        entity_id,
                    }],
                    Some(DeferredAction::Management(continuation)),
                )
                .0
            }
            Event::AddPersonToGroup { ledger_id, name } => {
                model.session.add_person_name = name.clone();
                model.session.add_person_ledger = Some(ledger_id);
                model.session.add_person_revision =
                    model.session.add_person_revision.wrapping_add(1);
                if !model.ledgers.iter().any(|ledger| ledger.id == ledger_id) {
                    model.session.error = Some(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                    return render::render();
                }
                let validated = validation::validate_staged_person_name(
                    model,
                    Some(ledger_id),
                    &staged_people_for_name_check(model, false),
                    &name,
                    None,
                );
                let name = match validated {
                    Ok(name) => name,
                    Err(error) => {
                        model.session.error = Some(error.copy());
                        return render::render();
                    }
                };
                model.session.error = None;
                let entity = Entity {
                    id: Uuid::new_v4(),
                    display_name: name,
                    removed: false,
                };
                let entity_id = entity.id;
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::AddPersonToGroup,
                    target_id: ledger_id,
                    entity_id: Some(entity_id),
                    created_entity_ids: vec![entity_id],
                    name: entity.display_name.clone(),
                    draft_revision: model.session.add_person_revision,
                };
                domain_change_batch(
                    model,
                    vec![
                        DomainEvent::EntityAdded {
                            entity: entity.clone(),
                        },
                        DomainEvent::LedgerParticipantAdded {
                            ledger_id,
                            entity_id,
                        },
                    ],
                    Some(DeferredAction::Management(continuation)),
                )
                .0
            }
            Event::RemoveLedgerParticipant {
                ledger_id,
                entity_id,
            } => {
                if let Some(reason) = remove_block_reason(model, ledger_id, entity_id) {
                    let name = model
                        .entities
                        .iter()
                        .find(|entity| entity.id == entity_id)
                        .map(|entity| entity.display_name.as_str())
                        .unwrap_or("Unknown member");
                    model.session.remove_rejection = Some(RemoveRejection {
                        ledger_id,
                        entity_id,
                        reason,
                    });
                    model.session.error = Some(remove_block_reason_copy(reason, name));
                    return render::render();
                }
                model.session.remove_rejection = None;
                let name = model
                    .entities
                    .iter()
                    .find(|entity| entity.id == entity_id)
                    .map(|entity| entity.display_name.clone())
                    .unwrap_or_else(|| "Unknown member".to_string());
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::RemoveMember,
                    target_id: ledger_id,
                    entity_id: Some(entity_id),
                    created_entity_ids: Vec::new(),
                    name,
                    draft_revision: model.session.management_revision,
                };
                domain_change_batch(
                    model,
                    vec![DomainEvent::LedgerParticipantRemoved {
                        ledger_id,
                        entity_id,
                    }],
                    Some(DeferredAction::Management(continuation)),
                )
                .0
            }

            Event::OpenExpenseForm(editing) => {
                let Some(ledger_id) = model.session.current_ledger else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                if let Some(expense_id) = editing
                    && current_dispute(model, expense_id).is_some()
                {
                    // Ordinary edits to a disputed expense are blocked.
                    return show_dispute(model, expense_id);
                }
                let participants = editable_participants(model, ledger_id);
                let mut draft = ExpenseDraft {
                    currency: validation::ledger_currency(model, ledger_id),
                    paid_by: model
                        .session
                        .selected_entity
                        .filter(|id| participants.contains(id))
                        .or_else(|| participants.first().copied()),
                    split_among: participants.clone(),
                    custom: participants
                        .iter()
                        .map(|id| CustomShareDraft {
                            entity_id: *id,
                            input: String::new(),
                        })
                        .collect(),
                    ..ExpenseDraft::default()
                };
                if let Some(expense_id) = editing {
                    let Some(expense) = model
                        .expenses
                        .iter()
                        .find(|expense| expense.id == expense_id && expense.ledger_id == ledger_id)
                        .cloned()
                    else {
                        return notify("Unknown expense".to_string());
                    };
                    draft.description = expense.description.clone();
                    draft.amount_text = expense.amount.to_string();
                    draft.currency = expense.currency.clone();
                    draft.datetime_text = expense.datetime.to_rfc3339();
                    draft.paid_by = Some(expense.paid_by);
                    draft.split_mode = expense.split_mode;
                    // Keep membership in both representations so changing the
                    // mode never silently drops the people in the expense.
                    draft.split_among =
                        expense.splits.iter().map(|split| split.entity_id).collect();
                    if expense.split_mode == SplitMode::Custom {
                        draft.custom = participants
                            .iter()
                            .map(|id| {
                                let input = expense
                                    .splits
                                    .iter()
                                    .find(|split| split.entity_id == *id)
                                    .map(|split| match &split.kind {
                                        SplitKind::Fixed(amount) => amount.to_string(),
                                        SplitKind::Ratio(ratio) => ratio.to_string(),
                                    })
                                    .unwrap_or_default();
                                CustomShareDraft {
                                    entity_id: *id,
                                    input,
                                }
                            })
                            .collect();
                    }
                } else {
                    // A new expense starts in Equal mode with every active
                    // participant picked; empty datetime means "now" on save.
                    draft.split_mode = SplitMode::Equal;
                    draft.datetime_text = String::new();
                }
                dedup_draft(&mut draft);
                model.session.editing_expense = editing;
                model.session.draft = draft;
                model.session.draft_open = None;
                model.session.draft_ledger = Some(ledger_id);
                model.session.revising_dispute = None;
                model.session.screen = Screen::Editor;
                if let Some(record_id) = editing {
                    clear_current_target_revalidation(model, record_id);
                }
                bump_draft_revision(model);
                render::render()
            }
            Event::ResumeDraft => {
                let can_resume = model.session.draft_ledger.is_some()
                    && model.session.draft_ledger == model.session.current_ledger
                    && model.session.draft_open == Some(model.session.editing_expense);
                if can_resume {
                    if let Some(expense_id) = model.session.editing_expense
                        && target_revalidation_required(model, expense_id)
                    {
                        let valid = model.session.current_ledger.is_some_and(|ledger_id| {
                            expense_target_available(model, ledger_id, expense_id)
                        });
                        if !valid {
                            return reject_expense_target(model, expense_id);
                        }
                    }
                    // Resume the existing core-owned draft verbatim. In
                    // particular, do not call OpenExpenseForm (which resets).
                    if let Some(record_id) = model.session.editing_expense {
                        clear_current_target_revalidation(model, record_id);
                    }
                    model.session.draft_open = None;
                    model.session.screen = Screen::Editor;
                    render::render()
                } else {
                    notify("No draft to resume.".to_string())
                }
            }
            Event::UpdateDraft(mut draft) => {
                dedup_draft(&mut draft);
                model.session.draft = draft;
                bump_draft_revision(model);
                render::render()
            }
            Event::SetDraftDescription(text) => {
                model.session.draft.description = text;
                bump_draft_revision(model);
                render::render()
            }
            Event::SetDraftAmount(text) => {
                model.session.draft.amount_text = text;
                bump_draft_revision(model);
                render::render()
            }
            Event::SetDraftCurrency(currency) => {
                model.session.draft.currency = currency;
                bump_draft_revision(model);
                render::render()
            }
            Event::SetDraftDatetime(datetime) => {
                model.session.draft.datetime_text = datetime;
                bump_draft_revision(model);
                render::render()
            }
            Event::SetDraftPayer(id) => {
                model.session.draft.paid_by = id;
                refresh_open_draft_error(model);
                bump_draft_revision(model);
                render::render()
            }
            Event::SetDraftSplitMode(split_mode) => {
                if model.session.draft.split_mode != split_mode
                    && let Some(message) = open_draft_membership_error(model)
                {
                    // Switching is allowed while impacted, but never materialize
                    // one representation over stale values in the other. Save
                    // remains blocked until every impact is explicitly repaired.
                    model.session.draft.split_mode = split_mode;
                    model.session.draft.error = Some(message);
                    bump_draft_revision(model);
                    return render::render();
                }
                if model.session.draft.split_mode != split_mode {
                    match split_mode {
                        SplitMode::Custom => {
                            materialize_custom_from_equal(&mut model.session.draft)
                        }
                        SplitMode::Equal => restore_equal_from_custom(&mut model.session.draft),
                    }
                }
                model.session.draft.split_mode = split_mode;
                bump_draft_revision(model);
                render::render()
            }
            Event::ToggleDraftParticipant { id, checked } => {
                if checked {
                    if !model.session.draft.split_among.contains(&id) {
                        model.session.draft.split_among.push(id);
                    }
                } else {
                    model.session.draft.split_among.retain(|p| *p != id);
                    let stale_membership = model.session.current_ledger.is_some_and(|ledger_id| {
                        !editable_participants(model, ledger_id).contains(&id)
                    });
                    if stale_membership {
                        // Explicit deselection repairs both representations of a
                        // removed person without choosing a replacement share.
                        model
                            .session
                            .draft
                            .custom
                            .retain(|share| share.entity_id != id);
                    }
                }
                dedup_draft(&mut model.session.draft);
                refresh_open_draft_error(model);
                bump_draft_revision(model);
                render::render()
            }
            Event::SetCustomShare { entity_id, input } => {
                if let Some(share) = model
                    .session
                    .draft
                    .custom
                    .iter_mut()
                    .find(|share| share.entity_id == entity_id)
                {
                    share.input = input;
                } else {
                    model
                        .session
                        .draft
                        .custom
                        .push(CustomShareDraft { entity_id, input });
                }
                dedup_draft(&mut model.session.draft);
                refresh_open_draft_error(model);
                bump_draft_revision(model);
                render::render()
            }
            Event::RemoveDraftCustomRow { entity_id } => {
                // Explicit row removal is also an explicit equal-selection repair,
                // so either mode can resolve the same stale membership.
                model
                    .session
                    .draft
                    .custom
                    .retain(|share| share.entity_id != entity_id);
                let stale_membership = model.session.current_ledger.is_some_and(|ledger_id| {
                    !editable_participants(model, ledger_id).contains(&entity_id)
                });
                if stale_membership {
                    model
                        .session
                        .draft
                        .split_among
                        .retain(|id| *id != entity_id);
                }
                dedup_draft(&mut model.session.draft);
                refresh_open_draft_error(model);
                bump_draft_revision(model);
                render::render()
            }
            Event::SubmitExpense => {
                let Some(ledger_id) = model.session.current_ledger else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                if model.session.draft_ledger != Some(ledger_id) {
                    model.session.error = Some(DRAFT_GROUP_MISMATCH.to_string());
                    return render::render();
                }
                let editing = model.session.editing_expense;
                if model.session.records_loaded_for != Some(ledger_id)
                    || !model.ledgers.iter().any(|ledger| ledger.id == ledger_id)
                {
                    return if let Some(expense_id) = editing {
                        reject_expense_target(model, expense_id)
                    } else {
                        notify("Choose a group to see its expenses.".to_string())
                    };
                }
                if let Some(expense_id) = editing
                    && !expense_target_available(model, ledger_id, expense_id)
                {
                    return reject_expense_target(model, expense_id);
                }
                if let Some(record_id) = editing {
                    clear_current_target_revalidation(model, record_id);
                }
                if let Some(expense_id) = editing
                    && current_dispute(model, expense_id).is_some()
                    && model.session.revising_dispute != Some(expense_id)
                {
                    return show_dispute(model, expense_id);
                }
                if let Some(message) =
                    validation::draft_membership_error(model, ledger_id, &model.session.draft)
                {
                    model.session.draft.error = Some(message);
                    model.session.screen = Screen::Editor;
                    bump_draft_revision(model);
                    return render::render();
                }
                let expense_id = editing.unwrap_or_else(Uuid::new_v4);
                let preserve_datetime = editing.and_then(|id| {
                    model
                        .expenses
                        .iter()
                        .find(|expense| expense.id == id && expense.ledger_id == ledger_id)
                        .map(|expense| expense.datetime)
                });
                let draft = model.session.draft.clone();
                match validation::build_expense(
                    model,
                    ledger_id,
                    expense_id,
                    &draft,
                    preserve_datetime,
                ) {
                    Err(msg) => {
                        model.session.draft.error = Some(msg);
                        model.session.screen = Screen::Editor;
                        bump_draft_revision(model);
                        render::render()
                    }
                    Ok(expense) => {
                        let payload = if editing.is_some() {
                            DomainEvent::ExpenseUpdated {
                                expense_id,
                                expense: expense.clone(),
                            }
                        } else {
                            DomainEvent::ExpenseCreated {
                                expense: expense.clone(),
                            }
                        };
                        // INTERIM: the changed expense is visible in memory behind
                        // the editor before the ack. Navigation and draft cleanup
                        // are deferred so a failed save never destroys the input.
                        model.session.screen = Screen::Editor;
                        domain_change_with_id(
                            model,
                            vec![payload],
                            |m| clear_settlement_plans(m),
                            Some(DeferredAction::Editor),
                        )
                        .0
                    }
                }
            }
            Event::DeleteExpense(id) => {
                if current_dispute(model, id).is_some() {
                    return show_dispute(model, id);
                }
                let Some(ledger_id) = model.session.current_ledger else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                if !expense_target_available(model, ledger_id, id) {
                    return reject_expense_target(model, id);
                }
                clear_current_target_revalidation(model, id);
                let payload = DomainEvent::ExpenseDeleted { expense_id: id };
                // As with SubmitExpense, only the domain mutation happens now;
                // navigation and editor cleanup wait for SaveSucceeded.
                domain_change_with_id(
                    model,
                    vec![payload],
                    |m| clear_settlement_plans(m),
                    Some(DeferredAction::Editor),
                )
                .0
            }

            Event::OpenSettle => {
                if ledger_has_dispute(model) {
                    model.session.error =
                        Some("Resolve the open conflict before settling up.".to_string());
                    return render::render();
                }
                let Some(ledger_id) = model.session.current_ledger else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                let options = editable_participants(model, ledger_id);
                let mut settle = SettleDraft::default();
                settle.from = model
                    .session
                    .selected_entity
                    .filter(|id| options.contains(id));
                settle.to = options.iter().copied().find(|id| Some(*id) != settle.from);
                model.session.settle = settle;
                model.session.screen = Screen::Settle;
                bump_settle_revision(model);
                render::render()
            }
            Event::SetSettleFrom(from) => {
                model.session.settle.from = from;
                bump_settle_revision(model);
                render::render()
            }
            Event::SetSettleTo(to) => {
                model.session.settle.to = to;
                bump_settle_revision(model);
                render::render()
            }
            Event::SetSettleAmount(amount_text) => {
                model.session.settle.amount_text = amount_text;
                bump_settle_revision(model);
                render::render()
            }
            Event::RecordSettlement => {
                let Some(ledger_id) = model.session.current_ledger else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                // A conflict may have appeared after the settle screen opened.
                // Re-check at confirmation, before validation or mutation.
                if ledger_has_dispute(model) {
                    model.session.error =
                        Some("Resolve the open conflict before settling up.".to_string());
                    return render::render();
                }
                let Some(ledger) = model.ledgers.iter().find(|l| l.id == ledger_id).cloned() else {
                    return notify(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                };
                let settle = model.session.settle.clone();
                let (Some(from), Some(to)) = (settle.from, settle.to) else {
                    model.session.settle.error = Some("Choose payer and receiver".to_string());
                    bump_settle_revision(model);
                    return render::render();
                };
                match validation::validate_settlement(model, &ledger, from, to, &settle.amount_text)
                {
                    Err(msg) => {
                        model.session.settle.error = Some(msg);
                        bump_settle_revision(model);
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
                        // Keep the settle form and its values until the save is
                        // acknowledged, just like the expense editor.
                        model.session.screen = Screen::Settle;
                        domain_change_with_id(
                            model,
                            vec![payload],
                            |m| clear_settlement_plans(m),
                            Some(DeferredAction::Settlement),
                        )
                        .0
                    }
                }
            }

            Event::ProposeSettlementPlan => {
                let Some(ledger_id) = model.session.current_ledger else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                if ledger_has_dispute(model) {
                    model.session.error =
                        Some("Resolve the open conflict before settling up.".to_string());
                    return render::render();
                }
                // Prevent reproposal while a previous batch save is unresolved.
                // The optimistic mutation would make the new proposal see
                // already-recorded settlements and compute wrong balances.
                if save_unresolved(model) {
                    return notify(
                        "Wait for the current save to finish before generating a new plan."
                            .to_string(),
                    );
                }
                let Some(ledger) = model.ledgers.iter().find(|l| l.id == ledger_id).cloned() else {
                    return notify(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                };
                let exact =
                    accounting::exact_balances(ledger_id, &model.expenses, &model.settlements);
                // Collect all currencies that have at least one nonzero balance.
                let mut currencies: Vec<String> = exact
                    .keys()
                    .map(|(_, currency)| currency.clone())
                    .collect::<std::collections::HashSet<_>>()
                    .into_iter()
                    .collect();
                currencies.sort();

                // Request-wide deadline: cap total search time across all
                // currencies, not per currency. Realistic ledgers have one
                // currency and <10 members, finishing in milliseconds.
                let request_deadline =
                    std::time::Instant::now() + settlement::DEFAULT_REQUEST_BUDGET;

                // Collect results and errors per currency so one failure does
                // not block successful plans for other currencies.
                let mut plans = Vec::new();
                let mut errors: Vec<(String, String)> = Vec::new();
                for currency in &currencies {
                    let payable = accounting::payable_balances(&exact, currency);
                    let has_nonzero = payable.iter().any(|(_, cents)| *cents != BigInt::from(0));
                    if !has_nonzero {
                        continue;
                    }
                    // Pass the absolute request deadline through all search
                    // phases. When exhausted, propose_plan falls back
                    // immediately to the plain greedy baseline.
                    if std::time::Instant::now() >= request_deadline {
                        errors.push((
                            currency.clone(),
                            format!(
                                "Search time exceeded for {currency}. Try settling some balances manually first."
                            ),
                        ));
                        continue;
                    }
                    match settlement::propose_plan(&payable, currency, request_deadline) {
                        Ok(plan) => {
                            // Validate every transfer before showing the plan.
                            // An unrecordable plan is reported as a currency
                            // error, not shown as a valid proposal.
                            let mut validation_error = None;
                            for transfer in &plan.transfers {
                                let amount =
                                    BigDecimal::from(transfer.amount_cents) / BigDecimal::from(100);
                                if let Err(msg) = validation::validate_plan_transfer(
                                    model,
                                    &ledger,
                                    transfer.from,
                                    transfer.to,
                                    &amount,
                                    &plan.currency,
                                ) {
                                    validation_error = Some(format!(
                                        "{currency}: {msg} Settle some balances manually first."
                                    ));
                                    break;
                                }
                            }
                            if let Some(msg) = validation_error {
                                errors.push((currency.clone(), msg));
                            } else {
                                plans.push(plan);
                            }
                        }
                        Err(e) => errors.push((currency.clone(), e.message(currency))),
                    }
                }
                model.session.settlement_plans = plans;
                model.session.settlement_plans_ledger = Some(ledger_id);
                model.session.settlement_plan_errors = errors;
                render::render()
            }

            Event::RecordSettlementPlan => {
                let Some(ledger_id) = model.session.current_ledger else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                if ledger_has_dispute(model) {
                    model.session.error =
                        Some("Resolve the open conflict before settling up.".to_string());
                    return render::render();
                }
                if model.session.settlement_plans.is_empty() {
                    model.session.error = Some("No settlement plan to record.".to_string());
                    return render::render();
                }

                // Reject stale plans: wrong ledger or changed balances.
                if let Some(msg) = settlement_plans_stale_error(model, ledger_id) {
                    clear_settlement_plans(model);
                    model.session.error = Some(msg);
                    return render::render();
                }

                let Some(ledger) = model.ledgers.iter().find(|l| l.id == ledger_id).cloned() else {
                    return notify(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                };

                // Validate every transfer before mutating anything. Reject the
                // entire batch if any transfer is invalid.
                let plans = model.session.settlement_plans.clone();
                let mut payloads = Vec::new();
                let mut settlements = Vec::new();
                for plan in &plans {
                    for transfer in &plan.transfers {
                        let amount =
                            BigDecimal::from(transfer.amount_cents) / BigDecimal::from(100);
                        if let Err(msg) = validation::validate_plan_transfer(
                            model,
                            &ledger,
                            transfer.from,
                            transfer.to,
                            &amount,
                            &plan.currency,
                        ) {
                            clear_settlement_plans(model);
                            model.session.error =
                                Some(format!("Cannot record plan: {msg} Generate a new plan."));
                            return render::render();
                        }
                        let settlement = Settlement {
                            id: Uuid::new_v4(),
                            ledger_id,
                            from: transfer.from,
                            to: transfer.to,
                            amount,
                            currency: plan.currency.clone(),
                            datetime: Utc::now(),
                        };
                        payloads.push(DomainEvent::SettlementRecorded {
                            settlement: settlement.clone(),
                        });
                        settlements.push(settlement);
                    }
                }

                // Keep the plan visible until the save is acknowledged, just
                // like manual settlement keeps its form. The mutation only
                // adds settlements; cleanup happens on ack via DeferredAction.
                domain_change_with_id(
                    model,
                    payloads,
                    move |m| {
                        m.settlements.extend(settlements);
                    },
                    Some(DeferredAction::Settlement),
                )
                .0
            }

            Event::DismissSettlementPlan => {
                clear_settlement_plans(model);
                render::render()
            }

            // E2E FIXTURE ONLY: this dispute is transient session state, is
            // never persisted, and exists only because this build has no sync.
            Event::InjectTestDispute => {
                let Some(ledger_id) = model.session.current_ledger else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                let expense = model
                    .expenses
                    .iter()
                    .find(|expense| expense.ledger_id == ledger_id)
                    .cloned()
                    .or_else(|| {
                        // E2E only: after a deferred delete mutation, rebuild a
                        // replacement fixture from the last valid review version.
                        model
                            .session
                            .disputes
                            .iter()
                            .find(|dispute| dispute.ledger_id == ledger_id)
                            .and_then(|dispute| {
                                dispute
                                    .choices
                                    .iter()
                                    .find_map(|choice| choice.expense.clone())
                            })
                    });
                let Some(expense) = expense else {
                    return notify("No expense available for the conflict fixture.".to_string());
                };
                if let Err(message) = validation::validate_expense(model, &expense) {
                    model.session.error = Some(message);
                    return render::render();
                }
                let author = model.session.selected_entity.unwrap_or(expense.paid_by);
                let another = model
                    .ledgers
                    .iter()
                    .find(|ledger| ledger.id == ledger_id)
                    .and_then(|ledger| ledger.participants.iter().copied().find(|id| *id != author))
                    .unwrap_or(author);
                let later = Utc::now() + chrono::Duration::seconds(60);
                let mut conflicting = expense.clone();
                // Change copy rather than amount: fixed custom splits would
                // become invalid if the total changed without adjusting them.
                conflicting.description = if expense.description.is_empty() {
                    "Conflicting edit".to_string()
                } else {
                    format!("{} (conflicting edit)", expense.description)
                };
                conflicting.datetime = later;
                if let Err(message) = validation::validate_expense(model, &conflicting) {
                    model.session.error = Some(message);
                    return render::render();
                }
                let dispute = Dispute {
                    expense_id: expense.id,
                    ledger_id,
                    picked: None,
                    choices: vec![
                        DisputeChoice {
                            version_id: Uuid::new_v4(),
                            author,
                            at: expense.datetime,
                            expense: Some(expense.clone()),
                        },
                        DisputeChoice {
                            version_id: Uuid::new_v4(),
                            author: another,
                            at: later,
                            expense: Some(conflicting),
                        },
                        DisputeChoice {
                            version_id: Uuid::new_v4(),
                            author: another,
                            at: later,
                            expense: None,
                        },
                    ],
                };
                model
                    .session
                    .disputes
                    .retain(|existing| existing.expense_id != expense.id);
                model.session.disputes.push(dispute);
                show_dispute(model, expense.id)
            }
            Event::OpenDisputeReview(expense_id) => {
                if current_dispute(model, expense_id).is_some() {
                    show_dispute(model, expense_id)
                } else {
                    notify("No conflict is open for this expense.".to_string())
                }
            }
            Event::ReviseDisputedVersion {
                expense_id,
                version_id,
            } => {
                let Some(dispute) = current_dispute(model, expense_id) else {
                    return notify("No conflict is open for this expense.".to_string());
                };
                let Some(choice) = dispute
                    .choices
                    .iter()
                    .find(|choice| choice.version_id == version_id)
                    .cloned()
                else {
                    return notify("That conflict version is no longer available.".to_string());
                };
                let Some(expense) = choice.expense else {
                    return notify(
                        "That version deletes the expense. Use Delete expense.".to_string(),
                    );
                };
                if expense.id != expense_id || expense.ledger_id != dispute.ledger_id {
                    model.session.error =
                        Some("That conflict version is no longer valid.".to_string());
                    return render::render();
                }
                if let Err(message) = validation::validate_expense(model, &expense) {
                    model.session.error = Some(message);
                    return render::render();
                }

                let ledger_id = dispute.ledger_id;
                let participants = editable_participants(model, ledger_id);
                let mut draft = ExpenseDraft {
                    description: expense.description.clone(),
                    amount_text: expense.amount.to_string(),
                    currency: expense.currency.clone(),
                    datetime_text: expense.datetime.to_rfc3339(),
                    paid_by: Some(expense.paid_by),
                    split_mode: expense.split_mode,
                    split_among: expense.splits.iter().map(|split| split.entity_id).collect(),
                    custom: participants
                        .iter()
                        .map(|id| CustomShareDraft {
                            entity_id: *id,
                            input: String::new(),
                        })
                        .collect(),
                    error: None,
                };
                if expense.split_mode == SplitMode::Custom {
                    draft.custom = participants
                        .iter()
                        .map(|id| {
                            let input = expense
                                .splits
                                .iter()
                                .find(|split| split.entity_id == *id)
                                .map(|split| match &split.kind {
                                    SplitKind::Fixed(amount) => amount.to_string(),
                                    SplitKind::Ratio(ratio) => ratio.to_string(),
                                })
                                .unwrap_or_default();
                            CustomShareDraft {
                                entity_id: *id,
                                input,
                            }
                        })
                        .collect();
                }
                dedup_draft(&mut draft);
                model.session.editing_expense = Some(expense_id);
                model.session.draft = draft;
                model.session.draft_open = None;
                model.session.draft_ledger = Some(ledger_id);
                model.session.revising_dispute = Some(expense_id);
                model.session.reviewing_dispute = None;
                model.session.screen = Screen::Editor;
                bump_draft_revision(model);
                render::render()
            }
            Event::PickDisputeVersion {
                expense_id,
                version_id,
            } => {
                if let Some(dispute) = model.session.disputes.iter_mut().find(|dispute| {
                    Some(dispute.ledger_id) == model.session.current_ledger
                        && dispute.expense_id == expense_id
                }) && dispute
                    .choices
                    .iter()
                    .any(|choice| choice.version_id == version_id)
                {
                    dispute.picked = Some(version_id);
                    return render::render();
                }
                notify("That conflict version is no longer available.".to_string())
            }
            Event::ResolveKeepVersion {
                expense_id,
                version_id,
            } => {
                let Some(dispute) = current_dispute(model, expense_id) else {
                    return notify("No conflict is open for this expense.".to_string());
                };
                if target_revalidation_required(model, expense_id)
                    && !expense_target_available(model, dispute.ledger_id, expense_id)
                {
                    return reject_expense_target(model, expense_id);
                }
                // Confirmation must match the current pick and a version that
                // is still present; stale review confirmations are rejected.
                if dispute.picked != Some(version_id)
                    || !dispute
                        .choices
                        .iter()
                        .any(|choice| choice.version_id == version_id)
                {
                    return notify("That conflict version is no longer available.".to_string());
                }
                let Some(choice) = dispute
                    .choices
                    .iter()
                    .find(|choice| choice.version_id == version_id)
                    .cloned()
                else {
                    return notify("That conflict version is no longer available.".to_string());
                };
                let Some(expense) = choice.expense else {
                    return notify(
                        "That version deletes the expense. Use Delete expense.".to_string(),
                    );
                };
                if expense.id != expense_id || expense.ledger_id != dispute.ledger_id {
                    model.session.error =
                        Some("That conflict version is no longer valid.".to_string());
                    return render::render();
                }
                if let Err(message) = validation::validate_expense(model, &expense) {
                    model.session.error = Some(message);
                    return render::render();
                }
                // INTERIM: durable expense.resolved with all reviewed IDs comes
                // with sync. The ordinary update is saved now, but the dispute
                // stays open until this exact change ID is acknowledged.
                clear_current_target_revalidation(model, expense_id);
                let payload = DomainEvent::ExpenseUpdated {
                    expense_id,
                    expense: expense.clone(),
                };
                model.session.screen = Screen::Dispute;
                domain_change_with_id(
                    model,
                    vec![payload],
                    |m| clear_settlement_plans(m),
                    Some(DeferredAction::Resolve {
                        dispute,
                        picked_version_id: Some(version_id),
                        kind: ResolveKind::Keep,
                    }),
                )
                .0
            }
            Event::ResolveDeleteExpense { expense_id } => {
                let Some(dispute) = current_dispute(model, expense_id) else {
                    return notify("No conflict is open for this expense.".to_string());
                };
                if target_revalidation_required(model, expense_id)
                    && !expense_target_available(model, dispute.ledger_id, expense_id)
                {
                    return reject_expense_target(model, expense_id);
                }
                // Delete never requires a pick. The current choice IDs are
                // captured in DeferredResolve and checked again at ack, so a
                // version set changed while saving still cannot be resolved.
                let picked = dispute.picked;
                clear_current_target_revalidation(model, expense_id);
                let payload = DomainEvent::ExpenseDeleted { expense_id };
                model.session.screen = Screen::Dispute;
                domain_change_with_id(
                    model,
                    vec![payload],
                    |m| clear_settlement_plans(m),
                    Some(DeferredAction::Resolve {
                        dispute,
                        picked_version_id: picked,
                        kind: ResolveKind::Delete,
                    }),
                )
                .0
            }
        }
    }

    fn view(&self, model: &Self::Model) -> Self::ViewModel {
        view::build(model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crux_core::Core;

    /// Test shell that acknowledges successful persists immediately, like the
    /// real shell. Failure/ack tests use process_event_raw to control timing.
    struct TestCore(Core<BorrowChecker>);

    impl TestCore {
        fn view(&self) -> ViewModel {
            self.0.view()
        }

        fn process_event(&self, event: Event) -> Vec<Effect> {
            let effects = self.0.process_event(event);
            let successes: Vec<(Uuid, u64, u64)> = effects
                .iter()
                .filter_map(|effect| match effect {
                    Effect::Persist(operation) => Some((
                        operation.operation.change_id,
                        operation.operation.model.version,
                        operation.operation.attempt_id,
                    )),
                    _ => None,
                })
                .collect();
            for (change_id, version, attempt_id) in successes {
                self.0.process_event(Event::SaveSucceeded {
                    change_id,
                    version,
                    attempt_id,
                });
            }
            effects
        }

        fn process_event_raw(&self, event: Event) -> Vec<Effect> {
            self.0.process_event(event)
        }
    }

    fn core() -> TestCore {
        TestCore(Core::new())
    }

    fn current_attempt(core: &TestCore, operation: &PersistOperation) -> u64 {
        core.view().save_attempt_id.unwrap_or(operation.attempt_id)
    }

    fn assert_same_frozen_change(actual: &PersistOperation, expected: &PersistOperation) {
        assert_eq!(actual.change_id, expected.change_id);
        assert_eq!(actual.expected_version, expected.expected_version);
        assert_eq!(actual.model, expected.model);
        assert_eq!(actual.events, expected.events);
        assert_eq!(actual.staging, expected.staging);
    }

    fn save_succeeded(core: &TestCore, operation: &PersistOperation) -> Event {
        Event::SaveSucceeded {
            change_id: operation.change_id,
            version: operation.model.version,
            attempt_id: current_attempt(core, operation),
        }
    }

    fn save_failed(core: &TestCore, operation: &PersistOperation) -> Event {
        Event::SaveFailed {
            operation: operation.clone(),
            failure: SaveFailure::Corrupt,
            attempt_id: current_attempt(core, operation),
        }
    }

    fn save_unknown(core: &TestCore, operation: &PersistOperation) -> Event {
        Event::SaveUnknown {
            operation: operation.clone(),
            attempt_id: current_attempt(core, operation),
        }
    }

    fn outcome_checked(
        core: &TestCore,
        change_id: Uuid,
        outcome: SaveOutcome,
        storage_version: u64,
    ) -> Event {
        Event::SaveOutcomeChecked {
            change_id,
            outcome,
            storage_version,
            attempt_id: core.view().save_attempt_id.expect("lookup in flight"),
        }
    }

    fn outcome_check_failed(core: &TestCore, change_id: Uuid) -> Event {
        Event::SaveOutcomeCheckFailed {
            change_id,
            attempt_id: core.view().save_attempt_id.expect("lookup in flight"),
        }
    }

    fn reconcile_failed(core: &TestCore, change_id: Uuid) -> Event {
        Event::ReconcileFailed {
            change_id,
            attempt_id: core.view().save_attempt_id.expect("reload in flight"),
        }
    }

    fn reconciled(core: &TestCore, model: Model) -> Event {
        Event::Reconciled(
            Box::new(model),
            core.view().save_attempt_id.expect("reload in flight"),
        )
    }

    fn entity_id(core: &TestCore, name: &str) -> Uuid {
        core.view()
            .entities
            .iter()
            .find(|entity| entity.display_name == name)
            .unwrap()
            .id
    }

    /// Set up Ana + Bo and a ledger with both, returning the core.
    fn setup_two_entities() -> TestCore {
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

    fn setup_three_entities() -> TestCore {
        let core = setup_two_entities();
        core.process_event(Event::AddEntity {
            display_name: "Cleo".to_string(),
        });
        let cleo = entity_id(&core, "Cleo");
        let ledger_id = core.view().ledgers[0].id;
        core.process_event(Event::AddLedgerParticipant {
            ledger_id,
            entity_id: cleo,
        });
        core
    }

    /// Rebuild raw draft input from the editor VM. This is test/setup plumbing,
    /// not a frontend path: frontends send raw edit events and never parse
    /// formatted preview text back into values.
    fn draft_from_vm(vm: &EditorVm) -> ExpenseDraft {
        ExpenseDraft {
            description: vm.description.clone(),
            amount_text: vm.amount_text.clone(),
            currency: vm.currency.clone(),
            datetime_text: vm.datetime_text.clone(),
            paid_by: vm.paid_by,
            split_mode: vm.split_mode,
            split_among: vm
                .equal_participants
                .iter()
                .filter(|participant| participant.checked)
                .map(|participant| participant.id)
                .collect(),
            custom: vm
                .custom_shares
                .iter()
                .map(|share| CustomShareDraft {
                    entity_id: share.entity_id,
                    input: share.input.clone(),
                })
                .collect(),
            error: vm.error.clone(),
        }
    }

    fn persist_effects(core: &TestCore, event: Event) -> Vec<PersistOperation> {
        core.process_event(event)
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Persist(operation) => Some(operation.operation),
                _ => None,
            })
            .collect()
    }

    fn persist_operations(effects: Vec<Effect>) -> Vec<PersistOperation> {
        effects
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Persist(operation) => Some(operation.operation),
                _ => None,
            })
            .collect()
    }

    fn lookup_operations(effects: Vec<Effect>) -> Vec<LookupChangeOperation> {
        effects
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::LookupChange(operation) => Some(operation.operation),
                _ => None,
            })
            .collect()
    }

    fn reload_operations(effects: Vec<Effect>) -> Vec<ReloadModelOperation> {
        effects
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::ReloadModel(operation) => Some(operation.operation),
                _ => None,
            })
            .collect()
    }

    fn receive_history(core: &TestCore, entries: Vec<EventEnvelope>) {
        let generation = core
            .process_event_raw(Event::LoadHistory)
            .into_iter()
            .find_map(|effect| match effect {
                Effect::ReadHistory(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .expect("history read while idle");
        core.process_event_raw(Event::HistoryLoaded {
            generation,
            entries,
        });
    }

    fn raw_persist_effects(core: &TestCore, event: Event) -> Vec<PersistOperation> {
        persist_operations(core.process_event_raw(event))
    }

    fn raw_lookup_effects(core: &TestCore, event: Event) -> Vec<LookupChangeOperation> {
        lookup_operations(core.process_event_raw(event))
    }

    fn add_expense_description(
        core: &TestCore,
        description: &str,
        amount: &str,
    ) -> PersistOperation {
        core.process_event(Event::OpenExpenseForm(None));
        let mut draft = draft_from_vm(&core.view().editor);
        draft.description = description.to_string();
        draft.amount_text = amount.to_string();
        core.process_event(Event::UpdateDraft(draft));
        persist_effects(core, Event::SubmitExpense)
            .into_iter()
            .next()
            .expect("valid expense persists")
    }

    fn add_expense(core: &TestCore, amount: &str) -> PersistOperation {
        add_expense_description(core, "", amount)
    }

    fn manual_dispute(expense: &Expense, author: Uuid, version_id: Uuid) -> Dispute {
        Dispute {
            expense_id: expense.id,
            ledger_id: expense.ledger_id,
            picked: None,
            choices: vec![
                DisputeChoice {
                    version_id,
                    author,
                    at: expense.datetime,
                    expense: Some(expense.clone()),
                },
                DisputeChoice {
                    version_id: Uuid::new_v4(),
                    author,
                    at: expense.datetime,
                    expense: None,
                },
            ],
        }
    }

    fn custom_input(vm: &EditorVm, entity_id: Uuid) -> &str {
        vm.custom_shares
            .iter()
            .find(|share| share.entity_id == entity_id)
            .map(|share| share.input.as_str())
            .unwrap()
    }

    fn participant_checked(vm: &EditorVm, entity_id: Uuid) -> bool {
        vm.equal_participants
            .iter()
            .find(|participant| participant.id == entity_id)
            .map(|participant| participant.checked)
            .unwrap()
    }

    #[test]
    fn payer_can_be_switched_to_another_participant() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SelectEntity(ana));
        core.process_event(Event::OpenExpenseForm(None));
        assert_eq!(core.view().editor.paid_by, Some(ana));
        core.process_event(Event::SetDraftPayer(Some(bo)));
        let mut draft = draft_from_vm(&core.view().editor);
        draft.amount_text = "12".to_string();
        core.process_event(Event::UpdateDraft(draft));
        core.process_event(Event::SubmitExpense);
        let vm = core.view();
        let group = vm.group.unwrap();
        assert_eq!(group.expenses.len(), 1);
        assert_eq!(group.expenses[0].meta, "Bo paid · split equally");
    }

    #[test]
    fn participant_added_after_first_form_open_shows_up_on_reopen() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::SelectEntity(ana));
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::Navigate(Screen::GroupDetail));
        core.process_event(Event::AddEntity {
            display_name: "Cleo".into(),
        });
        let cleo = entity_id(&core, "Cleo");
        let ledger_id = core.view().ledgers[0].id;
        core.process_event(Event::AddLedgerParticipant {
            ledger_id,
            entity_id: cleo,
        });
        core.process_event(Event::OpenExpenseForm(None));
        let vm = core.view();
        let names: Vec<String> = vm
            .editor
            .equal_participants
            .iter()
            .map(|participant| participant.display_name.clone())
            .collect();
        assert!(names.iter().any(|name| name == "Cleo"));
        assert!(
            vm.editor
                .payer_options
                .iter()
                .any(|participant| participant.id == cleo)
        );
        core.process_event(Event::SetDraftPayer(Some(cleo)));
        assert_eq!(core.view().editor.paid_by, Some(cleo));
    }

    #[test]
    fn shared_case_has_spec_shaped_rows_header_and_balances() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SelectEntity(ana));
        let created = add_expense_description(&core, "Lunch", "12");
        let expense = &created.model.expenses[0];

        let vm = core.view();
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert_eq!(vm.nav, Some(domain::NavTab::Groups));
        assert_eq!(vm.pending, 0);
        let group = vm.group.as_ref().unwrap();
        assert_eq!(group.header.kind, HeaderKind::Owed);
        assert_eq!(group.header.text, "You are owed 6.00 EUR");
        assert_eq!(group.expenses.len(), 1);
        let row = &group.expenses[0];
        assert_eq!(row.date_text, expense.datetime.format("%b %-d").to_string());
        assert_eq!(row.description, "Lunch");
        assert_eq!(row.meta, "Ana paid · split equally");
        assert_eq!(row.total_text, "12.00 EUR");
        let share = row.your_share.as_ref().unwrap();
        assert_eq!(share.kind, YourShareKind::Lent);
        assert_eq!(share.text, "you lent 6.00 EUR");
        let balances: Vec<(&str, &str)> = group
            .balances
            .iter()
            .map(|balance| (balance.name.as_str(), balance.amount_text.as_str()))
            .collect();
        assert!(balances.contains(&("Ana", "+6.00 EUR")));
        assert!(balances.contains(&("Bo", "-6.00 EUR")));
        assert_eq!(group.participants[0].color_index, avatar_color_index("Ana"));
        assert_eq!(avatar_color_index("Ana"), 5);
        assert_eq!(avatar_color_index("Bo"), 6);

        core.process_event(Event::SelectEntity(bo));
        let vm = core.view();
        let group = vm.group.as_ref().unwrap();
        assert_eq!(group.header.text, "You owe 6.00 EUR");
        let share = group.expenses[0].your_share.as_ref().unwrap();
        assert_eq!(share.kind, YourShareKind::Owe);
        assert_eq!(share.text, "you owe 6.00 EUR");

        // One last-event index entry per record: 2 entities + ledger + expense.
        let persists = persist_effects(&core, Event::SelectEntity(ana));
        let model = &persists.last().unwrap().model;
        assert_eq!(model.last_event.len(), 4);
        assert!(model.last_event.contains_key(&expense.id));
    }

    #[test]
    fn replay_of_persisted_envelopes_rebuilds_the_domain_model() {
        let core = core();
        let mut history: Vec<EventEnvelope> = Vec::new();
        let mut last_model: Option<Model> = None;
        macro_rules! drive {
            ($event:expr) => {{
                for op in persist_effects(&core, $event) {
                    history.extend(op.events.iter().cloned());
                    last_model = Some(op.model.clone());
                }
            }};
        }
        drive!(Event::AddEntity {
            display_name: "Ana".to_string(),
        });
        drive!(Event::AddEntity {
            display_name: "Bo".to_string(),
        });
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        drive!(Event::SetNewLedgerName("Trip".to_string()));
        drive!(Event::ToggleNewLedgerParticipant { id: ana, checked: true });
        drive!(Event::ToggleNewLedgerParticipant { id: bo, checked: true });
        drive!(Event::CreateLedger);
        drive!(Event::SelectEntity(ana));
        core.process_event(Event::OpenExpenseForm(None));
        let mut draft = draft_from_vm(&core.view().editor);
        draft.description = "Lunch".to_string();
        draft.amount_text = "12".to_string();
        core.process_event(Event::UpdateDraft(draft));
        drive!(Event::SubmitExpense);

        assert!(history.len() >= 4, "test must exercise several events");
        let live = last_model.expect("at least one persist");
        let replayed = Model::replay(&history);
        assert_eq!(replayed.entities, live.entities);
        assert_eq!(replayed.ledgers, live.ledgers);
        assert_eq!(replayed.expenses, live.expenses);
        assert_eq!(replayed.settlements, live.settlements);
        assert_eq!(replayed.last_event, live.last_event);
    }

    #[test]
    fn switching_ledger_requests_on_demand_load_and_swaps_records() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SelectEntity(ana));
        add_expense(&core, "12");
        let first_ledger = core.view().ledgers[0].id;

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
        assert!(core.view().group.unwrap().expenses.is_empty());

        let effects = core.process_event(Event::SwitchLedger(first_ledger));
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::ReadLedger(_)))
        );
        assert_eq!(core.view().screen, Screen::GroupDetail);

        let expense = Expense {
            id: Uuid::new_v4(),
            ledger_id: first_ledger,
            description: "stored".into(),
            paid_by: ana,
            amount: bigdecimal::BigDecimal::from(12),
            currency: "EUR".into(),
            datetime: Utc::now(),
            splits: vec![domain::Split {
                entity_id: ana,
                kind: SplitKind::Ratio(domain::Ratio::equal_share(1).unwrap()),
            }],
            split_mode: SplitMode::Equal,
        };
        let effects = core.process_event(Event::LedgerLoaded {
            ledger_id: first_ledger,
            generation: 1,
            data: LedgerData {
                expenses: vec![expense],
                settlements: vec![],
            },
        });
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::ReadHistory(_))),
            "history refresh waits for the save acknowledgment"
        );
        assert_eq!(core.view().group.unwrap().expenses.len(), 1);
    }

    #[test]
    fn load_history_requests_storage_and_exposes_activity() {
        let core = setup_two_entities();
        let created = add_expense_description(&core, "Lunch", "12");
        let effects = core.process_event(Event::LoadHistory);
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::ReadHistory(_)))
        );
        receive_history(&core, created.events.clone());
        let vm = core.view();
        assert_eq!(vm.activity.len(), 1);
        assert_eq!(vm.activity[0].verb, "added");
        assert_eq!(vm.activity[0].summary, "Lunch · 12.00 EUR");
        assert_eq!(vm.group.unwrap().activity.len(), 1);
    }

    #[test]
    fn activity_deletion_uses_record_ledger_map_and_last_expense_payload() {
        let core = setup_two_entities();
        let created = add_expense_description(&core, "Lunch", "12");
        let expense_id = created.model.expenses[0].id;
        let deleted = persist_effects(&core, Event::DeleteExpense(expense_id)).remove(0);
        receive_history(
            &core,
            vec![created.events[0].clone(), deleted.events[0].clone()],
        );

        let vm = core.view();
        let activity = &vm.group.unwrap().activity;
        assert_eq!(activity.len(), 2);
        assert_eq!(activity[0].verb, "deleted");
        assert_eq!(activity[0].version, deleted.events[0].id);
        assert_eq!(activity[0].summary, "Lunch · 12.00 EUR");
        assert_eq!(activity[0].text, "Ana · deleted · Lunch · 12.00 EUR");
        assert_eq!(activity[1].verb, "added");
        assert_eq!(activity[1].version, created.events[0].id);
        assert!(!activity[0].pending);
    }

    #[test]
    fn add_entity_rejects_duplicate_names_and_selects_the_first_one() {
        let core = core();
        core.process_event(Event::AddEntity {
            display_name: "Ana".to_string(),
        });
        assert_eq!(core.view().selected_entity, Some(entity_id(&core, "Ana")));
        let effects = core.process_event(Event::AddEntity {
            display_name: "Ana".to_string(),
        });
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Notify(_)))
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().entities.len(), 1);
    }

    #[test]
    fn expense_validation_rejects_bad_amount_and_non_participant_payer() {
        let core = setup_two_entities();
        core.process_event(Event::AddEntity {
            display_name: "Cleo".to_string(),
        });
        let outsider = entity_id(&core, "Cleo");
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::SelectEntity(ana));
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("abc".to_string()));
        let effects = core.process_event(Event::SubmitExpense);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().screen, Screen::Editor);
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("The amount must be a positive number in EUR.")
        );

        core.process_event(Event::SetDraftAmount("5".to_string()));
        core.process_event(Event::SetDraftPayer(Some(outsider)));
        core.process_event(Event::SubmitExpense);
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("Cleo is no longer in this group. Choose another payer.")
        );
        assert!(core.view().group.unwrap().expenses.is_empty());
    }

    #[test]
    fn custom_split_validation_uses_exact_spec_copy() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetDraftAmount("100".to_string()));
        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "20".into(),
        });
        core.process_event(Event::SetCustomShare {
            entity_id: bo,
            input: "1/2".into(),
        });
        core.process_event(Event::SubmitExpense);
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("The ratios add up to 1/2, but must total 1. Adjust them.")
        );
        assert!(
            core.view().editor.can_save,
            "only an empty split disables Save"
        );

        core.process_event(Event::SetCustomShare {
            entity_id: bo,
            input: "70".into(),
        });
        core.process_event(Event::SubmitExpense);
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some(
                "Fixed shares add up to 90.00 EUR, but the total is 100.00 EUR. Make them match exactly."
            )
        );

        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "100".into(),
        });
        core.process_event(Event::SetCustomShare {
            entity_id: bo,
            input: "1/1".into(),
        });
        core.process_event(Event::SubmitExpense);
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("The fixed shares already cover the total. Remove some or leave a remainder.")
        );
        assert!(core.view().group.unwrap().expenses.is_empty());
    }

    #[test]
    fn equal_and_custom_split_mode_survive_persistence() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let equal = add_expense(&core, "12");
        assert_eq!(equal.model.expenses[0].split_mode, SplitMode::Equal);
        let json = serde_json::to_string(&equal.model).unwrap();
        let restored: Model = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.expenses[0].split_mode, SplitMode::Equal);

        let expense_id = equal.model.expenses[0].id;
        core.process_event(Event::OpenExpenseForm(Some(expense_id)));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "6".into(),
        });
        core.process_event(Event::SetCustomShare {
            entity_id: bo,
            input: "6".into(),
        });
        let custom = persist_effects(&core, Event::SubmitExpense).remove(0);
        assert_eq!(custom.model.expenses[0].split_mode, SplitMode::Custom);
        assert!(
            custom.model.expenses[0]
                .splits
                .iter()
                .all(|split| matches!(split.kind, SplitKind::Fixed(_)))
        );
        let json = serde_json::to_string(&custom.model).unwrap();
        let restored: Model = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.expenses[0].split_mode, SplitMode::Custom);
    }

    #[test]
    fn edit_preserves_datetime_when_time_is_unchanged_or_cleared() {
        let core = setup_two_entities();
        let created = add_expense_description(&core, "Lunch", "12");
        let original = created.model.expenses[0].clone();
        core.process_event(Event::OpenExpenseForm(Some(original.id)));
        assert_eq!(
            core.view().editor.datetime_text,
            original.datetime.to_rfc3339()
        );
        core.process_event(Event::SetDraftDatetime(String::new()));
        core.process_event(Event::SetDraftDescription("Updated".into()));
        let updated = persist_effects(&core, Event::SubmitExpense).remove(0);
        assert_eq!(updated.model.expenses[0].datetime, original.datetime);
        assert_eq!(updated.model.expenses[0].description, "Updated");
    }

    #[test]
    fn save_failure_retry_reemits_identical_operation_and_success_clears() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let original = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        core.process_event(save_failed(&core, &original));
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some("Couldn't save locally — the change wasn't saved. Try again.")
        );

        core.process_event(Event::SaveSucceeded {
            change_id: Uuid::new_v4(),
            version: original.model.version,
            attempt_id: original.attempt_id,
        });
        assert!(
            core.view().recovery_message.is_some(),
            "a different ID must not clear Retry"
        );
        let retry = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(retry.len(), 1);
        assert_same_frozen_change(&retry[0], &original);
        assert_ne!(retry[0].attempt_id, original.attempt_id);

        core.process_event(save_succeeded(&core, &original));
        assert_eq!(core.view().recovery_message, None);
        assert!(persist_effects(&core, Event::RetrySave).is_empty());

        core.process_event(save_failed(&core, &original));
        assert_eq!(
            core.view().recovery_message,
            None,
            "late failure after success is ignored"
        );
        assert!(raw_persist_effects(&core, Event::RetrySave).is_empty());
    }

    #[test]
    fn lost_ack_committed_publishes_once_without_another_write() {
        let core = setup_two_entities();
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftDescription("Lunch".into()));
        core.process_event(Event::SetDraftAmount("12".into()));
        let operation = raw_persist_effects(&core, Event::SubmitExpense).remove(0);
        let change_id = operation.change_id;

        core.process_event(save_unknown(&core, &operation));
        assert_eq!(
            core.view().save_state,
            SaveState::CheckingOutcome { change_id }
        );
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(CHECKING_SAVE_OUTCOME)
        );
        let lookups = raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id });
        assert_eq!(lookups.len(), 1);
        assert_eq!(lookups[0].operation, operation);
        assert!(
            raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id }).is_empty(),
            "lookup is single-flight"
        );

        let effects = core.process_event_raw(outcome_checked(
            &core,
            change_id,
            SaveOutcome::Committed,
            operation.model.version,
        ));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert_eq!(core.view().editor.amount_text, "");
        assert_eq!(core.view().recovery_message, None);

        // A duplicate callback cannot publish into a newer editor session.
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("99".into()));
        core.process_event(Event::SaveOutcomeChecked {
            change_id,
            outcome: SaveOutcome::Committed,
            storage_version: operation.model.version,
            attempt_id: lookups[0].attempt_id,
        });
        core.process_event(Event::SaveSucceeded {
            change_id,
            version: operation.model.version,
            attempt_id: operation.attempt_id,
        });
        assert_eq!(core.view().screen, Screen::Editor);
        assert_eq!(core.view().editor.amount_text, "99");
    }

    #[test]
    fn lookup_absent_at_unchanged_version_allows_identical_single_flight_retry() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        let change_id = operation.change_id;
        assert!(operation.events.is_empty(), "session-only change");

        core.process_event(save_unknown(&core, &operation));
        let lookups = raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id });
        assert_eq!(lookups.len(), 1);
        core.process_event(outcome_checked(
            &core,
            change_id,
            SaveOutcome::Absent,
            operation.expected_version,
        ));
        assert_eq!(
            core.view().save_state,
            SaveState::RetryRequired { change_id }
        );
        assert_eq!(core.view().recovery_message.as_deref(), Some(SAVE_ERROR));

        let first = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(first.len(), 1);
        assert_same_frozen_change(&first[0], &operation);
        assert_ne!(first[0].attempt_id, operation.attempt_id);
        assert!(raw_persist_effects(&core, Event::RetrySave).is_empty());
        core.process_event(save_succeeded(&core, &operation));
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(core.view().recovery_message, None);
    }

    #[test]
    fn failed_outcome_check_retries_lookup_not_write_and_survives_dismiss() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        let change_id = operation.change_id;
        core.process_event(save_unknown(&core, &operation));
        assert_eq!(
            raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id }).len(),
            1
        );

        core.process_event(outcome_check_failed(&core, change_id));
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(SAVE_OUTCOME_CHECK_FAILED)
        );
        core.process_event(Event::DismissError);
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(SAVE_OUTCOME_CHECK_FAILED)
        );
        let lookups = raw_lookup_effects(&core, Event::RetrySave);
        assert_eq!(lookups.len(), 1);
        assert_eq!(lookups[0].operation, operation);
        assert!(raw_persist_effects(&core, Event::RetrySave).is_empty());
    }

    #[test]
    fn absent_after_version_advance_reconciles_preserves_draft_and_unblocks_writes() {
        let core = setup_two_entities();
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftDescription("Lunch".into()));
        core.process_event(Event::SetDraftAmount("12".into()));
        let operation = raw_persist_effects(&core, Event::SubmitExpense).remove(0);
        let change_id = operation.change_id;
        let newer_version = operation.model.version + 1;
        core.process_event(save_unknown(&core, &operation));
        assert_eq!(
            raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id }).len(),
            1
        );

        let effects = core.process_event_raw(outcome_checked(
            &core,
            change_id,
            SaveOutcome::Absent,
            newer_version,
        ));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(reload_operations(effects)[0].change_id, change_id);
        assert_eq!(core.view().save_state, SaveState::Reconciling { change_id });
        core.process_event(Event::DismissError);
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(SAVED_DATA_CHANGED)
        );

        core.process_event(reconcile_failed(&core, change_id));
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(REFRESH_SAVE_ERROR)
        );
        let retry = core.process_event_raw(Event::RetrySave);
        assert!(
            !retry
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(reload_operations(retry)[0].change_id, change_id);
        assert!(
            core.process_event_raw(Event::RetrySave)
                .iter()
                .all(|effect| !matches!(effect, Effect::ReloadModel(_))),
            "reload is single-flight"
        );

        let newer_entity = Entity {
            id: Uuid::new_v4(),
            display_name: "Newer".into(),
            removed: false,
        };
        let mut loaded = operation.model.clone();
        loaded.version = newer_version;
        loaded.expenses.clear();
        loaded.settlements.clear();
        loaded.entities.push(newer_entity.clone());
        loaded.session.screen = Screen::GroupDetail;
        loaded.session.editing_expense = None;
        loaded.session.draft = ExpenseDraft::default();
        core.process_event(reconciled(&core, loaded));

        let vm = core.view();
        assert_eq!(vm.save_state, SaveState::Idle);
        assert_eq!(vm.recovery_message.as_deref(), Some(SAVED_DATA_CHANGED));
        assert_eq!(
            vm.recovery_action, None,
            "Idle leaves no stale Retry action"
        );
        assert_eq!(vm.screen, Screen::Editor);
        assert_eq!(vm.editor.description, "Lunch");
        assert_eq!(vm.editor.amount_text, "12");
        assert!(vm.group.unwrap().expenses.is_empty());
        assert!(
            vm.entities
                .iter()
                .any(|entity| entity.id == newer_entity.id)
        );

        let fresh = raw_persist_effects(&core, Event::SubmitExpense);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].expected_version, newer_version);
        assert_ne!(fresh[0].change_id, change_id);
        assert_ne!(fresh[0].events[0].id, operation.events[0].id);
    }

    #[test]
    fn version_mismatch_retires_stale_candidate_after_authoritative_reload() {
        let core = setup_two_entities();
        let operation = raw_persist_effects(
            &core,
            Event::AddEntity {
                display_name: "Cleo".into(),
            },
        )
        .remove(0);
        let change_id = operation.change_id;
        let created_id = operation.model.entities.last().unwrap().id;
        let actual = operation.expected_version + 2;
        let effects = core.process_event_raw(Event::SaveFailed {
            operation: operation.clone(),
            failure: SaveFailure::VersionMismatch {
                expected: operation.expected_version,
                actual,
            },
            attempt_id: operation.attempt_id,
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(reload_operations(effects)[0].change_id, change_id);

        let mut loaded = operation.model.clone();
        loaded.version = actual;
        loaded.entities.retain(|entity| entity.id != created_id);
        core.process_event(reconciled(&core, loaded));
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(SAVED_DATA_CHANGED)
        );
        assert!(
            !core
                .view()
                .entities
                .iter()
                .any(|entity| entity.id == created_id)
        );

        let fresh = raw_persist_effects(
            &core,
            Event::AddEntity {
                display_name: "Dana".into(),
            },
        );
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].expected_version, actual);
        assert_ne!(fresh[0].change_id, change_id);
    }

    #[test]
    fn dismiss_error_keeps_confirmed_and_unknown_recovery() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        let change_id = operation.change_id;
        core.process_event(save_failed(&core, &operation));
        core.process_event(Event::DismissError);
        assert_eq!(
            core.view().save_state,
            SaveState::RetryRequired { change_id }
        );
        assert_eq!(core.view().recovery_message.as_deref(), Some(SAVE_ERROR));
        let retry = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(retry.len(), 1);
        assert_same_frozen_change(&retry[0], &operation);
        assert_ne!(retry[0].attempt_id, operation.attempt_id);

        core.process_event(save_unknown(&core, &retry[0]));
        core.process_event(Event::DismissError);
        assert_eq!(
            core.view().save_state,
            SaveState::CheckingOutcome { change_id }
        );
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(CHECKING_SAVE_OUTCOME)
        );
    }

    #[test]
    fn cancel_staged_creation_preserves_draft_and_reloads_without_replay() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let authoritative_ledger = core.view().ledgers[0].id;
        core.process_event(Event::SetNewLedgerName("Second".into()));
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: ana,
            checked: true,
        });
        let operation = raw_persist_effects(&core, Event::CreateLedger).remove(0);
        let change_id = operation.change_id;
        let created_id = operation.model.ledgers.last().unwrap().id;
        assert_eq!(operation.staging, SaveStaging::Staged);
        assert!(
            !core
                .view()
                .ledgers
                .iter()
                .any(|ledger| ledger.id == created_id),
            "staged creation must not mutate live committed state"
        );
        assert_eq!(core.view().new_ledger.name, "Second");
        core.process_event(save_failed(&core, &operation));
        assert!(core.view().can_cancel_save);

        let effects = core.process_event_raw(Event::CancelSave);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        let reloads = reload_operations(effects);
        assert_eq!(reloads[0].change_id, change_id);
        assert!(!reloads[0].allow_empty);
        assert_eq!(core.view().save_state, SaveState::Reconciling { change_id });

        let mut loaded = operation.model.clone();
        loaded.version = operation.expected_version;
        loaded.ledgers.retain(|ledger| ledger.id != created_id);
        loaded.session.current_ledger = Some(authoritative_ledger);
        loaded.session.new_ledger = NewLedgerDraft::default();
        core.process_event(reconciled(&core, loaded));
        let vm = core.view();
        assert_eq!(vm.save_state, SaveState::Idle);
        assert_eq!(vm.recovery_message, None);
        assert_eq!(vm.recovery_action, None);
        assert!(!vm.can_cancel_save);
        assert!(!vm.ledgers.iter().any(|ledger| ledger.id == created_id));
        assert_eq!(vm.new_ledger.name, "Second");
        assert!(
            vm.new_ledger
                .participants
                .iter()
                .any(|participant| { participant.id == ana && participant.checked })
        );

        let fresh = raw_persist_effects(&core, Event::CreateLedger);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].expected_version, operation.expected_version);
        assert_ne!(fresh[0].change_id, change_id);
        assert_eq!(fresh[0].staging, SaveStaging::Staged);
    }

    #[test]
    fn cancel_legacy_optimistic_save_is_not_exposed_or_accepted() {
        let core = setup_two_entities();
        let operation = raw_persist_effects(
            &core,
            Event::AddEntity {
                display_name: "Cleo".into(),
            },
        )
        .remove(0);
        let change_id = operation.change_id;
        assert_eq!(operation.staging, SaveStaging::LegacyOptimistic);
        core.process_event(save_failed(&core, &operation));
        assert!(!core.view().can_cancel_save);

        let effects = core.process_event_raw(Event::CancelSave);
        assert!(reload_operations(effects).is_empty());
        assert_eq!(
            core.view().save_state,
            SaveState::RetryRequired { change_id }
        );
        assert!(
            core.view()
                .entities
                .iter()
                .any(|entity| entity.display_name == "Cleo"),
            "legacy optimistic state is not silently rolled back"
        );
    }

    #[test]
    fn verified_commit_with_newer_version_reloads_before_publishing() {
        let core = setup_two_entities();
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftDescription("Lunch".into()));
        core.process_event(Event::SetDraftAmount("12".into()));
        let operation = raw_persist_effects(&core, Event::SubmitExpense).remove(0);
        let change_id = operation.change_id;
        let newer_version = operation.model.version + 1;
        core.process_event(save_unknown(&core, &operation));
        assert_eq!(
            raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id }).len(),
            1
        );
        let effects = core.process_event_raw(outcome_checked(
            &core,
            change_id,
            SaveOutcome::Committed,
            newer_version,
        ));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(reload_operations(effects)[0].change_id, change_id);

        let newer_entity = Entity {
            id: Uuid::new_v4(),
            display_name: "Newer".into(),
            removed: false,
        };
        let mut loaded = operation.model.clone();
        loaded.version = newer_version;
        loaded.entities.push(newer_entity.clone());
        let effects = core.process_event_raw(reconciled(&core, loaded));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        let vm = core.view();
        assert_eq!(vm.save_state, SaveState::Idle);
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert_eq!(vm.editor.amount_text, "");
        assert_eq!(vm.recovery_message, None);
        assert_eq!(vm.group.unwrap().expenses.len(), 1);
        assert!(
            vm.entities
                .iter()
                .any(|entity| entity.id == newer_entity.id)
        );
    }

    #[test]
    fn stale_absent_lookup_cannot_affect_later_attempt_or_authorize_retry_or_cancel() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::SetNewLedgerName("Second".into()));
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: ana,
            checked: true,
        });
        let operation = raw_persist_effects(&core, Event::CreateLedger).remove(0);
        let change_id = operation.change_id;

        core.process_event(save_unknown(&core, &operation));
        let lookup_a = raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id }).remove(0);
        core.process_event(Event::SaveOutcomeChecked {
            change_id,
            outcome: SaveOutcome::Absent,
            storage_version: operation.expected_version,
            attempt_id: lookup_a.attempt_id,
        });
        assert_eq!(
            core.view().save_state,
            SaveState::RetryRequired { change_id }
        );

        let retry = raw_persist_effects(&core, Event::RetrySave).remove(0);
        assert_same_frozen_change(&retry, &operation);
        assert_ne!(retry.attempt_id, operation.attempt_id);
        core.process_event(save_unknown(&core, &retry));
        let lookup_b = raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id }).remove(0);
        assert_ne!(lookup_b.attempt_id, lookup_a.attempt_id);

        // Delayed result from lookup A must be inert while lookup B is live.
        let effects = core.process_event_raw(Event::SaveOutcomeChecked {
            change_id,
            outcome: SaveOutcome::Absent,
            storage_version: operation.expected_version,
            attempt_id: lookup_a.attempt_id,
        });
        assert!(persist_operations(effects).is_empty());
        assert_eq!(
            core.view().save_state,
            SaveState::CheckingOutcome { change_id }
        );
        assert_eq!(core.view().save_attempt_id, Some(lookup_b.attempt_id));
        assert_eq!(core.view().recovery_action, None);
        assert!(!core.view().can_cancel_save);
        assert!(raw_persist_effects(&core, Event::RetrySave).is_empty());
        let cancel = core.process_event_raw(Event::CancelSave);
        assert!(reload_operations(cancel).is_empty());
        assert_eq!(
            core.view().save_state,
            SaveState::CheckingOutcome { change_id }
        );

        core.process_event(Event::SaveOutcomeChecked {
            change_id,
            outcome: SaveOutcome::Committed,
            storage_version: retry.model.version,
            attempt_id: lookup_b.attempt_id,
        });
        assert_eq!(core.view().save_state, SaveState::Idle);
    }

    #[test]
    fn duplicate_reconciled_response_cannot_clobber_newer_draft_or_save() {
        let core = setup_two_entities();
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftDescription("Lunch".into()));
        core.process_event(Event::SetDraftAmount("12".into()));
        let operation = raw_persist_effects(&core, Event::SubmitExpense).remove(0);
        let change_id = operation.change_id;
        let newer_version = operation.model.version + 1;
        core.process_event(save_unknown(&core, &operation));
        raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id });
        let effects = core.process_event_raw(outcome_checked(
            &core,
            change_id,
            SaveOutcome::Committed,
            newer_version,
        ));
        let reload = reload_operations(effects).remove(0);
        let mut loaded = operation.model.clone();
        loaded.version = newer_version;
        core.process_event(Event::Reconciled(
            Box::new(loaded.clone()),
            reload.attempt_id,
        ));
        assert_eq!(core.view().save_state, SaveState::Idle);

        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("99".into()));
        core.process_event(Event::Reconciled(
            Box::new(loaded.clone()),
            reload.attempt_id,
        ));
        assert_eq!(core.view().editor.amount_text, "99");

        let newer_save = raw_persist_effects(&core, Event::SubmitExpense).remove(0);
        assert!(newer_save.attempt_id > reload.attempt_id);
        core.process_event(Event::Reconciled(Box::new(loaded), reload.attempt_id));
        assert_eq!(
            core.view().save_state,
            SaveState::Saving {
                change_id: newer_save.change_id
            }
        );
        assert_eq!(core.view().save_attempt_id, Some(newer_save.attempt_id));
        assert_eq!(core.view().editor.amount_text, "99");
        core.process_event(save_succeeded(&core, &newer_save));
        assert_eq!(core.view().save_state, SaveState::Idle);
    }

    #[test]
    fn startup_model_loaded_cannot_replace_active_unknown_recovery() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        let change_id = operation.change_id;
        core.process_event(save_unknown(&core, &operation));

        let effects = core.process_event_raw(Event::ModelLoaded(Box::default()));
        assert!(
            effects
                .iter()
                .all(|effect| !matches!(effect, Effect::ReadHistory(_)))
        );
        assert_eq!(
            core.view().save_state,
            SaveState::CheckingOutcome { change_id }
        );
        assert_eq!(core.view().entities.len(), 2);
        assert_eq!(core.view().selected_entity, Some(ana));
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(CHECKING_SAVE_OUTCOME)
        );
        assert_eq!(
            raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id }).len(),
            1,
            "the original recovery remains actionable"
        );
    }

    #[test]
    fn regressed_reconciled_version_fails_refresh_and_retry_only_rereads() {
        let core = setup_two_entities();
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftDescription("Lunch".into()));
        core.process_event(Event::SetDraftAmount("12".into()));
        let operation = raw_persist_effects(&core, Event::SubmitExpense).remove(0);
        let change_id = operation.change_id;
        let newer_version = operation.model.version + 1;
        core.process_event(save_unknown(&core, &operation));
        raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id });
        let effects = core.process_event_raw(outcome_checked(
            &core,
            change_id,
            SaveOutcome::Committed,
            newer_version,
        ));
        let reload = reload_operations(effects).remove(0);

        let mut regressed = operation.model.clone();
        regressed.version = newer_version - 1;
        let effects =
            core.process_event_raw(Event::Reconciled(Box::new(regressed), reload.attempt_id));
        assert!(persist_operations(effects).is_empty());
        assert_eq!(core.view().save_state, SaveState::Reconciling { change_id });
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(REFRESH_SAVE_ERROR)
        );
        assert_eq!(
            core.view().recovery_action,
            Some(crate::RecoveryAction::ReloadModel)
        );
        assert_eq!(core.view().screen, Screen::Editor);
        assert_eq!(core.view().editor.amount_text, "12");
        assert_eq!(core.view().save_attempt_id, None);

        let retry = core.process_event_raw(Event::RetrySave);
        assert!(
            !retry
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        let retry_reload = reload_operations(retry).remove(0);
        assert_ne!(retry_reload.attempt_id, reload.attempt_id);

        let mut loaded = operation.model.clone();
        loaded.version = newer_version;
        core.process_event(Event::Reconciled(Box::new(loaded), retry_reload.attempt_id));
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(core.view().screen, Screen::GroupDetail);
    }

    #[test]
    fn first_ever_staged_cancel_allows_empty_authoritative_model() {
        let entity = Entity {
            id: Uuid::new_v4(),
            display_name: "Ana".into(),
            removed: false,
        };
        let entity_id = entity.id;
        let mut model = Model::default();
        model.entities.push(entity);
        model.session.selected_entity = Some(entity_id);
        model.set_authoritative_version(0);
        let core = TestCore(Core::new_with(BorrowChecker, model));
        core.process_event(Event::SetNewLedgerName("First".into()));
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: entity_id,
            checked: true,
        });
        let operation = raw_persist_effects(&core, Event::CreateLedger).remove(0);
        assert_eq!(operation.expected_version, 0);
        assert_eq!(operation.staging, SaveStaging::Staged);
        core.process_event(save_failed(&core, &operation));

        let effects = core.process_event_raw(Event::CancelSave);
        let reload = reload_operations(effects).remove(0);
        assert!(reload.allow_empty);
        // This is the shell's legitimate None -> empty hydration path.
        core.process_event(reconciled(&core, Model::default()));
        let vm = core.view();
        assert_eq!(vm.save_state, SaveState::Idle);
        assert_eq!(vm.recovery_message, None);
        assert!(vm.ledgers.is_empty());
        assert_eq!(vm.new_ledger.name, "First");
        assert!(
            vm.new_ledger
                .participants
                .iter()
                .any(|participant| { participant.id == entity_id && participant.checked })
        );
    }

    #[test]
    fn reconciled_delete_rejects_edit_submit_and_retains_input() {
        let core = setup_two_entities();
        let created = add_expense_description(&core, "Lunch", "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::OpenExpenseForm(Some(expense_id)));
        core.process_event(Event::SetDraftDescription("Edited".into()));
        let operation = raw_persist_effects(&core, Event::SubmitExpense).remove(0);
        let change_id = operation.change_id;
        let newer_version = operation.model.version + 1;
        core.process_event(save_unknown(&core, &operation));
        raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id });
        let effects = core.process_event_raw(outcome_checked(
            &core,
            change_id,
            SaveOutcome::Absent,
            newer_version,
        ));
        let reload = reload_operations(effects).remove(0);

        let mut loaded = operation.model.clone();
        loaded.version = newer_version;
        loaded.expenses.clear();
        loaded.session.draft = ExpenseDraft::default();
        core.process_event(Event::Reconciled(Box::new(loaded), reload.attempt_id));
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert!(core.view().group.unwrap().expenses.is_empty());
        assert_eq!(core.view().editor.description, "Edited");

        let effects = core.process_event_raw(Event::SubmitExpense);
        assert!(persist_operations(effects).is_empty());
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(EXPENSE_CHANGED)
        );
        assert_eq!(core.view().recovery_action, None);
        assert_eq!(core.view().screen, Screen::Editor);
        assert_eq!(core.view().editor.description, "Edited");
        assert_eq!(core.view().editor.amount_text, "12");

        let effects = core.process_event_raw(Event::DeleteExpense(expense_id));
        assert!(persist_operations(effects).is_empty());
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(EXPENSE_CHANGED)
        );
    }

    #[test]
    fn revalidation_clear_is_scoped_by_record_and_attempt() {
        let x = Uuid::new_v4();
        let y = Uuid::new_v4();
        let mut model = Model::default();
        mark_target_revalidation(&mut model, BTreeSet::from([x, y]), 7);
        mark_target_revalidation(&mut model, BTreeSet::from([x]), 8);

        clear_target_revalidation(&mut model, y, 7);
        assert!(!target_revalidation_required(&model, y));
        assert!(target_revalidation_required(&model, x));

        clear_target_revalidation(&mut model, x, 7);
        assert!(
            target_revalidation_required(&model, x),
            "an older clear must not remove a newer attempt's marker"
        );
        clear_target_revalidation(&mut model, x, 8);
        assert!(!target_revalidation_required(&model, x));
    }

    #[test]
    fn opening_another_editor_does_not_clear_stale_record_revalidation() {
        let core = setup_two_entities();
        let x_operation = add_expense_description(&core, "X", "10");
        let x_id = x_operation.model.expenses[0].id;
        let y_operation = add_expense_description(&core, "Y", "20");
        let y_id = y_operation
            .model
            .expenses
            .iter()
            .find(|expense| expense.description == "Y")
            .unwrap()
            .id;

        core.process_event(Event::InjectTestDispute);
        let review = core.view().dispute_review.unwrap();
        assert_eq!(review.expense_id, x_id);
        let version_id = review.choices[1].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id: x_id,
            version_id,
        });

        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        let change_id = operation.change_id;
        let newer_version = operation.model.version + 1;
        core.process_event(save_unknown(&core, &operation));
        raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id });
        let effects = core.process_event_raw(outcome_checked(
            &core,
            change_id,
            SaveOutcome::Absent,
            newer_version,
        ));
        let reload = reload_operations(effects).remove(0);
        let mut loaded = operation.model.clone();
        loaded.version = newer_version;
        loaded.expenses.retain(|expense| expense.id != x_id);
        core.process_event(Event::Reconciled(Box::new(loaded), reload.attempt_id));
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(core.view().group.unwrap().expenses.len(), 1);

        core.process_event(Event::OpenExpenseForm(Some(y_id)));
        assert_eq!(core.view().editor.editing, Some(y_id));
        let effects = core.process_event_raw(Event::ResolveKeepVersion {
            expense_id: x_id,
            version_id,
        });
        assert!(persist_operations(effects).is_empty());
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(EXPENSE_CHANGED)
        );
        assert!(
            core.view()
                .group
                .unwrap()
                .expenses
                .iter()
                .all(|expense| expense.id != x_id)
        );
        assert_eq!(core.view().editor.editing, Some(y_id));

        let effects = core.process_event_raw(Event::ResolveDeleteExpense { expense_id: x_id });
        assert!(persist_operations(effects).is_empty());
        assert!(
            core.view()
                .group
                .unwrap()
                .expenses
                .iter()
                .all(|expense| expense.id != x_id)
        );
    }

    #[test]
    fn retry_ledger_load_respects_write_gate_before_and_after_save_resolution() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let first = core.view().ledgers[0].id;
        core.process_event(Event::SetNewLedgerName("Second".into()));
        for id in [ana, bo] {
            core.process_event(Event::ToggleNewLedgerParticipant { id, checked: true });
        }
        core.process_event(Event::CreateLedger);

        let effects = core.process_event_raw(Event::SwitchLedger(first));
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadLedger(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        core.process_event(Event::LedgerLoadFailed {
            ledger_id: first,
            generation,
        });
        assert_eq!(core.view().ledger_load_error.unwrap().ledger_id, first);

        let operation = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        let effects = core.process_event_raw(Event::RetryLedgerLoad);
        assert!(
            effects
                .iter()
                .all(|effect| !matches!(effect, Effect::ReadLedger(_)))
        );
        assert!(!core.view().loading_ledger);
        assert_eq!(core.view().recovery_message.as_deref(), Some(SAVE_ERROR));

        core.process_event(save_succeeded(&core, &operation));
        let effects = core.process_event_raw(Event::RetryLedgerLoad);
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::ReadLedger(_)))
        );
        assert!(core.view().loading_ledger);
        assert_eq!(
            core.view()
                .ledgers
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            core.view().ledgers[1].id,
            "the last good ledger remains until the read succeeds"
        );
    }

    #[test]
    fn committed_different_enters_integrity_state_and_allows_only_reload() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        let change_id = operation.change_id;
        let effects = core.process_event_raw(Event::SaveFailed {
            operation: operation.clone(),
            failure: SaveFailure::IntegrityError { change_id },
            attempt_id: operation.attempt_id,
        });
        assert!(persist_operations(effects).is_empty());
        assert_eq!(
            core.view().save_state,
            SaveState::IntegrityError { change_id }
        );
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(SAVE_INTEGRITY_ERROR)
        );
        assert_eq!(
            core.view().recovery_action,
            Some(crate::RecoveryAction::ReloadModel)
        );
        assert!(!core.view().can_cancel_save);

        let effects = core.process_event_raw(Event::RetrySave);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        let reload = reload_operations(effects).remove(0);
        assert_eq!(reload.change_id, change_id);
        assert_eq!(core.view().save_state, SaveState::Reconciling { change_id });

        // A duplicate integrity response cannot change the newer reload phase.
        core.process_event(Event::SaveFailed {
            operation: operation.clone(),
            failure: SaveFailure::IntegrityError { change_id },
            attempt_id: operation.attempt_id,
        });
        assert_eq!(core.view().save_state, SaveState::Reconciling { change_id });

        let mut loaded = operation.model.clone();
        loaded.version = operation.expected_version;
        core.process_event(Event::Reconciled(Box::new(loaded), reload.attempt_id));
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(SAVE_INTEGRITY_ERROR)
        );
        assert_eq!(core.view().recovery_action, None);
    }

    #[test]
    fn recovery_projection_is_independent_and_idle_has_no_retry_action() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::InjectTestDispute);
        core.process_event(Event::OpenSettle);
        let generic_error = core.view().error.clone();
        assert!(generic_error.is_some());

        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        core.process_event(save_failed(&core, &operation));
        let vm = core.view();
        assert_eq!(vm.error, generic_error);
        assert_eq!(vm.recovery_message.as_deref(), Some(SAVE_ERROR));
        assert_eq!(vm.recovery_action, Some(crate::RecoveryAction::RetrySave));

        let retry = raw_persist_effects(&core, Event::RetrySave);
        core.process_event(save_succeeded(&core, &retry[0]));
        let vm = core.view();
        assert_eq!(vm.save_state, SaveState::Idle);
        assert_eq!(vm.error, generic_error);
        assert_eq!(vm.recovery_message, None);
        assert_eq!(vm.recovery_action, None);
        assert!(!vm.can_cancel_save);
    }

    #[test]
    fn staged_reconciled_publish_preserves_newer_authoritative_state() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::SetNewLedgerName("Candidate".into()));
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: ana,
            checked: true,
        });
        let operation = raw_persist_effects(&core, Event::CreateLedger).remove(0);
        let change_id = operation.change_id;
        let created_id = operation.model.ledgers.last().unwrap().id;
        let newer_version = operation.model.version + 1;
        assert!(
            !core
                .view()
                .ledgers
                .iter()
                .any(|ledger| ledger.id == created_id)
        );

        core.process_event(save_unknown(&core, &operation));
        raw_lookup_effects(&core, Event::CheckSaveOutcome { change_id });
        let effects = core.process_event_raw(outcome_checked(
            &core,
            change_id,
            SaveOutcome::Committed,
            newer_version,
        ));
        let reload = reload_operations(effects).remove(0);
        let mut loaded = operation.model.clone();
        loaded.version = newer_version;
        loaded
            .ledgers
            .iter_mut()
            .find(|ledger| ledger.id == created_id)
            .unwrap()
            .display_name = "Authoritative newer name".into();
        core.process_event(Event::Reconciled(Box::new(loaded), reload.attempt_id));

        let vm = core.view();
        assert_eq!(vm.save_state, SaveState::Idle);
        assert_eq!(
            vm.ledgers
                .iter()
                .find(|ledger| ledger.id == created_id)
                .unwrap()
                .display_name,
            "Authoritative newer name",
            "the frozen candidate must not overwrite the newer hydrated model"
        );
    }

    #[test]
    fn disputed_ledger_hides_balances_and_blocks_settle() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        core.process_event(Event::InjectTestDispute);
        let vm = core.view();
        let group = vm.group.as_ref().unwrap();
        assert!(group.disputed);
        assert_eq!(group.header.kind, HeaderKind::Hidden);
        assert_eq!(
            group.header.text,
            "Balances are hidden while a conflict is open"
        );
        assert!(group.balances.is_empty());
        assert!(vm.settle.blocked);

        core.process_event(Event::Navigate(Screen::GroupDetail));
        let effects = core.process_event(Event::OpenSettle);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert_eq!(
            core.view().error.as_deref(),
            Some("Resolve the open conflict before settling up.")
        );
        assert_eq!(created.model.expenses.len(), 1);
    }

    #[test]
    fn edit_and_delete_of_disputed_expense_redirect_to_review() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        core.process_event(Event::Navigate(Screen::GroupDetail));
        core.process_event(Event::OpenExpenseForm(Some(expense_id)));
        assert_eq!(core.view().screen, Screen::Dispute);
        assert_eq!(core.view().dispute_review.unwrap().expense_id, expense_id);
        let effects = core.process_event(Event::DeleteExpense(expense_id));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().screen, Screen::Dispute);
        assert_eq!(core.view().group.unwrap().expenses.len(), 1);
    }

    #[test]
    fn inject_pick_and_resolve_keep_version_lifecycle() {
        let core = setup_two_entities();
        let created = add_expense_description(&core, "Lunch", "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let review = core.view().dispute_review.unwrap();
        assert_eq!(review.expense_id, expense_id);
        assert_eq!(review.choices.len(), 3);
        assert_eq!(review.choices[0].amount_text.as_deref(), Some("12.00 EUR"));
        assert_eq!(review.choices[1].amount_text.as_deref(), Some("12.00 EUR"));
        assert_eq!(review.choices[2].amount_text, None);
        assert_eq!(review.choices[2].summary, "Deleted");
        let version_id = review.choices[1].version_id;

        let effects = core.process_event(Event::ResolveKeepVersion {
            expense_id,
            version_id: Uuid::new_v4(),
        });
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Notify(_)))
        );
        assert_eq!(core.view().disputes.len(), 1);

        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id,
        });
        assert_eq!(core.view().dispute_review.unwrap().picked, Some(version_id));
        let resolved = persist_effects(
            &core,
            Event::ResolveKeepVersion {
                expense_id,
                version_id,
            },
        )
        .remove(0);
        assert_eq!(resolved.events[0].event_type, "expense.updated");
        assert_eq!(
            resolved.model.expenses[0].amount,
            bigdecimal::BigDecimal::from(12)
        );
        assert_eq!(
            resolved.model.expenses[0].description,
            "Lunch (conflicting edit)"
        );
        assert!(resolved.model.session.disputes.is_empty());
        let vm = core.view();
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert!(vm.disputes.is_empty());
        let group = vm.group.unwrap();
        assert!(!group.disputed);
        assert!(!group.balances.is_empty());
        assert_eq!(group.expenses[0].total_text, "12.00 EUR");
    }

    #[test]
    fn inject_and_resolve_delete_lifecycle() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let version_id = core.view().dispute_review.unwrap().choices[2].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id,
        });
        let resolved = persist_effects(&core, Event::ResolveDeleteExpense { expense_id }).remove(0);
        assert_eq!(resolved.events[0].event_type, "expense.deleted");
        assert!(resolved.model.expenses.is_empty());
        assert!(resolved.model.session.disputes.is_empty());
        let vm = core.view();
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert!(vm.disputes.is_empty());
        assert!(vm.group.unwrap().expenses.is_empty());
    }

    #[test]
    fn editor_previews_and_empty_split_hint_are_host_formatted() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("12".into()));
        let vm = core.view();
        assert_eq!(vm.editor.each_text, "6.00 EUR each");
        assert_eq!(vm.editor.assigned_text, "12.00 EUR of 12.00 EUR ✓");
        assert_eq!(vm.editor.bar.len(), 2);
        assert!(vm.editor.can_save);

        for id in [ana, bo] {
            core.process_event(Event::ToggleDraftParticipant { id, checked: false });
        }
        let vm = core.view();
        assert!(!vm.editor.can_save);
        assert_eq!(vm.editor.save_hint, "Select at least one participant.");
        for id in [ana, bo] {
            core.process_event(Event::ToggleDraftParticipant { id, checked: true });
        }
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        assert!(core.view().editor.can_save);
        assert_eq!(core.view().editor.custom_shares[0].input, "1/2");
        assert_eq!(core.view().editor.custom_shares[1].input, "1/2");
        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "6".into(),
        });
        core.process_event(Event::SetCustomShare {
            entity_id: bo,
            input: "6".into(),
        });
        let vm = core.view();
        assert!(vm.editor.can_save);
        assert_eq!(vm.editor.assigned_text, "12.00 EUR of 12.00 EUR ✓");
        assert_eq!(vm.editor.remainder_text, "0.00 EUR remaining");
    }

    #[test]
    fn delete_expense_removes_it_from_balances_but_keeps_history_event() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        let persists = persist_effects(&core, Event::DeleteExpense(expense_id));
        assert_eq!(persists.len(), 1);
        assert_eq!(persists[0].events.len(), 1);
        assert_eq!(persists[0].events[0].event_type, "expense.deleted");
        assert_eq!(persists[0].events[0].previous.len(), 1);
        let group = core.view().group.unwrap();
        assert!(group.expenses.is_empty());
        assert!(
            group
                .balances
                .iter()
                .all(|balance| balance.amount_text == "0.00 EUR")
        );
        assert_eq!(persists[0].model.last_event.len(), 4);
    }

    #[test]
    fn record_settlement_settles_balances() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        let bo = entity_id(&core, "Bo");
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::OpenSettle);
        core.process_event(Event::SetSettleFrom(Some(bo)));
        core.process_event(Event::SetSettleTo(Some(ana)));
        core.process_event(Event::SetSettleAmount("6".to_string()));
        let persists = persist_effects(&core, Event::RecordSettlement);
        assert_eq!(persists[0].events[0].event_type, "settlement.recorded");
        assert_eq!(persists[0].model.settlements[0].currency, "EUR");
        assert!(
            core.view()
                .group
                .unwrap()
                .balances
                .iter()
                .all(|balance| balance.amount_text == "0.00 EUR")
        );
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
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(
            core.view().settle.error.as_deref(),
            Some("Payer and receiver must differ")
        );
    }

    #[test]
    fn propose_settlement_plan_computes_and_shows_plan() {
        let core = setup_two_entities();
        // Ana pays 12, split equally: Ana +6, Bo -6.
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        let vm = core.view();
        assert_eq!(vm.settlement_plans.len(), 1);
        let plan = &vm.settlement_plans[0];
        assert_eq!(plan.currency, "EUR");
        assert!(plan.proven);
        assert_eq!(plan.transfers.len(), 1);
        assert_eq!(plan.transfers[0].from_name, "Bo");
        assert_eq!(plan.transfers[0].to_name, "Ana");
        assert_eq!(plan.transfers[0].amount_text, "6.00");
    }

    #[test]
    fn propose_settlement_plan_with_no_balances_shows_nothing() {
        let core = setup_two_entities();
        // No expenses — all balances are zero.
        core.process_event(Event::ProposeSettlementPlan);
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn propose_settlement_plan_blocked_by_dispute() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::InjectTestDispute);
        core.process_event(Event::ProposeSettlementPlan);
        assert!(core.view().settlement_plans.is_empty());
        assert_eq!(
            core.view().error.as_deref(),
            Some("Resolve the open conflict before settling up.")
        );
    }

    #[test]
    fn record_settlement_plan_persists_all_transfers() {
        let core = setup_three_entities();
        let ana = entity_id(&core, "Ana");
        // Ana pays 30, split three ways: Ana +20, Bo -10, Cleo -10.
        // Plan: Bo->Ana 10, Cleo->Ana 10 (2 transfers, proven).
        core.process_event(Event::OpenExpenseForm(None));
        let mut draft = draft_from_vm(&core.view().editor);
        draft.amount_text = "30".to_string();
        draft.paid_by = Some(ana);
        core.process_event(Event::UpdateDraft(draft));
        persist_effects(&core, Event::SubmitExpense);

        core.process_event(Event::ProposeSettlementPlan);
        let vm = core.view();
        assert_eq!(vm.settlement_plans.len(), 1);
        assert_eq!(vm.settlement_plans[0].transfers.len(), 2);
        assert!(vm.settlement_plans[0].proven);

        let persists = persist_effects(&core, Event::RecordSettlementPlan);
        assert_eq!(persists.len(), 1);
        assert_eq!(persists[0].events.len(), 2);
        assert!(
            persists[0]
                .events
                .iter()
                .all(|e| e.event_type == "settlement.recorded")
        );
        assert_eq!(persists[0].model.settlements.len(), 2);

        // After recording, balances should be zero.
        let operation = &persists[0];
        let core2 = TestCore(Core::new_with(BorrowChecker, operation.model.clone()));
        assert!(
            core2
                .view()
                .group
                .unwrap()
                .balances
                .iter()
                .all(|b| b.amount_text == "0.00 EUR")
        );
    }

    #[test]
    fn record_settlement_plan_with_no_plan_shows_error() {
        let core = setup_two_entities();
        let effects = core.process_event(Event::RecordSettlementPlan);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Persist(_))));
        assert_eq!(
            core.view().error.as_deref(),
            Some("No settlement plan to record.")
        );
    }

    #[test]
    fn dismiss_settlement_plan_clears_it() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);
        core.process_event(Event::DismissSettlementPlan);
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn record_settlement_plan_blocked_by_dispute() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);
        core.process_event(Event::InjectTestDispute);
        let effects = core.process_event(Event::RecordSettlementPlan);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Persist(_))));
        assert_eq!(
            core.view().error.as_deref(),
            Some("Resolve the open conflict before settling up.")
        );
    }

    #[test]
    fn stale_plan_rejected_after_expense_change() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);

        // Add another expense — balances change, plan becomes stale.
        add_expense(&core, "6");

        // Plans should have been cleared by the expense mutation.
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn stale_plan_rejected_after_manual_settlement() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);

        // Record a manual settlement — balances change.
        let bo = entity_id(&core, "Bo");
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::OpenSettle);
        core.process_event(Event::SetSettleFrom(Some(bo)));
        core.process_event(Event::SetSettleTo(Some(ana)));
        core.process_event(Event::SetSettleAmount("6".to_string()));
        persist_effects(&core, Event::RecordSettlement);

        // Plans should have been cleared by the settlement mutation.
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn plan_kept_visible_until_save_acknowledged() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);

        // Record the plan — should persist but keep the plan visible.
        let persists = raw_persist_effects(&core, Event::RecordSettlementPlan);
        assert_eq!(persists.len(), 1);

        // Plan should still be visible (not yet acknowledged).
        assert_eq!(core.view().settlement_plans.len(), 1);

        // Acknowledge the save.
        core.process_event(save_succeeded(&core, &persists[0]));

        // Now the plan should be cleared.
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn plan_survives_save_failure_for_retry() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        let persists = raw_persist_effects(&core, Event::RecordSettlementPlan);
        assert_eq!(persists.len(), 1);

        // Fail the save.
        core.process_event(save_failed(&core, &persists[0]));

        // Plan should still be visible for retry.
        assert_eq!(core.view().settlement_plans.len(), 1);
    }

    #[test]
    fn settlement_plan_requested_flag_distinguishes_empty_from_not_requested() {
        let core = setup_two_entities();
        // Not requested yet.
        assert!(!core.view().settlement_plan_requested);
        assert!(core.view().settlement_plans.is_empty());

        // Request with no balances.
        core.process_event(Event::ProposeSettlementPlan);
        assert!(core.view().settlement_plan_requested);
        assert!(core.view().settlement_plans.is_empty());

        // Request with balances.
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        assert!(core.view().settlement_plan_requested);
        assert_eq!(core.view().settlement_plans.len(), 1);
    }

    #[test]
    fn batch_recording_rejects_removed_member() {
        let core = setup_three_entities();
        let ana = entity_id(&core, "Ana");
        let cleo = entity_id(&core, "Cleo");
        // Ana pays 30, split three ways: Ana +20, Bo -10, Cleo -10.
        core.process_event(Event::OpenExpenseForm(None));
        let mut draft = draft_from_vm(&core.view().editor);
        draft.amount_text = "30".to_string();
        draft.paid_by = Some(ana);
        core.process_event(Event::UpdateDraft(draft));
        persist_effects(&core, Event::SubmitExpense);

        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);

        // Remove Cleo (tombstone). Plans are cleared by the mutation.
        core.process_event(Event::SelectEntity(ana));
        core.process_event(Event::RemoveEntity { entity_id: cleo });
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn per_currency_errors_do_not_block_successful_plans() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        let vm = core.view();
        assert!(vm.settlement_plan_errors.is_empty());
        assert_eq!(vm.settlement_plans.len(), 1);
    }

    #[test]
    fn reproposal_blocked_during_pending_save() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        let persists = raw_persist_effects(&core, Event::RecordSettlementPlan);
        assert_eq!(persists.len(), 1);

        // Try to repropose while the save is unresolved.
        let effects = core.process_event_raw(Event::ProposeSettlementPlan);
        // Should get a Notify effect, not a state change.
        assert!(effects.iter().any(|e| matches!(e, Effect::Notify(_))));
        // Original plan should still be visible and unchanged.
        assert_eq!(core.view().settlement_plans.len(), 1);
    }

    #[test]
    fn plan_cleanup_on_ack_independent_of_draft_edit() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        let persists = raw_persist_effects(&core, Event::RecordSettlementPlan);
        assert_eq!(persists.len(), 1);

        // Edit the manual settle draft while the plan save is pending.
        // This bumps the settle revision, which should NOT prevent plan
        // cleanup on ack.
        core.process_event(Event::OpenSettle);
        core.process_event(Event::SetSettleAmount("5".to_string()));

        // Acknowledge the plan save.
        core.process_event(save_succeeded(&core, &persists[0]));

        // Plan must be cleared regardless of the draft edit.
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn viewmodel_hides_plans_after_ledger_switch() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);

        // Create a second ledger and switch to it.
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SetNewLedgerName("Second".to_string()));
        for id in [ana, bo] {
            core.process_event(Event::ToggleNewLedgerParticipant { id, checked: true });
        }
        core.process_event(Event::CreateLedger);
        // Acknowledge the creation.
        let persists = raw_persist_effects(&core, Event::CreateLedger);
        if let Some(op) = persists.first() {
            core.process_event(save_succeeded(&core, op));
        }

        // Switch to the second ledger.
        let second_id = core.view().ledgers[1].id;
        core.process_event(Event::SwitchLedger(second_id));
        // Simulate the ledger load response.
        let effects = core.process_event_raw(Event::SwitchLedger(second_id));
        let generation = effects
            .iter()
            .find_map(|e| match e {
                Effect::ReadLedger(op) => Some(op.operation.generation),
                _ => None,
            })
            .unwrap();
        core.process_event(Event::LedgerLoaded {
            ledger_id: second_id,
            generation,
            data: LedgerData {
                expenses: vec![],
                settlements: vec![],
            },
        });

        // Plans from the first ledger must not be visible.
        assert!(core.view().settlement_plans.is_empty());
        assert!(!core.view().settlement_plan_requested);
    }

    #[test]
    fn removing_an_entity_tombstones_it_and_blocks_self_removal() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SelectEntity(ana));
        add_expense(&core, "12");
        let effects = core.process_event(Event::RemoveEntity { entity_id: ana });
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Notify(_)))
        );
        assert!(
            !core
                .view()
                .entities
                .iter()
                .find(|entity| entity.id == ana)
                .unwrap()
                .removed
        );
        core.process_event(Event::RemoveEntity { entity_id: bo });
        let bo_vm = core
            .view()
            .entities
            .iter()
            .find(|entity| entity.id == bo)
            .unwrap()
            .clone();
        assert!(bo_vm.removed);
        assert_eq!(bo_vm.display_name, "Bo");
        let vm = core.view();
        assert!(
            !vm.group
                .as_ref()
                .unwrap()
                .participants
                .iter()
                .any(|participant| participant.id == bo)
        );
        assert!(
            vm.group_settings
                .past_members
                .iter()
                .any(|participant| participant.id == bo && participant.removed)
        );
        assert_eq!(
            vm.group.as_ref().unwrap().expenses[0].meta,
            "Ana paid · split equally"
        );
    }

    #[test]
    fn identity_gate_forces_onboarding_until_selection() {
        let core = core();
        assert_eq!(core.view().screen, Screen::Onboarding);
        assert_eq!(core.view().nav, None);
        core.process_event(Event::Navigate(Screen::Me));
        assert_eq!(core.view().screen, Screen::Onboarding);
        core.process_event(Event::AddEntity {
            display_name: "Ana".to_string(),
        });
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert!(core.view().group.is_none());
    }

    #[test]
    fn model_serializes_for_storage_roundtrip_without_transient_session_data() {
        let core = setup_two_entities();
        add_expense(&core, "12");
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::InjectTestDispute);
        let persists = persist_effects(&core, Event::SelectEntity(ana));
        let model = &persists.last().unwrap().model;
        let json = serde_json::to_string(model).unwrap();
        let back: Model = serde_json::from_str(&json).unwrap();
        assert_eq!(back.version, model.version);
        assert_eq!(back.entities.len(), 2);
        assert_eq!(back.expenses.len(), 1);
        assert_eq!(back.last_event.len(), model.last_event.len());
        assert_eq!(back.expenses[0].split_mode, SplitMode::Equal);
        assert!(back.session.disputes.is_empty());
        assert!(back.session.reviewing_dispute.is_none());
        assert!(back.session.error.is_none());
        assert!(back.session.recovery_error.is_none());
        assert!(back.session.load_error.is_none());
        assert!(back.session.pending_retry.is_none());
        assert!(back.session.pending_ledger.is_none());
        assert!(back.session.active_save.is_none());
        assert!(back.session.active_operation.is_none());
        assert!(back.session.pending_nav.is_none());
        assert!(back.session.pending_resolve.is_none());
        assert_eq!(back.session.save_state, SaveState::Idle);
        assert_eq!(back.session.next_attempt_id, 0);
        assert!(back.session.active_attempt.is_none());
        assert_eq!(back.session.observed_storage_version, 0);
        assert!(back.session.reconcile_action.is_none());
        assert!(back.session.records_loaded_for.is_none());
        assert!(back.session.target_revalidations.is_empty());
        assert_eq!(back.session.revalidation_attempt_id, 0);
        assert!(!back.session.storage_snapshot_complete);
        assert_eq!(back.session.ledger_generation, 0);
        assert_eq!(back.session.draft_revision, 0);
        assert_eq!(back.session.settle_revision, 0);
        assert_eq!(back.session.new_ledger_revision, 0);
        assert!(json.contains("last_event"));
        for transient in [
            "\"history\"",
            "\"disputes\"",
            "\"reviewing_dispute\"",
            "\"load_error\"",
            "\"pending_retry\"",
            "\"pending_ledger\"",
            "\"active_save\"",
            "\"active_operation\"",
            "\"pending_nav\"",
            "\"pending_resolve\"",
            "\"recovery_error\"",
            "\"save_state\"",
            "\"next_attempt_id\"",
            "\"active_attempt\"",
            "\"observed_storage_version\"",
            "\"reconcile_action\"",
            "\"records_loaded_for\"",
            "\"target_revalidations\"",
            "\"revalidation_attempt_id\"",
            "\"storage_snapshot_complete\"",
            "\"ledger_generation\"",
            "\"draft_revision\"",
            "\"settle_revision\"",
            "\"new_ledger_revision\"",
        ] {
            assert!(
                !json.contains(transient),
                "persisted transient field {transient}"
            );
        }
    }

    #[test]
    fn old_storage_screen_and_draft_fields_remain_readable() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let mut json = serde_json::to_value(&created.model).unwrap();
        json["session"]["screen"] = serde_json::json!("LedgerDetail");
        let draft = json["session"]["draft"].as_object_mut().unwrap();
        for field in ["currency", "datetime_text", "split_mode", "custom"] {
            draft.remove(field);
        }
        json["expenses"][0]
            .as_object_mut()
            .unwrap()
            .remove("split_mode");

        let restored: Model = serde_json::from_value(json).unwrap();
        assert_eq!(restored.session.screen, Screen::GroupDetail);
        assert_eq!(restored.session.draft.currency, "EUR");
        assert_eq!(restored.session.draft.split_mode, SplitMode::Equal);
        assert!(restored.session.draft.datetime_text.is_empty());
        assert!(restored.session.draft.custom.is_empty());
        assert_eq!(restored.expenses[0].split_mode, SplitMode::Equal);
    }

    #[test]
    fn adding_a_member_after_onboarding_keeps_the_current_identity() {
        let core = core();
        core.process_event(Event::AddEntity {
            display_name: "Ana".into(),
        });
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::AddEntity {
            display_name: "Cleo".into(),
        });
        assert_eq!(core.view().selected_entity, Some(ana));
    }

    #[test]
    fn selecting_identity_with_existing_ledger_leaves_onboarding() {
        let core = core();
        core.process_event(Event::AddEntity {
            display_name: "Ana".into(),
        });
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::SetNewLedgerName("Trip".into()));
        core.process_event(Event::ToggleNewLedgerParticipant {
            id: ana,
            checked: true,
        });
        core.process_event(Event::CreateLedger);
        core.process_event(Event::ResetUser);
        assert_eq!(core.view().screen, Screen::Onboarding);
        core.process_event(Event::SelectEntity(ana));
        assert_eq!(core.view().screen, Screen::GroupDetail);
    }

    #[test]
    fn new_ledger_participant_appears_as_payer_option() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let ledger_id = core.view().ledgers[0].id;
        core.process_event(Event::AddEntity {
            display_name: "Cleo".into(),
        });
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::SelectEntity(ana));
        core.process_event(Event::AddLedgerParticipant {
            ledger_id,
            entity_id: cleo,
        });

        core.process_event(Event::OpenExpenseForm(None));
        let vm = core.view();
        let names: Vec<String> = vm
            .editor
            .payer_options
            .iter()
            .map(|participant| participant.display_name.clone())
            .collect();
        assert!(
            names.iter().any(|name| name == "Cleo"),
            "new participant missing from payer options: {names:?}"
        );
    }

    #[test]
    fn load_failure_keeps_last_good_model_and_model_loaded_clears_it() {
        let core = setup_two_entities();
        core.process_event(Event::LoadFailed("Something went wrong. Try again.".into()));
        assert_eq!(core.view().entities.len(), 2);
        assert_eq!(
            core.view().load_error.as_deref(),
            Some("Something went wrong. Try again.")
        );
        let ana = entity_id(&core, "Ana");
        let current = persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        let mut loaded = Model {
            entities: vec![Entity {
                id: Uuid::new_v4(),
                display_name: "New".into(),
                removed: false,
            }],
            ..Model::default()
        };
        loaded.version = current.model.version;
        let effects = core.process_event(Event::ModelLoaded(Box::new(loaded)));
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::ReadHistory(_)))
        );
        assert_eq!(core.view().load_error, None);
        assert_eq!(core.view().entities.len(), 1);
    }

    #[test]
    fn sync_runs_pull_then_push_and_reports_pending() {
        let core = setup_two_entities();
        let effects = core.process_event(Event::Sync);
        let pull = effects.iter().find_map(|effect| match effect {
            Effect::SyncPull(op) => Some(op.operation.attempt_id),
            _ => None,
        });
        let attempt_id = pull.expect("sync emits SyncPull");
        assert!(core.view().screen != Screen::BackendSetup);

        // Local adapter: pull reports no remote change, no pending.
        let effects = core.process_event(Event::SyncPulled {
            attempt_id,
            remote_changed: false,
            version: 1,
            pending: Vec::new(),
            model: None,
            error: None,
        });
        assert!(effects.iter().any(|effect| matches!(effect, Effect::SyncPush(_))));
        assert_eq!(core.view().pending, 0);

        let effects = core.process_event(Event::SyncPushed {
            attempt_id,
            pushed: false,
            rejected: false,
            pending: Vec::new(),
            error: None,
        });
        assert!(!effects.iter().any(|effect| matches!(effect, Effect::SyncPull(_) | Effect::SyncPush(_))));

        core.process_event(Event::DataSynced {
            remote_changed: false,
            pushed: false,
        });
    }

    #[test]
    fn sync_repulls_once_on_push_rejected() {
        let core = setup_two_entities();
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects.iter().find_map(|effect| match effect {
            Effect::SyncPull(op) => Some(op.operation.attempt_id),
            _ => None,
        }).unwrap();
        core.process_event(Event::SyncPulled {
            attempt_id,
            remote_changed: false,
            version: 1,
            pending: vec![Uuid::new_v4()],
            model: None,
            error: None,
        });
        assert_eq!(core.view().pending, 1);
        // Push rejected: core re-pulls once.
        let effects = core.process_event(Event::SyncPushed {
            attempt_id,
            pushed: false,
            rejected: true,
            pending: vec![Uuid::new_v4()],
            error: None,
        });
        assert!(effects.iter().any(|effect| matches!(effect, Effect::SyncPull(_))));
        // Second rejection gives up with an error.
        let effects = core.process_event(Event::SyncPushed {
            attempt_id,
            pushed: false,
            rejected: true,
            pending: Vec::new(),
            error: None,
        });
        assert!(effects.iter().any(|effect| match effect {
            Effect::Notify(op) => op.operation.message.contains("sync once more"),
            _ => false,
        }));
    }

    #[test]
    fn backend_setup_roundtrip() {
        let core = core();
        let effects = core.process_event(Event::EnterBackendSetup);
        assert!(effects.iter().any(|effect| matches!(effect, Effect::Render(_))));
        assert_eq!(core.view().screen, Screen::BackendSetup);

        // Empty remote URL is rejected locally.
        core.process_event(Event::SetSetupBackendKind("git".to_string()));
        core.process_event(Event::SetSetupRemoteUrl("   ".to_string()));
        core.process_event(Event::SubmitBackendSetup);
        assert!(core.view().setup.error.is_some());

        // Valid submission emits OpenBackend with the tagged config.
        core.process_event(Event::SetSetupRemoteUrl("git@example.com:group/repo.git".to_string()));
        core.process_event(Event::SetSetupSecret("test-key-path".to_string()));
        core.process_event(Event::SetSetupPassphrase("test-passphrase".to_string()));
        let effects = core.process_event(Event::SubmitBackendSetup);
        let config = effects.iter().find_map(|effect| match effect {
            Effect::OpenBackend(op) => Some(op.operation.config.clone()),
            _ => None,
        }).expect("OpenBackend effect");
        assert_eq!(config["backend"], "git");
        assert_eq!(
            config["backend_config"]["remote_url"],
            "git@example.com:group/repo.git"
        );
        // ssh URL + secret → ssh_key [path, passphrase] in backend_config
        assert_eq!(
            config["backend_config"]["credentials"]["ssh_key"],
            serde_json::json!(["test-key-path", "test-passphrase"])
        );

        // https URL + secret → https_token
        core.process_event(Event::SetSetupRemoteUrl("https://example.com/group/repo.git".to_string()));
        core.process_event(Event::SetSetupSecret("test-token".to_string()));
        core.process_event(Event::SetSetupPassphrase("".to_string()));
        let effects = core.process_event(Event::SubmitBackendSetup);
        let config = effects.iter().find_map(|effect| match effect {
            Effect::OpenBackend(op) => Some(op.operation.config.clone()),
            _ => None,
        }).unwrap();
        assert_eq!(
            config["backend_config"]["credentials"]["https_token"],
            "test-token"
        );

        // Failure keeps us on the setup screen; success proceeds to onboarding.
        core.process_event(Event::BackendOpened {
            ok: false,
            error: Some("clone failed".to_string()),
        });
        assert_eq!(core.view().screen, Screen::BackendSetup);
        assert_eq!(core.view().setup.error.as_deref(), Some("clone failed"));
        core.process_event(Event::BackendOpened { ok: true, error: None });
        assert_eq!(core.view().screen, Screen::Onboarding);
    }

    #[test]
    fn pending_switch_rejects_domain_commit_and_ignores_stale_loads() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let first = core.view().ledgers[0].id;
        add_expense(&core, "12");
        core.process_event(Event::SetNewLedgerName("Second".into()));
        for id in [ana, bo] {
            core.process_event(Event::ToggleNewLedgerParticipant { id, checked: true });
        }
        core.process_event(Event::CreateLedger);
        let second = core.view().ledgers[1].id;

        let effects = core.process_event_raw(Event::SwitchLedger(first));
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::ReadLedger(_)))
        );
        assert_eq!(
            core.view()
                .ledgers
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            second
        );
        let effects = core.process_event_raw(Event::AddEntity {
            display_name: "Cleo".into(),
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().entities.len(), 2);
        assert_eq!(
            core.view().error.as_deref(),
            Some("Wait for the group to finish loading before making changes.")
        );

        core.process_event(Event::LedgerLoadFailed {
            ledger_id: first,
            generation: 1,
        });
        assert_eq!(
            core.view()
                .ledgers
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            second
        );
        let vm = core.view();
        assert_eq!(vm.ledger_load_error.unwrap().ledger_id, first);
        assert!(!vm.loading_ledger);
        assert_eq!(
            vm.error.as_deref(),
            Some("Wait for the group to finish loading before making changes.")
        );

        // A newer switch supersedes the first; its late success is ignored.
        core.process_event_raw(Event::SwitchLedger(first));
        core.process_event_raw(Event::SwitchLedger(second));
        core.process_event(Event::LedgerLoaded {
            ledger_id: first,
            generation: 2,
            data: LedgerData {
                expenses: vec![],
                settlements: vec![],
            },
        });
        assert_eq!(
            core.view()
                .ledgers
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            second
        );
    }

    #[test]
    fn failed_save_serializes_commands_until_matching_retry_ack() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let operation_a = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);

        // Even an in-flight save blocks a second mutation before the result.
        let effects = core.process_event_raw(Event::AddEntity {
            display_name: "Cleo".into(),
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().entities.len(), 2);

        core.process_event(save_failed(&core, &operation_a));
        let effects = core.process_event_raw(Event::RenameEntity {
            entity_id: bo,
            new_display_name: "Robert".into(),
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().recovery_message.as_deref(), Some(SAVE_ERROR));

        let retry = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(retry.len(), 1);
        assert_same_frozen_change(&retry[0], &operation_a);
        assert_ne!(retry[0].attempt_id, operation_a.attempt_id);
        core.process_event(save_succeeded(&core, &operation_a));
        assert_eq!(core.view().recovery_message, None);

        let operation_b = persist_effects(
            &core,
            Event::AddEntity {
                display_name: "Cleo".into(),
            },
        );
        assert_eq!(operation_b.len(), 1);
        assert_eq!(core.view().entities.len(), 3);
    }

    #[test]
    fn submit_waits_for_ack_before_navigation_and_draft_cleanup() {
        let core = setup_two_entities();
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftDescription("Lunch".into()));
        core.process_event(Event::SetDraftAmount("12".into()));
        let operation = raw_persist_effects(&core, Event::SubmitExpense).remove(0);
        assert_eq!(core.view().screen, Screen::Editor);
        assert_eq!(core.view().editor.amount_text, "12");

        core.process_event(save_failed(&core, &operation));
        assert_eq!(core.view().screen, Screen::Editor);
        assert_eq!(core.view().editor.description, "Lunch");
        assert_eq!(core.view().editor.amount_text, "12");
        assert_eq!(core.view().recovery_message.as_deref(), Some(SAVE_ERROR));

        let retry = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(retry.len(), 1);
        core.process_event(save_succeeded(&core, &retry[0]));
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert_eq!(core.view().editor.amount_text, "");
        assert_eq!(core.view().editor.description, "");
        assert_eq!(core.view().editor.editing, None);
        assert_eq!(core.view().recovery_message, None);
    }

    #[test]
    fn delete_waits_for_ack_before_navigation_and_draft_cleanup() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::OpenExpenseForm(Some(expense_id)));
        let operation = raw_persist_effects(&core, Event::DeleteExpense(expense_id)).remove(0);
        assert_eq!(core.view().screen, Screen::Editor);
        assert_eq!(core.view().editor.amount_text, "12");
        assert!(core.view().group.unwrap().expenses.is_empty());

        core.process_event(save_failed(&core, &operation));
        assert_eq!(core.view().screen, Screen::Editor);
        assert_eq!(core.view().editor.amount_text, "12");
        let retry = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(retry.len(), 1);
        core.process_event(save_succeeded(&core, &retry[0]));
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert_eq!(core.view().editor.amount_text, "");
        assert_eq!(core.view().editor.editing, None);
    }

    #[test]
    fn resolve_keep_failure_keeps_dispute_until_retry_ack() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let version_id = core.view().dispute_review.unwrap().choices[1].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id,
        });
        let operation = raw_persist_effects(
            &core,
            Event::ResolveKeepVersion {
                expense_id,
                version_id,
            },
        )
        .remove(0);
        assert_eq!(core.view().screen, Screen::Dispute);
        assert_eq!(core.view().disputes.len(), 1);

        core.process_event(save_failed(&core, &operation));
        assert_eq!(core.view().screen, Screen::Dispute);
        assert_eq!(core.view().disputes.len(), 1);
        assert_eq!(core.view().recovery_message.as_deref(), Some(SAVE_ERROR));
        let retry = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(retry[0].change_id, operation.change_id);
        core.process_event(save_succeeded(&core, &retry[0]));
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert!(core.view().disputes.is_empty());
        assert_eq!(core.view().recovery_message, None);
    }

    #[test]
    fn resolve_delete_failure_keeps_dispute_until_retry_ack() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let version_id = core.view().dispute_review.unwrap().choices[2].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id,
        });
        let operation =
            raw_persist_effects(&core, Event::ResolveDeleteExpense { expense_id }).remove(0);
        core.process_event(save_failed(&core, &operation));
        assert_eq!(core.view().screen, Screen::Dispute);
        assert_eq!(core.view().disputes.len(), 1);
        assert!(core.view().group.unwrap().expenses.is_empty());

        let retry = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(retry[0].change_id, operation.change_id);
        core.process_event(save_succeeded(&core, &operation));
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert!(core.view().disputes.is_empty());
    }

    #[test]
    fn settlement_rechecks_dispute_at_confirmation() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        add_expense(&core, "12");
        core.process_event(Event::OpenSettle);
        core.process_event(Event::SetSettleFrom(Some(bo)));
        core.process_event(Event::SetSettleTo(Some(ana)));
        core.process_event(Event::SetSettleAmount("6".into()));
        core.process_event(Event::InjectTestDispute);

        let effects = core.process_event_raw(Event::RecordSettlement);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(
            core.view().error.as_deref(),
            Some("Resolve the open conflict before settling up.")
        );
        assert!(core.view().settle.blocked);
    }

    #[test]
    fn stale_resolve_confirmations_are_rejected() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let stale_version = core.view().dispute_review.unwrap().choices[1].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id: stale_version,
        });
        // Delete is allowed without a pick. Submit first so the reviewed set is
        // captured, then replace every version before the acknowledgement.
        let effects = core.process_event_raw(Event::ResolveDeleteExpense { expense_id });
        let operation = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Persist(operation) => Some(operation.operation),
                _ => None,
            })
            .expect("unpicked delete is submitted with its reviewed ID set");
        core.process_event(Event::InjectTestDispute);

        let effects = core.process_event_raw(Event::ResolveKeepVersion {
            expense_id,
            version_id: stale_version,
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        core.process_event(save_succeeded(&core, &operation));
        assert_eq!(core.view().disputes.len(), 1);
        assert_eq!(core.view().screen, Screen::Dispute);
        assert_eq!(core.view().error.as_deref(), Some(VERSIONS_CHANGED));
    }

    #[test]
    fn fixture_keeps_fixed_custom_splits_valid() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetDraftAmount("12".into()));
        for id in [ana, bo] {
            core.process_event(Event::SetCustomShare {
                entity_id: id,
                input: "6".into(),
            });
        }
        let created = persist_effects(&core, Event::SubmitExpense).remove(0);
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let review = core.view().dispute_review.unwrap();
        assert_eq!(review.choices[1].amount_text.as_deref(), Some("12.00 EUR"));
        let version_id = review.choices[1].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id,
        });
        persist_effects(
            &core,
            Event::ResolveKeepVersion {
                expense_id,
                version_id,
            },
        );
        let group = core.view().group.unwrap();
        assert!(!group.disputed);
        assert!(!group.balances.is_empty());
        assert_eq!(group.expenses[0].total_text, "12.00 EUR");
    }

    #[test]
    fn invalid_conflict_snapshot_is_rejected_without_losing_dispute() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetDraftAmount("12".into()));
        for id in [ana, bo] {
            core.process_event(Event::SetCustomShare {
                entity_id: id,
                input: "6".into(),
            });
        }
        let created = persist_effects(&core, Event::SubmitExpense).remove(0);
        let mut invalid = created.model.expenses[0].clone();
        invalid.amount = bigdecimal::BigDecimal::from(13);
        let expense_id = invalid.id;
        let ledger_id = invalid.ledger_id;
        let version_id = Uuid::new_v4();
        let mut model = created.model.clone();
        model.session.screen = Screen::Dispute;
        model.session.reviewing_dispute = Some(expense_id);
        model.session.disputes = vec![Dispute {
            expense_id,
            ledger_id,
            picked: Some(version_id),
            choices: vec![DisputeChoice {
                version_id,
                author: ana,
                at: Utc::now(),
                expense: Some(invalid),
            }],
        }];
        let core = TestCore(Core::new_with(BorrowChecker, model));

        let effects = core.process_event_raw(Event::ResolveKeepVersion {
            expense_id,
            version_id,
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().screen, Screen::Dispute);
        assert_eq!(core.view().disputes.len(), 1);
        assert_eq!(
            core.view().error.as_deref(),
            Some(
                "Fixed shares add up to 12.00 EUR, but the total is 13.00 EUR. Make them match exactly."
            )
        );
    }

    #[test]
    fn huge_amount_is_rejected_and_maximum_amount_renders() {
        let core = setup_two_entities();
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("1000000000000.01".into()));
        let effects = core.process_event_raw(Event::SubmitExpense);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("The amount is too large.")
        );
        assert_eq!(core.view().screen, Screen::Editor);

        core.process_event(Event::SetDraftAmount("1000000000000.00".into()));
        persist_effects(&core, Event::SubmitExpense);
        let group = core.view().group.unwrap();
        assert_eq!(group.expenses[0].total_text, "1000000000000.00 EUR");
        assert_eq!(group.header.text, "You are owed 500000000000.00 EUR");
    }

    #[test]
    fn ratio_share_view_uses_exact_rounding_and_approximate_flag() {
        let core = setup_three_entities();
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("0.045".into()));
        assert_eq!(core.view().editor.each_text, "~0.02 EUR each");
        persist_effects(&core, Event::SubmitExpense);
        core.process_event(Event::SelectEntity(bo));

        let group = core.view().group.unwrap();
        let share = group.expenses[0].your_share.as_ref().unwrap();
        assert_eq!(share.kind, YourShareKind::Owe);
        assert_eq!(share.text, "you owe 0.02 EUR");
        assert!(share.approximate);
        assert!(!share.text.contains('~'));
    }

    #[test]
    fn excluded_viewer_owes_zero_and_header_waits_for_all_to_settle() {
        let core = setup_three_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::ToggleDraftParticipant {
            id: cleo,
            checked: false,
        });
        core.process_event(Event::SetDraftAmount("12".into()));
        persist_effects(&core, Event::SubmitExpense);
        core.process_event(Event::SelectEntity(cleo));

        let vm = core.view();
        let group = vm.group.as_ref().unwrap();
        let share = group.expenses[0].your_share.as_ref().unwrap();
        assert_eq!(share.kind, YourShareKind::Owe);
        assert_eq!(share.text, "you owe 0.00 EUR");
        assert!(!share.approximate);
        assert_eq!(group.header.kind, HeaderKind::Neutral);
        assert_eq!(group.header.text, "Your balance is settled");

        core.process_event(Event::OpenSettle);
        core.process_event(Event::SetSettleFrom(Some(bo)));
        core.process_event(Event::SetSettleTo(Some(ana)));
        core.process_event(Event::SetSettleAmount("6".into()));
        persist_effects(&core, Event::RecordSettlement);
        let group = core.view().group.unwrap();
        assert_eq!(group.header.kind, HeaderKind::AllSettled);
        assert_eq!(group.header.text, "All settled");
    }

    #[test]
    fn payer_outside_split_lends_the_full_total() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::ToggleDraftParticipant {
            id: ana,
            checked: false,
        });
        core.process_event(Event::SetDraftAmount("12".into()));
        persist_effects(&core, Event::SubmitExpense);

        let group = core.view().group.unwrap();
        let share = group.expenses[0].your_share.as_ref().unwrap();
        assert_eq!(share.kind, YourShareKind::Lent);
        assert_eq!(share.text, "you lent 12.00 EUR");
        assert!(!share.approximate);
    }

    #[test]
    fn activity_version_and_actor_are_independent_of_payer() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SelectEntity(bo));
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftPayer(Some(ana)));
        core.process_event(Event::SetDraftDescription("Lunch".into()));
        core.process_event(Event::SetDraftAmount("12".into()));
        let created = persist_effects(&core, Event::SubmitExpense).remove(0);
        receive_history(&core, created.events.clone());

        let vm = core.view();
        assert_eq!(vm.activity[0].actor, "Bo");
        assert_eq!(vm.activity[0].version, created.events[0].id);
        assert_eq!(vm.activity[0].text, "Bo · added · Lunch · 12.00 EUR");
        assert_eq!(
            vm.group.unwrap().expenses[0].meta,
            "Ana paid · split equally"
        );
    }

    #[test]
    fn activity_non_expense_verbs_and_versions_are_explicit() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let ledger_id = core.view().ledgers[0].id;
        let at = Utc::now();
        let created_id = Uuid::new_v4();
        let member_id = Uuid::new_v4();
        let settled_id = Uuid::new_v4();
        let entries = vec![
            EventEnvelope {
                id: created_id,
                event_type: "ledger.created".into(),
                payload: DomainEvent::LedgerCreated {
                    ledger: Ledger {
                        id: ledger_id,
                        display_name: "Trip".into(),
                        participants: vec![ana, bo],
                    },
                },
                at,
                by: ana,
                previous: vec![],
                corrects: None,
            },
            EventEnvelope {
                id: member_id,
                event_type: "ledger.participant_added".into(),
                payload: DomainEvent::LedgerParticipantAdded {
                    ledger_id,
                    entity_id: bo,
                },
                at,
                by: ana,
                previous: vec![],
                corrects: None,
            },
            EventEnvelope {
                id: settled_id,
                event_type: "settlement.recorded".into(),
                payload: DomainEvent::SettlementRecorded {
                    settlement: Settlement {
                        id: Uuid::new_v4(),
                        ledger_id,
                        from: bo,
                        to: ana,
                        amount: bigdecimal::BigDecimal::from(6),
                        currency: "EUR".into(),
                        datetime: at,
                    },
                },
                at,
                by: bo,
                previous: vec![],
                corrects: None,
            },
        ];
        receive_history(&core, entries);
        let activity = core.view().activity;
        assert_eq!(activity[0].verb, "settled");
        assert_eq!(activity[0].version, settled_id);
        assert_eq!(activity[1].verb, "member added");
        assert_eq!(activity[1].version, member_id);
        assert_eq!(activity[2].verb, "created");
        assert_eq!(activity[2].version, created_id);
    }

    #[test]
    fn disputes_are_isolated_to_their_ledger() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let created = add_expense(&core, "12");
        let ledger_a = created.model.expenses[0].ledger_id;
        core.process_event(Event::InjectTestDispute);

        core.process_event(Event::SetNewLedgerName("Other".into()));
        for id in [ana, bo] {
            core.process_event(Event::ToggleNewLedgerParticipant { id, checked: true });
        }
        core.process_event(Event::CreateLedger);
        let vm = core.view();
        assert!(vm.disputes.is_empty());
        assert!(!vm.group.as_ref().unwrap().disputed);
        core.process_event(Event::OpenSettle);
        assert_eq!(core.view().screen, Screen::Settle);

        core.process_event(Event::SwitchLedger(ledger_a));
        core.process_event(Event::LedgerLoaded {
            ledger_id: ledger_a,
            generation: 1,
            data: LedgerData {
                expenses: created.model.expenses.clone(),
                settlements: vec![],
            },
        });
        let vm = core.view();
        assert_eq!(vm.disputes.len(), 1);
        assert!(vm.group.as_ref().unwrap().disputed);
        assert!(vm.group.unwrap().balances.is_empty());
    }

    #[test]
    fn stale_save_failure_cannot_replace_active_retry_and_retry_is_single_flight() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let operation_a = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        core.process_event(save_succeeded(&core, &operation_a));
        let operation_b = raw_persist_effects(
            &core,
            Event::AddEntity {
                display_name: "Cleo".into(),
            },
        )
        .remove(0);
        core.process_event(save_failed(&core, &operation_b));

        // A late failure for the already-acknowledged A must not replace B.
        core.process_event(save_failed(&core, &operation_a));
        let first = core.process_event_raw(Event::RetrySave);
        let second = core.process_event_raw(Event::RetrySave);
        let retries: Vec<PersistOperation> = first
            .into_iter()
            .chain(second)
            .filter_map(|effect| match effect {
                Effect::Persist(operation) => Some(operation.operation),
                _ => None,
            })
            .collect();
        assert_eq!(retries.len(), 1);
        assert_eq!(retries[0].change_id, operation_b.change_id);
        assert_same_frozen_change(&retries[0], &operation_b);
        assert_ne!(retries[0].attempt_id, operation_b.attempt_id);
    }

    #[test]
    fn ledger_load_generation_rejects_aba_responses() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let ledger_a = core.view().ledgers[0].id;
        for name in ["B", "C"] {
            core.process_event(Event::SetNewLedgerName(name.into()));
            for id in [ana, bo] {
                core.process_event(Event::ToggleNewLedgerParticipant { id, checked: true });
            }
            core.process_event(Event::CreateLedger);
        }
        let ledger_b = core.view().ledgers[1].id;
        let ledger_c = core.view().ledgers[2].id;

        // Return to A first, so the later C load changes the current ledger.
        core.process_event(Event::SwitchLedger(ledger_a));
        core.process_event(Event::LedgerLoaded {
            ledger_id: ledger_a,
            generation: 1,
            data: LedgerData {
                expenses: vec![],
                settlements: vec![],
            },
        });
        let effects_b = core.process_event_raw(Event::SwitchLedger(ledger_b));
        let generation_b = effects_b
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadLedger(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        let effects_c = core.process_event_raw(Event::SwitchLedger(ledger_c));
        let generation_c = effects_c
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadLedger(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        assert_eq!(generation_b, 2);
        assert_eq!(generation_c, 3);

        core.process_event(Event::LedgerLoaded {
            ledger_id: ledger_c,
            generation: generation_c,
            data: LedgerData {
                expenses: vec![],
                settlements: vec![],
            },
        });
        assert_eq!(
            core.view()
                .ledgers
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            ledger_c
        );
        // Late B success and failure are both inert after C commits.
        core.process_event(Event::LedgerLoaded {
            ledger_id: ledger_b,
            generation: generation_b,
            data: LedgerData {
                expenses: vec![],
                settlements: vec![],
            },
        });
        core.process_event(Event::LedgerLoadFailed {
            ledger_id: ledger_b,
            generation: generation_b,
        });
        assert_eq!(
            core.view()
                .ledgers
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            ledger_c
        );
        assert_eq!(core.view().error, None);
    }

    #[test]
    fn old_ack_preserves_a_newer_draft_revision() {
        let core = setup_two_entities();
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftDescription("Original".into()));
        core.process_event(Event::SetDraftAmount("12".into()));
        let operation = raw_persist_effects(&core, Event::SubmitExpense).remove(0);
        core.process_event(save_failed(&core, &operation));
        core.process_event(Event::SetDraftDescription("Newer draft".into()));

        core.process_event(save_succeeded(&core, &operation));
        let vm = core.view();
        assert_eq!(vm.error, None);
        assert_eq!(vm.screen, Screen::Editor);
        assert_eq!(vm.editor.description, "Newer draft");
        assert_eq!(vm.editor.amount_text, "12");
    }

    #[test]
    fn settlement_waits_for_ack_and_preserves_values_on_failure() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        add_expense(&core, "12");
        core.process_event(Event::OpenSettle);
        core.process_event(Event::SetSettleFrom(Some(bo)));
        core.process_event(Event::SetSettleTo(Some(ana)));
        core.process_event(Event::SetSettleAmount("6".into()));
        let operation = raw_persist_effects(&core, Event::RecordSettlement).remove(0);
        assert_eq!(core.view().screen, Screen::Settle);
        assert_eq!(core.view().settle.amount_text, "6");

        core.process_event(save_failed(&core, &operation));
        let vm = core.view();
        assert_eq!(vm.screen, Screen::Settle);
        assert_eq!(vm.settle.amount_text, "6");
        assert_eq!(vm.settle.from, Some(bo));
        assert_eq!(vm.settle.to, Some(ana));
        assert_eq!(vm.recovery_message.as_deref(), Some(SAVE_ERROR));

        let retry = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(retry.len(), 1);
        core.process_event(save_succeeded(&core, &retry[0]));
        let vm = core.view();
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert_eq!(vm.settle.amount_text, "");
        assert_eq!(vm.recovery_message, None);
    }

    #[test]
    fn old_settlement_ack_preserves_newer_form_values() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        add_expense(&core, "12");
        core.process_event(Event::OpenSettle);
        core.process_event(Event::SetSettleFrom(Some(bo)));
        core.process_event(Event::SetSettleTo(Some(ana)));
        core.process_event(Event::SetSettleAmount("6".into()));
        let operation = raw_persist_effects(&core, Event::RecordSettlement).remove(0);
        core.process_event(save_failed(&core, &operation));
        core.process_event(Event::SetSettleAmount("5".into()));

        core.process_event(save_succeeded(&core, &operation));
        let vm = core.view();
        assert_eq!(vm.error, None);
        assert_eq!(vm.screen, Screen::Settle);
        assert_eq!(vm.settle.amount_text, "5");
    }

    #[test]
    fn stale_keep_ack_keeps_replacement_dispute_open() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let version_id = core.view().dispute_review.unwrap().choices[1].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id,
        });
        let operation = raw_persist_effects(
            &core,
            Event::ResolveKeepVersion {
                expense_id,
                version_id,
            },
        )
        .remove(0);
        core.process_event(Event::InjectTestDispute);

        core.process_event(save_succeeded(&core, &operation));
        let vm = core.view();
        assert_eq!(vm.screen, Screen::Dispute);
        assert_eq!(vm.disputes.len(), 1);
        assert_eq!(vm.dispute_review.unwrap().picked, None);
        assert_eq!(vm.error.as_deref(), Some(VERSIONS_CHANGED));
    }

    #[test]
    fn stale_delete_ack_keeps_replacement_dispute_open() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let version_id = core.view().dispute_review.unwrap().choices[2].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id,
        });
        let operation =
            raw_persist_effects(&core, Event::ResolveDeleteExpense { expense_id }).remove(0);
        core.process_event(Event::InjectTestDispute);

        core.process_event(save_succeeded(&core, &operation));
        let vm = core.view();
        assert_eq!(vm.screen, Screen::Dispute);
        assert_eq!(vm.disputes.len(), 1);
        assert_eq!(vm.dispute_review.unwrap().picked, None);
        assert_eq!(vm.error.as_deref(), Some(VERSIONS_CHANGED));
    }

    #[test]
    fn duplicate_custom_share_is_rejected_by_submit() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetDraftAmount("12".into()));
        for id in [ana, bo] {
            core.process_event(Event::SetCustomShare {
                entity_id: id,
                input: "6".into(),
            });
        }
        let mut draft = draft_from_vm(&core.view().editor);
        draft.custom.push(CustomShareDraft {
            entity_id: ana,
            input: "6".into(),
        });
        draft.split_among.push(ana);
        let mut model = persist_effects(&core, Event::SelectEntity(ana))
            .remove(0)
            .model;
        model.session.draft = draft;
        model.session.screen = Screen::Editor;
        model.session.editing_expense = None;
        core.process_event(Event::ModelLoaded(Box::new(model)));

        let effects = core.process_event_raw(Event::SubmitExpense);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("Duplicate participant in the split.")
        );
        assert!(core.view().group.unwrap().expenses.is_empty());
    }

    #[test]
    fn update_draft_dedups_participants_before_accounting() {
        for mode in [SplitMode::Equal, SplitMode::Custom] {
            let core = setup_two_entities();
            let ana = entity_id(&core, "Ana");
            let bo = entity_id(&core, "Bo");
            core.process_event(Event::OpenExpenseForm(None));
            core.process_event(Event::SetDraftAmount("12".into()));
            if mode == SplitMode::Custom {
                for id in [ana, bo] {
                    core.process_event(Event::SetCustomShare {
                        entity_id: id,
                        input: "6".into(),
                    });
                }
            }
            let mut draft = draft_from_vm(&core.view().editor);
            draft.split_among.push(ana);
            draft.custom.push(CustomShareDraft {
                entity_id: ana,
                input: "6".into(),
            });
            core.process_event(Event::UpdateDraft(draft));
            core.process_event(Event::SetDraftSplitMode(mode));
            let operation = persist_effects(&core, Event::SubmitExpense).remove(0);
            let expense = &operation.model.expenses[0];
            assert_eq!(expense.splits.len(), 2);
            let unique: BTreeSet<Uuid> =
                expense.splits.iter().map(|split| split.entity_id).collect();
            assert_eq!(unique.len(), 2);
            let balances = accounting::exact_balances(
                expense.ledger_id,
                &operation.model.expenses,
                &operation.model.settlements,
            );
            let sum = balances.values().fold(
                accounting::Exact::from_integer(num_bigint::BigInt::from(0)),
                |sum, value| sum + value,
            );
            assert_eq!(
                sum,
                accounting::Exact::from_integer(num_bigint::BigInt::from(0))
            );
        }
    }

    #[test]
    fn sub_cent_settlement_is_rejected() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        add_expense(&core, "12");
        core.process_event(Event::OpenSettle);
        core.process_event(Event::SetSettleFrom(Some(bo)));
        core.process_event(Event::SetSettleTo(Some(ana)));
        core.process_event(Event::SetSettleAmount("0.001".into()));

        let effects = core.process_event_raw(Event::RecordSettlement);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        let vm = core.view();
        assert_eq!(vm.screen, Screen::Settle);
        assert_eq!(vm.settle.amount_text, "0.001");
        assert_eq!(
            vm.settle.error.as_deref(),
            Some("The amount must be a whole number of EUR cents.")
        );
    }

    #[test]
    fn sub_cent_fixed_share_is_rejected() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetDraftAmount("12".into()));
        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "0.001".into(),
        });

        let effects = core.process_event_raw(Event::SubmitExpense);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("The amount must be a whole number of EUR cents.")
        );
        assert_eq!(core.view().screen, Screen::Editor);
    }

    #[test]
    fn save_failure_without_active_operation_is_ignored() {
        let core = setup_two_entities();
        let unknown = PersistOperation {
            change_id: Uuid::new_v4(),
            attempt_id: 0,
            staging: SaveStaging::LegacyOptimistic,
            expected_version: 0,
            model: Model::default(),
            events: vec![],
        };
        core.process_event(save_failed(&core, &unknown));
        assert_eq!(core.view().error, None);

        // With no retry installed, ordinary mutations still work.
        let succeeded = persist_effects(
            &core,
            Event::AddEntity {
                display_name: "Cleo".into(),
            },
        );
        assert_eq!(succeeded.len(), 1);
        assert_eq!(core.view().entities.len(), 3);

        // A late failure after that success is equally inert.
        core.process_event(save_failed(&core, &succeeded[0]));
        assert_eq!(core.view().error, None);
        assert!(raw_persist_effects(&core, Event::RetrySave).is_empty());
    }

    #[test]
    fn duplicate_failure_does_not_create_concurrent_retries() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, Event::SelectEntity(ana)).remove(0);
        core.process_event(save_failed(&core, &operation));

        let first = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(first.len(), 1);
        // The first matching result resolves this attempt.
        core.process_event(save_failed(&core, &operation));
        core.process_event(Event::DismissError);
        assert_eq!(core.view().recovery_message.as_deref(), Some(SAVE_ERROR));
        // A duplicate now has no active ID and cannot reinstall Retry state.
        core.process_event(save_failed(&core, &operation));
        assert_eq!(core.view().recovery_message.as_deref(), Some(SAVE_ERROR));

        // Only after that resolution can another single attempt start.
        let second = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].change_id, operation.change_id);
        core.process_event(save_succeeded(&core, &operation));
    }

    #[test]
    fn ledger_load_hydration_dedups_stored_splits() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let ledger_id = core.view().ledgers[0].id;
        let effects = core.process_event_raw(Event::SwitchLedger(ledger_id));
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadLedger(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        let half = domain::Ratio::equal_share(2).unwrap();
        let expense = Expense {
            id: Uuid::new_v4(),
            ledger_id,
            description: "duplicate".into(),
            paid_by: ana,
            amount: bigdecimal::BigDecimal::from(12),
            currency: "EUR".into(),
            datetime: Utc::now(),
            splits: vec![
                domain::Split {
                    entity_id: ana,
                    kind: SplitKind::Ratio(half.clone()),
                },
                domain::Split {
                    entity_id: ana,
                    kind: SplitKind::Ratio(half.clone()),
                },
                domain::Split {
                    entity_id: bo,
                    kind: SplitKind::Ratio(half),
                },
            ],
            split_mode: SplitMode::Equal,
        };
        let effects = core.process_event(Event::LedgerLoaded {
            ledger_id,
            generation,
            data: LedgerData {
                expenses: vec![expense],
                settlements: vec![],
            },
        });
        let operation = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Persist(operation) => Some(operation.operation),
                _ => None,
            })
            .unwrap();
        let hydrated = &operation.model.expenses[0];
        assert_eq!(hydrated.splits.len(), 2);
        assert_eq!(
            accounting::share_of(hydrated, ana),
            accounting::Exact::from_integer(6.into())
        );
        let balances = accounting::exact_balances(
            ledger_id,
            &operation.model.expenses,
            &operation.model.settlements,
        );
        let sum = balances.values().fold(
            accounting::Exact::from_integer(num_bigint::BigInt::from(0)),
            |sum, value| sum + value,
        );
        assert_eq!(
            sum,
            accounting::Exact::from_integer(num_bigint::BigInt::from(0))
        );

        // The startup restrict/load path applies the same keep-first rule.
        let mut restarted = operation.model.clone();
        restarted.expenses[0].splits.push(domain::Split {
            entity_id: ana,
            kind: SplitKind::Ratio(domain::Ratio::equal_share(2).unwrap()),
        });
        restarted.restrict_to_current_ledger();
        assert_eq!(restarted.expenses[0].splits.len(), 2);
    }

    #[test]
    fn keep_after_stale_delete_ack_restores_missing_expense() {
        let core = setup_two_entities();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let delete_version = core.view().dispute_review.unwrap().choices[2].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id: delete_version,
        });
        let delete_operation =
            raw_persist_effects(&core, Event::ResolveDeleteExpense { expense_id }).remove(0);
        core.process_event(save_failed(&core, &delete_operation));
        assert!(core.view().group.unwrap().expenses.is_empty());

        let retry = raw_persist_effects(&core, Event::RetrySave);
        assert_eq!(retry.len(), 1);
        core.process_event(Event::InjectTestDispute);
        core.process_event(save_succeeded(&core, &retry[0]));
        assert_eq!(core.view().disputes.len(), 1);
        assert!(core.view().group.unwrap().expenses.is_empty());

        let keep_version = core.view().dispute_review.unwrap().choices[0].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id: keep_version,
        });
        let keep_operation = persist_effects(
            &core,
            Event::ResolveKeepVersion {
                expense_id,
                version_id: keep_version,
            },
        )
        .remove(0);
        assert_eq!(keep_operation.model.expenses.len(), 1);
        assert_eq!(keep_operation.model.expenses[0].id, expense_id);
        let vm = core.view();
        assert_eq!(vm.group.unwrap().expenses.len(), 1);
        assert!(vm.disputes.is_empty());
    }

    #[test]
    fn ledger_load_failure_is_typed_and_retry_uses_a_fresh_generation() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let first = core.view().ledgers[0].id;
        core.process_event(Event::SetNewLedgerName("Second".into()));
        for id in [ana, bo] {
            core.process_event(Event::ToggleNewLedgerParticipant { id, checked: true });
        }
        core.process_event(Event::CreateLedger);
        let second = core.view().ledgers[1].id;

        let effects = core.process_event_raw(Event::SwitchLedger(first));
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadLedger(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        assert!(core.view().loading_ledger);
        assert_eq!(
            core.view()
                .ledgers
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            second,
            "the last good ledger stays visible during the read"
        );

        core.process_event(Event::LedgerLoadFailed {
            ledger_id: first,
            generation,
        });
        let vm = core.view();
        assert!(!vm.loading_ledger);
        assert_eq!(vm.ledger_load_error.unwrap().ledger_id, first);
        assert_eq!(
            vm.ledgers
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            second
        );

        let retry = core.process_event_raw(Event::RetryLedgerLoad);
        let operation = retry
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadLedger(operation) => Some(operation.operation.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(operation.ledger_id, first);
        assert!(operation.generation > generation);
        assert!(core.view().loading_ledger);
        assert!(core.view().ledger_load_error.is_none());
        let duplicate = core.process_event_raw(Event::RetryLedgerLoad);
        assert!(
            !duplicate
                .iter()
                .any(|effect| matches!(effect, Effect::ReadLedger(_)))
        );

        core.process_event(Event::LedgerLoaded {
            ledger_id: first,
            generation: operation.generation,
            data: LedgerData {
                expenses: vec![],
                settlements: vec![],
            },
        });
        let vm = core.view();
        assert!(!vm.loading_ledger);
        assert!(vm.ledger_load_error.is_none());
        assert_eq!(
            vm.ledgers
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            first
        );
    }

    #[test]
    fn resume_draft_preserves_the_same_ledger_and_editing_expense() {
        let core = setup_two_entities();
        let created = add_expense_description(&core, "Original", "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::OpenExpenseForm(Some(expense_id)));
        core.process_event(Event::SetDraftDescription("Draft kept".into()));
        core.process_event(Event::SetDraftAmount("13".into()));
        core.process_event(Event::Navigate(Screen::GroupDetail));
        assert_eq!(core.view().draft_open, Some(Some(expense_id)));

        core.process_event(Event::ResumeDraft);
        let vm = core.view();
        assert_eq!(vm.screen, Screen::Editor);
        assert_eq!(vm.editor.editing, Some(expense_id));
        assert_eq!(vm.editor.description, "Draft kept");
        assert_eq!(vm.editor.amount_text, "13");
        assert_eq!(vm.draft_open, None);

        core.process_event(Event::Navigate(Screen::GroupDetail));
        core.process_event(Event::OpenExpenseForm(Some(expense_id)));
        assert_eq!(core.view().editor.description, "Original");
        assert_eq!(core.view().editor.amount_text, "12");
        assert_eq!(core.view().draft_open, None);
    }

    #[test]
    fn resume_draft_rejects_a_different_ledger() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftDescription("Keep".into()));
        core.process_event(Event::Navigate(Screen::GroupDetail));
        core.process_event(Event::SetNewLedgerName("Other".into()));
        for id in [ana, bo] {
            core.process_event(Event::ToggleNewLedgerParticipant { id, checked: true });
        }
        core.process_event(Event::CreateLedger);
        assert_eq!(core.view().draft_open, None);
        core.process_event(Event::ResumeDraft);
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert_eq!(core.view().editor.description, "Keep");
    }

    #[test]
    fn revise_disputed_version_opens_a_normal_update_editor() {
        let core = setup_two_entities();
        let created = add_expense_description(&core, "Original", "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let review = core.view().dispute_review.unwrap();
        let chosen = review.choices[1].clone();

        core.process_event(Event::ReviseDisputedVersion {
            expense_id,
            version_id: Uuid::new_v4(),
        });
        assert_eq!(core.view().screen, Screen::Dispute);

        core.process_event(Event::ReviseDisputedVersion {
            expense_id,
            version_id: chosen.version_id,
        });
        let vm = core.view();
        assert_eq!(vm.screen, Screen::Editor);
        assert_eq!(vm.editor.editing, Some(expense_id));
        assert_eq!(vm.editor.description, chosen.summary);

        core.process_event(Event::SetDraftDescription("Revised".into()));
        let operation = raw_persist_effects(&core, Event::SubmitExpense).remove(0);
        assert_eq!(operation.events[0].event_type, "expense.updated");
        assert_eq!(operation.model.expenses[0].description, "Revised");
        assert_eq!(core.view().disputes.len(), 1);
        core.process_event(save_succeeded(&core, &operation));
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert_eq!(core.view().disputes.len(), 1);
    }

    #[test]
    fn preview_flags_are_exact_and_separate_from_participant_selection() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("12".into()));
        let vm = core.view();
        assert!(vm.editor.preview_valid);
        assert!(vm.editor.assigned_ok);
        assert!(vm.editor.can_save);

        for id in [ana, bo] {
            core.process_event(Event::ToggleDraftParticipant { id, checked: false });
        }
        let vm = core.view();
        assert!(vm.editor.preview_valid);
        assert!(!vm.editor.assigned_ok);
        assert!(!vm.editor.can_save);

        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "12".into(),
        });
        core.process_event(Event::SetCustomShare {
            entity_id: bo,
            input: "1/1".into(),
        });
        let vm = core.view();
        assert!(!vm.editor.preview_valid);
        assert!(vm.editor.assigned_ok);
        assert!(vm.editor.can_save);

        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "20".into(),
        });
        core.process_event(Event::SetCustomShare {
            entity_id: bo,
            input: String::new(),
        });
        let vm = core.view();
        assert!(!vm.editor.preview_valid);
        assert!(!vm.editor.assigned_ok);
        assert!(
            vm.editor.bar[0].fraction > 1.0,
            "the VM may expose an invalid fraction; only the UI clamps it"
        );
    }

    #[test]
    fn empty_and_invalid_amount_previews_use_exact_poc_em_dashes() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        let vm = core.view();
        assert_eq!(vm.editor.each_text, "— each");
        assert_eq!(vm.editor.assigned_text, "— of —");
        assert_eq!(vm.editor.remainder_text, "— remaining");
        assert_eq!(vm.editor.bar.len(), 2);
        assert!(vm.editor.bar.iter().all(|segment| segment.fraction == 0.0));
        assert!(!vm.editor.preview_valid);
        assert!(!vm.editor.assigned_ok);

        for id in [ana, bo] {
            core.process_event(Event::ToggleDraftParticipant { id, checked: false });
        }
        assert_eq!(
            core.view().editor.save_hint,
            "Select at least one participant."
        );
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        let vm = core.view();
        assert_eq!(vm.editor.each_text, "— each");
        assert_eq!(vm.editor.assigned_text, "— of —");
        assert_eq!(vm.editor.remainder_text, "— remaining");
        assert!(vm.editor.bar.iter().all(|segment| segment.fraction == 0.0));

        core.process_event(Event::SetDraftAmount("not-a-number".into()));
        let vm = core.view();
        assert_eq!(vm.editor.each_text, "— each");
        assert_eq!(vm.editor.assigned_text, "— of —");
        assert_eq!(vm.editor.remainder_text, "— remaining");
        assert!(vm.editor.bar.iter().all(|segment| segment.fraction == 0.0));

        core.process_event(Event::SetDraftAmount("12".into()));
        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "6".into(),
        });
        core.process_event(Event::SetCustomShare {
            entity_id: bo,
            input: "6".into(),
        });
        let vm = core.view();
        assert!(vm.editor.preview_valid);
        assert!(vm.editor.assigned_ok);
        assert!(vm.editor.bar.iter().any(|segment| segment.fraction > 0.0));
    }

    #[test]
    fn review_stays_open_until_the_last_dispute_closes_and_delete_needs_no_pick() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        add_expense_description(&core, "First", "12");
        let created = add_expense_description(&core, "Second", "13");
        let first = created.model.expenses[0].clone();
        let second = created.model.expenses[1].clone();
        let first_version = Uuid::new_v4();
        let mut model = created.model.clone();
        model.session.disputes = vec![
            manual_dispute(&first, ana, first_version),
            manual_dispute(&second, ana, Uuid::new_v4()),
        ];
        model.session.screen = Screen::Dispute;
        model.session.reviewing_dispute = Some(first.id);
        let core = TestCore(Core::new_with(BorrowChecker, model));

        core.process_event(Event::PickDisputeVersion {
            expense_id: first.id,
            version_id: first_version,
        });
        let keep = raw_persist_effects(
            &core,
            Event::ResolveKeepVersion {
                expense_id: first.id,
                version_id: first_version,
            },
        )
        .remove(0);
        assert_eq!(core.view().screen, Screen::Dispute);
        assert_eq!(core.view().disputes.len(), 2);
        core.process_event(save_succeeded(&core, &keep));

        let vm = core.view();
        assert_eq!(vm.screen, Screen::Dispute);
        assert_eq!(vm.disputes.len(), 1);
        assert_eq!(vm.disputes[0].expense_id, second.id);
        assert_eq!(vm.dispute_review.unwrap().expense_id, second.id);

        // No pick is required for Delete. The last close returns Home.
        let delete = raw_persist_effects(
            &core,
            Event::ResolveDeleteExpense {
                expense_id: second.id,
            },
        )
        .remove(0);
        assert_eq!(delete.events[0].event_type, "expense.deleted");
        core.process_event(save_succeeded(&core, &delete));
        let vm = core.view();
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert!(vm.disputes.is_empty());
    }

    #[test]
    fn split_mode_switch_restores_selection_and_preserves_custom_text() {
        let core = setup_two_entities();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        let vm = core.view();
        assert_eq!(custom_input(&vm.editor, ana), "1/1");
        assert_eq!(custom_input(&vm.editor, bo), "");

        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "6".into(),
        });
        core.process_event(Event::SetCustomShare {
            entity_id: bo,
            input: "6".into(),
        });
        core.process_event(Event::SetDraftSplitMode(SplitMode::Equal));
        let vm = core.view();
        assert!(participant_checked(&vm.editor, ana));
        assert!(participant_checked(&vm.editor, bo));
        assert_eq!(custom_input(&vm.editor, ana), "6");
        assert_eq!(custom_input(&vm.editor, bo), "6");

        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        let vm = core.view();
        assert_eq!(custom_input(&vm.editor, ana), "1/1");
        assert_eq!(custom_input(&vm.editor, bo), "");

        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "4".into(),
        });
        core.process_event(Event::SetCustomShare {
            entity_id: bo,
            input: String::new(),
        });
        core.process_event(Event::SetDraftSplitMode(SplitMode::Equal));
        let vm = core.view();
        assert!(participant_checked(&vm.editor, ana));
        assert!(!participant_checked(&vm.editor, bo));
        assert_eq!(custom_input(&vm.editor, ana), "4");

        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        let vm = core.view();
        assert_eq!(
            custom_input(&vm.editor, ana),
            "4",
            "matching sets preserve custom text instead of re-materializing 1/N"
        );
        assert!(vm.editor.can_save);
        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: String::new(),
        });
        assert!(!core.view().editor.can_save);
        core.process_event(Event::SetCustomShare {
            entity_id: ana,
            input: "1".into(),
        });
        assert!(core.view().editor.can_save);

        core.process_event(Event::SetDraftSplitMode(SplitMode::Equal));
        core.process_event(Event::ToggleDraftParticipant {
            id: ana,
            checked: false,
        });
        assert!(!core.view().editor.can_save);
    }

    #[test]
    fn selection_save_failure_has_typed_copy_and_retries_only_the_session_write() {
        let core = setup_two_entities();
        let first = core.view().ledgers[0].id;
        core.process_event(Event::RenameLedger {
            ledger_id: first,
            new_display_name: "First".to_string(),
        });
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::SetNewLedgerName("Second".to_string()));
        for id in [ana, bo] {
            core.process_event(Event::ToggleNewLedgerParticipant { id, checked: true });
        }
        core.process_event(Event::CreateLedger);
        let second = core.view().ledgers[1].id;
        assert_eq!(core.view().group.unwrap().id, second);

        let effects = core.process_event_raw(Event::SwitchLedger(first));
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadLedger(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        let operation = raw_persist_effects(
            &core,
            Event::LedgerLoaded {
                ledger_id: first,
                generation,
                data: LedgerData {
                    expenses: vec![],
                    settlements: vec![],
                },
            },
        )
        .remove(0);
        assert!(operation.events.is_empty());
        assert_eq!(core.view().group.unwrap().id, first);

        core.process_event(save_failed(&core, &operation));
        let vm = core.view();
        assert_eq!(
            vm.group.unwrap().id,
            first,
            "the verified destination is retained"
        );
        assert_eq!(
            vm.selection_save_error.as_deref(),
            Some("Opened First, but couldn't save your selection. Try again.")
        );
        assert_eq!(vm.recovery_message, vm.selection_save_error);

        let retry = raw_persist_effects(&core, Event::RetrySave).remove(0);
        assert_same_frozen_change(&retry, &operation);
        assert!(retry.events.is_empty());
        core.process_event(save_succeeded(&core, &retry));
        assert_eq!(core.view().selection_save_error, None);
        assert_eq!(core.view().recovery_message, None);
    }

    #[test]
    fn management_outcome_distinguishes_published_from_cancelled() {
        let core = setup_two_entities();
        let ledger_id = core.view().ledgers[0].id;
        let published = raw_persist_effects(
            &core,
            Event::RenameLedger {
                ledger_id,
                new_display_name: "Renamed".to_string(),
            },
        )
        .remove(0);
        core.process_event(save_succeeded(&core, &published));
        let outcome = core.view().management_outcome.unwrap();
        assert_eq!(outcome.change_id, published.change_id);
        assert_eq!(outcome.kind, ManagementOperationKind::RenameGroup);
        assert_eq!(outcome.target_id, ledger_id);
        assert_eq!(outcome.outcome, ManagementOutcome::Published);

        let authoritative = published.model.clone();
        let stale = raw_persist_effects(
            &core,
            Event::RenameLedger {
                ledger_id,
                new_display_name: "Stale".to_string(),
            },
        )
        .remove(0);
        assert_eq!(core.view().management_outcome, None);
        core.process_event(save_failed(&core, &stale));
        core.process_event_raw(Event::CancelSave);
        core.process_event(reconciled(&core, authoritative));

        let outcome = core.view().management_outcome.unwrap();
        assert_eq!(outcome.change_id, stale.change_id);
        assert_eq!(outcome.kind, ManagementOperationKind::RenameGroup);
        assert_eq!(outcome.outcome, ManagementOutcome::Cancelled);
        assert_eq!(core.view().group.unwrap().display_name, "Renamed");
    }
}
