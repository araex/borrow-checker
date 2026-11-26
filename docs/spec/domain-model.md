# Domain model

The data structures of the app. Self-evident datatypes are used as-is; everything else
is described in words. No file format, serialization, or on-disk layout is specified
here — that is a backend concern.

Well-known primitives used below: `UUID`, `string`, `decimal` (exact decimal number),
`boolean`, `datetime` (RFC 3339), `currency` (ISO 4217 code, e.g. `"CHF"`), plus
`list<T>` and `map<K, V>`.

## Group

The group itself. Contains the list of all `Entity` records. Identified by the backend
storage it lives in (e.g. a git remote URL), not by a UUID of its own.

## Entity

- `id`: UUID
- `display_name`: string — unique within the group

## Ledger

- `id`: UUID
- `display_name`: string
- `participants`: list of Entity IDs — must be a subset of the group's entities

## Expense

One entry in a ledger.

- `id`: UUID
- `ledger_id`: UUID of the containing ledger
- `description`: string (free text, may be emoji)
- `paid_by`: Entity ID — the participant who paid
- `amount`: decimal — must be positive
- `currency`: currency
- `datetime`: datetime — when the expense happened
- `splits`: list of `Split` — how the amount is divided; must cover the whole amount

## Split

- `entity_id`: Entity ID — must be a participant of the containing ledger
- `kind`: either a **ratio** of the total (a rational number, e.g. 1/3) or a **fixed
  amount** in the expense's currency

When all splits of an expense are ratios, their ratios must sum to 1. Mixed and
fixed-amount splits must sum to the expense's amount.

## Settlement

A recorded pay-up within a ledger.

- `id`: UUID
- `ledger_id`: UUID of the containing ledger
- `from`: Entity ID — who pays
- `to`: Entity ID — who receives
- `amount`: decimal — positive
- `currency`: currency
- `datetime`: datetime — when the pay-up happened (or was recorded)

## Event envelope

Every domain event (see [events.md](events.md)) is wrapped in an envelope:

- `id`: UUID — unique per event
- `type`: string — the event name, e.g. `"expense.created"`
- `payload`: the event-specific data, referencing the types above
- `at`: datetime — when the event was recorded
- `by`: Entity ID — the local entity that caused the event (absent for events synced
  from other devices, where the origin is recorded inside the payload instead)
