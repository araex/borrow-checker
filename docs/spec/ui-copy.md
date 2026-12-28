# UI copy

Exact strings from the PoC (`poc/ui-spec-v2` @ `11bab81`), normalized so all
frontends say the same thing.

## Rules

- The host formats every amount and date. The UI shows them as-is and never
  parses them back into an input.
- Display rounding: nearest payment unit, ties to even. Mark a share
  approximate when rounding changed it ([accounting](accounting.md#payable-balances)).
  Amounts carry a currency code (`6.00 EUR`). Only EUR is selectable in this
  milestone (core/src/validation.rs `SUPPORTED_CURRENCIES`); a group's
  currency is taken from its expenses and falls back to the constant "EUR"
  (core/src/validation.rs `group_currency`).
- Write full sentences with {variables} so translators can reorder them. Use
  real plurals ("1 expense needs review" / "{n} expenses need review").
- Sentence case, one word per concept. Buttons say what they do. Destructive
  buttons name the thing ("Delete expense"). Icon-only buttons have a text
  name ("Sync").
- Activity verbs (core/src/view.rs `activity_entries`): added / updated /
  deleted for expenses; created / renamed for groups; settled for settlements;
  member added / member renamed / member removed for membership changes. A
  resolved dispute maps to updated or deleted — "resolved" is never a verb.
- Errors say what failed and what to do next. Never show internal codes or
  raw exception text.

## Screens and navigation

| Where | String |
|---|---|
| Sync button (a11y name) | `Sync` |
| Tabs | Expenses · Balances · Activity |
| Balance header | `You are owed {amount}` / `You owe {amount}` / `All settled` / `Your balance is settled` (you have no payable balance but other members do — core/src/view.rs `HeaderKind::Neutral`) |
| While disputed | `Balances are hidden while a conflict is open` + Review conflict |
| Editor title | Add expense / Edit expense |
| Editor buttons | Save · Delete expense (edit mode only) |
| Editor fields | `Amount in {CURRENCY}` · Description (no currency or time inputs in the shipped editor) |
| Split sentence | `Paid by {payer ▾}` and `and split {mode ▾}` (two phrases) |
| Sheet titles | Choose payer · Choose split mode (Equally, Custom, Remainder) · Groups · Settle up · Add member |
| Share helper (custom) | `Leave blank to exclude. Enter an amount (20 = {CURRENCY} 20.00) or a ratio (1/2 = half the remainder).` |
| Share helper (remainder) | `Enter an amount to deduct it from the total (20 = {CURRENCY} 20.00), leave blank to share the remainder equally, or enter 0 to exclude.` |
| Review screen | Conflict review · Keep this version · Revise instead · Delete expense (Keep and Revise are enabled only when a version is picked and the pick is not a deletion; Delete is always enabled — slint/ui/app.slint) |
| Pending badge | Pending |

## Rows and lists

| Where | String |
|---|---|
| Expense row share | `you lent {amount}` / `you owe {amount}` — payer lent total minus own share; others owe their share (zero if not in the split) |
| Expense row meta | `{payer} paid, split {equally\|custom\|remainder}` (comma, not a middot) |
| Activity row | `{actor} {verb} {summary}` (spaces; summary like `Lunch, 12.00 EUR`) |
| Review choice | `{author}, {time}` (comma) + summary + amount; a deletion version's summary is `Deleted` and shows no amount |

## Empty and error states

| State | String |
|---|---|
| No expenses | `No expenses yet. Tap + to add one.` (or `No expenses yet.` when the group has no participants) |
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
| Amount too large | `The amount is too large.` |
| Not a whole payment unit | `The amount must be a whole number of {CURRENCY} cents.` |
| Bad custom-share input | `'{input}' is not a valid amount or ratio. Use 20 or 1/2` / `'{input}' is not a valid ratio. Use e.g. 1/2` |
| Non-positive share | `'{input}' must be positive` |
| Fixed shares ≠ total | `Fixed shares add up to {sum}, but the total is {total}. Make them match exactly.` |
| Ratios ≠ 1 | `The ratios add up to {sum}, but must total 1. Adjust them.` |
| Nothing left for ratios | `The fixed shares already cover the total. Remove some or leave a remainder.` |
| No participant picked | Save stays disabled; hint `Select at least one participant.` |
| No payer picked | `Choose who paid` |
| Duplicate participant | `Duplicate participant in the split.` |
| Unsupported currency | `Unsupported currency '{currency}'` (only EUR is supported) |
| Bad time format | `The time must look like 2026-12-25 12:53` |
| Payer or member removed | `{name} is no longer in this group. Choose another payer.` / `{name} is no longer in this group. Review the split before saving.` |
| Group unavailable | `This group is no longer available. Choose another group.` |
| Empty member name | `Enter a name.` (duplicate member names are allowed) |
| Empty group name | `Enter a group name.` |
| Duplicate group name | `A group named {name} already exists.` |
| Remove member blocked | `You can't remove yourself from this group.` · `A group needs at least one active member.` · `Resolve the open conflict before removing members.` · `{name} is no longer an active member of this group.` · `{name} is included in an expense in this group.` · `{name} is included in a settlement in this group.` (core/src/validation.rs `remove_block_reason_copy`) |
| Save/review too old | `This expense changed since you opened it. Review the conflict, then try again.` |
| Versions changed while saving | `The versions changed while saving. Review again.` |
| Save outcome unknown | `Checking whether your change was saved…` / `Couldn't check whether your change was saved.` / `Saved data changed. Review your changes and try again.` / `Saved data doesn't match this change. Refresh saved data and try again.` / `Couldn't refresh saved data. Try again.` (core/src/lib.rs) |
| Storage failed | `Couldn't save locally. The change wasn't saved. Try again.` |
| History unreadable | `This history can't be read. The saved data looks damaged.` |
| Wrong app version | `This data was saved by a different app version and can't be opened here.` |
| Wrong dataset | `This data belongs to a different dataset and can't be opened here.` |
| Load failed (other) | `Something went wrong. Try again.` |
| Sync failed | `Sign-in failed. Check your credentials and try again.` · `The remote host key changed. Verify the server before syncing again.` · `Couldn't reach the remote. Check your connection and try again.` · `The remote moved while syncing. Try again.` · `The remote history was rewritten. Your local changes are kept; contact support before syncing again.` · `This remote holds a different dataset. Your local data was not changed.` · `The remote has no dataset yet. Set it up before syncing.` · `The sync outcome is unknown. Check the remote before retrying.` (slint/src/persist.rs `sync_error_message`) |
