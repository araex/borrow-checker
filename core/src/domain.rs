//! Domain types per `docs/spec/domain-model.md` and the coordinated
// Group-only delivery contract.
//!
//! Groups are the sole expense-sharing concept: there is no parent domain
//! Group/Ledger split and no global entity directory. Members, actors and all
//! financial records are scoped to a Group UUID; duplicate display names are
//! allowed and identity is always the member UUID.
//!
//! Amounts are exact [`BigDecimal`]s (serialized as strings, per the
//! architecture API rules) and split ratios are exact rationals, so balances
//! stay exact through editing, saving and replay.

use std::fmt;
use std::str::FromStr;

use bigdecimal::BigDecimal;
use chrono::{DateTime, Utc};
use num_bigint::BigInt;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// A member record local to one Group. `removed` is a tombstone: a removed
/// member stays in the group so past expenses and settlements keep resolving
/// to its recorded name. It cannot be used in new writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: Uuid,
    pub display_name: String,
    #[serde(default)]
    pub removed: bool,
}

/// The sole expense-sharing concept. Members are local to the group; the same
/// human appearing in two groups is two member records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: Uuid,
    pub display_name: String,
    #[serde(default)]
    pub members: Vec<Member>,
    /// The group's home currency setting (synced, editable in group
    /// settings). Absent means EUR, so existing groups validate unchanged.
    /// Target of the approximate overview total and the default settle-all
    /// currency (docs/spec/working/fx-multi-currency-design.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_currency: Option<String>,
}

impl Group {
    pub fn member(&self, member_id: Uuid) -> Option<&Member> {
        self.members.iter().find(|m| m.id == member_id)
    }

    /// The home currency, defaulting to EUR when never set.
    pub fn home_currency(&self) -> &str {
        self.home_currency.as_deref().unwrap_or("EUR")
    }

    /// Active (non-removed) member IDs in stable order.
    pub fn active_member_ids(&self) -> Vec<Uuid> {
        self.members
            .iter()
            .filter(|m| !m.removed)
            .map(|m| m.id)
            .collect()
    }
}

/// How the expense is split. "Equal" is its own mode — equal fixed amounts
/// entered by hand stay a custom split (ui-screen-data invariant).
/// "Remainder" deducts entered fixed amounts from the total and splits the
/// remainder equally among the participants left blank.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitMode {
    #[default]
    Equal,
    Custom,
    Remainder,
}

/// An expense record. Top-level fields are the AUTO-MERGE UNITS of the
/// conflict resolution (core::replay): concurrent edits of different
/// top-level fields merge automatically, edits of the same unit need human
/// review. Nested objects are atomic by default — `money` couples amount,
/// split mode and splits because split validity depends on the amount.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Expense {
    pub id: Uuid,
    pub group_id: Uuid,
    pub description: String,
    pub paid_by: Uuid,
    pub currency: String,
    pub datetime: DateTime<Utc>,
    pub money: MoneySplit,
}

/// The coupled money/split unit of an expense: one merge unit, one wire
/// object. `split_mode` + `splits` must stay consistent with `amount`
/// (fixed shares sum to the amount, ratios total 1), so they move together.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoneySplit {
    pub amount: BigDecimal,
    #[serde(default)]
    pub split_mode: SplitMode,
    pub splits: Vec<Split>,
    /// Optional manual FX conversion, frozen at entry: all three fields are
    /// present together or all absent. When present, the original amount,
    /// currency and rate are preserved as data, but the debt is tracked in
    /// `converted_currency` at `converted_amount`
    /// (`converted = round_half_even(amount × exchange_rate)`, once, ties to
    /// even). The rate is quoted payment-first ("1 CHF = 0.952 EUR"):
    /// converted currency per unit of original currency. The trio lives in
    /// the money merge unit because splits must cover the converted amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange_rate: Option<Ratio>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converted_amount: Option<BigDecimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converted_currency: Option<String>,
}

impl Expense {
    /// The currency this expense's debt is tracked in: the converted currency
    /// when rated, otherwise the expense currency.
    pub fn tracking_currency(&self) -> &str {
        self.money
            .converted_currency
            .as_deref()
            .unwrap_or(&self.currency)
    }

    /// The amount this expense's debt is tracked as.
    pub fn tracking_amount(&self) -> &BigDecimal {
        self.money
            .converted_amount
            .as_ref()
            .unwrap_or(&self.money.amount)
    }

