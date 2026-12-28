//! Exact and payable balances per `docs/spec/accounting.md`.
//!
//! Decimal amounts and ratio shares are converted to normalized `BigInt`
//! rationals before any arithmetic. No reciprocal is pre-rounded: display
//! rounding happens once, directly on the exact rational value.

use std::collections::{BTreeSet, HashMap};

use bigdecimal::BigDecimal;
use num_bigint::BigInt;
use uuid::Uuid;

use crate::domain::{Expense, Settlement, SplitKind};

/// An exact rational amount used by accounting and screen previews.
pub type Exact = num_rational::Ratio<BigInt>;

/// The smallest payment unit we round to (e.g. CHF 0.01 / EUR 0.01).
pub const PAYMENT_UNIT: &str = "0.01";
/// Validated inputs never exceed this scale. Legacy out-of-range values are
/// clamped for display rather than allocating an unbounded power of ten.
pub const MAX_DECIMAL_SCALE: i64 = 1000;

fn pow10(exponent: i64) -> BigInt {
    let exponent = exponent.clamp(0, MAX_DECIMAL_SCALE) as u32;
    BigInt::from(10).pow(exponent)
}

/// Convert a decimal exactly for validated inputs. Out-of-range legacy scales
/// are clamped to avoid excessive allocation; new input is rejected by
/// validation before it reaches accounting.
pub fn exact_decimal(value: &BigDecimal) -> Exact {
    let (digits, scale) = value.as_bigint_and_scale();
    let digits = digits.into_owned();
    if scale >= 0 {
        Exact::new(digits, pow10(scale))
    } else {
        Exact::from_integer(digits * pow10(scale.saturating_neg()))
    }
}

fn zero() -> Exact {
    Exact::from_integer(BigInt::from(0))
}

/// One member's exact share of one expense: fixed allocations first, then
/// ratios divide the remainder (docs/spec/accounting.md#allocating-shares).
pub fn share_of(expense: &Expense, member_id: Uuid) -> Exact {
    // Keep the first split per entity even for a hand-crafted document that
    // bypassed hydration, so fixed sums and shares are never double-counted.
    let mut seen = BTreeSet::new();
    let all_fixed = expense
        .money
        .splits
        .iter()
        .filter(|split| seen.insert(split.member_id))
        .fold(zero(), |sum, split| match &split.kind {
            SplitKind::Fixed(amount) => sum + exact_decimal(amount),
            SplitKind::Ratio(_) => sum,
        });
    let remainder = exact_decimal(expense.tracking_amount()) - all_fixed;

    let Some(split) = expense
        .money
        .splits
        .iter()
        .find(|split| split.member_id == member_id)
    else {
        return zero();
    };
    match &split.kind {
        SplitKind::Fixed(amount) => exact_decimal(amount),
        SplitKind::Ratio(ratio) => {
            remainder * Exact::new(ratio.numerator.clone(), ratio.denominator.clone())
        }
    }
}

/// Exact balances for one group: map of (member, currency) → balance.
/// Positive means money is owed to that member; valid balances sum to zero.
/// Settlements move the converted OBLIGATION (what the payment settles in the
/// ledger), not the actual amount paid. Each expense contributes in its
/// **tracking currency** — the converted currency when the expense carries a
/// manual rate, else its own currency (fx-multi-currency design).
pub fn exact_balances(
    group_id: Uuid,
    expenses: &[Expense],
    settlements: &[Settlement],
) -> HashMap<(Uuid, String), Exact> {
    fn entry(balances: &mut HashMap<(Uuid, String), Exact>, key: (Uuid, String)) -> &mut Exact {
        balances.entry(key).or_insert_with(zero)
    }

    let mut balances: HashMap<(Uuid, String), Exact> = HashMap::new();
    for expense in expenses.iter().filter(|e| e.group_id == group_id) {
        let currency = expense.tracking_currency().to_string();
        let mut seen = BTreeSet::new();
        for split in expense
            .money
            .splits
            .iter()
            .filter(|split| seen.insert(split.member_id))
        {
            let share = share_of(expense, split.member_id);
            *entry(&mut balances, (split.member_id, currency.clone())) -= share;
        }
        *entry(&mut balances, (expense.paid_by, currency)) +=
            exact_decimal(expense.tracking_amount());
    }

    for settlement in settlements.iter().filter(|s| s.group_id == group_id) {
        *entry(
            &mut balances,
            (settlement.from, settlement.obligation_currency.clone()),
        ) += exact_decimal(&settlement.obligation_amount);
        *entry(
            &mut balances,
            (settlement.to, settlement.obligation_currency.clone()),
        ) -= exact_decimal(&settlement.obligation_amount);
    }

    balances
}

