//! Validation rules per `docs/spec/features.md`: every shared change is
//! checked before saving; on failure the error is returned and nothing is
//! saved. Error strings are the UI copy from `docs/spec/ui-copy.md` — plain
//! language, say what failed and what to do next.
//!
//! Members are group-local and duplicate display names are allowed: identity
//! is always the member UUID, so name validation only rejects empty names.

use std::collections::BTreeSet;
use std::str::FromStr;

use bigdecimal::BigDecimal;
use chrono::{DateTime, Utc};
use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Model;
use crate::accounting::MAX_DECIMAL_SCALE;
use crate::domain::{
    CustomShareDraft, Expense, ExpenseDraft, MoneySplit, Ratio, Split, SplitChoicesDraft,
    SplitKind, SplitMode,
};

/// Why a member cannot be removed from the currently loaded group. The
/// predicate and the command share this type; frontends never infer eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoveBlockReason {
    GroupNotLoaded,
    NotActiveMember,
    SelfMember,
    LastActiveMember,
    OpenDispute,
    ExpenseReference,
    SettlementReference,
}

/// Currencies selectable in this software version (fx-multi-currency design
/// D7). Hardcoded per version and only ever growing: older versions refuse
/// events using currencies they do not know rather than mis-validating them.
/// Replay accepts any well-formed currency string in synced history.
pub const SUPPORTED_CURRENCIES: &[&str] = &["EUR", "USD", "GBP", "CHF", "JPY"];
/// Largest accepted expense/settlement amount in currency units.
pub const MAX_AMOUNT: &str = "1000000000000.00";

pub(crate) fn amount_too_large(amount: &BigDecimal) -> bool {
    let (_, scale) = amount.as_bigint_and_scale();
    !(-MAX_DECIMAL_SCALE..=MAX_DECIMAL_SCALE).contains(&scale)
        || amount > &BigDecimal::from_str(MAX_AMOUNT).expect("valid maximum amount")
}

pub(crate) fn is_whole_payment_unit(amount: &BigDecimal) -> bool {
    let cents = crate::accounting::exact_decimal(amount) * BigInt::from(100);
    cents.denom() == &BigInt::from(1)
}

pub(crate) fn payment_unit_error(currency: &str) -> String {
    // Interim copy choice for the whole-cent rule in docs/spec/accounting.md.
    format!("The amount must be a whole number of {currency} cents.")
}

/// Parse user amount input as an exact decimal, accepting both comma and
/// period decimal separators, normalized to the canonical decimal form
/// (§12): "12,50" and "12.50" both parse to the canonical "12.5".
/// Thousands separators are not supported. Returns None when malformed.
pub(crate) fn parse_amount_input(text: &str) -> Option<BigDecimal> {
    let normalized = text.trim().replace(',', ".");
    BigDecimal::from_str(&normalized)
        .ok()
        .map(|amount| amount.normalized())
}

/// Validate a home currency choice against the allowed list
/// (fx-multi-currency design D6/D7).
pub fn validate_home_currency(currency: &str) -> Result<String, String> {
    let currency = currency.trim().to_string();
    if !SUPPORTED_CURRENCIES.contains(&currency.as_str()) {
        return Err(format!("Unsupported currency '{currency}'"));
    }
    Ok(currency)
}

/// Member display names are non-empty after trimming. Duplicate names are
/// allowed — records are distinguished by member UUID, never by name.
pub fn validate_person_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a name.".to_string());
    }
    Ok(name.to_string())
}

/// Parse one custom-share input: blank = excluded, "1/2" = ratio, "20" = fixed
/// amount in the expense currency.
pub(crate) fn parse_share_input(input: &str, currency: &str) -> Result<Option<SplitKind>, String> {
    let t = input.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if let Some((num, den)) = t.split_once('/') {
        let num = BigInt::from_str(num.trim())
            .map_err(|_| format!("'{t}' is not a valid ratio. Use e.g. 1/2"))?;
        let den = BigInt::from_str(den.trim())
            .map_err(|_| format!("'{t}' is not a valid ratio. Use e.g. 1/2"))?;
        return Ok(Some(SplitKind::Ratio(Ratio::new(num, den)?)));
    }
    let amount = BigDecimal::from_str(t)
        .map_err(|_| format!("'{t}' is not a valid amount or ratio. Use 20 or 1/2"))?
        // User input is normalized to the canonical decimal form (§12):
        // "12.50" is stored and emitted as "12.5".
        .normalized();
    if amount <= 0 {
        return Err(format!("'{t}' must be positive"));
    }
    if amount_too_large(&amount) {
        return Err("The amount is too large.".to_string());
    }
    if !is_whole_payment_unit(&amount) {
        return Err(payment_unit_error(currency));
    }
    Ok(Some(SplitKind::Fixed(amount)))
}

/// Whether a share input is an explicit zero ("0", "0.00"): in remainder
/// mode that excludes the member from the split instead of allocating zero.
pub(crate) fn is_zero_amount(input: &str) -> bool {
    BigDecimal::from_str(input.trim())
        .map(|amount| amount == 0)
        .unwrap_or(false)
}

/// Exact total checks shared by the custom-split arms: fixed shares alone must
/// cover the total exactly; with ratios the fixed sum must leave a remainder
/// and the ratios must total exactly 1.
fn check_custom_totals(
    draft: &ExpenseDraft,
    splits: &[Split],
    total: &BigDecimal,
) -> Result<(), String> {
    // Exact checks on the exact values — never on rounded previews.
    let fixed_sum: BigDecimal = splits
        .iter()
        .filter_map(|s| match &s.kind {
            SplitKind::Fixed(f) => Some(f.clone()),
            _ => None,
        })
        .fold(BigDecimal::from(0), |a, b| a + b);
    let has_ratio = splits.iter().any(|s| matches!(s.kind, SplitKind::Ratio(_)));
    if has_ratio {
        if fixed_sum >= *total {
            return Err(
                "The fixed shares already cover the total. Remove some or leave a remainder."
                    .to_string(),
            );
        }
        let ratio_sum: Ratio = splits
            .iter()
            .filter_map(|s| match &s.kind {
                SplitKind::Ratio(r) => Some(r.clone()),
                _ => None,
            })
            .try_fold(
                // Zero start bypasses `Ratio::new` (positive-only);
                // every partial sum after a real ratio is positive.
                Ratio {
                    numerator: BigInt::from(0),
                    denominator: BigInt::from(1),
                },
                |acc, r| {
                    Ratio::new(
                        acc.numerator * r.denominator.clone()
                            + r.numerator * acc.denominator.clone(),
                        acc.denominator * r.denominator,
                    )
                },
            )?;
        let one = Ratio::new(BigInt::from(1), BigInt::from(1)).unwrap();
        if ratio_sum != one {
            return Err(format!(
                "The ratios add up to {}, but must total 1. Adjust them.",
                ratio_sum
            ));
        }
    } else if fixed_sum != *total {
        return Err(format!(
            "Fixed shares add up to {}, but the total is {}. Make them match exactly.",
            crate::accounting::format_display(&fixed_sum, &draft.currency).0,
            crate::accounting::format_display(total, &draft.currency).0,
        ));
    }
    Ok(())
}

