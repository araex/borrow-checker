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
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::{
    Dispute, EventEnvelope, Expense, ExpenseDraft, Group, Member, NavTab, Ratio, Screen,
    SplitChoiceRow, SplitKind, SplitMode,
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

/// The viewer's personal result on one expense row (row 05, design A).
/// Direction lives in `kind`; the shell maps it to a color. Neutral kinds
/// carry an empty `amount` and render as a single muted label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PositionKind {
    /// Viewer paid and (tracking total − own share) is positive.
    Lent,
    /// Another payer and the viewer's exact share is positive.
    Owe,
    /// Another payer and the viewer is absent from the split.
    NotInvolved,
    /// Involved with an exact zero net effect (e.g. paid solely for oneself).
    NoNetChange,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionVm {
    pub kind: PositionKind,
    /// Display label: "You lent", "You owe", "Not involved", "No net change".
    pub label: String,
    /// Display amount with currency, e.g. "9.00 EUR" or "<0.01 EUR" for an
    /// exact positive share that rounds to zero cents. Empty for neutral kinds.
    pub amount: String,
    /// Spoken form of `amount` for the accessible label ("less than 0.01 EUR"
    /// instead of "<0.01 EUR"). Empty when `amount` is empty.
    pub amount_spoken: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExpenseRowVm {
    pub id: Uuid,
    pub month_text: String,
    pub date_text: String,
    pub description: String,
    /// "Ana paid 18.00 EUR" — always the original payment and currency.
    pub paid_text: String,
    /// "Tracked as 95.20 EUR" when a manual conversion is saved, else empty.
    pub tracked_text: String,
    /// The viewer's personal result. None when no identity is selected.
    pub position: Option<PositionVm>,
    /// Complete, untruncated accessible name for the row button.
    pub accessible_label: String,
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
    /// with no non-zero balance gets a single muted "Settled" line
    /// (fx-multi-currency design D4, per-person layout). The selected
    /// identity's row reads "You (name)".
    pub amounts: Vec<BalanceAmountVm>,
    /// Estimated total in the home currency when this person holds balances
    /// outside it and the daily rates are cached ("66.00 EUR"). None when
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
    /// Recorded payments of this group (the Recorded section), newest first.
    /// The same settlement entries stay in `activity`.
    #[serde(default)]
    pub recorded_payments: Vec<RecordedPaymentVm>,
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
    /// Member pills for the expense form, mirroring the active choice's
    /// inclusion. Equal mode renders them as inline toggles; advanced choices
    /// render the summary card instead. `valid` and `impact` carry stale-member
    /// state independently of `checked`.
    pub split_pills: Vec<ParticipantVm>,
    pub custom_shares: Vec<CustomShareVm>,
    /// The split screen's active-choice rows: inclusion, raw input, computed
    /// share, inline error and stale-member state.
    #[serde(default)]
    pub split_rows: Vec<SplitRowVm>,
    #[serde(default)]
    pub custom_hint: String,
    pub each_text: String,
    pub assigned_text: String,
    pub remainder_text: String,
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
    /// The split screen's pinned two-line result (membership impacts take
    /// precedence over the evaluation copy).
    #[serde(default)]
    pub footer_title: String,
    #[serde(default)]
    pub footer_detail: String,
    #[serde(default)]
    pub footer_ok: bool,
    /// The expense form's advanced-choice summary card.
    #[serde(default)]
    pub form_summary_title: String,
    #[serde(default)]
    pub form_summary_detail: String,
    /// Whether the split screen shows the "Split leftover equally" switch
    /// (any advanced choice) and its state (Remainder = on).
    #[serde(default)]
    pub switch_visible: bool,
    #[serde(default)]
    pub switch_on: bool,
    /// The choice the Custom tab opens from Equal ("remainder" / "custom").
    #[serde(default)]
    pub custom_tab_target: String,
    /// "Restored your earlier selection for this split." after a restore that
    /// changed the selection; empty otherwise.
    #[serde(default)]
    pub transition_notice: String,
    /// The formatted total for the split screen header ("Set amount" when the
    /// amount is missing or invalid).
    #[serde(default)]
    pub context_total: String,
    /// Included rows in the active choice (drives the empty-selection warning,
    /// decoupled from the other save blockers).
    #[serde(default)]
    pub selection_count: usize,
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

/// The record-payment sheet: ONE payment bound to a single reviewed
/// transfer, in an explicit obligation currency. Parties are fixed at open.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettleVm {
    pub payer_name: String,
    pub payer_initial: String,
    pub payer_color_index: u8,
    pub receiver_name: String,
    pub receiver_initial: String,
    pub receiver_color_index: u8,
    /// Direction copy relative to the selected identity ("Bo owes you",
    /// "You owe Cleo", or "Bo owes Cleo" for third-party/no identity).
    pub direction_text: String,
    /// The obligation currency this payment settles in.
    pub currency: String,
    /// The open obligation captured at open, formatted with the currency
    /// code (e.g. "6.00 USD").
    pub open_amount_text: String,
    /// The draft's amount input (raw text, decimal separator normalized).
    pub amount_text: String,
    /// Live remaining (open − amount), formatted with the currency code.
    pub remaining_text: String,
    pub error: Option<String>,
    pub blocked: bool,
}

/// One transfer in a proposed settlement plan, with display names resolved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedTransferVm {
    pub from: Uuid,
    pub to: Uuid,
    /// Raw cents so the shell never parses formatted strings back.
    pub amount_cents: i64,
    pub from_name: String,
    pub to_name: String,
    /// Formatted amount, e.g. "6.00".
    pub amount_text: String,
    pub currency: String,
    /// Direction copy relative to the selected identity ("Bo owes you",
    /// "You owe Cleo", or "Bo owes Cleo" for third-party/no identity).
    pub direction_text: String,
    /// 1 when the transfer pays the viewer, -1 when the viewer pays, 0
    /// otherwise (including no selected identity).
    pub direction: i32,
    /// Avatar of the counterparty when the transfer involves the viewer,
    /// otherwise of the payer.
    pub avatar_initial: String,
    pub avatar_color_index: u8,
    pub accessible_label: String,
}

/// One recorded payment in the Balances tab's Recorded section, built from
/// the same settlement-activity path as the activity feed (historical
/// CausalIndex names, newest first).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedPaymentVm {
    pub payer_name: String,
    pub receiver_name: String,
    /// The obligation amount actually paid, formatted like the activity
    /// line's amount (e.g. "6.00"); the currency lives in `currency`.
    pub amount_text: String,
    pub currency: String,
    pub accessible_label: String,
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

/// One-letter avatar initial: the first character of the name, uppercased.
fn avatar_initial(name: &str) -> String {
    name.chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default()
}

/// Direction copy and sign for a transfer relative to the selected identity:
/// incoming ("{from} owes you", 1) when the viewer receives, outgoing ("You
/// owe {to}", -1) when the viewer pays, and third-party ("{from} owes {to}",
/// 0) otherwise — including when no identity is selected.
fn transfer_direction(
    viewer: Option<Uuid>,
    from: Uuid,
    to: Uuid,
    from_name: &str,
    to_name: &str,
) -> (String, i32) {
    if viewer == Some(to) {
        (format!("{from_name} owes you"), 1)
    } else if viewer == Some(from) {
        (format!("You owe {to_name}"), -1)
    } else {
        (format!("{from_name} owes {to_name}"), 0)
    }
}

/// The avatar person for a transfer: the counterparty (the other party) when
/// the transfer involves the viewer, otherwise the payer.
fn transfer_avatar(viewer: Option<Uuid>, from: Uuid, to: Uuid) -> Uuid {
    match viewer {
        Some(viewer) if viewer == from => to,
        Some(viewer) if viewer == to => from,
        _ => from,
    }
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

/// The number-only half of `plain_amount`: the same half-even payment-unit
/// rounding without the currency code, for VMs that carry the currency in
/// their own field (e.g. RecordedPaymentVm).
fn plain_amount_number(amount: &BigDecimal) -> String {
    let (cents, _) = accounting::round_half_even_rational(&accounting::exact_decimal(amount), 2);
    accounting::format_cents_bigint(&cents)
}

fn approximate_amount(amount: &accounting::Exact, currency: &str) -> String {
    accounting::format_rational_display(amount, currency).0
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
    /// The recorded payment behind a "settled" row, when this entry is a
    /// SettlementRecorded event (None for every other verb). Built here so
    /// the Recorded section resolves names through the same causal context
    /// as the activity feed.
    payment: Option<RecordedPaymentVm>,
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
        let mut payment: Option<RecordedPaymentVm> = None;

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
            crate::domain::DomainEvent::SettlementRecorded { settlement } => {
                let payer_name = name(settlement.from);
                let receiver_name = name(settlement.to);
                let amount_text = plain_amount_number(&settlement.obligation_amount);
                let currency = settlement.obligation_currency.clone();
                payment = Some(RecordedPaymentVm {
                    payer_name: payer_name.clone(),
                    receiver_name: receiver_name.clone(),
                    amount_text: amount_text.clone(),
                    currency: currency.clone(),
                    accessible_label: format!(
                        "{payer_name} paid {receiver_name} {amount_text} {currency}"
                    ),
                });
                (
                    "settled",
                    format!(
                        "{payer_name} paid {receiver_name}, {}",
                        plain_amount(
                            &settlement.obligation_amount,
                            &settlement.obligation_currency
                        )
                    ),
                )
            }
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
            payment,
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

/// Format a positive exact share for the position amount. An exact positive
/// value that rounds to zero cents displays as "<0.01 CUR" (spoken "less than
/// 0.01 CUR"); ordinary values use the standard ties-to-even display.
fn position_amount(exact: &accounting::Exact, currency: &str) -> (String, String) {
    let (cents, _) = accounting::round_half_even_rational(exact, 2);
    if cents == BigInt::from(0) && exact.numer() != &BigInt::from(0) {
        (
            format!("<0.01 {currency}"),
            format!("less than 0.01 {currency}"),
        )
    } else {
        let text = accounting::format_rational_display(exact, currency).0;
        (text.clone(), text)
    }
}

fn expense_row(model: &Model, group_id: Uuid, expense: &Expense) -> ExpenseRowVm {
    let payer_name = name_of(model, expense.paid_by);
    let original_total = plain_amount(&expense.money.amount, &expense.currency);
    let paid_text = format!("{payer_name} paid {original_total}");
    let tracked_text = if expense.is_rated() {
        let tracked = plain_amount(expense.tracking_amount(), expense.tracking_currency());
        format!("Tracked as {tracked}")
    } else {
        String::new()
    };
    let split_mode_label = match expense.money.split_mode {
        SplitMode::Equal => "Split equally",
        SplitMode::Custom => "Split custom",
        SplitMode::Remainder => "Split remainder",
    };

    // Row 05 share semantics: evaluate the payer first, since the payer can be
    // outside the split. All arithmetic is in the tracking currency — the
    // converted amount when rated, else the original (fx-multi-currency §4.1).
    let position = model.selected_identity(group_id).map(|viewer| {
        let tracking_total = accounting::exact_decimal(expense.tracking_amount());
        let own_share = accounting::share_of(expense, viewer);
        let currency = expense.tracking_currency();
        if expense.paid_by == viewer {
            let net = tracking_total - own_share;
            if net > exact_zero() {
                let (amount, amount_spoken) = position_amount(&net, currency);
                PositionVm {
                    kind: PositionKind::Lent,
                    label: "You lent".into(),
                    amount,
                    amount_spoken,
                }
            } else {
                // Paid solely for oneself (or closer to zero than exact):
                // involved with no net effect on the group.
                PositionVm {
                    kind: PositionKind::NoNetChange,
                    label: "No net change".into(),
                    amount: String::new(),
                    amount_spoken: String::new(),
                }
            }
        } else if own_share > exact_zero() {
            let (amount, amount_spoken) = position_amount(&own_share, currency);
            PositionVm {
                kind: PositionKind::Owe,
                label: "You owe".into(),
                amount,
                amount_spoken,
            }
        } else {
            // Non-payer outside the split owes exact zero.
            PositionVm {
                kind: PositionKind::NotInvolved,
                label: "Not involved".into(),
                amount: String::new(),
                amount_spoken: String::new(),
            }
        }
    });

    // One complete, untruncated accessible name: full date with year, full
    // description, payer, original total, conversion when present, split mode
    // and the applicable personal result. Missing identity omits the result.
    let date_full = expense.datetime.format("%B %-d, %Y").to_string();
    let mut accessible_label = format!(
        "Edit {}. {}. {}. {}",
        expense.description, date_full, paid_text, split_mode_label
    );
    if !tracked_text.is_empty() {
        accessible_label = format!("{accessible_label}. {tracked_text}");
    }
    if let Some(ref pos) = position {
        if pos.amount_spoken.is_empty() {
            accessible_label = format!("{accessible_label}. {}.", pos.label);
        } else {
            accessible_label = format!("{accessible_label}. {} {}.", pos.label, pos.amount_spoken);
        }
    } else {
        accessible_label = format!("{accessible_label}.");
    }

    ExpenseRowVm {
        id: expense.id,
        month_text: expense.datetime.format("%B %Y").to_string(),
        date_text: expense.datetime.format("%-d").to_string(),
        description: expense.description.clone(),
        paid_text,
        tracked_text,
        position,
        accessible_label,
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
                // Fully settled: one muted "Settled" line so every person
                // still gets an entry, as before.
                amounts.push(BalanceAmountVm {
                    amount_text: "Settled".to_string(),
                    direction: BalanceDirection::Neutral,
                });
            }
            let estimated_total = if has_foreign {
                estimated_total_for(model, &exact, member_id, home)
            } else {
                None
            };
            let name = name_of(model, member_id);
            // The selected identity's row reads "You (name)"; the avatar
            // color still derives from the plain name.
            let display_name = if model.selected_identity(group.id) == Some(member_id) {
                format!("You ({name})")
            } else {
                name.clone()
            };
            BalanceRowVm {
                member_id,
                color_index: avatar_color_index(&name),
                name: display_name,
                amounts,
                estimated_total,
            }
        })
        .collect()
}

/// One person's balances across all currencies converted into the home
/// currency at the cached daily rates, rounded once half-even — an
/// estimate, because only the daily rate is used, never historic rates
/// (fx-multi-currency design D5). None when any needed rate is not
/// cached (offline / not yet loaded).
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
    Some(accounting::format_display(&rounded, home).0)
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
        // Newest first: the activity order is already reversed. Historical
        // names come from the same causal context as the activity rows.
        recorded_payments: activity
            .iter()
            .filter(|entry| entry.group_id == group.id)
            .filter_map(|entry| entry.payment.clone())
            .collect(),
        fx_rates_date,
        fx_rates_note,
        fx_rates_note_error,
    }
}

