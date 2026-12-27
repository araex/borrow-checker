# Events and effects

A **command** requests a change. A **domain event** records what happened.
An **effect** asks the host to do work such as saving or fetching rates.

1. The core validates a command such as `CreateExpense`. Invalid input returns an error.
2. The host saves the change and history together on the device.
3. On success, publish `expense.created` and refresh the view. Sync can wait.
4. On failure keep the last saved state. If the result is unclear, check the
   change ID before retrying.

Sync preserves event IDs and authors. Never run the original command again.

Every load returns a log revision. A save is conditional on it: if the log
changed in between, the save is refused as stale. The core loads again and
checks the command against the new state before it retries.

## Shared domain events (persisted in the backend, synced)

| Event | Payload (beyond envelope) |
|---|---|
| `group.created` | `group_id`: UUID |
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
| `expense.resolved` | `expense_id`: UUID, `outcome`: either a full replacement Expense with the same ID and ledger or an explicit deletion. The envelope links all reviewed versions. |
| `settlement.recorded` | `settlement`: Settlement |

## Local session events (device-only, never synced)

| Event | Payload | Meaning |
|---|---|---|
| `group.joined` | — | this device successfully opened a group |
| `entity.selected` | `entity_id`: UUID | this device's user picked their identity |
| `user.reset` | — | identity deselected, back to entity selection |
| `ledger.switched` | `ledger_id`: UUID | another ledger opened in the UI |
| `config.exported` | — | config/keys exported as QR |
| `config.imported` | — | config/keys imported from QR |
| `data.synced` | `remote_changed`: boolean, `pushed`: boolean | a sync finished, possibly with unresolved conflicts |

## Effects

What the core may request the shell to do. Defined by what they do, not by which
framework capability implements them:

- **render** — update the UI from the new state
- **open_group** — connect to storage and load the group
- **persist** — commit the local change and history together, returning success or failure
- **read_history** — retrieve entries for a group, ledger or record, including deleted records
- **sync** — pull from / push to the backend
- **show_qr** / **scan_qr** — display or read a QR code (onboarding, config transfer)
- **read_ssh_keys** / **write_config** — access the device-local key material and app
  configuration
- **confirm_host_key** — show the fingerprint of a server's host key on first contact
  and return the user's decision. The host key is pinned only after the user confirms.
  A declined key cancels the connection without pinning. A changed key later is a hard
  error, not a prompt
- **fetch_fx_rates** — query an external API for currency conversion rates
- **notify** — surface a message or error to the user

## Events file

Events can be exported to one versioned JSON file that carries the group ID. It
is the interchange format between backends and the backup format.

Importing adds the file's events to the local log. It never starts a sync by
itself. Imported events stay pending until a sync confirms them on the remote.
