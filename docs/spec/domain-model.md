# Domain model

The data structures of the app. Self-evident datatypes are used as-is; everything else
is described in words. No file format, serialization, or on-disk layout is specified
here — that is a backend concern.

Well-known primitives used below: `UUID`, `string`, `decimal` (exact decimal number),
`boolean`, `datetime` (RFC 3339), `currency` (ISO 4217 code, e.g. `"CHF"`), plus
`list<T>` and `map<K, V>`.

## Dataset

One storage holds exactly one dataset. A dataset contains any number of groups.

- `dataset_id`: UUID — persistent storage metadata, stable for the dataset's
  lifetime. It is not a group ID, a credential or part of event content.

Event and change IDs are unique across the whole dataset. With Git, one repository
holds one dataset, and repository access exposes all groups in it.

## Group

The sole expense-sharing concept: a named collection of members, expenses,
settlements and balances. Several groups can live in one dataset.

- `id`: UUID — assigned by the app at creation (`group.created`), not derived from
  the storage.
- `display_name`: string — non-empty, unique within the dataset
- `members`: list of `Member` — the people in this group
- `home_currency`: currency — the group's home currency, an explicit setting saved
  in the backend and synced to all devices. Optional on the wire; absent means
  EUR (existing groups validate unchanged). Target of the approximate overview
  total and the default settle-all currency. See
  [working/fx-multi-currency-design.md](working/fx-multi-currency-design.md).

## Member

A person in one group. The same human appearing in two groups is two member
records; there is no shared people directory across groups.

- `id`: UUID
- `display_name`: string — non-empty; duplicate names are allowed within the
  group, records are distinguished by member UUID
- `removed`: boolean — a tombstone. A removed member stays in the group so past
  expenses and settlements keep resolving to its recorded name; it cannot be used
  in new writes.

## Expense

One entry in a group.

- `id`: UUID
- `group_id`: UUID of the containing group
- `description`: string (free text, may be emoji)
- `paid_by`: Member ID — the member who paid; must be a member of the group
- `currency`: currency
- `datetime`: datetime — when the expense happened
- `money`: nested object — the coupled money/split unit and the auto-merge
  granularity for conflict resolution (top-level fields of an Expense are
  merged independently on concurrent edits; a nested object is atomic):
  - `amount`: decimal — must be positive
  - `splits`: list of `Split` — how the amount is divided; must cover the whole amount
  - `split_mode`: `"equal"`, `"custom"` or `"remainder"` — how the splits were
    entered. Equal fixed amounts entered by hand remain a custom split.
    Remainder deducts entered fixed amounts from the total and splits the
    remainder equally among the participants left blank.
  - `exchange_rate`, `converted_amount`, `converted_currency`: optional, all present
    or all absent together. When present, the expense carries a manual exact rate and
    is **tracked** in the converted currency: the original amount, currency and rate
    are preserved as data, but balances and settlement use `converted_amount` in
    `converted_currency`. The rate is quoted payment-first ("1 CHF = 0.952 EUR") and
    is converted currency per unit of original currency:
    `converted_amount = round_half_even(amount × exchange_rate)`, rounded once to the
    converted currency's payment unit. Original and converted currencies must differ.
    The trio lives in the money unit because splits must cover the converted amount.
    See [converted expenses](accounting.md#converted-expenses).

## Split

- `member_id`: Member ID — must be a member of the containing group
- `kind`: either a **fixed amount** (positive decimal in the expense's tracking
  currency — the converted currency when the expense is rated, otherwise the
  expense currency) or a **ratio** (positive rational number such as 1/3) of the
  amount remaining after all fixed allocations.

Validate [share coverage](accounting.md#allocating-shares) exactly before rounding.

## Settlement

A recorded pay-up within a group. Store the actual payment and the obligation
it settles together in one immutable history entry.

- `id`: UUID
- `group_id`: UUID of the containing group
- `from`: Member ID — who pays
- `to`: Member ID — who receives
- `amount`, `currency`: decimal and currency actually transferred
- `obligation_amount`, `obligation_currency`: decimal and original currency cleared
- `exchange_rate`: exact positive rational, in **obligation currency per unit of
  payment currency**, quoted payment-first (for example "1 EUR = 0.952 CHF", stored
  as the reduced rational 20/21). The code validates
  `obligation_amount == amount × exchange_rate` exactly; this field's direction
  matches the code (an earlier revision of this document described the inverse).
- `datetime`: datetime — when the pay-up happened (or was recorded)

Both `from` and `to` must be members of the group. Both amounts must be positive
whole multiples of their respective payable units. For a same-currency payment the
amounts match and the rate is one. Validate
[converted amounts](accounting.md#settle-all-payments) before saving.

## Event envelope

Every domain event (see [events.md](events.md)) is wrapped in an envelope:

- `id`: UUID — unique per event, dataset-wide
- `change_id`: UUID — identifies the change. All events of one change share
  `group_id`, `by`, `at` and `basis`.
- `group_id`: UUID — the group this event belongs to. Required on every shared
  event, including unknown event types.
- `type`: string — the event name, e.g. `"expense.created"`
- `payload`: the event-specific data, referencing the types above. `group_id`
  lives on the envelope, so group-scoped payloads carry only their record fields.
- `at`: datetime — when the event was recorded
- `by`: Member ID of the acting identity in that group at the time of the change.
  Preserve this on sync. For self-registration use the newly created ID. Imported
  history with no known actor must be labeled `"unknown"`.
- `previous`: list of distinct event UUIDs for this record. Empty on creation or
  initial import, one entry for an ordinary change (the version the author saw),
  and all reviewed versions for an explicit [expense resolution](history.md#expense-conflicts).
  List order gives no version priority.
- `basis`: list of distinct change UUIDs — the maximal causal heads of the
  snapshot the command was prepared against, all within the same group. Empty on
  the initial group creation.
- `corrects`: optional UUID of the change explicitly corrected or reversed

The payload identifies the affected record; for group-level events the record is
the envelope's `group_id`. History must expose the values before and after the
change, whether stored directly or reconstructed. See [history.md](history.md).