/// How one row of the active split choice participates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Excluded,
    EqualShare,
    Auto,
    Fixed,
    Fraction,
}

/// One row of the split screen's active choice: explicit inclusion, the raw
/// input (suspended while unchecked), the computed share and any inline error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitRowVm {
    pub member_id: Uuid,
    pub name: String,
    pub color_index: u8,
    pub included: bool,
    /// Computed share under the name (advanced choices) or the read-only
    /// equal amount (Equal); "Excluded" when the row is unchecked.
    pub computed_text: String,
    /// Raw input text; kept while unchecked so rechecking restores it.
    pub input: String,
    /// Whether the row renders an editable share field (advanced, included,
    /// not stale).
    pub input_visible: bool,
    /// Visible field label ("Amount" / "Share"); empty for Equal rows.
    pub field_label: String,
    /// Field placeholder ("Auto" / "e.g. 1/2"); empty when none.
    pub placeholder: String,
    /// Inline field error.
    pub error_text: String,
    /// False when the member is no longer in the group.
    pub valid: bool,
    #[serde(default)]
    pub impact: Option<String>,
    #[serde(default)]
    pub remove_label: String,
    /// "Previous share · 30.00 EUR" for a stale row when computable.
    #[serde(default)]
    pub previous_share_text: String,
    pub accessible_label: String,
}

