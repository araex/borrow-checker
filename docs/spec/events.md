# Events and effects

A **command** requests a change. A **domain event** records what happened.
An **effect** asks the host to do work such as saving or fetching rates.

1. The core validates a command such as `CreateExpense`. Invalid input returns an error.
2. The host saves the change and history together on the device.
3. On success, publish `expense.created` and refresh the view. Sync can wait.
4. On failure keep the last saved state. If the result is unclear, check the
   change ID before retrying.

Sync preserves event IDs, change IDs and authors. Never run the original
command again.

Every load returns a log revision. A save is conditional on it: if the log
changed in between, the save is refused as stale. The core loads again and
checks the command against the new state before it retries.

## Event envelope

Every persisted event has an `id`, a `change_id`, a `type`, a `payload`, an
`at` timestamp, a `by` actor and a `previous` array of event IDs. Optional
`corrects` references the `change_id` of the complete change being corrected or
reversed; it does not reference an event ID. Unknown fields are preserved. The
[storage protocol](../storage-protocol.md) defines their canonical encoding and
validation.

A command has one `change_id`, actor and timestamp. All events it produces
share those three fields, while each event has its own ID and payload. One Git
commit holds the event files of one change. Each independent input forms
complete change groups. An incremental append batch need not contain
`group.created`; every nonempty log, remote or events-file snapshot and the
resulting candidate union has exactly one. Retrying a complete group with the
same event set and content is a no-op. Reusing its `change_id` with different content is an
identity conflict; the conflicting append, import or integration attempt
changes nothing, while stages completed earlier in the same sync remain
effective.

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
- **read_ssh_keys** / **write_config** — access the device-local key material, app
  configuration and the app-owned `known_hosts` file
- **fetch_fx_rates** — query an external API for currency conversion rates
- **notify** — surface a message or error to the user

## Host key pins

The QR invitation carries the server's complete host public key, its declared
algorithm, the host and port, and the key's fingerprint. Before the first
connection, the app requires the invitation endpoint to match the normalized
URL endpoint (including default port 22), the declared algorithm to match the
decoded key, and the fingerprint to equal base64 without padding of SHA-256
over the decoded key blob. A mismatch is `InvalidData` and changes no pin.
Only then does the app write the host-specific entry to its app-owned
`known_hosts`. During initialization, before workers start, it points `HOME`
once at its private directory and removes `SSH_AUTH_SOCK` once, never per
connection. Invitation handling never changes either variable. A valid key that
conflicts with an existing pin is `HostKeyChanged`;
the pin is never silently replaced.
There is no first-contact prompt. A missing or changed pin is a hard error: no
credentials or event data are sent.

## Events file

Events can be exported to one versioned JSON file that carries the group ID. It
is the interchange format between backends and the backup format. A valid file
contains at least one event and exactly one `group.created`, and its header
`group_id` matches every raw creation. An empty events file is `InvalidData`
and is never produced or accepted. Exporting an empty log
is also `InvalidData` and produces no file.

Importing adds the file's events to the local log. It never starts a sync by
itself. Imported events stay pending until a sync confirms them on the remote.

Recovery export is only a salvage artifact, not a valid events file or backup.
It may be incomplete, must report incomplete changes, and must not be imported
or presented as a valid backup.
