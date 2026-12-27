# User flows

Each flow includes an optional sequence diagram. The [save rules](events.md)
apply throughout.

---

## Flow 1 — Onboarding / join group

Enter a group URL or scan a QR code. Open and validate the group, load the
first ledger and show identity selection. A group without ledgers opens empty
and offers **New trip** (Flow 5). Git uses the device's SSH key to clone
the repository.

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

1. Pull remote changes. Combine them with local changes by ID and predecessor links.
2. Refresh the view and flag [conflicts](history.md#expense-conflicts) for review.
3. Push pending changes, including disputed versions. Report the outcome locally
   through `data.synced`.

If offline or authentication fails, notify the user and keep pending changes.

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
    B-->>C: remote changes?
    C->>C: combine histories and identify conflicts
    C->>B: push queued events
    B-->>C: push result
    C->>C: data.synced (local)
    C-->>UI: render / notify
```

</details>

---

## Flow 9 — Settings, export / import config

Settings show identity, group URL, members, ledgers and the public SSH key.

- **Export** the URL and keys as a QR code (`config.exported`).
- **Import** a valid code (`config.imported`) and join via Flow 1. Reject malformed
  codes. Joining requires a connection.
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
        C->>C: read config + ssh keys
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
step. No connection is needed. The new person becomes the selected identity, as
in Flow 2. A remote can be attached later (Flow 13).

---

## Flow 13 — Attach a remote

In settings, enter or scan a repository URL. On first contact, confirm the
server's host key fingerprint. The app attaches the remote to the group.

When a remote is attached for the first time, the app checks its structure. A
malformed remote, or one with events but not exactly one `group.created`, is
refused. The app then compares the remote with the local log. The first row
that applies decides:

| Remote | Local log | Result |
|---|---|---|
| No events | No events | Refuse. There is nothing to adopt. |
| No events | Has events | Push the local log. |
| Has events | No events | Adopt the remote's events. |
| Has events of another group | Has events | Refuse. |
| Has events of the same group | Has events | Sync as usual (Flow 8). |

An **empty remote** has no files under `events/`. A README or `.gitignore` does
not make it non-empty.

On refusal, notify the user. The sync stops: nothing more is sent and nothing
more changes. If the remote belongs to another group, the app stops syncing
with it until the user attaches a remote again.

If a step fails, the remote stays attached, and the events it has not confirmed
stay pending. A later sync tries again, as long as the remote passes the same
checks. Once a remote has confirmed a state, a deleted or rewritten log there
is refused. The app never publishes to it again on its own.
