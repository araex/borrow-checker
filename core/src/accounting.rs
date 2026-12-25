//! Exact and payable balances per `docs/spec/accounting.md`.
//!
//! Balance = expenses paid − own shares + debt paid off − repayments received,
//! computed separately per ledger and original currency, kept exact as
//! [`BigDecimal`] throughout. Payable balances round to the smallest payment
//! unit (0.01) with the largest-remainder rule so the total stays zero.

use std::collections::HashMap;
use std::str::FromStr;

use bigdecimal::BigDecimal;
use num_bigint::BigInt;
use num_traits::ToPrimitive;
use uuid::Uuid;

use crate::domain::{Expense, Settlement, SplitKind};

/// The smallest payment unit we round to (e.g. CHF 0.01 / EUR 0.01).
pub const PAYMENT_UNIT: &str = "0.01";

/// Floor toward negative infinity, computed on the exact bigint representation
/// (bigdecimal has no inherent `floor`).
fn floor(x: &BigDecimal) -> BigDecimal {
    // value = digits × 10^-scale
    let (digits, scale) = x.as_bigint_and_scale();
    if scale <= 0 {
        return x.clone(); // already integral
    }
    let divisor = BigInt::from(10).pow(scale as u32);
    let q = &*digits / &divisor;
    let r = &*digits % &divisor;
    let q = if r != BigInt::from(0) && x < &BigDecimal::from(0) {
        q - BigInt::from(1)
    } else {
        q
    };
    // q is the floor in whole units — an integer.
    BigDecimal::from(q)
}

/// One entity's exact share of one expense: fixed allocations first, then
/// ratios divide the remainder (docs/spec/accounting.md#allocating-shares).
pub fn share_of(expense: &Expense, entity_id: Uuid) -> BigDecimal {
    let all_fixed: BigDecimal = expense
        .splits
        .iter()
        .filter_map(|s| match &s.kind {
            SplitKind::Fixed(f) => Some(f.clone()),
            _ => None,
        })
        .fold(BigDecimal::from(0), |acc, f| acc + f);
    let remainder = &expense.amount - &all_fixed;

    let mut share = BigDecimal::from(0);
    for split in &expense.splits {
        if split.entity_id != entity_id {
            continue;
        }
        match &split.kind {
            SplitKind::Fixed(f) => share += f,
            SplitKind::Ratio(r) => share += &remainder * &r.decimal(),
        }
    }
    share
}

/// Exact balances for one ledger: map of (entity, currency) → balance.
/// Positive means money is owed to that entity; all balances sum to zero.
pub fn exact_balances(
    ledger_id: Uuid,
    expenses: &[Expense],
    settlements: &[Settlement],
) -> HashMap<(Uuid, String), BigDecimal> {
    fn entry(
        balances: &mut HashMap<(Uuid, String), BigDecimal>,
        key: (Uuid, String),
    ) -> &mut BigDecimal {
        balances.entry(key).or_insert_with(|| BigDecimal::from(0))
    }

    let mut balances: HashMap<(Uuid, String), BigDecimal> = HashMap::new();
    for expense in expenses.iter().filter(|e| e.ledger_id == ledger_id) {
        for split in &expense.splits {
            let share = share_of(expense, split.entity_id);
            *entry(&mut balances, (split.entity_id, expense.currency.clone())) -= share;
        }
        *entry(&mut balances, (expense.paid_by, expense.currency.clone())) += &expense.amount;
    }

    for s in settlements.iter().filter(|s| s.ledger_id == ledger_id) {
        *entry(&mut balances, (s.from, s.currency.clone())) += &s.amount;
        *entry(&mut balances, (s.to, s.currency.clone())) -= &s.amount;
    }

    balances
}

/// Payable balances in payment units (cents), per
/// docs/spec/accounting.md#payable-balances:
///
/// 1. Express exact balances in payment units, round down toward −∞.
/// 2. Give one unit each to the largest fractional remainders until the sum
///    is zero, breaking ties by ascending entity UUID bytes.
///
/// Returns (entity, cents) pairs for one currency.
pub fn payable_balances(
    exact: &HashMap<(Uuid, String), BigDecimal>,
    currency: &str,
) -> Vec<(Uuid, i64)> {
    let unit = BigDecimal::from_str(PAYMENT_UNIT).expect("valid payment unit");
    let mut items: Vec<(Uuid, BigDecimal, BigDecimal)> = Vec::new(); // (id, floor, remainder)
    let mut floor_sum = BigDecimal::from(0);
    for ((entity_id, cur), balance) in exact {
        if cur != currency {
            continue;
        }
        let units = balance / &unit;
        let fl = floor(&units);
        let remainder = &units - &fl;
        floor_sum += &fl;
        items.push((*entity_id, fl, remainder));
    }
    // The exact balances sum to zero, so the deficit equals −floor_sum ≥ 0.
    let deficit = (-floor_sum).to_i64().expect("integral deficit");
    debug_assert!(deficit >= 0);

    // Largest fractional remainders first, ties by ascending UUID bytes.
    items.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    items
        .into_iter()
        .enumerate()
        .map(|(i, (id, floor, _))| {
            let cents = floor.to_i64().expect("integral floor");
            let extra = if (i as i64) < deficit { 1 } else { 0 };
            (id, cents + extra)
        })
        .collect()
}