/// Remainder tail shared by both arms: with blank (Auto) rows the fixed sum
/// must leave a positive remainder that splits equally; without them the fixed
/// shares must match the total exactly.
fn finish_remainder_splits(
    draft: &ExpenseDraft,
    mut splits: Vec<Split>,
    blanks: Vec<Uuid>,
    total: &BigDecimal,
) -> Result<Vec<Split>, String> {
    let fixed_sum: BigDecimal = splits
        .iter()
        .filter_map(|s| match &s.kind {
            SplitKind::Fixed(f) => Some(f.clone()),
            _ => None,
        })
        .fold(BigDecimal::from(0), |a, b| a + b);
    if blanks.is_empty() {
        if fixed_sum != *total {
            return Err(format!(
                "Fixed shares add up to {}, but the total is {}. Make them match exactly.",
                crate::accounting::format_display(&fixed_sum, &draft.currency).0,
                crate::accounting::format_display(total, &draft.currency).0,
            ));
        }
    } else {
        if fixed_sum >= *total {
            return Err(
                "The fixed shares already cover the total. Remove some or leave a remainder."
                    .to_string(),
            );
        }
        let share = Ratio::equal_share(blanks.len())?;
        splits.extend(blanks.into_iter().map(|member_id| Split {
            member_id,
            kind: SplitKind::Ratio(share.clone()),
        }));
    }
    Ok(splits)
}

/// Memory arm of `build_splits`: validate the explicit row state (inclusion
/// bit + raw text) of the active choice before any legacy blank/zero
/// projection, so a checked manual blank is an error rather than a silent
/// exclusion and a typed zero shows checkbox guidance.
fn build_splits_from_choices(
    model: &Model,
    draft: &ExpenseDraft,
    choices: &SplitChoicesDraft,
    members: &[Uuid],
    total: &BigDecimal,
) -> Result<(Vec<Split>, SplitMode), String> {
    let name = |id: Uuid| model.member_name(id);
    match draft.split_mode {
        SplitMode::Equal => {
            let picked: Vec<Uuid> = choices
                .rows(SplitMode::Equal)
                .as_ref()
                .map(|rows| {
                    rows.iter()
                        .filter(|row| row.included)
                        .map(|row| row.member_id)
                        .collect()
                })
                .unwrap_or_default();
            let picked: Vec<Uuid> = picked.into_iter().filter(|p| members.contains(p)).collect();
            if picked.is_empty() {
                // Save is disabled in the UI; this is the fallback error.
                return Err("Select at least one participant.".to_string());
            }
            let n = picked.len();
            let ratio = Ratio::equal_share(n)?;
            Ok((
                picked
                    .into_iter()
                    .map(|member_id| Split {
                        member_id,
                        kind: SplitKind::Ratio(ratio.clone()),
                    })
                    .collect(),
                SplitMode::Equal,
            ))
        }
        SplitMode::Custom => {
            let rows = choices.rows(SplitMode::Custom).clone().unwrap_or_default();
            let mut splits: Vec<Split> = Vec::new();
            for row in &rows {
                if !members.contains(&row.member_id) || !row.included {
                    continue;
                }
                let input = row.input.trim();
                if input.is_empty() {
                    return Err(format!("Enter a share or uncheck {}.", name(row.member_id)));
                }
                if is_zero_amount(input) {
                    return Err(format!("Uncheck {} to exclude them.", name(row.member_id)));
                }
                if let Some(kind) = parse_share_input(input, &draft.currency)? {
                    splits.push(Split {
                        member_id: row.member_id,
                        kind,
                    });
                }
            }
            if splits.is_empty() {
                return Err("Select at least one participant.".to_string());
            }
            check_custom_totals(draft, &splits, total)?;
            Ok((splits, SplitMode::Custom))
        }
        SplitMode::Remainder => {
            let rows = choices
                .rows(SplitMode::Remainder)
                .clone()
                .unwrap_or_default();
            let mut splits: Vec<Split> = Vec::new();
            let mut blanks: Vec<Uuid> = Vec::new();
            for row in &rows {
                if !members.contains(&row.member_id) || !row.included {
                    continue;
                }
                let input = row.input.trim();
                if input.is_empty() {
                    blanks.push(row.member_id);
                    continue;
                }
                if is_zero_amount(input) {
                    return Err(format!("Uncheck {} to exclude them.", name(row.member_id)));
                }
                match parse_share_input(input, &draft.currency)? {
                    None => blanks.push(row.member_id),
                    Some(SplitKind::Fixed(amount)) => splits.push(Split {
                        member_id: row.member_id,
                        kind: SplitKind::Fixed(amount),
                    }),
                    Some(SplitKind::Ratio(_)) => {
                        return Err(format!(
                            "'{}' is a ratio — enter a fixed amount or leave blank to share the remainder.",
                            input
                        ));
                    }
                }
            }
            if splits.is_empty() && blanks.is_empty() {
                return Err("Select at least one participant.".to_string());
            }
            let splits = finish_remainder_splits(draft, splits, blanks, total)?;
            Ok((splits, SplitMode::Remainder))
        }
    }
}