    /// Whether this expense carries a manual conversion rate.
    pub fn is_rated(&self) -> bool {
        self.money.exchange_rate.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Split {
    pub member_id: Uuid,
    pub kind: SplitKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SplitKind {
    /// Fixed amount in the expense's tracking currency (the converted
    /// currency when the expense is rated, otherwise the expense currency).
    Fixed(BigDecimal),
    /// Share of the amount remaining after all fixed allocations.
    Ratio(Ratio),
}

/// A recorded payment. `amount`/`currency` are the actual payment; the
/// obligation (what the payment settles in the ledger) is
/// `obligation_amount`/`obligation_currency`, converted at `exchange_rate`.
/// The UI emits same-currency rate-one payments; replay validates converted
/// histories exactly: `amount * exchange_rate == obligation_amount`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settlement {
    pub id: Uuid,
    pub group_id: Uuid,
    pub from: Uuid,
    pub to: Uuid,
    pub amount: BigDecimal,
    pub currency: String,
    pub obligation_amount: BigDecimal,
    pub obligation_currency: String,
    pub exchange_rate: Ratio,
    pub datetime: DateTime<Utc>,
}

impl Settlement {
    /// A same-currency, rate-one payment (the only shape the UI emits).
    pub fn same_currency(
        id: Uuid,
        group_id: Uuid,
        from: Uuid,
        to: Uuid,
        amount: BigDecimal,
        currency: String,
        datetime: DateTime<Utc>,
    ) -> Settlement {
        Settlement {
            id,
            group_id,
            from,
            to,
            obligation_amount: amount.clone(),
            obligation_currency: currency.clone(),
            amount,
            currency,
            exchange_rate: Ratio::one(),
            datetime,
        }
    }
}

/// An exact rational number, serialized as numerator/denominator strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ratio {
    pub numerator: BigInt,
    pub denominator: BigInt,
}

impl Ratio {
    /// A normalized ratio; rejects a zero denominator and negative inputs.
    pub fn new(numerator: BigInt, denominator: BigInt) -> Result<Ratio, String> {
        if denominator == BigInt::from(0) {
            return Err("ratio denominator must not be zero".to_string());
        }
        if numerator <= BigInt::from(0) || denominator <= BigInt::from(0) {
            return Err("ratio must be positive".to_string());
        }
        let r = num_rational::Ratio::new(numerator, denominator);
        Ok(Ratio {
            numerator: r.numer().clone(),
            denominator: r.denom().clone(),
        })
    }

    pub fn one() -> Ratio {
        Ratio {
            numerator: BigInt::from(1),
            denominator: BigInt::from(1),
        }
    }

    pub fn equal_share(count: usize) -> Result<Ratio, String> {
        Ratio::new(BigInt::from(1), BigInt::from(count))
    }

    /// The ratio as an exact rational; never pre-round through BigDecimal.
    pub fn rational(&self) -> num_rational::Ratio<BigInt> {
        num_rational::Ratio::new(self.numerator.clone(), self.denominator.clone())
    }

    /// Whether the stored numerator/denominator are already reduced
    /// (canonical wire form requires reduced fractions).
    pub fn is_reduced(&self) -> bool {
        let r = num_rational::Ratio::new(self.numerator.clone(), self.denominator.clone());
        r.numer() == &self.numerator && r.denom() == &self.denominator
    }
}

impl fmt::Display for Ratio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.numerator, self.denominator)
    }
}

