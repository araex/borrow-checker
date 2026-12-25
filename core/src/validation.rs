//! Validation rules per `docs/spec/features.md`: every shared change is
//! checked before saving; on failure the error is returned and nothing is
//! saved.

use std::str::FromStr;

use bigdecimal::BigDecimal;
use chrono::Utc;
use uuid::Uuid;

use crate::Model;
use crate::domain::ExpenseDraft;
use crate::domain::{Entity, Expense, Ledger, Ratio, Split, SplitKind};

/// Entity display names are non-empty and unique within the group
/// (tombstones included, so history stays unambiguous).
pub fn validate_entity_name(
    entities: &[Entity],
    name: &str,
    ignore: Option<Uuid>,
) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Name must not be empty".to_string());
    }
    if entities
        .iter()
        .any(|e| Some(e.id) != ignore && e.display_name == name)
    {
        return Err(format!("The name '{name}' is already taken"));
    }
    Ok(name.to_string())
}

/// Ledger participants must be existing, non-removed group entities.
pub fn validate_participants(model: &Model, participants: &[Uuid]) -> Result<(), String> {
    if participants.is_empty() {
        return Err("Pick at least one participant".to_string());
    }
    for p in participants {
        let Some(entity) = model.entities.iter().find(|e| e.id == *p) else {
            return Err("Unknown participant".to_string());
        };
        if entity.removed {
            return Err(format!(
                "'{}' was removed from the group",
                entity.display_name
            ));
        }
    }
    let mut dedup = participants.to_vec();
    dedup.sort();
    dedup.dedup();
    if dedup.len() != participants.len() {
        return Err("Duplicate participants".to_string());
    }
    Ok(())
}

/// Build and validate an expense from the form draft. The MVP UI splits
/// equally among the chosen participants; the core keeps `splits` as a list
/// so fixed/ratio kinds slot in later without a schema change.
pub fn build_expense(
    model: &Model,
    ledger_id: Uuid,
    expense_id: Uuid,
    draft: &ExpenseDraft,
) -> Result<Expense, String> {
    let ledger = model
        .ledgers
        .iter()
        .find(|l| l.id == ledger_id)
        .ok_or_else(|| "Unknown ledger".to_string())?;

    let paid_by = draft.paid_by.ok_or_else(|| "Choose who paid".to_string())?;
    if !ledger.participants.contains(&paid_by) {
        return Err("The payer must be a participant of the ledger".to_string());
    }
    if model
        .entities
        .iter()
        .find(|e| e.id == paid_by)
        .is_some_and(|e| e.removed)
    {
        return Err("The payer was removed from the group".to_string());
    }

    if draft.split_among.is_empty() {
        return Err("Choose at least one person to split among".to_string());
    }
    for p in &draft.split_among {
        if !ledger.participants.contains(p) {
            return Err("Split participants must belong to the ledger".to_string());
        }
        if model
            .entities
            .iter()
            .find(|e| e.id == *p)
            .is_some_and(|e| e.removed)
        {
            return Err("Removed members cannot be in new splits".to_string());
        }
    }

    let amount = BigDecimal::from_str(draft.amount_text.trim())
        .map_err(|_| format!("'{}' is not a valid amount", draft.amount_text.trim()))?;
    if amount <= 0 {
        return Err("The amount must be greater than zero".to_string());
    }

    // Equal split: each chosen participant gets ratio 1/n of the amount.
    let n = draft.split_among.len();
    let ratio = Ratio::equal_share(n)?;
    let splits: Vec<Split> = draft
        .split_among
        .iter()
        .map(|entity_id| Split {
            entity_id: *entity_id,
            kind: SplitKind::Ratio(ratio.clone()),
        })
        .collect();

    Ok(Expense {
        id: expense_id,
        ledger_id,
        description: draft.description.clone(),
        paid_by,
        amount,
        // MVP: EUR is the only selectable currency.
        currency: "EUR".to_string(),
        datetime: Utc::now(),
        splits,
    })
}

/// Validate a settlement: payer and receiver are distinct, non-removed
/// participants of the ledger, and the amount is a positive decimal in the
/// ledger's currency (same-currency only in the MVP — no FX).
pub fn validate_settlement(
    model: &Model,
    ledger: &Ledger,
    from: Uuid,
    to: Uuid,
    amount_text: &str,
) -> Result<(BigDecimal, String), String> {
    if from == to {
        return Err("Payer and receiver must differ".to_string());
    }
    for p in [from, to] {
        if !ledger.participants.contains(&p) {
            return Err("Payer and receiver must be participants of the ledger".to_string());
        }
        if model
            .entities
            .iter()
            .find(|e| e.id == p)
            .is_some_and(|e| e.removed)
        {
            return Err("Removed members cannot settle new payments".to_string());
        }
    }
    let amount = BigDecimal::from_str(amount_text.trim())
        .map_err(|_| format!("'{amount_text}' is not a valid amount"))?;
    if amount <= 0 {
        return Err("The amount must be greater than zero".to_string());
    }
    let currency = model
        .expenses
        .iter()
        .find(|e| e.ledger_id == ledger.id)
        .map(|e| e.currency.clone())
        .unwrap_or_else(|| "EUR".to_string());
    Ok((amount, currency))
}
