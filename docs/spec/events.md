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

Every persisted event has an `id`, a `group_id`, a `change_id`, a `type`, a
`payload`, an `at` timestamp, a `by` actor, a per-record `previous` array of
event IDs and a same-Group causal `basis` array of change IDs. Optional
`corrects` references the `change_id` of the complete change being corrected or
reversed; it does not reference an event ID. Unknown fields are preserved.
Canonical bytes are authoritative across adapters and transfer paths; deep
unknown values are kept as exact standalone bytes (Envelope-only persistence
with a flat canonical value), never reparsed recursively. The
[storage protocol](../storage-protocol.md) defines their canonical encoding and
validation.

A command belongs to one Group and has one `change_id`, actor, timestamp and
causal basis. All events it produces share those fields, while each event has
its own ID and payload. One Git
commit holds the event files of one change. Each independent input forms
complete change groups. An incremental append batch need not contain
`group.created`; complete histories and candidate unions require exactly one
creation per represented Group. Several different Groups may coexist in one
dataset. Event and change IDs remain dataset-wide. Retrying a complete change with the
same event set and content is a no-op. Reusing its `change_id` with different content is an
identity conflict; the conflicting append, import or integration attempt
changes nothing, while stages completed earlier in the same sync remain
effective.

## Shared domain events (persisted in the backend, synced)

| Event | Payload (beyond envelope) |
|---|---|
| `group.created` | `group_id`: UUID matching envelope scope, `display_name`: string |
| `group.renamed` | `display_name`: string |
| `member.added` | `member_id`: UUID, `display_name`: string |
| `member.renamed` | `member_id`: UUID, `display_name`: string |
| `member.removed` | `member_id`: UUID |
| `expense.created` | `expense`: Expense |
| `expense.updated` | `expense_id`: UUID, `expense`: Expense (full new state) |
| `expense.deleted` | `expense_id`: UUID |
| `expense.resolved` | `expense_id`: UUID, `outcome`: either a full replacement Expense with the same ID in the same Group or an explicit deletion. The envelope links all reviewed versions. |
| `settlement.recorded` | `settlement`: Settlement |

Group creation and creator registration are saved in one atomic change. Both
events name the newly registered member as actor; the registration in that
same change satisfies the actor reference. The creation change has an empty
`basis`. Self-registration of a new member
in an existing Group may likewise name that member as actor.

## Local session events (device-only, never synced)

| Event | Payload | Meaning |
|---|---|---|
| Opened storage | — | this device successfully opened a storage connection |
| Selected identity | Group and member IDs | this device picked its identity for that Group |
| `user.reset` | — | identity deselected in the selected Group |
| Switched Group | Group ID | another Group opened in the UI |
| `config.exported` | — | config/keys exported as QR |
| `config.imported` | — | config/keys imported from QR |
| `data.synced` | `remote_changed`: boolean, `pushed`: boolean | a sync finished, possibly with unresolved conflicts |

## Effects

What the core may request the shell to do. Defined by what they do, not by which
framework capability implements them:

- **render** — update the UI from the new state
- **open storage** — connect to storage and discover its Groups without transferring data
- **persist** — commit the local change and history together, returning success or failure
- **read_history** — retrieve entries for a Group or record, including deleted records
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

## Export and restore

[Group export/import and dataset backup/restore](../storage-protocol.md#8-transfer-formats)
are separate operations. A Group export contains only that Group's complete
history, including historical members and actors. A dataset backup contains
all Group histories and the storage manifest. Both preserve event and change
IDs and canonical event bytes. Neither accepts or produces an empty event
file (`InvalidData`).

Importing a Group adds its events to the chosen dataset without changing the
dataset's identity. It never starts a sync; new events stay pending until
confirmed. Dataset restore is explicit and preserves the backed-up dataset ID.
Opening another backend is neither operation: a switch is staged — the new
backend is opened and validated before the handle is replaced, dataset-specific
state is reset, unresolved saves block the switch, and credentials never carry
over across endpoints.

Recovery export is only a salvage artifact, not a valid events file or backup.
It may be incomplete, must report incomplete changes, and must not be imported
or presented as a valid backup.