/// Build the splits for a draft, validating the exact totals per
/// docs/spec/accounting.md#allocating-shares and the ui-copy error messages.
/// `members` are the group's active member IDs.
fn build_splits(
    model: &Model,
    draft: &ExpenseDraft,
    members: &[Uuid],
    total: &BigDecimal,
) -> Result<(Vec<Split>, SplitMode), String> {
    // When the split editor memory exists it is authoritative: the explicit
    // row state is validated before the legacy projection.
    if let Some(choices) = &draft.split_choices {
        return build_splits_from_choices(model, draft, choices, members, total);
    }
    // Payer and split membership are independent: the payer may be outside
    // the split (ui-screen-data invariant).
    match draft.split_mode {
        SplitMode::Equal => {
            let picked: Vec<Uuid> = draft
                .split_among
                .iter()
                .copied()
                .filter(|p| members.contains(p))
                .collect();
            if picked.is_empty() {
                // Save is disabled in the UI; this is the fallback error.
                return Err("Select at least one participant.".to_string());
            }
            let n = picked.len();
            let ratio = Ratio::equal_share(n)?;
            Ok((
                picked
                    .into_iter()
                    .map(|member_id| Split {
                        member_id,
                        kind: SplitKind::Ratio(ratio.clone()),
                    })
                    .collect(),
                SplitMode::Equal,
            ))
        }
        SplitMode::Custom => {
            let mut splits: Vec<Split> = Vec::new();
            for share in &draft.custom {
                if !members.contains(&share.member_id) {
                    continue;
                }
                if let Some(kind) = parse_share_input(&share.input, &draft.currency)? {
                    splits.push(Split {
                        member_id: share.member_id,
                        kind,
                    });
                }
            }
            if splits.is_empty() {
                return Err("Select at least one participant.".to_string());
            }
            check_custom_totals(draft, &splits, total)?;
            Ok((splits, SplitMode::Custom))
        }
        SplitMode::Remainder => {
            // Entered amounts are deducted from the total; every blank row
            // shares the remainder equally; an explicit 0 excludes the member.
            let mut splits: Vec<Split> = Vec::new();
            let mut blanks: Vec<Uuid> = Vec::new();
            for share in &draft.custom {
                if !members.contains(&share.member_id) {
                    continue;
                }
                if is_zero_amount(&share.input) {
                    continue;
                }
                match parse_share_input(&share.input, &draft.currency)? {
                    None => blanks.push(share.member_id),
                    Some(SplitKind::Fixed(amount)) => splits.push(Split {
                        member_id: share.member_id,
                        kind: SplitKind::Fixed(amount),
                    }),
                    Some(SplitKind::Ratio(_)) => {
                        return Err(format!(
                            "'{}' is a ratio — enter a fixed amount or leave blank to share the remainder.",
                            share.input.trim()
                        ));
                    }
                }
            }
            if splits.is_empty() && blanks.is_empty() {
                return Err("Select at least one participant.".to_string());
            }
            let splits = finish_remainder_splits(draft, splits, blanks, total)?;
            Ok((splits, SplitMode::Remainder))
        }
    }
}

/// Evaluate local member removal in the required order. Only the currently
/// loaded group's records are inspected; references in other groups cannot
/// block this operation and unloaded groups are never guessed about.
pub fn remove_block_reason(
    model: &Model,
    group_id: Uuid,
    member_id: Uuid,
) -> Option<RemoveBlockReason> {
    let group = model.group(group_id);
    if model.session.current_group != Some(group_id)
        || model.session.records_loaded_for != Some(group_id)
        || group.is_none()
    {
        return Some(RemoveBlockReason::GroupNotLoaded);
    }
    let group = group.expect("checked above");
    let member = group.member(member_id);
    if member.is_none() || member.is_some_and(|member| member.removed) {
        return Some(RemoveBlockReason::NotActiveMember);
    }
    if model.session.identities.get(&group_id) == Some(&member_id) {
        return Some(RemoveBlockReason::SelfMember);
    }
    if group.active_member_ids().len() <= 1 {
        return Some(RemoveBlockReason::LastActiveMember);
    }
    if model
        .disputes
        .iter()
        .chain(model.session.fixture_disputes.iter())
        .any(|dispute| dispute.group_id == group_id)
    {
        return Some(RemoveBlockReason::OpenDispute);
    }
    if model.expenses.iter().any(|expense| {
        expense.group_id == group_id
            && (expense.paid_by == member_id
                || expense
                    .money
                    .splits
                    .iter()
                    .any(|split| split.member_id == member_id))
    }) {
        return Some(RemoveBlockReason::ExpenseReference);
    }
    if model.settlements.iter().any(|settlement| {
        settlement.group_id == group_id
            && (settlement.from == member_id || settlement.to == member_id)
    }) {
        return Some(RemoveBlockReason::SettlementReference);
    }
    None
}

pub fn remove_block_reason_copy(reason: RemoveBlockReason, name: &str) -> String {
    match reason {
        RemoveBlockReason::GroupNotLoaded => {
            "This group is no longer available. Choose another group.".to_string()
        }
        RemoveBlockReason::NotActiveMember => {
            format!("{name} is no longer an active member of this group.")
        }
        RemoveBlockReason::SelfMember => "You can't remove yourself from this group.".to_string(),
        RemoveBlockReason::LastActiveMember => {
            "A group needs at least one active member.".to_string()
        }
        RemoveBlockReason::OpenDispute => {
            "Resolve the open conflict before removing members.".to_string()
        }
        RemoveBlockReason::ExpenseReference => {
            format!("{name} is included in an expense in this group.")
        }
        RemoveBlockReason::SettlementReference => {
            format!("{name} is included in a settlement in this group.")
        }
    }
}

