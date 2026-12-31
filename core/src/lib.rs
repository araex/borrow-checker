//! BorrowChecker shared core (MVP).
//!
//! A [Crux](https://redbadger.github.io/crux/) app: the shell sends [`Event`]s
//! in, the core folds them into the [`Model`] and returns [`Effect`]s for the
//! shell. The spec-shaped [`ViewModel`] contains only host-formatted display
//! strings plus raw editor inputs.
//!
//! Domain model (coordinated Group-only delivery): Groups are the sole
//! expense-sharing concept — there is no parent Group/Ledger split and no
//! global entity directory. Members, actors and every financial record are
//! scoped to a Group UUID; duplicate display names are allowed and identity
//! is always the member UUID. Every persisted change carries an explicit
//! causal `basis`, and [`replay::validate_candidate`] is the full-candidate
//! validator storage runs before any Git integration or import.

pub mod accounting;
pub mod domain;
pub mod logfmt;
#[cfg(test)]
mod management_tests;
pub mod replay;
#[cfg(test)]
mod replay_tests;
pub mod secret;
pub mod settlement;
pub mod splitwise;
pub mod validation;
pub mod view;
pub mod wire;

pub use secret::SecretString;
pub use validation::{
    RemoveBlockReason, SUPPORTED_CURRENCIES, remove_block_reason, remove_block_reason_copy,
};
pub use view::*;

use std::collections::{BTreeMap, BTreeSet};

use bigdecimal::BigDecimal;
use chrono::{DurationRound, Utc};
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
    CustomShareDraft, Dispute, DomainEvent, EventEnvelope, Expense, ExpenseDraft, Group,
    NewGroupDraft, Screen, SettleDraft, Settlement, SplitChoiceRow, SplitChoicesDraft, SplitKind,
    SplitMode, StagedPerson,
};

/// Application state owned by the core.
///
/// Invariant: `expenses`/`settlements` hold only the *current* group's
/// records in the live view — everything else is loaded from storage on
/// demand. Group metadata (with local members) is always in memory.
/// `record_heads`/`heads` index the causal graph: record ID → head event IDs
/// (for `previous` links) and group ID → head change IDs (for `basis`
/// capture). `disputes` are derived from the envelope DAG during replay.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Model {
    /// Storage version of the last committed state.
    #[serde(default)]
    pub version: u64,
    #[serde(default)]
    pub groups: Vec<Group>,
    #[serde(default)]
    pub expenses: Vec<Expense>,
    #[serde(default)]
    pub settlements: Vec<Settlement>,
    /// Record ID → causal head event IDs. Commands link `previous` to these;
    /// replay maintains them incrementally in causal order.
    #[serde(default)]
    pub record_heads: BTreeMap<Uuid, BTreeSet<Uuid>>,
    /// Group ID → maximal causal head change IDs of the validated snapshot.
    /// Commands capture these as their `basis` exactly once.
    #[serde(default)]
    pub heads: BTreeMap<Uuid, BTreeSet<Uuid>>,
    /// Open disputes derived from replay: expense records with more than one
    /// causal head. Refreshed on load/sync; live resolutions remove the
    /// resolved entry on acknowledgment.
    #[serde(default)]
    pub disputes: Vec<Dispute>,
    #[serde(default)]
    pub session: Session,
}

impl Model {
    /// Rebuild the domain model from a persisted event log through the
    /// full-candidate validator, so replay and live processing cannot drift
    /// and invalid history is rejected whole. Session state is device-local
    /// and stays default; the shell stamps the authoritative storage version
    /// afterwards.
    pub fn replay(envelopes: &[EventEnvelope]) -> Result<Model, String> {
        replay::validate_candidate(envelopes)
    }

    /// Shared removal predicate for management projections and commands.
    pub fn remove_block_reason(
        &self,
        group_id: Uuid,
        member_id: Uuid,
    ) -> Option<RemoveBlockReason> {
        remove_block_reason(self, group_id, member_id)
    }

    pub fn group(&self, group_id: Uuid) -> Option<&Group> {
        self.groups.iter().find(|group| group.id == group_id)
    }

    /// The selected local identity in a group, when it is an active member.
    pub fn selected_identity(&self, group_id: Uuid) -> Option<Uuid> {
        let member_id = self.session.identities.get(&group_id).copied()?;
        self.group(group_id)
            .and_then(|group| group.member(member_id))
            .filter(|member| !member.removed)
            .map(|member| member.id)
    }

    /// Display name of a member record. Member IDs are dataset-wide unique,
    /// so the search across groups is unambiguous.
    pub fn member_name(&self, member_id: Uuid) -> String {
        self.groups
            .iter()
            .find_map(|group| group.member(member_id))
            .map(|member| member.display_name.clone())
            .unwrap_or_else(|| "Unknown member".to_string())
    }

    /// Storage is trusted, but hydration sanitizes identity duplicates so a
    /// hand-crafted or older document cannot subtract one member twice.
    pub fn sanitize_expense_splits(expenses: &mut [Expense]) {
        for expense in expenses {
            let mut seen = BTreeSet::new();
            expense
                .money
                .splits
                .retain(|split| seen.insert(split.member_id));
        }
    }

    /// Keep only the current group's expenses/settlements (used when loading
    /// the full persisted state from storage).
    pub fn restrict_to_current_group(&mut self) {
        if let Some(group_id) = self.session.current_group {
            self.expenses.retain(|e| e.group_id == group_id);
            self.settlements.retain(|s| s.group_id == group_id);
        } else {
            self.expenses.clear();
            self.settlements.clear();
        }
        self.session.records_loaded_for = self.session.current_group;
        Self::sanitize_expense_splits(&mut self.expenses);
    }

    /// A fresh device has no current group, which would leave the onboarding
    /// identity gate with an empty member list even when the store holds
    /// groups (e.g. adopted from a primed remote); default to the first group
    /// so its members can be picked.
    pub fn ensure_current_group(&mut self) {
        if self.session.current_group.is_none() {
            self.session.current_group = self.groups.first().map(|g| g.id);
        }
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
    /// The storage reducer rejected the candidate change (domain validation).
    Rejected(String),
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
    pub clear_new_group: bool,
    pub draft_revision: u64,
    pub settle_revision: u64,
    pub new_group_revision: u64,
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
    CreateGroup,
    /// Splitwise CSV import into an existing group (expenses in one change).
    ImportSplitwise,
    RenameGroup,
    SetHomeCurrency,
    AddMember,
    /// Identity-gate join: add a new member and select it as this device's
    /// identity in the group in the same atomic change.
    JoinAsNewMember,
    RemoveMember,
}

/// Core-owned outcome continuation. It is keyed to the original target and
/// editable revision, retained across sheet navigation, and consumed once by
/// the matching acknowledgment.
/// A Splitwise export staged for the mapping step, with the live
/// column→member mapping (one entry per person column, `None` = unassigned)
/// and the column currently being edited in the picker.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingImport {
    pub group_id: Uuid,
    pub export: splitwise::SplitwiseExport,
    pub mapping: Vec<Option<Uuid>>,
    pub editing_row: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ManagementContinuation {
    pub change_id: Uuid,
    pub kind: ManagementOperationKind,
    pub target_id: Uuid,
    pub member_id: Option<Uuid>,
    pub created_member_ids: Vec<Uuid>,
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
        member_id: pending.member_id,
        created_member_ids: pending.created_member_ids.clone(),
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
            .groups
            .iter()
            .find(|group| group.id == selection.group_id)
            .map(|group| group.display_name.as_str())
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
    pub group_id: Uuid,
    pub member_id: Uuid,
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
    pub group_id: Uuid,
}

/// Explicit `previous`/`corrects` overrides for single-payload changes
/// (dispute resolutions link every head and name the corrected change).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChangeLinks {
    pub previous: Vec<Uuid>,
    pub corrects: Option<Uuid>,
}

/// One cached daily FX rate table. Session-only: never persisted, never
/// synced (fx-multi-currency design D9).
#[derive(Debug, Clone, PartialEq)]
pub struct FxRateTable {
    /// The provider's rate date (ISO 8601 date).
    pub date: String,
    /// Currency → rate per 1 unit of the base currency, as exact decimals.
    pub rates: BTreeMap<String, BigDecimal>,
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
    /// In-memory daily FX rate tables keyed by base currency. Session-only:
    /// refetched on the next launch (fx-multi-currency design D9).
    #[serde(skip)]
    pub fx_rates: BTreeMap<String, FxRateTable>,
    /// Bases with an in-flight fetch, so a render never double-requests.
    #[serde(skip)]
    pub fx_rates_pending: BTreeSet<String>,
    /// Bases whose last fetch failed. Not auto-retried on every render; a
    /// later session (or an explicit refresh) retries them.
    #[serde(skip)]
    pub fx_rates_failed: BTreeSet<String>,
    pub screen: Screen,
    /// Selected local identity per Group: group ID → member ID. Membership is
    /// group-local; a device convenience picker never implies shared members.
    #[serde(default)]
    pub identities: BTreeMap<Uuid, Uuid>,
    pub current_group: Option<Uuid>,
    pub editing_expense: Option<Uuid>,
    pub draft: ExpenseDraft,
    /// Draft snapshot taken when the split screen opens. Transient: Back from
    /// the split screen restores it (discarding that visit's changes), Done
    /// drops it. Never persisted.
    #[serde(skip)]
    pub split_screen_snapshot: Option<ExpenseDraft>,
    /// Transition notice shown after a mode switch restored a different
    /// selection ("Restored your earlier selection for this split."). Cleared
    /// on the next split edit or screen close. Transient, never persisted.
    #[serde(skip)]
    pub split_transition_notice: String,
    pub settle: SettleDraft,
    /// Proposed settlement plans from `Event::ProposeSettlementPlan`, one per
    /// currency with nonzero balances. Transient: holds the computed plans
    /// until the user confirms or dismisses them.
    #[serde(skip)]
    pub settlement_plans: Vec<settlement::SettlementPlan>,
    /// The group these plans were computed for. Used to reject stale plans
    /// after a group switch.
    #[serde(skip)]
    pub settlement_plans_group: Option<Uuid>,
    /// Per-currency errors from the last `ProposeSettlementPlan`. Currencies
    /// that failed are excluded from `settlement_plans` but their errors are
    /// shown alongside successful plans.
    #[serde(skip)]
    pub settlement_plan_errors: Vec<(String, String)>,
    /// Entire management draft is transient, including staged people and IDs.
    #[serde(skip)]
    pub new_group: NewGroupDraft,
    /// Settings' atomic new-member input and its continuation revision.
    #[serde(skip)]
    pub add_person_name: String,
    #[serde(skip)]
    pub add_person_group: Option<Uuid>,
    #[serde(skip)]
    pub add_person_revision: u64,
    #[serde(skip)]
    pub management_revision: u64,
    #[serde(skip)]
    pub rename_group: Option<Uuid>,
    #[serde(skip)]
    pub rename_name: String,
    #[serde(skip)]
    pub rename_revision: u64,
    #[serde(skip)]
    pub rename_error: Option<String>,
    #[serde(skip)]
    pub remove_rejection: Option<RemoveRejection>,
    /// E2e-fixture disputes (transient, never persisted). Derived disputes
    /// live in [`Model::disputes`]; the review flows search both.
    #[serde(skip)]
    pub fixture_disputes: Vec<Dispute>,
    /// The dispute shown on Screen::Dispute (also transient).
    #[serde(skip)]
    pub reviewing_dispute: Option<Uuid>,
    /// Full-screen destination to restore after review Back/resolution.
    #[serde(skip)]
    pub dispute_return_screen: Option<Screen>,
    /// Dismissible general error banner, independent of save recovery.
    #[serde(skip)]
    pub error: Option<String>,
    /// Splitwise CSV import validation error, shown inline in the import
    /// sheet (transient; cleared on the next import attempt).
    #[serde(skip)]
    pub import_error: Option<String>,
    /// A parsed Splitwise export staged for the name-mapping step, plus the
    /// current column→member mapping. Session-only: never persisted.
    #[serde(skip)]
    pub pending_import: Option<PendingImport>,
    /// Recovery copy is projected from typed save state, not generic errors.
    #[serde(skip)]
    pub(crate) recovery_error: Option<String>,
    /// Startup load failure — the whole screen shows Retry.
    #[serde(skip)]
    pub load_error: Option<String>,
    /// Sync bookkeeping (arrives from storage via the shell).
    #[serde(skip)]
    pub pending_sync: u32,
    /// A local domain change was committed for persist and no sync report has
    /// since shown it pushed. Bridges the gap before the first sync report:
    /// `pending_sync` is only written by `Event::Synced`.
    #[serde(skip)]
    pub unsynced_local: bool,
    /// Monotonic count of local domain commits, compared against
    /// `sync_change_baseline` so a sync report cannot clear a change that was
    /// committed while that sync was in flight.
    #[serde(skip)]
    pub local_change_seq: u64,
    /// `local_change_seq` captured when the current sync attempt started.
    #[serde(skip)]
    pub sync_change_baseline: u64,
    #[serde(skip)]
    pub syncing: bool,
    #[serde(skip)]
    pub sync_error: Option<String>,
    #[serde(skip)]
    pub sync_attempt: u64,
    /// Last finished sync (integrated anything, pushed) — the sync report.
    #[serde(skip)]
    pub last_sync: Option<(bool, bool)>,
    /// Backend-setup form state (first run / change backend).
    #[serde(skip)]
    pub setup_backend: String,
    #[serde(skip)]
    pub setup_remote_url: String,
    /// PAT for https remotes, or SSH private-key contents for ssh remotes.
    /// Secret-typed so `Debug`/`Display` (and thus logs) never leak it.
    #[serde(skip)]
    pub setup_secret: SecretString,
    #[serde(skip)]
    pub setup_passphrase: SecretString,
    #[serde(skip)]
    pub setup_error: Option<String>,
    #[serde(skip)]
    pub setup_busy: bool,
    /// The frozen save candidate. Confirmed retries re-send the SAME change;
    /// unknown outcomes are looked up and stale candidates are reconciled,
    /// never replayed. Boxing breaks the Model → Session → operation cycle.
    #[serde(skip)]
    pub pending_retry: Option<Box<PersistOperation>>,
    /// Destination of an in-flight atomic group switch. The current group
    /// and its records do not change until the matching GroupLoaded arrives.
    #[serde(skip)]
    pub pending_group: Option<Uuid>,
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
    /// Identifies the group whose records are actually loaded in memory.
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
    /// Generation of the latest group-load request (ABA protection).
    #[serde(skip)]
    pub group_generation: u64,
    /// Retained destination for RetryGroupLoad after a failed on-demand read.
    #[serde(skip)]
    pub failed_group: Option<Uuid>,
    /// A draft left by navigating away from the editor. Transient interim
    /// state: outer Some = show Resume draft; inner = editing expense (None =
    /// new expense). `draft_group` prevents resuming it in another group.
    #[serde(skip)]
    pub draft_open: Option<Option<Uuid>>,
    #[serde(skip)]
    pub draft_group: Option<Uuid>,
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
    pub(crate) new_group_revision: u64,
}

/// Events the shell can send to the core.
// Keep save failures by value. The large variant is infrequent and boxing it
// would needlessly change the public shell API.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    // Navigation / session
    Navigate(Screen),
    /// Select the local identity (member record) in one group.
    SelectIdentity {
        group_id: Uuid,
        member_id: Uuid,
    },
    /// Clear the selected local identity in one group.
    ResetIdentity {
        group_id: Uuid,
    },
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
    // Sync: one validated storage sync effect and its report.
    Sync,
    /// The shell answers a [`Effect::FetchFxRates`] request. `rates` are
    /// exact decimal strings per 1 unit of `base`; `date` is the provider's
    /// rate date. On failure `error` is set and nothing is cached, so a
    /// later need can retry (fx-multi-currency design D9).
    FxRatesLoaded {
        base: String,
        date: String,
        rates: Vec<(String, String)>,
        error: Option<String>,
    },
    /// The single sync report. `pending` lists event IDs still awaiting push;
    /// `model` carries the authoritatively reloaded state when the sync
    /// integrated remote changes.
    Synced {
        attempt_id: u64,
        integrated: usize,
        pushed: bool,
        pending: Vec<Uuid>,
        version: u64,
        model: Option<Box<Model>>,
        /// Open conflicts that gated the push (resolve-before-push).
        conflicts: usize,
        error: Option<String>,
    },
    // Backend setup (first run / change backend)
    EnterBackendSetup,
    SetSetupBackendKind(String),
    SetSetupRemoteUrl(String),
    SetSetupSecret(SecretString),
    SetSetupPassphrase(SecretString),
    SubmitBackendSetup,
    BackendOpened {
        ok: bool,
        error: Option<String>,
    },
    /// The shell's storage-removal attempt failed (guard rejection or an
    /// I/O error). Surface the message on the setup screen's error line;
    /// everything else stays untouched.
    StorageRemoveFailed(String),
    // Groups
    SwitchGroup(Uuid),
    SetNewGroupName(String),
    SetCreatorName(String),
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
    /// Atomically create the group and register its creator (self-authored).
    CreateGroup,
    /// Parse and stage a Splitwise CSV export for the name-mapping step.
    /// Nothing is persisted; the parsed export stays in the session until
    /// `ImportSplitwiseCsv` or `DismissImportError`.
    PrepareSplitwiseImport {
        group_id: Uuid,
        csv: String,
    },
    /// Import the prepared Splitwise export into an existing group: one atomic
    /// change of `expense.created` events, person columns mapped to members
    /// per the staged mapping.
    ImportSplitwiseCsv {
        group_id: Uuid,
    },
    /// Mark an export column as being mapped (the sheet opens the member picker).
    ImportMapRowTapped {
        row: usize,
    },
    /// Assign a member to the column currently being mapped. The same member
    /// may be assigned to several columns; their shares combine on import.
    ImportMappingSelected {
        member_id: Uuid,
    },
    /// Clear the inline Splitwise import error and discard any prepared import
    /// (sheet opened / input edited / sheet dismissed).
    DismissImportError,
    RenameGroup {
        group_id: Uuid,
        new_display_name: String,
    },
    /// Set the group's home currency (fx-multi-currency design D6).
    SetHomeCurrency {
        group_id: Uuid,
        home_currency: String,
    },
    /// Add a new group-local member record by display name. Duplicate names
    /// are allowed; identity is the fresh member UUID.
    AddMember {
        group_id: Uuid,
        name: String,
    },
    /// Identity-gate join (invited to a group, no local identity selected
    /// yet): atomically add a new member record by display name and select it
    /// as this device's identity in the group. The change is self-authored by
    /// the new member, like `CreateGroup`'s creator. With an identity already
    /// selected this behaves like [`Event::AddMember`].
    JoinGroupAsNewMember {
        group_id: Uuid,
        name: String,
    },
    RenameMember {
        group_id: Uuid,
        member_id: Uuid,
        new_display_name: String,
    },
    RemoveMember {
        group_id: Uuid,
        member_id: Uuid,
    },
    // Expenses
    OpenExpenseForm(Option<Uuid>),
    ResumeDraft,
    /// Discard the in-progress expense draft or edit (back from the expense
    /// form), so it can no longer be resumed.
    DiscardDraft,
    /// Snapshot the draft when the split screen opens, so Back from that
    /// screen can restore it exactly (custom-row existence affects save
    /// semantics, so the snapshot must be core-side, not rebuilt from
    /// display models).
    SnapshotSplitDraft,
    /// Close the split screen. `restore: true` (Back) puts the snapshot back,
    /// discarding the visit's changes; `restore: false` (Done) keeps the live
    /// draft and drops the snapshot.
    CloseSplitScreen {
        restore: bool,
    },
    UpdateDraft(ExpenseDraft),
    SetDraftDescription(String),
    SetDraftAmount(String),
    SetDraftCurrency(String),
    /// Optional fixed conversion rate to the home currency (fx design: the
    /// target is always home, there is no target chooser).
    SetDraftRate(String),
    SetDraftDatetime(String),
    SetDraftPayer(Option<Uuid>),
    SetDraftSplitMode(SplitMode),
    ToggleDraftParticipant {
        id: Uuid,
        checked: bool,
    },
    SetCustomShare {
        member_id: Uuid,
        input: String,
    },
    /// Explicitly remove a stale custom row after its member was removed.
    RemoveDraftCustomRow {
        member_id: Uuid,
    },
    SubmitExpense,
    DeleteExpense(Uuid),
    // History (loaded from storage on demand)
    LoadHistory,
    HistoryLoaded {
        generation: u64,
        entries: Vec<EventEnvelope>,
    },
    // Per-group records (loaded from storage on demand)
    GroupLoaded {
        group_id: Uuid,
        generation: u64,
        data: GroupData,
    },
    GroupLoadFailed {
        group_id: Uuid,
        generation: u64,
    },
    RetryGroupLoad,
    // Settlement
    /// Open the record-payment sheet for one reviewed transfer. Parties and
    /// the obligation currency are fixed at open; the amount is prefilled to
    /// the full open obligation. The sheet itself is shell-side state.
    OpenSettle {
        group_id: Uuid,
        from: Uuid,
        to: Uuid,
        currency: String,
        open_amount_cents: i64,
    },
    SetSettleAmount(String),
    RecordSettlement,
    /// Close/Back on the record-payment sheet before saving: discard the
    /// draft. Session-only — no domain change, nothing persisted; proposed
    /// plans stay for the Balances tab.
    DismissSettle,
    /// Compute a proven-minimum (or heuristic fallback) settlement plan for
    /// the current group, across all currencies with nonzero balances.
    ProposeSettlementPlan,
    // Disputes (derived from the envelope DAG; InjectTestDispute is a
    // transient e2e fixture over the same review flows)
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

/// The records of one group (expenses + settlements), loaded on demand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupData {
    pub expenses: Vec<Expense>,
    pub settlements: Vec<Settlement>,
}

/// Operation asking the shell to load one group's records from storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadGroupOperation {
    pub group_id: Uuid,
    pub generation: u64,
}

impl Operation for ReadGroupOperation {
    type Output = GroupData;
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

/// Operation asking the shell to run one validated storage sync. The shell
/// calls `Storage::sync()` (which invokes the core reducer on the complete
/// candidate before any ref mutation) and answers with [`Event::Synced`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncOperation {
    pub attempt_id: u64,
}

impl Operation for SyncOperation {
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

/// Operation asking the shell to fetch the daily FX rate table for one base
/// currency from the provider (exchangerate-api.com v4, the PoC's provider).
/// The
/// shell answers with [`Event::FxRatesLoaded`]. Requested lazily on first
/// need and cached in memory for the session only — never persisted, never
/// synced (fx-multi-currency design D8/D9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchFxRatesOperation {
    /// The base currency to fetch the table for (rates are per 1 unit of base).
    pub base: String,
}

impl Operation for FetchFxRatesOperation {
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
    ReadGroup(ReadGroupOperation),
    Notify(NotifyOperation),
    Sync(SyncOperation),
    OpenBackend(OpenBackendOperation),
    FetchFxRates(FetchFxRatesOperation),
}

// ---------------------------------------------------------------------------
// The Crux app
// ---------------------------------------------------------------------------

/// The BorrowChecker core.
#[derive(Debug, Default)]
pub struct BorrowChecker;

pub(crate) const SAVE_ERROR: &str = "Couldn't save locally. The change wasn't saved. Try again.";
pub(crate) const CHECKING_SAVE_OUTCOME: &str = "Checking whether your change was saved…";
pub(crate) const SAVE_OUTCOME_CHECK_FAILED: &str = "Couldn't check whether your change was saved.";
pub(crate) const SAVED_DATA_CHANGED: &str =
    "Saved data changed. Review your changes and try again.";
pub(crate) const REFRESH_SAVE_ERROR: &str = "Couldn't refresh saved data. Try again.";
pub(crate) const SAVE_INTEGRITY_ERROR: &str =
    "Saved data doesn't match this change. Refresh saved data and try again.";
pub(crate) const EXPENSE_CHANGED: &str =
    "This expense changed since you opened it. Review the conflict, then try again.";
const GROUP_SWITCH_BUSY: &str = "Wait for the group to finish loading before making changes.";
const VERSIONS_CHANGED: &str = "The versions changed while saving. Review again.";
const DRAFT_GROUP_MISMATCH: &str =
    "This draft belongs to another group. Return to that group before saving.";
const NO_IDENTITY: &str = "Choose who you are in this group before making changes.";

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
/// state changes (group switch, expense edit, manual settlement) so a stale
/// plan cannot be recorded against outdated balances.
fn clear_settlement_plans(model: &mut Model) {
    model.session.settlement_plans.clear();
    model.session.settlement_plans_group = None;
    model.session.settlement_plan_errors.clear();
}

