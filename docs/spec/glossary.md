# Glossary

## Sharing expenses

- **Group** — a named collection of members, expenses, settlements and balances.
  The sole expense-sharing concept. It has its own UUID, assigned at creation;
  several groups can live in one storage.
- **Member** — a person in one group, with a stable ID and a display name. The
  same human in two groups is two member records. A removed member stays as a
  tombstone so past expenses and settlements keep resolving to its recorded name.
- **Expense** — a record of who paid how much, when and for whom.
- **Split** — one member's fixed share or fraction of the remaining expense.
- **Settlement** — a recorded payment and the debt it clears, including any
  currency conversion.
- **History** — the record of shared changes, including edits and deletions.

## How the app works

- **Storage** — stores one dataset and syncs it between devices. A dataset
  contains any number of groups. With Git, one repository holds one dataset, and
  repository access exposes all groups in it.
- **Backend** — a storage implementation, such as Git or in-memory.
- **Command** — a request the app can accept or reject.
- **Domain event** — a permanent record of an accepted shared change, such as
  `expense.created`. Every event is scoped to its group.
- **Effect** — work the core asks the host to perform, such as saving data.
- **Local session event** — a change on one device, such as `storage.opened`
  or `group.switched`. Never synced.

See the [domain model](domain-model.md) for fields and [events](events.md) for names.
