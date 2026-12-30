# User flows

Each flow includes an optional sequence diagram. The [save rules](events.md)
apply throughout.

---

## Flow 1 — Onboarding / open a storage

Enter a storage URL on the backend-setup page (scanning a QR code is a
target, not implemented — see Flow 9). Open and validate the storage, list
the dataset's groups, then pick a group or create a new one and show identity
selection within it. Git remotes authenticate with the SSH key entered at
backend setup (key contents plus passphrase) or an HTTPS token — not the
device's own SSH setup.

If access fails or storage is invalid, stay on backend-setup. Only a
successful open emits `BackendOpened`. An empty but valid dataset offers
group creation.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend (git)
    U->>UI: enter storage URL
    UI->>C: SubmitBackendSetup
    C->>B: Effect::OpenBackend — clone + load dataset groups
    alt clone/validation fails
        B-->>C: error
        C-->>UI: BackendOpened { ok: false, error }
    else ok
        B-->>C: loaded dataset
        C-->>UI: BackendOpened { ok: true }
        C-->>UI: render group list
        U->>UI: pick group / new group
        UI->>C: SwitchGroup / CreateGroup
        C-->>UI: render member selection
    end
```

</details>

---

## Flow 2 — Join a group: pick or create your identity

When a group is current but this device has no identity in it yet — e.g. after
scanning an invite QR and opening a shared group, or after "Switch identity" —
the identity gate prompts to join: the heading is "Join {group}" and the
primary action is a name field plus "Join as new member"
(`JoinGroupAsNewMember`), which atomically adds the member record and selects
it as this device's identity, announcing "{name} joined {group}." (the change is
self-authored by the new member, like `CreateGroup`'s creator). Below that,
"Already a member of {group}? Pick your name:" lists the group's existing
members; tapping one joins without creating a member (`SelectIdentity`).
Only empty names are rejected inline ("Enter a name."); duplicate member names
are allowed — identity is the member UUID, never the name. In group settings
(with an identity already selected) `AddMember` still does not select the new
member: the acknowledgement only announces "{name} was added to {group}."
(only `CreateGroup` selects the creator automatically). Identity is selected
per group: the same device can act as a different member in each group.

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
        UI->>C: SelectIdentity { group_id, member_id }
        C-->>UI: render main view
    else new name
        UI->>C: AddMember { group_id, name }
        C->>C: check name non-empty (duplicates allowed)
        alt invalid
            C-->>UI: notify error
        else ok
            C->>B: persist change and history
            B-->>C: saved locally
            C-->>UI: announce "{name} was added to {group}."
        end
    end
```

</details>

---

## Flow 3 — Manage group and members

In group settings, rename the group (`group.renamed`), rename a member
(`member.renamed`) or remove one (`member.removed`). Duplicate group names
are rejected ("A group named {name} already exists."); duplicate member names
are allowed. Removal of your own identity is rejected
(`RemoveBlockReason::SelfMember`), along with other block reasons
(core/src/validation.rs `remove_block_reason`). Removed members stay as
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

