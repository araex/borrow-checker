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
             Git      In-memory
```

The **core** owns validation, balances, history and conflict decisions.
Frontends own screens and input. A small host connects the core to storage
and device services. An adapter translates the shared API into calls for a
specific backend. Only the Git adapter needs to understand Git.

## Application API

Each frontend uses the same versioned messages. A binding translates them for
a particular language or framework. A frontend can start with saved examples.

| Request | Result |
|---|---|
| Query · Group by ID | Expenses, balances by currency, disputes and pending sync status |
| Query · `ReadHistory(scope)` | Changes with authors, times and before/after values |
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

Storage keeps an append-only log of [events](spec/events.md) and a persistent
storage manifest. Events are the only source of truth for accounting; the core
folds them into Group records each time it loads. The API has two capabilities:
a dataset-wide log and, once a remote is attached, an exchange bound to it.

| Capability | Operation | Contract |
|---|---|---|
| Log | `load` | Return the reduced state, manifest if initialized, local version and pending event IDs. |
| Log | `commit` | Atomically save the command-validated change against `expected_version`. Identical complete changes are no-ops; differing content under the same ID rejects the batch. |
| Exchange | `sync` | Fetch, validate the entire candidate in core, integrate and push conditionally. Report partial progress if a later stage fails. |

Storage checks structure and unions events by ID. It never decides domain
conflicts or validates financial rules; the core does. Pending means local events missing from the last
accepted remote tip. Without an accepted remote tip, every local event is
pending.

Explicit [Group transfer and dataset backup/restore](spec/events.md#export-and-restore)
preserve event history; opening a different backend transfers nothing. A
backend switch is staged: the new backend is opened and its hydration validated
before the handle is replaced, dataset-specific revision, history and selection
are reset and old callbacks invalidated, unresolved saves block the switch, and
credentials never carry over across endpoints.
The [storage design](storage-design.md) has the details.

Storage's `read_history` provides shared events by dataset, Group or record
within a Group. The core turns them into history views.

Device settings and credentials stay local. The core requests device services through the host,
which returns results or errors tied to the original request.

## Working in parallel

Start with one shared test case. In a Group with no expenses Ana pays CHF 12 for
herself and Bo, split equally, while offline. Expect Ana at +6, Bo at −6,
one history entry and one pending change. After sync only the pending count
drops to zero.

- **Frontend** builds the expense form against example API replies.
- **Core** tests commands and [accounting](spec/accounting.md) with in-memory storage.
- **Storage** runs the same [history cases](spec/history.md) against each adapter.

To check that the parts fit, save through one frontend, read through a second,
then explicitly transfer the Group to a different store and repeat. Balances and history must agree without changing
the core. No particular UI toolkit, transport or file format is required.
