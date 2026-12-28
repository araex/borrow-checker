# Events and effects

A **command** requests a change. A **domain event** records what happened.
An **effect** asks the host to do work such as saving or fetching rates.

1. The core validates a command such as `SubmitExpense`. Invalid input returns an error.
2. The host saves the change and history together on the device. All events of one
   change share `group_id`, `by`, `at` and `basis`.
3. On success, publish `expense.created` and refresh the view. Sync can wait.
4. On failure keep the last saved state. If the result is unclear, check the
   change ID before retrying.

Sync preserves event IDs, change IDs and authors. Never run the original command again.

## Shared domain events (persisted in the backend, synced)

`group_id` lives on the envelope, so payloads carry only their record fields.

| Event | Payload (beyond envelope) |
|---|---|
| `group.created` | `group_id`: UUID, `display_name`: string. Initial members are `member.added` events in the same change. |
| `group.renamed` | `display_name`: string |
| `group.home_currency_set` | `home_currency`: currency — the group's home currency setting (default EUR when never set). Added by the FX/multi-currency milestone. |
| `member.added` | `member_id`: UUID, `display_name`: string |
| `member.renamed` | `member_id`: UUID, `display_name`: string |
| `member.removed` | `member_id`: UUID |
| `expense.created` | `expense`: Expense (optionally rated, see domain-model.md) |
| `expense.updated` | `expense_id`: UUID, `expense`: Expense (full new state) |
| `expense.deleted` | `expense_id`: UUID |
| `expense.resolved` | `expense_id`: UUID, `outcome`: either a full replacement Expense with the same ID and group or an explicit deletion. The envelope links all reviewed versions. |
| `settlement.recorded` | `settlement`: Settlement (converted settlements freeze their rate; settle-all records one event per currency cleared) |

Every group in a dataset has exactly one `group.created`. Group creation is one
atomic change: `group.created` plus the `member.added` events for the creator and
any initial members, all sharing `group_id`, `change_id`, `by`, `at` and `basis`.

## Local session events (device-only, never synced)

| Event | Payload | Meaning | Core event (status) |
|---|---|---|---|
| `storage.opened` | — | this device successfully opened a storage; the dataset's groups are listed | implemented as `BackendOpened` |
| `member.selected` | `group_id`, `member_id`: UUID | this device's user picked their identity in a group | implemented as `SelectIdentity` |
| `identity.reset` | `group_id`: UUID | identity deselected in that group, back to member selection | implemented as `ResetIdentity` |
| `group.switched` | `group_id`: UUID | another group opened in the UI | implemented as `SwitchGroup` |
| `config.exported` | — | config/keys exported as QR | not implemented (target) |
| `config.imported` | — | config/keys imported from QR | not implemented (target) |
| `data.synced` | `remote_changed`: boolean, `pushed`: boolean | a sync finished, possibly with unresolved conflicts | implemented as `Synced`, but with a different payload (`attempt_id`, `integrated`, `pushed`, `pending`, `version`, `model`, `conflicts`, `error`) |

Identity is selected per group: the same device can act as a different member in
each group. (Core event names refer to the `Event` enum in `core/src/lib.rs`.)

## Effects

What the core may request the shell to do. Defined by what they do, not by which
framework capability implements them:

Status annotations refer to the `Effect` enum in `core/src/lib.rs`:

- **render** — update the UI from the new state — implemented as `Render`
- **open_storage** — connect to storage and load the dataset's groups —
  implemented as `OpenBackend` (create/open the configured backend)
- **persist** — commit the local change and history together, returning success
  or failure — implemented as `Persist`
- **read_history** — retrieve entries for the dataset, a group or a record,
  including deleted records — implemented as `ReadHistory`, but the core's
  `ReadHistoryOperation` is dataset-wide (it carries only a generation); the
  storage trait's `HistoryScope` supports All/Group/Record scopes
- **lookup_change** — look up the exact frozen change in storage during save
  recovery — implemented as `LookupChange`
- **reload_model** — re-read authoritative storage during recovery —
  implemented as `ReloadModel`
- **read_group** — load one group's records (expenses + settlements) from
  storage — implemented as `ReadGroup`
- **sync** — pull from / push to the bound remote — implemented as `Sync`
- **show_qr** / **scan_qr** — display or read a QR code (onboarding, config
  transfer) — not implemented (target)
- **read_ssh_keys** / **write_config** — access the device-local key material
  and app configuration — not implemented (target)
- **fetch_fx_rates** — query an external API for currency conversion rates —
  implemented. Provider: exchangerate-api.com v4 (free tier, no key; the
  pre-rewrite PoC's provider); one call returns the full daily table for one
  base currency. Fetched lazily on first need, cached in memory for the session
  only (at most one fetch per base currency per session, refetched on next
  launch; failed fetches are remembered for the session and surfaced in the UI).
  Never persisted to the synced event log.
- **notify** — surface a message or error to the user — implemented as `Notify`
