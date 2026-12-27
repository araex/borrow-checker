# User flows

Each flow includes an optional sequence diagram. The [save rules](events.md)
apply throughout.

---

## Flow 1 — Onboarding / open storage

Enter a repository URL or scan a QR code. Open and validate the dataset and
show its Groups. Select a Group to pick an identity (Flow 2). A dataset with
no Groups offers **New group** (Flow 5). SSH uses the device's key and an invitation
containing the complete host public key, declared algorithm, host/port and
fingerprint; the app verifies the normalized endpoint, decoded algorithm and
fingerprint encoding from Flow 13 before pinning and cloning. A manually
entered SSH URL requires an existing trusted pin. HTTPS uses a valid certificate
and a token provisioned separately. There is no first-contact host-key prompt.

If access or validation fails, stay on onboarding. Opening a backend never
copies data from the currently open backend.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend (git)
    U->>UI: enter/scan repository URL
    UI->>C: open storage connection
    C->>B: fetch and load dataset
    alt clone/validation fails
        B-->>C: error
        C-->>UI: notify error
    else ok
        B-->>C: loaded dataset
        C-->>UI: render Groups
    end
```

</details>

---

## Flow 2 — Pick or create your identity

In the selected Group, pick a member to act as on this device, or enter a
new name. Duplicate display names are allowed; distinguish members by UUID.
After saving registration, select the new member automatically. Remember the
selection per Group on this device only.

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
        UI->>C: select member locally for this Group
        C-->>UI: render main view
    else new name
        UI->>C: register member
        C->>C: check name is nonempty
        alt invalid
            C-->>UI: notify error
        else ok
            C->>B: persist change and history
            B-->>C: saved locally
            C->>C: select member locally
            C-->>UI: render main view
        end
    end
```

</details>

---

## Flow 3 — Manage Group members

In Group settings, rename or remove a member. Reject removal of your own
selected identity. Keep removed members identifiable in past expenses and
settlements. Neither action affects membership in another Group.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: rename / remove member
    UI->>C: request rename or removal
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

Save locally and refresh the Group. Show validation errors inline and keep the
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
        C-->>UI: render updated Group
    end
```

</details>

---

## Flow 5 — Browse Groups and switch between them

Select a Group in the header to load its expenses and restore its device-local
identity selection, if still valid. For a new trip, use **New group** (Flow 12).
Group settings support renaming the Group and managing its own members.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: tap Group / "new group"
    alt switch
        UI->>C: select Group locally
        C-->>UI: render Group
    else new trip
        UI->>C: create Group and register creator
        C->>B: persist change and history
        B-->>C: saved locally
        C->>C: select new Group locally
        C-->>UI: render new Group
    end
```

</details>

---

## Flow 6 — View balances

Open a Group to see expenses and [payable balances](accounting.md#payable-balances).
If a dispute is open, show the expenses and a link to Flow 11 in place of balances.
Viewing a Group leaves shared data unchanged.

<details>
<summary>Sequence diagram</summary>

```mermaid
sequenceDiagram
    participant UI as App UI
    participant C as Core
    UI->>C: select Group locally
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
   and update balances. Invalid payments leave the Group unchanged.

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

Refresh manually, at startup or when switching Groups. Sync and validation
cover the entire dataset. A rejected candidate can block sync for every Group;
each Group's pending badge filters the same dataset-level pending state.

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

Settings show the storage URL, the public SSH key and the host-key pin.
Group settings show members and the selected identity.

- **Export** an SSH invitation as a QR code (`config.exported`): the URL, device
  key pair (private-key exposure only through this intentional export), complete
  host public key, declared algorithm, host/port and fingerprint. For HTTPS,
  export only the URL; the token is provisioned and stored separately, never
  embedded in the URL or a journal.
- **Import** a valid code (`config.imported`) and open storage via Flow 1. Before
  changing a pin, verify the normalized URL endpoint, declared and decoded key
  algorithms, and the base64-no-padding SHA-256 fingerprint of the decoded key
  blob. A mismatch is `InvalidData`; a valid key conflicting with an existing
  pin is `HostKeyChanged` and never silently replaces it. A manually entered
  SSH URL requires an existing trusted pin. Joining requires a connection.
- **Reset** clears the selected Group's local identity and returns to selection (`user.reset`).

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
        C->>C: open storage (Flow 1)
    else reset
        C->>C: user.reset (local)
        C-->>UI: render member selection
    end
```

</details>

---

## Flow 10 — Inspect history

Open Group or record history. Select a change to see who made it,
when and what changed. Follow corrections without affecting balances.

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

1. Open a dispute from the Group or sync result. Compare authors, times and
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
        C-->>UI: render updated Group
    end
```

</details>

---

## Flow 12 — Create a group

Choose **New group** in the open backend (which can be local-only). Enter a
Group name and your own name. The app assigns a Group ID and saves
`group.created` and your `member.added` atomically, sharing a
`group_id`, `change_id`, actor, timestamp and empty causal basis. The new member authors both
events and becomes the selected identity for that Group. One Git commit holds
both event files. Once storage is open, creation needs no network.

---

## Flow 13 — Open or initialize a remote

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
existing trusted pin.

Open an initialized repository to discover its Groups. A new connection can
initialize a repository that authoritatively has neither dataset metadata nor
events. Initialization conditionally publishes only the dataset manifest
(preserving allowed root files). If another device wins, fetch and adopt its
manifest before publishing any Group events. Ambiguous discovery never
authorizes initialization.

For an existing binding, a different dataset ID is `DatasetMismatch`; missing
or rewritten accepted history is `RemoteRewritten` and is never republished
automatically. Notify the user and retain local work. New or fetched histories
still pass the whole-dataset pre-merge validation gate.

Opening another backend leaves data where it was. Explicit Group transfer and
dataset backup/restore have separate storage APIs; multiple saved connections
and Group transfer UI are deferred.
