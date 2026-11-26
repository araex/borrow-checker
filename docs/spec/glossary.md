# Glossary

Each term is defined exactly once, in plain words. Field-level structures live in
[domain-model.md](domain-model.md); event names live in [events.md](events.md).

- **Group** — the set of people sharing expenses, plus the shared storage that holds
  all their data. One group per repository.
- **Entity** — a person in a group, identified by a UUID with a display name. This is
  who pays and who owes.
- **Ledger** — one shared expense book, typically for a single occasion such as a trip.
  A ledger has a name, a set of participants (entities), and a list of expenses. All
  balances and settlements are computed per ledger.
- **Expense** — one entry in a ledger: someone paid an amount in some currency at some
  time, split among participants.
- **Split** — how an expense is divided among participants: either a ratio of the total
  or a fixed amount per participant.
- **Settlement** — a recorded pay-up: one entity transfers an amount in a currency to
  another entity, settling part of what is owed.
- **Backend** — the storage and sync interface the app talks to. Git (serverless, a
  user-managed repository) is the primary backend; other backends (e.g. for tests) can
  be plugged in behind the same interface.
- **Domain event** — a named, immutable record of something that happened in the shared
  group data (e.g. `expense.created`). Shared domain events are persisted in the
  backend and synced between devices.
- **Effect** — a request from the core to the outside world (render, persist, sync,
  show a QR code, fetch exchange rates, …). Effects are how the app produces side
  effects without the core doing them itself.
- **Local session event** — an event that concerns only the current device (e.g. which
  entity is selected, which ledger is open). Never persisted to the group backend,
  never synced.