impl Serialize for Ratio {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct RatioRepr {
            numerator: String,
            denominator: String,
        }
        RatioRepr {
            numerator: self.numerator.to_string(),
            denominator: self.denominator.to_string(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Ratio {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct RatioRepr {
            numerator: String,
            denominator: String,
        }
        let repr = RatioRepr::deserialize(deserializer)?;
        let numerator = BigInt::from_str(&repr.numerator).map_err(serde::de::Error::custom)?;
        let denominator = BigInt::from_str(&repr.denominator).map_err(serde::de::Error::custom)?;
        Ratio::new(numerator, denominator).map_err(serde::de::Error::custom)
    }
}

/// The tagged outcome of an `expense.resolved` event (storage protocol §12):
/// a full replacement Expense with the same ID in the same Group, or an
/// explicit deletion. No null or string-only sentinel represents deletion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
// The FX conversion trio (fx milestone) grew Expense past clippy's
// large-enum threshold; this enum is a cold dispute-resolution path, so the
// size heuristic does not justify boxing here.
#[allow(clippy::large_enum_variant)]
pub enum ResolutionOutcome {
    Replacement { expense: Expense },
    Deletion,
}

/// The shared domain events (persisted in the backend, synced later). Wire
/// type tags per the delivery contract; `group_id` lives on the envelope, so
/// group-scoped payloads carry only their record fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum DomainEvent {
    GroupCreated {
        group_id: Uuid,
        display_name: String,
    },
    GroupRenamed {
        display_name: String,
    },
    /// Set the group's home currency (fx-multi-currency design D6).
    GroupHomeCurrencySet {
        home_currency: String,
    },
    MemberAdded {
        member_id: Uuid,
        display_name: String,
    },
    MemberRenamed {
        member_id: Uuid,
        display_name: String,
    },
    MemberRemoved {
        member_id: Uuid,
    },
    ExpenseCreated {
        expense: Expense,
    },
    ExpenseUpdated {
        expense_id: Uuid,
        expense: Expense,
    },
    ExpenseDeleted {
        expense_id: Uuid,
    },
    /// A dispute resolution (storage protocol §12): the envelope's `previous`
    /// links every reviewed head and the tagged outcome is a full replacement
    /// or an explicit deletion.
    ExpenseResolved {
        expense_id: Uuid,
        outcome: ResolutionOutcome,
    },
    SettlementRecorded {
        settlement: Settlement,
    },
}

impl DomainEvent {
    pub fn event_type(&self) -> &'static str {
        match self {
            DomainEvent::GroupCreated { .. } => "group.created",
            DomainEvent::GroupRenamed { .. } => "group.renamed",
            DomainEvent::GroupHomeCurrencySet { .. } => "group.home_currency_set",
            DomainEvent::MemberAdded { .. } => "member.added",
            DomainEvent::MemberRenamed { .. } => "member.renamed",
            DomainEvent::MemberRemoved { .. } => "member.removed",
            DomainEvent::ExpenseCreated { .. } => "expense.created",
            DomainEvent::ExpenseUpdated { .. } => "expense.updated",
            DomainEvent::ExpenseDeleted { .. } => "expense.deleted",
            DomainEvent::ExpenseResolved { .. } => "expense.resolved",
            DomainEvent::SettlementRecorded { .. } => "settlement.recorded",
        }
    }

    /// The record this event is about (drives `previous` links and history
    /// scoping). Group-level events return `None`; their record is the
    /// envelope's `group_id` (see [`EventEnvelope::record_id`]).
    pub fn record_id(&self) -> Option<Uuid> {
        match self {
            DomainEvent::GroupCreated { group_id, .. } => Some(*group_id),
            DomainEvent::GroupRenamed { .. } | DomainEvent::GroupHomeCurrencySet { .. } => None,
            DomainEvent::MemberAdded { member_id, .. }
            | DomainEvent::MemberRenamed { member_id, .. }
            | DomainEvent::MemberRemoved { member_id } => Some(*member_id),
            DomainEvent::ExpenseCreated { expense } => Some(expense.id),
            DomainEvent::ExpenseUpdated { expense_id, .. }
            | DomainEvent::ExpenseDeleted { expense_id }
            | DomainEvent::ExpenseResolved { expense_id, .. } => Some(*expense_id),
            DomainEvent::SettlementRecorded { settlement } => Some(settlement.id),
        }
    }

    /// The member this event registers or mutates, if any.
    pub fn member_id(&self) -> Option<Uuid> {
        match self {
            DomainEvent::MemberAdded { member_id, .. }
            | DomainEvent::MemberRenamed { member_id, .. }
            | DomainEvent::MemberRemoved { member_id } => Some(*member_id),
            _ => None,
        }
    }
}

/// The actor literal used for imported history whose author is not resolvable.
/// New app commands never use it — they always carry a member UUID.
pub const UNKNOWN_ACTOR: &str = "unknown";

/// Every domain event is wrapped in an envelope (docs/spec/domain-model.md).
///
/// `by` is a string: a member UUID, or the literal "unknown" for imported
/// history. `basis` holds the sorted, distinct same-Group change UUIDs that
/// were the maximal causal heads of the snapshot the command was prepared
/// against; the initial Group creation has an empty basis. `corrects` names
/// the change this event supersedes (dispute resolution); it is omitted when
/// absent. All events of one change share `group_id`, `by`, `at` and `basis`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub id: Uuid,
    pub change_id: Uuid,
    pub group_id: Uuid,
    pub event_type: String,
    pub payload: DomainEvent,
    pub at: DateTime<Utc>,
    pub by: String,
    #[serde(default)]
    pub previous: Vec<Uuid>,
    #[serde(default)]
    pub basis: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrects: Option<Uuid>,
}

