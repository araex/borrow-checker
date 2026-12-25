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

    /// The ratio as an exact decimal value.
    pub fn decimal(&self) -> BigDecimal {
        BigDecimal::from(self.numerator.clone()) / BigDecimal::from(self.denominator.clone())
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
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Screen {
    #[default]
    Identity,
    Ledgers,
    LedgerDetail,
    ExpenseForm,
    Settle,
    Settings,
}

/// The expense form draft (core-owned so it survives across shells).
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExpenseDraft {
    pub description: String,
    pub amount_text: String,
    pub paid_by: Option<Uuid>,
    pub split_among: Vec<Uuid>,
    pub error: Option<String>,
}

/// The new-ledger form draft.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewLedgerDraft {
    pub name: String,
    pub participants: Vec<Uuid>,
}

/// The settle-up dialog state.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettleDraft {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
    pub amount_text: String,
    pub error: Option<String>,
}
