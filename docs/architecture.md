# BorrowChecker architecture

Build a new frontend by connecting it to the application API. Try a different
backend by implementing the storage API. Both share one core that implements
the [behavior spec](spec/index.md).

```text
  Desktop UI     Mobile UI     CLI
       └────────────┬───────────┘
              Application API
                    │
                   Core ───── Device services (QR, keys, exchange rates)
                    │
              Storage API
              ┌─────┴─────┐
             Git      JSON file      In-memory
```

> **Implementation status:** the implemented core is a Crux app called
> in-process from the Slint shell — UI callback → `Event` →
> `Core::process_event` → `Vec<Effect>` → shell executes → `Core::view()`
> (see `core/src/lib.rs` and `slint/src/lib.rs`). The "Application API"
> section below (versioned request/result messages + per-language bindings)
> describes the spec-level target API; no bindings layer exists in the
> workspace today. Likewise, the Storage API table's Pull/push and
> Export/import rows correspond to today's trait methods `sync`,
> `export_group`, `import_group`, `backup_dataset` and `restore_dataset`
> (`storage/src/lib.rs`). Tracked gaps are listed in
> [spec/working/divergences.md](spec/working/divergences.md).

The **core** owns validation, balances, history and conflict decisions.
Frontends own screens and input. A small host connects the core to storage
and device services. An adapter translates the shared API into calls for a
specific backend. Only the Git adapter needs to understand Git.

## Application API

Each frontend uses the same versioned messages. A binding translates them for
a particular language or framework. A frontend can start with saved examples.

| Request | Result |
|---|---|
| Query · `ListGroups` | Groups in the opened storage with their members |
| Query · `GetGroup(id)` | Members, expenses, balances by currency, disputes and pending sync status |
| Query · `ReadHistory(scope)` | Changes with authors, times and before/after values; scope is the dataset, one group or one record |
| Command · `CreateGroup(change_id, group)` | Saved change ID or a structured error |
| Command · `CreateExpense(change_id, expense)` | Saved change ID or a structured error |
| Command · `ResolveExpense(change_id, expense_id, reviewed_ids, outcome)` | Saved change ID or updated versions to review |

Use the [domain types](spec/domain-model.md). Across languages, send decimals
as strings and fractions as numerator and denominator strings. Keep error codes
stable so each frontend can explain a problem in its own words.

## Saving an expense offline

1. The frontend sends a command. The core validates it and prepares a history entry.
2. The host runs the core's [save request](spec/events.md) through the storage API.
3. On success the core tells open views to refresh. On failure the form stays open.
4. Later, sync brings in remote changes and sends pending ones. The core checks
   for [conflicts](spec/history.md#expense-conflicts) even if storage merged cleanly.

## Storage API

| Operation | Contract |
|---|---|
| Open / load | Return the dataset's groups, disputed versions and pending changes. |
| Commit | Check expected versions and save data, history and pending sync status together. Retrying a change ID is safe. |
| Read history | Include previous values and deleted records; scope is the dataset, one group or one record. |
| Pull / push | Exchange changes by ID across the whole dataset. Keep unacknowledged changes queued. Reject a remote bound to a different dataset. |
| Export / import | Transfer one group or the whole dataset. Preserve records, history, disputes and pending work across backends. |

One storage holds one dataset with a persistent dataset ID; groups get their IDs
from the app at creation. Event and change IDs are dataset-wide, and every event
is scoped to its group by `group_id`. Repository access exposes all groups in
the dataset, and no adapter assumes a single group per storage or per device.
A backend may rebuild state from history or store both together. Device settings
and credentials stay local. The core requests device services through the host,
which returns results or errors tied to the original request.

## Working in parallel

Start with one shared test case. In an empty group Ana pays CHF 12 for
herself and Bo, split equally, while offline. Expect Ana at +6, Bo at −6,
one history entry and one pending change. After sync only the pending count
drops to zero.

- **Frontend** builds the expense form against example API replies.
- **Core** tests commands and [accounting](spec/accounting.md) with in-memory storage.
- **Storage** runs the same [history cases](spec/history.md) against each adapter.

To check that the parts fit, save through one frontend, read through a second,
then switch storage and repeat. Balances and history must agree without changing
the core. No particular UI toolkit, transport or file format is required.