/// Return the first field-level membership error in an open draft. Payer,
/// equal selections and every custom row are checked in both modes, including
/// inactive selections and blank rows, so switching modes cannot hide a removed
/// person or bypass explicit repair.
///
/// When the split editor memory exists, every visited choice is checked —
/// including inactive choices and suspended (unchecked) rows — so a removed
/// member blocks saving in every choice until an explicit repair removes the
/// UUID across choices. An ordinary uncheck never repairs.
pub fn draft_membership_error(
    model: &Model,
    group_id: Uuid,
    draft: &ExpenseDraft,
) -> Option<String> {
    let group = model.group(group_id)?;
    let active: BTreeSet<Uuid> = group.active_member_ids().into_iter().collect();
    let name = |id: Uuid| model.member_name(id);
    if let Some(payer) = draft.paid_by.filter(|id| !active.contains(id)) {
        return Some(format!(
            "{} is no longer in this group. Choose another payer.",
            name(payer)
        ));
    }
    if let Some(choices) = &draft.split_choices {
        for mode in [SplitMode::Equal, SplitMode::Custom, SplitMode::Remainder] {
            if let Some(rows) = choices.rows(mode)
                && let Some(row) = rows.iter().find(|row| !active.contains(&row.member_id))
            {
                return Some(format!(
                    "{} is no longer in this group. Review the split before saving.",
                    name(row.member_id)
                ));
            }
        }
        return None;
    }
    if let Some(id) = draft
        .split_among
        .iter()
        .copied()
        .find(|id| !active.contains(id))
    {
        return Some(format!(
            "{} is no longer in this group. Review the split before saving.",
            name(id)
        ));
    }
    if let Some(share) = draft
        .custom
        .iter()
        .find(|share| !active.contains(&share.member_id))
    {
        return Some(format!(
            "{} is no longer in this group. Review the split before saving.",
            name(share.member_id)
        ));
    }
    None
}

/// Build and validate an expense from the editor draft.
pub fn build_expense(
    model: &Model,
    group_id: Uuid,
    expense_id: Uuid,
    draft: &ExpenseDraft,
    preserve_datetime: Option<DateTime<Utc>>,
) -> Result<Expense, String> {
    let group = model
        .group(group_id)
        .ok_or_else(|| "This group is no longer available. Choose another group.".to_string())?;
    let members = group.active_member_ids();

    let paid_by = draft.paid_by.ok_or_else(|| "Choose who paid".to_string())?;
    if !members.contains(&paid_by) {
        let name = model.member_name(paid_by);
        return Err(format!(
            "{name} is no longer in this group. Choose another payer."
        ));
    }

    // Only the active choice's membership is validated here; cross-choice
    // stale references are caught by `draft_membership_error` before saving.
    // The inactive choices' inputs are kept so switching never discards work.
    let split_participants: Vec<Uuid> = match (&draft.split_choices, draft.split_mode) {
        (Some(choices), mode) => choices
            .rows(mode)
            .as_ref()
            .map(|rows| {
                rows.iter()
                    .filter(|row| row.included)
                    .map(|row| row.member_id)
                    .collect()
            })
            .unwrap_or_default(),
        (None, SplitMode::Equal) => draft.split_among.clone(),
        // Custom and remainder share the per-member rows; in remainder even blank
        // rows participate (they share the remainder).
        (None, SplitMode::Custom | SplitMode::Remainder) => {
            draft.custom.iter().map(|c| c.member_id).collect()
        }
    };
    let mut unique_participants = BTreeSet::new();
    if split_participants
        .iter()
        .any(|id| !unique_participants.insert(*id))
    {
        return Err("Duplicate participant in the split.".to_string());
    }
    for p in split_participants {
        if !members.contains(&p) {
            let name = model.member_name(p);
            return Err(format!(
                "{name} is no longer in this group. Review the split before saving."
            ));
        }
    }

    let currency = draft.currency.trim().to_string();
    if !SUPPORTED_CURRENCIES.contains(&currency.as_str()) {
        return Err(format!("Unsupported currency '{currency}'"));
    }

    let amount_text = draft.amount_text.trim();
    let amount = BigDecimal::from_str(amount_text)
        .map_err(|_| format!("The amount must be a positive number in {currency}."))?
        // User input is normalized to the canonical decimal form (§12):
        // "12.50" is stored and emitted as "12.5".
        .normalized();
    if amount <= 0 {
        return Err(format!(
            "The amount must be a positive number in {currency}."
        ));
    }
    if amount_too_large(&amount) {
        return Err("The amount is too large.".to_string());
    }

    // Optional manual conversion (fx-multi-currency design D2/D3): the
    // original amount, currency and rate are preserved, but the debt is
    // tracked in the converted currency at the frozen converted amount.
    let convert_currency = draft.convert_currency.trim().to_string();
    let (exchange_rate, converted_amount, converted_currency, tracking_amount) = if convert_currency
        .is_empty()
    {
        (None, None, None, amount.clone())
    } else {
        if !SUPPORTED_CURRENCIES.contains(&convert_currency.as_str()) {
            return Err(format!("Unsupported currency '{convert_currency}'"));
        }
        if convert_currency == currency {
            return Err(
                "The conversion currency must differ from the expense currency.".to_string(),
            );
        }
        let rate_text = draft.rate_text.trim();
        let rate_decimal = BigDecimal::from_str(rate_text)
            .map_err(|_| "Enter the rate as a positive number, for example 0.952".to_string())?;
        if rate_decimal <= 0 {
            return Err("The rate must be a positive number.".to_string());
        }
        let rate_exact = crate::accounting::exact_decimal(&rate_decimal);
        let rate = Ratio::new(rate_exact.numer().clone(), rate_exact.denom().clone())?;
        let converted = crate::accounting::round_to_payment_unit(
            &(crate::accounting::exact_decimal(&amount) * rate.rational()),
        )
        .normalized();
        if converted <= 0 {
            return Err("The converted amount must be positive.".to_string());
        }
        if amount_too_large(&converted) {
            return Err("The converted amount is too large.".to_string());
        }
        (
            Some(rate),
            Some(converted.clone()),
            Some(convert_currency),
            converted,
        )
    };

    let (splits, split_mode) = build_splits(model, draft, &members, &tracking_amount)?;

    // Time: the draft's RFC 3339 when valid, else now; an edit without a
    // changed time keeps the original timestamp.
    let datetime = if draft.datetime_text.trim().is_empty() {
        preserve_datetime.unwrap_or_else(Utc::now)
    } else {
        DateTime::parse_from_rfc3339(draft.datetime_text.trim())
            .map_err(|_| "The time must look like 2026-12-25 12:53".to_string())?
            .with_timezone(&Utc)
    };

    Ok(Expense {
        id: expense_id,
        group_id,
        description: draft.description.trim().to_string(),
        paid_by,
        currency,
        datetime,
        money: MoneySplit {
            amount,
            split_mode,
            splits,
            exchange_rate,
            converted_amount,
            converted_currency,
        },
    })
}