impl EventEnvelope {
    /// The record this envelope is about: the payload record, or the group
    /// itself for group-level events.
    pub fn record_id(&self) -> Uuid {
        self.payload.record_id().unwrap_or(self.group_id)
    }

    /// The actor as a UUID, or `None` for the "unknown" import literal or an
    /// unparseable string.
    pub fn by_uuid(&self) -> Option<Uuid> {
        Uuid::parse_str(&self.by).ok()
    }

    pub fn is_unknown_actor(&self) -> bool {
        self.by == UNKNOWN_ACTOR
    }
}

/// Which page the shell is showing (local session state, owned by the core).
///
/// Navigation model per docs/spec/ui.md: bottom nav Groups · Friends ·
/// Activity · Me; Groups hosts the group list, the group detail, the expense
/// editor and the conflict review. The record-payment sheet is shell-side
/// state over the group detail, not a core screen. Onboarding is the identity
/// gate shown until a first group (with its creator membership) exists.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Screen {
    #[default]
    #[serde(alias = "Identity")]
    Onboarding,
    /// First-run backend configuration (no app-state yet).
    BackendSetup,
    #[serde(alias = "Ledgers")]
    Groups,
    #[serde(alias = "LedgerDetail")]
    GroupDetail,
    GroupNew,
    GroupSettings,
    #[serde(alias = "ExpenseForm")]
    Editor,
    Dispute,
    Friends,
    Activity,
    #[serde(alias = "Settings")]
    Me,
}

/// The bottom-nav tab a screen belongs to (Onboarding has none).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NavTab {
    Groups,
    Friends,
    Activity,
    Me,
}

impl Screen {
    pub fn nav_tab(self) -> Option<NavTab> {
        match self {
            Screen::Onboarding | Screen::BackendSetup => None,
            Screen::Groups
            | Screen::GroupDetail
            | Screen::GroupNew
            | Screen::GroupSettings
            | Screen::Editor
            | Screen::Dispute => Some(NavTab::Groups),
            Screen::Friends => Some(NavTab::Friends),
            Screen::Activity => Some(NavTab::Activity),
            Screen::Me => Some(NavTab::Me),
        }
    }
}

/// One line of a custom split being edited: blank = excluded, "20" = fixed
/// amount in the expense currency, "1/2" = ratio of the remainder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomShareDraft {
    pub member_id: Uuid,
    pub input: String,
}

/// One row of a split choice in the split editor: an explicit inclusion bit
/// plus the raw input text. Unchecking suspends the text (it is kept, so
/// rechecking restores it); the inclusion bit — never the raw string — decides
/// participation, so a checked manual blank is an error rather than a silent
/// exclusion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitChoiceRow {
    pub member_id: Uuid,
    pub included: bool,
    pub input: String,
}

/// Per-choice split editor memory on the draft. Each choice is materialized on
/// first visit and restored exactly afterwards; `None` means the choice was
/// never visited (distinct from visited-but-empty). Draft-only UI state: it is
/// projected onto the legacy `split_among`/`custom` representation for
/// validation and saving, and never written into shared expense records,
/// events or sync.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplitChoicesDraft {
    /// Equal choice rows (input always blank) once visited.
    pub equal: Option<Vec<SplitChoiceRow>>,
    /// "Split leftover equally" ON (stored `SplitMode::Remainder`) rows once
    /// visited. Blank input on an included row is an automatic share.
    pub remainder: Option<Vec<SplitChoiceRow>>,
    /// Switch OFF (stored `SplitMode::Custom`) rows once visited. Included
    /// rows hold a fixed amount or a fraction of the leftover.
    pub custom: Option<Vec<SplitChoiceRow>>,
    /// The last advanced choice visited; Equal is never stored here.
    pub last_advanced: Option<SplitMode>,
}

impl SplitChoicesDraft {
    /// The rows of one choice (`SplitMode::Equal`/`Custom`/`Remainder`).
    pub fn rows(&self, mode: SplitMode) -> &Option<Vec<SplitChoiceRow>> {
        match mode {
            SplitMode::Equal => &self.equal,
            SplitMode::Custom => &self.custom,
            SplitMode::Remainder => &self.remainder,
        }
    }

    /// Mutable access to one choice's rows.
    pub fn rows_mut(&mut self, mode: SplitMode) -> &mut Option<Vec<SplitChoiceRow>> {
        match mode {
            SplitMode::Equal => &mut self.equal,
            SplitMode::Custom => &mut self.custom,
            SplitMode::Remainder => &mut self.remainder,
        }
    }
}

