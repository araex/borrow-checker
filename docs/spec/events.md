# Events and effects

A **command** requests a change. A **domain event** records what happened.
An **effect** asks the host to do work such as saving or fetching rates.

1. The core validates a command such as `CreateExpense`. Invalid input returns an error.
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
| `member.added` | `member_id`: UUID, `display_name`: string |
| `member.renamed` | `member_id`: UUID, `display_name`: string |
| `member.removed` | `member_id`: UUID |
| `expense.created` | `expense`: Expense |
| `expense.updated` | `expense_id`: UUID, `expense`: Expense (full new state) |
| `expense.deleted` | `expense_id`: UUID |
| `expense.resolved` | `expense_id`: UUID, `outcome`: either a full replacement Expense with the same ID and group or an explicit deletion. The envelope links all reviewed versions. |
| `settlement.recorded` | `settlement`: Settlement |

Every group in a dataset has exactly one `group.created`. Group creation is one
atomic change: `group.created` plus the `member.added` events for the creator and
any initial members, all sharing `group_id`, `change_id`, `by`, `at` and `basis`.

## Local session events (device-only, never synced)

| Event | Payload | Meaning |
|---|---|---|
| `storage.opened` | — | this device successfully opened a storage; the dataset's groups are listed |
| `member.selected` | `group_id`, `member_id`: UUID | this device's user picked their identity in a group |
| `identity.reset` | `group_id`: UUID | identity deselected in that group, back to member selection |
| `group.switched` | `group_id`: UUID | another group opened in the UI |
| `config.exported` | — | config/keys exported as QR |
| `config.imported` | — | config/keys imported from QR |
| `data.synced` | `remote_changed`: boolean, `pushed`: boolean | a sync finished, possibly with unresolved conflicts |

Identity is selected per group: the same device can act as a different member in
each group.

## Effects

What the core may request the shell to do. Defined by what they do, not by which
framework capability implements them:

- **render** — update the UI from the new state
- **open_storage** — connect to storage and load the dataset's groups
- **persist** — commit the local change and history together, returning success or failure
- **read_history** — retrieve entries for the dataset, a group or a record, including deleted records
- **sync** — pull from / push to the bound remote
- **show_qr** / **scan_qr** — display or read a QR code (onboarding, config transfer)
- **read_ssh_keys** / **write_config** — access the device-local key material and app
  configuration
- **fetch_fx_rates** — query an external API for currency conversion rates
- **notify** — surface a message or error to the user
