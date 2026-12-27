# Domain model

The data structures of the app. Self-evident datatypes are used as-is; everything else
is described in words. No file format, serialization, or on-disk layout is specified
here — that is a backend concern.

Well-known primitives used below: `UUID`, `string`, `decimal` (exact decimal number),
`boolean`, `datetime` (RFC 3339), `currency` (ISO 4217 code, e.g. `"CHF"`), plus
`list<T>` and `map<K, V>`.

## Group

The group itself. Contains the list of all `Entity` records.

- `id`: UUID — assigned by the app when the group is created

A remote repository can be attached later. It is not the group's identity.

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
- `kind`: either a **fixed amount** (positive decimal in the expense currency)
  or a **ratio** (positive rational number such as 1/3) of the amount remaining
  after all fixed allocations.

Validate [share coverage](accounting.md#allocating-shares) exactly before rounding.

## Settlement

A recorded pay-up within a ledger. Store the actual payment and the obligation
it settles together in one immutable history entry.

- `id`: UUID
- `ledger_id`: UUID of the containing ledger
- `from`: Entity ID — who pays
- `to`: Entity ID — who receives
- `amount`, `currency`: decimal and currency actually transferred
- `obligation_amount`, `obligation_currency`: decimal and original currency cleared
- `exchange_rate`: exact positive rational, in payment currency per unit of
  obligation currency (for example 1.05 EUR per CHF)
- `datetime`: datetime — when the pay-up happened (or was recorded)

Both amounts must be positive whole multiples of their respective payable units.
For a same-currency payment the amounts match and the rate is one. Validate
[converted amounts](accounting.md#converted-payments) before saving.

## Event envelope

Every domain event (see [events.md](events.md)) is wrapped in an envelope:

- `id`: UUID — unique per event
- `change_id`: UUID — identifies the complete command/change that produced the
  event. Events from one command share it, their actor and their timestamp.
- `type`: string — the event name, e.g. `"expense.created"`
- `payload`: the event-specific data, referencing the types above
- `at`: datetime — when the event was recorded
- `by`: Entity ID of the acting identity at the time of the change. Preserve this on
  sync. For self-registration use the newly created ID. Imported history with no
  known actor must be labeled as such.
- `previous`: list of distinct event UUIDs for this record. Empty on creation or
  initial import, one entry for an ordinary change (the version the author saw),
  and all reviewed versions for an explicit [expense resolution](history.md#expense-conflicts).
  List order gives no version priority.
- `corrects`: optional change UUID (`change_id`) of the complete change
  explicitly corrected or reversed. It does not reference an event ID;
  `previous` separately references event IDs.

The payload identifies the affected record. History must expose the values before
and after the change, whether stored directly or reconstructed. See [history.md](history.md).
