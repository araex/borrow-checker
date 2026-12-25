//! Version 1 of the single-trip PoC. No UI, storage or effect framework dependencies.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub use uuid::Uuid as Id;
pub const ANA: Id = Id::from_u128(1);
pub const BO: Id = Id::from_u128(2);
pub const CY: Id = Id::from_u128(3);
pub const TRIP: Id = Id::from_u128(4);
pub const PEOPLE: [(Id, &str); 3] = [(ANA, "Ana"), (BO, "Bo"), (CY, "Cy")];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fraction {
    pub numerator: String,
    pub denominator: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Share {
    Fixed(String),
    Ratio(Fraction),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Split {
    pub entity_id: Id,
    pub share: Share,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expense {
    pub id: Id,
    pub ledger_id: Id,
    pub description: String,
    pub paid_by: Id,
    pub amount: String,
    pub currency: String,
    pub datetime: String,
    pub splits: Vec<Split>,
}

#[derive(Copy, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Create,
    Update,
    Delete,
    Resolve,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: Id,
    pub kind: Kind,
    pub at: String,
    pub by: Id,
    pub previous: Vec<Id>,
    pub expense_id: Id,
    pub value: Option<Expense>,
}

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub events: BTreeMap<Id, Event>,
    pub pending: BTreeSet<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Balance {
    pub entity_id: Id,
    pub exact: Fraction,
    pub payable: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    /// Only live, undisputed versions. A dispute includes deletion heads.
    pub expenses: Vec<Event>,
    pub disputes: BTreeMap<Id, Vec<Event>>,
    /// CHF payable amounts with two decimal places, in PEOPLE order. None during any dispute.
    pub balances: Option<Vec<Balance>>,
    pub pending: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub event: Event,
    pub before: Vec<Option<Expense>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::large_enum_variant,
    reason = "One synchronous message at a time, moved directly without a heap allocation"
)]
pub enum Request {
    GetLedger,
    ReadHistory,
    Save(Event),
    Sync,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    Ledger(Ledger),
    History(Vec<HistoryEntry>),
    Saved(Id),
    Synced,
}

#[derive(Copy, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Error {
    Invalid,
    Stale,
    DuplicateId,
    Storage,
    Corrupt,
    UnsupportedVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::large_enum_variant,
    reason = "One synchronous message at a time, moved directly without a heap allocation"
)]
pub enum Effect {
    Commit(Event),
    Sync,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Completion {
    pub result: Result<(), Error>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub version: u32,
    pub body: T,
}

pub const VERSION: u32 = 2;
pub type Answer = Result<Reply, Error>;
pub type StoreResult<T> = Result<T, Error>;

/// Structural comparison for optimistic writes. Conflict policy belongs to the core.
pub fn heads(snapshot: &Snapshot, expense_id: Id) -> BTreeSet<Id> {
    let mut ids = BTreeSet::new();
    let mut replaced = BTreeSet::new();
    for e in snapshot
        .events
        .values()
        .filter(|e| e.expense_id == expense_id)
    {
        ids.insert(e.id);
        replaced.extend(e.previous.iter().copied());
    }
    ids.retain(|id| !replaced.contains(id));
    ids
}

pub trait Storage {
    fn load(&self) -> StoreResult<Snapshot>;
    /// Atomically check previous against heads, append and mark pending. Exact retries are no-ops.
    fn commit(&mut self, event: &Event) -> StoreResult<()>;
    /// Merge by immutable event ID and acknowledge only published changes.
    fn sync(&mut self) -> StoreResult<()>;
    /// Restore an export (load) into empty storage. Never overwrite existing history.
    fn import(&mut self, snapshot: &Snapshot) -> StoreResult<()>;
}
