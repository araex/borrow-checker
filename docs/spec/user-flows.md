# User flows

Each flow includes an optional sequence diagram. The [save rules](events.md)
apply throughout.

---

## Flow 1 — Onboarding / join group

Enter a group URL or scan a QR code. Open and validate the group, load the
first ledger and show identity selection. A group without ledgers opens empty
and offers **New trip** (Flow 5). SSH uses the device's key and an invitation
containing the complete host public key, declared algorithm, host/port and
fingerprint; the app verifies the normalized endpoint, decoded algorithm and
fingerprint encoding from Flow 13 before pinning and cloning. A manually
entered SSH URL requires an existing trusted pin. HTTPS uses a valid certificate
and a token provisioned separately. There is no first-contact host-key prompt.

If access fails or storage is empty or invalid, stay on onboarding.
Only a successful join emits `group.joined` locally.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend (git)
    U->>UI: enter/scan group URL
    UI->>C: JoinGroup { remote_url }
    C->>B: clone + load group/ledgers/expenses
    alt clone/validation fails
        B-->>C: error
        C-->>UI: notify error
    else ok
        B-->>C: loaded group
        C->>C: group.joined (local)
        C-->>UI: render entity selection
    end
```

</details>

---

## Flow 2 — Pick or create your identity

Pick a person to sign in as on this device (`entity.selected`), or enter a
new name. Reject duplicates inline. After saving `entity.added`, select the
new person automatically.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: tap entity / type new name
    alt existing entity
        UI->>C: entity.selected { entity_id }
        C-->>UI: render main view
    else new name
        UI->>C: AddEntity { display_name }
        C->>C: check name unique
        alt duplicate
            C-->>UI: notify error
        else ok
            C->>B: persist change and history
            B-->>C: saved locally
            C->>C: entity.selected (local)
            C-->>UI: render main view
        end
    end
```

</details>

---

## Flow 3 — Manage group entities

In settings, rename a member (`entity.renamed`) or remove one
(`entity.removed`). Reject duplicate names and removal of your own identity.
Keep removed members identifiable in past expenses and settlements.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: rename / remove entity
    UI->>C: RenameEntity or RemoveEntity
    C->>C: validate
    alt invalid
        C-->>UI: notify error
    else ok
        C->>B: persist change and history
        B-->>C: saved locally
        C-->>UI: render updated members
    end
```

</details>

---

## Flow 4 — Create / edit / delete an expense

Tap **+** or open an expense. Enter the description, amount, currency, time,
payer and [splits](accounting.md#allocating-shares). An edit replaces the full
expense. Deleting removes it from balances and keeps its history.

Save locally and refresh the ledger. Show validation errors inline and keep the
form open if saving fails. Offline changes wait for sync.

**Shared events** · `expense.created`, `expense.updated`, `expense.deleted`

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: fill expense form, tap +
    UI->>C: CreateExpense { expense }
    C->>C: validate payload
    alt invalid
        C-->>UI: notify error (no event)
    else valid
        C->>B: persist change and history
        B-->>C: saved locally
        C-->>UI: render updated ledger
    end
```

</details>

---

## Flow 5 — Browse ledgers and switch between them

Select a ledger in the header to load its expenses (`ledger.switched`, local).
For a new trip, choose a name and participants from the group. Save
`ledger.created` before switching. Reject participants outside the group.

Ledger settings also support `ledger.renamed`, `ledger.participant_added`
and `ledger.participant_removed`.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: tap ledger / "new trip"
    alt switch
        UI->>C: ledger.switched { ledger_id }
        C-->>UI: render ledger
    else new trip
        UI->>C: CreateLedger { ledger }
        C->>B: persist change and history
        B-->>C: saved locally
        C->>C: ledger.switched (local)
        C-->>UI: render new ledger
    end
```

</details>

---

## Flow 6 — View balances

Open a ledger to see expenses and [payable balances](accounting.md#payable-balances).
If a dispute is open, show the expenses and a link to Flow 11 in place of balances.
Viewing a ledger leaves shared data unchanged.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    participant UI as App UI
    participant C as Core
    UI->>C: ledger.switched { ledger_id }
    alt disputed expense
        C-->>UI: show expenses and conflict review link
    else no disputes
        C->>C: fold events → balances
        C-->>UI: render balances + expenses
    end
```