/// The expense editor draft (core-owned so it survives across shells).
/// Amount/datetime/split inputs stay raw text — only the host parses them, and
/// never back from a formatted display string.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExpenseDraft {
    pub description: String,
    pub amount_text: String,
    pub currency: String,
    /// Optional conversion target currency (empty = unrated expense) and the
    /// manual rate as raw text, quoted payment-first ("1 CHF = 0.952 EUR").
    pub convert_currency: String,
    pub rate_text: String,
    /// RFC 3339; empty means "now" when saving.
    pub datetime_text: String,
    pub paid_by: Option<Uuid>,
    pub split_mode: SplitMode,
    /// Equal mode: the picked members.
    pub split_among: Vec<Uuid>,
    /// Custom mode: one input per group member.
    pub custom: Vec<CustomShareDraft>,
    /// Split editor memory for all three choices. `None` until the split
    /// editor initializes it from the legacy fields above (older serialized
    /// drafts and shell-built drafts arrive without it). When present it is
    /// authoritative; `split_among`/`custom` are kept as the active choice's
    /// projection for validation and saving.
    #[serde(default)]
    pub split_choices: Option<SplitChoicesDraft>,
    pub error: Option<String>,
}

impl Default for ExpenseDraft {
    fn default() -> Self {
        ExpenseDraft {
            description: String::new(),
            amount_text: String::new(),
            currency: "EUR".to_string(),
            convert_currency: String::new(),
            rate_text: String::new(),
            datetime_text: String::new(),
            paid_by: None,
            split_mode: SplitMode::Equal,
            split_among: Vec::new(),
            custom: Vec::new(),
            split_choices: None,
            error: None,
        }
    }
}

/// An open conflict over one expense record: the record has more than one
/// causal head (concurrent versions). Derived from the envelope DAG during
/// replay; the e2e fixture injects the same shape transiently. Never
/// persisted directly — replay recomputes it from history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Dispute {
    pub expense_id: Uuid,
    pub group_id: Uuid,
    pub choices: Vec<DisputeChoice>,
    /// The version picked in the review UI (transient UI state).
    pub picked: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisputeChoice {
    /// The head event ID of this version.
    pub version_id: Uuid,
    /// The change that introduced this version, when known (derived disputes).
    /// Resolutions set `corrects` to the losing choice's change.
    pub change_id: Option<Uuid>,
    /// Actor string (member UUID or "unknown").
    pub author: String,
    pub at: DateTime<Utc>,
    /// `None` = this version deletes the expense.
    pub expense: Option<Expense>,
}

/// A person staged in the new-group form. The temporary ID is only a local
/// chip key; creation allocates a fresh permanent member ID exactly once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StagedPerson {
    pub temp_id: Uuid,
    pub name: String,
    pub selected: bool,
}

/// The transient new-group form draft. `Session` skips this entire value when
/// serializing, so neither temporary IDs nor unfinished selections can leak
/// into an unrelated save or a restart. There is no global person directory:
/// the creator and every staged person become group-local member records in
/// the one atomic creation change.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewGroupDraft {
    pub name: String,
    pub creator_name: String,
    pub staged_people: Vec<StagedPerson>,
    pub person_error: Option<String>,
    pub show_errors: bool,
}

impl NewGroupDraft {
    pub fn is_meaningful(&self) -> bool {
        !self.name.trim().is_empty()
            || !self.creator_name.trim().is_empty()
            || !self.staged_people.is_empty()
    }
}

/// Backwards-compatible name for the original shell projection.
pub type NewLedgerDraft = NewGroupDraft;

/// The record-payment sheet state: ONE payment bound to a single reviewed
/// transfer, in an explicit obligation currency (original currencies only —
/// no currency conversion). Parties are fixed when the sheet opens.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettleDraft {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
    pub amount_text: String,
    pub error: Option<String>,
    /// The obligation currency this payment settles in.
    #[serde(default)]
    pub currency: String,
    /// The open obligation captured when the sheet opened, in payment units
    /// (cents). Confirmation re-checks it against current balances and
    /// rejects the payment when it changed (stale plan).
    #[serde(default)]
    pub open_amount_cents: i64,
    /// The group this draft was opened for; confirmation rejects a draft
    /// whose group is not the current one.
    #[serde(default)]
    pub group_id: Uuid,
}
