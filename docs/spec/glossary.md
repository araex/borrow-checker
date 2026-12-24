# Glossary

## Sharing expenses

- **Group** — people who share expenses and their data. With Git, each group has one repository.
- **Entity** — a person in the group with a stable ID and a display name.
- **Ledger** — an expense book for one occasion, such as a trip. Each ledger has its own participants, balances and payments.
- **Expense** — a record of who paid how much, when and for whom.
- **Split** — one person's fixed share or fraction of the remaining expense.
- **Settlement** — a recorded payment and the debt it clears, including any currency conversion.
- **History** — the record of shared changes, including edits and deletions.

## How the app works

- **Backend** — stores group data and syncs it between devices.
- **Command** — a request the app can accept or reject.
- **Domain event** — a permanent record of an accepted shared change, such as `expense.created`.
- **Effect** — work the core asks the host to perform, such as saving data.
- **Local session event** — a change on one device, such as opening a ledger. Never synced.

See the [domain model](domain-model.md) for fields and [events](events.md) for names.
