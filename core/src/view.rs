//! Spec-shaped screen data. The core formats every display string; raw editor
//! inputs remain raw text in `ExpenseDraft` and are never reconstructed from
//! these formatted values.
//!
//! Projections are Group-scoped: members come from the group's local member
//! records, the selected identity is per group, and historical names in the
//! activity feed resolve through the causal index (never from later names).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use bigdecimal::BigDecimal;
use num_bigint::{BigInt, Sign};
use num_traits::ToPrimitive;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::{
    Dispute, EventEnvelope, Expense, ExpenseDraft, Group, Member, NavTab, Ratio, Screen, SplitKind,
    SplitMode,
};
use crate::replay::CausalIndex;
use crate::{
    CHECKING_SAVE_OUTCOME, ManagementOperationKind, Model, RemoveBlockReason, RemoveRejection,
    SAVE_ERROR, SAVE_INTEGRITY_ERROR, SAVED_DATA_CHANGED, SaveStaging, SaveState, accounting,
    identity_save_unresolved, remove_block_reason, save_unresolved, validation,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemberVm {
    pub id: Uuid,
    pub display_name: String,
    pub removed: bool,
    pub is_selected: bool,
    pub color_index: u8,
    #[serde(default)]
    pub action_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupSummaryVm {
    pub id: Uuid,
    pub display_name: String,
    pub is_current: bool,
    #[serde(default)]
    pub member_summary: String,
    #[serde(default)]
    pub accessible_label: String,
    #[serde(default)]
    pub detail_label: String,
    #[serde(default)]
    pub creation_detail: Option<String>,
    #[serde(default)]
    pub secondary_detail: String,
}

/// A failed on-demand group read. The last good group remains in `group`;
/// this typed error lets the frontend offer RetryGroupLoad without confusing
/// it with a startup load or a persistence failure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupLoadErrorVm {
    pub group_id: Uuid,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StagedPersonVm {
    pub temp_id: Uuid,
    pub display_name: String,
    pub checked: bool,
    pub color_index: u8,
    pub edit_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DuplicateGroupVm {
    pub name: String,
    pub matches: Vec<GroupSummaryVm>,
    pub message: String,
    pub open_existing_group: Option<Uuid>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupNewVm {
    pub name: String,
    pub creator_name: String,
    pub staged_people: Vec<StagedPersonVm>,
    pub can_create: bool,
    pub name_error: Option<String>,
    pub creator_error: Option<String>,
    pub person_error: Option<String>,
    pub duplicate_group: Option<DuplicateGroupVm>,
    pub has_meaningful_draft: bool,
    pub action_label: String,
    pub members_hint: String,
    pub selection_hint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupSettingsMemberVm {
    pub id: Uuid,
    pub display_name: String,
    pub label: String,
    pub color_index: u8,
    pub is_self: bool,
    pub can_remove: bool,
    pub removal_reason: Option<RemoveBlockReason>,
    pub removal_reason_text: Option<String>,
    pub removal_scope: String,
    pub manage_label: String,
    pub remove_label: String,
    #[serde(default)]
    pub draft_warning: String,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupSettingsVm {
    pub group: Option<GroupSummaryVm>,
    /// The group's home currency setting (fx-multi-currency design D6).
    pub home_currency: String,
    pub rename_value: String,
    pub rename_error: Option<String>,
    pub can_rename: bool,
    pub can_save_rename: bool,
    pub duplicate_group: Option<DuplicateGroupVm>,
    pub members: Vec<GroupSettingsMemberVm>,
    pub past_members: Vec<MemberVm>,
    pub new_person_name: String,
    pub new_person_error: Option<String>,
    pub new_person_consequence: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManagementOperationVm {
    pub change_id: Uuid,
    pub kind: ManagementOperationKind,
    pub target_id: Uuid,
    pub member_id: Option<Uuid>,
    pub created_member_ids: Vec<Uuid>,
    pub draft_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ManagementOutcome {
    Published,
    Cancelled,
    Retired,
}

/// Correlated completion of a management continuation. Shell cleanup is driven
/// by this typed outcome, never by comparing visible names or membership.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManagementOutcomeVm {
    pub change_id: Uuid,
    pub kind: ManagementOperationKind,
    pub target_id: Uuid,
    pub member_id: Option<Uuid>,
    pub created_member_ids: Vec<Uuid>,
    pub draft_revision: u64,
    pub outcome: ManagementOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeaderKind {
    Owed,
    Owe,
    AllSettled,
    /// The viewer has no payable balance, but other group members do.
    /// ui-copy has no dedicated string for this case; the core uses
    /// "Your balance is settled" rather than falsely saying "All settled".
    Neutral,
    Hidden,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeaderLineVm {
    pub text: String,
    pub direction: BalanceDirection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeaderVm {
    pub kind: HeaderKind,
    /// The settled-state message ("All settled", "Your balance is settled",
    /// the conflict-hidden text) or, when `lines` is non-empty, the primary
    /// (first) line's text.
    pub text: String,
    /// One entry per non-zero currency balance of the viewer, in Balances-tab
    /// order (home currency first, then alphabetical) — fx-multi-currency
    /// design D11. Empty for the settled and conflict-hidden states.
    #[serde(default)]
    pub lines: Vec<HeaderLineVm>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum YourShareKind {
    Lent,
    Owe,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct YourShareVm {
    pub kind: YourShareKind,
    /// Text never contains "~"; frontends use this flag to add the marker.
    pub approximate: bool,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExpenseRowVm {
    pub id: Uuid,
    pub date_text: String,
    pub description: String,
    pub meta: String,
    pub total_text: String,
    pub your_share: Option<YourShareVm>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BalanceDirection {
    Positive,
    Negative,
    Neutral,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalanceAmountVm {
    pub amount_text: String,
    pub direction: BalanceDirection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalanceRowVm {
    pub member_id: Uuid,
    pub name: String,
    pub color_index: u8,
    /// One entry per person listing all of their non-zero balances, one
    /// line per currency (home currency first, then stable order). A person
    /// with no non-zero balance gets a single neutral home-currency line
    /// (fx-multi-currency design D4, per-person layout).
    pub amounts: Vec<BalanceAmountVm>,
    /// Estimated total in the home currency when this person holds balances
    /// outside it and the daily rates are cached ("~ 66.00 EUR"). None when
    /// any needed rate is unavailable — the exact lines stay visible.
    pub estimated_total: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityVm {
    /// Opaque event/version ID used as the stable row key.
    pub version: Uuid,
    pub actor: String,
    pub verb: String,
    pub summary: String,
    /// Fully formatted row text, so the frontend does not assemble copy.
    pub text: String,
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupVm {
    pub id: Uuid,
    pub display_name: String,
    pub currency: String,
    pub participants: Vec<MemberVm>,
    pub header: HeaderVm,
    pub disputed: bool,
    pub expenses: Vec<ExpenseRowVm>,
    pub balances: Vec<BalanceRowVm>,
    pub activity: Vec<ActivityVm>,
    /// The provider's rate date behind any per-person estimated totals,
    /// when at least one is shown (fx-multi-currency design D5).
    pub fx_rates_date: Option<String>,
    /// Why no estimated totals show despite foreign balances: rates still
    /// loading, or the fetch failed. None when estimates show or no foreign
    /// balances exist (fx UI feedback 2026-12-28: failures must be visible).
    pub fx_rates_note: Option<String>,
    /// Whether `fx_rates_note` reports a failure (vs. still loading).
    pub fx_rates_note_error: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParticipantVm {
    pub id: Uuid,
    pub display_name: String,
    pub color_index: u8,
    pub checked: bool,
    #[serde(default = "default_true")]
    pub valid: bool,
    #[serde(default)]
    pub impact: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomShareVm {
    pub member_id: Uuid,
    pub name: String,
    pub color_index: u8,
    pub input: String,
    #[serde(default = "default_true")]
    pub valid: bool,
    #[serde(default)]
    pub impact: Option<String>,
    #[serde(default)]
    pub remove_label: String,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DraftImpactField {
    Payer,
    EqualSelection,
    CustomShare,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DraftImpactVm {
    pub field: DraftImpactField,
    pub member_id: Uuid,
    pub name: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BarSegmentVm {
    pub color_index: u8,
    /// Visual proportion only. All validation and preview text uses exact
    /// decimal/rational values, never this float.
    pub fraction: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorVm {
    pub editing: Option<Uuid>,
    pub amount_text: String,
    pub description: String,
    pub currency: String,
    pub currencies: Vec<String>,
    pub datetime_text: String,
    pub payer_options: Vec<ParticipantVm>,
    pub paid_by: Option<Uuid>,
    pub split_mode: SplitMode,
    pub split_mode_label: String,
    pub equal_participants: Vec<ParticipantVm>,
    /// Member pills for the expense form, mode-aware: in Equal mode the picked
    /// members (same as `equal_participants`); in Custom mode the members with
    /// a non-blank share input; in Remainder mode the participating members
    /// (blank rows share the remainder, an explicit 0 excludes). `valid` and
    /// `impact` carry stale-member state independently of `checked`.
    pub split_pills: Vec<ParticipantVm>,
    pub custom_shares: Vec<CustomShareVm>,
    #[serde(default)]
    pub custom_hint: String,
    pub each_text: String,
    pub assigned_text: String,
    pub remainder_text: String,
    pub bar: Vec<BarSegmentVm>,
    /// Whether the draft's amount/share inputs form a valid preview. This is
    /// independent of `can_save`, which only describes participant selection.
    pub preview_valid: bool,
    /// Whether the exact assigned amount equals the exact total. Display
    /// rounding never participates in this comparison.
    pub assigned_ok: bool,
    /// Whether the equal editor renders its per-person preview line: a
    /// positive amount and at least one checked participant. Always false
    /// outside equal mode. Independent of `can_save`.
    pub equal_preview_visible: bool,
    pub can_save: bool,
    pub save_hint: String,
    /// Optional fixed conversion rate to the home currency (fx design): the
    /// rate text, the home currency it targets, and a live preview of the
    /// frozen converted amount when the inputs parse.
    pub rate_text: String,
    pub home_currency: String,
    pub converted_preview: String,
    #[serde(default)]
    pub draft_impacts: Vec<DraftImpactVm>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChoiceVm {
    pub version_id: Uuid,
    pub author_name: String,
    pub color_index: u8,
    pub time_text: String,
    pub summary: String,
    /// `None` is a deletion version; its display copy is in `summary`.
    pub amount_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisputeVm {
    pub expense_id: Uuid,
    pub choices: Vec<ChoiceVm>,
    pub picked: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettleVm {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
    pub amount_text: String,
    pub options: Vec<MemberVm>,
    pub currency: String,
    pub error: Option<String>,
    pub blocked: bool,
}

/// One transfer in a proposed settlement plan, with display names resolved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedTransferVm {
    pub from_name: String,
    pub to_name: String,
    /// Formatted amount, e.g. "6.00".
    pub amount_text: String,
    pub currency: String,
}

/// A proposed settlement plan for one currency.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettlementPlanVm {
    pub currency: String,
    pub transfers: Vec<PlannedTransferVm>,
    /// True when the exact search proved this is the fewest possible
    /// transfers. False when the heuristic fallback produced the plan.
    pub proven: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryAction {
    RetrySave,
    CheckSaveOutcome,
    ReloadModel,
}

/// The first-run / change-backend form.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendSetupVm {
    pub backend: String,
    pub remote_url: String,
    /// Secret-typed: `Debug` never leaks it; shells call `.expose()` only to
    /// fill the text field.
    pub secret: crate::SecretString,
    pub passphrase: crate::SecretString,
    pub error: Option<String>,
    pub busy: bool,
}

/// One row of the Splitwise import mapping list: an export person column and
/// the member currently assigned to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportMapRowVm {
    /// 1-based column number in the export.
    pub column: usize,
    pub csv_name: String,
    /// False when the person has a zero net in every expense row — such
    /// columns are skipped by the import and need no mapping.
    pub involved: bool,
    pub member_id: Option<Uuid>,
    pub member_name: String,
    pub assigned: bool,
}

/// The staged Splitwise import shown in the mapping sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportPreviewVm {
    pub group_id: Uuid,
    pub expense_count: usize,
    pub currency: String,
    /// The column currently being mapped in the picker, if any.
    pub editing_row: Option<usize>,
    pub rows: Vec<ImportMapRowVm>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewModel {
    pub screen: Screen,
    pub nav: Option<NavTab>,
    /// Local-only adapters have no remote queue in this milestone.
    pub pending: u32,
    /// True while open expense conflicts block pushing (resolve-before-push).
    #[serde(default)]
    pub sync_blocked: bool,
    /// True while a sync attempt is computing (between `Event::Sync` and its
    /// `Event::Synced` report); the sync button's arrow spins.
    #[serde(default)]
    pub syncing: bool,
    pub error: Option<String>,
    /// Inline Splitwise CSV import error shown in the import sheet.
    #[serde(default)]
    pub import_error: Option<String>,
    /// A Splitwise export staged for the name-mapping step, projected for
    /// the import sheet (None when no import is being prepared).
    #[serde(default)]
    pub import_preview: Option<ImportPreviewVm>,
    pub load_error: Option<String>,
    #[serde(default)]
    pub sync_error: Option<String>,
    pub group_load_error: Option<GroupLoadErrorVm>,
    pub loading_group: bool,
    /// Typed recovery projection, independent of the generic error banner.
    pub save_state: SaveState,
    pub save_attempt_id: Option<u64>,
    pub recovery_message: Option<String>,
    pub recovery_action: Option<RecoveryAction>,
    pub can_cancel_save: bool,
    /// The selected local identity in the current group.
    pub selected_member: Option<Uuid>,
    pub selected_member_name: String,
    /// Whether an identity selection save is in flight (inputs locked).
    #[serde(default)]
    pub identity_save_pending: bool,
    pub groups: Vec<GroupSummaryVm>,
    /// All member records of the current group (active and removed).
    #[serde(default)]
    pub members: Vec<MemberVm>,
    #[serde(default)]
    pub group_new: GroupNewVm,
    #[serde(default)]
    pub group_settings: GroupSettingsVm,
    #[serde(default)]
    pub management_operation: Option<ManagementOperationVm>,
    #[serde(default)]
    pub management_outcome: Option<ManagementOutcomeVm>,
    #[serde(default)]
    pub selection_save_error: Option<String>,
    #[serde(default)]
    pub remove_rejection: Option<RemoveRejection>,
    #[serde(default)]
    pub group_chooser_label: String,
    #[serde(default)]
    pub group_settings_label: String,
    #[serde(default)]
    pub groups_sheet_title: String,
    #[serde(default)]
    pub loading_group_label: String,
    #[serde(default)]
    pub retry_group_load_label: String,
    pub group: Option<GroupVm>,
    pub editor: EditorVm,
    /// A draft left by navigating away from the editor. The outer option is
    /// the affordance; the inner option is the editing expense (None = new).
    pub draft_open: Option<Option<Uuid>>,
    /// All open disputes in the current group.
    pub disputes: Vec<DisputeVm>,
    /// Backend-setup form (Screen::BackendSetup).
    #[serde(default)]
    pub setup: BackendSetupVm,
    /// The dispute selected for the conflict-review screen.
    pub dispute_review: Option<DisputeVm>,
    #[serde(default)]
    pub dispute_return_screen: Option<Screen>,
    pub settle: SettleVm,
    /// Whether a settlement plan was requested for the current group.
    /// Distinguishes "not requested" from "requested but all balances zero".
    #[serde(default)]
    pub settlement_plan_requested: bool,
    /// Proposed settlement plans from `Event::ProposeSettlementPlan`, one per
    /// currency with nonzero balances.
    #[serde(default)]
    pub settlement_plans: Vec<SettlementPlanVm>,
    /// Per-currency errors from the last plan proposal. Currencies that
    /// failed are excluded from `settlement_plans`.
    #[serde(default)]
    pub settlement_plan_errors: Vec<SettlementPlanErrorVm>,
    /// Group-wide history for the Activity nav tab. `group.activity` is the
    /// same stable, newest-first data scoped to the open group.
    pub activity: Vec<ActivityVm>,
}

/// A per-currency error from settlement plan proposal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettlementPlanErrorVm {
    pub currency: String,
    pub message: String,
}

/// FNV-1a over the name's UTF-8 bytes, modulo the eight-color avatar palette.
pub fn avatar_color_index(name: &str) -> u8 {
    let mut hash = 2_166_136_261u32;
    for byte in name.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    (hash % 8) as u8
}

fn name_of(model: &Model, id: Uuid) -> String {
    model.member_name(id)
}

fn member_vm(model: &Model, group_id: Uuid, member: &Member) -> MemberVm {
    MemberVm {
        id: member.id,
        display_name: member.display_name.clone(),
        removed: member.removed,
        is_selected: model.session.identities.get(&group_id) == Some(&member.id),
        color_index: avatar_color_index(&member.display_name),
        action_label: String::new(),
    }
}

fn active_members(model: &Model, group_id: Uuid) -> Vec<Uuid> {
    model
        .group(group_id)
        .map(|group| group.active_member_ids())
        .unwrap_or_default()
}

fn member_names(model: &Model, group: &Group) -> Vec<String> {
    let mut seen = BTreeSet::new();
    group
        .active_member_ids()
        .into_iter()
        .filter(|id| seen.insert(*id))
        .map(|id| name_of(model, id))
        .collect()
}

fn creation_envelope(model: &Model, group_id: Uuid) -> Option<&EventEnvelope> {
    model.session.history.iter().find(|envelope| {
        matches!(
            &envelope.payload,
            crate::domain::DomainEvent::GroupCreated { group_id: id, .. } if *id == group_id
        )
    })
}

fn group_summary(model: &Model, group: &Group) -> GroupSummaryVm {
    let is_current = model.session.current_group == Some(group.id);
    let member_summary = member_names(model, group).join(", ");
    let creation = creation_envelope(model, group.id);
    let creation_detail =
        creation.map(|envelope| format!("{} UTC", envelope.at.format("%b %-d, %Y at %H:%M:%S%.f")));
    let name_collision = model
        .groups
        .iter()
        .filter(|candidate| candidate.display_name == group.display_name)
        .count()
        > 1;
    let timestamp_collision = creation.is_some_and(|envelope| {
        model
            .groups
            .iter()
            .filter(|candidate| {
                candidate.id != group.id && candidate.display_name == group.display_name
            })
            .any(|candidate| {
                creation_envelope(model, candidate.id).is_some_and(|other| other.at == envelope.at)
            })
    });
    let creation_ordinal = if timestamp_collision {
        creation.and_then(|target| {
            model
                .session
                .history
                .iter()
                .filter(|envelope| match &envelope.payload {
                    crate::domain::DomainEvent::GroupCreated {
                        group_id: created, ..
                    } => model.groups.iter().any(|candidate| {
                        candidate.id == *created && candidate.display_name == group.display_name
                    }),
                    _ => false,
                })
                .position(|envelope| envelope.id == target.id)
                .map(|index| index + 1)
        })
    } else {
        None
    };
    let mut secondary = Vec::new();
    if !member_summary.is_empty() {
        secondary.push(member_summary.clone());
    }
    if name_collision {
        if let Some(detail) = creation_detail.clone() {
            secondary.push(detail);
        }
        if let Some(ordinal) = creation_ordinal {
            secondary.push(format!("Creation {ordinal}"));
        }
    }
    GroupSummaryVm {
        id: group.id,
        display_name: group.display_name.clone(),
        is_current,
        accessible_label: if is_current {
            format!("Current group: {}", group.display_name)
        } else {
            format!("Choose group: {}", group.display_name)
        },
        detail_label: if member_summary.is_empty() {
            format!("{}.", group.display_name)
        } else {
            format!("{}. {member_summary}.", group.display_name)
        },
        creation_detail,
        secondary_detail: secondary.join(". "),
        member_summary,
    }
}

fn plain_amount(amount: &BigDecimal, currency: &str) -> String {
    accounting::format_display(amount, currency).0
}

fn approximate_amount(amount: &accounting::Exact, currency: &str) -> String {
    let (text, approximate) = accounting::format_rational_display(amount, currency);
    if approximate {
        format!("~{text}")
    } else {
        text
    }
}

fn exact_zero() -> accounting::Exact {
    accounting::Exact::from_integer(BigInt::from(0))
}

fn expense_summary(expense: &Expense) -> String {
    format!(
        "{}, {}",
        expense.description,
        plain_amount(&expense.money.amount, &expense.currency)
    )
}

struct LocatedActivity {
    group_id: Uuid,
    row: ActivityVm,
}

/// Build history in storage/append order, then reverse it. Device timestamps
/// never decide activity order (docs/spec/history.md). Actor and member names
/// resolve through the causal index: the recorded name in each event's own
/// causal context, never a later name.
fn activity_entries(model: &Model, index: &CausalIndex) -> Vec<LocatedActivity> {
    let mut rows = Vec::new();
    let mut last_expenses: HashMap<Uuid, Expense> = HashMap::new();

    for envelope in &model.session.history {
        let actor = index.actor_name(envelope);
        let name = |id: Uuid| index.member_name(envelope, id);

        // Expense verbs follow ui-copy (added/updated/deleted). Non-expense
        // rows use explicit object copy: settlements are "settled", groups
        // are "created"/"renamed", and membership changes say "member …".
        let (verb, summary) = match &envelope.payload {
            crate::domain::DomainEvent::GroupCreated { display_name, .. } => {
                ("created", display_name.clone())
            }
            crate::domain::DomainEvent::GroupRenamed { display_name } => {
                ("renamed", display_name.clone())
            }
            crate::domain::DomainEvent::GroupHomeCurrencySet { home_currency } => {
                ("home currency set to", home_currency.clone())
            }
            crate::domain::DomainEvent::MemberAdded { display_name, .. } => {
                ("member added", display_name.clone())
            }
            crate::domain::DomainEvent::MemberRenamed { display_name, .. } => {
                ("member renamed", display_name.clone())
            }
            crate::domain::DomainEvent::MemberRemoved { member_id } => {
                ("member removed", name(*member_id))
            }
            crate::domain::DomainEvent::ExpenseCreated { expense } => {
                ("added", expense_summary(expense))
            }
            crate::domain::DomainEvent::ExpenseUpdated { expense, .. } => {
                ("updated", expense_summary(expense))
            }
            crate::domain::DomainEvent::ExpenseDeleted { expense_id } => (
                "deleted",
                last_expenses
                    .get(expense_id)
                    .map(expense_summary)
                    .unwrap_or_else(|| "Expense".to_string()),
            ),
            crate::domain::DomainEvent::ExpenseResolved {
                expense_id,
                outcome,
            } => match outcome {
                crate::domain::ResolutionOutcome::Replacement { expense } => {
                    ("updated", expense_summary(expense))
                }
                crate::domain::ResolutionOutcome::Deletion => (
                    "deleted",
                    last_expenses
                        .get(expense_id)
                        .map(expense_summary)
                        .unwrap_or_else(|| "Expense".to_string()),
                ),
            },
            crate::domain::DomainEvent::SettlementRecorded { settlement } => (
                "settled",
                format!(
                    "{} paid {}, {}",
                    name(settlement.from),
                    name(settlement.to),
                    plain_amount(
                        &settlement.obligation_amount,
                        &settlement.obligation_currency
                    )
                ),
            ),
        };
        let row = ActivityVm {
            version: envelope.id,
            text: format!("{actor} {verb} {summary}"),
            actor,
            verb: verb.to_string(),
            summary,
            // Sync/pending bookkeeping arrives with the sync report.
            pending: false,
        };
        rows.push(LocatedActivity {
            group_id: envelope.group_id,
            row,
        });

        match &envelope.payload {
            crate::domain::DomainEvent::ExpenseCreated { expense }
            | crate::domain::DomainEvent::ExpenseUpdated { expense, .. } => {
                last_expenses.insert(expense.id, expense.clone());
            }
            crate::domain::DomainEvent::ExpenseResolved {
                outcome: crate::domain::ResolutionOutcome::Replacement { expense },
                ..
            } => {
                last_expenses.insert(expense.id, expense.clone());
            }
            _ => {}
        }
    }

    rows.reverse();
    rows
}

fn expense_row(model: &Model, group_id: Uuid, expense: &Expense) -> ExpenseRowVm {
    let your_share = model.selected_identity(group_id).map(|viewer| {
        let own_share = accounting::share_of(expense, viewer);
        let (kind, verb, exact) = if expense.paid_by == viewer {
            // Payer and split membership are independent: a payer outside the
            // split lent the whole total.
            (
                YourShareKind::Lent,
                "lent",
                accounting::exact_decimal(&expense.money.amount) - own_share,
            )
        } else {
            // ui-screen-data: a non-payer outside the split owes exact zero.
            (YourShareKind::Owe, "owe", own_share)
        };
        let (amount, approximate) = accounting::format_rational_display(&exact, &expense.currency);
        YourShareVm {
            kind,
            approximate,
            text: format!("you {verb} {amount}"),
        }
    });
    let split = match expense.money.split_mode {
        SplitMode::Equal => "equally",
        SplitMode::Custom => "custom",
        SplitMode::Remainder => "remainder",
    };
    ExpenseRowVm {
        id: expense.id,
        date_text: expense.datetime.format("%b %-d").to_string(),
        description: expense.description.clone(),
        meta: format!("{} paid, split {split}", name_of(model, expense.paid_by)),
        total_text: plain_amount(&expense.money.amount, &expense.currency),
        your_share,
    }
}

fn balance_rows(model: &Model, group: &Group, home: &str) -> Vec<BalanceRowVm> {
    let exact = accounting::exact_balances(group.id, &model.expenses, &model.settlements);
    // One entry per person (fx-multi-currency design D4, per-person layout):
    // active members plus anyone referenced by a balance, as before.
    let mut ids = group.active_member_ids();
    let mut referenced: Vec<Uuid> = exact
        .keys()
        .map(|(id, _)| *id)
        .filter(|id| !ids.contains(id))
        .collect();
    referenced.sort();
    ids.extend(referenced);

    // Payable balances per currency with any nonzero balance, home first.
    let mut currencies: Vec<String> = exact
        .iter()
        .filter(|(_, balance)| balance.numer() != &BigInt::from(0))
        .map(|((_, currency), _)| currency.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    currencies.sort_by_key(|currency| (currency != home, currency.clone()));
    let payable: Vec<(String, Vec<(Uuid, BigInt)>)> = currencies
        .iter()
        .map(|currency| {
            (
                currency.clone(),
                accounting::payable_balances(&exact, currency),
            )
        })
        .collect();

    ids.into_iter()
        .map(|member_id| {
            let mut amounts: Vec<BalanceAmountVm> = Vec::new();
            let mut has_foreign = false;
            for (currency, balances) in &payable {
                let cents = balances
                    .iter()
                    .find(|(id, _)| *id == member_id)
                    .map(|(_, cents)| cents.clone())
                    .unwrap_or_else(|| BigInt::from(0));
                if cents.sign() == Sign::NoSign {
                    continue;
                }
                if currency != home {
                    has_foreign = true;
                }
                let number = accounting::format_cents_bigint(&cents);
                let amount_text = if cents.sign() == Sign::Plus {
                    format!("+{number} {currency}")
                } else {
                    format!("{number} {currency}")
                };
                let direction = match cents.sign() {
                    Sign::Plus => BalanceDirection::Positive,
                    Sign::Minus => BalanceDirection::Negative,
                    Sign::NoSign => BalanceDirection::Neutral,
                };
                amounts.push(BalanceAmountVm {
                    amount_text,
                    direction,
                });
            }
            if amounts.is_empty() {
                // Fully settled: keep one neutral home-currency line so every
                // person still gets an entry, as before.
                amounts.push(BalanceAmountVm {
                    amount_text: format!("0.00 {home}"),
                    direction: BalanceDirection::Neutral,
                });
            }
            let estimated_total = if has_foreign {
                estimated_total_for(model, &exact, member_id, home)
            } else {
                None
            };
            let name = name_of(model, member_id);
            BalanceRowVm {
                member_id,
                color_index: avatar_color_index(&name),
                name,
                amounts,
                estimated_total,
            }
        })
        .collect()
}

/// One person's balances across all currencies converted into the home
/// currency at the cached daily rates, rounded once half-even and prefixed
/// with "~" — an estimate, because only the daily rate is used, never
/// historic rates (fx-multi-currency design D5). None when any needed rate
/// is not cached (offline / not yet loaded).
fn estimated_total_for(
    model: &Model,
    exact: &HashMap<(Uuid, String), accounting::Exact>,
    member_id: Uuid,
    home: &str,
) -> Option<String> {
    let mut total = accounting::Exact::from_integer(BigInt::from(0));
    let mut any = false;
    for ((id, currency), balance) in exact {
        if *id != member_id || balance.numer() == &BigInt::from(0) {
            continue;
        }
        any = true;
        if currency == home {
            total += balance;
            continue;
        }
        let rate = model.session.fx_rate(currency, home)?;
        total += balance * accounting::exact_decimal(&rate);
    }
    if !any {
        return None;
    }
    let rounded = accounting::round_to_payment_unit(&total);
    Some(format!(
        "~ {}",
        accounting::format_display(&rounded, home).0
    ))
}

/// Why no estimated totals show despite foreign balances: rates still
/// loading, or the fetch failed. `None` when estimates show or no foreign
/// balances exist (fx UI feedback 2026-12-28: failures must be visible).
/// Returns the note text and whether it reports a failure.
fn fx_rates_note(
    model: &Model,
    group_id: Uuid,
    home: &str,
    rows: &[BalanceRowVm],
) -> Option<(String, bool)> {
    if rows.iter().any(|row| row.estimated_total.is_some()) {
        return None;
    }
    let exact = accounting::exact_balances(group_id, &model.expenses, &model.settlements);
    let mut needed = std::collections::BTreeSet::new();
    for ((_, currency), balance) in &exact {
        if currency != home && balance.numer() != &BigInt::from(0) {
            needed.insert(currency.clone());
        }
    }
    if needed.is_empty() {
        return None;
    }
    if needed
        .iter()
        .any(|base| model.session.fx_rates_failed.contains(base))
    {
        return Some((
            "Estimated totals unavailable — exchange rates could not be loaded.".to_string(),
            true,
        ));
    }
    if needed
        .iter()
        .any(|base| !model.session.fx_rates.contains_key(base))
    {
        return Some(("Loading exchange rates…".to_string(), false));
    }
    None
}

fn header(model: &Model, group: &Group, home: &str, disputed: bool) -> HeaderVm {
    if disputed {
        return HeaderVm {
            kind: HeaderKind::Hidden,
            text: "Balances are hidden while a conflict is open".to_string(),
            lines: Vec::new(),
        };
    }
    let exact = accounting::exact_balances(group.id, &model.expenses, &model.settlements);
    // The viewer's non-zero payable balance per currency, in Balances-tab
    // order (home first, then alphabetical) — the same ordering balance_rows
    // uses (fx-multi-currency design D11). Checking every currency (not just
    // home) is what keeps "Your balance is settled" truthful.
    let viewer = model.selected_identity(group.id);
    let mut currencies: Vec<String> = exact
        .keys()
        .map(|(_, currency)| currency.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    currencies.sort_by_key(|currency| (currency != home, currency.clone()));
    let mut lines: Vec<HeaderLineVm> = Vec::new();
    for currency in &currencies {
        let payable = accounting::payable_balances(&exact, currency);
        let cents = viewer
            .and_then(|id| payable.iter().find(|(member, _)| *member == id))
            .map(|(_, cents)| cents.clone())
            .unwrap_or_else(|| BigInt::from(0));
        let (text, direction) = match cents.sign() {
            Sign::Plus => (
                format!(
                    "You are owed {} {currency}",
                    accounting::format_cents_bigint(&cents)
                ),
                BalanceDirection::Positive,
            ),
            Sign::Minus => (
                format!(
                    "You owe {} {currency}",
                    accounting::format_cents_bigint(&(-cents))
                ),
                BalanceDirection::Negative,
            ),
            Sign::NoSign => continue,
        };
        lines.push(HeaderLineVm { text, direction });
    }
    let all_settled = exact
        .keys()
        .map(|(_, currency)| currency)
        .collect::<HashSet<_>>()
        .into_iter()
        .all(|currency| {
            accounting::payable_balances(&exact, currency)
                .iter()
                .all(|(_, cents)| cents.sign() == Sign::NoSign)
        });
    if lines.is_empty() {
        return if all_settled {
            HeaderVm {
                kind: HeaderKind::AllSettled,
                text: "All settled".to_string(),
                lines,
            }
        } else {
            HeaderVm {
                kind: HeaderKind::Neutral,
                text: "Your balance is settled".to_string(),
                lines,
            }
        };
    }
    let kind = match lines[0].direction {
        BalanceDirection::Positive => HeaderKind::Owed,
        BalanceDirection::Negative => HeaderKind::Owe,
        BalanceDirection::Neutral => HeaderKind::Neutral,
    };
    let text = lines[0].text.clone();
    HeaderVm { kind, text, lines }
}

fn build_group(
    model: &Model,
    group: &Group,
    disputed: bool,
    activity: &[LocatedActivity],
) -> GroupVm {
    let currency = validation::group_currency(model, group.id);
    let mut expenses: Vec<&Expense> = model
        .expenses
        .iter()
        .filter(|expense| expense.group_id == group.id)
        .collect();
    expenses.sort_by(|a, b| b.datetime.cmp(&a.datetime).then_with(|| a.id.cmp(&b.id)));
    let participants = group
        .members
        .iter()
        .filter(|member| !member.removed)
        .map(|member| member_vm(model, group.id, member))
        .collect();
    let balances = if disputed {
        Vec::new()
    } else {
        balance_rows(model, group, &currency)
    };
    // The rate date behind any per-person estimated totals (all daily tables
    // are fetched within the same session, so the newest date is representative).
    let fx_rates_date = if balances.iter().any(|row| row.estimated_total.is_some()) {
        model
            .session
            .fx_rates
            .values()
            .map(|table| table.date.clone())
            .max()
    } else {
        None
    };
    let (fx_rates_note, fx_rates_note_error) = if disputed {
        (None, false)
    } else {
        match fx_rates_note(model, group.id, &currency, &balances) {
            Some((note, error)) => (Some(note), error),
            None => (None, false),
        }
    };
    GroupVm {
        id: group.id,
        display_name: group.display_name.clone(),
        header: header(model, group, &currency, disputed),
        currency: currency.clone(),
        participants,
        disputed,
        expenses: expenses
            .into_iter()
            .map(|expense| expense_row(model, group.id, expense))
            .collect(),
        balances,
        activity: activity
            .iter()
            .filter(|entry| entry.group_id == group.id)
            .map(|entry| entry.row.clone())
            .collect(),
        fx_rates_date,
        fx_rates_note,
        fx_rates_note_error,
    }
}

struct EditorPreviews {
    each_text: String,
    assigned_text: String,
    remainder_text: String,
    bar: Vec<BarSegmentVm>,
    preview_valid: bool,
    assigned_ok: bool,
    /// Whether the equal editor renders its per-person preview line: a
    /// positive amount and at least one checked participant. Always false
    /// outside equal mode. Independent of `can_save`.
    equal_preview_visible: bool,
}

/// PoC-compatible empty/invalid amount preview. Keep one zero-width segment
/// per participant so the track and avatar colors remain stable while every
/// proportion is exactly zero. No currency-formatted placeholder is invented.
fn invalid_amount_previews(
    draft: &ExpenseDraft,
    equal_participants: &[ParticipantVm],
    custom_shares: &[CustomShareVm],
) -> EditorPreviews {
    let bar = match draft.split_mode {
        SplitMode::Equal => equal_participants
            .iter()
            .map(|participant| BarSegmentVm {
                color_index: participant.color_index,
                fraction: 0.0,
            })
            .collect(),
        SplitMode::Custom | SplitMode::Remainder => custom_shares
            .iter()
            .map(|share| BarSegmentVm {
                color_index: share.color_index,
                fraction: 0.0,
            })
            .collect(),
    };
    EditorPreviews {
        each_text: "— each".to_string(),
        assigned_text: "— of —".to_string(),
        remainder_text: "— remaining".to_string(),
        bar,
        preview_valid: false,
        assigned_ok: false,
        equal_preview_visible: false,
    }
}

fn editor_previews(
    draft: &ExpenseDraft,
    equal_participants: &[ParticipantVm],
    custom_shares: &[CustomShareVm],
) -> EditorPreviews {
    let total = BigDecimal::from_str(draft.amount_text.trim())
        .ok()
        .filter(|amount| *amount > 0)
        .map(|amount| accounting::exact_decimal(&amount));
    let currency = draft.currency.as_str();
    match draft.split_mode {
        SplitMode::Equal => {
            let picked: Vec<&ParticipantVm> = equal_participants
                .iter()
                .filter(|participant| participant.checked)
                .collect();
            let Some(total) = total else {
                return invalid_amount_previews(draft, equal_participants, custom_shares);
            };
            if picked.is_empty() {
                return EditorPreviews {
                    each_text: "— each".to_string(),
                    assigned_text: format!(
                        "{} of {} ✗",
                        approximate_amount(&exact_zero(), currency),
                        approximate_amount(&total, currency)
                    ),
                    remainder_text: String::new(),
                    bar: Vec::new(),
                    // A valid amount is still a valid equal-split preview;
                    // participant selection is deliberately left to can_save.
                    preview_valid: true,
                    assigned_ok: false,
                    // No participant is picked, so there is no per-person
                    // share to preview yet.
                    equal_preview_visible: false,
                };
            }
            let count = BigInt::from(picked.len() as u64);
            let each = &total / accounting::Exact::from_integer(count.clone());
            let fraction = accounting::Exact::new(BigInt::from(1), count)
                .to_f32()
                .unwrap_or(0.0);
            EditorPreviews {
                each_text: format!("{} each", approximate_amount(&each, currency)),
                // Equal mode is valid by construction. Exact rational arithmetic
                // keeps the assigned total exact even for non-terminating shares.
                assigned_text: format!(
                    "{} of {} ✓",
                    approximate_amount(&total, currency),
                    approximate_amount(&total, currency)
                ),
                remainder_text: String::new(),
                bar: picked
                    .iter()
                    .map(|participant| BarSegmentVm {
                        color_index: participant.color_index,
                        fraction,
                    })
                    .collect(),
                preview_valid: true,
                assigned_ok: true,
                equal_preview_visible: true,
            }
        }
        SplitMode::Custom => {
            let Some(total) = total else {
                return invalid_amount_previews(draft, equal_participants, custom_shares);
            };
            let mut kinds = Vec::new();
            for share in custom_shares {
                match validation::parse_share_input(&share.input, &draft.currency) {
                    Ok(Some(kind)) => kinds.push((share, kind)),
                    Ok(None) => {}
                    Err(message) => {
                        return EditorPreviews {
                            each_text: String::new(),
                            assigned_text: "— of —".to_string(),
                            remainder_text: message,
                            bar: Vec::new(),
                            preview_valid: false,
                            assigned_ok: false,
                            equal_preview_visible: false,
                        };
                    }
                }
            }

            let fixed_sum = kinds
                .iter()
                .fold(exact_zero(), |sum, (_, kind)| match kind {
                    SplitKind::Fixed(amount) => sum + accounting::exact_decimal(amount),
                    SplitKind::Ratio(_) => sum,
                });
            let remainder_base = &total - &fixed_sum;
            let mut ratio_sum = exact_zero();
            let mut allocated = exact_zero();
            let mut exact_shares = Vec::new();
            for (share, kind) in &kinds {
                let value = match kind {
                    SplitKind::Fixed(amount) => accounting::exact_decimal(amount),
                    SplitKind::Ratio(ratio) => {
                        let ratio = accounting::Exact::new(
                            ratio.numerator.clone(),
                            ratio.denominator.clone(),
                        );
                        ratio_sum += ratio.clone();
                        remainder_base.clone() * ratio
                    }
                };
                allocated += &value;
                exact_shares.push((share, value));
            }
            let has_ratio = kinds
                .iter()
                .any(|(_, kind)| matches!(kind, SplitKind::Ratio(_)));
            let valid = if has_ratio {
                fixed_sum < total
                    && ratio_sum == accounting::Exact::new(BigInt::from(1), BigInt::from(1))
            } else {
                fixed_sum == total
            };
            let displayed_allocated = if valid {
                total.clone()
            } else {
                allocated.clone()
            };
            let remainder = if valid {
                exact_zero()
            } else {
                &total - &allocated
            };
            let bar = exact_shares
                .iter()
                .map(|(share, value)| BarSegmentVm {
                    color_index: share.color_index,
                    fraction: (value / &total).to_f32().unwrap_or(0.0),
                })
                .collect();
            EditorPreviews {
                each_text: String::new(),
                assigned_text: format!(
                    "{} of {} {}",
                    approximate_amount(&displayed_allocated, currency),
                    approximate_amount(&total, currency),
                    if valid { "✓" } else { "✗" }
                ),
                remainder_text: format!("{} remaining", approximate_amount(&remainder, currency)),
                bar,
                preview_valid: valid,
                // This comparison is exact and intentionally independent of
                // whether ratio/fixed-share validation accepted the draft.
                assigned_ok: allocated == total,
                equal_preview_visible: false,
            }
        }
        SplitMode::Remainder => {
            let Some(total) = total else {
                return invalid_amount_previews(draft, equal_participants, custom_shares);
            };
            // Blank rows are participants: they share the remainder equally.
            // An explicit 0 excludes the member (no bar segment, no share).
            let mut entries: Vec<(&CustomShareVm, Option<SplitKind>)> = Vec::new();
            for share in custom_shares {
                if validation::is_zero_amount(&share.input) {
                    continue;
                }
                match validation::parse_share_input(&share.input, &draft.currency) {
                    Ok(kind) => entries.push((share, kind)),
                    Err(message) => {
                        return EditorPreviews {
                            each_text: String::new(),
                            assigned_text: "— of —".to_string(),
                            remainder_text: message,
                            bar: Vec::new(),
                            preview_valid: false,
                            assigned_ok: false,
                            equal_preview_visible: false,
                        };
                    }
                }
            }
            let mut fixed_sum = exact_zero();
            let mut blank_count = 0usize;
            for (share, kind) in &entries {
                match kind {
                    Some(SplitKind::Fixed(amount)) => {
                        fixed_sum += accounting::exact_decimal(amount)
                    }
                    Some(SplitKind::Ratio(_)) => {
                        return EditorPreviews {
                            each_text: String::new(),
                            assigned_text: "— of —".to_string(),
                            remainder_text: format!(
                                "'{}' is a ratio — enter a fixed amount or leave blank to share the remainder.",
                                share.input.trim()
                            ),
                            bar: Vec::new(),
                            preview_valid: false,
                            assigned_ok: false,
                            equal_preview_visible: false,
                        };
                    }
                    None => blank_count += 1,
                }
            }
            let remainder = &total - &fixed_sum;
            let valid = if blank_count > 0 {
                fixed_sum < total
            } else {
                fixed_sum == total
            };
            let each = if blank_count > 0 {
                &remainder / accounting::Exact::from_integer(BigInt::from(blank_count as u64))
            } else {
                exact_zero()
            };
            let mut allocated = fixed_sum.clone();
            if blank_count > 0 {
                allocated += &remainder;
            }
            let bar = entries
                .iter()
                .map(|(share, kind)| {
                    let value = match kind {
                        Some(SplitKind::Fixed(amount)) => accounting::exact_decimal(amount),
                        Some(SplitKind::Ratio(_)) => exact_zero(),
                        None => each.clone(),
                    };
                    BarSegmentVm {
                        color_index: share.color_index,
                        fraction: (&value / &total).to_f32().unwrap_or(0.0),
                    }
                })
                .collect();
            EditorPreviews {
                each_text: if blank_count > 0 {
                    format!("{} each", approximate_amount(&each, currency))
                } else {
                    String::new()
                },
                assigned_text: format!(
                    "{} of {} {}",
                    approximate_amount(&allocated, currency),
                    approximate_amount(&total, currency),
                    if valid { "✓" } else { "✗" }
                ),
                remainder_text: format!(
                    "{} remaining",
                    approximate_amount(&(&total - &allocated), currency)
                ),
                bar,
                preview_valid: valid,
                // Exact and intentionally independent of preview validity.
                assigned_ok: allocated == total,
                equal_preview_visible: false,
            }
        }
    }
}

fn build_editor(model: &Model) -> EditorVm {
    let draft = &model.session.draft;
    let mut participants = model
        .session
        .current_group
        .map(|group_id| active_members(model, group_id))
        .unwrap_or_default();
    let mut seen = BTreeSet::new();
    participants.retain(|id| seen.insert(*id));
    let active: HashSet<Uuid> = participants.iter().copied().collect();
    let matches_group = model.session.draft_group.is_some()
        && model.session.draft_group == model.session.current_group;
    let invalid = |id: Uuid| matches_group && !active.contains(&id);
    let impact_copy = |field: DraftImpactField, name: &str| match field {
        DraftImpactField::Payer => {
            format!("{name} is no longer in this group. Choose another payer.")
        }
        DraftImpactField::EqualSelection | DraftImpactField::CustomShare => {
            format!("{name} is no longer in this group. Review the split before saving.")
        }
    };
    let participant = |id: Uuid, checked: bool, field: DraftImpactField| {
        let display_name = name_of(model, id);
        let show_impact = invalid(id);
        ParticipantVm {
            id,
            color_index: avatar_color_index(&display_name),
            impact: show_impact.then(|| impact_copy(field, &display_name)),
            display_name,
            checked,
            valid: !invalid(id),
        }
    };

    let mut payer_ids = participants.clone();
    if let Some(id) = draft.paid_by
        && !payer_ids.contains(&id)
    {
        payer_ids.push(id);
    }
    let payer_options = payer_ids
        .iter()
        .map(|id| participant(*id, draft.paid_by == Some(*id), DraftImpactField::Payer))
        .collect::<Vec<_>>();

    let mut equal_ids = participants.clone();
    for id in &draft.split_among {
        if !equal_ids.contains(id) {
            equal_ids.push(*id);
        }
    }
    let equal_participants = equal_ids
        .iter()
        .map(|id| {
            participant(
                *id,
                draft.split_among.contains(id),
                DraftImpactField::EqualSelection,
            )
        })
        .collect::<Vec<_>>();

    let mut custom_ids = participants.clone();
    for share in &draft.custom {
        if !custom_ids.contains(&share.member_id) {
            custom_ids.push(share.member_id);
        }
    }
    let custom_shares = custom_ids
        .iter()
        .map(|id| {
            let name = name_of(model, *id);
            let input = draft
                .custom
                .iter()
                .find(|share| share.member_id == *id)
                .map(|share| share.input.clone())
                .unwrap_or_default();
            let show_impact = invalid(*id);
            CustomShareVm {
                member_id: *id,
                color_index: avatar_color_index(&name),
                impact: show_impact.then(|| impact_copy(DraftImpactField::CustomShare, &name)),
                remove_label: if invalid(*id) {
                    format!("Remove {name} from the split.")
                } else {
                    String::new()
                },
                name,
                input,
                valid: !invalid(*id),
            }
        })
        .collect::<Vec<_>>();

    let mut draft_impacts = Vec::new();
    if let Some(id) = draft.paid_by.filter(|id| invalid(*id)) {
        let name = name_of(model, id);
        draft_impacts.push(DraftImpactVm {
            field: DraftImpactField::Payer,
            member_id: id,
            message: impact_copy(DraftImpactField::Payer, &name),
            name,
        });
    }
    for id in draft.split_among.iter().copied().filter(|id| invalid(*id)) {
        let name = name_of(model, id);
        draft_impacts.push(DraftImpactVm {
            field: DraftImpactField::EqualSelection,
            member_id: id,
            message: impact_copy(DraftImpactField::EqualSelection, &name),
            name,
        });
    }
    for share in draft.custom.iter().filter(|share| invalid(share.member_id)) {
        let name = name_of(model, share.member_id);
        draft_impacts.push(DraftImpactVm {
            field: DraftImpactField::CustomShare,
            member_id: share.member_id,
            message: impact_copy(DraftImpactField::CustomShare, &name),
            name,
        });
    }
    let selection_valid = match draft.split_mode {
        SplitMode::Equal => equal_participants
            .iter()
            .any(|participant| participant.checked),
        SplitMode::Custom => custom_shares
            .iter()
            .any(|share| !share.input.trim().is_empty()),
        // In remainder mode blank rows share the remainder and an explicit 0
        // excludes the member, so any valid participating row is enough.
        SplitMode::Remainder => custom_shares.iter().any(|share| {
            share.valid
                && (share.input.trim().is_empty() || !validation::is_zero_amount(&share.input))
        }),
    };
    let can_save = selection_valid && draft_impacts.is_empty();
    let save_hint = if let Some(impact) = draft_impacts.first() {
        impact.message.clone()
    } else if selection_valid {
        String::new()
    } else {
        "Select at least one participant.".to_string()
    };
    let previews = editor_previews(draft, &equal_participants, &custom_shares);
    let split_pills = match draft.split_mode {
        SplitMode::Equal => equal_participants.clone(),
        SplitMode::Custom => custom_shares
            .iter()
            .map(|share| ParticipantVm {
                id: share.member_id,
                display_name: share.name.clone(),
                color_index: share.color_index,
                checked: !share.input.trim().is_empty(),
                valid: share.valid,
                impact: share.impact.clone(),
            })
            .collect(),
        SplitMode::Remainder => custom_shares
            .iter()
            .map(|share| ParticipantVm {
                id: share.member_id,
                display_name: share.name.clone(),
                color_index: share.color_index,
                // Blank rows share the remainder; an explicit 0 excludes.
                checked: share.input.trim().is_empty() || !validation::is_zero_amount(&share.input),
                valid: share.valid,
                impact: share.impact.clone(),
            })
            .collect(),
    };
    let custom_hint = if custom_shares.iter().any(|share| !share.valid) {
        "Remove stale rows and review the split before saving.".to_string()
    } else if draft.split_mode == SplitMode::Remainder {
        format!(
            "Enter an amount to deduct it from the total (20 = {} 20.00), leave blank to share the remainder equally, or enter 0 to exclude.",
            draft.currency
        )
    } else {
        format!(
            "Leave blank to exclude. Enter an amount (20 = {} 20.00) or a ratio (1/2 = half the remainder).",
            draft.currency
        )
    };
    EditorVm {
        editing: model.session.editing_expense,
        amount_text: draft.amount_text.clone(),
        description: draft.description.clone(),
        currency: draft.currency.clone(),
        currencies: validation::SUPPORTED_CURRENCIES
            .iter()
            .map(|currency| (*currency).to_string())
            .collect(),
        datetime_text: draft.datetime_text.clone(),
        payer_options,
        paid_by: draft.paid_by,
        split_mode: draft.split_mode,
        split_mode_label: match draft.split_mode {
            SplitMode::Equal => "equally",
            SplitMode::Custom => "custom",
            SplitMode::Remainder => "remainder",
        }
        .to_string(),
        equal_participants,
        split_pills,
        custom_shares,
        custom_hint,
        each_text: previews.each_text,
        assigned_text: previews.assigned_text,
        remainder_text: previews.remainder_text,
        bar: previews.bar,
        preview_valid: previews.preview_valid,
        assigned_ok: previews.assigned_ok,
        equal_preview_visible: previews.equal_preview_visible,
        can_save,
        save_hint,
        rate_text: draft.rate_text.clone(),
        home_currency: model
            .session
            .draft_group
            .or(model.session.current_group)
            .map(|group_id| validation::group_currency(model, group_id))
            .unwrap_or_else(|| "EUR".to_string()),
        converted_preview: conversion_preview(draft),
        draft_impacts,
        error: draft.error.clone(),
    }
}

/// Live preview of the frozen converted amount for the editor's optional
/// manual conversion (fx-multi-currency design D2/D3): "→ tracked as
/// 95.20 EUR". Empty when the inputs are incomplete or invalid — save
/// validation reports the error then.
fn conversion_preview(draft: &ExpenseDraft) -> String {
    let target = draft.convert_currency.trim();
    if target.is_empty() {
        return String::new();
    }
    let Ok(amount) = BigDecimal::from_str(draft.amount_text.trim()) else {
        return String::new();
    };
    if amount <= 0 {
        return String::new();
    }
    let Ok(rate) = BigDecimal::from_str(draft.rate_text.trim()) else {
        return String::new();
    };
    if rate <= 0 {
        return String::new();
    }
    let rate_exact = accounting::exact_decimal(&rate);
    let Ok(ratio) = Ratio::new(rate_exact.numer().clone(), rate_exact.denom().clone()) else {
        return String::new();
    };
    let converted =
        accounting::round_to_payment_unit(&(accounting::exact_decimal(&amount) * ratio.rational()));
    format!(
        "→ tracked as {}",
        accounting::format_display(&converted, target).0
    )
}

fn dispute_vm(model: &Model, index: &CausalIndex, dispute: &Dispute) -> DisputeVm {
    DisputeVm {
        expense_id: dispute.expense_id,
        picked: dispute.picked,
        choices: dispute
            .choices
            .iter()
            .map(|choice| {
                // The author's recorded name in the version's own causal
                // context; fall back to the current record name, then the
                // stable actor string.
                let author_name = choice
                    .change_id
                    .and_then(|change_id| {
                        Uuid::parse_str(&choice.author).ok().and_then(|author| {
                            index.historical_member_name(dispute.group_id, author, change_id)
                        })
                    })
                    .or_else(|| {
                        Uuid::parse_str(&choice.author)
                            .ok()
                            .map(|author| name_of(model, author))
                    })
                    .unwrap_or_else(|| choice.author.clone());
                let (summary, amount_text) = match &choice.expense {
                    Some(expense) => (
                        expense.description.clone(),
                        Some(plain_amount(&expense.money.amount, &expense.currency)),
                    ),
                    None => ("Deleted".to_string(), None),
                };
                ChoiceVm {
                    version_id: choice.version_id,
                    color_index: avatar_color_index(&author_name),
                    author_name,
                    time_text: choice.at.format("%b %-d %H:%M").to_string(),
                    summary,
                    amount_text,
                }
            })
            .collect(),
    }
}

fn build_settle(model: &Model) -> SettleVm {
    let current = model.session.current_group;
    let options = current
        .map(|group_id| {
            model
                .group(group_id)
                .map(|group| {
                    group
                        .members
                        .iter()
                        .filter(|member| !member.removed)
                        .map(|member| member_vm(model, group_id, member))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .unwrap_or_default();
    SettleVm {
        from: model.session.settle.from,
        to: model.session.settle.to,
        amount_text: model.session.settle.amount_text.clone(),
        options,
        currency: current
            .map(|group_id| validation::group_currency(model, group_id))
            .unwrap_or_else(|| "EUR".to_string()),
        error: model.session.settle.error.clone(),
        blocked: current.is_some_and(|group_id| {
            model
                .disputes
                .iter()
                .chain(model.session.fixture_disputes.iter())
                .any(|dispute| dispute.group_id == group_id)
        }),
    }
}

fn build_settlement_plans(model: &Model) -> Vec<SettlementPlanVm> {
    // Only project plans that belong to the current group. Plans from a
    // previous group must not be shown after a group switch.
    if model.session.settlement_plans_group != model.session.current_group {
        return Vec::new();
    }
    model
        .session
        .settlement_plans
        .iter()
        .map(|plan| SettlementPlanVm {
            currency: plan.currency.clone(),
            transfers: plan
                .transfers
                .iter()
                .map(|transfer| PlannedTransferVm {
                    from_name: name_of(model, transfer.from),
                    to_name: name_of(model, transfer.to),
                    amount_text: crate::accounting::format_cents(transfer.amount_cents),
                    currency: plan.currency.clone(),
                })
                .collect(),
            proven: plan.proven,
        })
        .collect()
}

fn build_settlement_plan_errors(model: &Model) -> Vec<SettlementPlanErrorVm> {
    if model.session.settlement_plans_group != model.session.current_group {
        return Vec::new();
    }
    model
        .session
        .settlement_plan_errors
        .iter()
        .map(|(currency, message)| SettlementPlanErrorVm {
            currency: currency.clone(),
            message: message.clone(),
        })
        .collect()
}

fn duplicate_group(
    model: &Model,
    name: &str,
    exclude_group: Option<Uuid>,
) -> Option<DuplicateGroupVm> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let matches: Vec<GroupSummaryVm> = model
        .groups
        .iter()
        .filter(|group| Some(group.id) != exclude_group && group.display_name == name)
        .map(|group| group_summary(model, group))
        .collect();
    if matches.is_empty() {
        return None;
    }
    Some(DuplicateGroupVm {
        name: name.to_string(),
        open_existing_group: (matches.len() == 1).then(|| matches[0].id),
        message: format!("A group named {name} already exists."),
        matches,
    })
}

fn build_group_new(model: &Model) -> GroupNewVm {
    let draft = &model.session.new_group;
    let staged_valid = draft
        .staged_people
        .iter()
        .filter(|person| person.selected)
        .all(|person| !person.name.trim().is_empty());
    let duplicate = duplicate_group(model, &draft.name, None);
    let can_create = !draft.name.trim().is_empty()
        && !draft.creator_name.trim().is_empty()
        && staged_valid
        && draft.person_error.is_none()
        && duplicate.is_none()
        && !save_unresolved(model);
    let has_meaningful_draft = draft.is_meaningful();
    GroupNewVm {
        name: draft.name.clone(),
        creator_name: draft.creator_name.clone(),
        staged_people: draft
            .staged_people
            .iter()
            .map(|person| StagedPersonVm {
                temp_id: person.temp_id,
                display_name: person.name.clone(),
                checked: person.selected,
                color_index: avatar_color_index(&person.name),
                edit_label: format!("Edit name for {}", person.name),
            })
            .collect(),
        can_create,
        name_error: (draft.show_errors && draft.name.trim().is_empty())
            .then(|| "Enter a group name.".to_string()),
        creator_error: (draft.show_errors && draft.creator_name.trim().is_empty())
            .then(|| "Enter your name.".to_string()),
        person_error: draft.person_error.clone(),
        duplicate_group: duplicate,
        has_meaningful_draft,
        action_label: if has_meaningful_draft {
            "Resume new group"
        } else {
            "New group"
        }
        .to_string(),
        members_hint: "You are added as the first member; add others after creation.".to_string(),
        selection_hint: "Only selected new people are saved when you create the group.".to_string(),
    }
}

fn removal_draft_warning(model: &Model, group_id: Uuid, member_id: Uuid) -> String {
    if model.session.draft_open.is_none() || model.session.draft_group != Some(group_id) {
        return String::new();
    }
    let draft = &model.session.draft;
    let affected = draft.paid_by == Some(member_id)
        || draft.split_among.contains(&member_id)
        || draft
            .custom
            .iter()
            .any(|share| share.member_id == member_id);
    if affected {
        "You'll need to update an unfinished expense.".to_string()
    } else {
        String::new()
    }
}

fn build_group_settings(model: &Model) -> GroupSettingsVm {
    let Some(group) = model
        .session
        .current_group
        .and_then(|id| model.group(id))
        .cloned()
    else {
        return GroupSettingsVm::default();
    };
    let self_id = model.session.identities.get(&group.id).copied();
    let mut member_ids = group.active_member_ids();
    let mut seen = BTreeSet::new();
    member_ids.retain(|id| seen.insert(*id));
    member_ids.sort_by_key(|id| Some(*id) != self_id);
    let members = member_ids
        .iter()
        .map(|id| {
            let name = name_of(model, *id);
            let is_self = self_id == Some(*id);
            let reason = remove_block_reason(model, group.id, *id);
            GroupSettingsMemberVm {
                id: *id,
                label: if is_self {
                    format!("{name} (you)")
                } else {
                    name.clone()
                },
                display_name: name.clone(),
                color_index: avatar_color_index(&name),
                is_self,
                can_remove: reason.is_none(),
                removal_reason: reason,
                removal_reason_text: reason
                    .map(|reason| validation::remove_block_reason_copy(reason, &name)),
                removal_scope: format!("This removes {name} from {} only.", group.display_name),
                manage_label: format!("Manage {name}"),
                remove_label: format!("Remove {name} from {}", group.display_name),
                draft_warning: removal_draft_warning(model, group.id, *id),
            }
        })
        .collect();
    let past_members = group
        .members
        .iter()
        .filter(|member| member.removed)
        .map(|member| member_vm(model, group.id, member))
        .collect::<Vec<_>>();
    let new_person_here = model.session.add_person_group == Some(group.id);
    let rename_here = model.session.rename_group == Some(group.id);
    let rename_value = if rename_here {
        model.session.rename_name.clone()
    } else {
        group.display_name.clone()
    };
    let rename_changed =
        !rename_value.trim().is_empty() && rename_value.trim() != group.display_name;
    let new_person_name = if new_person_here {
        model.session.add_person_name.clone()
    } else {
        String::new()
    };
    let management_idle =
        model.session.save_state == SaveState::Idle && model.session.active_save.is_none();
    let new_person_consequence = if new_person_name.trim().is_empty() {
        format!(
            "This adds a new member to {}. Membership is local to this group.",
            group.display_name
        )
    } else {
        format!(
            "This adds {} to {}. Membership is local to this group.",
            new_person_name.trim(),
            group.display_name
        )
    };
    let duplicate = duplicate_group(model, &rename_value, Some(group.id));
    let can_save_rename = rename_changed && management_idle && duplicate.is_none();
    GroupSettingsVm {
        group: Some(group_summary(model, &group)),
        // The effective home currency (explicit setting, else derived) so the
        // settings screen highlights the currency the app actually uses.
        home_currency: validation::group_currency(model, group.id),
        duplicate_group: duplicate,
        rename_value,
        rename_error: model.session.rename_error.clone(),
        can_rename: management_idle,
        can_save_rename,
        members,
        past_members,
        new_person_name,
        new_person_error: if new_person_here {
            model.session.error.clone()
        } else {
            None
        },
        new_person_consequence,
    }
}

pub fn build(model: &Model) -> ViewModel {
    // Identity gate: a current group without a selected local identity shows
    // onboarding (pick who you are in this group) — unless the shell booted
    // us into backend setup (no app-state yet). First run has no current
    // group yet, so the new-group flow stays reachable.
    let screen = if model.session.screen != Screen::BackendSetup
        && model
            .session
            .current_group
            .is_some_and(|group_id| !model.session.identities.contains_key(&group_id))
    {
        Screen::Onboarding
    } else {
        model.session.screen
    };
    let groups = model
        .groups
        .iter()
        .map(|group| group_summary(model, group))
        .collect::<Vec<_>>();
    let members = model
        .session
        .current_group
        .and_then(|group_id| model.group(group_id))
        .map(|group| {
            group
                .members
                .iter()
                .map(|member| member_vm(model, group.id, member))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let index = CausalIndex::new(&model.session.history);
    let disputes = model
        .session
        .current_group
        .map(|group_id| {
            model
                .disputes
                .iter()
                .chain(model.session.fixture_disputes.iter())
                .filter(|dispute| dispute.group_id == group_id)
                .map(|dispute| dispute_vm(model, &index, dispute))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let located_activity = activity_entries(model, &index);
    let group = model.session.current_group.and_then(|group_id| {
        model
            .group(group_id)
            .map(|group| build_group(model, group, !disputes.is_empty(), &located_activity))
    });
    let dispute_review = if screen == Screen::Dispute {
        model.session.reviewing_dispute.and_then(|expense_id| {
            disputes
                .iter()
                .find(|dispute| dispute.expense_id == expense_id)
                .cloned()
        })
    } else {
        None
    };
    let selected_member = model
        .session
        .current_group
        .and_then(|group_id| model.session.identities.get(&group_id).copied());
    let selected_member_name = selected_member
        .map(|id| name_of(model, id))
        .unwrap_or_default();
    let group_new = build_group_new(model);
    let group_settings = build_group_settings(model);
    let management_operation =
        model
            .session
            .pending_management
            .as_ref()
            .map(|pending| ManagementOperationVm {
                change_id: pending.change_id,
                kind: pending.kind,
                target_id: pending.target_id,
                member_id: pending.member_id,
                created_member_ids: pending.created_member_ids.clone(),
                draft_revision: pending.draft_revision,
            });
    let current_summary = groups.iter().find(|group| group.is_current);
    let group_chooser_label = group
        .as_ref()
        .map(|group| format!("Choose group: {}", group.display_name))
        .unwrap_or_else(|| "Choose group".to_string());
    let group_settings_label = current_summary
        .map(|summary| {
            if summary.member_summary.is_empty() {
                format!("Group settings for {}.", summary.display_name)
            } else {
                format!(
                    "Group settings for {}. {}.",
                    summary.display_name, summary.member_summary
                )
            }
        })
        .unwrap_or_else(|| "Group settings".to_string());

    let draft_open = if model.session.draft_group.is_some()
        && model.session.draft_group == model.session.current_group
    {
        model.session.draft_open
    } else {
        None
    };

    let recovery_message = model
        .session
        .recovery_error
        .clone()
        .or_else(|| model.session.selection_save_error.clone())
        .or_else(|| match model.session.save_state {
            SaveState::RetryRequired { .. } => Some(SAVE_ERROR.to_string()),
            SaveState::CheckingOutcome { .. } => Some(CHECKING_SAVE_OUTCOME.to_string()),
            SaveState::Reconciling { .. } => Some(SAVED_DATA_CHANGED.to_string()),
            SaveState::IntegrityError { .. } => Some(SAVE_INTEGRITY_ERROR.to_string()),
            SaveState::Idle | SaveState::Saving { .. } => None,
        });
    let recovery_action = match model.session.save_state {
        SaveState::RetryRequired { .. } if model.session.active_attempt.is_none() => {
            Some(RecoveryAction::RetrySave)
        }
        SaveState::CheckingOutcome { .. } if model.session.active_attempt.is_none() => {
            Some(RecoveryAction::CheckSaveOutcome)
        }
        SaveState::Reconciling { .. } if model.session.active_attempt.is_none() => {
            Some(RecoveryAction::ReloadModel)
        }
        SaveState::IntegrityError { .. } => Some(RecoveryAction::ReloadModel),
        SaveState::Idle
        | SaveState::Saving { .. }
        | SaveState::RetryRequired { .. }
        | SaveState::CheckingOutcome { .. }
        | SaveState::Reconciling { .. } => None,
    };
    let can_cancel_save = matches!(model.session.save_state, SaveState::RetryRequired { .. })
        && model.session.active_attempt.is_none()
        && model
            .session
            .pending_retry
            .as_ref()
            .is_some_and(|operation| operation.staging == SaveStaging::Staged);

    ViewModel {
        screen,
        nav: screen.nav_tab(),
        // Reflect local changes committed since the last sync report — notably
        // before the first sync, where pending_sync is still 0 (F3).
        pending: model
            .session
            .pending_sync
            .max(if model.session.unsynced_local { 1 } else { 0 }),
        sync_blocked: !model.disputes.is_empty(),
        syncing: model.session.syncing,
        setup: BackendSetupVm {
            backend: model.session.setup_backend.clone(),
            remote_url: model.session.setup_remote_url.clone(),
            secret: model.session.setup_secret.clone(),
            passphrase: model.session.setup_passphrase.clone(),
            error: model.session.setup_error.clone(),
            busy: model.session.setup_busy,
        },
        error: model.session.error.clone(),
        import_error: model.session.import_error.clone(),
        import_preview: model.session.pending_import.as_ref().map(|pending| {
            let involved = pending.export.involved();
            let rows = pending
                .export
                .people
                .iter()
                .enumerate()
                .map(|(i, csv_name)| {
                    let member_id = pending.mapping.get(i).copied().flatten();
                    let member_name = member_id
                        .map(|id| model.member_name(id))
                        .unwrap_or_default();
                    ImportMapRowVm {
                        column: i + 1,
                        csv_name: csv_name.clone(),
                        involved: involved.get(i).copied().unwrap_or(true),
                        member_id,
                        assigned: member_id.is_some(),
                        member_name,
                    }
                })
                .collect();
            ImportPreviewVm {
                group_id: pending.group_id,
                expense_count: pending.export.rows.len(),
                currency: pending
                    .export
                    .rows
                    .first()
                    .map(|row| row.currency.clone())
                    .unwrap_or_default(),
                editing_row: pending.editing_row,
                rows,
            }
        }),
        load_error: model.session.load_error.clone(),
        sync_error: model.session.sync_error.clone(),
        group_load_error: model.session.failed_group.map(|group_id| {
            let name = model
                .groups
                .iter()
                .find(|group| group.id == group_id)
                .map(|group| group.display_name.as_str())
                .unwrap_or("Unknown group");
            GroupLoadErrorVm {
                group_id,
                message: format!("Couldn't open {name}. Try again."),
            }
        }),
        loading_group: model.session.pending_group.is_some(),
        save_state: model.session.save_state,
        save_attempt_id: model.session.active_attempt.map(|attempt| attempt.id),
        recovery_message,
        recovery_action,
        can_cancel_save,
        selected_member,
        selected_member_name,
        identity_save_pending: identity_save_unresolved(model),
        groups,
        members,
        group_new,
        group_settings,
        management_operation,
        management_outcome: model.session.management_outcome.clone(),
        selection_save_error: model.session.selection_save_error.clone(),
        remove_rejection: model.session.remove_rejection.clone(),
        group_chooser_label,
        group_settings_label,
        groups_sheet_title: "Groups".to_string(),
        loading_group_label: "Loading group…".to_string(),
        retry_group_load_label: "Retry group load".to_string(),
        group,
        editor: build_editor(model),
        draft_open,
        disputes,
        dispute_review,
        dispute_return_screen: model.session.dispute_return_screen,
        settle: build_settle(model),
        settlement_plan_requested: model.session.settlement_plans_group.is_some()
            && model.session.settlement_plans_group == model.session.current_group,
        settlement_plans: build_settlement_plans(model),
        settlement_plan_errors: build_settlement_plan_errors(model),
        activity: located_activity
            .into_iter()
            .map(|entry| entry.row)
            .collect(),
    }
}

#[cfg(test)]
#[cfg(test)]
mod fx_view_tests {
    use super::*;
    use crate::domain::{Group, Member, Ratio, Split, SplitKind, SplitMode};
    use crate::{FxRateTable, Model};
    use bigdecimal::BigDecimal;
    use num_bigint::BigInt;
    use std::collections::BTreeMap;
    use std::str::FromStr;

    /// A group where Ana paid CHF 100 (rated to EUR 95.20) for both, and
    /// USD 40 (unrated) for both. Home currency EUR.
    fn model_with_foreign_balances() -> (Model, Group, Uuid, Uuid) {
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
        let rated = Expense {
            id: Uuid::new_v4(),
            group_id,
            description: "Dinner".to_string(),
            paid_by: ana,
            currency: "CHF".to_string(),
            datetime: chrono::Utc::now(),
            money: crate::domain::MoneySplit {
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
        let mut usd = rated.clone();
        usd.id = Uuid::new_v4();
        usd.currency = "USD".to_string();
        usd.money.amount = BigDecimal::from_str("40").unwrap();
        usd.money.exchange_rate = None;
        usd.money.converted_amount = None;
        usd.money.converted_currency = None;
        let mut model = Model::default();
        model.groups.push(group.clone());
        model.expenses.push(rated);
        model.expenses.push(usd);
        (model, group, ana, bo)
    }

    fn usd_table(model: &mut Model) {
        model.session.fx_rates.insert(
            "USD".to_string(),
            FxRateTable {
                date: "2026-12-28".to_string(),
                rates: BTreeMap::from([("EUR".to_string(), BigDecimal::from_str("0.92").unwrap())]),
            },
        );
    }

    #[test]
    fn one_entry_per_person_lists_all_nonzero_currencies() {
        let (model, group, ana, bo) = model_with_foreign_balances();
        let rows = balance_rows(&model, &group, "EUR");
        assert_eq!(rows.len(), 2, "one entry per person");
        let ana_row = rows.iter().find(|row| row.member_id == ana).unwrap();
        // Ana: +47.60 EUR (rated) and +20.00 USD (unrated), home first.
        let texts: Vec<&str> = ana_row
            .amounts
            .iter()
            .map(|amount| amount.amount_text.as_str())
            .collect();
        assert_eq!(texts, vec!["+47.60 EUR", "+20.00 USD"]);
        let bo_row = rows.iter().find(|row| row.member_id == bo).unwrap();
        let texts: Vec<&str> = bo_row
            .amounts
            .iter()
            .map(|amount| amount.amount_text.as_str())
            .collect();
        assert_eq!(texts, vec!["-47.60 EUR", "-20.00 USD"]);
    }

    #[test]
    fn estimated_total_line_appears_only_with_foreign_balances_and_rates() {
        let (mut model, group, ana, bo) = model_with_foreign_balances();
        // No rates cached: no estimated lines anywhere.
        let rows = balance_rows(&model, &group, "EUR");
        assert!(rows.iter().all(|row| row.estimated_total.is_none()));

        usd_table(&mut model);
        let rows = balance_rows(&model, &group, "EUR");
        let ana_row = rows.iter().find(|row| row.member_id == ana).unwrap();
        // Ana: 47.60 EUR + 20 USD × 0.92 = 66.00 EUR.
        assert_eq!(ana_row.estimated_total.as_deref(), Some("~ 66.00 EUR"));
        let bo_row = rows.iter().find(|row| row.member_id == bo).unwrap();
        assert_eq!(bo_row.estimated_total.as_deref(), Some("~ -66.00 EUR"));
    }

    #[test]
    fn settled_person_gets_one_neutral_home_line_and_no_estimate() {
        let (mut model, group, ana, _bo) = model_with_foreign_balances();
        // Settle everything with same-currency payments so both are at zero.
        let group_id = group.id;
        let bo = model
            .groups
            .iter()
            .find(|g| g.id == group_id)
            .unwrap()
            .members
            .iter()
            .find(|m| m.id != ana)
            .unwrap()
            .id;
        for (currency, amount) in [("EUR", "47.6"), ("USD", "20")] {
            model
                .settlements
                .push(crate::domain::Settlement::same_currency(
                    Uuid::new_v4(),
                    group_id,
                    bo,
                    ana,
                    BigDecimal::from_str(amount).unwrap(),
                    currency.to_string(),
                    chrono::Utc::now(),
                ));
        }
        usd_table(&mut model);
        let rows = balance_rows(&model, &group, "EUR");
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row.amounts.len(), 1);
            assert_eq!(row.amounts[0].amount_text, "0.00 EUR");
            assert_eq!(row.amounts[0].direction, BalanceDirection::Neutral);
            assert_eq!(row.estimated_total, None);
        }
    }

    #[test]
    fn header_lists_every_nonzero_currency_home_first() {
        let (mut model, group, ana, bo) = model_with_foreign_balances();
        // Home derives from the first expense's tracking currency (EUR).
        let home = crate::validation::group_currency(&model, group.id);
        assert_eq!(home, "EUR");
        model.session.identities.insert(group.id, ana);
        let vm = header(&model, &group, &home, false);
        // Ana: +47.60 EUR (rated) and +20.00 USD (unrated), home first (D11).
        let texts: Vec<&str> = vm.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["You are owed 47.60 EUR", "You are owed 20.00 USD"]
        );
        let directions: Vec<BalanceDirection> =
            vm.lines.iter().map(|line| line.direction).collect();
        assert_eq!(
            directions,
            vec![BalanceDirection::Positive, BalanceDirection::Positive]
        );
        assert_eq!(vm.kind, HeaderKind::Owed);
        assert_eq!(vm.text, "You are owed 47.60 EUR");

        model.session.identities.insert(group.id, bo);
        let vm = header(&model, &group, &home, false);
        assert_eq!(vm.kind, HeaderKind::Owe);
        let texts: Vec<&str> = vm.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, vec!["You owe 47.60 EUR", "You owe 20.00 USD"]);
    }
}