struct EvaluatedRow {
    kind: RowKind,
    computed: String,
    error: String,
}

/// The reviewed split evaluation's outcome for the active choice.
struct SplitEvaluation {
    rows: Vec<EvaluatedRow>,
    /// Fully valid: selection, fields, amount and allocation math all pass.
    ok: bool,
    footer_title: String,
    footer_detail: String,
    /// Advanced-choice form summary (empty in Equal mode).
    form_title: String,
    form_detail: String,
    /// Equal-mode per-person preview line.
    each_text: String,
    assigned_text: String,
    /// Fields + amount + math valid, independent of participant selection.
    preview_valid: bool,
    /// Exact allocated amount equals the exact total.
    assigned_ok: bool,
    equal_preview_visible: bool,
    selection_count: usize,
}

fn count_text(n: usize) -> String {
    if n == 1 {
        "1 person".to_string()
    } else {
        format!("{n} people")
    }
}

/// The reviewed split evaluation (the prototype's `evaluate`): classify each
/// row of the active choice, then derive the pinned two-line result and the
/// form summary from exact arithmetic — never from rounded previews.
/// Membership impacts are handled by the caller and take precedence over this
/// footer. `rows` are the active choice's rows in display order.
fn evaluate_split(
    mode: SplitMode,
    rows: &[SplitChoiceRow],
    name_of: &dyn Fn(Uuid) -> String,
    total: Option<accounting::Exact>,
    currency: &str,
) -> SplitEvaluation {
    let mut evaluated: Vec<EvaluatedRow> = rows
        .iter()
        .map(|_| EvaluatedRow {
            kind: RowKind::Excluded,
            computed: String::new(),
            error: String::new(),
        })
        .collect();
    let mut fixed_sum = exact_zero();
    let mut autos: Vec<usize> = Vec::new();
    let mut ratios: Vec<(usize, BigInt, BigInt)> = Vec::new();
    // Exact ratio sum accumulator (numerator/denominator, unreduced).
    let mut ratio_num = BigInt::from(0);
    let mut ratio_den = BigInt::from(1);
    let mut selection_count = 0usize;

    for (index, row) in rows.iter().enumerate() {
        if !row.included {
            continue;
        }
        selection_count += 1;
        let text = row.input.trim();
        if mode == SplitMode::Equal {
            evaluated[index].kind = RowKind::EqualShare;
            autos.push(index);
            continue;
        }
        if text.is_empty() {
            if mode == SplitMode::Remainder {
                evaluated[index].kind = RowKind::Auto;
                autos.push(index);
            } else {
                evaluated[index].error =
                    format!("Enter a share or uncheck {}.", name_of(row.member_id));
            }
            continue;
        }
        // A newly typed zero on a checked row is never a silent exclusion.
        if validation::is_zero_amount(text) {
            evaluated[index].error = format!("Uncheck {} to exclude them.", name_of(row.member_id));
            continue;
        }
        match validation::parse_share_input(text, currency) {
            Ok(Some(SplitKind::Ratio(ratio))) => {
                if mode == SplitMode::Custom {
                    ratio_num = ratio_num * &ratio.denominator + &ratio.numerator * &ratio_den;
                    ratio_den *= &ratio.denominator;
                    ratios.push((index, ratio.numerator.clone(), ratio.denominator.clone()));
                    evaluated[index].kind = RowKind::Fraction;
                } else {
                    evaluated[index].error = format!(
                        "'{text}' is a ratio — enter a fixed amount or leave blank to share the remainder."
                    );
                }
            }
            Ok(Some(SplitKind::Fixed(amount))) => {
                let exact = accounting::exact_decimal(&amount);
                fixed_sum += exact.clone();
                evaluated[index].kind = RowKind::Fixed;
                evaluated[index].computed = approximate_amount(&exact, currency);
            }
            Ok(None) => {}
            Err(message) => {
                evaluated[index].error = message;
            }
        }
    }

    let fields_ok = evaluated.iter().all(|row| row.error.is_empty());
    let first_error = evaluated.iter().position(|row| !row.error.is_empty());
    let amount_ok = total.is_some();

    // Exact allocated amount, independent of preview validity.
    let allocated = match &total {
        Some(t) => {
            let remainder = t - &fixed_sum;
            let mut allocated = fixed_sum.clone();
            if !autos.is_empty() && remainder > exact_zero() {
                allocated += remainder.clone();
            }
            if remainder >= exact_zero() {
                for (_, numerator, denominator) in &ratios {
                    allocated +=
                        &remainder * accounting::Exact::new(numerator.clone(), denominator.clone());
                }
            }
            allocated
        }
        None => exact_zero(),
    };
    let assigned_ok = amount_ok && allocated == total.clone().unwrap_or_else(exact_zero);
    let assigned_text = match &total {
        Some(t) => format!(
            "{} of {} {}",
            approximate_amount(&allocated, currency),
            approximate_amount(t, currency),
            if assigned_ok { "✓" } else { "✗" }
        ),
        None => "— of —".to_string(),
    };

    let footer_title;
    let mut footer_detail = String::new();
    let mut ok = false;
    let mut math_ok = false;
    let mut each_text = String::new();
    let mut equal_preview_visible = false;

    if selection_count == 0 {
        footer_title = "Select at least one person.".to_string();
        // Equal math is valid by construction once the amount parses;
        // an empty advanced choice has nothing to mis-allocate.
        math_ok = mode == SplitMode::Equal || (fixed_sum == exact_zero() && ratios.is_empty());
    } else if let Some(index) = first_error {
        footer_title = format!("Check {}'s share", name_of(rows[index].member_id));
        footer_detail = evaluated[index].error.clone();
    } else if total.is_none() {
        footer_title = "Enter an expense amount".to_string();
        footer_detail = "Return to the expense to set a positive total.".to_string();
    } else {
        let t = total.clone().unwrap_or_else(exact_zero);
        let remainder = &t - &fixed_sum;
        if remainder < exact_zero() {
            footer_title = format!("{} over", approximate_amount(&-&remainder, currency));
            footer_detail = format!(
                "Reduce the fixed amounts to fit {}.",
                approximate_amount(&t, currency)
            );
        } else if remainder == exact_zero() && (!autos.is_empty() || !ratios.is_empty()) {
            footer_title = "Nothing left to share".to_string();
            footer_detail = "Reduce a fixed amount or exclude the others.".to_string();
        } else if !autos.is_empty() {
            let each =
                &remainder / accounting::Exact::from_integer(BigInt::from(autos.len() as u64));
            let each_display = approximate_amount(&each, currency);
            for &index in &autos {
                evaluated[index].computed = each_display.clone();
            }
            ok = true;
            math_ok = true;
            if mode == SplitMode::Equal {
                footer_title = format!("{each_display} each");
                footer_detail = format!("{} included", count_text(selection_count));
                each_text = format!("{each_display} each");
                equal_preview_visible = true;
            } else {
                footer_title = format!(
                    "{}{}",
                    approximate_amount(&remainder, currency),
                    if fixed_sum > exact_zero() {
                        " left after fixed shares"
                    } else {
                        " shared equally"
                    }
                );
                footer_detail = if autos.len() == 1 {
                    format!("{} · {}", name_of(rows[autos[0]].member_id), each_display)
                } else {
                    format!("{} · {} each", count_text(autos.len()), each_display)
                };
            }
        } else if !ratios.is_empty() {
            for (index, numerator, denominator) in &ratios {
                let share =
                    &remainder * accounting::Exact::new(numerator.clone(), denominator.clone());
                evaluated[*index].computed = approximate_amount(&share, currency);
            }
            if ratio_num != ratio_den {
                let diff = if ratio_num > ratio_den {
                    &ratio_num - &ratio_den
                } else {
                    &ratio_den - &ratio_num
                };
                let discrepancy = &remainder * accounting::Exact::new(diff, ratio_den.clone());
                // Sub-cent discrepancies must not display as zero success.
                let delta =
                    if discrepancy <= accounting::Exact::new(BigInt::from(1), BigInt::from(200)) {
                        format!("<0.01 {currency}")
                    } else {
                        approximate_amount(&discrepancy, currency)
                    };
                footer_title = format!(
                    "{}{}",
                    delta,
                    if ratio_num > ratio_den {
                        " over"
                    } else {
                        " unassigned"
                    }
                );
                footer_detail = format!(
                    "Fractions of {} must add up to 1.",
                    approximate_amount(&remainder, currency)
                );
            } else {
                ok = true;
                math_ok = true;
                footer_title = "Fully assigned".to_string();
                footer_detail = format!(
                    "{} across {}",
                    approximate_amount(&t, currency),
                    count_text(selection_count)
                );
            }
        } else if remainder > exact_zero() {
            footer_title = format!("{} unassigned", approximate_amount(&remainder, currency));
            footer_detail = if mode == SplitMode::Remainder {
                "Clear a field to split the rest automatically.".to_string()
            } else {
                "Increase a share or include someone else.".to_string()
            };
        } else {
            ok = true;
            math_ok = true;
            footer_title = "Fully assigned".to_string();
            footer_detail = format!(
                "{} across {}",
                approximate_amount(&t, currency),
                count_text(selection_count)
            );
        }
    }

    // Advanced-choice form summary: "N people · Fully assigned" plus up to
    // three "Name amount" parts and the remaining count.
    let (form_title, form_detail) = if mode == SplitMode::Equal {
        (String::new(), String::new())
    } else if ok {
        let currency_suffix = format!(" {currency}");
        let parts: Vec<String> = rows
            .iter()
            .zip(evaluated.iter())
            .filter(|(row, evaluated)| row.included && !evaluated.computed.is_empty())
            .map(|(row, evaluated)| {
                format!(
                    "{} {}",
                    name_of(row.member_id),
                    evaluated
                        .computed
                        .strip_suffix(&currency_suffix)
                        .unwrap_or(&evaluated.computed)
                )
            })
            .collect();
        let shown = parts
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ");
        let more = if parts.len() > 3 {
            format!(" · +{} more", parts.len() - 3)
        } else {
            String::new()
        };
        (
            format!("{} · Fully assigned", count_text(selection_count)),
            format!("{shown}{currency_suffix}{more}"),
        )
    } else {
        (
            footer_title.clone(),
            if footer_detail.is_empty() {
                "Edit split".to_string()
            } else {
                footer_detail.clone()
            },
        )
    };

    SplitEvaluation {
        rows: evaluated,
        ok,
        footer_title,
        footer_detail,
        form_title,
        form_detail,
        each_text,
        assigned_text,
        preview_valid: fields_ok && amount_ok && math_ok,
        assigned_ok,
        equal_preview_visible,
        selection_count,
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

    // Equal choice rows (memory-aware; legacy drafts decode from split_among).
    let equal_memory: Vec<SplitChoiceRow> = match &draft.split_choices {
        Some(choices) => choices.rows(SplitMode::Equal).clone().unwrap_or_default(),
        None => draft
            .split_among
            .iter()
            .map(|id| SplitChoiceRow {
                member_id: *id,
                included: true,
                input: String::new(),
            })
            .collect(),
    };
    let mut equal_ids = participants.clone();
    for row in &equal_memory {
        if !equal_ids.contains(&row.member_id) {
            equal_ids.push(row.member_id);
        }
    }
    let equal_participants = equal_ids
        .iter()
        .map(|id| {
            let checked = equal_memory
                .iter()
                .find(|row| row.member_id == *id)
                .map(|row| row.included)
                .unwrap_or(false);
            participant(*id, checked, DraftImpactField::EqualSelection)
        })
        .collect::<Vec<_>>();

    // The legacy custom projection keeps the shell's raw-input model working;
    // when an advanced choice is active it mirrors that choice's rows.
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

    // The active choice's rows in display order: roster first, then any stale
    // memory IDs. Roster members without a memory row default to excluded.
    let mode = draft.split_mode;
    let active_memory: Vec<SplitChoiceRow> = match &draft.split_choices {
        Some(choices) => choices.rows(mode).clone().unwrap_or_default(),
        None => match mode {
            SplitMode::Equal => equal_memory.clone(),
            SplitMode::Remainder => draft
                .custom
                .iter()
                .filter(|share| !validation::is_zero_amount(&share.input))
                .map(|share| SplitChoiceRow {
                    member_id: share.member_id,
                    included: true,
                    input: share.input.clone(),
                })
                .collect(),
            SplitMode::Custom => draft
                .custom
                .iter()
                .filter(|share| !share.input.trim().is_empty())
                .map(|share| SplitChoiceRow {
                    member_id: share.member_id,
                    included: true,
                    input: share.input.clone(),
                })
                .collect(),
        },
    };
    let mut row_ids = participants.clone();
    for row in &active_memory {
        if !row_ids.contains(&row.member_id) {
            row_ids.push(row.member_id);
        }
    }
    let display_rows: Vec<SplitChoiceRow> = row_ids
        .iter()
        .map(|id| {
            active_memory
                .iter()
                .find(|row| row.member_id == *id)
                .cloned()
                .unwrap_or(SplitChoiceRow {
                    member_id: *id,
                    included: false,
                    input: String::new(),
                })
        })
        .collect();

    let total = BigDecimal::from_str(draft.amount_text.trim())
        .ok()
        .filter(|amount| *amount > 0)
        .map(|amount| accounting::exact_decimal(&amount));
    let name_lookup = |id: Uuid| name_of(model, id);
    let evaluation = evaluate_split(mode, &display_rows, &name_lookup, total, &draft.currency);

    // Membership impacts: payer plus every visited choice's rows (any
    // inclusion state) when the editor memory exists; the legacy
    // representations otherwise.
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
    match &draft.split_choices {
        Some(choices) => {
            for choice_mode in [SplitMode::Equal, SplitMode::Custom, SplitMode::Remainder] {
                if let Some(rows) = choices.rows(choice_mode) {
                    for row in rows.iter().filter(|row| invalid(row.member_id)) {
                        let field = if choice_mode == SplitMode::Equal {
                            DraftImpactField::EqualSelection
                        } else {
                            DraftImpactField::CustomShare
                        };
                        let name = name_of(model, row.member_id);
                        draft_impacts.push(DraftImpactVm {
                            field,
                            member_id: row.member_id,
                            message: impact_copy(field, &name),
                            name,
                        });
                    }
                }
            }
        }
        None => {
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
        }
    }

    // Unresolved membership takes precedence over the evaluation footer.
    let (footer_title, footer_detail, footer_ok) = if let Some(first) = draft_impacts.first() {
        match first.field {
            DraftImpactField::Payer => (first.message.clone(), String::new(), false),
            _ => (
                format!("{} left this group", first.name),
                format!(
                    "Remove {} from the split and review the shares.",
                    first.name
                ),
                false,
            ),
        }
    } else {
        (
            evaluation.footer_title.clone(),
            evaluation.footer_detail.clone(),
            evaluation.ok,
        )
    };
    let (form_summary_title, form_summary_detail) = if draft_impacts.is_empty() {
        (
            evaluation.form_title.clone(),
            evaluation.form_detail.clone(),
        )
    } else {
        (
            footer_title.clone(),
            if footer_detail.is_empty() {
                "Edit split".to_string()
            } else {
                footer_detail.clone()
            },
        )
    };

    // Save needs a valid active allocation, a participant and no unresolved
    // membership impacts; inactive choices' incomplete math never blocks.
    let can_save = draft_impacts.is_empty() && evaluation.ok;
    let save_hint = if let Some(impact) = draft_impacts.first() {
        impact.message.clone()
    } else if evaluation.selection_count == 0 {
        "Select at least one participant.".to_string()
    } else {
        String::new()
    };

    let split_rows: Vec<SplitRowVm> = display_rows
        .iter()
        .zip(evaluation.rows.iter())
        .map(|(row, evaluated)| {
            let name = name_of(model, row.member_id);
            let stale = invalid(row.member_id);
            let field = if mode == SplitMode::Equal {
                DraftImpactField::EqualSelection
            } else {
                DraftImpactField::CustomShare
            };
            let computed_text = if row.included {
                evaluated.computed.clone()
            } else {
                "Excluded".to_string()
            };
            let previous_share_text = if stale {
                if !evaluated.computed.is_empty() {
                    format!("Previous share · {}", evaluated.computed)
                } else if !row.input.trim().is_empty() {
                    format!("Previous share · {}", row.input.trim())
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            let mut accessible_label = name.clone();
            if row.included && !evaluated.computed.is_empty() {
                accessible_label.push_str(&format!(", {}", evaluated.computed));
            }
            if evaluated.kind == RowKind::Auto {
                accessible_label.push_str(", automatic share");
            }
            if !row.included {
                accessible_label.push_str(", excluded");
            }
            if !evaluated.error.is_empty() {
                accessible_label.push_str(&format!(". {}", evaluated.error));
            }
            if stale {
                accessible_label.push_str(&format!(". {}", impact_copy(field, &name)));
            }
            SplitRowVm {
                member_id: row.member_id,
                name: name.clone(),
                color_index: avatar_color_index(&name),
                included: row.included,
                computed_text,
                input: row.input.clone(),
                input_visible: mode != SplitMode::Equal && row.included && !stale,
                field_label: match mode {
                    SplitMode::Equal => String::new(),
                    SplitMode::Remainder => "Amount".to_string(),
                    SplitMode::Custom => "Share".to_string(),
                },
                placeholder: match mode {
                    SplitMode::Remainder => "Auto".to_string(),
                    SplitMode::Custom => "e.g. 1/2".to_string(),
                    SplitMode::Equal => String::new(),
                },
                error_text: evaluated.error.clone(),
                valid: !stale,
                impact: stale.then(|| impact_copy(field, &name)),
                remove_label: if stale {
                    format!("Remove {name} from the split.")
                } else {
                    String::new()
                },
                previous_share_text,
                accessible_label,
            }
        })
        .collect();

    // Pills mirror the active choice's inclusion (Equal renders them inline;
    // advanced choices render the summary card instead).
    let split_pills: Vec<ParticipantVm> = display_rows
        .iter()
        .map(|row| {
            participant(
                row.member_id,
                row.included,
                if mode == SplitMode::Equal {
                    DraftImpactField::EqualSelection
                } else {
                    DraftImpactField::CustomShare
                },
            )
        })
        .collect();

    let custom_hint = if split_rows.iter().any(|row| !row.valid) {
        "Remove stale rows and review the split before saving.".to_string()
    } else {
        match mode {
            SplitMode::Equal => "Select who shares this expense.".to_string(),
            SplitMode::Remainder => {
                "Leave a field empty for Auto or enter a fixed amount.".to_string()
            }
            SplitMode::Custom => {
                "Enter amounts or fractions like 1/2. Fractions apply after fixed amounts."
                    .to_string()
            }
        }
    };

    let custom_tab_target = match draft
        .split_choices
        .as_ref()
        .and_then(|choices| choices.last_advanced)
    {
        Some(SplitMode::Custom) => "custom".to_string(),
        _ => "remainder".to_string(),
    };
    let context_total = match BigDecimal::from_str(draft.amount_text.trim())
        .ok()
        .filter(|amount| *amount > 0)
    {
        Some(amount) => plain_amount(&amount, &draft.currency),
        None => "Set amount".to_string(),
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
            // Both advanced choices read "custom" on the form.
            SplitMode::Custom | SplitMode::Remainder => "custom",
        }
        .to_string(),
        equal_participants,
        split_pills,
        custom_shares,
        split_rows,
        custom_hint,
        each_text: evaluation.each_text.clone(),
        assigned_text: evaluation.assigned_text.clone(),
        remainder_text: if mode == SplitMode::Equal {
            String::new()
        } else {
            footer_title.clone()
        },
        preview_valid: evaluation.preview_valid,
        assigned_ok: evaluation.assigned_ok,
        equal_preview_visible: evaluation.equal_preview_visible,
        can_save,
        save_hint,
        footer_title,
        footer_detail,
        footer_ok,
        form_summary_title,
        form_summary_detail,
        switch_visible: mode != SplitMode::Equal,
        switch_on: mode == SplitMode::Remainder,
        custom_tab_target,
        transition_notice: model.session.split_transition_notice.clone(),
        context_total,
        selection_count: evaluation.selection_count,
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
    let draft = &model.session.settle;
    let current = model.session.current_group;
    let viewer = current.and_then(|group_id| model.selected_identity(group_id));
    let (payer_name, receiver_name) = match (draft.from, draft.to) {
        (Some(from), Some(to)) => (name_of(model, from), name_of(model, to)),
        _ => (String::new(), String::new()),
    };
    let (direction_text, _) = match (draft.from, draft.to) {
        (Some(from), Some(to)) => transfer_direction(viewer, from, to, &payer_name, &receiver_name),
        _ => (String::new(), 0),
    };
    let open_cents = BigInt::from(draft.open_amount_cents);
    let open_amount_text = format!(
        "{} {}",
        accounting::format_cents_bigint(&open_cents),
        draft.currency
    );
    // Live remaining (open − amount): the full open amount while the input
    // is blank or unparseable, clamped at zero on overpayment.
    let remaining_cents = match validation::parse_amount_input(&draft.amount_text) {
        Some(amount) if validation::is_whole_payment_unit(&amount) => {
            let cents = accounting::exact_decimal(&amount) * BigInt::from(100);
            let cents = cents.numer().clone();
            // Display-only clamp to [0, open]: negative or over-open input is
            // already rejected by the live error, so the remaining line never
            // shows below zero or above the open amount.
            let remaining = &open_cents - &cents;
            if remaining < BigInt::from(0) {
                BigInt::from(0)
            } else if remaining > open_cents {
                open_cents.clone()
            } else {
                remaining
            }
        }
        _ => open_cents.clone(),
    };
    let remaining_text = format!(
        "{} {}",
        accounting::format_cents_bigint(&remaining_cents),
        draft.currency
    );
    SettleVm {
        payer_initial: avatar_initial(&payer_name),
        payer_color_index: avatar_color_index(&payer_name),
        payer_name,
        receiver_initial: avatar_initial(&receiver_name),
        receiver_color_index: avatar_color_index(&receiver_name),
        receiver_name,
        direction_text,
        currency: draft.currency.clone(),
        open_amount_text,
        amount_text: draft.amount_text.clone(),
        remaining_text,
        error: draft.error.clone(),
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
    // Plans are computed from current state, so current member names are
    // correct here (unlike the activity feed's historical names).
    let viewer = model
        .session
        .current_group
        .and_then(|group_id| model.selected_identity(group_id));
    model
        .session
        .settlement_plans
        .iter()
        .map(|plan| SettlementPlanVm {
            currency: plan.currency.clone(),
            transfers: plan
                .transfers
                .iter()
                .map(|transfer| {
                    let from_name = name_of(model, transfer.from);
                    let to_name = name_of(model, transfer.to);
                    let amount_text = crate::accounting::format_cents(transfer.amount_cents);
                    let (direction_text, direction) = transfer_direction(
                        viewer,
                        transfer.from,
                        transfer.to,
                        &from_name,
                        &to_name,
                    );
                    let avatar_name =
                        name_of(model, transfer_avatar(viewer, transfer.from, transfer.to));
                    PlannedTransferVm {
                        from: transfer.from,
                        to: transfer.to,
                        amount_cents: transfer.amount_cents,
                        from_name,
                        to_name,
                        accessible_label: format!(
                            "Record payment: {direction_text} {amount_text} {}",
                            plan.currency
                        ),
                        amount_text,
                        currency: plan.currency.clone(),
                        direction_text,
                        direction,
                        avatar_initial: avatar_initial(&avatar_name),
                        avatar_color_index: avatar_color_index(&avatar_name),
                    }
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
        assert_eq!(ana_row.estimated_total.as_deref(), Some("66.00 EUR"));
        let bo_row = rows.iter().find(|row| row.member_id == bo).unwrap();
        assert_eq!(bo_row.estimated_total.as_deref(), Some("-66.00 EUR"));
    }

    #[test]
    fn settled_person_gets_one_muted_settled_line_and_no_estimate() {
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
            assert_eq!(row.amounts[0].amount_text, "Settled");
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

    #[test]
    fn selected_identity_balance_row_reads_you_with_plain_name_color() {
        let (mut model, group, ana, bo) = model_with_foreign_balances();
        model.session.identities.insert(group.id, ana);
        let rows = balance_rows(&model, &group, "EUR");
        let ana_row = rows.iter().find(|row| row.member_id == ana).unwrap();
        assert_eq!(ana_row.name, "You (Ana)");
        // The avatar color still derives from the plain name.
        assert_eq!(ana_row.color_index, avatar_color_index("Ana"));
        let bo_row = rows.iter().find(|row| row.member_id == bo).unwrap();
        assert_eq!(bo_row.name, "Bo");

        // No identity selected: plain names everywhere.
        model.session.identities.clear();
        let rows = balance_rows(&model, &group, "EUR");
        assert_eq!(
            rows.iter().find(|row| row.member_id == ana).unwrap().name,
            "Ana"
        );
    }

    /// A group with Ana, Bo and Cleo and a stored two-transfer EUR plan:
    /// Bo→Ana 10.00 and Cleo→Ana 10.00.
    fn model_with_plan() -> (Model, Group, Uuid, Uuid, Uuid) {
        let (model, group, ana, bo) = model_with_foreign_balances();
        let cleo = Uuid::new_v4();
        let mut model = model;
        let mut group = group;
        group.members.push(Member {
            id: cleo,
            display_name: "Cleo".to_string(),
            removed: false,
        });
        model.groups[0] = group.clone();
        model.session.current_group = Some(group.id);
        model.session.settlement_plans_group = Some(group.id);
        model.session.settlement_plans = vec![crate::settlement::SettlementPlan {
            currency: "EUR".to_string(),
            transfers: vec![
                crate::settlement::PlannedTransfer {
                    from: bo,
                    to: ana,
                    amount_cents: 1000,
                },
                crate::settlement::PlannedTransfer {
                    from: cleo,
                    to: ana,
                    amount_cents: 1000,
                },
            ],
            proven: true,
            input_balances: Vec::new(),
        }];
        (model, group, ana, bo, cleo)
    }

    #[test]
    fn planned_transfer_direction_and_avatar_follow_the_selected_identity() {
        let (mut model, group, ana, bo, cleo) = model_with_plan();

        // No identity selected: third-party copy, payer avatar.
        let plans = build_settlement_plans(&model);
        let transfer = &plans[0].transfers[0];
        assert_eq!(transfer.from, bo);
        assert_eq!(transfer.to, ana);
        assert_eq!(transfer.amount_cents, 1000);
        assert_eq!(transfer.direction_text, "Bo owes Ana");
        assert_eq!(transfer.direction, 0);
        assert_eq!(transfer.avatar_initial, "B");
        assert_eq!(transfer.avatar_color_index, avatar_color_index("Bo"));
        assert_eq!(
            transfer.accessible_label,
            "Record payment: Bo owes Ana 10.00 EUR"
        );

        // Viewer is the receiver: incoming copy, counterparty avatar.
        model.session.identities.insert(group.id, ana);
        let plans = build_settlement_plans(&model);
        let transfer = &plans[0].transfers[0];
        assert_eq!(transfer.direction_text, "Bo owes you");
        assert_eq!(transfer.direction, 1);
        assert_eq!(transfer.avatar_initial, "B");
        assert_eq!(
            transfer.accessible_label,
            "Record payment: Bo owes you 10.00 EUR"
        );
        let second = &plans[0].transfers[1];
        assert_eq!(second.direction_text, "Cleo owes you");
        assert_eq!(second.direction, 1);
        assert_eq!(second.avatar_initial, "C");

        // Viewer is the payer of the first transfer and a third party for
        // the second: outgoing copy with the counterparty avatar, then
        // third-party copy with the payer avatar.
        model.session.identities.insert(group.id, bo);
        let plans = build_settlement_plans(&model);
        let transfer = &plans[0].transfers[0];
        assert_eq!(transfer.direction_text, "You owe Ana");
        assert_eq!(transfer.direction, -1);
        assert_eq!(transfer.avatar_initial, "A");
        assert_eq!(transfer.avatar_color_index, avatar_color_index("Ana"));
        let second = &plans[0].transfers[1];
        assert_eq!(second.direction_text, "Cleo owes Ana");
        assert_eq!(second.direction, 0);
        assert_eq!(second.avatar_initial, "C");
        assert_eq!(second.avatar_color_index, avatar_color_index("Cleo"));

        // Viewer is the payer of the second transfer only.
        model.session.identities.insert(group.id, cleo);
        let plans = build_settlement_plans(&model);
        let first = &plans[0].transfers[0];
        assert_eq!(first.direction_text, "Bo owes Ana");
        assert_eq!(first.direction, 0);
        assert_eq!(first.avatar_initial, "B");
        let second = &plans[0].transfers[1];
        assert_eq!(second.direction_text, "You owe Ana");
        assert_eq!(second.direction, -1);
        assert_eq!(second.avatar_initial, "A");
    }
}