Tap **+** or open an expense. Enter the description, amount, payer and
[splits](accounting.md#allocating-shares). Currency and time inputs are a
target — the shipped editor has none (`SetDraftCurrency`/`SetDraftDatetime`
events exist in the core without UI; EUR is the only supported currency).
The split is edited on the full split screen (opened from the "and split"
chip or the advanced-choice summary card): two tabs (Equally / Custom) plus
the "Split leftover equally" switch select between three independently
remembered choices; Done keeps the visit's edits, Back discards them.
An edit replaces the full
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
    UI->>C: SubmitExpense (delete: DeleteExpense(expense_id))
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
to load its expenses (`SwitchGroup`). For a new group, choose a name
and the initial members. `CreateGroup` saves one atomic change holding
`group.created` plus the `member.added` events for the creator
and initial members, then switches to it.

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
        UI->>C: SwitchGroup(group_id)
        C-->>UI: render group
    else new group
        UI->>C: CreateGroup
        C->>B: persist change and history
        B-->>C: saved locally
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
    UI->>C: SwitchGroup(group_id)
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

1. Open **Settle** in a group (the settle sheet) to find the
   [fewest payments](features.md#settlement-optimization)
   per currency (`ProposeSettlementPlan`). Resolve any disputed expenses first.
   **Target, not implemented:** settle all in one currency (default: the group's
   home currency) — [settle-all payments](accounting.md#settle-all-payments).
2. Choose all or part of a debt in that currency. Payment-time conversion remains
   target behavior (settle-all above); expense-time conversion is implemented
   ([converted expenses](accounting.md#converted-expenses)). Choosing part of a
   debt manually (`SetSettleFrom`/`SetSettleTo`/`SetSettleAmount` + `RecordSettlement`)
   exists in the core but has no shipped UI; the settle sheet is plan-based.
3. Confirm payment. Recheck for disputes and refresh if one appeared. Otherwise
   validate the [settlement](domain-model.md#settlement), save `settlement.recorded`
   and update balances. Invalid payments leave the group unchanged.

In the shipped UI, "Record payments" (`RecordSettlementPlan`) persists every
transfer in the proposed plan as Settlement records in one atomic batch. If a
currency has more than 32 nonzero payable balances, the plan fails with a
per-currency error shown in the settle sheet (core/src/settlement.rs
`MAX_MEMBERS` = 32, `PlanError::TooManyMembers`); there is no "warn about
search time" prompt.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as Member
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: open Settle
    break known expense conflict
        UI-->>U: direct to conflict review
    end
    UI->>C: ProposeSettlementPlan
    break more than 32 nonzero balances in a currency, stale or cancelled
        C-->>UI: per-currency error in the settle sheet; balances retained
    end
    C->>C: find fewest transfers
    C-->>UI: render proposed payments
    U->>UI: confirm payments
    UI->>C: RecordSettlementPlan (all transfers, one atomic batch)
    break conflict appeared
        C-->>UI: refresh and request conflict review
    end
    C->>B: persist change and history
    B-->>C: saved locally
    C-->>UI: render updated balances
```

Target (not implemented): pay in another currency — `fetch_fx_rates`, show
both amounts and the rate, flag any estimate, confirm the agreed rate.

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
   aborts the push. Report the outcome locally through `Synced`.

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
    UI->>C: Sync
    C->>B: pull
    B-->>C: remote changes?
    C->>C: combine histories and identify conflicts
    C->>B: push queued events
    B-->>C: push result
    C-->>UI: Synced (report)
```

</details>

---

## Flow 9 — Settings, export / import config

The shipped settings UI is the group-settings page (identity per group,
groups, members) plus the backend-setup page, reached via "Storage settings".
Displaying the storage URL and the public SSH key, and the QR export/import
below, are **target, not implemented** — no such UI or events exist (the
shell has only debug `testing::` export/import/backup/restore hooks, not
product flows).

- **Export** the storage URL and keys as a QR code (`config.exported`) — target.
- **Import** a valid code (`config.imported`) and open the storage via Flow 1.
  Reject malformed codes. Opening requires a connection. — target.
- **Reset** clears the local identity in the current group and returns to member
  selection (`ResetIdentity`) — implemented.

These events stay on the device.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    U->>UI: export QR / scan QR / reset
    alt export (target)
        C->>C: read config + ssh keys
        C->>C: config.exported (local)
        C-->>UI: show_qr
    else import (target)
        UI->>C: scan_qr → config.imported (local)
        C->>C: open storage (Flow 1)
    else reset
        UI->>C: ResetIdentity { group_id }
        C-->>UI: render member selection
    end
```

</details>

---

## Flow 10 — Inspect history

Open the dataset history (`LoadHistory`; the `ReadHistoryOperation` it
triggers is dataset-wide — there is no per-group or per-record scope).
**Target, not implemented:** selecting a change to see who made it, when and
what changed — no detail UI exists; the Activity tab renders rows only
(slint/ui/app.slint, core/src/view.rs `activity_entries`). Follow corrections
without affecting the group.

Show local entries while offline and flag pending sync. Distinguish an empty
history from one that failed to load.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    participant UI as App UI
    participant C as Core
    participant B as Backend
    UI->>C: LoadHistory
    C->>B: ReadHistoryOperation (dataset-wide)
    alt available
        B-->>C: entries
        C-->>UI: HistoryLoaded — render history rows
    else unavailable
        B-->>C: error
        C-->>UI: notify and offer retry
    end
```

</details>

---

## Flow 11 — Resolve an expense conflict

Disjoint concurrent edits of one expense (different top-level fields)
auto-merge without a dispute; a dispute opens only for same-field edits,
delete-vs-edit, or a merge that would be invalid
([history](history.md#expense-conflicts)).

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
    UI->>C: PickDisputeVersion { expense_id, version_id }
    Note over UI,C: confirm with ResolveKeepVersion { expense_id, version_id }, ResolveDeleteExpense { expense_id }, or ReviseDisputedVersion { expense_id, version_id }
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
