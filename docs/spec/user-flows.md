# User flows

Each flow includes an optional sequence diagram. The [save rules](events.md)
apply throughout.

---

## Flow 1 — Onboarding / open a storage

Enter a storage URL or scan a QR code. Open and validate the storage, list the
dataset's groups, then pick a group or create a new one and show identity
selection within it. Git uses the device's SSH key to clone the repository.

If access fails or storage is invalid, stay on onboarding. Only a
successful open emits `storage.opened` locally. An empty but valid dataset
offers group creation.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend (git)
    U->>UI: enter/scan storage URL
    UI->>C: OpenStorage { remote_url }
    C->>B: clone + load dataset groups
    alt clone/validation fails
        B-->>C: error
        C-->>UI: notify error
    else ok
        B-->>C: loaded dataset
        C->>C: storage.opened (local)
        C-->>UI: render group list
        U->>UI: pick group / new group
        UI->>C: select or create group
        C-->>UI: render member selection
    end
```

</details>

---

## Flow 2 — Pick or create your identity

In the chosen group, pick a member to sign in as on this device
(`member.selected`), or enter a new name. Reject empty and duplicate names
inline. After saving `member.added`, select the new member automatically.
Identity is selected per group: the same device can act as a different member
in each group.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: tap member / type new name
    alt existing member
        UI->>C: member.selected { group_id, member_id }
        C-->>UI: render main view
    else new name
        UI->>C: AddMember { group_id, display_name }
        C->>C: check name non-empty and unique in group
        alt invalid
            C-->>UI: notify error
        else ok
            C->>B: persist change and history
            B-->>C: saved locally
            C->>C: member.selected (local)
            C-->>UI: render main view
        end
    end
```

</details>

---

## Flow 3 — Manage group and members

In group settings, rename the group (`group.renamed`), rename a member
(`member.renamed`) or remove one (`member.removed`). Reject duplicate group and
member names and removal of your own identity. Removed members stay as
tombstones, identifiable in past expenses and settlements.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: rename group / rename / remove member
    UI->>C: RenameGroup, RenameMember or RemoveMember
    C->>C: validate
    alt invalid
        C-->>UI: notify error
    else ok
        C->>B: persist change and history
        B-->>C: saved locally
        C-->>UI: render updated group
    end
```

</details>

---

## Flow 4 — Create / edit / delete an expense

Tap **+** or open an expense. Enter the description, amount, currency, time,
payer and [splits](accounting.md#allocating-shares). An edit replaces the full
expense. Deleting removes it from balances and keeps its history.

Save locally and refresh the group. Show validation errors inline and keep the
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
    UI->>C: CreateExpense { change_id, expense }
    C->>C: validate payload
    alt invalid
        C-->>UI: notify error (no event)
    else valid
        C->>B: persist change and history
        B-->>C: saved locally
        C-->>UI: render updated group
    end
```

</details>

---

## Flow 5 — Browse groups and switch between them

Open the groups sheet to see every group in the opened storage. Select a group
to load its expenses (`group.switched`, local). For a new group, choose a name
and the initial members. Save `group.created` before switching — one atomic
change holding `group.created` plus the `member.added` events for the creator
and initial members.

Group settings also support `group.renamed`, `member.added`, `member.renamed`
and `member.removed`.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: tap group / "new group"
    alt switch
        UI->>C: group.switched { group_id }
        C-->>UI: render group
    else new group
        UI->>C: CreateGroup { change_id, group }
        C->>B: persist change and history
        B-->>C: saved locally
        C->>C: group.switched (local)
        C-->>UI: render new group
    end
```

</details>

---

## Flow 6 — View balances

Open a group to see expenses and [payable balances](accounting.md#payable-balances).
If a dispute is open in that group, show the expenses and a link to Flow 11 in
place of balances; other groups stay available. Viewing a group leaves shared
data unchanged.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    participant UI as App UI
    participant C as Core
    UI->>C: group.switched { group_id }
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

1. Open **Settle** in a group to find the [fewest payments](features.md#settlement-optimization)
   per currency. Resolve any disputed expenses first.
2. Choose all or part of a debt. For [conversion](accounting.md#converted-payments),
   confirm the debt cleared, payment and rate. A fallback rate needs explicit approval.
3. Confirm payment. Recheck for disputes and refresh if one appeared. Otherwise
   validate the [settlement](domain-model.md#settlement), save `settlement.recorded`
   and update balances. Invalid payments leave the group unchanged.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as Member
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

Refresh manually, at startup or when switching groups.

1. Pull remote changes for the dataset. Combine them with local changes by ID
   and predecessor links.
2. Refresh the view and flag [conflicts](history.md#expense-conflicts) for
   review, per group.
3. Push pending changes once every conflict is resolved locally
   (resolve-before-push); a conflict that appears between resolving and pushing
   aborts the push. Report the outcome locally through `data.synced`.

If offline or authentication fails, notify the user and keep pending changes. A
remote bound to a different dataset is rejected.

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

Settings show identity (per group), storage URL, groups, members and the public
SSH key.

- **Export** the storage URL and keys as a QR code (`config.exported`).
- **Import** a valid code (`config.imported`) and open the storage via Flow 1.
  Reject malformed codes. Opening requires a connection.
- **Reset** clears the local identity in the current group and returns to member
  selection (`identity.reset`).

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
        C->>C: open storage (Flow 1)
    else reset
        C->>C: identity.reset (local)
        C-->>UI: render member selection
    end
```

</details>

---

## Flow 10 — Inspect history

Open dataset, group or record history. Select a change to see who made it,
when and what changed. Follow corrections without affecting the group.

Show local entries while offline and flag pending sync. Distinguish an empty
history from one that failed to load.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    participant UI as App UI
    participant C as Core
    participant B as Backend
    UI->>C: ReadHistory(scope)
    C->>B: read_history(scope)
    alt available
        B-->>C: entries
        C-->>UI: render history
    else unavailable
        B-->>C: error
        C-->>UI: notify and offer retry
    end
```

</details>

---

## Flow 11 — Resolve an expense conflict

1. Open a dispute from the group or sync result. Compare authors, times and
   changes, including deletions.
2. Pick a version or revise the expense. Closing without confirming leaves it open.
3. Save `expense.resolved` with [all reviewed IDs](history.md#expense-conflicts).
   If they changed, review again. Invalid input or a failed save leaves the dispute open.
4. Sync the decision like any other change. Restore balances after the last
   dispute in the group closes.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as Member
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: review versions and confirm outcome
    UI->>C: ResolveExpense(change_id, expense_id, reviewed_ids, outcome)
    C->>C: validate outcome
    C->>B: persist change and history if versions still match
    alt versions changed
        B-->>C: current versions
        C-->>UI: show updated choices for review
    else saved
        B-->>C: saved locally
        C-->>UI: render updated group
    end
```

</details>
