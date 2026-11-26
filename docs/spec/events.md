# Events and effects

The app is modeled as **events in, effects out**, framework-neutrally: the core
receives events, updates its state, and returns effects to be executed by the shell.
This works with a Crux-style core or any other framework — no framework-specific types
are pinned here.

Whether the persisted representation is an append-only event log (event sourcing) or
direct state with events emitted alongside is an [open decision](index.md#od-1).
Either way, the vocabulary below is the same.

## Shared domain events (persisted in the backend, synced)

| Event | Payload (beyond envelope) |
|---|---|
| `group.joined` | `remote_url`: string — the group storage the device joined |
| `entity.added` | `entity`: Entity |
| `entity.renamed` | `entity_id`: UUID, `new_display_name`: string |
| `entity.removed` | `entity_id`: UUID |
| `ledger.created` | `ledger`: Ledger (a "new trip") |
| `ledger.renamed` | `ledger_id`: UUID, `new_display_name`: string |
| `ledger.participant_added` | `ledger_id`: UUID, `entity_id`: UUID |
| `ledger.participant_removed` | `ledger_id`: UUID, `entity_id`: UUID |
| `expense.created` | `expense`: Expense |
| `expense.updated` | `expense_id`: UUID, `expense`: Expense (full new state) |
| `expense.deleted` | `expense_id`: UUID |
| `settlement.recorded` | `settlement`: Settlement |

## Local session events (device-only, never synced)

| Event | Payload | Meaning |
|---|---|---|
| `entity.selected` | `entity_id`: UUID | this device's user picked their identity |
| `user.reset` | — | identity deselected, back to entity selection |
| `ledger.switched` | `ledger_id`: UUID | another ledger opened in the UI |
| `config.exported` | — | config/keys exported as QR |
| `config.imported` | — | config/keys imported from QR |
| `data.synced` | `remote_changed`: boolean, `pushed`: boolean | a sync with the backend finished |

## Effects

What the core may request the shell to do. Defined by what they do, not by which
framework capability implements them:

- **render** — update the UI from the new state
- **persist** — append event(s) to the backend storage
- **sync** — pull from / push to the backend
- **show_qr** / **scan_qr** — display or read a QR code (onboarding, config transfer)
- **read_ssh_keys** / **write_config** — access the device-local key material and app
  configuration
- **fetch_fx_rates** — query an external API for currency conversion rates
- **notify** — surface a message or error to the user
