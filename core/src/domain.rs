//! Domain types per `docs/spec/domain-model.md`.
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entity {
    pub id: Uuid,
    pub display_name: String,
    /// Tombstone: a removed entity stays in the group so past expenses and
    /// settlements keep resolving to its name. It cannot be used in new
    /// expenses, ledgers or as the selected identity.
    #[serde(default)]
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    pub id: Uuid,
    pub display_name: String,
    pub participants: Vec<Uuid>,
}

/// How the expense is split. "Equal" is its own mode — equal fixed amounts
/// entered by hand stay a custom split (ui-screen-data invariant).
///
/// Compatibility: documents written before this field existed were all
/// equal splits (the old UI only offered equal), so the default is `Equal`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitMode {
    #[default]
    Equal,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Expense {
    pub id: Uuid,
    pub ledger_id: Uuid,
    pub description: String,
    pub paid_by: Uuid,
    pub amount: BigDecimal,
    pub currency: String,
    pub datetime: DateTime<Utc>,
    pub splits: Vec<Split>,
    #[serde(default)]
    pub split_mode: SplitMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Split {
    pub entity_id: Uuid,
    pub kind: SplitKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SplitKind {
    /// Fixed amount in the expense currency.
    Fixed(BigDecimal),
    /// Share of the amount remaining after all fixed allocations.
    Ratio(Ratio),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settlement {
    pub id: Uuid,
    pub ledger_id: Uuid,
    pub from: Uuid,
    pub to: Uuid,
    pub amount: BigDecimal,
    pub currency: String,
    pub datetime: DateTime<Utc>,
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

    pub fn equal_share(count: usize) -> Result<Ratio, String> {
        Ratio::new(BigInt::from(1), BigInt::from(count))
    }

    /// The ratio as an exact rational; never pre-round through BigDecimal.
    pub fn rational(&self) -> num_rational::Ratio<BigInt> {
        num_rational::Ratio::new(self.numerator.clone(), self.denominator.clone())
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

/// The shared domain events (persisted in the backend, synced later).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum DomainEvent {
    EntityAdded {
        entity: Entity,
    },
    EntityRenamed {
        entity_id: Uuid,
        new_display_name: String,
    },
    EntityRemoved {
        entity_id: Uuid,
    },
    LedgerCreated {
        ledger: Ledger,
    },
    LedgerRenamed {
        ledger_id: Uuid,
        new_display_name: String,
    },
    LedgerParticipantAdded {
        ledger_id: Uuid,
        entity_id: Uuid,
    },
    LedgerParticipantRemoved {
        ledger_id: Uuid,
        entity_id: Uuid,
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
    SettlementRecorded {
        settlement: Settlement,
    },
}

impl DomainEvent {
    pub fn event_type(&self) -> &'static str {
        match self {
            DomainEvent::EntityAdded { .. } => "entity.added",
            DomainEvent::EntityRenamed { .. } => "entity.renamed",
            DomainEvent::EntityRemoved { .. } => "entity.removed",
            DomainEvent::LedgerCreated { .. } => "ledger.created",
            DomainEvent::LedgerRenamed { .. } => "ledger.renamed",
            DomainEvent::LedgerParticipantAdded { .. } => "ledger.participant_added",
            DomainEvent::LedgerParticipantRemoved { .. } => "ledger.participant_removed",
            DomainEvent::ExpenseCreated { .. } => "expense.created",
            DomainEvent::ExpenseUpdated { .. } => "expense.updated",
            DomainEvent::ExpenseDeleted { .. } => "expense.deleted",
            DomainEvent::SettlementRecorded { .. } => "settlement.recorded",
        }
    }

    /// The record this event is about (drives `previous` links and history scoping).
    pub fn record_id(&self) -> Option<Uuid> {
        match self {
            DomainEvent::EntityAdded { entity } => Some(entity.id),
            DomainEvent::EntityRenamed { entity_id, .. }
            | DomainEvent::EntityRemoved { entity_id } => Some(*entity_id),
            DomainEvent::LedgerCreated { ledger } => Some(ledger.id),
            DomainEvent::LedgerRenamed { ledger_id, .. }
            | DomainEvent::LedgerParticipantAdded { ledger_id, .. }
            | DomainEvent::LedgerParticipantRemoved { ledger_id, .. } => Some(*ledger_id),
            DomainEvent::ExpenseCreated { expense } => Some(expense.id),
            DomainEvent::ExpenseUpdated { expense_id, .. }
            | DomainEvent::ExpenseDeleted { expense_id } => Some(*expense_id),
            DomainEvent::SettlementRecorded { settlement } => Some(settlement.id),
        }
    }

    /// The ledger this event belongs to, if any.
    pub fn ledger_id(&self) -> Option<Uuid> {
        match self {
            DomainEvent::LedgerCreated { ledger } => Some(ledger.id),
            DomainEvent::LedgerRenamed { ledger_id, .. }
            | DomainEvent::LedgerParticipantAdded { ledger_id, .. }
            | DomainEvent::LedgerParticipantRemoved { ledger_id, .. } => Some(*ledger_id),
            DomainEvent::ExpenseCreated { expense } => Some(expense.ledger_id),
            DomainEvent::ExpenseUpdated { expense, .. } => Some(expense.ledger_id),
            // A deletion carries no ledger reference; history scoping uses the payload.
            DomainEvent::ExpenseDeleted { .. } => None,
            DomainEvent::SettlementRecorded { settlement } => Some(settlement.ledger_id),
            _ => None,
        }
    }

    /// For self-registration the actor is the newly created ID (spec, envelope).
    pub fn self_actor(&self) -> Option<Uuid> {
        match self {
            DomainEvent::EntityAdded { entity } => Some(entity.id),
            _ => None,
        }
    }
}

/// Every domain event is wrapped in an envelope (docs/spec/domain-model.md).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub id: Uuid,
    pub event_type: String,
    pub payload: DomainEvent,
    pub at: DateTime<Utc>,
    pub by: Uuid,
    pub previous: Vec<Uuid>,
    pub corrects: Option<Uuid>,
}

/// Which page the shell is showing (local session state, owned by the core).
///
/// Navigation model per docs/spec/ui.md: bottom nav Groups · Friends ·
/// Activity · Me; Groups hosts the ledger list, the group detail, the expense
/// editor, the conflict review and settle-up. Onboarding is the identity
/// gate shown until an identity is picked.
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
    Settle,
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
            | Screen::Dispute
            | Screen::Settle => Some(NavTab::Groups),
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
    pub entity_id: Uuid,
    pub input: String,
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
    /// RFC 3339; empty means "now" when saving.
    pub datetime_text: String,
    pub paid_by: Option<Uuid>,
    pub split_mode: SplitMode,
    /// Equal mode: the picked participants.
    pub split_among: Vec<Uuid>,
    /// Custom mode: one input per ledger participant.
    pub custom: Vec<CustomShareDraft>,
    pub error: Option<String>,
}

impl Default for ExpenseDraft {
    fn default() -> Self {
        ExpenseDraft {
            description: String::new(),
            amount_text: String::new(),
            currency: "EUR".to_string(),
            datetime_text: String::new(),
            paid_by: None,
            split_mode: SplitMode::Equal,
            split_among: Vec::new(),
            custom: Vec::new(),
            error: None,
        }
    }
}

/// A transient, ledger-keyed dispute injected for e2e testing (this build has
/// no sync, so disputes cannot occur naturally). Never persisted — the durable
/// `expense.resolved` flow arrives with the sync/git milestone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Dispute {
    pub expense_id: Uuid,
    pub ledger_id: Uuid,
    pub choices: Vec<DisputeChoice>,
    /// The version picked in the review UI (transient UI state).
    pub picked: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisputeChoice {
    pub version_id: Uuid,
    pub author: Uuid,
    pub at: DateTime<Utc>,
    /// `None` = this version deletes the expense.
    pub expense: Option<Expense>,
}

/// A person staged in the new-group form. The temporary ID is only a local
/// chip key; creation allocates a fresh permanent ID exactly once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StagedPerson {
    pub temp_id: Uuid,
    pub name: String,
    pub selected: bool,
}

/// The transient new-group form draft. `Session` skips this entire value when
/// serializing, so neither temporary IDs nor unfinished selections can leak
/// into an unrelated save or a restart.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewLedgerDraft {
    pub name: String,
    pub participants: Vec<Uuid>,
    pub staged_people: Vec<StagedPerson>,
    pub person_error: Option<String>,
    pub show_errors: bool,
}

impl NewLedgerDraft {
    pub fn is_meaningful(&self, selected_entity: Option<Uuid>) -> bool {
        !self.name.trim().is_empty()
            || self
                .participants
                .iter()
                .any(|id| Some(*id) != selected_entity)
            || !self.staged_people.is_empty()
    }
}

/// The settle-up dialog state.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettleDraft {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
    pub amount_text: String,
    pub error: Option<String>,
}
