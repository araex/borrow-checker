# MVP progress tracker

Working document tracking which parts of `docs/spec/` the MVP branch
(`mvp/slint-crux`) already implements. Updated at each milestone commit.
Status: **done** / **partial** / **out of MVP scope**.

## Milestones

| Milestone | Content | Status |
|---|---|---|
| M1 | `storage/` crate: full `Storage` trait (load/commit/read_history/pull/push/export/import), `JsonFile` + `Memory` adapters, contract tests | done |
| M2 | `core/` rewrite: domain types, event envelope, validation, exact accounting, unit tests | pending |
| M3 | shell wiring: startup load, persist effect → storage commit, dispatch loop | pending |
| M4 | Slint UI: theme + Identity / Ledgers / Ledger detail / Expense form / Settings pages + settle dialog | pending |
| M5 | README + CI + this tracker finalized | pending |

## Spec flows (docs/spec/user-flows.md)

| Flow | MVP status | Notes |
|---|---|---|
| 1 Onboarding / join group | out of MVP scope | no git backend, no QR — local JSON group only |
| 2 Pick or create identity | pending | `entity.selected` + `entity.added`, duplicate names rejected |
| 3 Manage group entities | pending | add/rename/remove; removal = tombstone (history keeps the name), self-removal rejected |
| 4 Create / edit / delete expense | pending | equal-split UI; `expense.created/updated/deleted` envelopes |
| 5 Browse ledgers / switch / new trip | pending | `ledger.created/renamed`, participant add/remove, `ledger.switched` |
| 6 View balances | pending | exact balances + payable (rounded) display per accounting.md |
| 7 Settle up | partial | manual `settlement.recorded` (payer/receiver/amount, same currency); no optimization, no FX |
| 8 Sync / refresh | out of MVP scope | `pull`/`push` are no-ops on the local adapters |
| 9 Settings, export/import config | partial | entity/ledger management + `user.reset`; no QR (`config.exported/imported` out of scope) |
| 10 Inspect history | out of MVP scope (UI) | history is stored and readable via `Storage::read_history`; no UI yet |
| 11 Resolve expense conflict | out of MVP scope | no sync → no conflicts; envelope `previous` links already recorded |

## Spec features (docs/spec/features.md)

| Feature | MVP status | Notes |
|---|---|---|
| Multi-currency | partial | `currency` field kept, EUR only selectable, per-currency balances; no FX conversion |
| Settlement optimization | out of MVP scope | manual settlements only |
| Split types | partial | UI: equal split among chosen participants; core: `splits` list (fixed/ratio kinds) ready |
| Validation rules | pending | name uniqueness, participant membership, positive amounts, complete splits |
| QR onboarding | out of MVP scope | — |
| Offline-first sync and backends | partial | local-first JSON backend behind the full `Storage` trait; git adapter later |

## Domain events (docs/spec/events.md)

| Event | MVP status |
|---|---|
| `entity.added` / `entity.renamed` / `entity.removed` | pending |
| `ledger.created` / `ledger.renamed` / `ledger.participant_added` / `ledger.participant_removed` | pending |
| `expense.created` / `expense.updated` / `expense.deleted` | pending |
| `expense.resolved` | out of MVP scope (no conflicts without sync) |
| `settlement.recorded` | pending |
| `group.joined` | out of MVP scope (no remote groups) |
| `entity.selected` / `user.reset` / `ledger.switched` | pending (local session events) |
| `config.exported` / `config.imported` / `data.synced` | out of MVP scope |

## Open decisions (docs/spec/index.md)

- OD-1 (event sourcing vs direct state): MVP stores **both** — direct state
  plus the event-envelope history in one document, so either replay style can
  be derived later.