/// Format cents as a decimal string with two fraction digits, e.g. `-33.34`.
pub fn format_cents(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let abs = cents.unsigned_abs();
    format!("{sign}{}.{:02}", abs / 100, abs % 100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Expense, Ratio, Split};
    use chrono::Utc;

    fn expense(id: Uuid, ledger: Uuid, paid_by: Uuid, amount: &str, splits: Vec<Split>) -> Expense {
        Expense {
            id,
            ledger_id: ledger,
            description: String::new(),
            paid_by,
            amount: BigDecimal::from_str(amount).unwrap(),
            currency: "CHF".to_string(),
            datetime: Utc::now(),
            splits,
        }
    }

    fn equal_splits(members: &[Uuid]) -> Vec<Split> {
        let n = members.len();
        members
            .iter()
            .map(|id| Split {
                entity_id: *id,
                kind: SplitKind::Ratio(Ratio::equal_share(n).unwrap()),
            })
            .collect()
    }

    #[test]
    fn a_pays_100_for_three_equally_exact_shares() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let ledger = Uuid::new_v4();
        let e = expense(Uuid::new_v4(), ledger, a, "100", equal_splits(&[a, b, c]));
        let balances = exact_balances(ledger, &[e], &[]);
        let third = BigDecimal::from_str("100").unwrap() / BigDecimal::from(3);
        assert_eq!(
            balances[&(a, "CHF".to_string())],
            BigDecimal::from(200) / BigDecimal::from(3)
        );
        assert_eq!(balances[&(b, "CHF".to_string())], -&third);
        assert_eq!(balances[&(c, "CHF".to_string())], -&third);
    }

    #[test]
    fn payable_balances_sum_to_zero_and_stay_within_a_cent() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let ledger = Uuid::new_v4();
        let e = expense(Uuid::new_v4(), ledger, a, "100", equal_splits(&[a, b, c]));
        let exact = exact_balances(ledger, &[e], &[]);
        let payable = payable_balances(&exact, "CHF");
        let sum: i64 = payable.iter().map(|(_, c)| c).sum();
        assert_eq!(sum, 0);
        for (id, cents) in &payable {
            let exact_cents =
                &exact[&(*id, "CHF".to_string())] / BigDecimal::from_str("0.01").unwrap();
            let diff = (&exact_cents - BigDecimal::from(*cents)).abs();
            assert!(diff < 1, "payable within one cent of exact");
        }
    }

    #[test]
    fn payable_floors_toward_minus_infinity_and_breaks_ties_by_uuid() {
        // Exact balances (in CHF) with fractional cents: a +6.665, b −3.335,
        // c −3.33. In cents: 666.5, −333.5, −333 → floors 666, −334, −333
        // (floor toward −∞), sum −1, deficit 1. Remainders .5, .5, 0: the tie
        // between a and b breaks by ascending UUID bytes, so a gets the unit.
        let mut ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        ids.sort();
        let (a, b, c) = (ids[0], ids[1], ids[2]);
        let mut exact = HashMap::new();
        exact.insert(
            (a, "CHF".to_string()),
            BigDecimal::from_str("6.665").unwrap(),
        );
        exact.insert(
            (b, "CHF".to_string()),
            BigDecimal::from_str("-3.335").unwrap(),
        );
        exact.insert(
            (c, "CHF".to_string()),
            BigDecimal::from_str("-3.33").unwrap(),
        );

        let mut payable = payable_balances(&exact, "CHF");
        payable.sort_by_key(|(id, _)| *id);
        assert_eq!(payable, vec![(a, 667), (b, -334), (c, -333)]);
        assert_eq!(payable.iter().map(|(_, c)| c).sum::<i64>(), 0);
    }

    #[test]
    fn settlement_moves_balance_from_payer_to_receiver() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let ledger = Uuid::new_v4();
        // Ana pays CHF 12 for herself and Bo, split equally (the shared case
        // from docs/architecture.md).
        let e = expense(Uuid::new_v4(), ledger, a, "12", equal_splits(&[a, b]));
        let mut balances = exact_balances(ledger, std::slice::from_ref(&e), &[]);
        assert_eq!(balances[&(a, "CHF".to_string())], BigDecimal::from(6));
        assert_eq!(balances[&(b, "CHF".to_string())], BigDecimal::from(-6));

        let s = Settlement {
            id: Uuid::new_v4(),
            ledger_id: ledger,
            from: b,
            to: a,
            amount: BigDecimal::from(6),
            currency: "CHF".to_string(),
            datetime: Utc::now(),
        };
        balances = exact_balances(ledger, &[e], &[s]);
        assert_eq!(balances[&(a, "CHF".to_string())], BigDecimal::from(0));
        assert_eq!(balances[&(b, "CHF".to_string())], BigDecimal::from(0));
    }

    #[test]
    fn fixed_shares_come_first_then_ratios_divide_the_rest() {
        // Spec example: 100, Alice fixed 20, Bob and Charlie half the rest → 20, 40, 40.
        let (alice, bob, charlie) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let ledger = Uuid::new_v4();
        let splits = vec![
            Split {
                entity_id: alice,
                kind: SplitKind::Fixed(BigDecimal::from(20)),
            },
            Split {
                entity_id: bob,
                kind: SplitKind::Ratio(Ratio::new(1.into(), 2.into()).unwrap()),
            },
            Split {
                entity_id: charlie,
                kind: SplitKind::Ratio(Ratio::new(1.into(), 2.into()).unwrap()),
            },
        ];
        let e = expense(Uuid::new_v4(), ledger, alice, "100", splits);
        assert_eq!(share_of(&e, alice), BigDecimal::from(20));
        assert_eq!(share_of(&e, bob), BigDecimal::from(40));
        assert_eq!(share_of(&e, charlie), BigDecimal::from(40));
    }

    #[test]
    fn format_cents_formats_two_fraction_digits() {
        assert_eq!(format_cents(0), "0.00");
        assert_eq!(format_cents(5), "0.05");
        assert_eq!(format_cents(-3334), "-33.34");
        assert_eq!(format_cents(10000), "100.00");
    }
}