/// Validate a settlement payment in an explicit obligation currency: payer
/// and receiver are distinct, active members of the group, the currency is
/// supported, and the amount is a positive whole payment unit. The currency
/// is NOT derived from the group's home currency — a payment settles the
/// obligation in the currency it names (original currencies only, same-
/// currency rate-one entry — no FX input in this milestone).
pub fn validate_settlement_in_currency(
    model: &Model,
    group_id: Uuid,
    from: Uuid,
    to: Uuid,
    amount_text: &str,
    currency: &str,
) -> Result<(BigDecimal, String), String> {
    validate_settlement_parties(model, group_id, from, to)?;
    let currency = currency.trim();
    if !SUPPORTED_CURRENCIES.contains(&currency) {
        return Err(format!("Unsupported currency '{currency}'"));
    }
    let amount = parse_amount_input(amount_text)
        .ok_or_else(|| format!("The amount must be a positive number in {currency}."))?;
    if amount <= 0 {
        return Err(format!(
            "The amount must be a positive number in {currency}."
        ));
    }
    if amount_too_large(&amount) {
        return Err("The amount is too large.".to_string());
    }
    if !is_whole_payment_unit(&amount) {
        return Err(payment_unit_error(currency));
    }
    Ok((amount, currency.to_string()))
}

pub(crate) fn validate_settlement_parties(
    model: &Model,
    group_id: Uuid,
    from: Uuid,
    to: Uuid,
) -> Result<(), String> {
    if from == to {
        return Err("Payer and receiver must differ".to_string());
    }
    let Some(group) = model.group(group_id) else {
        return Err("This group is no longer available. Choose another group.".to_string());
    };
    for p in [from, to] {
        match group.member(p) {
            None => {
                return Err("Payer and receiver must be existing members".to_string());
            }
            Some(m) if m.removed => {
                return Err("Removed members cannot settle new payments".to_string());
            }
            _ => {}
        }
    }
    Ok(())
}

/// Validate a single transfer from a computed settlement plan. Same rules as
/// `validate_settlement_in_currency` but takes pre-parsed values instead of
/// text input. Used when proposing plans to ensure every transfer meets the
/// same membership, removed-member, and amount-limit rules as manual entry.
pub fn validate_plan_transfer(
    model: &Model,
    group_id: Uuid,
    from: Uuid,
    to: Uuid,
    amount: &BigDecimal,
    currency: &str,
) -> Result<(), String> {
    validate_settlement_parties(model, group_id, from, to)?;
    if amount <= &BigDecimal::from(0) {
        return Err(format!(
            "The amount must be a positive number in {currency}."
        ));
    }
    if amount_too_large(amount) {
        return Err("The amount is too large.".to_string());
    }
    if !is_whole_payment_unit(amount) {
        return Err(payment_unit_error(currency));
    }
    Ok(())
}

/// Validate an existing snapshot with the same rules as editor input. This is
/// used before applying a conflict version or injecting the e2e fixture.
pub fn validate_expense(model: &Model, expense: &Expense) -> Result<(), String> {
    let group = model
        .group(expense.group_id)
        .ok_or_else(|| "This group is no longer available. Choose another group.".to_string())?;
    let mut split_ids = BTreeSet::new();
    if expense
        .money
        .splits
        .iter()
        .any(|split| !split_ids.insert(split.member_id))
    {
        return Err("Duplicate participant in the split.".to_string());
    }
    // In remainder mode a member absent from the splits was excluded with an
    // explicit 0 — a blank row would mean "share the remainder", so the
    // rebuild must start from "0" to round-trip the exclusion.
    let excluded_input = if expense.money.split_mode == SplitMode::Remainder {
        "0".to_string()
    } else {
        String::new()
    };
    let mut custom: Vec<CustomShareDraft> = group
        .active_member_ids()
        .iter()
        .map(|member_id| CustomShareDraft {
            member_id: *member_id,
            input: excluded_input.clone(),
        })
        .collect();
    for split in &expense.money.splits {
        let input = match &split.kind {
            SplitKind::Fixed(amount) => amount.to_string(),
            // In remainder mode a ratio split is exactly a blank row (an equal
            // share of the remainder), so it round-trips through blank.
            SplitKind::Ratio(ratio) => {
                if expense.money.split_mode == SplitMode::Remainder {
                    String::new()
                } else {
                    ratio.to_string()
                }
            }
        };
        if let Some(share) = custom
            .iter_mut()
            .find(|share| share.member_id == split.member_id)
        {
            share.input = input;
        } else {
            custom.push(CustomShareDraft {
                member_id: split.member_id,
                input,
            });
        }
    }
    let draft = ExpenseDraft {
        description: expense.description.clone(),
        amount_text: expense.money.amount.to_string(),
        currency: expense.currency.clone(),
        convert_currency: expense.money.converted_currency.clone().unwrap_or_default(),
        rate_text: expense
            .money
            .exchange_rate
            .as_ref()
            .and_then(ratio_to_decimal_text)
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
        custom,
        // Rebuilt snapshots validate through the legacy representation only.
        split_choices: None,
        error: None,
    };
    let rebuilt = build_expense(
        model,
        expense.group_id,
        expense.id,
        &draft,
        Some(expense.datetime),
    )?;
    if rebuilt.money.splits != expense.money.splits
        || rebuilt.money.exchange_rate != expense.money.exchange_rate
        || rebuilt.money.converted_amount != expense.money.converted_amount
        || rebuilt.money.converted_currency != expense.money.converted_currency
    {
        return Err("That conflict version is no longer valid.".to_string());
    }
    Ok(())
}

/// Format a ratio as exact decimal text when its denominator is a product of
/// 2s and 5s — user-entered rates always are, since they are parsed from
/// decimal text. Returns None for non-terminating expansions.
pub fn ratio_to_decimal_text(ratio: &Ratio) -> Option<String> {
    let zero = BigInt::from(0);
    let two = BigInt::from(2);
    let five = BigInt::from(5);
    let mut denom = ratio.denominator.clone();
    let mut twos = 0i64;
    let mut fives = 0i64;
    while &denom % &two == zero {
        denom /= &two;
        twos += 1;
    }
    while &denom % &five == zero {
        denom /= &five;
        fives += 1;
    }
    if denom != BigInt::from(1) {
        return None;
    }
    let scale = twos.max(fives);
    let mut numer = ratio.numerator.clone();
    for _ in 0..(scale - twos) {
        numer *= &two;
    }
    for _ in 0..(scale - fives) {
        numer *= &five;
    }
    Some(BigDecimal::new(numer, scale).normalized().to_string())
}