/// Check whether the proposed plans are still valid for the current state.
/// Returns an error message if stale, None if valid. Opening a record-payment
/// sheet clears stale plans so the shell re-proposes from current balances;
/// confirmation additionally re-checks the draft's own open obligation.
fn settlement_plans_stale_error(model: &Model, group_id: Uuid) -> Option<String> {
    if model.session.settlement_plans.is_empty() {
        return None;
    }
    // Plans must belong to the current group.
    if model.session.settlement_plans_group != Some(group_id) {
        return Some("Balances changed. Generate a new plan.".to_string());
    }
    // Recompute current balances and compare against the plan's input snapshot.
    let exact = accounting::exact_balances(group_id, &model.expenses, &model.settlements);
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

/// The current open obligation for one transfer pair in a currency,
/// recomputed from live balances with the same deterministic plan search the
/// proposal uses. `None` when no plan can be computed for the currency;
/// `Some(0)` when the pair no longer has a direct transfer. Confirmation
/// compares this against the amount captured when the sheet opened.
fn current_open_obligation_cents(
    model: &Model,
    group_id: Uuid,
    from: Uuid,
    to: Uuid,
    currency: &str,
) -> Option<i64> {
    let exact = accounting::exact_balances(group_id, &model.expenses, &model.settlements);
    let payable = accounting::payable_balances(&exact, currency);
    let deadline = std::time::Instant::now() + settlement::DEFAULT_REQUEST_BUDGET;
    let plan = settlement::propose_plan(&payable, currency, deadline).ok()?;
    Some(
        plan.transfers
            .iter()
            .find(|transfer| transfer.from == from && transfer.to == to)
            .map(|transfer| transfer.amount_cents)
            .unwrap_or(0),
    )
}

/// Live validation of the record-payment sheet's amount input: well-formed,
/// positive, a whole payment unit, within the amount limit and not above the
/// open obligation captured when the sheet opened. Blank input carries no
/// live error (confirmation re-validates); the stored text keeps what the
/// user typed, with the decimal separator normalized.
fn live_settle_amount_error(model: &Model, amount_text: &str) -> Option<String> {
    let draft = &model.session.settle;
    let currency = draft.currency.clone();
    if amount_text.trim().is_empty() {
        return None;
    }
    let Some(amount) = validation::parse_amount_input(amount_text) else {
        return Some(format!(
            "The amount must be a positive number in {currency}."
        ));
    };
    if amount <= 0 {
        return Some(format!(
            "The amount must be a positive number in {currency}."
        ));
    }
    if validation::amount_too_large(&amount) {
        return Some("The amount is too large.".to_string());
    }
    if !validation::is_whole_payment_unit(&amount) {
        return Some(validation::payment_unit_error(&currency));
    }
    let cents = accounting::exact_decimal(&amount) * BigInt::from(100);
    if cents > accounting::Exact::from_integer(BigInt::from(draft.open_amount_cents)) {
        return Some(format!(
            "The amount exceeds the open balance of {} {currency}.",
            accounting::format_cents_bigint(&BigInt::from(draft.open_amount_cents))
        ));
    }
    None
}

fn bump_new_group_revision(model: &mut Model) {
    model.session.new_group_revision = model.session.new_group_revision.wrapping_add(1);
}

fn bump_management_revision(model: &mut Model) {
    model.session.management_revision = model.session.management_revision.wrapping_add(1);
}

/// Commands require a selected local identity in the group: new app changes
/// are never authored by "unknown".
#[allow(clippy::result_large_err)]
fn require_actor(model: &mut Model, group_id: Uuid) -> Result<Uuid, Command<Effect, Event>> {
    match model.selected_identity(group_id) {
        Some(actor) => Ok(actor),
        None => {
            model.session.error = Some(NO_IDENTITY.to_string());
            Err(render::render())
        }
    }
}

fn recompute_new_group_person_error(model: &mut Model) {
    let error = model
        .session
        .new_group
        .staged_people
        .iter()
        .filter(|person| person.selected)
        .find(|person| person.name.trim().is_empty())
        .map(|_| "Enter a name.".to_string());
    model.session.new_group.person_error = error;
}

fn dedup_draft(draft: &mut ExpenseDraft) {
    let mut participants = BTreeSet::new();
    draft.split_among.retain(|id| participants.insert(*id));
    let mut shares = BTreeSet::new();
    draft.custom.retain(|share| shares.insert(share.member_id));
}

/// Initialize the split editor memory from the legacy draft fields when it is
/// absent (older serialized drafts and shell-built drafts). Only the active
/// choice becomes visited; rows exist solely for members in play (included or
/// carrying input text), so a never-included member leaves no stale reference.
fn ensure_split_choices(draft: &mut ExpenseDraft, roster: &[Uuid]) {
    if draft.split_choices.is_some() {
        return;
    }
    let mode = draft.split_mode;
    let mut choices = SplitChoicesDraft::default();
    match mode {
        SplitMode::Equal => {
            let mut seen = BTreeSet::new();
            choices.equal = Some(
                draft
                    .split_among
                    .iter()
                    .filter(|id| seen.insert(**id))
                    .map(|id| SplitChoiceRow {
                        member_id: *id,
                        included: true,
                        input: String::new(),
                    })
                    .collect(),
            );
        }
        SplitMode::Custom | SplitMode::Remainder => {
            let mut seen = BTreeSet::new();
            let mut rows: Vec<SplitChoiceRow> = Vec::new();
            // Roster order first, then any extra (stale) IDs in vec order.
            for id in roster
                .iter()
                .chain(draft.custom.iter().map(|share| &share.member_id))
            {
                if !seen.insert(*id) {
                    continue;
                }
                let share = draft.custom.iter().find(|share| share.member_id == *id);
                let decoded = match (mode, share) {
                    // A legacy remainder "0" row is an explicit exclusion: it
                    // leaves no memory row (rechecking later starts at Auto).
                    (SplitMode::Remainder, Some(share))
                        if validation::is_zero_amount(&share.input) =>
                    {
                        None
                    }
                    (SplitMode::Remainder, Some(share)) => Some(SplitChoiceRow {
                        member_id: *id,
                        included: true,
                        input: share.input.clone(),
                    }),
                    (SplitMode::Remainder, None) => None,
                    // A legacy custom blank row is an exclusion.
                    (SplitMode::Custom, Some(share)) if share.input.trim().is_empty() => None,
                    (SplitMode::Custom, Some(share)) => Some(SplitChoiceRow {
                        member_id: *id,
                        included: true,
                        input: share.input.clone(),
                    }),
                    (SplitMode::Custom, None) => None,
                    (SplitMode::Equal, _) => None,
                };
                if let Some(row) = decoded {
                    rows.push(row);
                }
            }
            *choices.rows_mut(mode) = Some(rows);
            choices.last_advanced = Some(mode);
        }
    }
    draft.split_choices = Some(choices);
}

/// Encode choice rows into the legacy `custom` vec for one advanced mode:
/// an unchecked remainder row is an explicit zero (legacy exclusion), an
/// unchecked custom row is blank (legacy exclusion), included rows keep their
/// raw text.
fn encode_legacy_rows(mode: SplitMode, rows: &[SplitChoiceRow]) -> Vec<CustomShareDraft> {
    rows.iter()
        .map(|row| CustomShareDraft {
            member_id: row.member_id,
            input: match (mode, row.included) {
                (SplitMode::Remainder, false) => "0".to_string(),
                (_, false) => String::new(),
                (_, true) => row.input.clone(),
            },
        })
        .collect()
}

/// Project the split editor memory onto the legacy draft fields so existing
/// validation, saving and callers keep reading the active choice. `split_among`
/// always mirrors the equal choice once visited; `custom` mirrors the active
/// advanced choice (left untouched while Equal is active).
fn sync_split_projection(draft: &mut ExpenseDraft) {
    let Some(choices) = draft.split_choices.clone() else {
        return;
    };
    if let Some(rows) = &choices.equal {
        draft.split_among = rows
            .iter()
            .filter(|row| row.included)
            .map(|row| row.member_id)
            .collect();
    }
    let mode = draft.split_mode;
    if mode != SplitMode::Equal
        && let Some(rows) = choices.rows(mode)
    {
        draft.custom = encode_legacy_rows(mode, rows);
    }
    dedup_draft(draft);
}

/// Whether two row sets pick different members (compared by UUID, never by
/// position or name).
fn membership_differs(a: &[SplitChoiceRow], b: &[SplitChoiceRow]) -> bool {
    let picked = |rows: &[SplitChoiceRow]| {
        rows.iter()
            .filter(|row| row.included)
            .map(|row| row.member_id)
            .collect::<BTreeSet<_>>()
    };
    picked(a) != picked(b)
}

/// Activate `target`, materializing it from the current choice on first visit
/// and restoring its own memory exactly afterwards (the reviewed `changeMode`
/// rules). Returns the transition notice when a restore changes the selection.
fn change_split_mode(draft: &mut ExpenseDraft, target: SplitMode) -> Option<String> {
    let source_mode = draft.split_mode;
    if source_mode == target {
        return None;
    }
    let currency = draft.currency.clone();
    let notice = {
        let choices = draft.split_choices.as_mut()?;
        let source_rows = choices.rows(source_mode).clone().unwrap_or_default();
        if choices.rows(target).is_some() {
            let target_rows = choices.rows(target).clone().unwrap_or_default();
            membership_differs(&source_rows, &target_rows)
                .then(|| "Restored your earlier selection for this split.".to_string())
        } else {
            // First visit: copy participation; excluded people stay excluded.
            // Checked valid positive fixed amounts copy verbatim; every other
            // checked recipient becomes Auto (remainder target) or a literal
            // 1/N fraction (custom target), where N counts only checked
            // non-fixed recipients. Entering Equal copies inclusion only.
            let source_advanced = source_mode != SplitMode::Equal;
            let is_fixed = |row: &SplitChoiceRow| {
                source_advanced
                    && row.included
                    && matches!(
                        validation::parse_share_input(&row.input, &currency),
                        Ok(Some(SplitKind::Fixed(_)))
                    )
            };
            let n = source_rows
                .iter()
                .filter(|row| row.included && !is_fixed(row))
                .count();
            let materialized: Vec<SplitChoiceRow> = source_rows
                .iter()
                .filter(|row| row.included || !row.input.trim().is_empty())
                .map(|row| {
                    if !row.included || target == SplitMode::Equal {
                        SplitChoiceRow {
                            member_id: row.member_id,
                            included: row.included,
                            input: String::new(),
                        }
                    } else if is_fixed(row) {
                        SplitChoiceRow {
                            member_id: row.member_id,
                            included: true,
                            input: row.input.clone(),
                        }
                    } else {
                        SplitChoiceRow {
                            member_id: row.member_id,
                            included: true,
                            input: if target == SplitMode::Custom {
                                format!("1/{n}")
                            } else {
                                String::new()
                            },
                        }
                    }
                })
                .collect();
            *choices.rows_mut(target) = Some(materialized);
            None
        }
    };
    draft.split_mode = target;
    if target != SplitMode::Equal
        && let Some(choices) = draft.split_choices.as_mut()
    {
        choices.last_advanced = Some(target);
    }
    notice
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
        Event::SelectIdentity { .. }
            | Event::ResetIdentity { .. }
            | Event::SwitchGroup(_)
            | Event::RetryGroupLoad
            | Event::GroupLoaded { .. }
            | Event::CreateGroup
            | Event::ImportSplitwiseCsv { .. }
            | Event::RenameGroup { .. }
            | Event::SetHomeCurrency { .. }
            | Event::AddMember { .. }
            | Event::JoinGroupAsNewMember { .. }
            | Event::RenameMember { .. }
            | Event::RemoveMember { .. }
            | Event::SubmitExpense
            | Event::DeleteExpense(_)
            | Event::RecordSettlement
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
                        | ManagementOperationKind::JoinAsNewMember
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
/// rebuilding from history (via [`replay::validate_candidate`]), so the two
/// can never drift. `group_id` scopes group-level payloads that carry no
/// group reference of their own (e.g. `group.renamed`).
pub fn apply_domain_event(model: &mut Model, group_id: Uuid, payload: &DomainEvent) {
    match payload {
        DomainEvent::GroupCreated {
            group_id: id,
            display_name,
        } => {
            if !model.groups.iter().any(|g| g.id == *id) {
                model.groups.push(Group {
                    id: *id,
                    display_name: display_name.clone(),
                    members: Vec::new(),
                    home_currency: None,
                });
            }
        }
        DomainEvent::GroupRenamed { display_name } => {
            if let Some(group) = model.groups.iter_mut().find(|g| g.id == group_id) {
                group.display_name = display_name.clone();
            }
        }
        DomainEvent::GroupHomeCurrencySet { home_currency } => {
            if let Some(group) = model.groups.iter_mut().find(|g| g.id == group_id) {
                group.home_currency = Some(home_currency.clone());
            }
        }
        DomainEvent::MemberAdded {
            member_id,
            display_name,
        } => {
            if let Some(group) = model.groups.iter_mut().find(|g| g.id == group_id)
                && !group.members.iter().any(|m| m.id == *member_id)
            {
                group.members.push(domain::Member {
                    id: *member_id,
                    display_name: display_name.clone(),
                    removed: false,
                });
            }
        }
        DomainEvent::MemberRenamed {
            member_id,
            display_name,
        } => {
            if let Some(group) = model.groups.iter_mut().find(|g| g.id == group_id)
                && let Some(member) = group.members.iter_mut().find(|m| m.id == *member_id)
            {
                member.display_name = display_name.clone();
            }
        }
        DomainEvent::MemberRemoved { member_id } => {
            if let Some(group) = model.groups.iter_mut().find(|g| g.id == group_id)
                && let Some(member) = group.members.iter_mut().find(|m| m.id == *member_id)
            {
                // Tombstone: the record stays so history keeps the name.
                member.removed = true;
            }
        }
        DomainEvent::ExpenseCreated { expense } => {
            if let Some(existing) = model.expenses.iter_mut().find(|e| e.id == expense.id) {
                *existing = expense.clone();
            } else {
                model.expenses.push(expense.clone());
            }
        }
        DomainEvent::ExpenseUpdated {
            expense_id,
            expense,
        } => {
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
        DomainEvent::ExpenseResolved {
            expense_id,
            outcome,
        } => match outcome {
            domain::ResolutionOutcome::Replacement { expense } => {
                if let Some(index) = model.expenses.iter().position(|e| e.id == *expense_id) {
                    model.expenses[index] = expense.clone();
                } else {
                    // A deletion may have won the in-memory race; keep restores it.
                    model.expenses.push(expense.clone());
                }
            }
            domain::ResolutionOutcome::Deletion => {
                model.expenses.retain(|e| e.id != *expense_id);
            }
        },
        DomainEvent::SettlementRecorded { settlement } => {
            if !model.settlements.iter().any(|s| s.id == settlement.id) {
                model.settlements.push(settlement.clone());
            }
        }
    }
}

/// Apply one envelope to a model, maintaining the causal indexes
/// (`record_heads` for `previous` links, `heads` for `basis` capture). Shared
/// by live command application and validated replay.
pub fn apply_envelope(model: &mut Model, envelope: &EventEnvelope) {
    apply_domain_event(model, envelope.group_id, &envelope.payload);
    let record_id = envelope.record_id();
    let record_heads = model.record_heads.entry(record_id).or_default();
    for previous in &envelope.previous {
        record_heads.remove(previous);
    }
    record_heads.insert(envelope.id);
    let group_heads = model.heads.entry(envelope.group_id).or_default();
    for basis in &envelope.basis {
        group_heads.remove(basis);
    }
    group_heads.insert(envelope.change_id);
}

/// Apply a batch of envelopes to a model in the given order. Live command
/// application and validated replay both funnel through [`apply_envelope`].
pub fn apply_envelopes(model: &mut Model, envelopes: &[EventEnvelope]) {
    for envelope in envelopes {
        apply_envelope(model, envelope);
    }
}

/// Record a domain change: build the envelope batch with change metadata
/// captured exactly once (change ID, actor, timestamp, causal basis,
/// previous links), mutate, persist, then refresh history so the Activity
/// tab includes the committed change. `session` applies device-local session
/// mutations only; domain state goes through [`apply_envelope`].
fn domain_change(
    model: &mut Model,
    group_id: Uuid,
    by: Uuid,
    payload: DomainEvent,
) -> Command<Effect, Event> {
    domain_change_batch(model, group_id, by, vec![payload], None).0
}

/// Batch variant for call sites with no device-local session side effects.
fn domain_change_batch(
    model: &mut Model,
    group_id: Uuid,
    by: Uuid,
    payloads: Vec<DomainEvent>,
    deferred: Option<DeferredAction>,
) -> (Command<Effect, Event>, Uuid) {
    domain_change_with_id(model, group_id, by, payloads, |_| {}, deferred, None)
}

/// Variant used when navigation, management publication or dispute cleanup
/// must wait for the matching ack. A batch has one change ID and version bump.
/// `links` overrides `previous`/`corrects` for single-payload changes
/// (dispute resolutions); all metadata is captured once and frozen into the
/// operation, so retries re-send identical envelopes.
fn domain_change_with_id(
    model: &mut Model,
    group_id: Uuid,
    by: Uuid,
    payloads: Vec<DomainEvent>,
    session: impl FnOnce(&mut Model),
    deferred: Option<DeferredAction>,
    links: Option<ChangeLinks>,
) -> (Command<Effect, Event>, Uuid) {
    debug_assert!(links.is_none() || payloads.len() <= 1);
    // Capture change metadata exactly once: timestamp, causal basis (the
    // maximal heads of the validated group snapshot) and change ID. The
    // timestamp is truncated to whole seconds so the serialized envelope
    // matches the storage canonical profile (YYYY-MM-DDTHH:MM:SSZ).
    let at = Utc::now()
        .duration_trunc(chrono::Duration::seconds(1))
        .unwrap_or_else(|_| Utc::now());
    let basis: Vec<Uuid> = model
        .heads
        .get(&group_id)
        .map(|heads| heads.iter().copied().collect())
        .unwrap_or_default();
    let change_id = match &deferred {
        Some(DeferredAction::Management(continuation)) => continuation.change_id,
        _ => Uuid::new_v4(),
    };
    // Allocate every envelope ID once. Each record links to its own prior
    // heads; later envelopes in the same batch see earlier updates.
    let mut next_record_heads = model.record_heads.clone();
    let mut envelopes: Vec<EventEnvelope> = Vec::with_capacity(payloads.len());
    for payload in payloads {
        let record_id = payload.record_id().unwrap_or(group_id);
        let previous: Vec<Uuid> = match &links {
            Some(links) => links.previous.clone(),
            None => next_record_heads
                .get(&record_id)
                .map(|heads| heads.iter().copied().collect())
                .unwrap_or_default(),
        };
        let envelope = EventEnvelope {
            id: Uuid::new_v4(),
            change_id,
            group_id,
            event_type: payload.event_type().to_string(),
            payload,
            at,
            by: by.to_string(),
            previous,
            basis: basis.clone(),
            corrects: links.as_ref().and_then(|links| links.corrects),
        };
        let heads = next_record_heads.entry(record_id).or_default();
        for previous in &envelope.previous {
            heads.remove(previous);
        }
        heads.insert(envelope.id);
        envelopes.push(envelope);
    }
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
            apply_envelope(&mut operation.model, envelope);
        }
        session(&mut operation.model);
        operation.model.version = expected_version + 1;
    } else {
        for envelope in &operation.events {
            apply_envelope(model, envelope);
        }
        session(model);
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
                operation.model.session.draft_group = None;
                operation.model.session.revising_dispute = None;
                model.session.pending_nav = Some(DeferredNavigation {
                    change_id,
                    screen: return_screen,
                    clear_editor: true,
                    clear_settle: false,
                    clear_new_group: false,
                    draft_revision: model.session.draft_revision,
                    settle_revision: model.session.settle_revision,
                    new_group_revision: model.session.new_group_revision,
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
                    clear_new_group: false,
                    draft_revision: model.session.draft_revision,
                    settle_revision: model.session.settle_revision,
                    new_group_revision: model.session.new_group_revision,
                });
            }
            DeferredAction::Management(continuation) => {
                model.session.management_outcome = None;
                if continuation.kind == ManagementOperationKind::CreateGroup {
                    // The live creation draft remains editable until ack; only
                    // the persisted candidate starts with a clean draft.
                    operation.model.session.screen = Screen::GroupDetail;
                    operation.model.session.new_group = NewGroupDraft::default();
                    model.session.pending_nav = Some(DeferredNavigation {
                        change_id,
                        screen: Screen::GroupDetail,
                        clear_editor: false,
                        clear_settle: false,
                        clear_new_group: true,
                        draft_revision: model.session.draft_revision,
                        settle_revision: model.session.settle_revision,
                        new_group_revision: model.session.new_group_revision,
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
                    .disputes
                    .retain(|open| open.expense_id != dispute.expense_id);
                operation
                    .model
                    .session
                    .fixture_disputes
                    .retain(|open| open.expense_id != dispute.expense_id);
                // Persist the same navigation the live ack will compute:
                // review while any dispute remains, then restore the origin.
                let next_review = next_review_for_group(&operation.model, dispute.group_id);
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
    if !operation.events.is_empty() {
        // A domain change is committed for persist: the session holds unsynced
        // local changes until a sync report shows nothing remains. Session-only
        // writes never set this — persist_only carries no events, and the
        // session-only domain_change_with_id callers (e.g. SelectIdentity)
        // pass empty payloads.
        model.session.unsynced_local = true;
        model.session.local_change_seq = model.session.local_change_seq.wrapping_add(1);
    }
    let command = render::render().then(persist_command(operation));
    (command, change_id)
}

/// Build one atomic group-creation candidate from the transient draft. The
/// group and its creator membership share one change ID, one timestamp and an
/// empty basis; the creator authors the change (`member_id == by`). Selected
/// staged people become group-local member records in the same change.
fn create_group(model: &mut Model) -> Command<Effect, Event> {
    let draft = model.session.new_group.clone();
    let name = draft.name.trim().to_string();
    let creator_name = draft.creator_name.trim().to_string();
    if draft.person_error.is_some() {
        model.session.new_group.show_errors = true;
        return render::render();
    }
    if name.is_empty() || creator_name.is_empty() {
        model.session.new_group.show_errors = true;
        return render::render();
    }
    // Backstop: the view already disables Submit and shows the duplicate
    // warning up front; refuse here too so no path can create a duplicate.
    if model.groups.iter().any(|group| group.display_name == name) {
        model.session.new_group.show_errors = true;
        return render::render();
    }
    let selected_staged: Vec<StagedPerson> = draft
        .staged_people
        .iter()
        .filter(|person| person.selected)
        .cloned()
        .collect();
    for person in &selected_staged {
        if person.name.trim().is_empty() {
            model.session.new_group.person_error = Some("Enter a name.".to_string());
            model.session.new_group.show_errors = true;
            return render::render();
        }
    }

    let group_id = Uuid::new_v4();
    let creator_id = Uuid::new_v4();
    let mut created_member_ids = vec![creator_id];
    let mut payloads = vec![
        DomainEvent::GroupCreated {
            group_id,
            display_name: name,
        },
        DomainEvent::MemberAdded {
            member_id: creator_id,
            display_name: creator_name,
        },
    ];
    for person in &selected_staged {
        let member_id = Uuid::new_v4();
        created_member_ids.push(member_id);
        payloads.push(DomainEvent::MemberAdded {
            member_id,
            display_name: person.name.trim().to_string(),
        });
    }
    let continuation = ManagementContinuation {
        change_id: Uuid::new_v4(),
        kind: ManagementOperationKind::CreateGroup,
        target_id: group_id,
        member_id: Some(creator_id),
        created_member_ids,
        name: draft.name.trim().to_string(),
        draft_revision: model.session.new_group_revision,
    };
    domain_change_with_id(
        model,
        group_id,
        creator_id,
        payloads,
        move |candidate| {
            candidate.session.current_group = Some(group_id);
            candidate.session.records_loaded_for = Some(group_id);
            candidate.session.identities.insert(group_id, creator_id);
            candidate.session.screen = Screen::GroupDetail;
            // The destination starts empty in memory. The shell's disk merge
            // retains every other group's records in the serialized snapshot.
            candidate.expenses.clear();
            candidate.settlements.clear();
        },
        Some(DeferredAction::Management(continuation)),
        None,
    )
    .0
}

/// Shared failure path for the Splitwise import: an inline error in the
/// import sheet plus a re-render, never a persisted change.
fn import_fail(model: &mut Model, message: String) -> Command<Effect, Event> {
    model.session.import_error = Some(message);
    render::render()
}

/// Parse and validate a Splitwise CSV export and stage it for the name-mapping
/// step. Nothing is persisted here; the mapping defaults to name-similarity
/// suggestions (`splitwise::suggest_mapping`) and the user adjusts it in the
/// sheet before `ImportSplitwiseCsv`.
fn prepare_splitwise_import(
    model: &mut Model,
    group_id: Uuid,
    csv: String,
) -> Command<Effect, Event> {
    model.session.import_error = None;
    model.session.pending_import = None;
    let members = model.group(group_id).map(|group| group.active_member_ids());
    let members = match members {
        Some(members) => members,
        None => {
            return import_fail(
                model,
                "This group is no longer available. Choose another group.".to_string(),
            );
        }
    };
    let export = match splitwise::parse(&csv) {
        Ok(export) => export,
        Err(error) => return import_fail(model, error),
    };
    if export.rows.is_empty() {
        return import_fail(
            model,
            "The export contains no expense rows to import.".to_string(),
        );
    }
    // Only people involved in some transaction (non-zero net in some row) need
    // a member; there must be enough active members for them, but the group
    // may have more members than the export (they just aren't imported).
    let involved = export.involved();
    let involved_count = involved.iter().filter(|&&i| i).count();
    if involved_count > members.len() {
        let active = members.len();
        return import_fail(
            model,
            format!(
                "The export has {involved_count} people involved in expenses, but this group has only {active} active {}.",
                if active == 1 { "member" } else { "members" },
            ),
        );
    }
    let member_names: Vec<String> = members.iter().map(|id| model.member_name(*id)).collect();
    let mapping: Vec<Option<Uuid>> = splitwise::suggest_mapping(&export.people, &member_names)
        .into_iter()
        .zip(involved.iter())
        .map(|(suggestion, &is_involved)| {
            if is_involved {
                suggestion.map(|member_index| members[member_index])
            } else {
                None
            }
        })
        .collect();
    model.session.pending_import = Some(PendingImport {
        group_id,
        export,
        mapping,
        editing_row: None,
    });
    render::render()
}

/// Mark an export column as being mapped (the sheet switches to the picker).
fn import_map_row_tapped(model: &mut Model, row: usize) -> Command<Effect, Event> {
    if let Some(pending) = &mut model.session.pending_import
        && row < pending.mapping.len()
    {
        pending.editing_row = Some(row);
    }
    render::render()
}

/// Assign a member to the column currently being mapped. The same member may
/// stay assigned to other columns as well — several export columns can map to
/// one member and their shares combine on import.
fn import_mapping_selected(model: &mut Model, member_id: Uuid) -> Command<Effect, Event> {
    if let Some(pending) = &mut model.session.pending_import
        && let Some(row) = pending.editing_row
    {
        pending.mapping[row] = Some(member_id);
        pending.editing_row = None;
    }
    render::render()
}

/// Import the prepared Splitwise export into an existing group as one atomic
/// change of `expense.created` events (see `splitwise`). The export's person
/// columns map to members per the staged mapping (column i → mapping[i]).
/// The change is authored by the current local identity in the group.
fn import_splitwise_csv(model: &mut Model, group_id: Uuid) -> Command<Effect, Event> {
    model.session.import_error = None;
    let pending = match model.session.pending_import.take() {
        Some(pending) => pending,
        None => {
            return import_fail(
                model,
                "The export is no longer loaded. Choose the file again.".to_string(),
            );
        }
    };
    if pending.group_id != group_id {
        return import_fail(
            model,
            "The export was prepared for another group. Choose the file again.".to_string(),
        );
    }
    let members = model.group(group_id).map(|group| group.active_member_ids());
    let members = match members {
        Some(members) => members,
        None => {
            return import_fail(
                model,
                "This group is no longer available. Choose another group.".to_string(),
            );
        }
    };
    // Like require_actor, but the failure is an inline import error (the
    // general banner would not point at the import sheet).
    let by = match model.selected_identity(group_id) {
        Some(by) => by,
        None => return import_fail(model, NO_IDENTITY.to_string()),
    };
    let export = &pending.export;
    let involved = export.involved();
    let involved_count = involved.iter().filter(|&&i| i).count();
    if involved_count > members.len() {
        let active = members.len();
        return import_fail(
            model,
            format!(
                "The export has {involved_count} people involved in expenses, but this group has only {active} active {}.",
                if active == 1 { "member" } else { "members" },
            ),
        );
    }
    // Column i maps to mapping[i]. Only involved columns need a mapping; they
    // must be assigned to active members. Several columns may map to the same
    // member — their shares combine. The mapping is an injection: members not
    // matched to any export person are simply not part of the import.
    let mut column_member: Vec<Option<Uuid>> = Vec::with_capacity(export.people.len());
    for (i, slot) in pending.mapping.iter().enumerate() {
        if !involved[i] {
            column_member.push(None);
            continue;
        }
        match slot {
            Some(id) if members.contains(id) => column_member.push(Some(*id)),
            _ => {
                return import_fail(
                    model,
                    "Match every person involved in expenses to a member first.".to_string(),
                );
            }
        }
    }
    let expenses = match export.expenses(group_id, &column_member) {
        Ok(expenses) => expenses,
        Err(error) => return import_fail(model, error),
    };
    let count = expenses.len();
    if count == 0 {
        // An empty change has no events; storage rejects those, so fail here
        // with a clear message instead.
        return import_fail(
            model,
            "The export contains no expense rows to import.".to_string(),
        );
    }
    let what = if count == 1 {
        "1 expense".to_string()
    } else {
        format!("{count} expenses")
    };

    bump_management_revision(model);
    let continuation = ManagementContinuation {
        change_id: Uuid::new_v4(),
        kind: ManagementOperationKind::ImportSplitwise,
        target_id: group_id,
        member_id: None,
        created_member_ids: Vec::new(),
        name: what,
        draft_revision: model.session.management_revision,
    };
    domain_change_batch(
        model,
        group_id,
        by,
        expenses
            .into_iter()
            .map(|expense| DomainEvent::ExpenseCreated { expense })
            .collect(),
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
fn persist_selection(model: &mut Model, group_id: Uuid) -> Command<Effect, Event> {
    let command = persist_only(model);
    let change_id = model
        .session
        .active_save
        .expect("persist_only installs an active change ID");
    model.session.selection_save = Some(SelectionSave {
        change_id,
        group_id,
    });
    model.session.selection_save_error = None;
    command
}

fn publish_staged_candidate(model: &mut Model, operation: &PersistOperation) {
    let group_changed = model.session.current_group != operation.model.session.current_group;
    model.groups = operation.model.groups.clone();
    model.expenses = operation.model.expenses.clone();
    model.settlements = operation.model.settlements.clone();
    model.record_heads = operation.model.record_heads.clone();
    model.heads = operation.model.heads.clone();
    model.disputes = operation.model.disputes.clone();
    model.session.identities = operation.model.session.identities.clone();
    model.session.current_group = operation.model.session.current_group;
    model.restrict_to_current_group();
    if group_changed {
        clear_settlement_plans(model);
    }
}

/// All open disputes (derived + e2e fixture) for iteration.
fn all_disputes(model: &Model) -> impl Iterator<Item = &Dispute> {
    model
        .disputes
        .iter()
        .chain(model.session.fixture_disputes.iter())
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
        let new_group_changed = pending.clear_new_group
            && pending.new_group_revision != model.session.new_group_revision;
        if editor_changed {
            model.session.screen = Screen::Editor;
        } else if settle_changed {
            // A newer settle revision keeps both its sheet state and its
            // draft; the acknowledged operation must not navigate or clean
            // it up. The record-payment sheet is shell-side, so there is no
            // core screen to restore.
        } else if new_group_changed {
            // A newer creation revision keeps both its screen and its draft;
            // the acknowledged operation must not navigate or clean it up.
        } else {
            model.session.screen = pending.screen;
            if pending.clear_editor {
                model.session.editing_expense = None;
                model.session.reviewing_dispute = None;
                model.session.draft = ExpenseDraft::default();
                model.session.draft_open = None;
                model.session.draft_group = None;
                model.session.revising_dispute = None;
                model.session.dispute_return_screen = None;
                bump_draft_revision(model);
            }
            if pending.clear_settle {
                model.session.settle = SettleDraft::default();
                bump_settle_revision(model);
            }
            if pending.clear_new_group && !new_group_changed {
                model.session.new_group = NewGroupDraft::default();
                model.session.new_group_revision = model.session.new_group_revision.wrapping_add(1);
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
            .groups
            .iter()
            .find(|group| group.id == pending.target_id)
            .map(|group| group.display_name.clone())
            .unwrap_or_else(|| pending.name.clone());
        let person_name = pending
            .member_id
            .and_then(|id| {
                model
                    .groups
                    .iter()
                    .find_map(|group| group.member(id))
                    .map(|member| member.display_name.clone())
            })
            .unwrap_or_else(|| pending.name.clone());
        match pending.kind {
            ManagementOperationKind::SelectIdentity => {
                if pending.draft_revision == model.session.management_revision {
                    model.session.screen = Screen::GroupDetail;
                }
            }
            ManagementOperationKind::CreateGroup => {
                // Publication selects the creator identity in the new group.
                // The domain records already exist — from the staged candidate
                // on a direct ack, or from the authoritative reload on the
                // reconcile-publish path, which does not replay the
                // candidate's session closure.
                if let Some(creator) = pending.member_id {
                    let active = model
                        .group(pending.target_id)
                        .and_then(|group| group.member(creator))
                        .is_some_and(|member| !member.removed);
                    if active {
                        model.session.identities.insert(pending.target_id, creator);
                    }
                }
                announcement = Some(format!("{group_name} was created."));
            }
            ManagementOperationKind::ImportSplitwise => {
                // Import into an existing group: no navigation, no identity
                // change — just the announcement.
                announcement = Some(format!("Imported {} into {group_name}.", pending.name));
            }
            ManagementOperationKind::RenameGroup => {
                model.session.rename_error = None;
                if pending.draft_revision == model.session.rename_revision
                    && model.session.rename_group == Some(pending.target_id)
                {
                    model.session.rename_name.clear();
                    model.session.rename_group = None;
                }
                announcement = Some(format!("Group renamed to {group_name}."));
            }
            ManagementOperationKind::SetHomeCurrency => {
                // A fixed conversion rate is relative to the home currency:
                // changing home clears any conversion input on an open draft
                // for this group (fx design: the rate option must not survive
                // a home-currency change).
                if model.session.draft_group == Some(pending.target_id)
                    || model.session.current_group == Some(pending.target_id)
                {
                    model.session.draft.convert_currency.clear();
                    model.session.draft.rate_text.clear();
                    bump_draft_revision(model);
                }
                announcement = Some(format!("Home currency set to {}.", pending.name));
            }
            ManagementOperationKind::AddMember => {
                if pending.draft_revision == model.session.add_person_revision
                    && model.session.add_person_group == Some(pending.target_id)
                {
                    model.session.add_person_name.clear();
                    model.session.add_person_group = None;
                }
                announcement = Some(format!("{person_name} was added to {group_name}."));
            }
            ManagementOperationKind::JoinAsNewMember => {
                // On a gate join the candidate carried the new identity
                // (published above via `publish_staged_candidate`), so the new
                // member is now this device's selected member; only navigation
                // is deferred to the ack, like `SelectIdentity`. With a prior
                // identity this was a plain AddMember: no navigation.
                let joined =
                    model.session.identities.get(&pending.target_id) == pending.member_id.as_ref();
                if joined && pending.draft_revision == model.session.management_revision {
                    model.session.screen = Screen::GroupDetail;
                }
                announcement = Some(if joined {
                    format!("{person_name} joined {group_name}.")
                } else {
                    format!("{person_name} was added to {group_name}.")
                });
            }
            ManagementOperationKind::RemoveMember => {
                model.session.remove_rejection = None;
                announcement = Some(format!("{person_name} was removed from {group_name}."));
            }
        }
        record_management_outcome(model, &pending, ManagementOutcome::Published);
    }
    if resolve_matches {
        let pending = model.session.pending_resolve.take().expect("matched above");
        let unchanged = all_disputes(model)
            .find(|dispute| {
                dispute.expense_id == pending.dispute.expense_id
                    && dispute.group_id == pending.dispute.group_id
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
                .disputes
                .retain(|dispute| dispute.expense_id != pending.dispute.expense_id);
            model
                .session
                .fixture_disputes
                .retain(|dispute| dispute.expense_id != pending.dispute.expense_id);
            let next_review = next_review_for_group(model, pending.dispute.group_id);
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
            let current = model
                .disputes
                .iter_mut()
                .find(|dispute| dispute.expense_id == pending.dispute.expense_id)
                .or_else(|| {
                    model
                        .session
                        .fixture_disputes
                        .iter_mut()
                        .find(|dispute| dispute.expense_id == pending.dispute.expense_id)
                });
            if let Some(current) = current {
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

impl Session {
    /// The cached daily rate for converting 1 unit of `from` into `to`.
    /// Same-currency converts at exactly 1. None when the table for `from`
    /// is not cached (fx-multi-currency design D9).
    pub fn fx_rate(&self, from: &str, to: &str) -> Option<BigDecimal> {
        if from == to {
            return Some(BigDecimal::from(1));
        }
        self.fx_rates.get(from)?.rates.get(to).cloned()
    }
}

/// The base currencies whose daily tables the current group's overview
/// needs: every currency with nonzero exact balances that differs from the
/// home currency (fx-multi-currency design D4/D9).
fn fx_bases_needed(model: &Model, group_id: Uuid) -> Vec<String> {
    let home = validation::group_currency(model, group_id);
    let exact = accounting::exact_balances(group_id, &model.expenses, &model.settlements);
    let mut bases = BTreeSet::new();
    for ((_, currency), balance) in &exact {
        if currency != &home && balance.numer() != &BigInt::from(0) {
            bases.insert(currency.clone());
        }
    }
    bases.into_iter().collect()
}

/// Apply a shell's answer to a FetchFxRates request (fx-multi-currency
/// design D9): success caches the table for the session; failure caches
/// nothing and marks the base failed so renders do not retry-storm — a
/// later session (or an explicit refresh) retries.
fn apply_fx_rates_loaded(
    model: &mut Model,
    base: String,
    date: String,
    rates: Vec<(String, String)>,
    error: Option<String>,
) {
    model.session.fx_rates_pending.remove(&base);
    if error.is_some() {
        model.session.fx_rates_failed.insert(base);
    } else {
        model.session.fx_rates_failed.remove(&base);
        let table = FxRateTable {
            date,
            rates: rates
                .into_iter()
                .filter_map(|(currency, rate)| {
                    rate.parse::<BigDecimal>().ok().map(|rate| (currency, rate))
                })
                .collect(),
        };
        model.session.fx_rates.insert(base, table);
    }
}

/// Render, lazily requesting any missing daily FX tables for the current
/// group's overview: first need per session per base, at most one in-flight
/// per base, failed bases not auto-retried (fx-multi-currency design D9).
fn render_with_fx(model: &mut Model) -> Command<Effect, Event> {
    let mut command = render::render();
    let Some(group_id) = model.session.current_group else {
        return command;
    };
    if model.session.screen != Screen::GroupDetail {
        return command;
    }
    for base in fx_bases_needed(model, group_id) {
        if model.session.fx_rates.contains_key(&base)
            || model.session.fx_rates_pending.contains(&base)
            || model.session.fx_rates_failed.contains(&base)
        {
            continue;
        }
        model.session.fx_rates_pending.insert(base.clone());
        command = command.then(Command::notify_shell(FetchFxRatesOperation { base }).into());
    }
    command
}

fn editable_members(model: &Model, group_id: Uuid) -> Vec<Uuid> {
    model
        .group(group_id)
        .map(|group| group.active_member_ids())
        .unwrap_or_default()
}

fn revalidation_record_ids(model: &Model, operation: Option<&PersistOperation>) -> BTreeSet<Uuid> {
    let mut ids: BTreeSet<Uuid> = model.expenses.iter().map(|expense| expense.id).collect();
    ids.extend(model.settlements.iter().map(|settlement| settlement.id));
    ids.extend(all_disputes(model).map(|dispute| dispute.expense_id));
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
        ids.extend(operation.events.iter().map(|envelope| envelope.record_id()));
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

fn expense_target_available(model: &Model, group_id: Uuid, expense_id: Uuid) -> bool {
    model.session.records_loaded_for == Some(group_id)
        && model.groups.iter().any(|group| group.id == group_id)
        && model
            .expenses
            .iter()
            .any(|expense| expense.id == expense_id && expense.group_id == group_id)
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

fn next_review_for_group(model: &Model, group_id: Uuid) -> Option<Uuid> {
    all_disputes(model)
        .find(|dispute| dispute.group_id == group_id)
        .map(|dispute| dispute.expense_id)
}

fn current_dispute(model: &Model, expense_id: Uuid) -> Option<Dispute> {
    let group_id = model.session.current_group?;
    all_disputes(model)
        .find(|dispute| dispute.expense_id == expense_id && dispute.group_id == group_id)
        .cloned()
}

fn group_has_dispute(model: &Model) -> bool {
    model
        .session
        .current_group
        .is_some_and(|group_id| all_disputes(model).any(|dispute| dispute.group_id == group_id))
}

fn open_draft_membership_error(model: &Model) -> Option<String> {
    let group_id = model.session.draft_group?;
    validation::draft_membership_error(model, group_id, &model.session.draft)
}

fn refresh_open_draft_error(model: &mut Model) {
    let error = open_draft_membership_error(model);
    model.session.draft.error = error;
}

fn mark_draft_open(model: &mut Model) {
    if model.session.screen == Screen::Editor {
        model.session.draft_open = Some(model.session.editing_expense);
        model.session.draft_group = model.session.current_group;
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

/// Start an on-demand read without changing the current group or its records.
/// The retained last-good view stays visible until the matching response.
fn read_group_command(model: &mut Model, group_id: Uuid) -> Command<Effect, Event> {
    model.session.group_generation = model.session.group_generation.wrapping_add(1);
    let generation = model.session.group_generation;
    model.session.pending_group = Some(group_id);
    model.session.failed_group = None;
    Command::request_from_shell(ReadGroupOperation {
        group_id,
        generation,
    })
    .then_send(move |data| Event::GroupLoaded {
        group_id,
        generation,
        data,
    })
}

/// Build the `previous`/`corrects` override for a dispute resolution: every
/// current causal head of the expense record, and the losing concurrent
/// change (deterministic minimum change ID among the non-kept choices).
fn resolution_links(model: &Model, dispute: &Dispute, keep: Option<Uuid>) -> ChangeLinks {
    let previous: Vec<Uuid> = model
        .record_heads
        .get(&dispute.expense_id)
        .map(|heads| heads.iter().copied().collect())
        .unwrap_or_default();
    let corrects = dispute
        .choices
        .iter()
        .filter(|choice| Some(choice.version_id) != keep)
        .filter_map(|choice| choice.change_id)
        .min();
    ChangeLinks { previous, corrects }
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

    let previous_groups = model.groups.clone();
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
    model.session.identities = previous
        .identities
        .iter()
        .filter(|(group_id, member_id)| {
            model
                .group(**group_id)
                .and_then(|group| group.member(**member_id))
                .is_some_and(|member| !member.removed)
        })
        .map(|(group_id, member_id)| (*group_id, *member_id))
        .collect();
    if let Some(target) =
        publish_group.filter(|id| model.groups.iter().any(|group| group.id == *id))
    {
        // Publication selects the destination before the one and only record
        // restriction, so newer records for that destination are retained.
        model.session.current_group = Some(target);
    } else if previous.current_group.is_none()
        || previous
            .current_group
            .is_some_and(|id| model.groups.iter().any(|group| group.id == id))
    {
        model.session.current_group = previous.current_group;
    }
    if preserve_first_ever_intent {
        // Empty storage is valid only for this cancellation path. Keep the
        // staged people so their IDs and selector intent remain projectable.
        model.groups = previous_groups;
        model.session.identities = previous.identities.clone();
    }
    // Derived disputes come from the authoritative replay; transient e2e
    // fixture disputes are device-local intent and survive the reload.
    let fixture_disputes = previous.fixture_disputes.clone();
    model.restrict_to_current_group();
    model.session.screen = previous.screen;
    model.session.editing_expense = previous.editing_expense;
    model.session.draft = previous.draft;
    model.session.settle = previous.settle;
    model.session.new_group = previous.new_group;
    model.session.add_person_name = previous.add_person_name;
    model.session.add_person_group = previous.add_person_group;
    model.session.add_person_revision = previous.add_person_revision;
    model.session.management_revision = previous.management_revision;
    model.session.rename_group = previous.rename_group;
    model.session.rename_name = previous.rename_name;
    model.session.rename_revision = previous.rename_revision;
    model.session.rename_error = previous.rename_error;
    model.session.remove_rejection = previous.remove_rejection;
    model.session.fixture_disputes = fixture_disputes;
    model.session.reviewing_dispute = previous.reviewing_dispute;
    model.session.dispute_return_screen = previous.dispute_return_screen;
    model.session.draft_open = previous.draft_open;
    model.session.draft_group = previous.draft_group;
    model.session.revising_dispute = previous.revising_dispute;
    model.session.draft_revision = previous.draft_revision;
    model.session.settle_revision = previous.settle_revision;
    model.session.new_group_revision = previous.new_group_revision;
    model.session.pending_nav = previous.pending_nav;
    model.session.pending_management = previous.pending_management;
    model.session.management_outcome = previous.management_outcome;
    model.session.selection_save = previous.selection_save;
    model.session.selection_save_error = previous.selection_save_error;
    model.session.pending_resolve = previous.pending_resolve;
    model.session.pending_group = previous.pending_group;
    model.session.failed_group = previous.failed_group;
    model.session.group_generation = previous.group_generation;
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
        // Every event the shell sends into the Crux loop, logged (redacted)
        // before processing. The resolved effects are logged by the shell.
        tracing::debug!(event = %logfmt::redacted_event(&event), "core: processing event");
        // A switch is atomic: only its matching GroupLoaded/GroupLoadFailed
        // may finish it. Other commits would merge partial records using the
        // wrong current group. A newer SwitchGroup may replace the pending
        // destination; stale load responses are ignored by ID and generation.
        if model.session.pending_group.is_some()
            && event_would_persist(&event)
            && !matches!(&event, Event::SwitchGroup(_) | Event::GroupLoaded { .. })
        {
            model.session.error = Some(GROUP_SWITCH_BUSY.to_string());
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
                Event::SetNewGroupName(_)
                    | Event::SetCreatorName(_)
                    | Event::StageNewPerson { .. }
                    | Event::EditStagedPerson { .. }
                    | Event::ToggleStagedPerson { .. }
                    | Event::DiscardGroupDraft
            )
        {
            return save_error(model);
        }
        match event {
            // Boot and backend-switch hydration signal: the shell dispatches
            // this right after constructing the core on the loaded model (no
            // ModelLoaded event is involved on those paths). Land on the
            // group's expenses view rather than a transient management screen
            // resumed from the persisted session, and lazily fetch any daily
            // FX tables the overview needs (fx/UI feedback 2026-12-28).
            Event::LoadHistory => {
                if matches!(
                    model.session.screen,
                    Screen::GroupSettings | Screen::GroupNew
                ) && model.session.current_group.is_some()
                {
                    model.session.screen = Screen::GroupDetail;
                }
                render_with_fx(model).then(read_history_command(model))
            }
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
                // Default to the first group so a fresh device's identity gate
                // lists its members (see Model::ensure_current_group).
                model.ensure_current_group();
                model.restrict_to_current_group();
                model.session.target_revalidations = target_revalidations;
                model.session.revalidation_attempt_id = revalidation_attempt_id;
                model.session.next_attempt_id = next_attempt_id;
                model.session.observed_storage_version = observed.max(model.version);
                model.session.recovery_error = None;
                model.session.load_error = None;
                // Startup lands on the group's expenses view, not on a
                // transient management screen resumed from the persisted
                // session (fx/UI feedback 2026-12-28).
                if matches!(
                    model.session.screen,
                    Screen::GroupSettings | Screen::GroupNew
                ) && model.session.current_group.is_some()
                {
                    model.session.screen = Screen::GroupDetail;
                }
                // Startup may restore the group detail directly: trigger the
                // lazy FX fetch here too, not only on Navigate/GroupLoaded.
                render_with_fx(model).then(read_history_command(model))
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
                    SaveFailure::Rejected(message) => {
                        // The storage reducer rejected the candidate: the
                        // change is confirmed absent, so a retry of the same
                        // frozen operation is safe to offer.
                        clear_attempt(model);
                        model.session.active_save = None;
                        model.session.active_operation = None;
                        model.session.recovery_error = Some(message);
                        model.session.pending_retry = Some(Box::new(operation));
                        model.session.save_state = SaveState::RetryRequired { change_id };
                        render::render()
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
                            if !all_disputes(model)
                                .any(|dispute| dispute.expense_id == pending.dispute.expense_id)
                            {
                                model.session.fixture_disputes.push(pending.dispute.clone());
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
                model.session.sync_attempt = model.session.sync_attempt.wrapping_add(1);
                // Remember how many local commits this attempt starts from:
                // the report may predate changes committed while it flies.
                model.session.sync_change_baseline = model.session.local_change_seq;
                let attempt_id = model.session.sync_attempt;
                Command::notify_shell(SyncOperation { attempt_id }).into()
            }
            Event::Synced {
                attempt_id,
                integrated,
                pushed,
                pending,
                version,
                model: pulled,
                conflicts,
                error,
            } => {
                if !model.session.syncing || attempt_id != model.session.sync_attempt {
                    return render::render();
                }
                model.session.syncing = false;
                model.session.pending_sync = pending.len() as u32;
                if error.is_none()
                    && model.session.local_change_seq == model.session.sync_change_baseline
                {
                    // The report is not an error fallback and no local change
                    // was committed while this sync was in flight, so it covers
                    // every local change: reflect it exactly.
                    model.session.unsynced_local = !pending.is_empty();
                }
                model.session.last_sync = Some((integrated > 0, pushed));
                if integrated > 0
                    && let Some(pulled) = pulled
                    && !save_unresolved(model)
                {
                    // Storage is authoritative after a validated integration;
                    // the combined candidate already passed the core reducer.
                    // Session stays device-local. Hydration applies even when
                    // publication failed: the retained integration is real.
                    model.groups = pulled.groups;
                    model.expenses = pulled.expenses;
                    model.settlements = pulled.settlements;
                    model.record_heads = pulled.record_heads;
                    model.heads = pulled.heads;
                    model.disputes = pulled.disputes;
                    model.set_authoritative_version(version);
                }
                if let Some(error) = error {
                    // One surface only: the persistent sync-error banner.
                    // Also notifying would render the same message a second
                    // time as a toast overlay.
                    model.session.sync_error = Some(error);
                    return render::render();
                }
                if conflicts > 0 {
                    // Resolve-before-push: the pull integrated a conflicting
                    // branch and the push was gated. The disputes are visible
                    // now (hydrated above); pushing waits for resolution.
                    return notify(
                        "Conflicting changes were pulled. Resolve them, then sync again."
                            .to_string(),
                    );
                }
                render::render()
            }
            Event::EnterBackendSetup => {
                model.session.setup_secret = Default::default();
                model.session.setup_passphrase = Default::default();
                model.session.screen = Screen::BackendSetup;
                model.session.setup_error = None;
                render::render()
            }
            Event::SetSetupBackendKind(kind) => {
                model.session.setup_error = None;
                model.session.setup_backend = kind;
                render::render()
            }
            Event::SetSetupRemoteUrl(url) => {
                if model.session.setup_remote_url.trim() != url.trim() {
                    // Never reuse a typed token or SSH key at a different endpoint.
                    model.session.setup_secret = Default::default();
                    model.session.setup_passphrase = Default::default();
                }
                model.session.setup_error = None;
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
                    // Credentials: PAT for https, key contents + passphrase for ssh.
                    // Stored only in the local app-state (TODO: credential helper).
                    // Secrets keep their exact bytes — a PEM key's trailing
                    // newline or a passphrase's spaces are significant; only
                    // the emptiness checks look at trimmed copies.
                    let secret = model.session.setup_secret.expose();
                    let passphrase = model.session.setup_passphrase.expose();
                    let credentials = if remote_url.starts_with("https://") {
                        if secret.trim().is_empty() {
                            serde_json::Value::Null
                        } else {
                            serde_json::json!({ "https_token": secret })
                        }
                    } else if secret.trim().is_empty() {
                        serde_json::Value::Null
                    } else {
                        // Emit the key bytes in storage-git's SshKey serde shape
                        // exactly (private_key as a byte array, optional
                        // passphrase), so the shell deserializes the credentials
                        // straight into RemoteCredentials with no file bridge.
                        let mut ssh_key = serde_json::json!({ "private_key": secret.as_bytes() });
                        if !passphrase.trim().is_empty() {
                            ssh_key["passphrase"] = serde_json::json!(passphrase);
                        }
                        serde_json::json!({ "ssh_key": ssh_key })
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
            Event::StorageRemoveFailed(error) => {
                model.session.setup_error = Some(error);
                render::render()
            }
            Event::Navigate(screen) => {
                if model.session.screen == Screen::Dispute && screen != Screen::Dispute {
                    model.session.dispute_return_screen = None;
                }
                if screen != Screen::Editor {
                    mark_draft_open(model);
                }
                bump_management_revision(model);
                model.session.screen = screen;
                if screen == Screen::Activity {
                    render::render().then(read_history_command(model))
                } else {
                    render_with_fx(model)
                }
            }
            Event::FxRatesLoaded {
                base,
                date,
                rates,
                error,
            } => {
                apply_fx_rates_loaded(model, base, date, rates, error);
                render::render()
            }
            Event::SelectIdentity {
                group_id,
                member_id,
            } => {
                let active = model
                    .group(group_id)
                    .and_then(|group| group.member(member_id))
                    .is_some_and(|member| !member.removed);
                if !active {
                    return notify("Unknown or removed member".to_string());
                }
                if model.session.identities.get(&group_id) == Some(&member_id)
                    && model.session.screen != Screen::Onboarding
                {
                    return persist_only(model);
                }
                bump_management_revision(model);
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::SelectIdentity,
                    target_id: group_id,
                    member_id: Some(member_id),
                    created_member_ids: Vec::new(),
                    name: String::new(),
                    draft_revision: model.session.management_revision,
                };
                domain_change_with_id(
                    model,
                    group_id,
                    member_id,
                    Vec::new(),
                    move |candidate| {
                        candidate.session.identities.insert(group_id, member_id);
                        candidate.session.screen = Screen::GroupDetail;
                    },
                    Some(DeferredAction::Management(continuation)),
                    None,
                )
                .0
            }
            Event::ResetIdentity { group_id } => {
                model.session.identities.remove(&group_id);
                model.session.screen = Screen::Onboarding;
                bump_management_revision(model);
                persist_only(model)
            }

            Event::SwitchGroup(id) => {
                if model.groups.iter().any(|g| g.id == id) {
                    // Do not touch current_group or its records until the read
                    // succeeds. The generation also rejects ABA responses when
                    // the same group is selected again before an old reply.
                    read_group_command(model, id)
                } else {
                    notify("This group is no longer available. Choose another group.".to_string())
                }
            }
            Event::GroupLoaded {
                group_id,
                generation,
                data,
            } => {
                if model.session.pending_group == Some(group_id)
                    && model.session.group_generation == generation
                {
                    model.session.current_group = Some(group_id);
                    model.session.records_loaded_for = Some(group_id);
                    model.session.pending_group = None;
                    model.session.failed_group = None;
                    model.expenses = data
                        .expenses
                        .into_iter()
                        .filter(|e| e.group_id == group_id)
                        .collect();
                    Model::sanitize_expense_splits(&mut model.expenses);
                    model.settlements = data
                        .settlements
                        .into_iter()
                        .filter(|s| s.group_id == group_id)
                        .collect();
                    clear_settlement_plans(model);
                    model.session.screen = Screen::GroupDetail;
                    // Only now is the partial model safe to merge and persist.
                    // Keep the destination even if this session-only write fails.
                    let command = persist_selection(model, group_id);
                    // The overview may need daily FX tables for foreign
                    // currencies (lazy first-need fetch, design D9).
                    command.then(render_with_fx(model))
                } else {
                    // A newer switch superseded this response.
                    render::render()
                }
            }
            Event::GroupLoadFailed {
                group_id,
                generation,
            } => {
                if model.session.pending_group == Some(group_id)
                    && model.session.group_generation == generation
                {
                    model.session.pending_group = None;
                    model.session.failed_group = Some(group_id);
                }
                // Stale failures are ignored; either way the old group and its
                // records were never changed.
                render::render()
            }
            Event::RetryGroupLoad => {
                // A retry is single-flight just like the original read. The
                // failed destination is retained separately from the last good
                // current group, and every attempt gets a fresh generation.
                if model.session.pending_group.is_some() {
                    return render::render();
                }
                if let Some(group_id) = model.session.failed_group {
                    read_group_command(model, group_id)
                } else {
                    render::render()
                }
            }
            Event::SetNewGroupName(name) => {
                model.session.new_group.name = name;
                bump_new_group_revision(model);
                render::render()
            }
            Event::SetCreatorName(name) => {
                model.session.new_group.creator_name = name;
                bump_new_group_revision(model);
                render::render()
            }
            Event::StageNewPerson { name } => {
                match validation::validate_person_name(&name) {
                    Ok(name) => {
                        model.session.new_group.staged_people.push(StagedPerson {
                            temp_id: Uuid::new_v4(),
                            name,
                            selected: true,
                        });
                        recompute_new_group_person_error(model);
                        bump_new_group_revision(model);
                    }
                    Err(error) => {
                        model.session.new_group.person_error = Some(error);
                    }
                }
                render::render()
            }
            Event::EditStagedPerson { temp_id, name } => {
                if model
                    .session
                    .new_group
                    .staged_people
                    .iter()
                    .any(|person| person.temp_id == temp_id)
                {
                    match validation::validate_person_name(&name) {
                        Ok(name) => {
                            if let Some(person) = model
                                .session
                                .new_group
                                .staged_people
                                .iter_mut()
                                .find(|person| person.temp_id == temp_id)
                            {
                                // Editing never changes the chip ID or selection.
                                person.name = name;
                            }
                            recompute_new_group_person_error(model);
                            bump_new_group_revision(model);
                        }
                        Err(error) => {
                            model.session.new_group.person_error = Some(error);
                        }
                    }
                }
                render::render()
            }
            Event::ToggleStagedPerson { temp_id, checked } => {
                if let Some(person) = model
                    .session
                    .new_group
                    .staged_people
                    .iter_mut()
                    .find(|person| person.temp_id == temp_id)
                {
                    person.selected = checked;
                    recompute_new_group_person_error(model);
                    bump_new_group_revision(model);
                }
                render::render()
            }
            Event::CancelInlineEditor => {
                model.session.new_group.person_error = None;
                bump_new_group_revision(model);
                render::render()
            }
            Event::DiscardGroupDraft => {
                model.session.new_group = NewGroupDraft::default();
                bump_new_group_revision(model);
                render::render()
            }
            Event::ResumeGroupDraft => {
                mark_draft_open(model);
                bump_management_revision(model);
                model.session.screen = Screen::GroupNew;
                render::render()
            }
            Event::CreateGroup => create_group(model),
            Event::PrepareSplitwiseImport { group_id, csv } => {
                prepare_splitwise_import(model, group_id, csv)
            }
            Event::ImportSplitwiseCsv { group_id } => import_splitwise_csv(model, group_id),
            Event::ImportMapRowTapped { row } => import_map_row_tapped(model, row),
            Event::ImportMappingSelected { member_id } => import_mapping_selected(model, member_id),
            Event::DismissImportError => {
                model.session.import_error = None;
                model.session.pending_import = None;
                render::render()
            }
            Event::RenameGroup {
                group_id,
                new_display_name,
            } => {
                model.session.rename_group = Some(group_id);
                model.session.rename_name = new_display_name;
                model.session.rename_revision = model.session.rename_revision.wrapping_add(1);
                let name = model.session.rename_name.trim().to_string();
                if name.is_empty() {
                    model.session.rename_error = Some("Enter a group name.".to_string());
                    return render::render();
                }
                let Some(group) = model.groups.iter().find(|g| g.id == group_id) else {
                    model.session.rename_error = Some(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                    return render::render();
                };
                if group.display_name == name {
                    return render::render();
                }
                // Backstop: refuse renaming onto another group's name (the
                // view disables Save and shows the warning up front).
                if model
                    .groups
                    .iter()
                    .any(|other| other.id != group_id && other.display_name == name)
                {
                    model.session.rename_error =
                        Some(format!("A group named {name} already exists."));
                    return render::render();
                }
                let by = match require_actor(model, group_id) {
                    Ok(by) => by,
                    Err(command) => return command,
                };
                model.session.rename_error = None;
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::RenameGroup,
                    target_id: group_id,
                    member_id: None,
                    created_member_ids: Vec::new(),
                    name: name.clone(),
                    draft_revision: model.session.rename_revision,
                };
                domain_change_batch(
                    model,
                    group_id,
                    by,
                    vec![DomainEvent::GroupRenamed {
                        display_name: name.clone(),
                    }],
                    Some(DeferredAction::Management(continuation)),
                )
                .0
            }
            Event::SetHomeCurrency {
                group_id,
                home_currency,
            } => {
                let Some(group) = model.groups.iter().find(|g| g.id == group_id) else {
                    model.session.error = Some(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                    return render::render();
                };
                if group.home_currency() == home_currency.trim() {
                    return render::render();
                }
                let home_currency = match validation::validate_home_currency(&home_currency) {
                    Ok(currency) => currency,
                    Err(error) => {
                        model.session.error = Some(error);
                        return render::render();
                    }
                };
                let by = match require_actor(model, group_id) {
                    Ok(by) => by,
                    Err(command) => return command,
                };
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::SetHomeCurrency,
                    target_id: group_id,
                    member_id: None,
                    created_member_ids: Vec::new(),
                    name: home_currency.clone(),
                    draft_revision: model.session.management_revision,
                };
                domain_change_batch(
                    model,
                    group_id,
                    by,
                    vec![DomainEvent::GroupHomeCurrencySet { home_currency }],
                    Some(DeferredAction::Management(continuation)),
                )
                .0
            }
            Event::AddMember { group_id, name } => {
                model.session.add_person_name = name.clone();
                model.session.add_person_group = Some(group_id);
                model.session.add_person_revision =
                    model.session.add_person_revision.wrapping_add(1);
                if !model.groups.iter().any(|group| group.id == group_id) {
                    model.session.error = Some(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                    return render::render();
                }
                let name = match validation::validate_person_name(&name) {
                    Ok(name) => name,
                    Err(error) => {
                        model.session.error = Some(error);
                        return render::render();
                    }
                };
                let by = match require_actor(model, group_id) {
                    Ok(by) => by,
                    Err(command) => return command,
                };
                model.session.error = None;
                let member_id = Uuid::new_v4();
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::AddMember,
                    target_id: group_id,
                    member_id: Some(member_id),
                    created_member_ids: vec![member_id],
                    name: name.clone(),
                    draft_revision: model.session.add_person_revision,
                };
                domain_change_batch(
                    model,
                    group_id,
                    by,
                    vec![DomainEvent::MemberAdded {
                        member_id,
                        display_name: name,
                    }],
                    Some(DeferredAction::Management(continuation)),
                )
                .0
            }
            Event::JoinGroupAsNewMember { group_id, name } => {
                if !model.groups.iter().any(|group| group.id == group_id) {
                    model.session.error = Some(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                    return render::render();
                }
                let name = match validation::validate_person_name(&name) {
                    Ok(name) => name,
                    Err(error) => {
                        model.session.error = Some(error);
                        return render::render();
                    }
                };
                model.session.error = None;
                let member_id = Uuid::new_v4();
                // On the identity gate (no valid local identity in this group)
                // the new member authors the change itself, like CreateGroup's
                // creator, and is selected as the identity in the same change.
                // With an identity already present this is a plain AddMember.
                let joining = model.selected_identity(group_id).is_none();
                let by = model.selected_identity(group_id).unwrap_or(member_id);
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::JoinAsNewMember,
                    target_id: group_id,
                    member_id: Some(member_id),
                    created_member_ids: vec![member_id],
                    name: name.clone(),
                    draft_revision: model.session.management_revision,
                };
                domain_change_with_id(
                    model,
                    group_id,
                    by,
                    vec![DomainEvent::MemberAdded {
                        member_id,
                        display_name: name,
                    }],
                    move |candidate| {
                        if joining {
                            candidate.session.identities.insert(group_id, member_id);
                            candidate.session.screen = Screen::GroupDetail;
                        }
                    },
                    Some(DeferredAction::Management(continuation)),
                    None,
                )
                .0
            }
            Event::RenameMember {
                group_id,
                member_id,
                new_display_name,
            } => {
                let name = match validation::validate_person_name(&new_display_name) {
                    Ok(name) => name,
                    Err(error) => return notify(error),
                };
                let active = model
                    .group(group_id)
                    .and_then(|group| group.member(member_id))
                    .is_some_and(|member| !member.removed);
                if !active {
                    return notify("Unknown or removed member".to_string());
                }
                let by = match require_actor(model, group_id) {
                    Ok(by) => by,
                    Err(command) => return command,
                };
                let payload = DomainEvent::MemberRenamed {
                    member_id,
                    display_name: name,
                };
                domain_change(model, group_id, by, payload)
            }
            Event::RemoveMember {
                group_id,
                member_id,
            } => {
                if let Some(reason) = remove_block_reason(model, group_id, member_id) {
                    let name = model.member_name(member_id);
                    model.session.remove_rejection = Some(RemoveRejection {
                        group_id,
                        member_id,
                        reason,
                    });
                    model.session.error = Some(remove_block_reason_copy(reason, &name));
                    return render::render();
                }
                // Removal changes balances, so any projected settlement plan is stale.
                clear_settlement_plans(model);
                let by = match require_actor(model, group_id) {
                    Ok(by) => by,
                    Err(command) => return command,
                };
                model.session.remove_rejection = None;
                let name = model.member_name(member_id);
                let continuation = ManagementContinuation {
                    change_id: Uuid::new_v4(),
                    kind: ManagementOperationKind::RemoveMember,
                    target_id: group_id,
                    member_id: Some(member_id),
                    created_member_ids: Vec::new(),
                    name,
                    draft_revision: model.session.management_revision,
                };
                domain_change_batch(
                    model,
                    group_id,
                    by,
                    vec![DomainEvent::MemberRemoved { member_id }],
                    Some(DeferredAction::Management(continuation)),
                )
                .0
            }

            Event::OpenExpenseForm(editing) => {
                let Some(group_id) = model.session.current_group else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                if let Some(expense_id) = editing
                    && current_dispute(model, expense_id).is_some()
                {
                    // Ordinary edits to a disputed expense are blocked.
                    return show_dispute(model, expense_id);
                }
                let participants = editable_members(model, group_id);
                let mut draft = ExpenseDraft {
                    currency: validation::group_currency(model, group_id),
                    paid_by: model
                        .selected_identity(group_id)
                        .filter(|id| participants.contains(id))
                        .or_else(|| participants.first().copied()),
                    split_among: participants.clone(),
                    custom: participants
                        .iter()
                        .map(|id| CustomShareDraft {
                            member_id: *id,
                            input: String::new(),
                        })
                        .collect(),
                    ..ExpenseDraft::default()
                };
                if let Some(expense_id) = editing {
                    let Some(expense) = model
                        .expenses
                        .iter()
                        .find(|expense| expense.id == expense_id && expense.group_id == group_id)
                        .cloned()
                    else {
                        return notify("Unknown expense".to_string());
                    };
                    draft.description = expense.description.clone();
                    draft.amount_text = expense.money.amount.to_string();
                    draft.currency = expense.currency.clone();
                    draft.datetime_text = expense.datetime.to_rfc3339();
                    draft.paid_by = Some(expense.paid_by);
                    draft.split_mode = expense.money.split_mode;
                    // Keep membership in both representations so changing the
                    // mode never silently drops the people in the expense.
                    draft.split_among = expense
                        .money
                        .splits
                        .iter()
                        .map(|split| split.member_id)
                        .collect();
                    if matches!(
                        expense.money.split_mode,
                        SplitMode::Custom | SplitMode::Remainder
                    ) {
                        draft.custom = participants
                            .iter()
                            .map(|id| {
                                let input = expense
                                    .money
                                    .splits
                                    .iter()
                                    .find(|split| split.member_id == *id)
                                    .map(|split| match &split.kind {
                                        SplitKind::Fixed(amount) => amount.to_string(),
                                        // In remainder mode a ratio split is an
                                        // equal share of the remainder, i.e. a
                                        // blank row in the editor.
                                        SplitKind::Ratio(ratio) => {
                                            if expense.money.split_mode == SplitMode::Remainder {
                                                String::new()
                                            } else {
                                                ratio.to_string()
                                            }
                                        }
                                    })
                                    // A member absent from a remainder split was
                                    // excluded with an explicit 0 — loading a
                                    // blank row would silently enroll them in
                                    // the remainder on the next save.
                                    .unwrap_or_else(|| {
                                        if expense.money.split_mode == SplitMode::Remainder {
                                            "0".to_string()
                                        } else {
                                            String::new()
                                        }
                                    });
                                CustomShareDraft {
                                    member_id: *id,
                                    input,
                                }
                            })
                            .collect();
                    }
                } else {
                    // A new expense starts in Equal mode with every active
                    // member picked; empty datetime means "now" on save.
                    draft.split_mode = SplitMode::Equal;
                    draft.datetime_text = String::new();
                }
                dedup_draft(&mut draft);
                // Initialize the split editor memory from the loaded legacy
                // fields: only the stored (or default Equal) choice starts
                // visited.
                ensure_split_choices(&mut draft, &participants);
                sync_split_projection(&mut draft);
                model.session.editing_expense = editing;
                model.session.draft = draft;
                model.session.split_screen_snapshot = None;
                model.session.split_transition_notice.clear();
                model.session.draft_open = None;
                model.session.draft_group = Some(group_id);
                model.session.revising_dispute = None;
                model.session.screen = Screen::Editor;
                if let Some(record_id) = editing {
                    clear_current_target_revalidation(model, record_id);
                }
                bump_draft_revision(model);
                render::render()
            }
            Event::ResumeDraft => {
                let can_resume = model.session.draft_group.is_some()
                    && model.session.draft_group == model.session.current_group
                    && model.session.draft_open == Some(model.session.editing_expense);
                if can_resume {
                    if let Some(expense_id) = model.session.editing_expense
                        && target_revalidation_required(model, expense_id)
                    {
                        let valid = model.session.current_group.is_some_and(|group_id| {
                            expense_target_available(model, group_id, expense_id)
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
            Event::DiscardDraft => {
                // Back from the expense form: drop the in-progress draft or
                // edit so it cannot be resumed later.
                model.session.editing_expense = None;
                model.session.draft = ExpenseDraft::default();
                model.session.draft_open = None;
                model.session.draft_group = None;
                model.session.revising_dispute = None;
                model.session.split_screen_snapshot = None;
                model.session.split_transition_notice.clear();
                bump_draft_revision(model);
                render::render()
            }
            Event::SnapshotSplitDraft => {
                // The snapshot captures the whole visit: every choice's
                // memory, visited flags, suspended text, the last advanced
                // choice and the active choice all ride inside the draft.
                model.session.split_screen_snapshot = Some(model.session.draft.clone());
                render::render()
            }
            Event::CloseSplitScreen { restore } => {
                let snapshot = model.session.split_screen_snapshot.take();
                if restore && let Some(snapshot) = snapshot {
                    model.session.draft = snapshot;
                    bump_draft_revision(model);
                }
                model.session.split_transition_notice.clear();
                render::render()
            }
            Event::UpdateDraft(mut draft) => {
                dedup_draft(&mut draft);
                let roster = model
                    .session
                    .draft_group
                    .or(model.session.current_group)
                    .map(|group_id| editable_members(model, group_id))
                    .unwrap_or_default();
                ensure_split_choices(&mut draft, &roster);
                sync_split_projection(&mut draft);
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
                // A rate is specific to its currency pair: changing the
                // expense currency clears any conversion input.
                model.session.draft.convert_currency.clear();
                model.session.draft.rate_text.clear();
                bump_draft_revision(model);
                render::render()
            }
            Event::SetDraftRate(text) => {
                // The optional fixed rate is always to the group's home
                // currency (fx design: no target chooser). Entering a rate
                // targets home; clearing the text clears the conversion.
                model.session.draft.rate_text = text.clone();
                if text.trim().is_empty() {
                    model.session.draft.convert_currency.clear();
                } else {
                    let home = model
                        .session
                        .draft_group
                        .or(model.session.current_group)
                        .map(|group_id| validation::group_currency(model, group_id))
                        .unwrap_or_else(|| "EUR".to_string());
                    model.session.draft.convert_currency = home;
                }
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
                // Switching is always allowed, including while a membership
                // impact is open: each choice keeps its own memory, so a
                // switch never materializes one representation over stale
                // values in another. Save stays blocked until every impact is
                // explicitly repaired.
                let roster = model
                    .session
                    .draft_group
                    .or(model.session.current_group)
                    .map(|group_id| editable_members(model, group_id))
                    .unwrap_or_default();
                ensure_split_choices(&mut model.session.draft, &roster);
                let notice = change_split_mode(&mut model.session.draft, split_mode);
                model.session.split_transition_notice = notice.unwrap_or_default();
                sync_split_projection(&mut model.session.draft);
                refresh_open_draft_error(model);
                bump_draft_revision(model);
                render::render()
            }
            Event::ToggleDraftParticipant { id, checked } => {
                // The checkbox applies to the active choice only. Unchecking
                // suspends the row's raw text (rechecking restores it) and is
                // never a stale-membership repair: the row — and its UUID —
                // stays until an explicit removal.
                let roster = model
                    .session
                    .draft_group
                    .or(model.session.current_group)
                    .map(|group_id| editable_members(model, group_id))
                    .unwrap_or_default();
                ensure_split_choices(&mut model.session.draft, &roster);
                let mode = model.session.draft.split_mode;
                if let Some(choices) = model.session.draft.split_choices.as_mut() {
                    let rows = choices.rows_mut(mode).get_or_insert_with(Vec::new);
                    if let Some(row) = rows.iter_mut().find(|row| row.member_id == id) {
                        row.included = checked;
                    } else {
                        rows.push(SplitChoiceRow {
                            member_id: id,
                            included: checked,
                            input: String::new(),
                        });
                    }
                }
                model.session.split_transition_notice.clear();
                sync_split_projection(&mut model.session.draft);
                refresh_open_draft_error(model);
                bump_draft_revision(model);
                render::render()
            }
            Event::SetCustomShare { member_id, input } => {
                // Share text applies to the active advanced choice only; the
                // Equal choice has no share fields.
                let roster = model
                    .session
                    .draft_group
                    .or(model.session.current_group)
                    .map(|group_id| editable_members(model, group_id))
                    .unwrap_or_default();
                ensure_split_choices(&mut model.session.draft, &roster);
                let mode = model.session.draft.split_mode;
                if mode != SplitMode::Equal
                    && let Some(choices) = model.session.draft.split_choices.as_mut()
                {
                    let rows = choices.rows_mut(mode).get_or_insert_with(Vec::new);
                    if let Some(row) = rows.iter_mut().find(|row| row.member_id == member_id) {
                        row.input = input;
                    } else {
                        rows.push(SplitChoiceRow {
                            member_id,
                            included: true,
                            input,
                        });
                    }
                }
                model.session.split_transition_notice.clear();
                sync_split_projection(&mut model.session.draft);
                refresh_open_draft_error(model);
                bump_draft_revision(model);
                render::render()
            }
            Event::RemoveDraftCustomRow { member_id } => {
                // Explicit repair: the UUID leaves every choice's memory, so
                // one removal resolves the same stale membership everywhere.
                let roster = model
                    .session
                    .draft_group
                    .or(model.session.current_group)
                    .map(|group_id| editable_members(model, group_id))
                    .unwrap_or_default();
                ensure_split_choices(&mut model.session.draft, &roster);
                if let Some(choices) = model.session.draft.split_choices.as_mut() {
                    for mode in [SplitMode::Equal, SplitMode::Custom, SplitMode::Remainder] {
                        if let Some(rows) = choices.rows_mut(mode) {
                            rows.retain(|row| row.member_id != member_id);
                        }
                    }
                } else {
                    model
                        .session
                        .draft
                        .custom
                        .retain(|share| share.member_id != member_id);
                    model
                        .session
                        .draft
                        .split_among
                        .retain(|id| *id != member_id);
                }
                model.session.split_transition_notice.clear();
                sync_split_projection(&mut model.session.draft);
                refresh_open_draft_error(model);
                bump_draft_revision(model);
                render::render()
            }
            Event::SubmitExpense => {
                let Some(group_id) = model.session.current_group else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                if model.session.draft_group != Some(group_id) {
                    model.session.error = Some(DRAFT_GROUP_MISMATCH.to_string());
                    return render::render();
                }
                let editing = model.session.editing_expense;
                if model.session.records_loaded_for != Some(group_id)
                    || !model.groups.iter().any(|group| group.id == group_id)
                {
                    return if let Some(expense_id) = editing {
                        reject_expense_target(model, expense_id)
                    } else {
                        notify("Choose a group to see its expenses.".to_string())
                    };
                }
                if let Some(expense_id) = editing
                    && !expense_target_available(model, group_id, expense_id)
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
                    validation::draft_membership_error(model, group_id, &model.session.draft)
                {
                    model.session.draft.error = Some(message);
                    model.session.screen = Screen::Editor;
                    bump_draft_revision(model);
                    return render::render();
                }
                let by = match require_actor(model, group_id) {
                    Ok(by) => by,
                    Err(command) => return command,
                };
                let expense_id = editing.unwrap_or_else(Uuid::new_v4);
                let preserve_datetime = editing.and_then(|id| {
                    model
                        .expenses
                        .iter()
                        .find(|expense| expense.id == id && expense.group_id == group_id)
                        .map(|expense| expense.datetime)
                });
                let draft = model.session.draft.clone();
                match validation::build_expense(
                    model,
                    group_id,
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
                        // The changed expense is visible in memory behind the
                        // editor before the ack. Navigation and draft cleanup
                        // are deferred so a failed save never destroys the input.
                        model.session.screen = Screen::Editor;
                        domain_change_with_id(
                            model,
                            group_id,
                            by,
                            vec![payload],
                            clear_settlement_plans,
                            Some(DeferredAction::Editor),
                            None,
                        )
                        .0
                    }
                }
            }
            Event::DeleteExpense(id) => {
                if current_dispute(model, id).is_some() {
                    return show_dispute(model, id);
                }
                let Some(group_id) = model.session.current_group else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                if !expense_target_available(model, group_id, id) {
                    return reject_expense_target(model, id);
                }
                let by = match require_actor(model, group_id) {
                    Ok(by) => by,
                    Err(command) => return command,
                };
                clear_current_target_revalidation(model, id);
                let payload = DomainEvent::ExpenseDeleted { expense_id: id };
                // As with SubmitExpense, only the domain mutation happens now;
                // navigation and editor cleanup wait for SaveSucceeded.
                domain_change_with_id(
                    model,
                    group_id,
                    by,
                    vec![payload],
                    clear_settlement_plans,
                    Some(DeferredAction::Editor),
                    None,
                )
                .0
            }

            Event::OpenSettle {
                group_id,
                from,
                to,
                currency,
                open_amount_cents,
            } => {
                // The sheet is bound to the group it was opened from.
                if model.session.current_group != Some(group_id)
                    || !model.groups.iter().any(|g| g.id == group_id)
                {
                    return notify(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                }
                if group_has_dispute(model) {
                    model.session.error =
                        Some("Resolve the open conflict before settling up.".to_string());
                    return render::render();
                }
                // Parties are fixed at open: distinct, active members.
                if let Err(msg) = validation::validate_settlement_parties(model, group_id, from, to)
                {
                    model.session.error = Some(msg);
                    return render::render();
                }
                // Stale stored plans must not linger behind the sheet: clear
                // them so the shell re-proposes from current balances. The
                // confirm path re-checks the draft's own open obligation.
                if settlement_plans_stale_error(model, group_id).is_some() {
                    clear_settlement_plans(model);
                }
                let settle = SettleDraft {
                    group_id,
                    from: Some(from),
                    to: Some(to),
                    currency,
                    open_amount_cents,
                    // Prefill the FULL open amount; the shell never parses it
                    // back.
                    amount_text: accounting::format_cents_bigint(&BigInt::from(open_amount_cents)),
                    error: None,
                };
                model.session.settle = settle;
                // The sheet is shell-side: no core screen change here.
                bump_settle_revision(model);
                render::render()
            }
            Event::SetSettleAmount(amount_text) => {
                // Accept both comma and period decimal separators; the draft
                // stores the normalized input, validated live against the
                // open obligation captured at open.
                let normalized = amount_text.replace(',', ".");
                let error = live_settle_amount_error(model, &normalized);
                model.session.settle.amount_text = normalized;
                model.session.settle.error = error;
                bump_settle_revision(model);
                render::render()
            }
            Event::RecordSettlement => {
                let Some(group_id) = model.session.current_group else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                // A conflict may have appeared after the sheet opened.
                // Re-check at confirmation, before validation or mutation.
                if group_has_dispute(model) {
                    model.session.error =
                        Some("Resolve the open conflict before settling up.".to_string());
                    return render::render();
                }
                if !model.groups.iter().any(|g| g.id == group_id) {
                    return notify(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                }
                let settle = model.session.settle.clone();
                // The draft belongs to the group it was opened for.
                if settle.group_id != group_id {
                    model.session.settle.error = Some(
                        "This payment was opened in another group. Review the current group's plan."
                            .to_string(),
                    );
                    bump_settle_revision(model);
                    return render::render();
                }
                let by = match require_actor(model, group_id) {
                    Ok(by) => by,
                    Err(command) => return command,
                };
                let (Some(from), Some(to)) = (settle.from, settle.to) else {
                    model.session.settle.error = Some("Choose payer and receiver".to_string());
                    bump_settle_revision(model);
                    return render::render();
                };
                // Parties are fixed at open; re-check they are still distinct,
                // existing and active before anything else.
                if let Err(msg) = validation::validate_settlement_parties(model, group_id, from, to)
                {
                    model.session.settle.error = Some(msg);
                    bump_settle_revision(model);
                    return render::render();
                }
                // Plan staleness: the open obligation for this exact transfer
                // must be unchanged since the sheet opened. When it changed,
                // reject and clear the stored plans so the shell re-proposes.
                let current_open =
                    current_open_obligation_cents(model, group_id, from, to, &settle.currency);
                if current_open != Some(settle.open_amount_cents) {
                    clear_settlement_plans(model);
                    model.session.settle.error = Some(
                        "Balances changed since this payment was opened. Review the refreshed plan."
                            .to_string(),
                    );
                    bump_settle_revision(model);
                    return render::render();
                }
                // Overpayment at confirm (defensive: the live input check
                // already caps the amount at the open obligation).
                if let Some(amount) = validation::parse_amount_input(&settle.amount_text) {
                    let cents = accounting::exact_decimal(&amount) * BigInt::from(100);
                    if cents
                        > accounting::Exact::from_integer(BigInt::from(settle.open_amount_cents))
                    {
                        model.session.settle.error = Some(format!(
                            "The amount exceeds the open balance of {} {}.",
                            accounting::format_cents_bigint(&BigInt::from(
                                settle.open_amount_cents
                            )),
                            settle.currency
                        ));
                        bump_settle_revision(model);
                        return render::render();
                    }
                }
                match validation::validate_settlement_in_currency(
                    model,
                    group_id,
                    from,
                    to,
                    &settle.amount_text,
                    &settle.currency,
                ) {
                    Err(msg) => {
                        model.session.settle.error = Some(msg);
                        bump_settle_revision(model);
                        render::render()
                    }
                    Ok((amount, currency)) => {
                        // One payment, bound to the reviewed transfer: a
                        // same-currency rate-one settlement in the draft's
                        // explicit obligation currency.
                        let settlement = Settlement::same_currency(
                            Uuid::new_v4(),
                            group_id,
                            from,
                            to,
                            amount,
                            currency,
                            Utc::now(),
                        );
                        let payload = DomainEvent::SettlementRecorded {
                            settlement: settlement.clone(),
                        };
                        // Keep the sheet's values until the save is
                        // acknowledged, just like the expense editor; the
                        // shell closes the sheet on the ack.
                        domain_change_with_id(
                            model,
                            group_id,
                            by,
                            vec![payload],
                            clear_settlement_plans,
                            Some(DeferredAction::Settlement),
                            None,
                        )
                        .0
                    }
                }
            }

            Event::DismissSettle => {
                // Close/Back before saving discards the draft. Session-only
                // like the old plan dismiss: no domain change, no persist.
                // Proposed plans are deliberately left untouched for the
                // Balances tab. The revision bump marks the draft as changed
                // since any in-flight confirm's snapshot, so a late ack never
                // cleans up over newer sheet state.
                model.session.settle = SettleDraft::default();
                bump_settle_revision(model);
                render::render()
            }

            Event::ProposeSettlementPlan => {
                let Some(group_id) = model.session.current_group else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                if group_has_dispute(model) {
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
                if !model.groups.iter().any(|g| g.id == group_id) {
                    return notify(
                        "This group is no longer available. Choose another group.".to_string(),
                    );
                }
                let exact =
                    accounting::exact_balances(group_id, &model.expenses, &model.settlements);
                // Collect all currencies that have at least one nonzero balance.
                let mut currencies: Vec<String> = exact
                    .keys()
                    .map(|(_, currency)| currency.clone())
                    .collect::<std::collections::HashSet<_>>()
                    .into_iter()
                    .collect();
                currencies.sort();

                // Request-wide deadline: cap total search time across all
                // currencies, not per currency. Realistic groups have one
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
                                    group_id,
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
                model.session.settlement_plans_group = Some(group_id);
                model.session.settlement_plan_errors = errors;
                render::render()
            }

            // E2E FIXTURE ONLY: this dispute is transient session state, is
            // never persisted, and exists to exercise the review flows without
            // a second device. Derived disputes come from the envelope DAG.
            Event::InjectTestDispute => {
                let Some(group_id) = model.session.current_group else {
                    return notify("Choose a group to see its expenses.".to_string());
                };
                let expense = model
                    .expenses
                    .iter()
                    .find(|expense| expense.group_id == group_id)
                    .cloned()
                    .or_else(|| {
                        // E2E only: after a deferred delete mutation, rebuild a
                        // replacement fixture from the last valid review version.
                        model
                            .session
                            .fixture_disputes
                            .iter()
                            .find(|dispute| dispute.group_id == group_id)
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
                let author = model.selected_identity(group_id).unwrap_or(expense.paid_by);
                let another = model
                    .group(group_id)
                    .and_then(|group| {
                        group
                            .active_member_ids()
                            .into_iter()
                            .find(|id| *id != author)
                    })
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
                    group_id,
                    picked: None,
                    choices: vec![
                        domain::DisputeChoice {
                            version_id: Uuid::new_v4(),
                            change_id: None,
                            author: author.to_string(),
                            at: expense.datetime,
                            expense: Some(expense.clone()),
                        },
                        domain::DisputeChoice {
                            version_id: Uuid::new_v4(),
                            change_id: None,
                            author: another.to_string(),
                            at: later,
                            expense: Some(conflicting),
                        },
                        domain::DisputeChoice {
                            version_id: Uuid::new_v4(),
                            change_id: None,
                            author: another.to_string(),
                            at: later,
                            expense: None,
                        },
                    ],
                };
                model
                    .session
                    .fixture_disputes
                    .retain(|existing| existing.expense_id != expense.id);
                model.session.fixture_disputes.push(dispute);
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
                if expense.id != expense_id || expense.group_id != dispute.group_id {
                    model.session.error =
                        Some("That conflict version is no longer valid.".to_string());
                    return render::render();
                }
                if let Err(message) = validation::validate_expense(model, &expense) {
                    model.session.error = Some(message);
                    return render::render();
                }

                let group_id = dispute.group_id;
                let participants = editable_members(model, group_id);
                let mut draft = ExpenseDraft {
                    description: expense.description.clone(),
                    amount_text: expense.money.amount.to_string(),
                    currency: expense.currency.clone(),
                    convert_currency: expense.money.converted_currency.clone().unwrap_or_default(),
                    rate_text: expense
                        .money
                        .exchange_rate
                        .as_ref()
                        .and_then(validation::ratio_to_decimal_text)
                        .unwrap_or_default(),
                    datetime_text: expense.datetime.to_rfc3339(),
                    paid_by: Some(expense.paid_by),
                    split_mode: expense.money.split_mode,
                    split_among: expense
                        .money
                        .splits
                        .iter()
                        .map(|split| split.member_id)
                        .collect(),
                    custom: participants
                        .iter()
                        .map(|id| CustomShareDraft {
                            member_id: *id,
                            input: String::new(),
                        })
                        .collect(),
                    split_choices: None,
                    error: None,
                };
                if matches!(
                    expense.money.split_mode,
                    SplitMode::Custom | SplitMode::Remainder
                ) {
                    draft.custom = participants
                        .iter()
                        .map(|id| {
                            let input = expense
                                .money
                                .splits
                                .iter()
                                .find(|split| split.member_id == *id)
                                .map(|split| match &split.kind {
                                    SplitKind::Fixed(amount) => amount.to_string(),
                                    SplitKind::Ratio(ratio) => {
                                        if expense.money.split_mode == SplitMode::Remainder {
                                            String::new()
                                        } else {
                                            ratio.to_string()
                                        }
                                    }
                                })
                                // A member absent from a remainder split was
                                // excluded with an explicit 0 — not a blank
                                // remainder participant.
                                .unwrap_or_else(|| {
                                    if expense.money.split_mode == SplitMode::Remainder {
                                        "0".to_string()
                                    } else {
                                        String::new()
                                    }
                                });
                            CustomShareDraft {
                                member_id: *id,
                                input,
                            }
                        })
                        .collect();
                }
                dedup_draft(&mut draft);
                ensure_split_choices(&mut draft, &participants);
                sync_split_projection(&mut draft);
                model.session.editing_expense = Some(expense_id);
                model.session.draft = draft;
                model.session.split_transition_notice.clear();
                model.session.draft_open = None;
                model.session.draft_group = Some(group_id);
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
                let exists = all_disputes(model).any(|dispute| {
                    Some(dispute.group_id) == model.session.current_group
                        && dispute.expense_id == expense_id
                        && dispute
                            .choices
                            .iter()
                            .any(|choice| choice.version_id == version_id)
                });
                if exists {
                    let current = model
                        .disputes
                        .iter_mut()
                        .find(|dispute| {
                            Some(dispute.group_id) == model.session.current_group
                                && dispute.expense_id == expense_id
                        })
                        .or_else(|| {
                            model.session.fixture_disputes.iter_mut().find(|dispute| {
                                Some(dispute.group_id) == model.session.current_group
                                    && dispute.expense_id == expense_id
                            })
                        });
                    if let Some(current) = current {
                        current.picked = Some(version_id);
                    }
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
                    && !expense_target_available(model, dispute.group_id, expense_id)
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
                if expense.id != expense_id || expense.group_id != dispute.group_id {
                    model.session.error =
                        Some("That conflict version is no longer valid.".to_string());
                    return render::render();
                }
                if let Err(message) = validation::validate_expense(model, &expense) {
                    model.session.error = Some(message);
                    return render::render();
                }
                let group_id = dispute.group_id;
                let by = match require_actor(model, group_id) {
                    Ok(by) => by,
                    Err(command) => return command,
                };
                clear_current_target_revalidation(model, expense_id);
                let payload = DomainEvent::ExpenseResolved {
                    expense_id,
                    outcome: domain::ResolutionOutcome::Replacement {
                        expense: expense.clone(),
                    },
                };
                // The resolution links every causal head of the record and
                // corrects the losing concurrent change, merging the DAG back
                // to one head.
                let links = resolution_links(model, &dispute, Some(version_id));
                model.session.screen = Screen::Dispute;
                domain_change_with_id(
                    model,
                    group_id,
                    by,
                    vec![payload],
                    clear_settlement_plans,
                    Some(DeferredAction::Resolve {
                        dispute,
                        picked_version_id: Some(version_id),
                        kind: ResolveKind::Keep,
                    }),
                    Some(links),
                )
                .0
            }
            Event::ResolveDeleteExpense { expense_id } => {
                let Some(dispute) = current_dispute(model, expense_id) else {
                    return notify("No conflict is open for this expense.".to_string());
                };
                if target_revalidation_required(model, expense_id)
                    && !expense_target_available(model, dispute.group_id, expense_id)
                {
                    return reject_expense_target(model, expense_id);
                }
                // Delete never requires a pick. The current choice IDs are
                // captured in DeferredResolve and checked again at ack, so a
                // version set changed while saving still cannot be resolved.
                let picked = dispute.picked;
                let group_id = dispute.group_id;
                let by = match require_actor(model, group_id) {
                    Ok(by) => by,
                    Err(command) => return command,
                };
                clear_current_target_revalidation(model, expense_id);
                let payload = DomainEvent::ExpenseResolved {
                    expense_id,
                    outcome: domain::ResolutionOutcome::Deletion,
                };
                let links = resolution_links(model, &dispute, None);
                model.session.screen = Screen::Dispute;
                domain_change_with_id(
                    model,
                    group_id,
                    by,
                    vec![payload],
                    clear_settlement_plans,
                    Some(DeferredAction::Resolve {
                        dispute,
                        picked_version_id: picked,
                        kind: ResolveKind::Delete,
                    }),
                    Some(links),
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
    use crate::domain::DisputeChoice;
    use crux_core::Core;

    /// Test shell that acknowledges successful persists immediately, like the
    /// real shell. Failure/ack tests use process_event_raw to control timing.
    pub(crate) struct TestCore(Core<BorrowChecker>);

    impl TestCore {
        pub(crate) fn view(&self) -> ViewModel {
            self.0.view()
        }

        pub(crate) fn process_event(&self, event: Event) -> Vec<Effect> {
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

    pub(crate) fn save_succeeded(core: &TestCore, operation: &PersistOperation) -> Event {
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

    pub(crate) fn entity_id(core: &TestCore, name: &str) -> Uuid {
        core.view()
            .members
            .iter()
            .find(|entity| entity.display_name == name)
            .unwrap()
            .id
    }

    /// Select the local identity in the current group (test plumbing).
    pub(crate) fn select(core: &TestCore, member_id: Uuid) -> Event {
        let vm = core.view();
        let group_id = vm
            .groups
            .iter()
            .find(|group| group.is_current)
            .or_else(|| vm.groups.first())
            .expect("a group exists")
            .id;
        Event::SelectIdentity {
            group_id,
            member_id,
        }
    }

    /// Open the record-payment sheet for one reviewed transfer (test
    /// plumbing): parties and currency fixed at open, amount prefilled.
    pub(crate) fn open_settle(
        core: &TestCore,
        from: Uuid,
        to: Uuid,
        currency: &str,
        open_amount_cents: i64,
    ) {
        let vm = core.view();
        let group_id = vm
            .groups
            .iter()
            .find(|group| group.is_current)
            .or_else(|| vm.groups.first())
            .expect("a group exists")
            .id;
        core.process_event(Event::OpenSettle {
            group_id,
            from,
            to,
            currency: currency.to_string(),
            open_amount_cents,
        });
    }

    /// Test plumbing: the member records of a model's current group.
    fn current_members(model: &Model) -> &Vec<domain::Member> {
        let group_id = model.session.current_group.expect("current group");
        &model
            .groups
            .iter()
            .find(|group| group.id == group_id)
            .expect("current group exists")
            .members
    }

    fn current_members_mut(model: &mut Model) -> &mut Vec<domain::Member> {
        let group_id = model.session.current_group.expect("current group");
        &mut model
            .groups
            .iter_mut()
            .find(|group| group.id == group_id)
            .expect("current group exists")
            .members
    }

    /// Set up Ana (creator) + Bo in one group, returning the core.
    pub(crate) fn setup_two_members() -> TestCore {
        let core = core();
        core.process_event(Event::SetNewGroupName("Trip".to_string()));
        core.process_event(Event::SetCreatorName("Ana".to_string()));
        core.process_event(Event::StageNewPerson {
            name: "Bo".to_string(),
        });
        core.process_event(Event::CreateGroup);
        core
    }

    fn setup_three_members() -> TestCore {
        let core = setup_two_members();
        let group_id = core.view().groups[0].id;
        core.process_event(Event::AddMember {
            group_id,
            name: "Cleo".to_string(),
        });
        core
    }

    /// setup_two_members, also collecting every persisted envelope. Activity
    /// actor names resolve through the causal history, so tests that inject
    /// history must inject the full record, not just the latest change.
    fn setup_two_members_history(core: &TestCore) -> Vec<EventEnvelope> {
        let mut history = Vec::new();
        for event in [
            Event::SetNewGroupName("Trip".to_string()),
            Event::SetCreatorName("Ana".to_string()),
            Event::StageNewPerson {
                name: "Bo".to_string(),
            },
            Event::CreateGroup,
        ] {
            for operation in persist_effects(core, event) {
                history.extend(operation.events.iter().cloned());
            }
        }
        history
    }

    /// Rebuild raw draft input from the editor VM. This is test/setup plumbing,
    /// not a frontend path: frontends send raw edit events and never parse
    /// formatted preview text back into values.
    pub(crate) fn draft_from_vm(vm: &EditorVm) -> ExpenseDraft {
        ExpenseDraft {
            description: vm.description.clone(),
            amount_text: vm.amount_text.clone(),
            currency: vm.currency.clone(),
            convert_currency: String::new(),
            rate_text: String::new(),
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
                    member_id: share.member_id,
                    input: share.input.clone(),
                })
                .collect(),
            split_choices: None,
            error: vm.error.clone(),
        }
    }

    pub(crate) fn persist_effects(core: &TestCore, event: Event) -> Vec<PersistOperation> {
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

    pub(crate) fn raw_persist_effects(core: &TestCore, event: Event) -> Vec<PersistOperation> {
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

    /// Submit one expense through the public editor events with an explicit
    /// payer, currency and split (same OpenExpenseForm → draft_from_vm →
    /// UpdateDraft → SubmitExpense pattern as `add_expense_description`).
    fn add_expense_split(
        core: &TestCore,
        amount: &str,
        currency: &str,
        payer: Uuid,
        mode: SplitMode,
        among: &[Uuid],
        custom: Vec<CustomShareDraft>,
    ) -> PersistOperation {
        core.process_event(Event::OpenExpenseForm(None));
        let mut draft = draft_from_vm(&core.view().editor);
        draft.amount_text = amount.to_string();
        draft.currency = currency.to_string();
        draft.paid_by = Some(payer);
        draft.split_mode = mode;
        draft.split_among = among.to_vec();
        draft.custom = custom;
        core.process_event(Event::UpdateDraft(draft));
        persist_effects(core, Event::SubmitExpense)
            .into_iter()
            .next()
            .expect("valid expense persists")
    }

    fn manual_dispute(expense: &Expense, author: Uuid, version_id: Uuid) -> Dispute {
        Dispute {
            expense_id: expense.id,
            group_id: expense.group_id,
            picked: None,
            choices: vec![
                DisputeChoice {
                    version_id,
                    change_id: None,
                    author: author.to_string(),
                    at: expense.datetime,
                    expense: Some(expense.clone()),
                },
                DisputeChoice {
                    version_id: Uuid::new_v4(),
                    change_id: None,
                    author: author.to_string(),
                    at: expense.datetime,
                    expense: None,
                },
            ],
        }
    }

    fn participant_checked(vm: &EditorVm, member_id: Uuid) -> bool {
        vm.equal_participants
            .iter()
            .find(|participant| participant.id == member_id)
            .map(|participant| participant.checked)
            .unwrap()
    }

    /// The split screen's row for one member of the active choice.
    fn split_row(vm: &EditorVm, member_id: Uuid) -> &SplitRowVm {
        vm.split_rows
            .iter()
            .find(|row| row.member_id == member_id)
            .unwrap()
    }

    #[test]
    fn payer_can_be_switched_to_another_participant() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(select(&core, ana));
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
        assert_eq!(group.expenses[0].paid_text, "Bo paid 12.00 EUR");
    }

    #[test]
    fn participant_added_after_first_form_open_shows_up_on_reopen() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        core.process_event(select(&core, ana));
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::Navigate(Screen::GroupDetail));
        let group_id = core.view().groups[0].id;
        core.process_event(Event::AddMember {
            group_id,
            name: "Cleo".into(),
        });
        let cleo = entity_id(&core, "Cleo");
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(select(&core, ana));
        let created = add_expense_description(&core, "Lunch", "12");
        let expense = &created.model.expenses[0];

        let vm = core.view();
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert_eq!(vm.nav, Some(domain::NavTab::Groups));
        // Local commits before any sync report show as pending (F3): the
        // group creation and this expense are unsynced local changes.
        assert_eq!(vm.pending, 1);
        let group = vm.group.as_ref().unwrap();
        assert_eq!(group.header.kind, HeaderKind::Owed);
        assert_eq!(group.header.text, "You are owed 6.00 EUR");
        assert_eq!(group.expenses.len(), 1);
        let row = &group.expenses[0];
        assert_eq!(row.month_text, expense.datetime.format("%B %Y").to_string());
        assert_eq!(row.date_text, expense.datetime.format("%-d").to_string());
        assert!(
            row.accessible_label
                .contains(&expense.datetime.format("%B %-d, %Y").to_string())
        );
        assert_eq!(row.description, "Lunch");
        assert_eq!(row.paid_text, "Ana paid 12.00 EUR");
        let position = row.position.as_ref().unwrap();
        assert_eq!(position.kind, PositionKind::Lent);
        assert_eq!(position.label, "You lent");
        assert_eq!(position.amount, "6.00 EUR");
        let balances: Vec<(&str, &str)> = group
            .balances
            .iter()
            .flat_map(|balance| {
                balance
                    .amounts
                    .iter()
                    .map(move |amount| (balance.name.as_str(), amount.amount_text.as_str()))
            })
            .collect();
        assert!(balances.contains(&("You (Ana)", "+6.00 EUR")));
        assert!(balances.contains(&("Bo", "-6.00 EUR")));
        assert_eq!(group.participants[0].color_index, avatar_color_index("Ana"));
        assert_eq!(avatar_color_index("Ana"), 5);
        assert_eq!(avatar_color_index("Bo"), 6);

        core.process_event(select(&core, bo));
        let vm = core.view();
        let group = vm.group.as_ref().unwrap();
        assert_eq!(group.header.text, "You owe 6.00 EUR");
        let position = group.expenses[0].position.as_ref().unwrap();
        assert_eq!(position.kind, PositionKind::Owe);
        assert_eq!(position.label, "You owe");
        assert_eq!(position.amount, "6.00 EUR");

        // One last-event index entry per record: 2 entities + ledger + expense.
        let persists = persist_effects(&core, select(&core, ana));
        let model = &persists.last().unwrap().model;
        assert_eq!(model.record_heads.len(), 4);
        assert!(model.record_heads.contains_key(&expense.id));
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
        drive!(Event::SetNewGroupName("Trip".to_string()));
        drive!(Event::SetCreatorName("Ana".to_string()));
        drive!(Event::StageNewPerson {
            name: "Bo".to_string(),
        });
        drive!(Event::CreateGroup);
        core.process_event(Event::OpenExpenseForm(None));
        let mut draft = draft_from_vm(&core.view().editor);
        draft.description = "Lunch".to_string();
        draft.amount_text = "12".to_string();
        core.process_event(Event::UpdateDraft(draft));
        drive!(Event::SubmitExpense);

        // Management changes (member add/rename/remove) must also replay
        // through the validator exactly as the live path applied them.
        let group_id = core.view().groups[0].id;
        drive!(Event::AddMember {
            group_id,
            name: "Cleo".to_string(),
        });
        let cleo = entity_id(&core, "Cleo");
        drive!(Event::RenameMember {
            group_id,
            member_id: cleo,
            new_display_name: "Cleo Updated".to_string(),
        });
        drive!(Event::RemoveMember {
            group_id,
            member_id: cleo,
        });

        assert!(history.len() >= 4, "test must exercise several events");
        let live = last_model.expect("at least one persist");
        let replayed = Model::replay(&history).expect("persisted history is valid");
        assert_eq!(replayed.groups, live.groups);
        assert_eq!(replayed.expenses, live.expenses);
        assert_eq!(replayed.settlements, live.settlements);
        assert_eq!(replayed.record_heads, live.record_heads);
        assert_eq!(replayed.heads, live.heads);
    }

    #[test]
    fn switching_group_requests_on_demand_load_and_swaps_records() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        core.process_event(select(&core, ana));
        add_expense(&core, "12");
        let first_group = core.view().groups[0].id;

        // A second group with its own local members (same display names are
        // allowed; membership never crosses groups).
        core.process_event(Event::SetNewGroupName("Other".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        core.process_event(Event::StageNewPerson { name: "Bo".into() });
        core.process_event(Event::CreateGroup);
        assert!(core.view().group.unwrap().expenses.is_empty());

        let effects = core.process_event(Event::SwitchGroup(first_group));
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::ReadGroup(_)))
        );
        assert_eq!(core.view().screen, Screen::GroupDetail);

        let expense = Expense {
            id: Uuid::new_v4(),
            group_id: first_group,
            description: "stored".into(),
            paid_by: ana,
            currency: "EUR".into(),
            datetime: Utc::now(),
            money: domain::MoneySplit {
                amount: bigdecimal::BigDecimal::from(12),
                splits: vec![domain::Split {
                    member_id: ana,
                    kind: SplitKind::Ratio(domain::Ratio::equal_share(1).unwrap()),
                }],
                split_mode: SplitMode::Equal,
                exchange_rate: None,
                converted_amount: None,
                converted_currency: None,
            },
        };
        let effects = core.process_event(Event::GroupLoaded {
            group_id: first_group,
            generation: 1,
            data: GroupData {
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
        let core = setup_two_members();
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
        assert_eq!(vm.activity[0].summary, "Lunch, 12.00 EUR");
        assert_eq!(vm.group.unwrap().activity.len(), 1);
    }

    #[test]
    fn activity_deletion_uses_record_group_map_and_last_expense_payload() {
        let core = core();
        let mut history = setup_two_members_history(&core);
        let created = add_expense_description(&core, "Lunch", "12");
        history.extend(created.events.iter().cloned());
        let expense_id = created.model.expenses[0].id;
        let deleted = persist_effects(&core, Event::DeleteExpense(expense_id)).remove(0);
        history.extend(deleted.events.iter().cloned());
        receive_history(&core, history);

        let vm = core.view();
        let activity = &vm.group.unwrap().activity;
        // The full injected history projects: creation, two member adds, the
        // expense, and its deletion.
        assert_eq!(activity.len(), 5);
        assert_eq!(activity[0].verb, "deleted");
        assert_eq!(activity[0].version, deleted.events[0].id);
        assert_eq!(activity[0].summary, "Lunch, 12.00 EUR");
        assert_eq!(activity[0].text, "Ana deleted Lunch, 12.00 EUR");
        assert_eq!(activity[1].verb, "added");
        assert_eq!(activity[1].version, created.events[0].id);
        assert!(!activity[0].pending);
    }

    #[test]
    fn add_member_allows_duplicate_names_and_selects_the_creator() {
        let core = core();
        core.process_event(Event::SetNewGroupName("Trip".to_string()));
        core.process_event(Event::SetCreatorName("Ana".to_string()));
        core.process_event(Event::CreateGroup);
        let group_id = core.view().groups[0].id;
        assert_eq!(core.view().selected_member, Some(entity_id(&core, "Ana")));
        // Duplicate display names are allowed: identity is the member UUID.
        core.process_event(Event::AddMember {
            group_id,
            name: "Ana".to_string(),
        });
        assert_eq!(core.view().members.len(), 2);
        let vm = core.view();
        let names: Vec<&str> = vm
            .members
            .iter()
            .map(|member| member.display_name.as_str())
            .collect();
        assert_eq!(names, vec!["Ana", "Ana"]);
    }

    #[test]
    fn expense_validation_rejects_bad_amount_and_non_participant_payer() {
        let core = setup_two_members();
        let outsider = Uuid::new_v4();
        let ana = entity_id(&core, "Ana");
        core.process_event(select(&core, ana));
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
            Some("Unknown member is no longer in this group. Choose another payer.")
        );
        assert!(core.view().group.unwrap().expenses.is_empty());
    }

    #[test]
    fn custom_split_validation_uses_exact_spec_copy() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetDraftAmount("100".to_string()));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "20".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "1/2".into(),
        });
        core.process_event(Event::SubmitExpense);
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("The ratios add up to 1/2, but must total 1. Adjust them.")
        );
        // Reviewed behavior: an invalid allocation disables Save (can_save =
        // no impacts && evaluation.ok), not only an empty selection.
        assert!(
            !core.view().editor.can_save,
            "an invalid allocation disables Save"
        );
        assert_eq!(core.view().editor.footer_title, "40.00 EUR unassigned");
        assert_eq!(
            core.view().editor.footer_detail,
            "Fractions of 80.00 EUR must add up to 1."
        );

        core.process_event(Event::SetCustomShare {
            member_id: bo,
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
            member_id: ana,
            input: "100".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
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
    fn remainder_split_mode_deducts_amounts_and_splits_the_remainder_via_events() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("100".to_string()));
        // Equal → Remainder first visit materializes Auto (blank) rows for the
        // checked members: everyone shares the remainder equally.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        assert_eq!(core.view().editor.split_mode, SplitMode::Remainder);
        // Both advanced choices read "custom" on the form.
        assert_eq!(core.view().editor.split_mode_label, "custom");
        assert!(
            core.view()
                .editor
                .split_rows
                .iter()
                .all(|row| row.included && row.input.is_empty())
        );
        // All blank is a valid remainder split (pure remainder split).
        assert!(core.view().editor.can_save);

        // 20 deducted for Ana; the 80 remainder splits equally between the two
        // Auto rows (Bo and Cleo).
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "20".into(),
        });
        let editor = core.view().editor;
        assert_eq!(editor.footer_title, "80.00 EUR left after fixed shares");
        assert_eq!(editor.footer_detail, "2 people · 40.00 EUR each");
        assert!(editor.can_save);
        let persisted = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let group = core.view().group.unwrap();
        assert!(
            group.expenses[0]
                .accessible_label
                .contains("Split remainder")
        );
        let expense = &persisted[0].model.expenses[0];
        assert_eq!(expense.money.split_mode, SplitMode::Remainder);
        let kind_of = |id: Uuid| {
            expense
                .money
                .splits
                .iter()
                .find(|split| split.member_id == id)
                .map(|split| match &split.kind {
                    SplitKind::Fixed(amount) => amount.to_string(),
                    SplitKind::Ratio(ratio) => ratio.to_string(),
                })
        };
        assert_eq!(kind_of(ana).as_deref(), Some("20"));
        assert_eq!(kind_of(bo).as_deref(), Some("1/2"));
        assert_eq!(kind_of(cleo).as_deref(), Some("1/2"));
        // share_of: Ana owes 20, Bo and Cleo owe 40 each of the 100 total.
        let twenty = crate::accounting::exact_decimal(&BigDecimal::from(20));
        let forty = crate::accounting::exact_decimal(&BigDecimal::from(40));
        assert_eq!(crate::accounting::share_of(expense, ana), twenty);
        assert_eq!(crate::accounting::share_of(expense, bo), forty);
        assert_eq!(crate::accounting::share_of(expense, cleo), forty);

        // Re-open the saved expense (the acknowledged save cleared the
        // editor): the remainder participants reload as included Auto rows.
        core.process_event(Event::OpenExpenseForm(Some(expense.id)));
        let editor = core.view().editor;
        assert_eq!(editor.split_mode, SplitMode::Remainder);
        assert!(editor.split_rows.iter().all(|row| row.included));
        let input_of = |id: Uuid| {
            editor
                .split_rows
                .iter()
                .find(|row| row.member_id == id)
                .map(|row| row.input.clone())
        };
        assert_eq!(input_of(ana).as_deref(), Some("20"));
        assert_eq!(input_of(bo).as_deref(), Some(""));
        assert_eq!(input_of(cleo).as_deref(), Some(""));

        // An explicit zero on a checked row is an error now, not a silent
        // exclusion.
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "0".into(),
        });
        let editor = core.view().editor;
        assert_eq!(editor.footer_title, "Check Bo's share");
        assert_eq!(editor.footer_detail, "Uncheck Bo to exclude them.");
        assert!(!editor.can_save);
        let effects = core.process_event(Event::SubmitExpense);
        assert!(persist_operations(effects).is_empty());
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("Uncheck Bo to exclude them.")
        );

        // Exclusion happens via the checkbox: unchecking Bo suspends his input
        // text; Cleo (blank) alone takes the 80 remainder after Ana's fixed 20.
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        let editor = core.view().editor;
        let bo_row = editor
            .split_rows
            .iter()
            .find(|row| row.member_id == bo)
            .unwrap();
        assert!(!bo_row.included);
        assert_eq!(bo_row.computed_text, "Excluded");
        assert_eq!(bo_row.input, "0", "unchecking suspends the raw text");
        assert_eq!(editor.footer_title, "80.00 EUR left after fixed shares");
        assert_eq!(editor.footer_detail, "Cleo · 80.00 EUR");
        let persisted = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let expense = &persisted[0].model.expenses[0];
        assert!(
            expense
                .money
                .splits
                .iter()
                .all(|split| split.member_id != bo)
        );
        assert!(
            expense
                .money
                .splits
                .iter()
                .any(|split| split.member_id == cleo
                    && matches!(&split.kind, SplitKind::Ratio(r) if r.to_string() == "1/1"))
        );

        // Re-opening keeps the exclusion: the stored Remainder projection
        // encodes the unchecked row as "0", which loads as no memory row — Bo
        // reopens unchecked, not as a blank Auto row that would re-enroll him.
        core.process_event(Event::OpenExpenseForm(Some(expense.id)));
        let editor = core.view().editor;
        assert_eq!(editor.split_mode, SplitMode::Remainder);
        let row_of = |id: Uuid| {
            editor
                .split_rows
                .iter()
                .find(|row| row.member_id == id)
                .cloned()
                .unwrap()
        };
        assert!(row_of(ana).included);
        assert_eq!(row_of(ana).input, "20");
        assert!(!row_of(bo).included);
        assert!(row_of(cleo).included);
        assert_eq!(row_of(cleo).input, "");
        // Saving the reloaded draft unchanged keeps Bo excluded.
        let resaved = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let resaved_expense = &resaved[0].model.expenses.last().unwrap();
        assert!(
            resaved_expense
                .money
                .splits
                .iter()
                .all(|split| split.member_id != bo)
        );

        // Fixed shares covering the total are rejected while an Auto row
        // remains (Cleo stays blank, so there is a remainder pool but no room
        // in it). Re-open the saved expense first: the acknowledged save
        // cleared the editor draft.
        core.process_event(Event::OpenExpenseForm(Some(expense.id)));
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "80".into(),
        });
        core.process_event(Event::SubmitExpense);
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("The fixed shares already cover the total. Remove some or leave a remainder.")
        );
    }

    #[test]
    fn equal_and_custom_split_mode_survive_persistence() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let equal = add_expense(&core, "12");
        assert_eq!(equal.model.expenses[0].money.split_mode, SplitMode::Equal);
        let json = serde_json::to_string(&equal.model).unwrap();
        let restored: Model = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.expenses[0].money.split_mode, SplitMode::Equal);

        let expense_id = equal.model.expenses[0].id;
        core.process_event(Event::OpenExpenseForm(Some(expense_id)));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "6".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "6".into(),
        });
        let custom = persist_effects(&core, Event::SubmitExpense).remove(0);
        assert_eq!(custom.model.expenses[0].money.split_mode, SplitMode::Custom);
        assert!(
            custom.model.expenses[0]
                .money
                .splits
                .iter()
                .all(|split| matches!(split.kind, SplitKind::Fixed(_)))
        );
        let json = serde_json::to_string(&custom.model).unwrap();
        let restored: Model = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.expenses[0].money.split_mode, SplitMode::Custom);
    }

    #[test]
    fn edit_preserves_datetime_when_time_is_unchanged_or_cleared() {
        let core = setup_two_members();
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let original = raw_persist_effects(&core, select(&core, ana)).remove(0);
        core.process_event(save_failed(&core, &original));
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some("Couldn't save locally. The change wasn't saved. Try again.")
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
        let core = setup_two_members();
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, select(&core, ana)).remove(0);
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, select(&core, ana)).remove(0);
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
        let core = setup_two_members();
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

        let newer_entity = domain::Member {
            id: Uuid::new_v4(),
            display_name: "Newer".into(),
            removed: false,
        };
        let mut loaded = operation.model.clone();
        loaded.version = newer_version;
        loaded.expenses.clear();
        loaded.settlements.clear();
        current_members_mut(&mut loaded).push(newer_entity.clone());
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
        assert!(vm.members.iter().any(|entity| entity.id == newer_entity.id));

        let fresh = raw_persist_effects(&core, Event::SubmitExpense);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].expected_version, newer_version);
        assert_ne!(fresh[0].change_id, change_id);
        assert_ne!(fresh[0].events[0].id, operation.events[0].id);
    }

    #[test]
    fn version_mismatch_retires_stale_candidate_after_authoritative_reload() {
        let core = setup_two_members();
        let group_id = core.view().groups[0].id;
        let operation = raw_persist_effects(
            &core,
            Event::AddMember {
                group_id,
                name: "Cleo".into(),
            },
        )
        .remove(0);
        let change_id = operation.change_id;
        let created_id = current_members(&operation.model).last().unwrap().id;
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
        current_members_mut(&mut loaded).retain(|entity| entity.id != created_id);
        core.process_event(reconciled(&core, loaded));
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some(SAVED_DATA_CHANGED)
        );
        assert!(
            !core
                .view()
                .members
                .iter()
                .any(|entity| entity.id == created_id)
        );

        let fresh = raw_persist_effects(
            &core,
            Event::AddMember {
                group_id,
                name: "Dana".into(),
            },
        );
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].expected_version, actual);
        assert_ne!(fresh[0].change_id, change_id);
    }

    #[test]
    fn dismiss_error_keeps_confirmed_and_unknown_recovery() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, select(&core, ana)).remove(0);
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
        let core = setup_two_members();
        let authoritative_group = core.view().groups[0].id;
        core.process_event(Event::SetNewGroupName("Second".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        let operation = raw_persist_effects(&core, Event::CreateGroup).remove(0);
        let change_id = operation.change_id;
        let created_id = operation.model.groups.last().unwrap().id;
        assert_eq!(operation.staging, SaveStaging::Staged);
        assert!(
            !core
                .view()
                .groups
                .iter()
                .any(|ledger| ledger.id == created_id),
            "staged creation must not mutate live committed state"
        );
        assert_eq!(core.view().group_new.name, "Second");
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
        loaded.groups.retain(|ledger| ledger.id != created_id);
        loaded.session.current_group = Some(authoritative_group);
        loaded.session.new_group = NewGroupDraft::default();
        core.process_event(reconciled(&core, loaded));
        let vm = core.view();
        assert_eq!(vm.save_state, SaveState::Idle);
        assert_eq!(vm.recovery_message, None);
        assert_eq!(vm.recovery_action, None);
        assert!(!vm.can_cancel_save);
        assert!(!vm.groups.iter().any(|ledger| ledger.id == created_id));
        assert_eq!(vm.group_new.name, "Second");
        assert_eq!(vm.group_new.creator_name, "Ana");

        let fresh = raw_persist_effects(&core, Event::CreateGroup);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].expected_version, operation.expected_version);
        assert_ne!(fresh[0].change_id, change_id);
        assert_eq!(fresh[0].staging, SaveStaging::Staged);
    }

    #[test]
    fn cancel_legacy_optimistic_save_is_not_exposed_or_accepted() {
        let core = setup_two_members();
        let group_id = core.view().groups[0].id;
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(
            &core,
            Event::RenameMember {
                group_id,
                member_id: ana,
                new_display_name: "Cleo".into(),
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
                .members
                .iter()
                .any(|entity| entity.display_name == "Cleo"),
            "legacy optimistic state is not silently rolled back"
        );
    }

    #[test]
    fn verified_commit_with_newer_version_reloads_before_publishing() {
        let core = setup_two_members();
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

        let newer_entity = domain::Member {
            id: Uuid::new_v4(),
            display_name: "Newer".into(),
            removed: false,
        };
        let mut loaded = operation.model.clone();
        loaded.version = newer_version;
        current_members_mut(&mut loaded).push(newer_entity.clone());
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
        assert!(vm.members.iter().any(|entity| entity.id == newer_entity.id));
    }

    #[test]
    fn stale_absent_lookup_cannot_affect_later_attempt_or_authorize_retry_or_cancel() {
        let core = setup_two_members();
        core.process_event(Event::SetNewGroupName("Second".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        let operation = raw_persist_effects(&core, Event::CreateGroup).remove(0);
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
        let core = setup_two_members();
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, select(&core, ana)).remove(0);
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
        assert_eq!(core.view().members.len(), 2);
        assert_eq!(core.view().selected_member, Some(ana));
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
        let core = setup_two_members();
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
        let mut model = Model::default();
        model.set_authoritative_version(0);
        let core = TestCore(Core::new_with(BorrowChecker, model));
        core.process_event(Event::SetNewGroupName("First".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        let operation = raw_persist_effects(&core, Event::CreateGroup).remove(0);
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
        assert!(vm.groups.is_empty());
        assert_eq!(vm.group_new.name, "First");
        assert_eq!(vm.group_new.creator_name, "Ana");
    }

    #[test]
    fn reconciled_delete_rejects_edit_submit_and_retains_input() {
        let core = setup_two_members();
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
        let core = setup_two_members();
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
        let operation = raw_persist_effects(&core, select(&core, ana)).remove(0);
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
    fn retry_group_load_respects_write_gate_before_and_after_save_resolution() {
        let core = setup_two_members();
        let first = core.view().groups[0].id;
        core.process_event(Event::SetNewGroupName("Second".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        core.process_event(Event::StageNewPerson { name: "Bo".into() });
        core.process_event(Event::CreateGroup);
        let ana = entity_id(&core, "Ana");

        let effects = core.process_event_raw(Event::SwitchGroup(first));
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadGroup(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        core.process_event(Event::GroupLoadFailed {
            group_id: first,
            generation,
        });
        assert_eq!(core.view().group_load_error.unwrap().group_id, first);

        let operation = raw_persist_effects(&core, select(&core, ana)).remove(0);
        let effects = core.process_event_raw(Event::RetryGroupLoad);
        assert!(
            effects
                .iter()
                .all(|effect| !matches!(effect, Effect::ReadGroup(_)))
        );
        assert!(!core.view().loading_group);
        assert_eq!(core.view().recovery_message.as_deref(), Some(SAVE_ERROR));

        core.process_event(save_succeeded(&core, &operation));
        let effects = core.process_event_raw(Event::RetryGroupLoad);
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::ReadGroup(_)))
        );
        assert!(core.view().loading_group);
        assert_eq!(
            core.view()
                .groups
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            core.view().groups[1].id,
            "the last good ledger remains until the read succeeds"
        );
    }

    #[test]
    fn committed_different_enters_integrity_state_and_allows_only_reload() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, select(&core, ana)).remove(0);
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
        let core = setup_two_members();
        add_expense(&core, "12");
        core.process_event(Event::InjectTestDispute);
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        open_settle(&core, bo, ana, "EUR", 600);
        let generic_error = core.view().error.clone();
        assert!(generic_error.is_some());

        let operation = raw_persist_effects(&core, select(&core, ana)).remove(0);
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
        let core = setup_two_members();
        core.process_event(Event::SetNewGroupName("Candidate".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        let operation = raw_persist_effects(&core, Event::CreateGroup).remove(0);
        let change_id = operation.change_id;
        let created_id = operation.model.groups.last().unwrap().id;
        let newer_version = operation.model.version + 1;
        assert!(
            !core
                .view()
                .groups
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
            .groups
            .iter_mut()
            .find(|ledger| ledger.id == created_id)
            .unwrap()
            .display_name = "Authoritative newer name".into();
        core.process_event(Event::Reconciled(Box::new(loaded), reload.attempt_id));

        let vm = core.view();
        assert_eq!(vm.save_state, SaveState::Idle);
        assert_eq!(
            vm.groups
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
        let core = setup_two_members();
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
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let effects = core.process_event_raw(Event::OpenSettle {
            group_id: core.view().groups[0].id,
            from: bo,
            to: ana,
            currency: "EUR".to_string(),
            open_amount_cents: 600,
        });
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
        let core = setup_two_members();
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
        let core = setup_two_members();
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
        assert_eq!(resolved.events[0].event_type, "expense.resolved");
        assert_eq!(
            resolved.model.expenses[0].money.amount,
            bigdecimal::BigDecimal::from(12)
        );
        assert_eq!(
            resolved.model.expenses[0].description,
            "Lunch (conflicting edit)"
        );
        assert!(resolved.model.disputes.is_empty());
        assert!(resolved.model.session.fixture_disputes.is_empty());
        let vm = core.view();
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert!(vm.disputes.is_empty());
        let group = vm.group.unwrap();
        assert!(!group.disputed);
        assert!(!group.balances.is_empty());
        assert_eq!(group.expenses[0].paid_text, "Ana paid 12.00 EUR");
    }

    #[test]
    fn inject_and_resolve_delete_lifecycle() {
        let core = setup_two_members();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::InjectTestDispute);
        let version_id = core.view().dispute_review.unwrap().choices[2].version_id;
        core.process_event(Event::PickDisputeVersion {
            expense_id,
            version_id,
        });
        let resolved = persist_effects(&core, Event::ResolveDeleteExpense { expense_id }).remove(0);
        assert_eq!(resolved.events[0].event_type, "expense.resolved");
        assert!(resolved.model.expenses.is_empty());
        assert!(resolved.model.disputes.is_empty());
        assert!(resolved.model.session.fixture_disputes.is_empty());
        let vm = core.view();
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert!(vm.disputes.is_empty());
        assert!(vm.group.unwrap().expenses.is_empty());
    }

    #[test]
    fn editor_previews_and_empty_split_hint_are_host_formatted() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("12".into()));
        let vm = core.view();
        assert_eq!(vm.editor.each_text, "6.00 EUR each");
        assert_eq!(vm.editor.assigned_text, "12.00 EUR of 12.00 EUR ✓");
        // The pinned two-line footer replaces the old allocation bar.
        assert_eq!(vm.editor.footer_title, "6.00 EUR each");
        assert_eq!(vm.editor.footer_detail, "2 people included");
        assert!(vm.editor.footer_ok);
        assert_eq!(vm.editor.custom_hint, "Select who shares this expense.");
        assert!(vm.editor.equal_preview_visible);
        assert!(vm.editor.can_save);

        for id in [ana, bo] {
            core.process_event(Event::ToggleDraftParticipant { id, checked: false });
        }
        let vm = core.view();
        assert!(!vm.editor.can_save);
        assert!(!vm.editor.equal_preview_visible);
        assert_eq!(vm.editor.save_hint, "Select at least one participant.");
        assert_eq!(vm.editor.footer_title, "Select at least one person.");
        assert_eq!(vm.editor.footer_detail, "");
        assert!(!vm.editor.footer_ok);
        for id in [ana, bo] {
            core.process_event(Event::ToggleDraftParticipant { id, checked: true });
        }
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        assert!(core.view().editor.can_save);
        assert_eq!(core.view().editor.custom_shares[0].input, "1/2");
        assert_eq!(core.view().editor.custom_shares[1].input, "1/2");
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "6".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "6".into(),
        });
        let vm = core.view();
        assert!(vm.editor.can_save);
        assert_eq!(vm.editor.assigned_text, "12.00 EUR of 12.00 EUR ✓");
        // Advanced choices pin the evaluation footer as the remainder line.
        assert_eq!(vm.editor.footer_title, "Fully assigned");
        assert_eq!(vm.editor.footer_detail, "12.00 EUR across 2 people");
        assert!(vm.editor.footer_ok);
        assert_eq!(vm.editor.remainder_text, "Fully assigned");
        assert_eq!(
            vm.editor.custom_hint,
            "Enter amounts or fractions like 1/2. Fractions apply after fixed amounts."
        );
        assert!(!vm.editor.equal_preview_visible);
    }

    #[test]
    fn editor_split_pills_track_participation_per_mode() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        fn pill_checked(core: &TestCore, id: Uuid) -> bool {
            core.view()
                .editor
                .split_pills
                .iter()
                .find(|pill| pill.id == id)
                .map(|pill| pill.checked)
                .unwrap()
        }
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("12".into()));

        // Equal mode: pills mirror the equal choice's inclusion flags.
        assert!(pill_checked(&core, ana));
        assert!(pill_checked(&core, bo));
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        assert!(pill_checked(&core, ana));
        assert!(!pill_checked(&core, bo));

        // Custom mode (first visit) materializes from the equal choice: the
        // excluded Bo stays excluded. Pills mirror the active choice's
        // checkboxes, not the share text.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        assert!(pill_checked(&core, ana));
        assert!(!pill_checked(&core, bo));
        // Typing a share for a member with no row creates an included row…
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "6".into(),
        });
        assert!(pill_checked(&core, bo));
        // …but editing an existing row's text never changes inclusion:
        // clearing the input leaves the pill checked (a checked blank is an
        // error, not a silent exclusion).
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: String::new(),
        });
        assert!(pill_checked(&core, bo));
        assert_eq!(core.view().editor.footer_title, "Check Bo's share");
        assert_eq!(
            core.view().editor.footer_detail,
            "Enter a share or uncheck Bo."
        );
        // The checkbox alone flips the pill.
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        assert!(!pill_checked(&core, bo));
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: true,
        });
        assert!(pill_checked(&core, bo));

        // Remainder mode (first visit): both checked rows materialize as Auto.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        assert!(pill_checked(&core, ana));
        assert!(pill_checked(&core, bo));
        // A typed zero errors but does not uncheck the pill…
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "0".into(),
        });
        assert!(pill_checked(&core, bo));
        assert_eq!(core.view().editor.footer_title, "Check Bo's share");
        assert_eq!(
            core.view().editor.footer_detail,
            "Uncheck Bo to exclude them."
        );
        // …only the checkbox excludes.
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        assert!(!pill_checked(&core, bo));
    }

    #[test]
    fn split_screen_snapshot_restores_the_draft_exactly() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        type EditorState = (SplitMode, Vec<(Uuid, bool)>, Vec<(Uuid, String)>);
        fn editor_state(core: &TestCore) -> EditorState {
            let editor = core.view().editor;
            (
                editor.split_mode,
                editor
                    .equal_participants
                    .iter()
                    .map(|p| (p.id, p.checked))
                    .collect(),
                editor
                    .custom_shares
                    .iter()
                    .map(|s| (s.member_id, s.input.clone()))
                    .collect(),
            )
        }
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("12".into()));
        core.process_event(Event::SetDraftDescription("Lunch".into()));
        core.process_event(Event::SnapshotSplitDraft);

        // The visit changes mode, membership and share inputs live.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "12".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "0".into(),
        });
        assert_eq!(core.view().editor.split_mode, SplitMode::Custom);

        // Done keeps the live draft and drops the snapshot: a later
        // restore-style close changes nothing.
        core.process_event(Event::CloseSplitScreen { restore: false });
        let after_done = editor_state(&core);
        core.process_event(Event::CloseSplitScreen { restore: true });
        assert_eq!(editor_state(&core), after_done);

        // A new visit snapshots again; Back restores the entry state exactly.
        // The snapshot is a full draft clone, so custom-row existence is
        // preserved too (a row absent at entry must not reappear as a blank
        // row, which would enroll the member in a remainder split).
        core.process_event(Event::SetDraftSplitMode(SplitMode::Equal));
        core.process_event(Event::SnapshotSplitDraft);
        let entry = editor_state(&core);
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "4".into(),
        });
        core.process_event(Event::CloseSplitScreen { restore: true });
        assert_eq!(editor_state(&core), entry);
        let editor = core.view().editor;
        assert_eq!(editor.amount_text, "12");
        assert_eq!(editor.description, "Lunch");
    }

    #[test]
    fn delete_expense_removes_it_from_balances_but_keeps_history_event() {
        let core = setup_two_members();
        let created = add_expense(&core, "12");
        let expense_id = created.model.expenses[0].id;
        let persists = persist_effects(&core, Event::DeleteExpense(expense_id));
        assert_eq!(persists.len(), 1);
        assert_eq!(persists[0].events.len(), 1);
        assert_eq!(persists[0].events[0].event_type, "expense.deleted");
        assert_eq!(persists[0].events[0].previous.len(), 1);
        let group = core.view().group.unwrap();
        assert!(group.expenses.is_empty());
        assert!(group.balances.iter().all(|balance| {
            balance
                .amounts
                .iter()
                .all(|amount| amount.amount_text == "Settled")
        }));
        assert_eq!(persists[0].model.record_heads.len(), 4);
    }

    #[test]
    fn record_settlement_settles_balances() {
        let core = setup_two_members();
        add_expense(&core, "12");
        let bo = entity_id(&core, "Bo");
        let ana = entity_id(&core, "Ana");
        // Open the sheet from the reviewed transfer: Bo owes Ana 6.00 EUR.
        open_settle(&core, bo, ana, "EUR", 600);
        // The full open amount is prefilled; confirm records it as-is.
        assert_eq!(core.view().settle.amount_text, "6.00");
        let persists = persist_effects(&core, Event::RecordSettlement);
        assert_eq!(persists[0].events[0].event_type, "settlement.recorded");
        assert_eq!(persists[0].model.settlements[0].currency, "EUR");
        assert_eq!(persists[0].model.settlements[0].obligation_currency, "EUR");
        assert!(core.view().group.unwrap().balances.iter().all(|balance| {
            balance
                .amounts
                .iter()
                .all(|amount| amount.amount_text == "Settled")
        }));
    }

    #[test]
    fn settlement_rejects_same_payer_and_receiver() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        // Parties are fixed at open: identical payer and receiver are
        // rejected when the sheet opens, before any draft exists.
        let effects = core.process_event_raw(Event::OpenSettle {
            group_id: core.view().groups[0].id,
            from: ana,
            to: ana,
            currency: "EUR".to_string(),
            open_amount_cents: 100,
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(
            core.view().error.as_deref(),
            Some("Payer and receiver must differ")
        );
        // No draft was filled.
        assert_eq!(core.view().settle.payer_name, "");
    }

    #[test]
    fn propose_settlement_plan_computes_and_shows_plan() {
        let core = setup_two_members();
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
        let core = setup_two_members();
        // No expenses — all balances are zero.
        core.process_event(Event::ProposeSettlementPlan);
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn propose_settlement_plan_blocked_by_dispute() {
        let core = setup_two_members();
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
    fn plans_cleared_after_expense_change() {
        let core = setup_two_members();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);

        // Add another expense — balances change, plan becomes stale.
        add_expense(&core, "6");

        // Plans should have been cleared by the expense mutation.
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn plans_cleared_after_manual_settlement() {
        let core = setup_two_members();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);

        // Record a manual settlement — balances change.
        let bo = entity_id(&core, "Bo");
        let ana = entity_id(&core, "Ana");
        open_settle(&core, bo, ana, "EUR", 600);
        persist_effects(&core, Event::RecordSettlement);

        // Plans should have been cleared by the settlement mutation.
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn confirm_rejects_when_the_open_amount_changed_since_open() {
        let core = setup_two_members();
        let submitted = add_expense(&core, "12");
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let group_id = core.view().groups[0].id;
        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);
        // Open the sheet from the reviewed transfer: Bo owes Ana 6.00 EUR.
        open_settle(&core, bo, ana, "EUR", 600);

        // A remote change arrives through sync: the pulled model carries an
        // extra expense. Unlike the local mutation handlers, the Synced
        // handler hydrates domain fields without clearing proposed plans, so
        // the plan survives with balances that no longer match.
        let mut pulled = submitted.model.clone();
        let half = domain::Ratio::equal_share(2).unwrap();
        pulled.expenses.push(Expense {
            id: Uuid::new_v4(),
            group_id,
            description: "remote".into(),
            paid_by: bo,
            currency: "EUR".into(),
            datetime: Utc::now(),
            money: domain::MoneySplit {
                amount: bigdecimal::BigDecimal::from(6),
                splits: vec![
                    domain::Split {
                        member_id: ana,
                        kind: SplitKind::Ratio(half.clone()),
                    },
                    domain::Split {
                        member_id: bo,
                        kind: SplitKind::Ratio(half),
                    },
                ],
                split_mode: SplitMode::Equal,
                exchange_rate: None,
                converted_amount: None,
                converted_currency: None,
            },
        });

        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .expect("sync emits one Sync effect");
        core.process_event(Event::Synced {
            attempt_id,
            integrated: 1,
            pushed: false,
            pending: Vec::new(),
            version: submitted.model.version + 1,
            model: Some(Box::new(pulled)),
            conflicts: 0,
            error: None,
        });

        // The sync changed balances but left the proposed plan in place.
        assert_eq!(core.view().settlement_plans.len(), 1);

        // Confirm now hits the staleness path: the recomputed open obligation
        // (Bo owes Ana 3.00 after the remote expense) no longer matches the
        // 6.00 captured at open. No persist, the refreshed-plan error, and
        // the stored plans cleared so the shell re-proposes.
        let effects = core.process_event_raw(Event::RecordSettlement);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Persist(_))));
        assert_eq!(
            core.view().settle.error.as_deref(),
            Some("Balances changed since this payment was opened. Review the refreshed plan.")
        );
        assert!(core.view().settlement_plans.is_empty());
    }

    #[test]
    fn open_settle_prefills_the_full_open_amount_and_fixes_parties() {
        let core = setup_two_members();
        add_expense(&core, "12");
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let screen_before = core.view().screen;

        open_settle(&core, bo, ana, "EUR", 600);

        let vm = core.view();
        // The sheet is shell-side: no core screen change.
        assert_eq!(vm.screen, screen_before);
        // Parties fixed at open, with avatar presentation.
        assert_eq!(vm.settle.payer_name, "Bo");
        assert_eq!(vm.settle.payer_initial, "B");
        assert_eq!(vm.settle.receiver_name, "Ana");
        assert_eq!(vm.settle.receiver_initial, "A");
        assert_eq!(vm.settle.currency, "EUR");
        // The full open amount is prefilled; nothing remains.
        assert_eq!(vm.settle.open_amount_text, "6.00 EUR");
        assert_eq!(vm.settle.amount_text, "6.00");
        assert_eq!(vm.settle.remaining_text, "0.00 EUR");
        assert_eq!(vm.settle.error, None);
        // Direction relative to the selected identity (Ana, the creator).
        assert_eq!(vm.settle.direction_text, "Bo owes you");
    }

    #[test]
    fn dismiss_settle_discards_the_draft_and_keeps_plans() {
        let core = setup_two_members();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        let vm = core.view();
        assert_eq!(vm.settlement_plans.len(), 1);
        // Open the sheet from the reviewed plan transfer.
        let transfer = &vm.settlement_plans[0].transfers[0];
        open_settle(
            &core,
            transfer.from,
            transfer.to,
            "EUR",
            transfer.amount_cents,
        );
        core.process_event(Event::SetSettleAmount("4".into()));
        let vm = core.view();
        assert_eq!(vm.settle.payer_name, "Bo");
        assert_eq!(vm.settle.amount_text, "4");

        // Close/Back before saving discards the draft…
        let effects = core.process_event_raw(Event::DismissSettle);
        // …session-only: no persist, no domain change…
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        let vm = core.view();
        assert_eq!(vm.settle.payer_name, "");
        assert_eq!(vm.settle.receiver_name, "");
        assert_eq!(vm.settle.amount_text, "");
        assert_eq!(vm.settle.currency, "");
        assert_eq!(vm.settle.error, None);
        // …and the stored plans stay untouched for the Balances tab.
        assert_eq!(vm.settlement_plans.len(), 1);

        // The discarded draft cannot be confirmed.
        let effects = core.process_event_raw(Event::RecordSettlement);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
    }

    #[test]
    fn set_settle_amount_accepts_both_decimal_separators_and_validates_live() {
        let core = setup_two_members();
        add_expense(&core, "12");
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        open_settle(&core, bo, ana, "EUR", 600);

        // Comma and period decimals are both accepted and normalized.
        core.process_event(Event::SetSettleAmount("2,50".into()));
        let vm = core.view();
        assert_eq!(vm.settle.amount_text, "2.50");
        assert_eq!(vm.settle.error, None);
        assert_eq!(vm.settle.remaining_text, "3.50 EUR");
        core.process_event(Event::SetSettleAmount("2.50".into()));
        let vm = core.view();
        assert_eq!(vm.settle.amount_text, "2.50");
        assert_eq!(vm.settle.error, None);
        assert_eq!(vm.settle.remaining_text, "3.50 EUR");

        // Zero, overpayment, sub-cent precision and malformed input reject.
        core.process_event(Event::SetSettleAmount("0".into()));
        assert_eq!(
            core.view().settle.error.as_deref(),
            Some("The amount must be a positive number in EUR.")
        );
        core.process_event(Event::SetSettleAmount("7".into()));
        let vm = core.view();
        assert_eq!(
            vm.settle.error.as_deref(),
            Some("The amount exceeds the open balance of 6.00 EUR.")
        );
        // Display-only clamp: over-open input never shows negative remaining.
        assert_eq!(vm.settle.remaining_text, "0.00 EUR");
        core.process_event(Event::SetSettleAmount("0.001".into()));
        assert_eq!(
            core.view().settle.error.as_deref(),
            Some("The amount must be a whole number of EUR cents.")
        );
        core.process_event(Event::SetSettleAmount("abc".into()));
        assert_eq!(
            core.view().settle.error.as_deref(),
            Some("The amount must be a positive number in EUR.")
        );
        // Negative input: rejected live, and the remaining line clamps to the
        // full open amount instead of growing past it.
        core.process_event(Event::SetSettleAmount("-2".into()));
        let vm = core.view();
        assert_eq!(
            vm.settle.error.as_deref(),
            Some("The amount must be a positive number in EUR.")
        );
        assert_eq!(vm.settle.remaining_text, "6.00 EUR");
        // Blank input carries no live error; confirmation re-validates.
        core.process_event(Event::SetSettleAmount("".into()));
        let vm = core.view();
        assert_eq!(vm.settle.error, None);
        assert_eq!(vm.settle.remaining_text, "6.00 EUR");
    }

    #[test]
    fn confirm_records_a_single_payment_in_a_non_home_obligation_currency() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let group_id = core.view().groups[0].id;
        // Home currency derives from the first expense: EUR.
        add_expense(&core, "12");
        // A USD expense: Ana pays 20, split equally — Bo owes Ana 10 USD.
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("20".into()));
        core.process_event(Event::SetDraftCurrency("USD".into()));
        persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().group.as_ref().unwrap().currency, "EUR");

        core.process_event(Event::ProposeSettlementPlan);
        let vm = core.view();
        assert_eq!(vm.settlement_plans.len(), 2);
        let usd_plan = vm
            .settlement_plans
            .iter()
            .find(|plan| plan.currency == "USD")
            .expect("a USD plan");
        let transfer = &usd_plan.transfers[0];
        assert_eq!(transfer.from, bo);
        assert_eq!(transfer.to, ana);
        assert_eq!(transfer.amount_cents, 1000);

        // Open the sheet from the reviewed USD transfer and confirm as-is.
        open_settle(
            &core,
            transfer.from,
            transfer.to,
            "USD",
            transfer.amount_cents,
        );
        let persists = persist_effects(&core, Event::RecordSettlement);
        assert_eq!(persists.len(), 1);
        assert_eq!(persists[0].events.len(), 1);
        let settlement = &persists[0].model.settlements[0];
        assert_eq!(settlement.currency, "USD");
        assert_eq!(settlement.obligation_currency, "USD");
        assert_eq!(settlement.amount, bigdecimal::BigDecimal::from(10));
        assert_eq!(
            settlement.obligation_amount,
            bigdecimal::BigDecimal::from(10)
        );
        assert_eq!(settlement.exchange_rate, domain::Ratio::one());

        // The USD obligation moved; the EUR leg is untouched.
        let exact = accounting::exact_balances(
            group_id,
            &persists[0].model.expenses,
            &persists[0].model.settlements,
        );
        let usd = accounting::payable_balances(&exact, "USD");
        assert!(usd.iter().all(|(_, cents)| *cents == BigInt::from(0)));
        let eur = accounting::payable_balances(&exact, "EUR");
        assert!(
            eur.iter()
                .any(|(id, cents)| *id == bo && *cents == BigInt::from(-600))
        );
        // The balances view shows no USD lines anymore.
        let group = core.view().group.unwrap();
        assert!(group.balances.iter().all(|row| {
            row.amounts
                .iter()
                .all(|amount| !amount.amount_text.contains("USD"))
        }));
    }

    #[test]
    fn partial_payment_leaves_the_remainder_open_and_replans() {
        let core = setup_two_members();
        add_expense(&core, "12");
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        open_settle(&core, bo, ana, "EUR", 600);

        // Pay only 4.00 of the 6.00 open obligation.
        core.process_event(Event::SetSettleAmount("4".into()));
        assert_eq!(core.view().settle.remaining_text, "2.00 EUR");
        let persists = persist_effects(&core, Event::RecordSettlement);
        assert_eq!(persists[0].model.settlements.len(), 1);
        assert_eq!(
            persists[0].model.settlements[0].obligation_amount,
            bigdecimal::BigDecimal::from(4)
        );

        // The remainder stays open and a re-proposed plan shows it.
        core.process_event(Event::ProposeSettlementPlan);
        let vm = core.view();
        assert_eq!(vm.settlement_plans.len(), 1);
        let transfer = &vm.settlement_plans[0].transfers[0];
        assert_eq!(transfer.from, bo);
        assert_eq!(transfer.to, ana);
        assert_eq!(transfer.amount_cents, 200);
        assert_eq!(transfer.amount_text, "2.00");
    }

    /// Handoff §6 "Lisbon" acceptance scenario, end-to-end through the public
    /// core API: EUR-home group with Ana/Bo/Cleo; four equal-split EUR
    /// expenses between Ana and Bo (Dinner 30 Ana, Coffee 8 Bo, Museum 12 Ana,
    /// Metro 6 Ana) and a custom-split USD Taxi 12 paid by Cleo (Ana 5,
    /// Bo 7). Verifies per-currency balances, the proposed plans, and one
    /// recorded payment through the OpenSettle/RecordSettlement path.
    #[test]
    fn lisbon_acceptance_fixture_balances_and_plan() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        let group_id = core.view().groups[0].id;

        add_expense_split(
            &core,
            "30",
            "EUR",
            ana,
            SplitMode::Equal,
            &[ana, bo],
            vec![],
        );
        add_expense_split(&core, "8", "EUR", bo, SplitMode::Equal, &[ana, bo], vec![]);
        add_expense_split(
            &core,
            "12",
            "EUR",
            ana,
            SplitMode::Equal,
            &[ana, bo],
            vec![],
        );
        add_expense_split(&core, "6", "EUR", ana, SplitMode::Equal, &[ana, bo], vec![]);
        let taxi = add_expense_split(
            &core,
            "12",
            "USD",
            cleo,
            SplitMode::Custom,
            &[],
            vec![
                CustomShareDraft {
                    member_id: ana,
                    input: "5".into(),
                },
                CustomShareDraft {
                    member_id: bo,
                    input: "7".into(),
                },
                CustomShareDraft {
                    member_id: cleo,
                    input: "".into(),
                },
            ],
        );
        // Home currency derives from the first expense: EUR.
        assert_eq!(core.view().group.as_ref().unwrap().currency, "EUR");

        let cents_of = |balances: &[(Uuid, BigInt)], id: Uuid| -> BigInt {
            balances
                .iter()
                .find(|(member, _)| *member == id)
                .map(|(_, cents)| cents.clone())
                .unwrap_or_else(|| BigInt::from(0))
        };
        let sum_of = |balances: &[(Uuid, BigInt)]| -> BigInt {
            balances
                .iter()
                .fold(BigInt::from(0), |acc, (_, cents)| acc + cents)
        };

        // (a) Exact and payable balances per currency, each summing to zero.
        let model = &taxi.model;
        let exact = accounting::exact_balances(group_id, &model.expenses, &model.settlements);
        assert_eq!(
            exact.get(&(ana, "EUR".to_string())),
            Some(&accounting::exact_decimal(&BigDecimal::from(20)))
        );
        assert_eq!(
            exact.get(&(bo, "EUR".to_string())),
            Some(&accounting::exact_decimal(&BigDecimal::from(-20)))
        );
        assert_eq!(
            exact.get(&(cleo, "USD".to_string())),
            Some(&accounting::exact_decimal(&BigDecimal::from(12)))
        );
        let eur = accounting::payable_balances(&exact, "EUR");
        assert_eq!(cents_of(&eur, ana), BigInt::from(2000));
        assert_eq!(cents_of(&eur, bo), BigInt::from(-2000));
        assert_eq!(cents_of(&eur, cleo), BigInt::from(0));
        assert_eq!(sum_of(&eur), BigInt::from(0));
        let usd = accounting::payable_balances(&exact, "USD");
        assert_eq!(cents_of(&usd, ana), BigInt::from(-500));
        assert_eq!(cents_of(&usd, bo), BigInt::from(-700));
        assert_eq!(cents_of(&usd, cleo), BigInt::from(1200));
        assert_eq!(sum_of(&usd), BigInt::from(0));

        // (b) Proposed plans per currency: Bo→Ana 20.00 EUR and
        // Ana→Cleo 5.00 USD + Bo→Cleo 7.00 USD, all proven.
        core.process_event(Event::ProposeSettlementPlan);
        let vm = core.view();
        assert_eq!(vm.settlement_plans.len(), 2);
        let eur_plan = vm
            .settlement_plans
            .iter()
            .find(|plan| plan.currency == "EUR")
            .expect("EUR plan");
        assert!(eur_plan.proven);
        assert_eq!(eur_plan.transfers.len(), 1);
        assert_eq!(eur_plan.transfers[0].from, bo);
        assert_eq!(eur_plan.transfers[0].to, ana);
        assert_eq!(eur_plan.transfers[0].amount_cents, 2000);
        assert_eq!(eur_plan.transfers[0].amount_text, "20.00");
        let usd_plan = vm
            .settlement_plans
            .iter()
            .find(|plan| plan.currency == "USD")
            .expect("USD plan");
        assert!(usd_plan.proven);
        assert_eq!(usd_plan.transfers.len(), 2);
        let mut transfers: Vec<(Uuid, Uuid, i64)> = usd_plan
            .transfers
            .iter()
            .map(|transfer| (transfer.from, transfer.to, transfer.amount_cents))
            .collect();
        transfers.sort();
        let mut expected = vec![(ana, cleo, 500), (bo, cleo, 700)];
        expected.sort();
        assert_eq!(transfers, expected);

        // (c) Record Ana→Cleo 5.00 USD through the record-payment path.
        open_settle(&core, ana, cleo, "USD", 500);
        let persists = persist_effects(&core, Event::RecordSettlement);
        assert_eq!(persists.len(), 1);
        let settlement = &persists[0].model.settlements[0];
        assert_eq!(settlement.from, ana);
        assert_eq!(settlement.to, cleo);
        assert_eq!(settlement.obligation_currency, "USD");
        assert_eq!(settlement.obligation_amount, BigDecimal::from(5));

        // USD balances after: Ana 0, Bo −7.00, Cleo +7.00 (still sum-zero).
        let model = &persists[0].model;
        let exact = accounting::exact_balances(group_id, &model.expenses, &model.settlements);
        let usd = accounting::payable_balances(&exact, "USD");
        assert_eq!(cents_of(&usd, ana), BigInt::from(0));
        assert_eq!(cents_of(&usd, bo), BigInt::from(-700));
        assert_eq!(cents_of(&usd, cleo), BigInt::from(700));
        assert_eq!(sum_of(&usd), BigInt::from(0));

        // A re-proposed USD plan shows only Bo→Cleo 7.00; the EUR plan is
        // untouched.
        core.process_event(Event::ProposeSettlementPlan);
        let vm = core.view();
        let usd_plan = vm
            .settlement_plans
            .iter()
            .find(|plan| plan.currency == "USD")
            .expect("USD plan");
        assert!(usd_plan.proven);
        assert_eq!(usd_plan.transfers.len(), 1);
        assert_eq!(usd_plan.transfers[0].from, bo);
        assert_eq!(usd_plan.transfers[0].to, cleo);
        assert_eq!(usd_plan.transfers[0].amount_cents, 700);
        assert_eq!(usd_plan.transfers[0].amount_text, "7.00");
        let eur_plan = vm
            .settlement_plans
            .iter()
            .find(|plan| plan.currency == "EUR")
            .expect("EUR plan");
        assert_eq!(eur_plan.transfers.len(), 1);
        assert_eq!(eur_plan.transfers[0].from, bo);
        assert_eq!(eur_plan.transfers[0].to, ana);
        assert_eq!(eur_plan.transfers[0].amount_cents, 2000);
    }

    #[test]
    fn recorded_payments_are_newest_first_group_filtered_with_historical_names() {
        let core = core();
        let mut history = setup_two_members_history(&core);
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let group_id = core.view().groups[0].id;

        // First payment: Bo pays Ana 6.00 EUR.
        let created = add_expense(&core, "12");
        history.extend(created.events.iter().cloned());
        open_settle(&core, bo, ana, "EUR", 600);
        let first = persist_effects(&core, Event::RecordSettlement).remove(0);
        history.extend(first.events.iter().cloned());

        // Second payment: another expense, then Bo pays Ana 2.00 EUR.
        let created = add_expense(&core, "4");
        history.extend(created.events.iter().cloned());
        open_settle(&core, bo, ana, "EUR", 200);
        let second = persist_effects(&core, Event::RecordSettlement).remove(0);
        history.extend(second.events.iter().cloned());

        // Rename Bo afterwards: the recorded rows must keep the historical
        // name from each payment's own causal context.
        for operation in persist_effects(
            &core,
            Event::RenameMember {
                group_id,
                member_id: bo,
                new_display_name: "Robert".to_string(),
            },
        ) {
            history.extend(operation.events.iter().cloned());
        }

        // A settlement from another group must not leak into this group's
        // Recorded section.
        history.push(EventEnvelope {
            id: Uuid::new_v4(),
            change_id: Uuid::new_v4(),
            group_id: Uuid::new_v4(),
            event_type: "settlement.recorded".into(),
            payload: DomainEvent::SettlementRecorded {
                settlement: Settlement::same_currency(
                    Uuid::new_v4(),
                    Uuid::new_v4(),
                    bo,
                    ana,
                    bigdecimal::BigDecimal::from(99),
                    "EUR".to_string(),
                    Utc::now(),
                ),
            },
            at: Utc::now(),
            by: bo.to_string(),
            previous: vec![],
            basis: vec![],
            corrects: None,
        });

        receive_history(&core, history);

        let vm = core.view();
        let group = vm.group.as_ref().unwrap();
        // Newest first, group-filtered: only this group's two payments.
        assert_eq!(group.recorded_payments.len(), 2);
        let newest = &group.recorded_payments[0];
        assert_eq!(newest.payer_name, "Bo");
        assert_eq!(newest.receiver_name, "Ana");
        assert_eq!(newest.amount_text, "2.00");
        assert_eq!(newest.currency, "EUR");
        assert_eq!(newest.accessible_label, "Bo paid Ana 2.00 EUR");
        let oldest = &group.recorded_payments[1];
        assert_eq!(oldest.amount_text, "6.00");
        assert_eq!(oldest.accessible_label, "Bo paid Ana 6.00 EUR");
        // Historical names: the current name is Robert, the rows keep Bo.
        assert_eq!(
            vm.members
                .iter()
                .find(|member| member.id == bo)
                .unwrap()
                .display_name,
            "Robert"
        );
        // The same entries stay in the activity feed.
        let settled: Vec<&ActivityVm> = group
            .activity
            .iter()
            .filter(|row| row.verb == "settled")
            .collect();
        assert_eq!(settled.len(), 2);
    }

    #[test]
    fn settlement_plan_requested_flag_distinguishes_empty_from_not_requested() {
        let core = setup_two_members();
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
        let core = setup_three_members();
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

        // A member referenced by an expense cannot be removed: the removal is
        // rejected and the projected plans stay untouched.
        core.process_event(select(&core, ana));
        let group_id = core.view().groups[0].id;
        let effects = core.process_event_raw(Event::RemoveMember {
            group_id,
            member_id: cleo,
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(
            core.view()
                .remove_rejection
                .map(|rejection| rejection.reason),
            Some(RemoveBlockReason::ExpenseReference)
        );
        assert_eq!(core.view().settlement_plans.len(), 1);

        // An unreferenced member can be tombstoned; the mutation clears the
        // now-stale plan projection.
        core.process_event(Event::AddMember {
            group_id,
            name: "Dana".to_string(),
        });
        let dana = entity_id(&core, "Dana");
        core.process_event(Event::RemoveMember {
            group_id,
            member_id: dana,
        });
        assert!(core.view().settlement_plans.is_empty());
        assert!(
            core.view()
                .members
                .iter()
                .find(|member| member.id == dana)
                .unwrap()
                .removed
        );
    }

    #[test]
    fn per_currency_errors_do_not_block_successful_plans() {
        let core = setup_two_members();
        let submitted = add_expense(&core, "12");
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let group_id = core.view().groups[0].id;

        // Hydrate a remote model whose expenses add a second currency. The
        // editor only offers EUR (SUPPORTED_CURRENCIES), but the sync/replay
        // path accepts converted multi-currency histories without validating
        // currency codes, so a pulled model can carry any code. This USD
        // expense is large enough that its balances overflow i64 cents, which
        // the solver reports as a per-currency plan error.
        let mut pulled = submitted.model.clone();
        pulled.expenses.push(Expense {
            id: Uuid::new_v4(),
            group_id,
            description: "remote USD".into(),
            paid_by: ana,
            currency: "USD".into(),
            datetime: Utc::now(),
            money: domain::MoneySplit {
                amount: bigdecimal::BigDecimal::from(100_000_000_000_000_000u64),
                splits: vec![domain::Split {
                    member_id: bo,
                    kind: SplitKind::Ratio(domain::Ratio::one()),
                }],
                split_mode: SplitMode::Custom,
                exchange_rate: None,
                converted_amount: None,
                converted_currency: None,
            },
        });

        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .expect("sync emits one Sync effect");
        core.process_event(Event::Synced {
            attempt_id,
            integrated: 1,
            pushed: false,
            pending: Vec::new(),
            version: submitted.model.version + 1,
            model: Some(Box::new(pulled)),
            conflicts: 0,
            error: None,
        });

        core.process_event(Event::ProposeSettlementPlan);
        let vm = core.view();
        // The EUR balances still produce a successful plan...
        assert_eq!(vm.settlement_plans.len(), 1);
        assert_eq!(vm.settlement_plans[0].currency, "EUR");
        // ...while USD fails on its own, without blocking the EUR plan.
        assert_eq!(vm.settlement_plan_errors.len(), 1);
        assert_eq!(vm.settlement_plan_errors[0].currency, "USD");
        assert_eq!(
            vm.settlement_plan_errors[0].message,
            "Amounts in USD are too large to compute a settlement plan."
        );
    }

    #[test]
    fn reproposal_blocked_during_pending_save() {
        let core = setup_two_members();
        add_expense(&core, "12");
        let bo = entity_id(&core, "Bo");
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::ProposeSettlementPlan);
        // A confirmed payment leaves its save unresolved.
        open_settle(&core, bo, ana, "EUR", 600);
        let persists = raw_persist_effects(&core, Event::RecordSettlement);
        assert_eq!(persists.len(), 1);

        // Try to repropose while the save is unresolved.
        let effects = core.process_event_raw(Event::ProposeSettlementPlan);
        // Should get a Notify effect, not a state change.
        assert!(effects.iter().any(|e| matches!(e, Effect::Notify(_))));
    }

    #[test]
    fn viewmodel_hides_plans_after_group_switch() {
        let core = setup_two_members();
        add_expense(&core, "12");
        core.process_event(Event::ProposeSettlementPlan);
        assert_eq!(core.view().settlement_plans.len(), 1);

        // Create a second group and switch to it.
        core.process_event(Event::SetNewGroupName("Second".to_string()));
        core.process_event(Event::SetCreatorName("Ana".to_string()));
        core.process_event(Event::StageNewPerson {
            name: "Bo".to_string(),
        });
        core.process_event(Event::CreateGroup);

        // Switch to the second group.
        let second_id = core.view().groups[1].id;
        core.process_event(Event::SwitchGroup(second_id));
        // Simulate the ledger load response.
        let effects = core.process_event_raw(Event::SwitchGroup(second_id));
        let generation = effects
            .iter()
            .find_map(|e| match e {
                Effect::ReadGroup(op) => Some(op.operation.generation),
                _ => None,
            })
            .unwrap();
        core.process_event(Event::GroupLoaded {
            group_id: second_id,
            generation,
            data: GroupData {
                expenses: vec![],
                settlements: vec![],
            },
        });

        // Plans from the first group must not be visible.
        assert!(core.view().settlement_plans.is_empty());
        assert!(!core.view().settlement_plan_requested);
    }

    #[test]
    fn removing_a_member_tombstones_it_and_blocks_self_removal() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let group_id = core.view().groups[0].id;
        core.process_event(select(&core, ana));
        // Self-removal is blocked with a typed rejection, not a mutation.
        let effects = core.process_event(Event::RemoveMember {
            group_id,
            member_id: ana,
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(
            core.view().error.as_deref(),
            Some("You can't remove yourself from this group.")
        );
        assert_eq!(
            core.view()
                .remove_rejection
                .map(|rejection| rejection.reason),
            Some(RemoveBlockReason::SelfMember)
        );
        assert!(
            !core
                .view()
                .members
                .iter()
                .find(|member| member.id == ana)
                .unwrap()
                .removed
        );
        // Bo is unreferenced, so removal tombstones the group-local record.
        core.process_event(Event::RemoveMember {
            group_id,
            member_id: bo,
        });
        let bo_vm = core
            .view()
            .members
            .iter()
            .find(|member| member.id == bo)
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
                .any(|member| member.id == bo && member.removed)
        );
    }

    #[test]
    fn identity_gate_requires_a_selected_identity_in_the_current_group() {
        let core = core();
        assert_eq!(core.view().screen, Screen::Onboarding);
        assert_eq!(core.view().nav, None);
        // First run: the new-group flow stays reachable without an identity.
        core.process_event(Event::Navigate(Screen::GroupNew));
        assert_eq!(core.view().screen, Screen::GroupNew);
        core.process_event(Event::SetNewGroupName("Trip".to_string()));
        core.process_event(Event::SetCreatorName("Ana".to_string()));
        core.process_event(Event::CreateGroup);
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert!(core.view().group.is_some());
        // Clearing the identity in the current group forces onboarding again.
        let group_id = core.view().groups[0].id;
        core.process_event(Event::ResetIdentity { group_id });
        assert_eq!(core.view().screen, Screen::Onboarding);
    }

    #[test]
    fn model_serializes_for_storage_roundtrip_without_transient_session_data() {
        let core = setup_two_members();
        add_expense(&core, "12");
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::InjectTestDispute);
        let persists = persist_effects(&core, select(&core, ana));
        let model = &persists.last().unwrap().model;
        let json = serde_json::to_string(model).unwrap();
        let back: Model = serde_json::from_str(&json).unwrap();
        assert_eq!(back.version, model.version);
        assert_eq!(current_members(&back).len(), 2);
        assert_eq!(back.expenses.len(), 1);
        assert_eq!(back.record_heads.len(), model.record_heads.len());
        assert_eq!(back.expenses[0].money.split_mode, SplitMode::Equal);
        assert_eq!(back.disputes, model.disputes);
        assert!(back.session.fixture_disputes.is_empty());
        assert!(back.session.reviewing_dispute.is_none());
        assert!(back.session.error.is_none());
        assert!(back.session.recovery_error.is_none());
        assert!(back.session.load_error.is_none());
        assert!(back.session.pending_retry.is_none());
        assert!(back.session.pending_group.is_none());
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
        assert_eq!(back.session.group_generation, 0);
        assert_eq!(back.session.draft_revision, 0);
        assert_eq!(back.session.settle_revision, 0);
        assert_eq!(back.session.new_group_revision, 0);
        assert!(json.contains("record_heads"));
        for transient in [
            "\"history\"",
            "\"fixture_disputes\"",
            "\"reviewing_dispute\"",
            "\"load_error\"",
            "\"pending_retry\"",
            "\"pending_group\"",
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
            "\"group_generation\"",
            "\"draft_revision\"",
            "\"settle_revision\"",
            "\"new_group_revision\"",
        ] {
            assert!(
                !json.contains(transient),
                "persisted transient field {transient}"
            );
        }
    }

    #[test]
    fn old_storage_screen_and_draft_fields_remain_readable() {
        let core = setup_two_members();
        let created = add_expense(&core, "12");
        let mut json = serde_json::to_value(&created.model).unwrap();
        json["session"]["screen"] = serde_json::json!("LedgerDetail");
        let draft = json["session"]["draft"].as_object_mut().unwrap();
        for field in ["currency", "datetime_text", "split_mode", "custom"] {
            draft.remove(field);
        }
        // Sessions persisted before the record-payment sheet carry a settle
        // draft without the obligation currency, open amount or group.
        let settle = json["session"]["settle"].as_object_mut().unwrap();
        for field in ["currency", "open_amount_cents", "group_id"] {
            settle.remove(field);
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
        assert_eq!(restored.expenses[0].money.split_mode, SplitMode::Equal);
        // The new settle-draft fields default; such a legacy draft cannot be
        // confirmed (its group_id matches no current group).
        assert!(restored.session.settle.currency.is_empty());
        assert_eq!(restored.session.settle.open_amount_cents, 0);
        assert_eq!(restored.session.settle.group_id, Uuid::nil());
    }

    #[test]
    fn adding_a_member_after_creation_keeps_the_current_identity() {
        let core = core();
        core.process_event(Event::SetNewGroupName("Trip".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        core.process_event(Event::CreateGroup);
        let ana = entity_id(&core, "Ana");
        let group_id = core.view().groups[0].id;
        core.process_event(Event::AddMember {
            group_id,
            name: "Cleo".into(),
        });
        assert_eq!(core.view().selected_member, Some(ana));
    }

    #[test]
    fn selecting_identity_with_existing_group_leaves_onboarding() {
        let core = core();
        core.process_event(Event::SetNewGroupName("Trip".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        core.process_event(Event::CreateGroup);
        let ana = entity_id(&core, "Ana");
        let group_id = core.view().groups[0].id;
        core.process_event(Event::ResetIdentity { group_id });
        assert_eq!(core.view().screen, Screen::Onboarding);
        core.process_event(Event::SelectIdentity {
            group_id,
            member_id: ana,
        });
        assert_eq!(core.view().screen, Screen::GroupDetail);
    }

    #[test]
    fn new_member_appears_as_payer_option() {
        let core = setup_two_members();
        let group_id = core.view().groups[0].id;
        core.process_event(Event::AddMember {
            group_id,
            name: "Cleo".into(),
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
        let core = setup_two_members();
        core.process_event(Event::LoadFailed("Something went wrong. Try again.".into()));
        assert_eq!(core.view().members.len(), 2);
        assert_eq!(
            core.view().load_error.as_deref(),
            Some("Something went wrong. Try again.")
        );
        let ana = entity_id(&core, "Ana");
        let current = persist_effects(&core, select(&core, ana)).remove(0);
        let mut loaded = Model {
            groups: vec![domain::Group {
                id: Uuid::new_v4(),
                display_name: "New".into(),
                home_currency: None,
                members: vec![domain::Member {
                    id: Uuid::new_v4(),
                    display_name: "New".into(),
                    removed: false,
                }],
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
        assert_eq!(core.view().groups.len(), 1);
    }

    #[test]
    fn sync_runs_one_validated_effect_and_reports_pending() {
        let core = setup_two_members();
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .expect("sync emits one Sync effect");
        assert_eq!(
            effects
                .iter()
                .filter(|effect| matches!(effect, Effect::Sync(_)))
                .count(),
            1,
            "exactly one sync effect per attempt"
        );

        // Local adapter report: nothing integrated, nothing pending.
        let effects = core.process_event(Event::Synced {
            attempt_id,
            integrated: 0,
            pushed: false,
            pending: Vec::new(),
            version: 1,
            model: None,
            conflicts: 0,
            error: None,
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Sync(_)))
        );
        assert_eq!(core.view().pending, 0);

        // A stale attempt ID is ignored.
        core.process_event(Event::Synced {
            attempt_id: attempt_id.wrapping_add(100),
            integrated: 5,
            pushed: true,
            pending: vec![Uuid::new_v4()],
            version: 9,
            model: None,
            conflicts: 0,
            error: None,
        });
        assert_eq!(core.view().pending, 0);
    }

    #[test]
    fn sync_with_open_conflicts_notifies_and_keeps_push_blocked() {
        let core = setup_two_members();
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .expect("sync emits one Sync effect");

        // The pull integrated a conflicting branch: the report gates the
        // push and the user is told to resolve before syncing again.
        let effects = core.process_event(Event::Synced {
            attempt_id,
            integrated: 1,
            pushed: false,
            pending: vec![Uuid::new_v4()],
            version: 2,
            model: None,
            conflicts: 1,
            error: None,
        });
        assert!(effects.iter().any(|effect| match effect {
            Effect::Notify(op) => op.operation.message.contains("Resolve them"),
            _ => false,
        }));
        // The conflicting change stays pending: it was not pushed.
        assert_eq!(core.view().pending, 1);
    }

    #[test]
    fn sync_report_carries_pending_event_ids_integrated_model_and_errors() {
        let core = setup_two_members();
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .unwrap();

        // Pending event IDs are reported verbatim.
        let pending = vec![Uuid::new_v4(), Uuid::new_v4()];
        core.process_event(Event::Synced {
            attempt_id,
            integrated: 0,
            pushed: false,
            pending: pending.clone(),
            version: 1,
            model: None,
            conflicts: 0,
            error: None,
        });
        assert_eq!(core.view().pending, 2);

        // An integrated remote change replaces domain state with the
        // authoritatively reloaded model.
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .unwrap();
        let mut reloaded = persist_effects(&core, select(&core, entity_id(&core, "Ana")))
            .last()
            .unwrap()
            .model
            .clone();
        reloaded.groups.push(domain::Group {
            id: Uuid::new_v4(),
            display_name: "Remote".into(),
            home_currency: None,
            members: vec![],
        });
        core.process_event(Event::Synced {
            attempt_id,
            integrated: 3,
            pushed: true,
            pending: Vec::new(),
            version: 5,
            model: Some(Box::new(reloaded)),
            conflicts: 0,
            error: None,
        });
        assert_eq!(core.view().pending, 0);
        assert_eq!(core.view().groups.len(), 2);

        // A failure report records the persistent sync error (banner) and
        // clears the busy state — without a duplicate toast notification.
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .unwrap();
        let effects = core.process_event(Event::Synced {
            attempt_id,
            integrated: 0,
            pushed: false,
            pending: Vec::new(),
            version: 5,
            model: None,
            conflicts: 0,
            error: Some("offline".to_string()),
        });
        assert_eq!(core.view().sync_error.as_deref(), Some("offline"));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Notify(_))),
            "sync error surfaces as the banner only, never a duplicate toast"
        );
    }

    #[test]
    fn sync_hydrates_integrated_model_even_when_publication_failed() {
        let core = setup_two_members();
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .unwrap();

        // Remote changes integrated locally, but publication failed: the
        // report carries both the hydrated model and the error.
        let mut reloaded = persist_effects(&core, select(&core, entity_id(&core, "Ana")))
            .last()
            .unwrap()
            .model
            .clone();
        reloaded.groups.push(domain::Group {
            id: Uuid::new_v4(),
            display_name: "Remote".into(),
            home_currency: None,
            members: vec![],
        });
        let effects = core.process_event(Event::Synced {
            attempt_id,
            integrated: 2,
            pushed: false,
            pending: vec![Uuid::new_v4()],
            version: 7,
            model: Some(Box::new(reloaded)),
            conflicts: 0,
            error: Some("push rejected".to_string()),
        });

        // The retained integration is hydrated despite the failed push...
        assert_eq!(core.view().groups.len(), 2);
        assert_eq!(core.view().pending, 1);
        // ...and the error is surfaced once, via the persistent sync-error
        // banner, not a duplicate toast notification.
        assert_eq!(core.view().sync_error.as_deref(), Some("push rejected"));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Notify(_))),
            "partial-sync failure must not also notify"
        );
    }

    #[test]
    fn pending_indication_tracks_local_commits_and_sync_reports() {
        let core = setup_two_members();
        // Local commits before any sync report show as pending (F3).
        assert_eq!(core.view().pending, 1);

        // A sync report that pushed everything clears the indication.
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .expect("sync emits one Sync effect");
        core.process_event(Event::Synced {
            attempt_id,
            integrated: 0,
            pushed: true,
            pending: Vec::new(),
            version: 1,
            model: None,
            conflicts: 0,
            error: None,
        });
        assert_eq!(core.view().pending, 0);

        // A local change committed while a sync is in flight must NOT be
        // wiped by that sync's report: the report predates the change.
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .expect("sync emits one Sync effect");
        add_expense(&core, "9.99");
        assert_eq!(core.view().pending, 1);
        core.process_event(Event::Synced {
            attempt_id,
            integrated: 0,
            pushed: true,
            pending: Vec::new(),
            version: 2,
            model: None,
            conflicts: 0,
            error: None,
        });
        assert_eq!(
            core.view().pending,
            1,
            "an in-flight local commit survives the sync report that predates it"
        );

        // The next sync that starts after the commit covers it and clears.
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .expect("sync emits one Sync effect");
        core.process_event(Event::Synced {
            attempt_id,
            integrated: 0,
            pushed: true,
            pending: Vec::new(),
            version: 3,
            model: None,
            conflicts: 0,
            error: None,
        });
        assert_eq!(core.view().pending, 0);

        // An error report never clears the indication: its pending list may
        // be an empty fallback rather than an authoritative report.
        add_expense(&core, "4.50");
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .expect("sync emits one Sync effect");
        core.process_event(Event::Synced {
            attempt_id,
            integrated: 0,
            pushed: false,
            pending: Vec::new(),
            version: 4,
            model: None,
            conflicts: 0,
            error: Some("offline".to_string()),
        });
        assert_eq!(
            core.view().pending,
            1,
            "an error report must not clear the unsynced-local indication"
        );
    }

    #[test]
    fn syncing_is_projected_while_a_sync_attempt_is_in_flight() {
        let core = setup_two_members();
        assert!(!core.view().syncing);

        // The Sync event flips the flag before the shell runs storage.sync().
        let effects = core.process_event(Event::Sync);
        let attempt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Sync(op) => Some(op.operation.attempt_id),
                _ => None,
            })
            .expect("sync emits one Sync effect");
        assert!(core.view().syncing);

        // A second Sync while one is in flight is ignored.
        let effects = core.process_event(Event::Sync);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Sync(_))),
            "a sync already in flight is not restarted"
        );
        assert!(core.view().syncing);

        // The report clears it, success or failure alike.
        core.process_event(Event::Synced {
            attempt_id,
            integrated: 0,
            pushed: true,
            pending: Vec::new(),
            version: 1,
            model: None,
            conflicts: 0,
            error: None,
        });
        assert!(!core.view().syncing);
    }

    #[test]
    fn backend_setup_roundtrip() {
        let core = core();
        let effects = core.process_event(Event::EnterBackendSetup);
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Render(_)))
        );
        assert_eq!(core.view().screen, Screen::BackendSetup);

        // Empty remote URL is rejected locally.
        core.process_event(Event::SetSetupBackendKind("git".to_string()));
        core.process_event(Event::SetSetupRemoteUrl("   ".to_string()));
        core.process_event(Event::SubmitBackendSetup);
        assert!(core.view().setup.error.is_some());

        // Valid submission emits OpenBackend with the tagged config.
        core.process_event(Event::SetSetupRemoteUrl(
            "git@example.com:group/repo.git".to_string(),
        ));
        core.process_event(Event::SetSetupSecret("test-key-bytes".into()));
        core.process_event(Event::SetSetupPassphrase("test-passphrase".into()));
        let effects = core.process_event(Event::SubmitBackendSetup);
        let config = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::OpenBackend(op) => Some(op.operation.config.clone()),
                _ => None,
            })
            .expect("OpenBackend effect");
        assert_eq!(config["backend"], "git");
        assert_eq!(
            config["backend_config"]["remote_url"],
            "git@example.com:group/repo.git"
        );
        // ssh URL + key contents → ssh_key in storage-git's SshKey serde shape:
        // private_key bytes (Vec<u8> = JSON array) + optional passphrase.
        assert_eq!(
            config["backend_config"]["credentials"]["ssh_key"],
            serde_json::json!({
                "private_key": b"test-key-bytes".to_vec(),
                "passphrase": "test-passphrase"
            })
        );

        // https URL + secret → https_token
        core.process_event(Event::SetSetupRemoteUrl(
            "https://example.com/group/repo.git".to_string(),
        ));
        assert!(core.view().setup.secret.expose().is_empty());
        assert!(core.view().setup.passphrase.expose().is_empty());
        core.process_event(Event::SetSetupSecret("test-token".into()));
        core.process_event(Event::SetSetupPassphrase("".into()));
        let effects = core.process_event(Event::SubmitBackendSetup);
        let config = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::OpenBackend(op) => Some(op.operation.config.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            config["backend_config"]["credentials"]["https_token"],
            "test-token"
        );

        // ssh URL without a passphrase omits the passphrase field entirely,
        // matching SshKey's skip_serializing_if.
        core.process_event(Event::SetSetupRemoteUrl(
            "git@example.com:group/repo.git".to_string(),
        ));
        core.process_event(Event::SetSetupSecret("test-key-bytes".into()));
        let effects = core.process_event(Event::SubmitBackendSetup);
        let config = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::OpenBackend(op) => Some(op.operation.config.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            config["backend_config"]["credentials"]["ssh_key"],
            serde_json::json!({ "private_key": b"test-key-bytes".to_vec() })
        );

        // Failure keeps us on the setup screen; success proceeds to onboarding.
        core.process_event(Event::BackendOpened {
            ok: false,
            error: Some("clone failed".to_string()),
        });
        assert_eq!(core.view().screen, Screen::BackendSetup);
        assert_eq!(core.view().setup.error.as_deref(), Some("clone failed"));
        core.process_event(Event::BackendOpened {
            ok: true,
            error: None,
        });
        assert_eq!(core.view().screen, Screen::Onboarding);
    }

    #[test]
    fn pending_switch_rejects_domain_commit_and_ignores_stale_loads() {
        let core = setup_two_members();
        let first = core.view().groups[0].id;
        add_expense(&core, "12");
        core.process_event(Event::SetNewGroupName("Second".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        core.process_event(Event::StageNewPerson { name: "Bo".into() });
        core.process_event(Event::CreateGroup);
        let second = core.view().groups[1].id;

        let effects = core.process_event_raw(Event::SwitchGroup(first));
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::ReadGroup(_)))
        );
        assert_eq!(
            core.view()
                .groups
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            second
        );
        let effects = core.process_event_raw(Event::AddMember {
            group_id: second,
            name: "Cleo".into(),
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().members.len(), 2);
        assert_eq!(
            core.view().error.as_deref(),
            Some("Wait for the group to finish loading before making changes.")
        );

        core.process_event(Event::GroupLoadFailed {
            group_id: first,
            generation: 1,
        });
        assert_eq!(
            core.view()
                .groups
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            second
        );
        let vm = core.view();
        assert_eq!(vm.group_load_error.unwrap().group_id, first);
        assert!(!vm.loading_group);
        assert_eq!(
            vm.error.as_deref(),
            Some("Wait for the group to finish loading before making changes.")
        );

        // A newer switch supersedes the first; its late success is ignored.
        core.process_event_raw(Event::SwitchGroup(first));
        core.process_event_raw(Event::SwitchGroup(second));
        core.process_event(Event::GroupLoaded {
            group_id: first,
            generation: 2,
            data: GroupData {
                expenses: vec![],
                settlements: vec![],
            },
        });
        assert_eq!(
            core.view()
                .groups
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            second
        );
    }

    #[test]
    fn failed_save_serializes_commands_until_matching_retry_ack() {
        let core = setup_two_members();
        let group_id = core.view().groups[0].id;
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let operation_a = raw_persist_effects(&core, select(&core, ana)).remove(0);

        // Even an in-flight save blocks a second mutation before the result.
        let effects = core.process_event_raw(Event::AddMember {
            group_id,
            name: "Cleo".into(),
        });
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        assert_eq!(core.view().members.len(), 2);

        core.process_event(save_failed(&core, &operation_a));
        let effects = core.process_event_raw(Event::RenameMember {
            group_id,
            member_id: bo,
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
            Event::AddMember {
                group_id,
                name: "Cleo".into(),
            },
        );
        assert_eq!(operation_b.len(), 1);
        assert_eq!(core.view().members.len(), 3);
    }

    #[test]
    fn submit_waits_for_ack_before_navigation_and_draft_cleanup() {
        let core = setup_two_members();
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
        let core = setup_two_members();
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
        let core = setup_two_members();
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
        let core = setup_two_members();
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        add_expense(&core, "12");
        open_settle(&core, bo, ana, "EUR", 600);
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
        let core = setup_two_members();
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetDraftAmount("12".into()));
        for id in [ana, bo] {
            core.process_event(Event::SetCustomShare {
                member_id: id,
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
        assert!(group.expenses[0].paid_text.ends_with("12.00 EUR"));
    }

    #[test]
    fn invalid_conflict_snapshot_is_rejected_without_losing_dispute() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetDraftAmount("12".into()));
        for id in [ana, bo] {
            core.process_event(Event::SetCustomShare {
                member_id: id,
                input: "6".into(),
            });
        }
        let created = persist_effects(&core, Event::SubmitExpense).remove(0);
        let mut invalid = created.model.expenses[0].clone();
        invalid.money.amount = bigdecimal::BigDecimal::from(13);
        let expense_id = invalid.id;
        let group_id = invalid.group_id;
        let version_id = Uuid::new_v4();
        let mut model = created.model.clone();
        model.session.screen = Screen::Dispute;
        model.session.reviewing_dispute = Some(expense_id);
        model.session.fixture_disputes = vec![Dispute {
            expense_id,
            group_id,
            picked: Some(version_id),
            choices: vec![DisputeChoice {
                version_id,
                change_id: None,
                author: ana.to_string(),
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
        let core = setup_two_members();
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
        assert!(
            group.expenses[0]
                .paid_text
                .ends_with("1000000000000.00 EUR")
        );
        assert_eq!(group.header.text, "You are owed 500000000000.00 EUR");
    }

    #[test]
    fn ratio_share_view_rounds_exact_share_once_for_display() {
        let core = setup_three_members();
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("0.045".into()));
        assert_eq!(core.view().editor.each_text, "0.02 EUR each");
        persist_effects(&core, Event::SubmitExpense);
        core.process_event(select(&core, bo));

        let group = core.view().group.unwrap();
        let position = group.expenses[0].position.as_ref().unwrap();
        assert_eq!(position.kind, PositionKind::Owe);
        assert_eq!(position.label, "You owe");
        assert_eq!(position.amount, "0.02 EUR");
    }

    #[test]
    fn excluded_viewer_not_involved_and_header_waits_for_all_to_settle() {
        let core = setup_three_members();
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
        core.process_event(select(&core, cleo));

        let vm = core.view();
        let group = vm.group.as_ref().unwrap();
        let position = group.expenses[0].position.as_ref().unwrap();
        assert_eq!(position.kind, PositionKind::NotInvolved);
        assert_eq!(position.label, "Not involved");
        assert_eq!(position.amount, "");
        assert_eq!(group.header.kind, HeaderKind::Neutral);
        assert_eq!(group.header.text, "Your balance is settled");

        open_settle(&core, bo, ana, "EUR", 600);
        persist_effects(&core, Event::RecordSettlement);
        let group = core.view().group.unwrap();
        assert_eq!(group.header.kind, HeaderKind::AllSettled);
        assert_eq!(group.header.text, "All settled");
    }

    #[test]
    fn header_shows_foreign_balance_instead_of_false_settled_message() {
        // Regression (fx merge): the header only looked at the home-currency
        // leg, so a viewer with a zero home leg but a nonzero foreign balance
        // saw "Your balance is settled" (D11).
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(select(&core, bo));
        // EUR 12 paid by Ana, split Ana/Cleo only — Bo has no EUR balance.
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("12".into()));
        core.process_event(Event::SetDraftPayer(Some(ana)));
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        persist_effects(&core, Event::SubmitExpense);
        // USD 20 paid by Cleo, split Cleo/Bo — Bo owes 10 USD.
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("20".into()));
        core.process_event(Event::SetDraftCurrency("USD".into()));
        core.process_event(Event::SetDraftPayer(Some(cleo)));
        core.process_event(Event::ToggleDraftParticipant {
            id: ana,
            checked: false,
        });
        persist_effects(&core, Event::SubmitExpense);

        let group = core.view().group.unwrap();
        // Home derives from the first expense (EUR); Bo's EUR leg is zero but
        // the USD leg must render as its own line, not a settled message.
        assert_eq!(group.header.kind, HeaderKind::Owe);
        assert_eq!(group.header.text, "You owe 10.00 USD");
        let texts: Vec<&str> = group
            .header
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(texts, vec!["You owe 10.00 USD"]);
    }

    #[test]
    fn payer_outside_split_lends_the_full_total() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::ToggleDraftParticipant {
            id: ana,
            checked: false,
        });
        core.process_event(Event::SetDraftAmount("12".into()));
        persist_effects(&core, Event::SubmitExpense);

        let group = core.view().group.unwrap();
        let position = group.expenses[0].position.as_ref().unwrap();
        assert_eq!(position.kind, PositionKind::Lent);
        assert_eq!(position.label, "You lent");
        assert_eq!(position.amount, "12.00 EUR");
    }

    #[test]
    fn activity_version_and_actor_are_independent_of_payer() {
        let core = core();
        let mut history = setup_two_members_history(&core);
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        for operation in persist_effects(&core, select(&core, bo)) {
            history.extend(operation.events.iter().cloned());
        }
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftPayer(Some(ana)));
        core.process_event(Event::SetDraftDescription("Lunch".into()));
        core.process_event(Event::SetDraftAmount("12".into()));
        let created = persist_effects(&core, Event::SubmitExpense).remove(0);
        history.extend(created.events.iter().cloned());
        receive_history(&core, history);

        let vm = core.view();
        assert_eq!(vm.activity[0].actor, "Bo");
        assert_eq!(vm.activity[0].version, created.events[0].id);
        assert_eq!(vm.activity[0].text, "Bo added Lunch, 12.00 EUR");
        assert_eq!(
            vm.group.unwrap().expenses[0].paid_text,
            "Ana paid 12.00 EUR"
        );
    }

    #[test]
    fn activity_non_expense_verbs_and_versions_are_explicit() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let group_id = core.view().groups[0].id;
        let at = Utc::now();
        let created_id = Uuid::new_v4();
        let member_id = Uuid::new_v4();
        let settled_id = Uuid::new_v4();
        let change_id = Uuid::new_v4();
        let entries = vec![
            EventEnvelope {
                id: created_id,
                change_id,
                group_id,
                event_type: "group.created".into(),
                payload: DomainEvent::GroupCreated {
                    group_id,
                    display_name: "Trip".into(),
                },
                at,
                by: ana.to_string(),
                previous: vec![],
                basis: vec![],
                corrects: None,
            },
            EventEnvelope {
                id: member_id,
                change_id,
                group_id,
                event_type: "member.added".into(),
                payload: DomainEvent::MemberAdded {
                    member_id: bo,
                    display_name: "Bo".into(),
                },
                at,
                by: ana.to_string(),
                previous: vec![],
                basis: vec![created_id],
                corrects: None,
            },
            EventEnvelope {
                id: settled_id,
                change_id,
                group_id,
                event_type: "settlement.recorded".into(),
                payload: DomainEvent::SettlementRecorded {
                    settlement: Settlement::same_currency(
                        Uuid::new_v4(),
                        group_id,
                        bo,
                        ana,
                        bigdecimal::BigDecimal::from(6),
                        "EUR".into(),
                        at,
                    ),
                },
                at,
                by: bo.to_string(),
                previous: vec![],
                basis: vec![created_id],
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
    fn disputes_are_isolated_to_their_group() {
        let core = setup_two_members();
        let created = add_expense(&core, "12");
        let group_a = created.model.expenses[0].group_id;
        core.process_event(Event::InjectTestDispute);

        core.process_event(Event::SetNewGroupName("Other".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        core.process_event(Event::StageNewPerson { name: "Bo".into() });
        core.process_event(Event::CreateGroup);
        let vm = core.view();
        assert!(vm.disputes.is_empty());
        assert!(!vm.group.as_ref().unwrap().disputed);
        // The dispute in group A does not block opening a payment in group B.
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        open_settle(&core, bo, ana, "EUR", 600);
        assert_eq!(core.view().error, None);
        assert_eq!(core.view().settle.payer_name, "Bo");

        core.process_event(Event::SwitchGroup(group_a));
        core.process_event(Event::GroupLoaded {
            group_id: group_a,
            generation: 1,
            data: GroupData {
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
        let core = setup_two_members();
        let group_id = core.view().groups[0].id;
        let ana = entity_id(&core, "Ana");
        let operation_a = raw_persist_effects(&core, select(&core, ana)).remove(0);
        core.process_event(save_succeeded(&core, &operation_a));
        let operation_b = raw_persist_effects(
            &core,
            Event::AddMember {
                group_id,
                name: "Cleo".into(),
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
    fn group_load_generation_rejects_aba_responses() {
        let core = setup_two_members();
        let group_a = core.view().groups[0].id;
        for name in ["B", "C"] {
            core.process_event(Event::SetNewGroupName(name.into()));
            core.process_event(Event::SetCreatorName("Ana".into()));
            core.process_event(Event::CreateGroup);
        }
        let group_b = core.view().groups[1].id;
        let group_c = core.view().groups[2].id;

        // Return to A first, so the later C load changes the current ledger.
        core.process_event(Event::SwitchGroup(group_a));
        core.process_event(Event::GroupLoaded {
            group_id: group_a,
            generation: 1,
            data: GroupData {
                expenses: vec![],
                settlements: vec![],
            },
        });
        let effects_b = core.process_event_raw(Event::SwitchGroup(group_b));
        let generation_b = effects_b
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadGroup(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        let effects_c = core.process_event_raw(Event::SwitchGroup(group_c));
        let generation_c = effects_c
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadGroup(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        assert_eq!(generation_b, 2);
        assert_eq!(generation_c, 3);

        core.process_event(Event::GroupLoaded {
            group_id: group_c,
            generation: generation_c,
            data: GroupData {
                expenses: vec![],
                settlements: vec![],
            },
        });
        assert_eq!(
            core.view()
                .groups
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            group_c
        );
        // Late B success and failure are both inert after C commits.
        core.process_event(Event::GroupLoaded {
            group_id: group_b,
            generation: generation_b,
            data: GroupData {
                expenses: vec![],
                settlements: vec![],
            },
        });
        core.process_event(Event::GroupLoadFailed {
            group_id: group_b,
            generation: generation_b,
        });
        assert_eq!(
            core.view()
                .groups
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            group_c
        );
        assert_eq!(core.view().error, None);
    }

    #[test]
    fn old_ack_preserves_a_newer_draft_revision() {
        let core = setup_two_members();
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        add_expense(&core, "12");
        open_settle(&core, bo, ana, "EUR", 600);
        let operation = raw_persist_effects(&core, Event::RecordSettlement).remove(0);
        // The sheet is shell-side: the core screen never leaves the group
        // detail, and the draft values stay until the ack.
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert_eq!(core.view().settle.amount_text, "6.00");

        core.process_event(save_failed(&core, &operation));
        let vm = core.view();
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert_eq!(vm.settle.amount_text, "6.00");
        assert_eq!(vm.settle.payer_name, "Bo");
        assert_eq!(vm.settle.receiver_name, "Ana");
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        add_expense(&core, "12");
        open_settle(&core, bo, ana, "EUR", 600);
        let operation = raw_persist_effects(&core, Event::RecordSettlement).remove(0);
        core.process_event(save_failed(&core, &operation));
        core.process_event(Event::SetSettleAmount("5".into()));

        core.process_event(save_succeeded(&core, &operation));
        let vm = core.view();
        assert_eq!(vm.error, None);
        // The newer input survives the stale ack; the shell-side sheet keeps
        // its state (no core screen navigation either way).
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert_eq!(vm.settle.amount_text, "5");
    }

    #[test]
    fn stale_keep_ack_keeps_replacement_dispute_open() {
        let core = setup_two_members();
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
        let core = setup_two_members();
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetDraftAmount("12".into()));
        for id in [ana, bo] {
            core.process_event(Event::SetCustomShare {
                member_id: id,
                input: "6".into(),
            });
        }
        let mut draft = draft_from_vm(&core.view().editor);
        draft.custom.push(CustomShareDraft {
            member_id: ana,
            input: "6".into(),
        });
        draft.split_among.push(ana);
        let mut model = persist_effects(&core, select(&core, ana)).remove(0).model;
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
            let core = setup_two_members();
            let ana = entity_id(&core, "Ana");
            let bo = entity_id(&core, "Bo");
            core.process_event(Event::OpenExpenseForm(None));
            core.process_event(Event::SetDraftAmount("12".into()));
            if mode == SplitMode::Custom {
                for id in [ana, bo] {
                    core.process_event(Event::SetCustomShare {
                        member_id: id,
                        input: "6".into(),
                    });
                }
            }
            let mut draft = draft_from_vm(&core.view().editor);
            draft.split_among.push(ana);
            draft.custom.push(CustomShareDraft {
                member_id: ana,
                input: "6".into(),
            });
            core.process_event(Event::UpdateDraft(draft));
            core.process_event(Event::SetDraftSplitMode(mode));
            let operation = persist_effects(&core, Event::SubmitExpense).remove(0);
            let expense = &operation.model.expenses[0];
            assert_eq!(expense.money.splits.len(), 2);
            let unique: BTreeSet<Uuid> = expense
                .money
                .splits
                .iter()
                .map(|split| split.member_id)
                .collect();
            assert_eq!(unique.len(), 2);
            let balances = accounting::exact_balances(
                expense.group_id,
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        add_expense(&core, "12");
        open_settle(&core, bo, ana, "EUR", 600);
        core.process_event(Event::SetSettleAmount("0.001".into()));

        // The live input check already flags the sub-cent amount…
        let vm = core.view();
        assert_eq!(vm.settle.amount_text, "0.001");
        assert_eq!(
            vm.settle.error.as_deref(),
            Some("The amount must be a whole number of EUR cents.")
        );

        // …and confirmation re-validates and refuses to persist.
        let effects = core.process_event_raw(Event::RecordSettlement);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Persist(_)))
        );
        let vm = core.view();
        assert_eq!(vm.settle.amount_text, "0.001");
        assert_eq!(
            vm.settle.error.as_deref(),
            Some("The amount must be a whole number of EUR cents.")
        );
    }

    #[test]
    fn sub_cent_fixed_share_is_rejected() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetDraftAmount("12".into()));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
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
        let core = setup_two_members();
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
        let group_id = core.view().groups[0].id;
        let succeeded = persist_effects(
            &core,
            Event::AddMember {
                group_id,
                name: "Cleo".into(),
            },
        );
        assert_eq!(succeeded.len(), 1);
        assert_eq!(core.view().members.len(), 3);

        // A late failure after that success is equally inert.
        core.process_event(save_failed(&core, &succeeded[0]));
        assert_eq!(core.view().error, None);
        assert!(raw_persist_effects(&core, Event::RetrySave).is_empty());
    }

    #[test]
    fn duplicate_failure_does_not_create_concurrent_retries() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let operation = raw_persist_effects(&core, select(&core, ana)).remove(0);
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let group_id = core.view().groups[0].id;
        let effects = core.process_event_raw(Event::SwitchGroup(group_id));
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadGroup(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        let half = domain::Ratio::equal_share(2).unwrap();
        let expense = Expense {
            id: Uuid::new_v4(),
            group_id,
            description: "duplicate".into(),
            paid_by: ana,
            currency: "EUR".into(),
            datetime: Utc::now(),
            money: domain::MoneySplit {
                amount: bigdecimal::BigDecimal::from(12),
                splits: vec![
                    domain::Split {
                        member_id: ana,
                        kind: SplitKind::Ratio(half.clone()),
                    },
                    domain::Split {
                        member_id: ana,
                        kind: SplitKind::Ratio(half.clone()),
                    },
                    domain::Split {
                        member_id: bo,
                        kind: SplitKind::Ratio(half),
                    },
                ],
                split_mode: SplitMode::Equal,
                exchange_rate: None,
                converted_amount: None,
                converted_currency: None,
            },
        };
        let effects = core.process_event(Event::GroupLoaded {
            group_id,
            generation,
            data: GroupData {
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
        assert_eq!(hydrated.money.splits.len(), 2);
        assert_eq!(
            accounting::share_of(hydrated, ana),
            accounting::Exact::from_integer(6.into())
        );
        let balances = accounting::exact_balances(
            group_id,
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
        restarted.expenses[0].money.splits.push(domain::Split {
            member_id: ana,
            kind: SplitKind::Ratio(domain::Ratio::equal_share(2).unwrap()),
        });
        restarted.restrict_to_current_group();
        assert_eq!(restarted.expenses[0].money.splits.len(), 2);
    }

    #[test]
    fn keep_after_stale_delete_ack_restores_missing_expense() {
        let core = setup_two_members();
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
    fn group_load_failure_is_typed_and_retry_uses_a_fresh_generation() {
        let core = setup_two_members();
        let first = core.view().groups[0].id;
        core.process_event(Event::SetNewGroupName("Second".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        core.process_event(Event::CreateGroup);
        let second = core.view().groups[1].id;

        let effects = core.process_event_raw(Event::SwitchGroup(first));
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadGroup(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        assert!(core.view().loading_group);
        assert_eq!(
            core.view()
                .groups
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            second,
            "the last good ledger stays visible during the read"
        );

        core.process_event(Event::GroupLoadFailed {
            group_id: first,
            generation,
        });
        let vm = core.view();
        assert!(!vm.loading_group);
        assert_eq!(vm.group_load_error.unwrap().group_id, first);
        assert_eq!(
            vm.groups
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            second
        );

        let retry = core.process_event_raw(Event::RetryGroupLoad);
        let operation = retry
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadGroup(operation) => Some(operation.operation.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(operation.group_id, first);
        assert!(operation.generation > generation);
        assert!(core.view().loading_group);
        assert!(core.view().group_load_error.is_none());
        let duplicate = core.process_event_raw(Event::RetryGroupLoad);
        assert!(
            !duplicate
                .iter()
                .any(|effect| matches!(effect, Effect::ReadGroup(_)))
        );

        core.process_event(Event::GroupLoaded {
            group_id: first,
            generation: operation.generation,
            data: GroupData {
                expenses: vec![],
                settlements: vec![],
            },
        });
        let vm = core.view();
        assert!(!vm.loading_group);
        assert!(vm.group_load_error.is_none());
        assert_eq!(
            vm.groups
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            first
        );
    }

    #[test]
    fn resume_draft_preserves_the_same_ledger_and_editing_expense() {
        let core = setup_two_members();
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
    fn resume_draft_rejects_a_different_group() {
        let core = setup_two_members();
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftDescription("Keep".into()));
        core.process_event(Event::Navigate(Screen::GroupDetail));
        core.process_event(Event::SetNewGroupName("Other".into()));
        core.process_event(Event::SetCreatorName("Ana".into()));
        core.process_event(Event::CreateGroup);
        assert_eq!(core.view().draft_open, None);
        core.process_event(Event::ResumeDraft);
        assert_eq!(core.view().screen, Screen::GroupDetail);
        assert_eq!(core.view().editor.description, "Keep");
    }

    #[test]
    fn discard_draft_drops_a_new_expense_draft() {
        let core = setup_two_members();
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftDescription("Discard me".into()));
        core.process_event(Event::SetDraftAmount("42".into()));
        core.process_event(Event::Navigate(Screen::GroupDetail));
        assert_eq!(core.view().draft_open, Some(None));

        // Back from the "Add expense" form discards the draft.
        core.process_event(Event::DiscardDraft);
        let vm = core.view();
        assert_eq!(vm.draft_open, None);
        assert_eq!(vm.editor.editing, None);
        assert_eq!(vm.editor.description, "");
        assert_eq!(vm.editor.amount_text, "");

        // The draft is gone: resume is rejected and a fresh form starts empty.
        core.process_event(Event::ResumeDraft);
        assert_eq!(core.view().screen, Screen::GroupDetail);
        core.process_event(Event::OpenExpenseForm(None));
        let vm = core.view();
        assert_eq!(vm.screen, Screen::Editor);
        assert_eq!(vm.editor.description, "");
        assert_eq!(vm.editor.amount_text, "");
        assert_eq!(vm.draft_open, None);
    }

    #[test]
    fn discard_draft_drops_an_edit_draft() {
        let core = setup_two_members();
        let created = add_expense_description(&core, "Original", "12");
        let expense_id = created.model.expenses[0].id;
        core.process_event(Event::OpenExpenseForm(Some(expense_id)));
        core.process_event(Event::SetDraftDescription("Draft edit".into()));
        core.process_event(Event::Navigate(Screen::GroupDetail));
        assert_eq!(core.view().draft_open, Some(Some(expense_id)));

        // Back from the "Edit expense" form discards the edit as well.
        core.process_event(Event::DiscardDraft);
        let vm = core.view();
        assert_eq!(vm.draft_open, None);
        assert_eq!(vm.editor.editing, None);
        assert_eq!(vm.editor.description, "");
        assert_eq!(vm.editor.amount_text, "");

        // The edit is gone: resume is rejected and reopening shows the
        // original stored values, not the discarded draft.
        core.process_event(Event::ResumeDraft);
        assert_eq!(core.view().screen, Screen::GroupDetail);
        core.process_event(Event::OpenExpenseForm(Some(expense_id)));
        let vm = core.view();
        assert_eq!(vm.screen, Screen::Editor);
        assert_eq!(vm.editor.editing, Some(expense_id));
        assert_eq!(vm.editor.description, "Original");
        assert_eq!(vm.editor.amount_text, "12");
    }

    #[test]
    fn revise_disputed_version_opens_a_normal_update_editor() {
        let core = setup_two_members();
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
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("12".into()));
        let vm = core.view();
        assert!(vm.editor.preview_valid);
        assert!(vm.editor.assigned_ok);
        assert!(vm.editor.equal_preview_visible);
        assert!(vm.editor.can_save);

        for id in [ana, bo] {
            core.process_event(Event::ToggleDraftParticipant { id, checked: false });
        }
        let vm = core.view();
        // Equal with a valid amount and zero picked is still a valid preview…
        assert!(vm.editor.preview_valid);
        assert!(!vm.editor.assigned_ok);
        assert!(!vm.editor.equal_preview_visible);
        // …but Save needs a selection.
        assert!(!vm.editor.can_save);

        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "12".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "1/1".into(),
        });
        let vm = core.view();
        // Fixed 12 already covers the total, so the 1/1 ratio has nothing
        // left to share: invalid math, exact allocated still equals the total.
        assert!(!vm.editor.preview_valid);
        assert!(vm.editor.assigned_ok);
        assert!(!vm.editor.can_save, "invalid math disables Save");
        assert_eq!(vm.editor.footer_title, "Nothing left to share");
        assert_eq!(
            vm.editor.footer_detail,
            "Reduce a fixed amount or exclude the others."
        );

        // Over-assignment: Ana's fixed 20 exceeds the 12 total with Bo
        // excluded via the checkbox.
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "20".into(),
        });
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        let vm = core.view();
        assert!(!vm.editor.preview_valid);
        assert!(!vm.editor.assigned_ok);
        assert!(!vm.editor.can_save);
        assert_eq!(vm.editor.footer_title, "8.00 EUR over");
        assert_eq!(
            vm.editor.footer_detail,
            "Reduce the fixed amounts to fit 12.00 EUR."
        );
    }

    #[test]
    fn empty_and_invalid_amount_previews_use_exact_poc_em_dashes() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        core.process_event(Event::OpenExpenseForm(None));
        let vm = core.view();
        // No amount yet: the assigned line keeps its em dashes, the per-person
        // line is empty and the footer asks for an amount.
        assert_eq!(vm.editor.each_text, "");
        assert_eq!(vm.editor.assigned_text, "— of —");
        assert_eq!(vm.editor.remainder_text, "");
        assert_eq!(vm.editor.context_total, "Set amount");
        assert_eq!(vm.editor.footer_title, "Enter an expense amount");
        assert_eq!(
            vm.editor.footer_detail,
            "Return to the expense to set a positive total."
        );
        assert!(!vm.editor.footer_ok);
        assert!(!vm.editor.equal_preview_visible);
        assert!(!vm.editor.preview_valid);
        assert!(!vm.editor.assigned_ok);
        assert!(!vm.editor.can_save);

        for id in [ana, bo] {
            core.process_event(Event::ToggleDraftParticipant { id, checked: false });
        }
        assert_eq!(
            core.view().editor.save_hint,
            "Select at least one participant."
        );
        assert_eq!(
            core.view().editor.footer_title,
            "Select at least one person."
        );
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        let vm = core.view();
        assert_eq!(vm.editor.each_text, "");
        assert_eq!(vm.editor.assigned_text, "— of —");
        // Advanced choices pin the footer title as the remainder line.
        assert_eq!(vm.editor.remainder_text, "Select at least one person.");

        // An invalid amount with a valid selection still asks for an amount.
        core.process_event(Event::SetDraftAmount("not-a-number".into()));
        core.process_event(Event::ToggleDraftParticipant {
            id: ana,
            checked: true,
        });
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "6".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.each_text, "");
        assert_eq!(vm.editor.assigned_text, "— of —");
        assert_eq!(vm.editor.context_total, "Set amount");
        assert_eq!(vm.editor.footer_title, "Enter an expense amount");
        assert_eq!(
            vm.editor.footer_detail,
            "Return to the expense to set a positive total."
        );
        assert!(!vm.editor.preview_valid);

        core.process_event(Event::SetDraftAmount("12".into()));
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: true,
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "6".into(),
        });
        let vm = core.view();
        assert!(vm.editor.preview_valid);
        assert!(vm.editor.assigned_ok);
        assert!(vm.editor.can_save);
        assert_eq!(vm.editor.assigned_text, "12.00 EUR of 12.00 EUR ✓");
        assert_eq!(vm.editor.footer_title, "Fully assigned");
    }

    #[test]
    fn review_stays_open_until_the_last_dispute_closes_and_delete_needs_no_pick() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        add_expense_description(&core, "First", "12");
        let created = add_expense_description(&core, "Second", "13");
        let first = created.model.expenses[0].clone();
        let second = created.model.expenses[1].clone();
        let first_version = Uuid::new_v4();
        let mut model = created.model.clone();
        model.session.fixture_disputes = vec![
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
        assert_eq!(delete.events[0].event_type, "expense.resolved");
        core.process_event(save_succeeded(&core, &delete));
        let vm = core.view();
        assert_eq!(vm.screen, Screen::GroupDetail);
        assert!(vm.disputes.is_empty());
    }

    #[test]
    fn split_mode_switch_restores_selection_and_preserves_custom_text() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("100".into()));
        // Custom first visit from Equal materializes 1/N for the checked
        // members; then the worked rows are 20, 1/4, 3/4.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "20".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "1/4".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: cleo,
            input: "3/4".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "Fully assigned");
        assert!(vm.editor.can_save);

        // Switch to Remainder (first visit): the checked fixed 20 copies
        // verbatim; the ratio rows become Auto — 20/40/40.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).input, "20");
        assert_eq!(split_row(&vm.editor, bo).input, "");
        assert_eq!(split_row(&vm.editor, cleo).input, "");
        assert_eq!(split_row(&vm.editor, ana).computed_text, "20.00 EUR");
        assert_eq!(split_row(&vm.editor, bo).computed_text, "40.00 EUR");
        assert_eq!(split_row(&vm.editor, cleo).computed_text, "40.00 EUR");
        assert_eq!(vm.editor.footer_title, "80.00 EUR left after fixed shares");
        assert_eq!(vm.editor.footer_detail, "2 people · 40.00 EUR each");
        assert_eq!(vm.editor.transition_notice, "");

        // Edit the fixed amount in Remainder: 30/35/35.
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "30".into(),
        });
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).computed_text, "30.00 EUR");
        assert_eq!(split_row(&vm.editor, bo).computed_text, "35.00 EUR");
        assert_eq!(split_row(&vm.editor, cleo).computed_text, "35.00 EUR");

        // Switch back to Custom: the ORIGINAL custom memory (20, 1/4, 3/4)
        // is restored exactly, not the edited remainder values.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).input, "20");
        assert_eq!(split_row(&vm.editor, bo).input, "1/4");
        assert_eq!(split_row(&vm.editor, cleo).input, "3/4");
        assert_eq!(split_row(&vm.editor, bo).computed_text, "20.00 EUR");
        assert_eq!(split_row(&vm.editor, cleo).computed_text, "60.00 EUR");
        // Same included set on both sides → no transition notice.
        assert_eq!(vm.editor.transition_notice, "");

        // Switch to Remainder again: its own edited memory (30, Auto, Auto)
        // returns.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).input, "30");
        assert_eq!(split_row(&vm.editor, bo).input, "");
        assert_eq!(split_row(&vm.editor, bo).computed_text, "35.00 EUR");
        assert_eq!(split_row(&vm.editor, cleo).computed_text, "35.00 EUR");

        // Uncheck Bo in Remainder, then visit Equal and back: exclusion is
        // per-choice memory, so the unchecked Bo does not rejoin Remainder…
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        assert!(!split_row(&core.view().editor, bo).included);
        core.process_event(Event::SetDraftSplitMode(SplitMode::Equal));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        let vm = core.view();
        assert!(
            !split_row(&vm.editor, bo).included,
            "unchecked Bo does not rejoin"
        );
        // …and the restore that changes the included set shows the notice.
        assert_eq!(
            vm.editor.transition_notice,
            "Restored your earlier selection for this split."
        );

        // Equal keeps its own memory: everyone is still included there.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Equal));
        let vm = core.view();
        assert!(participant_checked(&vm.editor, ana));
        assert!(participant_checked(&vm.editor, bo));
        assert!(participant_checked(&vm.editor, cleo));
    }

    // -------------------------------------------------------------------
    // Split editor acceptance tests (reviewed two-tab + leftover-switch
    // behavior).
    // -------------------------------------------------------------------

    #[test]
    fn acceptance_equal_split_footer_and_empty_selection() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("18".into()));
        // Exclude Cleo: Ana and Bo share the 18 equally.
        core.process_event(Event::ToggleDraftParticipant {
            id: cleo,
            checked: false,
        });
        let vm = core.view();
        assert_eq!(vm.editor.each_text, "9.00 EUR each");
        assert_eq!(vm.editor.footer_title, "9.00 EUR each");
        assert_eq!(vm.editor.footer_detail, "2 people included");
        assert!(vm.editor.footer_ok);
        assert!(vm.editor.can_save);
        // Exclude Bo too: Ana alone takes the 18.
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        let vm = core.view();
        assert_eq!(vm.editor.each_text, "18.00 EUR each");
        assert_eq!(vm.editor.footer_detail, "1 person included");
        assert!(vm.editor.can_save);
        // Exclude everyone: the empty selection blocks Save and a direct
        // SubmitExpense persists nothing.
        core.process_event(Event::ToggleDraftParticipant {
            id: ana,
            checked: false,
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "Select at least one person.");
        assert_eq!(vm.editor.footer_detail, "");
        assert!(!vm.editor.footer_ok);
        assert!(!vm.editor.can_save);
        assert_eq!(vm.editor.save_hint, "Select at least one participant.");
        let effects = core.process_event(Event::SubmitExpense);
        assert!(persist_operations(effects).is_empty());
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("Select at least one participant.")
        );
        assert!(core.view().group.unwrap().expenses.is_empty());
    }

    #[test]
    fn acceptance_equal_rounding_and_custom_materialization_skips_excluded() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("100".into()));
        // Three included Equal: 100/3 is approximate, formatted half-even
        // without a "~" prefix.
        let vm = core.view();
        assert_eq!(vm.editor.each_text, "33.33 EUR each");
        assert_eq!(vm.editor.footer_title, "33.33 EUR each");
        assert!(vm.editor.footer_ok);
        assert!(vm.editor.can_save);
        // Exclude Bo before the first Custom visit: only Ana and Cleo share.
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        assert_eq!(core.view().editor.each_text, "50.00 EUR each");
        // The first Custom visit materializes 1/N fractions for the checked
        // members only.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).input, "1/2");
        assert_eq!(split_row(&vm.editor, cleo).input, "1/2");
        assert!(!split_row(&vm.editor, bo).included);
        assert!(vm.editor.can_save);
        // Save: only Ana and Cleo are in the split — no phantom Bo.
        let persisted = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let expense = &persisted[0].model.expenses[0];
        assert_eq!(expense.money.split_mode, SplitMode::Custom);
        assert_eq!(expense.money.splits.len(), 2);
        assert!(
            expense
                .money
                .splits
                .iter()
                .all(|split| split.member_id != bo)
        );
        // Reopen: Bo stays out; no phantom row re-enrolls him on resave.
        core.process_event(Event::OpenExpenseForm(Some(expense.id)));
        let vm = core.view();
        assert_eq!(vm.editor.split_mode, SplitMode::Custom);
        assert!(!split_row(&vm.editor, bo).included);
        assert_eq!(split_row(&vm.editor, ana).input, "1/2");
        assert_eq!(split_row(&vm.editor, cleo).input, "1/2");
        let resaved = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let resaved_expense = &resaved[0].model.expenses.last().unwrap();
        assert_eq!(resaved_expense.money.splits.len(), 2);
        assert!(
            resaved_expense
                .money
                .splits
                .iter()
                .all(|split| split.member_id != bo)
        );
    }

    #[test]
    fn acceptance_remainder_footer_form_summary_and_unchecked() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("100".into()));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "20".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "80.00 EUR left after fixed shares");
        assert_eq!(vm.editor.footer_detail, "2 people · 40.00 EUR each");
        assert_eq!(vm.editor.form_summary_title, "3 people · Fully assigned");
        assert_eq!(
            vm.editor.form_summary_detail,
            "Ana 20.00 · Bo 40.00 · Cleo 40.00 EUR"
        );
        // Uncheck Bo only: Cleo is the sole Auto recipient and takes the
        // whole 80 remainder, shown with the one-recipient "{name} · {each}"
        // detail.
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "80.00 EUR left after fixed shares");
        assert_eq!(vm.editor.footer_detail, "Cleo · 80.00 EUR");
        assert!(vm.editor.can_save);
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: true,
        });
        // Uncheck Bo and Cleo: Ana keeps her fixed 20 and the 80 remainder
        // has no Auto row left to absorb it, so it reads as unassigned (the
        // fixed-only remainder rule) rather than being silently assigned.
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        core.process_event(Event::ToggleDraftParticipant {
            id: cleo,
            checked: false,
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "80.00 EUR unassigned");
        assert_eq!(
            vm.editor.footer_detail,
            "Clear a field to split the rest automatically."
        );
        assert!(!vm.editor.can_save);
        // Clear Ana's fixed field: she is the sole Auto row and takes the
        // whole total, shown with the one-auto "{name} · {each}" detail.
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: String::new(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "100.00 EUR shared equally");
        assert_eq!(vm.editor.footer_detail, "Ana · 100.00 EUR");
        assert!(vm.editor.can_save);
    }

    #[test]
    fn acceptance_over_covering_and_valid_fixed_amounts() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("100".into()));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        // Fixed 150 over the 100 total.
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "150".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "50.00 EUR over");
        assert_eq!(
            vm.editor.footer_detail,
            "Reduce the fixed amounts to fit 100.00 EUR."
        );
        assert!(!vm.editor.can_save);
        // Done keeps the draft; Save stays disabled and a direct
        // SubmitExpense persists nothing.
        core.process_event(Event::SnapshotSplitDraft);
        core.process_event(Event::CloseSplitScreen { restore: false });
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).input, "150");
        assert!(!vm.editor.can_save);
        let effects = core.process_event(Event::SubmitExpense);
        assert!(persist_operations(effects).is_empty());
        // Fixed 100 covers the total while Auto rows remain: nothing left.
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "100".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "Nothing left to share");
        assert_eq!(
            vm.editor.footer_detail,
            "Reduce a fixed amount or exclude the others."
        );
        assert!(!vm.editor.can_save);
        let effects = core.process_event(Event::SubmitExpense);
        assert!(persist_operations(effects).is_empty());
        // Fixed 20 leaves 80 for the two Auto rows: valid again.
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "20".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "80.00 EUR left after fixed shares");
        assert_eq!(vm.editor.footer_detail, "2 people · 40.00 EUR each");
        assert!(vm.editor.can_save);
    }

    #[test]
    fn acceptance_all_fixed_amounts_in_both_switch_positions() {
        for mode in [SplitMode::Remainder, SplitMode::Custom] {
            let core = setup_three_members();
            let ana = entity_id(&core, "Ana");
            let bo = entity_id(&core, "Bo");
            let cleo = entity_id(&core, "Cleo");
            core.process_event(Event::OpenExpenseForm(None));
            core.process_event(Event::SetDraftAmount("100".into()));
            core.process_event(Event::SetDraftSplitMode(mode));
            for (id, input) in [(ana, "20"), (bo, "20"), (cleo, "10")] {
                core.process_event(Event::SetCustomShare {
                    member_id: id,
                    input: input.into(),
                });
            }
            let vm = core.view();
            assert_eq!(vm.editor.footer_title, "50.00 EUR unassigned", "{mode:?}");
            let expected_detail = if mode == SplitMode::Remainder {
                "Clear a field to split the rest automatically."
            } else {
                "Increase a share or include someone else."
            };
            assert_eq!(vm.editor.footer_detail, expected_detail, "{mode:?}");
            assert!(!vm.editor.can_save, "{mode:?}");
            // 20+20+60 covers the 100 exactly.
            core.process_event(Event::SetCustomShare {
                member_id: cleo,
                input: "60".into(),
            });
            let vm = core.view();
            assert_eq!(vm.editor.footer_title, "Fully assigned", "{mode:?}");
            assert!(vm.editor.can_save, "{mode:?}");
            let persisted = persist_effects(&core, Event::SubmitExpense);
            assert_eq!(core.view().editor.error, None, "{mode:?}");
            let expense = &persisted[0].model.expenses[0];
            assert_eq!(expense.money.split_mode, mode, "{mode:?}");
            // Reopen and push the fixed sum over the total.
            core.process_event(Event::OpenExpenseForm(Some(expense.id)));
            core.process_event(Event::SetCustomShare {
                member_id: cleo,
                input: "70".into(),
            });
            let vm = core.view();
            assert_eq!(vm.editor.footer_title, "10.00 EUR over", "{mode:?}");
            assert_eq!(
                vm.editor.footer_detail, "Reduce the fixed amounts to fit 100.00 EUR.",
                "{mode:?}"
            );
            assert!(!vm.editor.can_save, "{mode:?}");
        }
    }

    #[test]
    fn acceptance_fractions_with_fixed_amount() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("100".into()));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "20".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "1/4".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: cleo,
            input: "3/4".into(),
        });
        // 20 fixed + fractions 1/4 + 3/4 of the 80 remainder: fully assigned.
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "Fully assigned");
        assert!(vm.editor.can_save);
        let persisted = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let expense = &persisted[0].model.expenses[0];
        assert_eq!(expense.money.splits.len(), 3);

        // Reopen; 1/2 + 3/4 overshoots the remainder.
        core.process_event(Event::OpenExpenseForm(Some(expense.id)));
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "1/2".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "20.00 EUR over");
        assert_eq!(
            vm.editor.footer_detail,
            "Fractions of 80.00 EUR must add up to 1."
        );
        assert!(!vm.editor.can_save);

        // 1/4 + 1/2 leaves part of the remainder unassigned.
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "1/4".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: cleo,
            input: "1/2".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "20.00 EUR unassigned");
        assert_eq!(
            vm.editor.footer_detail,
            "Fractions of 80.00 EUR must add up to 1."
        );
        assert!(!vm.editor.can_save);

        // A fixed sum above the total takes precedence over the ratios.
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "150".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: cleo,
            input: "3/4".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "50.00 EUR over");
        assert_eq!(
            vm.editor.footer_detail,
            "Reduce the fixed amounts to fit 100.00 EUR."
        );
        assert!(!vm.editor.can_save);
        let effects = core.process_event(Event::SubmitExpense);
        assert!(persist_operations(effects).is_empty());
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("The fixed shares already cover the total. Remove some or leave a remainder.")
        );
    }

    #[test]
    fn acceptance_blank_zero_and_unchecked_rows() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("90".into()));

        // Remainder: a blank (Auto) row participates in the remainder.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "30".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "60.00 EUR left after fixed shares");
        assert_eq!(vm.editor.footer_detail, "2 people · 30.00 EUR each");
        assert!(vm.editor.can_save);

        // A typed zero on a checked row errors instead of excluding.
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "0".into(),
        });
        let vm = core.view();
        assert_eq!(
            split_row(&vm.editor, bo).error_text,
            "Uncheck Bo to exclude them."
        );
        assert_eq!(vm.editor.footer_title, "Check Bo's share");
        assert!(!vm.editor.can_save);

        // Unchecking suspends the input text; rechecking restores it.
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, bo).input, "0");
        assert_eq!(split_row(&vm.editor, bo).computed_text, "Excluded");
        assert!(!split_row(&vm.editor, bo).input_visible);
        core.process_event(Event::ToggleDraftParticipant {
            id: bo,
            checked: true,
        });
        let vm = core.view();
        assert_eq!(
            split_row(&vm.editor, bo).input,
            "0",
            "rechecking restores the suspended text"
        );
        assert!(split_row(&vm.editor, bo).input_visible);
        // Clear the zero so Bo is a plain Auto row again.
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: String::new(),
        });

        // Custom: a checked blank row is an error, not a silent exclusion.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "30".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "30".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: cleo,
            input: "30".into(),
        });
        assert!(core.view().editor.can_save);
        core.process_event(Event::SetCustomShare {
            member_id: cleo,
            input: String::new(),
        });
        let vm = core.view();
        assert_eq!(
            split_row(&vm.editor, cleo).error_text,
            "Enter a share or uncheck Cleo."
        );
        assert_eq!(vm.editor.footer_title, "Check Cleo's share");
        assert!(!vm.editor.can_save);
        // Uncheck Cleo to exclude him explicitly, then rebalance the fixed
        // shares so the split is valid without him.
        core.process_event(Event::ToggleDraftParticipant {
            id: cleo,
            checked: false,
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "60".into(),
        });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "Fully assigned");
        assert!(vm.editor.can_save);

        // Excluded rows stay out through save, edit and resave.
        let persisted = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let expense = &persisted[0].model.expenses[0];
        assert_eq!(expense.money.split_mode, SplitMode::Custom);
        assert_eq!(expense.money.splits.len(), 2);
        assert!(
            expense
                .money
                .splits
                .iter()
                .all(|split| split.member_id != cleo)
        );
        core.process_event(Event::OpenExpenseForm(Some(expense.id)));
        let vm = core.view();
        assert!(
            !split_row(&vm.editor, cleo).included,
            "excluded row stays out on reopen"
        );
        let resaved = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let resaved_expense = &resaved[0].model.expenses.last().unwrap();
        assert!(
            resaved_expense
                .money
                .splits
                .iter()
                .all(|split| split.member_id != cleo)
        );
    }

    #[test]
    fn acceptance_change_total_and_missing_amount_done() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("120".into()));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "30".into(),
        });
        // 30 fixed + two Auto at 120 → 45 each.
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "90.00 EUR left after fixed shares");
        assert_eq!(vm.editor.footer_detail, "2 people · 45.00 EUR each");
        assert!(vm.editor.can_save);
        // Changing the total recomputes the same rows.
        core.process_event(Event::SetDraftAmount("60".into()));
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "30.00 EUR left after fixed shares");
        assert_eq!(vm.editor.footer_detail, "2 people · 15.00 EUR each");
        // A missing amount disables Save, but Done keeps the draft.
        core.process_event(Event::SetDraftAmount(String::new()));
        core.process_event(Event::SnapshotSplitDraft);
        core.process_event(Event::CloseSplitScreen { restore: false });
        let vm = core.view();
        assert_eq!(vm.editor.footer_title, "Enter an expense amount");
        assert_eq!(
            vm.editor.footer_detail,
            "Return to the expense to set a positive total."
        );
        assert_eq!(vm.editor.context_total, "Set amount");
        assert!(!vm.editor.can_save);
        assert_eq!(
            split_row(&vm.editor, ana).input,
            "30",
            "Done keeps the draft"
        );
        let effects = core.process_event(Event::SubmitExpense);
        assert!(persist_operations(effects).is_empty());
    }

    #[test]
    fn acceptance_back_restores_snapshot_done_keeps_draft() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("100".into()));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "20".into(),
        });
        core.process_event(Event::SnapshotSplitDraft);

        // Same-mode text edit, then Back: the displayed text is restored.
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "50".into(),
        });
        assert_eq!(split_row(&core.view().editor, ana).input, "50");
        core.process_event(Event::CloseSplitScreen { restore: true });
        assert_eq!(split_row(&core.view().editor, ana).input, "20");

        // Cross-mode visit, then Back: all choices and visited flags restore.
        core.process_event(Event::SnapshotSplitDraft);
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "1/2".into(),
        });
        core.process_event(Event::CloseSplitScreen { restore: true });
        let vm = core.view();
        assert_eq!(vm.editor.split_mode, SplitMode::Remainder);
        assert_eq!(split_row(&vm.editor, ana).input, "20");
        assert_eq!(split_row(&vm.editor, bo).input, "");
        // The Custom choice was never visited: switching to it re-materializes
        // from the restored remainder rows instead of restoring a visit.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).input, "20");
        assert_eq!(split_row(&vm.editor, bo).input, "1/2");
        assert_eq!(split_row(&vm.editor, cleo).input, "1/2");

        // Done preserves invalid raw text.
        core.process_event(Event::SnapshotSplitDraft);
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "not-a-number".into(),
        });
        core.process_event(Event::CloseSplitScreen { restore: false });
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).input, "not-a-number");
        assert!(!vm.editor.can_save);

        // Save/reopen starts only with the saved choice.
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "20".into(),
        });
        let persisted = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let expense = &persisted[0].model.expenses[0];
        assert_eq!(expense.money.split_mode, SplitMode::Custom);
        core.process_event(Event::OpenExpenseForm(Some(expense.id)));
        let vm = core.view();
        assert_eq!(vm.editor.split_mode, SplitMode::Custom);
        assert_eq!(split_row(&vm.editor, ana).input, "20");
        // The Remainder choice was never visited in the reopened draft: the
        // first visit materializes from the loaded Custom rows (the fixed 20
        // copies verbatim; the fraction rows become Auto).
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).input, "20");
        assert_eq!(split_row(&vm.editor, bo).input, "");
        assert_eq!(split_row(&vm.editor, cleo).input, "");
    }

    #[test]
    fn acceptance_removed_member_warning_repair_and_back() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let group_id = core.view().groups[0].id;
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("100".into()));
        core.process_event(Event::SetDraftPayer(Some(bo)));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "30".into(),
        });
        core.process_event(Event::SnapshotSplitDraft);

        // Remove Bo: he is only referenced by the open draft, so the removal
        // is allowed and the warning appears.
        core.process_event(Event::RemoveMember {
            group_id,
            member_id: bo,
        });
        let vm = core.view();
        assert!(!vm.editor.can_save);
        assert_eq!(vm.editor.draft_impacts.len(), 3);
        assert_eq!(
            vm.editor.footer_title,
            "Bo is no longer in this group. Choose another payer."
        );
        assert_eq!(vm.editor.footer_detail, "");

        // The warning follows choice switches: every visited choice keeps its
        // own stale row until an explicit repair.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        let vm = core.view();
        assert!(!vm.editor.can_save);
        assert!(!vm.editor.draft_impacts.is_empty());
        assert_eq!(
            vm.editor.footer_title,
            "Bo is no longer in this group. Choose another payer."
        );
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        assert!(!core.view().editor.draft_impacts.is_empty());

        // Explicit repair removes Bo from every choice; the stale payer still
        // blocks until replaced.
        core.process_event(Event::RemoveDraftCustomRow { member_id: bo });
        let vm = core.view();
        assert_eq!(vm.editor.draft_impacts.len(), 1);
        assert_eq!(vm.editor.draft_impacts[0].field, DraftImpactField::Payer);
        let effects = core.process_event(Event::SubmitExpense);
        assert!(persist_operations(effects).is_empty());
        assert_eq!(
            core.view().editor.error.as_deref(),
            Some("Bo is no longer in this group. Choose another payer.")
        );

        // Back restores the snapshot — and with it the warning.
        core.process_event(Event::CloseSplitScreen { restore: true });
        let vm = core.view();
        assert_eq!(
            vm.editor.draft_impacts.len(),
            3,
            "Back restores the warning"
        );
        assert!(!vm.editor.can_save);

        // Replace the payer and repair again: save succeeds without Bo.
        core.process_event(Event::SetDraftPayer(Some(ana)));
        core.process_event(Event::RemoveDraftCustomRow { member_id: bo });
        assert!(core.view().editor.draft_impacts.is_empty());
        let persisted = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let expense = &persisted[0].model.expenses[0];
        assert_eq!(expense.paid_by, ana);
        assert!(
            expense
                .money
                .splits
                .iter()
                .all(|split| split.member_id != bo)
        );
    }

    #[test]
    fn acceptance_worked_transition_case_round_trip() {
        let core = setup_three_members();
        let ana = entity_id(&core, "Ana");
        let bo = entity_id(&core, "Bo");
        let cleo = entity_id(&core, "Cleo");
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("100".into()));
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "20".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: bo,
            input: "1/4".into(),
        });
        core.process_event(Event::SetCustomShare {
            member_id: cleo,
            input: "3/4".into(),
        });
        // Remainder first visit materializes 20, Auto, Auto → 20/40/40.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Remainder));
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).computed_text, "20.00 EUR");
        assert_eq!(split_row(&vm.editor, bo).computed_text, "40.00 EUR");
        assert_eq!(split_row(&vm.editor, cleo).computed_text, "40.00 EUR");
        // Edit the fixed amount to 30 → 30/35/35, then save in Remainder.
        core.process_event(Event::SetCustomShare {
            member_id: ana,
            input: "30".into(),
        });
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, bo).computed_text, "35.00 EUR");
        assert_eq!(split_row(&vm.editor, cleo).computed_text, "35.00 EUR");
        let persisted = persist_effects(&core, Event::SubmitExpense);
        assert_eq!(core.view().editor.error, None);
        let expense = &persisted[0].model.expenses[0];
        assert_eq!(expense.money.split_mode, SplitMode::Remainder);
        let kind_of = |id: Uuid| {
            expense
                .money
                .splits
                .iter()
                .find(|split| split.member_id == id)
                .map(|split| match &split.kind {
                    SplitKind::Fixed(amount) => amount.to_string(),
                    SplitKind::Ratio(ratio) => ratio.to_string(),
                })
        };
        assert_eq!(kind_of(ana).as_deref(), Some("30"));
        assert_eq!(kind_of(bo).as_deref(), Some("1/2"));
        assert_eq!(kind_of(cleo).as_deref(), Some("1/2"));

        // Reopen: only the saved Remainder choice starts visited.
        core.process_event(Event::OpenExpenseForm(Some(expense.id)));
        let vm = core.view();
        assert_eq!(vm.editor.split_mode, SplitMode::Remainder);
        assert_eq!(split_row(&vm.editor, ana).input, "30");
        assert_eq!(vm.editor.custom_tab_target, "remainder");
        // The first Custom visit after reopen materializes from the loaded
        // remainder rows: the fixed 30 copies; the Auto rows become 1/2.
        core.process_event(Event::SetDraftSplitMode(SplitMode::Custom));
        let vm = core.view();
        assert_eq!(split_row(&vm.editor, ana).input, "30");
        assert_eq!(split_row(&vm.editor, bo).input, "1/2");
        assert_eq!(split_row(&vm.editor, cleo).input, "1/2");
    }

    #[test]
    fn selection_save_failure_has_typed_copy_and_retries_only_the_session_write() {
        let core = setup_two_members();
        let first = core.view().groups[0].id;
        core.process_event(Event::RenameGroup {
            group_id: first,
            new_display_name: "First".to_string(),
        });
        core.process_event(Event::SetNewGroupName("Second".to_string()));
        core.process_event(Event::SetCreatorName("Ana".to_string()));
        core.process_event(Event::CreateGroup);
        let second = core.view().groups[1].id;
        assert_eq!(core.view().group.unwrap().id, second);

        let effects = core.process_event_raw(Event::SwitchGroup(first));
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadGroup(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .unwrap();
        let operation = raw_persist_effects(
            &core,
            Event::GroupLoaded {
                group_id: first,
                generation,
                data: GroupData {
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
        let core = setup_two_members();
        let group_id = core.view().groups[0].id;
        let published = raw_persist_effects(
            &core,
            Event::RenameGroup {
                group_id,
                new_display_name: "Renamed".to_string(),
            },
        )
        .remove(0);
        core.process_event(save_succeeded(&core, &published));
        let outcome = core.view().management_outcome.unwrap();
        assert_eq!(outcome.change_id, published.change_id);
        assert_eq!(outcome.kind, ManagementOperationKind::RenameGroup);
        assert_eq!(outcome.target_id, group_id);
        assert_eq!(outcome.outcome, ManagementOutcome::Published);

        let authoritative = published.model.clone();
        let stale = raw_persist_effects(
            &core,
            Event::RenameGroup {
                group_id,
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

#[cfg(test)]
mod fx_tests {
    use super::*;
    use crate::domain::{Group, Member, Ratio, Split, SplitKind, SplitMode};
    use crate::tests::{
        draft_from_vm, entity_id, persist_effects, raw_persist_effects, save_succeeded, select,
        setup_two_members,
    };
    use std::str::FromStr;

    fn model_with_foreign_expense() -> (Model, Uuid, Uuid, Uuid) {
        let ana = Uuid::new_v4();
        let bo = Uuid::new_v4();
        let group_id = Uuid::new_v4();
        let group = Group {
            id: group_id,
            display_name: "Trip".to_string(),
            members: vec![
                Member {
                    id: ana,
                    display_name: "Ana".to_string(),
                    removed: false,
                },
                Member {
                    id: bo,
                    display_name: "Bo".to_string(),
                    removed: false,
                },
            ],
            home_currency: None,
        };
        // CHF 100 paid by Ana for both equally, rated to EUR 95.20.
        let expense = Expense {
            id: Uuid::new_v4(),
            group_id,
            description: "Dinner".to_string(),
            paid_by: ana,
            currency: "CHF".to_string(),
            datetime: Utc::now(),
            money: domain::MoneySplit {
                amount: BigDecimal::from_str("100").unwrap(),
                splits: vec![
                    Split {
                        member_id: ana,
                        kind: SplitKind::Ratio(Ratio::equal_share(2).unwrap()),
                    },
                    Split {
                        member_id: bo,
                        kind: SplitKind::Ratio(Ratio::equal_share(2).unwrap()),
                    },
                ],
                split_mode: SplitMode::Equal,
                exchange_rate: Some(Ratio::new(BigInt::from(119), BigInt::from(125)).unwrap()),
                converted_amount: Some(BigDecimal::from_str("95.2").unwrap()),
                converted_currency: Some("EUR".to_string()),
            },
        };
        // An unrated USD expense keeps its own currency.
        let mut usd = expense.clone();
        usd.id = Uuid::new_v4();
        usd.currency = "USD".to_string();
        usd.money.amount = BigDecimal::from_str("40").unwrap();
        usd.money.exchange_rate = None;
        usd.money.converted_amount = None;
        usd.money.converted_currency = None;
        let mut model = Model::default();
        model.groups.push(group);
        model.expenses.push(expense);
        model.expenses.push(usd);
        model.session.current_group = Some(group_id);
        model.session.screen = Screen::GroupDetail;
        model.session.identities.insert(group_id, ana);
        (model, group_id, ana, bo)
    }

    #[test]
    fn fx_bases_needed_lists_foreign_currencies_with_nonzero_balances() {
        let (model, group_id, _, _) = model_with_foreign_expense();
        // The rated CHF expense is tracked in EUR (the home currency), so
        // only the unrated USD expense needs a table.
        assert_eq!(fx_bases_needed(&model, group_id), vec!["USD".to_string()]);
    }

    #[test]
    fn apply_fx_rates_loaded_caches_success_and_marks_failure() {
        let (mut model, _, _, _) = model_with_foreign_expense();
        model.session.fx_rates_pending.insert("USD".to_string());
        apply_fx_rates_loaded(
            &mut model,
            "USD".to_string(),
            "2026-12-28".to_string(),
            vec![("EUR".to_string(), "0.92".to_string())],
            None,
        );
        assert!(model.session.fx_rates_pending.is_empty());
        assert!(model.session.fx_rates_failed.is_empty());
        let table = model.session.fx_rates.get("USD").expect("cached");
        assert_eq!(table.date, "2026-12-28");
        assert_eq!(
            model.session.fx_rate("USD", "EUR"),
            Some(BigDecimal::from_str("0.92").unwrap())
        );
        // Same-currency converts at exactly 1; unknown bases are None.
        assert_eq!(
            model.session.fx_rate("EUR", "EUR"),
            Some(BigDecimal::from(1))
        );
        assert_eq!(model.session.fx_rate("CHF", "EUR"), None);

        // A failure caches nothing and marks the base failed.
        model.session.fx_rates_pending.insert("CHF".to_string());
        apply_fx_rates_loaded(
            &mut model,
            "CHF".to_string(),
            String::new(),
            Vec::new(),
            Some("offline".to_string()),
        );
        assert!(!model.session.fx_rates.contains_key("CHF"));
        assert!(model.session.fx_rates_failed.contains("CHF"));
        assert!(model.session.fx_rates_pending.is_empty());
    }

    #[test]
    fn editor_flow_saves_a_rated_expense_with_frozen_conversion() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        core.process_event(select(&core, ana));
        core.process_event(Event::OpenExpenseForm(None));
        let mut draft = draft_from_vm(&core.view().editor);
        draft.amount_text = "100".to_string();
        draft.currency = "CHF".to_string();
        draft.convert_currency = "EUR".to_string();
        draft.rate_text = "0.952".to_string();
        core.process_event(Event::UpdateDraft(draft));
        // The live preview shows the frozen converted amount.
        assert_eq!(
            core.view().editor.converted_preview.as_str(),
            "→ tracked as 95.20 EUR"
        );
        let operation = persist_effects(&core, Event::SubmitExpense)
            .into_iter()
            .next()
            .expect("rated expense persists");
        let expense = operation.model.expenses.last().expect("expense");
        // Original data preserved; debt tracked in the converted currency.
        assert_eq!(expense.currency, "CHF");
        assert_eq!(expense.money.amount.to_string(), "100");
        assert_eq!(expense.money.converted_currency.as_deref(), Some("EUR"));
        assert_eq!(
            expense
                .money
                .converted_amount
                .as_ref()
                .map(|a| a.to_string()),
            Some("95.2".to_string())
        );
        assert_eq!(
            expense.money.exchange_rate,
            Some(Ratio::new(BigInt::from(119), BigInt::from(125)).unwrap())
        );
        // Balances land in the converted currency bucket only.
        let balances = accounting::exact_balances(
            expense.group_id,
            &operation.model.expenses,
            &operation.model.settlements,
        );
        assert!(!balances.is_empty());
        assert!(balances.keys().all(|(_, currency)| currency == "EUR"));
    }

    #[test]
    fn fixed_rate_targets_home_and_clears_on_currency_or_home_change() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let group_id = core.view().groups[0].id;
        core.process_event(select(&core, ana));
        core.process_event(Event::OpenExpenseForm(None));
        core.process_event(Event::SetDraftAmount("100".to_string()));
        core.process_event(Event::SetDraftCurrency("CHF".to_string()));
        // Entering a rate targets the home currency (EUR); no chooser.
        core.process_event(Event::SetDraftRate("0.952".to_string()));
        {
            let model = &raw_persist_effects(&core, Event::DismissError)
                .first()
                .map(|op| op.model.clone());
            let _ = model;
        }
        assert_eq!(core.view().editor.rate_text, "0.952");
        assert_eq!(core.view().editor.home_currency, "EUR");
        assert_eq!(
            core.view().editor.converted_preview,
            "→ tracked as 95.20 EUR"
        );

        // Changing the expense currency clears the rate (pair-specific).
        core.process_event(Event::SetDraftCurrency("USD".to_string()));
        assert_eq!(core.view().editor.rate_text, "");
        assert_eq!(core.view().editor.converted_preview, "");

        // Re-enter a rate, then change the HOME currency: the acknowledged
        // setting change clears the draft's conversion input.
        core.process_event(Event::SetDraftRate("0.9".to_string()));
        assert_eq!(core.view().editor.rate_text, "0.9");
        let published = raw_persist_effects(
            &core,
            Event::SetHomeCurrency {
                group_id,
                home_currency: "CHF".to_string(),
            },
        )
        .remove(0);
        core.process_event(save_succeeded(&core, &published));
        assert_eq!(core.view().group_settings.home_currency, "CHF");
        assert_eq!(core.view().editor.rate_text, "");
        assert_eq!(core.view().editor.converted_preview, "");
    }

    #[test]
    fn render_with_fx_requests_only_missing_bases() {
        let (mut model, _, _, _) = model_with_foreign_expense();
        // First render on the group detail: one lazy fetch for USD.
        let mut command = render_with_fx(&mut model);
        let fetches: Vec<String> = command
            .effects()
            .filter_map(|effect| match effect {
                Effect::FetchFxRates(request) => Some(request.operation.base),
                _ => None,
            })
            .collect();
        assert_eq!(fetches, vec!["USD".to_string()]);
        assert!(model.session.fx_rates_pending.contains("USD"));

        // A second render does not double-request the in-flight base.
        let fetches = render_with_fx(&mut model)
            .effects()
            .filter(|effect| matches!(effect, Effect::FetchFxRates(_)))
            .count();
        assert_eq!(fetches, 0);

        // Once cached, nothing is requested either.
        apply_fx_rates_loaded(
            &mut model,
            "USD".to_string(),
            "2026-12-28".to_string(),
            vec![("EUR".to_string(), "0.92".to_string())],
            None,
        );
        let fetches = render_with_fx(&mut model)
            .effects()
            .filter(|effect| matches!(effect, Effect::FetchFxRates(_)))
            .count();
        assert_eq!(fetches, 0);
    }

    #[test]
    fn group_vm_notes_loading_then_shows_estimates_once_rates_arrive() {
        let (mut model, _, _, _) = model_with_foreign_expense();
        // Rates not yet loaded: the balances tab explains why no estimated totals show.
        let group = view::build(&model).group.expect("group vm");
        assert_eq!(
            group.fx_rates_note.as_deref(),
            Some("Loading exchange rates…")
        );
        assert!(!group.fx_rates_note_error);
        assert!(group.fx_rates_date.is_none());
        assert!(
            group
                .balances
                .iter()
                .all(|row| row.estimated_total.is_none())
        );

        // Rates arrive: estimates appear and the note clears.
        apply_fx_rates_loaded(
            &mut model,
            "USD".to_string(),
            "2026-12-28".to_string(),
            vec![("EUR".to_string(), "0.92".to_string())],
            None,
        );
        let group = view::build(&model).group.expect("group vm");
        assert_eq!(group.fx_rates_note, None);
        assert!(!group.fx_rates_note_error);
        assert_eq!(group.fx_rates_date.as_deref(), Some("2026-12-28"));
        assert!(
            group
                .balances
                .iter()
                .any(|row| row.estimated_total.is_some())
        );
    }

    #[test]
    fn group_vm_notes_failure_when_rate_fetch_failed() {
        let (mut model, _, _, _) = model_with_foreign_expense();
        model.session.fx_rates_failed.insert("USD".to_string());
        let group = view::build(&model).group.expect("group vm");
        assert_eq!(
            group.fx_rates_note.as_deref(),
            Some("Estimated totals unavailable — exchange rates could not be loaded.")
        );
        assert!(group.fx_rates_note_error);
        assert!(
            group
                .balances
                .iter()
                .all(|row| row.estimated_total.is_none())
        );
    }

    #[test]
    fn model_loaded_resets_transient_management_screens_to_group_detail() {
        let core = setup_two_members();
        let ana = entity_id(&core, "Ana");
        let current = persist_effects(&core, select(&core, ana)).remove(0);
        for screen in [Screen::GroupSettings, Screen::GroupNew] {
            let mut loaded = current.model.clone();
            loaded.session.screen = screen;
            assert!(loaded.session.current_group.is_some());
            core.process_event(Event::ModelLoaded(Box::new(loaded)));
            assert_eq!(core.view().screen, Screen::GroupDetail);
        }
    }

    #[test]
    fn load_history_boot_signal_resets_screen_and_requests_fx() {
        use crux_core::Core;
        // Boot path: the shell constructs the core directly on the loaded
        // model and dispatches LoadHistory — ModelLoaded never runs.
        let (mut model, _, _, _) = model_with_foreign_expense();
        model.session.screen = Screen::GroupSettings;
        let core = Core::new_with(BorrowChecker, model);
        let effects = core.process_event(Event::LoadHistory);
        // Startup lands on the group's expenses view…
        assert_eq!(core.view().screen, Screen::GroupDetail);
        // …and lazily requests the missing daily table (USD here).
        let bases: Vec<String> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::FetchFxRates(request) => Some(request.operation.base.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(bases, vec!["USD".to_string()]);
    }
}
