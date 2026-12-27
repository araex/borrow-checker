# BorrowChecker — behavior spec

BorrowChecker helps a group track shared expenses and settle up. These pages
describe the planned app. Start with the [user flows](user-flows.md) for a tour.

| Question | Where to look |
|---|---|
| What do the terms mean? | [Glossary](glossary.md) |
| What does the app store? | [Domain model](domain-model.md) |
| How do changes work? | [Events and effects](events.md) |
| What rules apply across screens? | [Features](features.md) |
| How are balances calculated? | [Accounting](accounting.md) |
| Who changed what? | [History and conflicts](history.md) |
| How do the parts fit together? | [Architecture](../architecture.md) |

## Decisions

### OD-1 — How should current state be maintained? (closed)

**Event sourcing** is chosen. The event log is the only stored source of truth
for Group records. The core rebuilds them on every load. Dataset binding and
device-local session state are separate from that history.

[Differences from the current app](working/divergences.md) are background notes.