/// Floor a rational toward negative infinity without floating point.
fn floor_rational(value: &Exact) -> BigInt {
    let quotient = value.numer() / value.denom();
    let remainder = value.numer() % value.denom();
    if remainder != BigInt::from(0) && value < &zero() {
        quotient - BigInt::from(1)
    } else {
        quotient
    }
}

/// Payable balances in payment units (cents), per
/// docs/spec/accounting.md#payable-balances. BigInt cents avoid overflow for
/// large valid amounts and exact rational remainders avoid reciprocal error.
pub fn payable_balances(
    exact: &HashMap<(Uuid, String), Exact>,
    currency: &str,
) -> Vec<(Uuid, BigInt)> {
    let hundred = Exact::from_integer(BigInt::from(100));
    let mut items: Vec<(Uuid, BigInt, Exact)> = Vec::new(); // id, floor, remainder
    let mut floor_sum = BigInt::from(0);
    for ((member_id, cur), balance) in exact {
        if cur != currency {
            continue;
        }
        let units = balance * &hundred;
        let floor = floor_rational(&units);
        let remainder = units - Exact::from_integer(floor.clone());
        floor_sum += &floor;
        items.push((*member_id, floor, remainder));
    }

    // Valid domain balances sum to zero, making this nonnegative and smaller
    // than the row count. Clamp malformed legacy maps instead of panicking in
    // a debug assertion while rendering.
    let mut remaining = (-floor_sum).max(BigInt::from(0));
    items.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    items
        .into_iter()
        .map(|(id, floor, _)| {
            if remaining > BigInt::from(0) {
                remaining -= 1;
                (id, floor + 1)
            } else {
                (id, floor)
            }
        })
        .collect()
}

/// Format cents as a decimal string with two fraction digits, e.g. `-33.34`.
pub fn format_cents(cents: i64) -> String {
    format_cents_bigint(&BigInt::from(cents))
}

/// BigInt form used by payable balances and exact display rounding.
pub fn format_cents_bigint(cents: &BigInt) -> String {
    let negative = *cents < BigInt::from(0);
    let abs = if negative { -cents } else { cents.clone() };
    let hundred = BigInt::from(100);
    format!(
        "{}{}.{:02}",
        if negative { "-" } else { "" },
        &abs / &hundred,
        &abs % &hundred
    )
}

/// Round an exact rational to `scale` fraction digits, ties to even, using
/// only BigInt arithmetic. Returns the scaled integer and whether rounding
/// changed the value.
pub fn round_half_even_rational(value: &Exact, scale: u32) -> (BigInt, bool) {
    let scale = scale.min(MAX_DECIMAL_SCALE as u32);
    let scaled = value * Exact::from_integer(pow10(i64::from(scale)));
    let negative = scaled.numer() < &BigInt::from(0);
    let numerator = if negative {
        -scaled.numer()
    } else {
        scaled.numer().clone()
    };
    let denominator = scaled.denom();
    let quotient = &numerator / denominator;
    let remainder = &numerator % denominator;
    let twice_remainder = &remainder * 2;
    let rounded = if twice_remainder > *denominator
        || (twice_remainder == *denominator && &quotient % BigInt::from(2) != BigInt::from(0))
    {
        quotient + 1
    } else {
        quotient
    };
    let signed = if negative { -rounded } else { rounded };
    (signed, remainder != BigInt::from(0))
}

fn round_half_even_scaled(value: &BigDecimal, scale: u32) -> (BigInt, bool) {
    round_half_even_rational(&exact_decimal(value), scale)
}

/// Round an exact rational to the payment unit (0.01), ties to even, returning
/// a BigDecimal. Used for converted amounts, which are frozen at entry and
/// validated exactly on replay (fx-multi-currency design D3).
pub fn round_to_payment_unit(value: &Exact) -> BigDecimal {
    let (cents, _) = round_half_even_rational(value, 2);
    BigDecimal::new(cents, 2)
}