</details>

---

## Flow 7 — Settle up

1. Open **Settle** to find the [fewest payments](features.md#settlement-optimization)
   per currency. Resolve any disputed expenses first.
2. Choose all or part of a debt. For [conversion](accounting.md#converted-payments),
   confirm the debt cleared, payment and rate. A fallback rate needs explicit approval.
3. Confirm payment. Recheck for disputes and refresh if one appeared. Otherwise
   validate the [settlement](domain-model.md#settlement), save `settlement.recorded`
   and update balances. Invalid payments leave the ledger unchanged.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    participant FX as FX API
    U->>UI: open Settle
    break known expense conflict
        UI-->>U: direct to conflict review
    end
    UI->>C: request suggestions for a currency
    opt more than 16 nonzero payable balances
        C-->>UI: warn about search time
        U->>UI: continue or skip
        UI->>C: report choice
    end
    break skipped
        C-->>UI: keep balances available
    end
    C->>C: find fewest transfers
    break cancelled, stale or insufficient resources
        C-->>UI: explain and retain current balances
    end
    C-->>UI: render optimal payments
    U->>UI: select amount to clear
    opt pay in another currency
        UI->>C: request conversion
        opt no user-supplied rate
            C->>FX: fetch_fx_rates
            FX-->>C: rate or lookup failure
        end
        C-->>UI: show both amounts and rate, flag any estimate
        U->>UI: confirm agreed rate or revise quote
    end
    U->>UI: confirm actual payment
    UI->>C: RecordSettlement { settlement }
    break conflict appeared
        C-->>UI: refresh and request conflict review
    end
    C->>B: persist change and history
    B-->>C: saved locally
    C-->>UI: render updated balances
```

</details>

---

## Flow 8 — Sync / refresh

Refresh manually, at startup or when switching ledgers.

1. The backend pulls remote changes, validates source and union structure,
   compares complete event and change identities across the full local/remote
   union, and returns only checked, deduplicated candidates.
2. Core validates the candidate union before any merge. Only an
   accepted union is integrated; the view is refreshed and
   [conflicts](history.md#expense-conflicts) are flagged for review. A refusal
   causes no integration or push and keeps pending changes.
3. Push pending changes, including disputed versions, after integration. Report
   the outcome locally through `data.synced`.

If offline, authentication fails, or a later stage fails, notify the user and
keep pending changes. Integrations completed in earlier stages remain effective.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: pull to refresh
    UI->>C: sync
    C->>B: pull
    B->>B: validate structure, groups and event/change identities; deduplicate
    B-->>C: checked candidate events
    C->>C: validate candidate union before merge
    alt accepted
        C->>B: integrate and push queued events
        B-->>C: push result
        C->>C: data.synced (local)
        C-->>UI: render / notify
    else refused
        C-->>UI: notify; no merge or push
    end
```

</details>

---

## Flow 9 — Settings, export / import config

Settings show identity, group URL, members, ledgers, the public SSH key and the
host-key pin.

- **Export** an SSH invitation as a QR code (`config.exported`): the URL, device
  key pair (private-key exposure only through this intentional export), complete
  host public key, declared algorithm, host/port and fingerprint. For HTTPS,
  export only the URL; the token is provisioned and stored separately, never
  embedded in the URL or a journal.
- **Import** a valid code (`config.imported`) and join via Flow 1. Before
  changing a pin, verify the normalized URL endpoint, declared and decoded key
  algorithms, and the base64-no-padding SHA-256 fingerprint of the decoded key
  blob. A mismatch is `InvalidData`; a valid key conflicting with an existing
  pin is `HostKeyChanged` and never silently replaces it. A manually entered
  SSH URL requires an existing trusted pin. Joining requires a connection.
- **Reset** clears the local identity and returns to selection (`user.reset`).

These events stay on the device.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    U->>UI: export QR / scan QR / reset
    alt export
        C->>C: read config + credentials + host-key pin
        C->>C: config.exported (local)
        C-->>UI: show_qr
    else import
        UI->>C: scan_qr → config.imported (local)
        C->>C: join group (Flow 1)
    else reset
        C->>C: user.reset (local)
        C-->>UI: render entity selection
    end
```

</details>

---

## Flow 10 — Inspect history

Open group, ledger or record history. Select a change to see who made it,
when and what changed. Follow corrections without affecting the ledger.

Show local entries while offline and flag pending sync. Distinguish an empty
history from one that failed to load.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    participant UI as App UI
    participant C as Core
    UI->>C: ReadHistory(scope)
    alt log loaded
        C->>C: read entries from the folded log
        C-->>UI: render history
    else log failed to load
        C-->>UI: notify and offer retry
    end
```

</details>

---

## Flow 11 — Resolve an expense conflict

1. Open a dispute from the ledger or sync result. Compare authors, times and
   changes, including deletions.
2. Pick a version or revise the expense. Closing without confirming leaves it open.
3. Save `expense.resolved` with [all reviewed IDs](history.md#expense-conflicts).
   If they changed, review again. Invalid input or a failed save leaves the dispute open.
4. Sync the decision like any other change. Restore balances after the last dispute closes.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as Member
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: review versions and confirm outcome
    UI->>C: ResolveExpense(expense_id, reviewed_ids, outcome)
    C->>C: validate outcome
    C->>B: persist change and history if versions still match
    alt versions changed
        B-->>C: current versions
        C-->>UI: show updated choices for review
    else saved
        B-->>C: saved locally
        C-->>UI: render updated ledger
    end
```

</details>

---

## Flow 12 — Create a group

Choose **New group** on the onboarding screen and enter your name. The app
assigns a group ID and saves `group.created` and your `entity.added` in one
change with one shared `change_id`, actor and timestamp. When published, one
Git commit holds both event files. No connection is needed. The new person becomes the selected identity, as
in Flow 2. A remote can be attached later (Flow 13).

---

## Flow 13 — Attach a remote

In settings, enter or scan a repository URL. For SSH, the QR invitation carries
the complete host public key, its declared algorithm, the host and port, and
its fingerprint. Before connecting, the app requires the invitation endpoint
to match the normalized URL endpoint (including default port 22), the declared
algorithm to match the decoded key, and the fingerprint to equal base64 without
padding of SHA-256 over the decoded key blob. A mismatch is `InvalidData` and
changes no pin. Only then does the app write the host-specific entry to its
app-owned `known_hosts`; there is no first-contact prompt. A valid key that
conflicts with an existing pin is `HostKeyChanged`, and the pin is never
silently replaced. HTTPS uses a valid server certificate instead. A missing or
changed SSH pin, or an untrusted HTTPS certificate, is refused before
credentials or event data are sent. A manually entered SSH URL requires an
existing trusted pin. The app attaches the remote to the group.

When a remote is attached for the first time, the app first validates the local
snapshot's structure and complete identities, even when the remote is absent.
It then checks the remote's structure. A malformed local or remote snapshot, or
one with events but not exactly one `group.created`, is refused. The app
compares the remote with the local log without moving refs.
The first row that applies decides the candidate action:

| Remote | Local log | Result |
|---|---|---|
| No events | No events | Refuse. There is nothing to adopt. |
| No events | Has events | Push the local log. |
| Has events | No events | Adopt the remote's events. |
| Has events of another group | Has events | Refuse. |
| Has events of the same group | Has events | Sync as usual (Flow 8). |

Before any adoption, integration or publication, core validates the local log
with the deduplicated candidate union. A refusal causes no further ref moves
and preserves the pre-validation log and accepted tip; completed preparation
remains effective.

An authoritatively **empty remote** has no files under `events/`. A README or
`.gitignore` does not make it non-empty. Ambiguous discovery is not evidence of
absence and cannot authorize publication or a rewrite refusal.

On refusal, notify the user. The sync stops: nothing more is sent and no
further refs move; stages completed earlier remain effective. If the remote belongs to another group, the app stops syncing
with it until the user attaches a remote again.

If a step fails, the remote stays attached, and the events it has not confirmed
stay pending. A later sync tries again, as long as the remote passes the same
checks. Once a remote has confirmed a state, a deleted or rewritten log there
is refused. The app never publishes to it again on its own.
