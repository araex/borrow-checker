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
| Query · `GetLedger(id)` | Expenses, balances by currency, disputes and pending sync status |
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

Storage keeps an append-only log of [events](spec/events.md). The core folds
the log into current records each time it loads. Nothing else is stored as
truth. The API has two capabilities: a log and, once a remote is attached, an
exchange bound to that log.

| Capability | Operation | Contract |
|---|---|---|
| Log | Load | Return every event, which of them are pending, and a log revision, read at one point in time. |
| Log | Append | Add events in one step, only if the log revision is current. An event already present with the same content is skipped. The same ID with different content rejects the whole batch. |
| Exchange | Fetch | Download the remote's events within limits, for the log revision the core loaded. The local log does not change. |
| Exchange | Integrate | Add fetched events to the local log by ID, only if the log is still at that revision. |
| Exchange | Push | Send the local events the remote is missing. |

Storage unions events by ID. It never decides conflicts or validates domain
rules; the core does. Pending means local events missing from the last
accepted remote tip. Without an accepted remote tip, every local event is
pending.

Export and import move events through an [events file](spec/events.md#events-file).
The [storage design](storage-design.md) has the details.

The core answers `read_history` from the folded log. Storage has no history
operation of its own.

Device settings and credentials stay local. The core requests device services through the host,
which returns results or errors tied to the original request.

## Working in parallel

Start with one shared test case. In an empty ledger Ana pays CHF 12 for
herself and Bo, split equally, while offline. Expect Ana at +6, Bo at −6,
one history entry and one pending change. After sync only the pending count
drops to zero.

- **Frontend** builds the expense form against example API replies.
- **Core** tests commands and [accounting](spec/accounting.md) with in-memory storage.
- **Storage** runs the same [history cases](spec/history.md) against each adapter.

To check that the parts fit, save through one frontend, read through a second,
then switch storage and repeat. Balances and history must agree without changing
the core. No particular UI toolkit, transport or file format is required.
