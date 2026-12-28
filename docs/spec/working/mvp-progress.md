# MVP progress tracker

Working document tracking which parts of `docs/spec/` the MVP branch
(`mvp/slint-crux`) already implements. Updated at each milestone commit.
Status: **done** / **partial** / **out of MVP scope**. All milestones M1-M5 landed; M2-M4 in one commit because the shell and UI are coupled.

## Milestones

| Milestone | Content | Status |
|---|---|---|
| M1 | `storage/` crate: full `Storage` trait (load/commit/read_history/pull/push/export/import), `JsonFile` + `Memory` adapters, contract tests | done |
| M2 | `core/` rewrite: domain types, event envelope, validation, exact accounting, unit tests | done |
| M3 | shell wiring: startup load, persist effect → storage commit, dispatch loop | done |
| M4 | Slint UI (default std-widgets theme + light palette): Identity / Ledgers / Ledger detail / Expense form / Settle / Settings pages | done |
| M5 | README + CI + this tracker finalized | done |

## Spec flows (docs/spec/user-flows.md)

| Flow | MVP status | Notes |
|---|---|---|
| 1 Onboarding / join group | out of MVP scope | no git backend, no QR — local JSON group only |
| 2 Pick or create identity | done | `entity.selected` + `entity.added`, duplicate names rejected |
| 3 Manage group entities | done | add/rename/remove; removal = tombstone (history keeps the name), self-removal rejected |
| 4 Create / edit / delete expense | done | equal-split UI; `expense.created/updated/deleted` envelopes |
| 5 Browse ledgers / switch / new trip | done | `ledger.created/renamed`, participant add/remove, `ledger.switched` |
| 6 View balances | done | exact balances + payable (rounded) display per accounting.md |
| 7 Settle up | partial | manual `settlement.recorded` (payer/receiver/amount, same currency); no optimization, no FX |
| 8 Sync / refresh | out of MVP scope | `pull`/`push` are no-ops on the local adapters |
| 9 Settings, export/import config | partial (no QR) | entity/ledger management + `user.reset`; no QR (`config.exported/imported` out of scope) |
| 10 Inspect history | out of MVP scope (UI) | history is stored and readable via `Storage::read_history`; no UI yet |
| 11 Resolve expense conflict | done (resolve-before-push) | disputes derived from record heads during replay; sync gates the push on open conflicts (`SyncReport.conflicts`) and re-checks after every fetch; resolution is a durable `expense.resolved` linking all reviewed heads |

## Spec features (docs/spec/features.md)

| Feature | MVP status | Notes |
|---|---|---|
| Multi-currency | partial | `currency` field kept, EUR only selectable, per-currency balances; no FX conversion |
| Settlement optimization | out of MVP scope | manual settlements only |
| Split types | partial | done: equal split among chosen participants in the UI; core stores `splits` list with fixed/ratio kinds |
| Validation rules | done | name uniqueness, participant membership, positive amounts, complete splits |
| QR onboarding | out of MVP scope | — |
| Offline-first sync and backends | partial | done: local-first JSON backend; trait ready for git | local-first JSON backend behind the full `Storage` trait; git adapter later |

## Domain events (docs/spec/events.md)

| Event | MVP status |
|---|---|
| `entity.added` / `entity.renamed` / `entity.removed` | pending |
| `ledger.created` / `ledger.renamed` / `ledger.participant_added` / `ledger.participant_removed` | pending |
| `expense.created` / `expense.updated` / `expense.deleted` | pending |
| `expense.resolved` | done | tagged `outcome` (replacement/deletion); envelope `previous` links every reviewed head |
| `settlement.recorded` | done |
| `group.joined` | out of MVP scope (no remote groups) |
| `entity.selected` / `user.reset` / `ledger.switched` | done (local session events) |
| `config.exported` / `config.imported` / `data.synced` | out of MVP scope |

## Open decisions (docs/spec/index.md)

- OD-1 (event sourcing vs direct state): the core keeps direct state plus a
  tiny `last_event` index (record → last event ID, for envelope `previous`);
  the event log itself lives in the storage document and is loaded on demand
  via `Storage::read_history` (core `LoadHistory` → `ReadHistory` effect →
  `HistoryLoaded`), never held in the Model.

## Lazy per-ledger loading (post-M5 refinement)

- In-memory `Model` holds entities + ledger metadata + session + ONLY the
  current ledger's expenses/settlements; `Model::restrict_to_current_ledger()`
  applied on shell load.
- `Event::SwitchLedger` emits `Effect::ReadLedger` → shell `persist::read_ledger`
  → `Event::LedgerLoaded { ledger_id, data }` swaps the current ledger's records
  in the Model.
- `commit()` merges the partial in-memory model into the full disk document:
  wholesale replace of entities/ledgers/last_event/session, per-current-ledger
  merge of expenses/settlements. Disk layout unchanged (single JSON doc).
- History still on demand only (`LoadHistory`/`ReadHistory`), never in Model.
