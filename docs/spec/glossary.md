# Glossary

## Sharing expenses

- **Group** — an expense-sharing book, such as a trip, with its own members, expenses, balances and payments.
- **Member** — a person recorded in one Group with a stable ID and a display name.
- **Expense** — a record of who paid how much, when and for whom.
- **Split** — one person's fixed share or fraction of the remaining expense.
- **Settlement** — a recorded payment and the debt it clears, including any currency conversion.
- **History** — the record of shared changes, including edits and deletions.

## How the app works

- **Backend** — stores and syncs a dataset, which can contain several Groups.
- **Dataset** — storage-level identity and event history, not an expense-sharing concept.
- **Command** — a request the app can accept or reject.
- **Domain event** — a permanent record of an accepted shared change, such as `expense.created`.
- **Effect** — work the core asks the host to perform, such as saving data.
- **Local session event** — a change on one device, such as selecting a Group. Never synced.

See the [domain model](domain-model.md) for fields and [events](events.md) for names.
