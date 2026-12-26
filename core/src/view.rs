//! Spec-shaped screen data. The core formats every display string; raw editor
//! inputs remain raw text in `ExpenseDraft` and are never reconstructed from
//! these formatted values.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use bigdecimal::BigDecimal;
use num_bigint::{BigInt, Sign};
use num_traits::ToPrimitive;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::{
    Dispute, Entity, EventEnvelope, Expense, ExpenseDraft, Ledger, NavTab, Screen, SplitKind,
    SplitMode,
};
use crate::{
    CHECKING_SAVE_OUTCOME, Model, SAVE_ERROR, SAVE_INTEGRITY_ERROR, SAVED_DATA_CHANGED,
    SaveStaging, SaveState, accounting, validation,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityVm {
    pub id: Uuid,
    pub display_name: String,
    pub removed: bool,
    pub is_selected: bool,
    pub color_index: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerSummaryVm {
    pub id: Uuid,
    pub display_name: String,
    pub is_current: bool,
}

/// A failed on-demand ledger read. The last good ledger remains in `group`;
/// this typed error lets the frontend offer RetryLedgerLoad without confusing
/// it with a startup load or a persistence failure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerLoadErrorVm {
    pub ledger_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParticipantOptionVm {
    pub id: Uuid,
    pub display_name: String,
    pub checked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewLedgerVm {
    pub name: String,
    pub participants: Vec<ParticipantOptionVm>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeaderKind {
    Owed,
    Owe,
    AllSettled,
    /// The viewer has no payable balance, but other ledger members do.
    /// ui-copy has no dedicated string for this case; the core uses
    /// "Your balance is settled" rather than falsely saying "All settled".
    Neutral,
    Hidden,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeaderVm {
    pub kind: HeaderKind,
    pub text: String,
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
pub struct BalanceRowVm {
    pub entity_id: Uuid,
    pub name: String,
    pub color_index: u8,
    pub amount_text: String,
    pub direction: BalanceDirection,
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
    pub participants: Vec<EntityVm>,
    pub header: HeaderVm,
    pub disputed: bool,
    pub expenses: Vec<ExpenseRowVm>,
    pub balances: Vec<BalanceRowVm>,
    pub activity: Vec<ActivityVm>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParticipantVm {
    pub id: Uuid,
    pub display_name: String,
    pub color_index: u8,
    pub checked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomShareVm {
    pub entity_id: Uuid,
    pub name: String,
    pub color_index: u8,
    pub input: String,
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
    pub custom_shares: Vec<CustomShareVm>,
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
    pub can_save: bool,
    pub save_hint: String,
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
    pub options: Vec<EntityVm>,
    pub currency: String,
    pub error: Option<String>,
    pub blocked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryAction {
    RetrySave,
    CheckSaveOutcome,
    ReloadModel,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewModel {
    pub screen: Screen,
    pub nav: Option<NavTab>,
    /// Local-only adapters have no remote queue in this milestone.
    pub pending: u32,
    pub error: Option<String>,
    pub load_error: Option<String>,
    pub ledger_load_error: Option<LedgerLoadErrorVm>,
    pub loading_ledger: bool,
    /// Typed recovery projection, independent of the generic error banner.
    pub save_state: SaveState,
    pub save_attempt_id: Option<u64>,
    pub recovery_message: Option<String>,
    pub recovery_action: Option<RecoveryAction>,
    pub can_cancel_save: bool,
    pub entities: Vec<EntityVm>,
    pub selected_entity: Option<Uuid>,
    pub selected_entity_name: String,
    pub ledgers: Vec<LedgerSummaryVm>,
    pub new_ledger: NewLedgerVm,
    pub group: Option<GroupVm>,
    pub editor: EditorVm,
    /// A draft left by navigating away from the editor. The outer option is
    /// the affordance; the inner option is the editing expense (None = new).
    pub draft_open: Option<Option<Uuid>>,
    /// All open disputes in the current ledger.
    pub disputes: Vec<DisputeVm>,
    /// The dispute selected for the conflict-review screen.
    pub dispute_review: Option<DisputeVm>,
    pub settle: SettleVm,
    /// Group-wide history for the Activity nav tab. `group.activity` is the
    /// same stable, newest-first data scoped to the open ledger.
    pub activity: Vec<ActivityVm>,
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
    model
        .entities
        .iter()
        .find(|entity| entity.id == id)
        .map(|entity| entity.display_name.clone())
        .unwrap_or_else(|| "Unknown member".to_string())
}

fn entity_vm(model: &Model, entity: &Entity) -> EntityVm {
    EntityVm {
        id: entity.id,
        display_name: entity.display_name.clone(),
        removed: entity.removed,
        is_selected: model.session.selected_entity == Some(entity.id),
        color_index: avatar_color_index(&entity.display_name),
    }
}

fn active_participants(model: &Model, ledger_id: Uuid) -> Vec<Uuid> {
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
        "{} · {}",
        expense.description,
        plain_amount(&expense.amount, &expense.currency)
    )
}

struct LocatedActivity {
    ledger_id: Option<Uuid>,
    row: ActivityVm,
}

/// Build history in storage/append order, then reverse it. Device timestamps
/// never decide activity order (docs/spec/history.md). The forward scan also
/// supplies the record→ledger map and last expense payload needed by deletions,
/// whose event payload intentionally carries only an expense ID.
fn activity_entries(model: &Model) -> Vec<LocatedActivity> {
    let mut rows = Vec::new();
    let mut record_ledgers: HashMap<Uuid, Uuid> = HashMap::new();
    let mut last_expenses: HashMap<Uuid, Expense> = HashMap::new();
    let mut historical_names: HashMap<Uuid, String> = HashMap::new();

    for envelope in &model.session.history {
        let EventEnvelope {
            id, payload, by, ..
        } = envelope;
        let record_id = payload.record_id();
        let direct_ledger = payload.ledger_id();
        let ledger_id = direct_ledger
            .or_else(|| record_id.and_then(|record| record_ledgers.get(&record).copied()));
        let historical_name = |id: Uuid| {
            historical_names
                .get(&id)
                .cloned()
                .unwrap_or_else(|| name_of(model, id))
        };
        let actor = match payload {
            crate::domain::DomainEvent::EntityAdded { entity } if entity.id == *by => {
                entity.display_name.clone()
            }
            _ => historical_name(*by),
        };

        // Expense verbs follow ui-copy (added/updated/deleted). Non-expense
        // rows use explicit object copy: settlements are "settled", ledgers
        // are "created"/"renamed", and membership changes say "member …".
        let (verb, summary) = match payload {
            crate::domain::DomainEvent::EntityAdded { entity } => {
                ("member added", entity.display_name.clone())
            }
            crate::domain::DomainEvent::EntityRenamed {
                new_display_name, ..
            } => ("member renamed", new_display_name.clone()),
            crate::domain::DomainEvent::EntityRemoved { entity_id } => {
                ("member removed", historical_name(*entity_id))
            }
            crate::domain::DomainEvent::LedgerCreated { ledger } => {
                ("created", ledger.display_name.clone())
            }
            crate::domain::DomainEvent::LedgerRenamed {
                new_display_name, ..
            } => ("renamed", new_display_name.clone()),
            crate::domain::DomainEvent::LedgerParticipantAdded { entity_id, .. } => {
                ("member added", historical_name(*entity_id))
            }
            crate::domain::DomainEvent::LedgerParticipantRemoved { entity_id, .. } => {
                ("member removed", historical_name(*entity_id))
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
            crate::domain::DomainEvent::SettlementRecorded { settlement } => (
                "settled",
                format!(
                    "{} → {} · {}",
                    historical_name(settlement.from),
                    historical_name(settlement.to),
                    plain_amount(&settlement.amount, &settlement.currency)
                ),
            ),
        };
        let row = ActivityVm {
            version: *id,
            text: format!("{actor} · {verb} · {summary}"),
            actor,
            verb: verb.to_string(),
            summary,
            // Sync/pending bookkeeping arrives with the sync milestone.
            pending: false,
        };
        rows.push(LocatedActivity { ledger_id, row });

        if let (Some(record), Some(ledger)) = (record_id, direct_ledger) {
            record_ledgers.insert(record, ledger);
        }
        match payload {
            crate::domain::DomainEvent::EntityAdded { entity } => {
                historical_names.insert(entity.id, entity.display_name.clone());
            }
            crate::domain::DomainEvent::EntityRenamed {
                entity_id,
                new_display_name,
            } => {
                historical_names.insert(*entity_id, new_display_name.clone());
            }
            crate::domain::DomainEvent::ExpenseCreated { expense }
            | crate::domain::DomainEvent::ExpenseUpdated { expense, .. } => {
                last_expenses.insert(expense.id, expense.clone());
            }
            _ => {}
        }
    }

    rows.reverse();
    rows
}

fn expense_row(model: &Model, expense: &Expense) -> ExpenseRowVm {
    let your_share = model.session.selected_entity.map(|viewer| {
        let own_share = accounting::share_of(expense, viewer);
        let (kind, verb, exact) = if expense.paid_by == viewer {
            // Payer and split membership are independent: a payer outside the
            // split lent the whole total.
            (
                YourShareKind::Lent,
                "lent",
                accounting::exact_decimal(&expense.amount) - own_share,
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
    let split = match expense.split_mode {
        SplitMode::Equal => "equally",
        SplitMode::Custom => "custom",
    };
    ExpenseRowVm {
        id: expense.id,
        date_text: expense.datetime.format("%b %-d").to_string(),
        description: expense.description.clone(),
        meta: format!("{} paid · split {split}", name_of(model, expense.paid_by)),
        total_text: plain_amount(&expense.amount, &expense.currency),
        your_share,
    }
}

fn balance_rows(model: &Model, ledger: &Ledger, currency: &str) -> Vec<BalanceRowVm> {
    let exact = accounting::exact_balances(ledger.id, &model.expenses, &model.settlements);
    let payable = accounting::payable_balances(&exact, currency);
    let mut ids = ledger.participants.clone();
    let mut referenced: Vec<Uuid> = exact
        .keys()
        .filter(|(_, cur)| cur == currency)
        .map(|(id, _)| *id)
        .filter(|id| !ids.contains(id))
        .collect();
    referenced.sort();
    ids.extend(referenced);

    ids.into_iter()
        .map(|entity_id| {
            let cents = payable
                .iter()
                .find(|(id, _)| *id == entity_id)
                .map(|(_, cents)| cents.clone())
                .unwrap_or_else(|| BigInt::from(0));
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
            let name = name_of(model, entity_id);
            BalanceRowVm {
                entity_id,
                color_index: avatar_color_index(&name),
                name,
                amount_text,
                direction,
            }
        })
        .collect()
}

fn header(model: &Model, ledger: &Ledger, currency: &str, disputed: bool) -> HeaderVm {
    if disputed {
        return HeaderVm {
            kind: HeaderKind::Hidden,
            text: "Balances are hidden while a conflict is open".to_string(),
        };
    }
    let exact = accounting::exact_balances(ledger.id, &model.expenses, &model.settlements);
    let payable = accounting::payable_balances(&exact, currency);
    let cents = model
        .session
        .selected_entity
        .and_then(|viewer| {
            payable
                .iter()
                .find(|(id, _)| *id == viewer)
                .map(|(_, cents)| cents.clone())
        })
        .unwrap_or_else(|| BigInt::from(0));
    let currencies: HashSet<&String> = exact.keys().map(|(_, currency)| currency).collect();
    let all_settled = currencies.into_iter().all(|currency| {
        accounting::payable_balances(&exact, currency)
            .iter()
            .all(|(_, cents)| cents.sign() == Sign::NoSign)
    });
    match cents.sign() {
        Sign::Plus => HeaderVm {
            kind: HeaderKind::Owed,
            text: format!(
                "You are owed {} {currency}",
                accounting::format_cents_bigint(&cents)
            ),
        },
        Sign::Minus => HeaderVm {
            kind: HeaderKind::Owe,
            text: format!(
                "You owe {} {currency}",
                accounting::format_cents_bigint(&(-cents))
            ),
        },
        Sign::NoSign if all_settled => HeaderVm {
            kind: HeaderKind::AllSettled,
            text: "All settled".to_string(),
        },
        Sign::NoSign => HeaderVm {
            kind: HeaderKind::Neutral,
            text: "Your balance is settled".to_string(),
        },
    }
}

fn build_group(
    model: &Model,
    ledger: &Ledger,
    disputed: bool,
    activity: &[LocatedActivity],
) -> GroupVm {
    let currency = validation::ledger_currency(model, ledger.id);
    let mut expenses: Vec<&Expense> = model
        .expenses
        .iter()
        .filter(|expense| expense.ledger_id == ledger.id)
        .collect();
    expenses.sort_by(|a, b| b.datetime.cmp(&a.datetime).then_with(|| a.id.cmp(&b.id)));
    let participants = ledger
        .participants
        .iter()
        .filter_map(|id| model.entities.iter().find(|entity| entity.id == *id))
        .map(|entity| entity_vm(model, entity))
        .collect();
    GroupVm {
        id: ledger.id,
        display_name: ledger.display_name.clone(),
        header: header(model, ledger, &currency, disputed),
        currency: currency.clone(),
        participants,
        disputed,
        expenses: expenses
            .into_iter()
            .map(|expense| expense_row(model, expense))
            .collect(),
        balances: if disputed {
            Vec::new()
        } else {
            balance_rows(model, ledger, &currency)
        },
        activity: activity
            .iter()
            .filter(|entry| entry.ledger_id == Some(ledger.id))
            .map(|entry| entry.row.clone())
            .collect(),
    }
}

struct EditorPreviews {
    each_text: String,
    assigned_text: String,
    remainder_text: String,
    bar: Vec<BarSegmentVm>,
    preview_valid: bool,
    assigned_ok: bool,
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
        SplitMode::Custom => custom_shares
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
            }
        }
    }
}

fn build_editor(model: &Model) -> EditorVm {
    let draft = &model.session.draft;
    let participants = model
        .session
        .current_ledger
        .map(|ledger_id| active_participants(model, ledger_id))
        .unwrap_or_default();
    let participant = |id: Uuid, checked: bool| {
        let display_name = name_of(model, id);
        ParticipantVm {
            id,
            color_index: avatar_color_index(&display_name),
            display_name,
            checked,
        }
    };
    let payer_options = participants
        .iter()
        .map(|id| participant(*id, draft.paid_by == Some(*id)))
        .collect::<Vec<_>>();
    let equal_participants = participants
        .iter()
        .map(|id| participant(*id, draft.split_among.contains(id)))
        .collect::<Vec<_>>();
    let custom_shares = participants
        .iter()
        .map(|id| {
            let name = name_of(model, *id);
            CustomShareVm {
                entity_id: *id,
                color_index: avatar_color_index(&name),
                name,
                input: draft
                    .custom
                    .iter()
                    .find(|share| share.entity_id == *id)
                    .map(|share| share.input.clone())
                    .unwrap_or_default(),
            }
        })
        .collect::<Vec<_>>();
    let can_save = match draft.split_mode {
        SplitMode::Equal => equal_participants
            .iter()
            .any(|participant| participant.checked),
        SplitMode::Custom => custom_shares
            .iter()
            .any(|share| !share.input.trim().is_empty()),
    };
    let previews = editor_previews(draft, &equal_participants, &custom_shares);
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
        }
        .to_string(),
        equal_participants,
        custom_shares,
        each_text: previews.each_text,
        assigned_text: previews.assigned_text,
        remainder_text: previews.remainder_text,
        bar: previews.bar,
        preview_valid: previews.preview_valid,
        assigned_ok: previews.assigned_ok,
        can_save,
        save_hint: if can_save {
            String::new()
        } else {
            "Select at least one participant.".to_string()
        },
        error: draft.error.clone(),
    }
}

fn dispute_vm(model: &Model, dispute: &Dispute) -> DisputeVm {
    DisputeVm {
        expense_id: dispute.expense_id,
        picked: dispute.picked,
        choices: dispute
            .choices
            .iter()
            .map(|choice| {
                let author_name = name_of(model, choice.author);
                let (summary, amount_text) = match &choice.expense {
                    Some(expense) => (
                        expense.description.clone(),
                        Some(plain_amount(&expense.amount, &expense.currency)),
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
    let current = model.session.current_ledger;
    let options = current
        .map(|ledger_id| active_participants(model, ledger_id))
        .unwrap_or_default()
        .iter()
        .filter_map(|id| model.entities.iter().find(|entity| entity.id == *id))
        .map(|entity| entity_vm(model, entity))
        .collect();
    SettleVm {
        from: model.session.settle.from,
        to: model.session.settle.to,
        amount_text: model.session.settle.amount_text.clone(),
        options,
        currency: current
            .map(|ledger_id| validation::ledger_currency(model, ledger_id))
            .unwrap_or_else(|| "EUR".to_string()),
        error: model.session.settle.error.clone(),
        blocked: current.is_some_and(|ledger_id| {
            model
                .session
                .disputes
                .iter()
                .any(|dispute| dispute.ledger_id == ledger_id)
        }),
    }
}

pub fn build(model: &Model) -> ViewModel {
    // Identity gate: without a selected identity we always show onboarding.
    let screen = if model.session.selected_entity.is_none() {
        Screen::Onboarding
    } else {
        model.session.screen
    };
    let entities: Vec<EntityVm> = model
        .entities
        .iter()
        .map(|entity| entity_vm(model, entity))
        .collect();
    let ledgers = model
        .ledgers
        .iter()
        .map(|ledger| LedgerSummaryVm {
            id: ledger.id,
            display_name: ledger.display_name.clone(),
            is_current: model.session.current_ledger == Some(ledger.id),
        })
        .collect::<Vec<_>>();
    let disputes = model
        .session
        .current_ledger
        .map(|ledger_id| {
            model
                .session
                .disputes
                .iter()
                .filter(|dispute| dispute.ledger_id == ledger_id)
                .map(|dispute| dispute_vm(model, dispute))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let located_activity = activity_entries(model);
    let group = model.session.current_ledger.and_then(|ledger_id| {
        model
            .ledgers
            .iter()
            .find(|ledger| ledger.id == ledger_id)
            .map(|ledger| build_group(model, ledger, !disputes.is_empty(), &located_activity))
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
    let selected_entity_name = model
        .session
        .selected_entity
        .map(|id| name_of(model, id))
        .unwrap_or_default();
    let new_ledger = NewLedgerVm {
        name: model.session.new_ledger.name.clone(),
        participants: model
            .entities
            .iter()
            .filter(|entity| !entity.removed)
            .map(|entity| ParticipantOptionVm {
                id: entity.id,
                display_name: entity.display_name.clone(),
                checked: model.session.new_ledger.participants.contains(&entity.id),
            })
            .collect(),
    };

    let draft_open = if model.session.draft_ledger.is_some()
        && model.session.draft_ledger == model.session.current_ledger
    {
        model.session.draft_open
    } else {
        None
    };

    let recovery_message =
        model
            .session
            .recovery_error
            .clone()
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
        pending: 0,
        error: model.session.error.clone(),
        load_error: model.session.load_error.clone(),
        ledger_load_error: model
            .session
            .failed_ledger
            .map(|ledger_id| LedgerLoadErrorVm { ledger_id }),
        loading_ledger: model.session.pending_ledger.is_some(),
        save_state: model.session.save_state,
        save_attempt_id: model.session.active_attempt.map(|attempt| attempt.id),
        recovery_message,
        recovery_action,
        can_cancel_save,
        selected_entity: model.session.selected_entity,
        selected_entity_name,
        entities,
        ledgers,
        new_ledger,
        group,
        editor: build_editor(model),
        draft_open,
        disputes,
        dispute_review,
        settle: build_settle(model),
        activity: located_activity
            .into_iter()
            .map(|entry| entry.row)
            .collect(),
    }
}
