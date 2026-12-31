# UI screen data

The [Application API](../architecture.md#application-api) is the contract:
versioned messages, separate queries and commands, structured errors, change
IDs. What a screen shows is a **view model** the core builds for the UI, so
frontends never parse strings. The PoC validated one shape —
`{ "version": 2, "body": Screen }` returned per `send(Action)`. Keep the view
model; the product uses separate queries and commands instead of one call.

## Rules

- The host formats every string the UI shows: amounts (with currency code),
  dates (`Dec 25`, `Dec 25 11:30`), summaries, verbs, error messages. The UI
  shows them as-is and never parses them back.
- The core validates everything. Split-bar and total previews in the editor
  are draft-only estimates computed from the user's own input. Compare exact
  values, so a valid split never looks invalid because display values rounded.
- "Your share" on a row is your position, computed entirely in the tracking
  currency (the converted amount when rated, else the original): if you paid,
  you lent tracking total minus your own share (a payer outside the split lent
  the whole total); otherwise you owe your share. A non-payer outside the
  split is "Not involved"; an exact zero net effect (e.g. paid solely for
  oneself) is "No net change". No identity selected: the personal block is
  omitted entirely.
- Failed load ≠ empty. A failure is an error with Retry; the UI keeps the
  last good view. Empty is a real state with its own copy.
- The product view model adds what the PoC hardcoded: which group is open,
  who the viewer is, balances in the group's currency ([accounting](accounting.md#exact-balances);
  the core computes per-currency, the product VM projects one currency per
  group — `GroupVm.currency`), stable history entries. Version and change IDs are opaque strings — the UI
  passes them back, never interprets them.

## Fields

The shipped view models are defined in **core/src/view.rs** — `GroupVm`,
`EditorVm`, `DisputeVm`, `SettleVm`, `SettlementPlanVm` — and are the source
of truth for what a screen renders. The PoC-validated shape
(`{ "version": 2, "body": Screen }` per `send(Action)`, with `expenses[]`
rows carrying `version`, `date`, `payer`, `participants[]`,
`your_share { direction, amount, approximate }` and `form`) is historical.
Shipped row shapes:

| Field | Type | Meaning |
|---|---|---|
| `pending` | number | unsynced changes; shows the attention dot on the sync button (exact count in its accessible label) |
| `syncing` | bool | true while a sync attempt is computing; the sync button's arrow spins |
| `expenses[]` | `ExpenseRowVm` | `id`, `month_text` (show month and year at the start of each month), `date_text` (day only, full date in accessible label), `description`, `paid_text` ("{payer} paid {original total}"), `tracked_text` ("Tracked as {amount} {currency}" when rated, else empty), `position: Option<PositionVm { kind: Lent\|Owe\|NotInvolved\|NoNetChange, label, amount, amount_spoken }>`, `accessible_label` (complete row button name); None position when no identity is selected |
| `balances[]` | `BalanceRowVm` | `member_id`, `name`, `color_index`, `amount_text` (`+6.00 EUR`), `direction: Positive\|Negative\|Neutral`; hidden while this group is disputed |
| `history[]` | `ActivityVm` | newest first: `version` (opaque row key), `actor`, `verb`, `summary`, `text` (fully formatted row), `pending` |
| `disputes[]` | `DisputeVm` | `expense_id`, `picked`, `choices[]` (`ChoiceVm`): `version_id`, `author_name`, `color_index`, `time_text`, `summary`, `amount_text` (null = deletion; summary is `Deleted`) |
| editor | `EditorVm` | `amount_text`, `description`, `currency`, `payer_options`, `paid_by`, `split_mode`, `split_mode_label`, `equal_participants`, `split_pills`, `custom_shares`, `split_rows`, `custom_hint`, `each_text`, `assigned_text`, `remainder_text`, `equal_preview_visible`, `preview_valid`, `assigned_ok`, `can_save`, `save_hint`, `footer_title`, `footer_detail`, `footer_ok`, `form_summary_title`, `form_summary_detail`, `switch_visible`, `switch_on`, `custom_tab_target`, `transition_notice`, `context_total`, `selection_count`, `draft_impacts`, `error` |
| `error` | string \| null | dismissible banner; the form or dispute stays open |

PoC-era example (historical shape): `fixtures/screen.json` on
`poc/ui-spec-v2` @ `11bab81`.

## Invariants (from the PoC tests — normative for the product)

- An unsupported version is rejected and never writes anything.
- The payer can be outside the split; payer and split membership are
  independent.
- Equal fixed shares stay a custom split; "equal" is a separate mode.
- Retrying with the same change ID and same content does nothing; changed
  content under the same ID is rejected ([events](events.md)). If a save
  result is unclear, check the change ID first — never re-run the command.
- A resolve whose reviewed IDs no longer match the current versions is
  rejected; the dispute stays open.
- Display rounding: nearest payment unit, ties to even.

## PoC-only — leave out of the product

Device switching (`Switch`, `device`), the three hardcoded participants and
named form slots, the single CHF currency, and the JNI call plumbing.
