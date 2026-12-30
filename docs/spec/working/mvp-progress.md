# MVP progress tracker

Working document tracking which parts of `docs/spec/` the current
implementation (merged to `main`) already implements. Updated at each
milestone commit.
Status: **done** / **partial** / **out of MVP scope**. All milestones M1-M5 landed; M2-M4 in one commit because the shell and UI are coupled.

## Milestones

| Milestone | Content | Status |
|---|---|---|
| M1 | `storage/` crate: full `Storage` trait (load/commit/lookup_change/current_version/read_history/sync/export_group/import_group/backup_dataset/restore_dataset/clear, `STORAGE_FORMAT_VERSION = 4`), `JsonFile` adapter in the `storage-json/` crate, `Memory` adapter in `storage/src/memory.rs`, contract tests | done |
| M2 | `core/` rewrite: domain types, event envelope, validation, exact accounting, unit tests | done |
| M3 | shell wiring: startup load, persist effect → storage commit, dispatch loop | done |
| M4 | Slint UI (custom dark design tokens in `slint/ui/theme.slint`): onboarding / backend-setup / home / group-new / group-settings / editor / review pages, plus payer / mode / ledger / member / add-member / settle sheets | done |
| M5 | README + CI + this tracker finalized | done |

## Spec flows (docs/spec/user-flows.md)

| Flow | MVP status | Notes |
|---|---|---|
| 1 Onboarding / join group | partial | backend setup exists (Git + JSON via `BackendConfig`, backend-setup page); no QR config transfer |
| 2 Pick or create identity | done | `Event::SelectIdentity`; duplicate member names allowed (records distinguished by member UUID), only empty names rejected |
| 3 Manage group members | done | add/rename/remove (`AddMember`/`RenameMember`/`RemoveMember`); removal = tombstone (`removed` flag, history keeps the name); self-removal rejected (`RemoveBlockReason::SelfMember`) |
| 4 Create / edit / delete expense | done | equal + custom splits (ratio/fixed shares); `expense.created/updated/deleted` envelopes |
| 5 Browse groups / switch / new group | done | `group.created`/`group.renamed`; group names unique; `Event::SwitchGroup` → `ReadGroup` → `Event::GroupLoaded` |
| 6 View balances | done | exact balances + payable (rounded) display per accounting.md; balances hidden while a conflict is open |
| 7 Settle up | done | settlement optimization (`core/src/settlement.rs`: `SettlementPlan`, `propose_plan`, max 32 nonzero balances per currency) with "Record payments" UI, plus manual same-currency `settlement.recorded`; no FX (EUR only) |
| 8 Sync / refresh | done (git backend) | `Storage::sync` (fetch → core gate → push) in `storage-git`; `JsonFile::sync()` is a local no-op (single-device backend) |
| 9 Settings, export/import config | partial (no QR) | group-settings + backend-setup pages exist; no QR config export/import (`config.exported`/`config.imported` not implemented) |
| 10 Inspect history | partial | Activity tab lists history (`LoadHistory` → `ReadHistory` effect → `HistoryLoaded`); no per-change detail view |
| 11 Resolve expense conflict | done (resolve-before-push) | disputes derived from record heads during replay; sync gates the push on open conflicts (`SyncReport.conflicts`, `Fold.open_conflicts`) and re-checks after every fetch; resolution is a durable `expense.resolved` linking all reviewed heads |

## Spec features (docs/spec/features.md)

| Feature | MVP status | Notes |
|---|---|---|
| Multi-currency | partial | `currency` field kept, EUR only selectable (`SUPPORTED_CURRENCIES`), per-currency balances; no FX conversion |
| Settlement optimization | done | `core/src/settlement.rs` (`SettlementPlan`, `propose_plan`, `MAX_MEMBERS = 32`); `ProposeSettlementPlan` proposes per-currency plans shown in the Balances tab's Who owes whom section; single payments are recorded one transfer at a time via `OpenSettle`/`SetSettleAmount`/`RecordSettlement` in the record-payment sheet (obligation currency, no conversion) |
| Split types | done | equal + custom splits; core stores `splits` list with fixed/ratio kinds (`SplitMode::Equal`/`Custom`) |
| Validation rules | done | duplicate member names allowed (UUID-distinguished), group names unique, participant membership, positive amounts, complete splits |
| QR onboarding | out of MVP scope | no QR config export/import flow (no events, no UI) |
| Offline-first sync and backends | done | git backend (`storage-git/`) + local JSON backend (`storage-json/`) behind the full `Storage` trait |

## Domain events (docs/spec/events.md)

| Event | MVP status |
|---|---|
| `group.created` / `group.renamed` | done |
| `member.added` / `member.renamed` / `member.removed` | done |
| `expense.created` / `expense.updated` / `expense.deleted` | done |
| `expense.resolved` | done | tagged `outcome` (replacement/deletion); envelope `previous` links every reviewed head |
| `settlement.recorded` | done |
| `SelectIdentity` / `ResetIdentity` / `SwitchGroup` / `Synced` | done (local session events — core `Event`s, not domain events) |
| `config.exported` / `config.imported` | out of MVP scope (not implemented) |

## Open decisions (docs/spec/index.md)

- OD-1 (event sourcing vs direct state): resolved — the implementation is
  event-sourced. Storage keeps the append-only envelope log
  (`storage/src/envelope.rs`; the git backend stores `events/<type>/<id>.json`
  per change), and the core replays it through `replay::validate_candidate`
  (`Model::replay`). The `Model` holds materialized state plus the
  `record_heads`/`heads` causal indexes (record → head event IDs for
  `previous` links, group → head change IDs for `basis` capture) — there is
  no `last_event` index. History is loaded on demand via `Storage::read_history`
  (core `LoadHistory` → `ReadHistory` effect → `HistoryLoaded`), never held
  in the Model.

## Lazy per-group loading (post-M5 refinement)

- In-memory `Model` holds groups (with their members) + session + ONLY the
  current group's expenses/settlements; `Model::restrict_to_current_group()`
  applied on shell load.
- `Event::SwitchGroup` emits `Effect::ReadGroup` → shell reads the group's
  records → `Event::GroupLoaded { group_id, generation, data }` swaps the
  current group's records in the Model; a generation counter rejects stale
  (ABA) responses, and the last-good view stays visible until the matching
  response arrives.
- `commit()` carries only the change's events plus the device-local session:
  the event-sourced document has no state snapshot — state is re-derived
  from the log on every load through the `Reducer`, so no disk merge is
  needed (`slint/src/persist.rs` `change_from_prepared`).
- History still on demand only (`LoadHistory`/`ReadHistory`), never in Model.