/// Format a decimal for display: nearest payment unit (0.01), ties to even.
pub fn format_display(amount: &BigDecimal, currency: &str) -> (String, bool) {
    let (cents, approximate) = round_half_even_scaled(amount, 2);
    (
        format!("{} {}", format_cents_bigint(&cents), currency),
        approximate,
    )
}

/// Format an exact rational directly, including non-terminating shares.
pub fn format_rational_display(amount: &Exact, currency: &str) -> (String, bool) {
    let (cents, approximate) = round_half_even_rational(amount, 2);
    (
        format!("{} {}", format_cents_bigint(&cents), currency),
        approximate,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{MoneySplit, Ratio, Split, SplitMode};
    use chrono::Utc;
    use num_traits::Signed;
    use std::str::FromStr;

    fn expense(id: Uuid, group: Uuid, paid_by: Uuid, amount: &str, splits: Vec<Split>) -> Expense {
        Expense {
            id,
            group_id: group,
            description: String::new(),
            paid_by,
            currency: "CHF".to_string(),
            datetime: Utc::now(),
            money: MoneySplit {
                amount: BigDecimal::from_str(amount).unwrap(),
                split_mode: SplitMode::Equal,
                splits,
                exchange_rate: None,
                converted_amount: None,
                converted_currency: None,
            },
        }
    }

    fn equal_splits(members: &[Uuid]) -> Vec<Split> {
        let n = members.len();
        members
            .iter()
            .map(|id| Split {
                member_id: *id,
                kind: SplitKind::Ratio(Ratio::equal_share(n).unwrap()),
            })
            .collect()
    }

    #[test]
    fn a_pays_100_for_three_equally_exact_shares() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        let e = expense(Uuid::new_v4(), group, a, "100", equal_splits(&[a, b, c]));
        let balances = exact_balances(group, &[e], &[]);
        let third = Exact::new(BigInt::from(100), BigInt::from(3));
        assert_eq!(
            balances[&(a, "CHF".to_string())],
            Exact::new(BigInt::from(200), BigInt::from(3))
        );
        assert_eq!(balances[&(b, "CHF".to_string())], -&third);
        assert_eq!(balances[&(c, "CHF".to_string())], -&third);
    }

    #[test]
    fn payable_balances_sum_to_zero_and_stay_within_a_cent() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        let e = expense(Uuid::new_v4(), group, a, "100", equal_splits(&[a, b, c]));
        let exact = exact_balances(group, &[e], &[]);
        let payable = payable_balances(&exact, "CHF");
        let sum: BigInt = payable.iter().map(|(_, cents)| cents.clone()).sum();
        assert_eq!(sum, BigInt::from(0));
        for (id, cents) in &payable {
            let exact_cents = &exact[&(*id, "CHF".to_string())] * BigInt::from(100);
            let diff = (exact_cents - Exact::from_integer(cents.clone())).abs();
            assert!(diff < Exact::from_integer(BigInt::from(1)));
        }
    }

    #[test]
    fn payable_floors_toward_minus_infinity_and_breaks_ties_by_uuid() {
        let mut ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        ids.sort();
        let (a, b, c) = (ids[0], ids[1], ids[2]);
        let mut exact = HashMap::new();
        exact.insert(
            (a, "CHF".to_string()),
            exact_decimal(&BigDecimal::from_str("6.665").unwrap()),
        );
        exact.insert(
            (b, "CHF".to_string()),
            exact_decimal(&BigDecimal::from_str("-3.335").unwrap()),
        );
        exact.insert(
            (c, "CHF".to_string()),
            exact_decimal(&BigDecimal::from_str("-3.33").unwrap()),
        );

        let mut payable = payable_balances(&exact, "CHF");
        payable.sort_by_key(|(id, _)| *id);
        assert_eq!(
            payable,
            vec![
                (a, BigInt::from(667)),
                (b, BigInt::from(-334)),
                (c, BigInt::from(-333)),
            ]
        );
        assert_eq!(
            payable
                .iter()
                .map(|(_, cents)| cents.clone())
                .sum::<BigInt>(),
            BigInt::from(0)
        );
    }

    #[test]
    fn settlement_moves_balance_from_payer_to_receiver() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        let e = expense(Uuid::new_v4(), group, a, "12", equal_splits(&[a, b]));
        let mut balances = exact_balances(group, std::slice::from_ref(&e), &[]);
        assert_eq!(
            balances[&(a, "CHF".to_string())],
            Exact::from_integer(6.into())
        );
        assert_eq!(
            balances[&(b, "CHF".to_string())],
            Exact::from_integer((-6).into())
        );

        let settlement = Settlement::same_currency(
            Uuid::new_v4(),
            group,
            b,
            a,
            BigDecimal::from(6),
            "CHF".to_string(),
            Utc::now(),
        );
        balances = exact_balances(group, &[e], &[settlement]);
        assert_eq!(balances[&(a, "CHF".to_string())], zero());
        assert_eq!(balances[&(b, "CHF".to_string())], zero());
    }

    #[test]
    fn fixed_shares_come_first_then_ratios_divide_the_rest() {
        let (alice, bob, charlie) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        let splits = vec![
            Split {
                member_id: alice,
                kind: SplitKind::Fixed(BigDecimal::from(20)),
            },
            Split {
                member_id: bob,
                kind: SplitKind::Ratio(Ratio::new(1.into(), 2.into()).unwrap()),
            },
            Split {
                member_id: charlie,
                kind: SplitKind::Ratio(Ratio::new(1.into(), 2.into()).unwrap()),
            },
        ];
        let e = expense(Uuid::new_v4(), group, alice, "100", splits);
        assert_eq!(share_of(&e, alice), Exact::from_integer(20.into()));
        assert_eq!(share_of(&e, bob), Exact::from_integer(40.into()));
        assert_eq!(share_of(&e, charlie), Exact::from_integer(40.into()));
    }

    #[test]
    fn format_cents_formats_two_fraction_digits() {
        assert_eq!(format_cents(0), "0.00");
        assert_eq!(format_cents(5), "0.05");
        assert_eq!(format_cents(-3334), "-33.34");
        assert_eq!(format_cents(10000), "100.00");
    }

    #[test]
    fn display_rounding_is_half_even_and_marks_approximation() {
        assert_eq!(
            format_display(&BigDecimal::from_str("0.125").unwrap(), "EUR"),
            ("0.12 EUR".to_string(), true)
        );
        assert_eq!(
            format_display(&BigDecimal::from_str("0.135").unwrap(), "EUR"),
            ("0.14 EUR".to_string(), true)
        );
        assert_eq!(
            format_display(&BigDecimal::from_str("-0.125").unwrap(), "EUR"),
            ("-0.12 EUR".to_string(), true)
        );
        assert_eq!(
            format_display(&BigDecimal::from_str("6.00").unwrap(), "EUR"),
            ("6.00 EUR".to_string(), false)
        );
    }

    #[test]
    fn ratio_share_rounds_once_without_pre_rounding() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        let e = expense(Uuid::new_v4(), group, a, "0.045", equal_splits(&[a, b, c]));
        let share = share_of(&e, b);
        assert_eq!(share, Exact::new(BigInt::from(3), BigInt::from(200)));
        assert_eq!(
            format_rational_display(&share, "EUR"),
            ("0.02 EUR".to_string(), true)
        );
    }

    #[test]
    fn hundred_split_three_payable_matches_spec() {
        let mut ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        ids.sort();
        let (a, b, c) = (ids[0], ids[1], ids[2]);
        let group = Uuid::new_v4();
        let e = expense(Uuid::new_v4(), group, a, "100", equal_splits(&[a, b, c]));
        let exact = exact_balances(group, &[e], &[]);
        let mut payable = payable_balances(&exact, "CHF");
        payable.sort_by_key(|(id, _)| *id);
        assert_eq!(
            payable,
            vec![
                (a, BigInt::from(6667)),
                (b, BigInt::from(-3333)),
                (c, BigInt::from(-3334)),
            ]
        );
    }

    #[test]
    fn large_allowed_payable_amount_formats_with_bigint_cents() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        let e = expense(
            Uuid::new_v4(),
            group,
            a,
            "1000000000000.00",
            vec![Split {
                member_id: b,
                kind: SplitKind::Ratio(Ratio::equal_share(1).unwrap()),
            }],
        );
        let exact = exact_balances(group, &[e], &[]);
        let payable = payable_balances(&exact, "CHF");
        let a_cents = &payable.iter().find(|(id, _)| *id == a).unwrap().1;
        assert_eq!(format_cents_bigint(a_cents), "1000000000000.00");
        assert_eq!(
            payable
                .iter()
                .map(|(_, cents)| cents.clone())
                .sum::<BigInt>(),
            BigInt::from(0)
        );
    }

    #[test]
    fn excessive_scale_and_invalid_balance_maps_do_not_panic() {
        let huge_scale = BigDecimal::new(BigInt::from(1), 1001);
        assert_eq!(format_display(&huge_scale, "EUR").0, "0.00 EUR");

        let mut invalid = HashMap::new();
        invalid.insert(
            (Uuid::new_v4(), "EUR".to_string()),
            Exact::from_integer(BigInt::from(1)),
        );
        assert_eq!(payable_balances(&invalid, "EUR").len(), 1);
    }

    #[test]
    fn duplicate_split_ids_are_counted_once() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        let half = Ratio::equal_share(2).unwrap();
        let e = expense(
            Uuid::new_v4(),
            group,
            a,
            "12",
            vec![
                Split {
                    member_id: a,
                    kind: SplitKind::Ratio(half.clone()),
                },
                Split {
                    member_id: a,
                    kind: SplitKind::Ratio(half.clone()),
                },
                Split {
                    member_id: b,
                    kind: SplitKind::Ratio(half),
                },
            ],
        );

        assert_eq!(share_of(&e, a), Exact::from_integer(6.into()));
        let balances = exact_balances(group, &[e], &[]);
        assert_eq!(
            balances[&(a, "CHF".to_string())],
            Exact::from_integer(6.into())
        );
        assert_eq!(
            balances[&(b, "CHF".to_string())],
            Exact::from_integer((-6).into())
        );
        let sum = balances.values().fold(zero(), |sum, value| sum + value);
        assert_eq!(sum, zero());
    }
}