/// The group's effective home currency: the explicit group setting when set,
/// otherwise derived from the first expense's tracking currency (EUR when the
/// group has no expenses yet) — fx-multi-currency design D6 as revised by D11.
/// Deriving (rather than defaulting to EUR) keeps existing non-EUR groups on
/// their own currency; the derivation is deterministic across devices because
/// every device replays the same event log.
pub fn group_currency(model: &Model, group_id: Uuid) -> String {
    model
        .group(group_id)
        .map(|group| {
            group.home_currency.clone().unwrap_or_else(|| {
                model
                    .expenses
                    .iter()
                    .find(|expense| expense.group_id == group_id)
                    .map(|expense| expense.tracking_currency().to_string())
                    .unwrap_or_else(|| "EUR".to_string())
            })
        })
        .unwrap_or_else(|| "EUR".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{DomainEvent, Group, Member};
    use crate::wire;

    fn model_with_group() -> (Model, Uuid, Uuid, Uuid) {
        let ana = Uuid::new_v4();
        let bo = Uuid::new_v4();
        let group_id = Uuid::new_v4();
        let model = Model {
            groups: vec![Group {
                id: group_id,
                display_name: "Lisbon".to_string(),
                home_currency: None,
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
            }],
            ..Model::default()
        };
        (model, ana, bo, group_id)
    }

    #[test]
    fn share_input_normalizes_trailing_zeros_to_the_canonical_form() {
        // "12.50" is user input, not wire: it is normalized on parse so the
        // stored and emitted value is canonical (§12).
        let Some(SplitKind::Fixed(amount)) =
            parse_share_input("12.50", "EUR").expect("valid input")
        else {
            panic!("expected a fixed share");
        };
        assert_eq!(amount.to_string(), "12.5");
        assert_eq!(
            parse_share_input("12.5", "EUR").expect("valid input"),
            parse_share_input("12.50", "EUR").expect("valid input")
        );
        // Non-amount inputs are unaffected.
        assert!(matches!(
            parse_share_input("1/2", "EUR").expect("valid ratio"),
            Some(SplitKind::Ratio(_))
        ));
        assert_eq!(parse_share_input("", "EUR").expect("blank"), None);
    }

    #[test]
    fn expense_input_normalizes_and_emits_canonical_decimals() {
        let (model, ana, bo, group_id) = model_with_group();
        let draft = ExpenseDraft {
            description: "Dinner".to_string(),
            amount_text: "12.50".to_string(),
            currency: "EUR".to_string(),
            convert_currency: String::new(),
            rate_text: String::new(),
            datetime_text: String::new(),
            paid_by: Some(ana),
            split_mode: SplitMode::Equal,
            split_among: vec![ana, bo],
            custom: Vec::new(),
            split_choices: None,
            error: None,
        };
        let expense =
            build_expense(&model, group_id, Uuid::new_v4(), &draft, None).expect("valid draft");
        // The stored value is canonical…
        assert_eq!(expense.money.amount.to_string(), "12.5");
        // …and the wire emission is canonical (§12), so the receiving
        // side's strict wire parse accepts our own events.
        let payload = wire::payload_to_wire(&DomainEvent::ExpenseCreated {
            expense: expense.clone(),
        });
        assert_eq!(
            payload["expense"]["money"]["amount"],
            serde_json::json!("12.5")
        );
        // The emitted payload round-trips through the strict wire parse.
        wire::payload_from_wire("expense.created", &payload).expect("canonical emission parses");

        // A custom fixed share normalizes the same way.
        let draft = ExpenseDraft {
            split_mode: SplitMode::Custom,
            custom: vec![
                CustomShareDraft {
                    member_id: ana,
                    input: "2.50".to_string(),
                },
                CustomShareDraft {
                    member_id: bo,
                    input: "10.00".to_string(),
                },
            ],
            ..draft
        };
        let expense =
            build_expense(&model, group_id, Uuid::new_v4(), &draft, None).expect("valid draft");
        let fixed: Vec<&BigDecimal> = expense
            .money
            .splits
            .iter()
            .filter_map(|split| match &split.kind {
                SplitKind::Fixed(amount) => Some(amount),
                _ => None,
            })
            .collect();
        assert_eq!(
            fixed.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            vec!["2.5".to_string(), "10".to_string()]
        );
    }

    #[test]
    fn settlement_input_normalizes_to_the_canonical_form() {
        let (model, ana, bo, group_id) = model_with_group();
        // Both decimal separators are accepted and normalize to the
        // canonical form (§12): "12,50" and "12.50" both emit "12.5".
        for text in ["12.50", "12,50"] {
            let (amount, currency) =
                validate_settlement_in_currency(&model, group_id, ana, bo, text, "EUR")
                    .expect("valid settlement");
            assert_eq!(currency, "EUR");
            assert_eq!(amount.to_string(), "12.5");
        }
        // The explicit currency is honored, not derived from the group.
        let (amount, currency) =
            validate_settlement_in_currency(&model, group_id, ana, bo, "12.50", "USD")
                .expect("valid USD settlement in an EUR-home group");
        assert_eq!(currency, "USD");
        assert_eq!(amount.to_string(), "12.5");
        // Unsupported currencies and sub-cent amounts are rejected.
        assert!(
            validate_settlement_in_currency(&model, group_id, ana, bo, "12.50", "THB").is_err()
        );
        assert!(
            validate_settlement_in_currency(&model, group_id, ana, bo, "0.001", "EUR").is_err()
        );
        // The normalized value emits canonically on the wire.
        let settlement = crate::domain::Settlement::same_currency(
            Uuid::new_v4(),
            group_id,
            ana,
            bo,
            amount,
            currency,
            Utc::now(),
        );
        let payload = wire::payload_to_wire(&DomainEvent::SettlementRecorded { settlement });
        assert_eq!(payload["settlement"]["amount"], serde_json::json!("12.5"));
        assert_eq!(
            payload["settlement"]["obligation_amount"],
            serde_json::json!("12.5")
        );
        wire::payload_from_wire("settlement.recorded", &payload)
            .expect("canonical emission parses");
    }

    fn remainder_draft(
        amount: &str,
        ana: Uuid,
        bo: Uuid,
        ana_input: &str,
        bo_input: &str,
    ) -> ExpenseDraft {
        ExpenseDraft {
            description: "Dinner".to_string(),
            amount_text: amount.to_string(),
            currency: "EUR".to_string(),
            convert_currency: String::new(),
            rate_text: String::new(),
            datetime_text: String::new(),
            paid_by: Some(ana),
            split_mode: SplitMode::Remainder,
            split_among: vec![ana, bo],
            custom: vec![
                CustomShareDraft {
                    member_id: ana,
                    input: ana_input.to_string(),
                },
                CustomShareDraft {
                    member_id: bo,
                    input: bo_input.to_string(),
                },
            ],
            split_choices: None,
            error: None,
        }
    }

    fn rated_draft(ana: Uuid, bo: Uuid, convert_currency: &str, rate_text: &str) -> ExpenseDraft {
        ExpenseDraft {
            description: "Dinner".to_string(),
            amount_text: "12.50".to_string(),
            currency: "EUR".to_string(),
            convert_currency: convert_currency.to_string(),
            rate_text: rate_text.to_string(),
            datetime_text: String::new(),
            paid_by: Some(ana),
            split_mode: SplitMode::Equal,
            split_among: vec![ana, bo],
            custom: Vec::new(),
            split_choices: None,
            error: None,
        }
    }

    #[test]
    fn remainder_mode_deducts_fixed_amounts_and_splits_the_remainder_equally() {
        let (model, ana, bo, group_id) = model_with_group();
        // Ana takes a fixed 4, Bo (blank) gets the whole remainder.
        let draft = remainder_draft("12", ana, bo, "4", "");
        let expense =
            build_expense(&model, group_id, Uuid::new_v4(), &draft, None).expect("valid draft");
        assert_eq!(expense.money.split_mode, SplitMode::Remainder);
        assert_eq!(expense.money.splits.len(), 2);
        assert!(
            matches!(&expense.money.splits[0].kind, SplitKind::Fixed(a) if a.to_string() == "4")
                && expense.money.splits[0].member_id == ana
        );
        assert!(
            matches!(&expense.money.splits[1].kind, SplitKind::Ratio(r) if r.to_string() == "1/1")
                && expense.money.splits[1].member_id == bo
        );
        // share_of: fixed first, ratio takes the remainder.
        assert_eq!(
            crate::accounting::share_of(&expense, bo),
            crate::accounting::exact_decimal(&BigDecimal::from(8))
        );

        // All blank: the remainder (the whole total) splits equally.
        let draft = remainder_draft("12", ana, bo, "", "");
        let expense =
            build_expense(&model, group_id, Uuid::new_v4(), &draft, None).expect("valid draft");
        assert!(
            expense
                .money
                .splits
                .iter()
                .all(|s| matches!(&s.kind, SplitKind::Ratio(r) if r.to_string() == "1/2"))
        );

        // An explicit 0 excludes the member: Ana is not in the split at all
        // and Bo (blank) takes the whole remainder.
        let draft = remainder_draft("12", ana, bo, "0.00", "");
        let expense =
            build_expense(&model, group_id, Uuid::new_v4(), &draft, None).expect("valid draft");
        assert_eq!(expense.money.splits.len(), 1);
        assert!(
            expense.money.splits[0].member_id == bo
                && matches!(&expense.money.splits[0].kind, SplitKind::Ratio(r) if r.to_string() == "1/1")
        );
        assert_eq!(
            crate::accounting::share_of(&expense, ana),
            crate::accounting::exact_decimal(&BigDecimal::from(0))
        );

        // The remainder split_mode round-trips through the wire format.
        let payload = wire::payload_to_wire(&DomainEvent::ExpenseCreated {
            expense: expense.clone(),
        });
        assert_eq!(
            payload["expense"]["money"]["split_mode"],
            serde_json::json!("remainder")
        );
        let parsed = wire::payload_from_wire("expense.created", &payload).expect("parses");
        let DomainEvent::ExpenseCreated { expense: back } = parsed else {
            panic!("expected expense.created");
        };
        assert_eq!(back, expense);
    }

    #[test]
    fn remainder_mode_rejects_ratio_inputs_and_overcovered_totals() {
        let (model, ana, bo, group_id) = model_with_group();
        // A ratio input is not a fixed amount.
        let draft = remainder_draft("12", ana, bo, "1/2", "");
        let err = build_expense(&model, group_id, Uuid::new_v4(), &draft, None)
            .expect_err("ratio rejected");
        assert!(
            err.contains("is a ratio — enter a fixed amount or leave blank"),
            "unexpected error: {err}"
        );

        // Fixed shares covering the total leave no remainder to split.
        let draft = remainder_draft("12", ana, bo, "12", "");
        let err = build_expense(&model, group_id, Uuid::new_v4(), &draft, None)
            .expect_err("covered total rejected");
        assert_eq!(
            err,
            "The fixed shares already cover the total. Remove some or leave a remainder."
        );

        // No blank rows: fixed shares must match the total exactly.
        let draft = remainder_draft("12", ana, bo, "5", "6");
        let err = build_expense(&model, group_id, Uuid::new_v4(), &draft, None)
            .expect_err("mismatched total rejected");
        assert!(
            err.contains("Make them match exactly."),
            "unexpected error: {err}"
        );

        // No blank rows and matching total is a valid fixed-only remainder split.
        let draft = remainder_draft("12", ana, bo, "5", "7");
        let expense =
            build_expense(&model, group_id, Uuid::new_v4(), &draft, None).expect("valid draft");
        assert_eq!(expense.money.split_mode, SplitMode::Remainder);
        assert!(
            expense
                .money
                .splits
                .iter()
                .all(|s| matches!(&s.kind, SplitKind::Fixed(_)))
        );

        // Every row at 0 excludes everyone: no participants remain.
        let draft = remainder_draft("12", ana, bo, "0", "0");
        let err = build_expense(&model, group_id, Uuid::new_v4(), &draft, None)
            .expect_err("all-zero draft rejected");
        assert_eq!(err, "Select at least one participant.");
    }

    #[test]
    fn remainder_mode_exclusion_round_trips_through_validate_expense() {
        let (model, ana, bo, group_id) = model_with_group();
        // Bo is excluded with an explicit 0 and is absent from the splits.
        let draft = remainder_draft("4", ana, bo, "4", "0");
        let expense =
            build_expense(&model, group_id, Uuid::new_v4(), &draft, None).expect("valid draft");
        assert!(
            expense
                .money
                .splits
                .iter()
                .all(|split| split.member_id != bo)
        );
        // Rebuilding the draft from the stored splits must keep Bo excluded
        // (a blank row would enroll Bo in the remainder).
        validate_expense(&model, &expense).expect("excluded member stays excluded");
    }

    #[test]
    fn rated_expense_freezes_the_converted_amount() {
        let (model, ana, bo, group_id) = model_with_group();
        let draft = rated_draft(ana, bo, "CHF", "0.952");
        let expense =
            build_expense(&model, group_id, Uuid::new_v4(), &draft, None).expect("valid draft");
        // 12.50 EUR at "1 EUR = 0.952 CHF" → tracked as CHF 11.90.
        assert_eq!(expense.money.converted_currency.as_deref(), Some("CHF"));
        assert_eq!(
            expense
                .money
                .converted_amount
                .as_ref()
                .map(|a| a.to_string()),
            Some("11.9".to_string())
        );
        assert_eq!(
            expense.money.exchange_rate,
            Some(Ratio::new(BigInt::from(119), BigInt::from(125)).unwrap())
        );
        assert_eq!(expense.tracking_currency(), "CHF");
        assert_eq!(expense.tracking_amount().to_string(), "11.9");
        assert!(expense.is_rated());
        // The original data is preserved.
        assert_eq!(expense.currency, "EUR");
        assert_eq!(expense.money.amount.to_string(), "12.5");
        // The emitted payload round-trips through the strict wire parse.
        let payload = wire::payload_to_wire(&DomainEvent::ExpenseCreated {
            expense: expense.clone(),
        });
        wire::payload_from_wire("expense.created", &payload).expect("canonical emission parses");
    }

    #[test]
    fn rated_expense_rejects_invalid_conversions() {
        let (model, ana, bo, group_id) = model_with_group();
        // Same-currency conversion.
        assert!(
            build_expense(
                &model,
                group_id,
                Uuid::new_v4(),
                &rated_draft(ana, bo, "EUR", "0.952"),
                None
            )
            .is_err()
        );
        // Unsupported conversion currency.
        assert!(
            build_expense(
                &model,
                group_id,
                Uuid::new_v4(),
                &rated_draft(ana, bo, "THB", "0.952"),
                None
            )
            .is_err()
        );
        // Unparseable and non-positive rates.
        assert!(
            build_expense(
                &model,
                group_id,
                Uuid::new_v4(),
                &rated_draft(ana, bo, "CHF", "abc"),
                None
            )
            .is_err()
        );
        assert!(
            build_expense(
                &model,
                group_id,
                Uuid::new_v4(),
                &rated_draft(ana, bo, "CHF", "0"),
                None
            )
            .is_err()
        );
        // Rate text without a conversion target is ignored (unrated expense).
        let mut draft = rated_draft(ana, bo, "", "0.952");
        draft.rate_text = "0.952".to_string();
        let expense =
            build_expense(&model, group_id, Uuid::new_v4(), &draft, None).expect("unrated");
        assert!(!expense.is_rated());
    }

    #[test]
    fn ratio_to_decimal_text_terminates_only_for_decimal_denominators() {
        assert_eq!(
            ratio_to_decimal_text(&Ratio::new(BigInt::from(119), BigInt::from(125)).unwrap()),
            Some("0.952".to_string())
        );
        assert_eq!(
            ratio_to_decimal_text(&Ratio::new(BigInt::from(1), BigInt::from(2)).unwrap()),
            Some("0.5".to_string())
        );
        assert_eq!(
            ratio_to_decimal_text(&Ratio::new(BigInt::from(1), BigInt::from(3)).unwrap()),
            None
        );
    }

    #[test]
    fn home_currency_defaults_to_eur_and_validates_against_the_allowed_list() {
        let (model, _ana, _bo, group_id) = model_with_group();
        assert_eq!(group_currency(&model, group_id), "EUR");
        assert_eq!(validate_home_currency(" CHF ").expect("valid"), "CHF");
        assert!(validate_home_currency("THB").is_err());
        assert!(validate_home_currency("").is_err());
    }

    #[test]
    fn unset_home_currency_derives_from_the_first_expense_tracking_currency() {
        let (mut model, ana, _bo, group_id) = model_with_group();
        let expense = |currency: &str, converted: Option<&str>| Expense {
            id: Uuid::new_v4(),
            group_id,
            description: "x".to_string(),
            paid_by: ana,
            currency: currency.to_string(),
            datetime: Utc::now(),
            money: MoneySplit {
                amount: BigDecimal::from_str("10").unwrap(),
                splits: vec![Split {
                    member_id: ana,
                    kind: SplitKind::Ratio(Ratio::equal_share(1).unwrap()),
                }],
                split_mode: SplitMode::Equal,
                exchange_rate: converted
                    .map(|_| Ratio::new(BigInt::from(1), BigInt::from(2)).unwrap()),
                converted_amount: converted.map(|_| BigDecimal::from_str("5").unwrap()),
                converted_currency: converted.map(|c| c.to_string()),
            },
        };
        // Unset + first expense unrated in CHF: home derives CHF (D6 revised
        // by D11 — existing non-EUR groups keep their currency).
        model.expenses.push(expense("CHF", None));
        assert_eq!(group_currency(&model, group_id), "CHF");
        // A rated expense derives its tracking (converted) currency, not the
        // original one.
        model.expenses.insert(0, expense("USD", Some("GBP")));
        assert_eq!(group_currency(&model, group_id), "GBP");
        // The explicit setting always wins over derivation.
        model.groups[0].home_currency = Some("EUR".to_string());
        assert_eq!(group_currency(&model, group_id), "EUR");
    }
}
