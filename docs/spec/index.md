# BorrowChecker — behavior spec

BorrowChecker helps groups track shared expenses and settle up. Several groups
can live in one storage. These pages describe the planned app. Start with the
[user flows](user-flows.md) for a tour.

| Question | Where to look |
|---|---|
| What do the terms mean? | [Glossary](glossary.md) |
| What does the app store? | [Domain model](domain-model.md) |
| How do changes work? | [Events and effects](events.md) |
| What rules apply across screens? | [Features](features.md) |
| What does the app look like? | [UI](ui.md) |
| How are balances calculated? | [Accounting](accounting.md) |
| Who changed what? | [History and conflicts](history.md) |
| How do the parts fit together? | [Architecture](../architecture.md) |

## Open decisions

### OD-1 — How should current state be maintained?

Both options preserve the same history across devices and backends.

- **Event sourcing** — rebuild the current records from the history of changes.
- **Direct state** — save current records and their history in one operation.

[Differences from the current app](working/divergences.md) are background notes.