#[cfg(test)]
mod fx_tests {
    use super::*;
    use crate::domain::{MoneySplit, Ratio, Split, SplitMode};
    use chrono::Utc;
    use std::str::FromStr;

    /// CHF 100 paid by A for A and B equally, rated "1 CHF = 0.952 EUR"
    /// (119/125) → tracked as EUR 95.20.
    fn rated_expense(group: Uuid, paid_by: Uuid, members: &[Uuid]) -> Expense {
        let n = members.len();
        Expense {
            id: Uuid::new_v4(),
            group_id: group,
            description: String::new(),
            paid_by,
            currency: "CHF".to_string(),
            datetime: Utc::now(),
            money: MoneySplit {
                amount: BigDecimal::from_str("100").unwrap(),
                splits: members
                    .iter()
                    .map(|id| Split {
                        member_id: *id,
                        kind: SplitKind::Ratio(Ratio::equal_share(n).unwrap()),
                    })
                    .collect(),
                split_mode: SplitMode::Equal,
                exchange_rate: Some(Ratio::new(BigInt::from(119), BigInt::from(125)).unwrap()),
                converted_amount: Some(BigDecimal::from_str("95.2").unwrap()),
                converted_currency: Some("EUR".to_string()),
            },
        }
    }

    #[test]
    fn rated_expenses_land_in_the_converted_currency_bucket() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        let e = rated_expense(group, a, &[a, b]);
        let balances = exact_balances(group, &[e], &[]);
        // No CHF bucket at all: the debt is tracked in EUR.
        assert!(balances.keys().all(|(_, currency)| currency == "EUR"));
        let a_balance = balances[&(a, "EUR".to_string())].clone();
        let b_balance = balances[&(b, "EUR".to_string())].clone();
        // A paid 95.20 and owes half: +47.60; B owes half: −47.60.
        assert_eq!(a_balance, Exact::new(BigInt::from(4760), BigInt::from(100)));
        assert_eq!(
            b_balance,
            Exact::new(BigInt::from(-4760), BigInt::from(100))
        );
        assert_eq!(a_balance + b_balance, Exact::from_integer(BigInt::from(0)));
    }

    #[test]
    fn round_to_payment_unit_rounds_half_even_once() {
        // 1.575 → 1.58 (tie to even), 1.585 → 1.58 (tie to even), 1.574 → 1.57.
        for (input, expected) in [("1.575", "1.58"), ("1.585", "1.58"), ("1.574", "1.57")] {
            let value = exact_decimal(&BigDecimal::from_str(input).unwrap());
            assert_eq!(
                round_to_payment_unit(&value).to_string(),
                expected,
                "{input}"
            );
        }
    }
}
