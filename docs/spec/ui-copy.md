# UI copy

Exact strings from the PoC (`poc/ui-spec-v2` @ `11bab81`), normalized so all
frontends say the same thing.

## Rules

- The host formats every amount and date. The UI shows them as-is and never
  parses them back into an input.
- Display rounding: nearest payment unit, ties to even. Mark a share
  approximate when rounding changed it ([accounting](accounting.md#payable-balances)).
  Amounts carry the ledger's currency code (`6.00 CHF`); the code comes from
  the ledger, not a constant.
- Write full sentences with {variables} so translators can reorder them. Use
  real plurals ("1 expense needs review" / "{n} expenses need review").
- Sentence case, one word per concept. Buttons say what they do. Destructive
  buttons name the thing ("Delete expense"). Icon-only buttons have a text
  name ("Sync").
- Activity verbs: added / updated / deleted / resolved.
- Errors say what failed and what to do next. Never show internal codes or
  raw exception text.

## Screens and navigation

| Where | String |
|---|---|
| Sync button (a11y name) | `Sync` |
| Tabs | Expenses · Balances · Activity |
| Balance header | `You are owed {amount}` / `You owe {amount}` / `All settled` |
| While disputed | `Balances are hidden while a conflict is open` + Review conflict |
| Editor title | Add expense / Edit expense |
| Editor buttons | Save · Delete expense (edit mode only) |
| Editor fields | `Amount in {CURRENCY}` · Description · currency · time |
| Split sentence | `Paid by {payer ▾}` and `and split {mode ▾}` (two phrases) |
| Sheet titles | Choose payer · Choose split mode (Equally, Custom) |
| Share helper | `Leave blank to exclude. Enter an amount (20 = {CURRENCY} 20.00) or a ratio (1/2 = half the remainder).` |
| Review screen | Conflict review · Keep this version · Delete expense |
| Pending badge | Pending |

## Rows and lists

| Where | String |
|---|---|
| Expense row share | `you lent {amount}` / `you owe {amount}` — payer lent total minus own share; others owe their share (zero if not in the split) |
| Expense row meta | `{payer} paid · split {equally\|custom}` |
| Activity row | `{actor} · {verb} · {summary}` |
| Review choice | `{author} · {time}` + summary + amount, or `Deleted` |

## Empty and error states

| State | String |
|---|---|
| No expenses | `No expenses yet — tap + to add one` |
| Settled | `All settled` |
| No activity | `No activity yet.` |
| No conflicts | `No conflicts open` |
| Load failed | `Something went wrong. Try again.` + Retry |

## Errors by cause

The PoC had one generic validation message. Say why it failed
([accounting](accounting.md#allocating-shares)):

| Cause | Message |
|---|---|
| Bad amount | `The amount must be a positive number in {CURRENCY}.` |
| Fixed shares ≠ total | `Fixed shares add up to {sum}, but the total is {total}. Make them match exactly.` |
| Ratios ≠ 1 | `The ratios add up to {sum}, but must total 1. Adjust them.` |
| Nothing left for ratios | `The fixed shares already cover the total. Remove some or leave a remainder.` |
| No participant picked | Save stays disabled; hint `Select at least one participant.` |
| Save/review too old | `This expense changed since you opened it. Review the conflict, then try again.` |
| Change already applied | `This change was already applied.` |
| Storage failed | `Couldn't save locally — the change wasn't saved. Try again.` |
| History unreadable | `This history can't be read — the saved data looks damaged.` |
| Wrong app version | `This data was saved by a different app version and can't be opened here.` |
