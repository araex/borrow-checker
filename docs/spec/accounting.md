# Accounting

## Allocating shares

Subtract fixed amounts first. Divide the rest by the ratios, in any entry
order. Editing the total keeps the split choices and recalculates the shares.

- Every amount and ratio must be positive.
- Fixed amounts alone must cover the total exactly.
- Ratios must add up to one and have a positive amount left to share.

| Example in CHF | Shares or error |
|---|---|
| 100, Alice pays a fixed share of 20, Bob and Charlie each take half the rest | 20, 40, 40 |
| Change that total to 120 | 20, 50, 50 |
| 100, fixed shares of 10 and 20, then 1/3 and 2/3 | 10, 20, 70/3, 140/3 |
| 100, fixed shares only | Accept 20 + 80. Reject totals of 99 or 101. |
| 100, fixed 20 and two ratios of 2/5 | Ratios add up to only 4/5. |
| 100, fixed 100 and a ratio of 1 | Nothing left to share. |

## Exact balances

Calculate separately for each group and **tracking currency** — the currency each
expense's debt is denominated in: the converted currency for rated expenses
(see [converted expenses](#converted-expenses)), the expense currency otherwise.

**Balance = expenses paid − own shares + debt paid off − repayments received.**

Positive means money is owed to you. All balances together sum to zero.
Keep fractions exact through editing, saving, syncing and replay. Never use
rounded screen values as inputs.

## Payable balances

Use the smallest payment unit, such as CHF 0.01. (The implementation currently
hardcodes the payment unit as 0.01 — `PAYMENT_UNIT` in `core/src/accounting.rs`;
a currency with no smaller unit cannot occur today.) Round individual shares for
display to the nearest unit, with ties to even. Mark them as approximate if
the displayed shares no longer add up.

For group balances and suggested transfers, keep the total at zero.

1. Express exact balances in payment units. Round down toward negative infinity.
2. Give one unit each to the largest fractional remainders until the sum is zero.
   Break ties by ascending member UUID bytes.
3. Accept only positive whole units for payments. Recalculate after each payment.
   When payable balances reach zero, show settled and keep the exact fractions.

### Example

A, B and C have IDs in ascending order. A pays CHF 100 for all three equally.

| After | A | B | C |
|---|---:|---:|---:|
| Expense | +66.67 | −33.33 | −33.34 |
| B pays A CHF 33.33 | +33.34 | 0 | −33.34 |
| C pays A CHF 33.34 | 0 | 0 | 0 |

Reordering people or syncing gives the same result. Exact residuals are
−1/300, −1/300 and +2/300 CHF. They require no extra transfer.

## Converted expenses

An expense may carry an optional **manual exact rate**, frozen at entry. The
original amount, currency and rate are preserved as data, but the debt is tracked
in the converted currency — the expense is handled exactly like one entered in
that currency. The rate is quoted payment-first ("1 CHF = 0.952 EUR"), converted
currency per unit of original currency:

`converted_amount = round_half_even(amount × exchange_rate)` — rounded **once**,
ties to even, to the converted currency's payment unit.

- Original and converted currencies must differ; same-currency "conversion" is
  rejected.
- Splits cover the converted amount exactly; fixed splits are in the converted
  currency, ratio splits are unaffected.
- Editing a rated expense re-freezes the converted amount through the normal edit
  flow; history preserves both versions. Later rates never change past expenses.
- Validate the conversion exactly on the command path and on replay.

| Example | Result |
|---|---|
| CHF 100 at "1 CHF = 0.952 EUR" | tracked as EUR 95.20; original CHF 100 + rate preserved |
| CHF 1.50 at "1 CHF = 0.952 EUR" | EUR 1.428 rounds to EUR 1.43 |
| CHF 100 at "1 CHF = 1 EUR" | rejected (same currency) |

## Settle-all payments

Besides per-currency settlement plans, the user may **settle all in one wanted
currency** (default: the group's home currency). Each involved currency converts
at a rate from the FX provider or a manually typed rate (manual wins), confirmed
by the user together with both amounts, then **frozen exact into the event** — no
estimate label: the confirmed rate is the agreed rate, not an approximation.
Offline, manual entry only; never a silent 1:1.

The settlement rate is obligation currency per unit of payment currency, quoted
payment-first ("1 EUR = 20/21 CHF"): `obligation_amount == amount × exchange_rate`.
Settling across several debt currencies records **one settlement event per
currency cleared**, each freezing its own rate; the UI presents one action. Only
the cleared obligations change; later rates never change past payments.

| Example | Result |
|---|---|
| Owe CHF 100, settle all in EUR at "1 EUR = 20/21 CHF" | pay EUR 105.00; event stores obligation CHF 100, payment EUR 105.00, rate 20/21 |
| Owe CHF 100 and EUR 50, settle all in EUR | two events: CHF 100 cleared at the frozen rate, EUR 50 same-currency at rate 1 |
| Pay EUR 100 for CHF 100 at "1 EUR = 20/21 CHF" | reject mismatched or zero payments |

## Acceptance scenarios

| Expense | Expected result |
|---|---|
| A pays CHF 100 three times for A, B and C equally | B and C each owe exactly CHF 100. |
| A pays CHF 0.01 entirely for B | B owes the full cent. |
| A and B share CHF 0.01 paid by A | Each share displays as approximately zero. B owes A one cent. |
| A pays 10 whole units for three, no smaller unit exists | +7, −3, −4 in ascending ID order. (Target behavior: not currently reachable — the implementation hardcodes the payment unit as 0.01, so a whole-unit currency cannot occur.) |

## Settlement optimization examples

| Balances or action | [Expected behavior](features.md#settlement-optimization) |
|---|---|
| CHF +6, +4, −4, −6 | Two transfers, CHF 6 and CHF 4. |
| 30 members, eight at +1 and eight at −1 CHF | Start automatically. Eight transfers. |
| Same group, 16 people each owe EUR 1 to one more member | Warn for EUR only. Continuing gives 16 transfers. |
| Run out of memory (budget exhausted) | No partial plan. Keep balances and history. (User cancellation does not exist today — search is synchronous with a time budget; cancellation is planned follow-up, see [features.md](features.md#known-limitation-synchronous-search).) |
| Sync changes balances during search | Discard the result and check the threshold again. |
