# Domain model

The data structures of the app. Self-evident datatypes are used as-is; everything else
is described in words. No file format, serialization, or on-disk layout is specified
here — that is a backend concern.

Well-known primitives used below: `UUID`, `string`, `decimal` (exact decimal number),
`boolean`, `datetime` (RFC 3339), `currency` (ISO 4217 code, e.g. `"CHF"`), plus
`list<T>` and `map<K, V>`.

## Group

An expense-sharing book, such as a trip. A Group has its own members,
expenses, settlements and balances. There is no parent Group.

- `id`: UUID — assigned by the app when the group is created
- `display_name`: string

A storage dataset can hold several Groups. Its identity and access credentials
are independent of Group IDs and membership.

## Member

- `id`: UUID
- `display_name`: nonempty string — names may repeat; the UUID distinguishes members

Members are local to a Group. Removal excludes the member from new actions
but retains their record and history. Renaming a member never changes names in
other Groups. A member can be recorded without using the app or having storage
access.

## Expense

One entry in a Group.

- `id`: UUID
- `description`: string (free text, may be emoji)
- `paid_by`: Member ID — the participant who paid
- `amount`: decimal — must be positive
- `currency`: currency
- `datetime`: datetime — when the expense happened
- `splits`: list of `Split` — how the amount is divided; must cover the whole amount

## Split

- `member_id`: Member ID — must refer to a member of the containing Group
- `kind`: either a **fixed amount** (positive decimal in the expense currency)
  or a **ratio** (positive rational number such as 1/3) of the amount remaining
  after all fixed allocations.

Validate [share coverage](accounting.md#allocating-shares) exactly before rounding.

## Settlement

A recorded pay-up within a Group. Store the actual payment and the obligation
it settles together in one immutable history entry.

- `id`: UUID
- `from`: Member ID — who pays
- `to`: Member ID — who receives
- `amount`, `currency`: decimal and currency actually transferred
- `obligation_amount`, `obligation_currency`: decimal and original currency cleared
- `exchange_rate`: exact positive rational, in payment currency per unit of
  obligation currency (for example 1.05 EUR per CHF)
- `datetime`: datetime — when the pay-up happened (or was recorded)

Both amounts must be positive whole multiples of their respective payable units.
For a same-currency payment the amounts match and the rate is one. Validate
[converted amounts](accounting.md#converted-payments) before saving and on replay,
even on a frontend that records only same-currency payments.

## Event envelope

Every domain event (see [events.md](events.md)) is wrapped in an envelope:

- `id`: UUID — unique per event across the dataset
- `group_id`: UUID — required scope of the event
- `change_id`: UUID — identifies the complete command/change that produced the
  event, unique across the dataset. Events from one command share it, their
  Group, actor, timestamp and causal basis.
- `type`: string — the event name, e.g. `"expense.created"`
- `payload`: the event-specific data, referencing the types above
- `at`: datetime — when the event was recorded
- `by`: Member ID of the acting identity at the time of the change. Preserve this on
  sync. For self-registration use the newly created ID. Imported history with no
  known actor uses the literal string `unknown`.
- `basis`: sorted distinct change UUIDs of the maximal causal heads in the
  same-Group snapshot used to prepare the command. An initial creation change
  has an empty basis.
- `previous`: list of distinct event UUIDs for this record. Empty on creation or
  initial import, one entry for an ordinary change (the version the author saw),
  and all reviewed versions for an explicit [expense resolution](history.md#expense-conflicts).
  List order gives no version priority.
- `corrects`: optional change UUID (`change_id`) of the complete change
  explicitly corrected or reversed. It does not reference an event ID;
  `previous` separately references event IDs.

All shared references must resolve within the event's Group; `previous` also
stays within the affected record. The payload identifies that record. History
must expose the values before and after the change, whether stored directly or
reconstructed. See [history.md](history.md).
