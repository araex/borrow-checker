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
- "Your share" on a row is your position: if you paid, you lent total minus
  your own share; otherwise you owe your share (zero if you're not in the
  split).
- Failed load ≠ empty. A failure is an error with Retry; the UI keeps the
  last good view. Empty is a real state with its own copy.
- The product view model adds what the PoC hardcoded: which ledger is open,
  who the viewer is, balances per currency ([accounting](accounting.md#exact-balances)),
  stable history entries. Version and change IDs are opaque strings — the UI
  passes them back, never interprets them.

## Fields (PoC-validated shape)

| Field | Type | Meaning |
|---|---|---|
| `pending` | number | unsynced changes; badges the sync button |
| `expenses[]` | row | `version` (opaque), `date`, `payer`, `description`, `total`, `participants[]`, `your_share { direction: lent\|owe, amount, approximate }`, `form` (fills the editor) |
| `balances[]` | row | `person`, signed `amount` (`+6.00 CHF`), `direction: positive\|negative\|neutral`; absent while this ledger is disputed |
| `history[]` | row | newest first: `actor`, `verb`, `summary`, `pending` |
| `disputes[]` | card | `choices[]`: `version`, `author`, `time`, `amount` (null = deletion), `summary` |
| `error` | string \| null | dismissible banner; the form or dispute stays open |

Example: `fixtures/screen.json` on `poc/ui-spec-v2` @ `11bab81`.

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
- Display rounding: nearest payment unit, ties to even, `approximate` flag when
  rounding changed the value.

## PoC-only — leave out of the product

Device switching (`Switch`, `device`), the three hardcoded participants and
named form slots, the single CHF currency, and the JNI call plumbing.
