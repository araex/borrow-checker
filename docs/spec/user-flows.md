# User flows

The nine flows of the app. Each flow has a short human description, then the template:
trigger, steps, events emitted (shared/local), effects, error cases — plus a sequence
diagram.

---

## Flow 1 — Onboarding / join group

A new user joins an existing group by pointing the app at the group's shared storage
(a git remote URL) and proving access with their SSH key. The app clones the storage,
loads the group, and shows the entity selection screen.

- **Trigger:** user starts the app for the first time (or after reset) and enters a
  group URL, or scans a join QR code.
- **Steps:**
  1. User enters/scans the group remote URL.
  2. System clones the storage into a local repository (effect: `persist` local setup,
     `read_ssh_keys` for auth).
  3. System validates the storage structure and loads group, ledgers, expenses.
  4. System emits `group.joined` (shared) and opens the first ledger.
- **Events:** `group.joined` (shared)
- **Effects:** `persist`, `read_ssh_keys`, `render`, `notify`
- **Error cases:** clone fails (bad URL/auth) → error, stay on onboarding; storage
  invalid or empty → error, no event emitted.

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend (git)
    U->>UI: enter/scan group URL
    UI->>C: group.joined { remote_url }
    C->>B: clone + load group/ledgers/expenses
    alt clone/validation fails
        B-->>C: error
        C-->>UI: notify error
    else ok
        C->>B: persist event
        C-->>UI: render entity selection
    end
```

---

## Flow 2 — Pick or create your identity

After joining, the user picks which group entity they are — or creates a new entity,
which then automatically becomes their identity.

- **Trigger:** entity selection screen after onboarding.
- **Steps:**
  1. User taps an existing entity → `entity.selected` (local), or enters a new name.
  2. For a new name: system checks uniqueness, creates the entity, emits `entity.added`
     (shared), and selects it (`entity.selected`, local).
- **Events:** `entity.selected` (local), `entity.added` (shared, only when creating)
- **Effects:** `persist`, `render`, `notify`
- **Error cases:** duplicate display name → inline error, no event.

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
        UI->>C: entity.added { entity }
        C->>C: check name unique
        alt duplicate
            C-->>UI: notify error
        else ok
            C->>B: persist
            C->>C: entity.selected (local)
            C-->>UI: render main view
        end
    end
```

---

## Flow 3 — Manage group entities

The user renames or removes entities in the group. Removed entities keep their history
in existing expenses and settlements (they are referenced by ID).

- **Trigger:** settings/members screen.
- **Steps:**
  1. User renames an entity → system emits `entity.renamed` (shared).
  2. User removes an entity → system emits `entity.removed` (shared); the entity must
     not be the currently selected identity.
- **Events:** `entity.renamed`, `entity.removed` (both shared)
- **Effects:** `persist`, `render`, `notify`
- **Error cases:** renaming to an existing name → error; removing the own identity →
  error; no event emitted.

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: rename / remove entity
    UI->>C: entity.renamed | entity.removed
    C->>C: validate
    alt invalid
        C-->>UI: notify error
    else ok
        C->>B: persist
        C-->>UI: render updated members
    end
```

---

## Flow 4 — Create / edit / delete an expense

The user records that someone paid for something and how it is split. Editing replaces
the expense wholesale; deleting removes it. All changes are events on the current
ledger.

- **Trigger:** "+" on a ledger view (create), tap an expense (edit), delete button.
- **Steps:**
  1. User fills in description, amount, currency, datetime, payer, and splits.
  2. System validates (positive amount, valid currency, splits reference participants
     and cover the whole amount).
  3. System emits `expense.created` / `expense.updated` / `expense.deleted` (shared)
     and re-renders the ledger.
- **Events:** `expense.created`, `expense.updated`, `expense.deleted` (shared)
- **Effects:** `persist`, `render`, `notify`
- **Error cases:** validation failure → inline error, no event; offline → event queued
  locally, persisted on next sync.

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    U->>UI: fill expense form, tap +
    UI->>C: expense.created { expense }
    C->>C: validate payload
    alt invalid
        C-->>UI: notify error (no event)
    else valid
        C->>B: persist event
        C-->>UI: render updated ledger
    end
```

---

## Flow 5 — Browse ledgers and switch between them

A group can contain many ledgers (trips). The user picks which one is open; switching
is a local view change, but creating a new ledger ("new trip") is a shared event.

- **Trigger:** ledger list in the header; "new trip" button.
- **Steps:**
  1. User taps a ledger → `ledger.switched` (local), expenses of that ledger load.
  2. User creates a new trip → system emits `ledger.created` (shared) with chosen name
     and participants, then switches to it.
- **Events:** `ledger.switched` (local), `ledger.created` (shared, on creation);
  `ledger.renamed`, `ledger.participant_added`, `ledger.participant_removed` (shared,
  from ledger settings)
- **Effects:** `persist`, `render`, `notify`
- **Error cases:** creating a ledger with participants not in the group → error.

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
        UI->>C: ledger.created { ledger }
        C->>B: persist
        C->>C: ledger.switched (local)
        C-->>UI: render new ledger
    end
```

---

## Flow 6 — View balances

The ledger view shows who owes what: per participant, the balance (paid minus share)
for the ledger, plus the list of expenses.

- **Trigger:** opening a ledger (read-only flow).
- **Steps:**
  1. System folds the ledger's expenses and settlements into balances.
  2. UI renders balances and the expense list.
- **Events:** none (derived view)
- **Effects:** `render`
- **Error cases:** none beyond sync errors.

```mermaid
sequenceDiagram
    participant UI as App UI
    participant C as Core
    UI->>C: ledger.switched { ledger_id }
    C->>C: fold events → balances
    C-->>UI: render balances + expenses
```

---

## Flow 7 — Settle up

The user sees the minimal set of pay-up transfers that zeroes all balances in the
ledger, optionally converted into one target currency, and can record a pay-up as a
settlement.

- **Trigger:** "Settle" view on a ledger.
- **Steps:**
  1. System computes suggested `Settlement` payments (fewest transfers per currency).
  2. Optionally the user picks a target currency; system converts via
     `fetch_fx_rates` (user-fixed rates win, fallback 1:1).
  3. User marks a pay-up as done → system emits `settlement.recorded` (shared).
- **Events:** `settlement.recorded` (shared)
- **Effects:** `render`, `fetch_fx_rates`, `persist`, `notify`
- **Error cases:** FX fetch fails → fallback rate 1:1 with a notice; recording a
  settlement with invalid entities → error.

```mermaid
sequenceDiagram
    actor U as User
    participant UI as App UI
    participant C as Core
    participant B as Backend
    participant FX as FX API
    U->>UI: open Settle
    UI->>C: compute settlement
    C-->>UI: render suggested payments
    U->>UI: choose target currency
    UI->>C: convert
    C->>FX: fetch_fx_rates
    FX-->>C: rates (or fallback 1:1)
    C-->>UI: render converted settlement
    U->>UI: mark pay-up done
    UI->>C: settlement.recorded { settlement }
    C->>B: persist
    C-->>UI: render updated balances
```

---

## Flow 8 — Sync / refresh

The app pulls remote changes and pushes local ones. Works offline: local events queue
up and are pushed on the next successful sync.

- **Trigger:** manual refresh button, or automatically on app start / ledger switch.
- **Steps:**
  1. System pulls from the backend; if the remote advanced, local state is rebuilt and
     the UI re-renders.
  2. System pushes queued local events.
  3. System emits `data.synced` (local) with the outcome.
- **Events:** `data.synced` (local)
- **Effects:** `sync`, `render`, `notify`
- **Error cases:** offline / auth failure → `notify`, events stay queued; concurrent
  edits are assumed rare (see features.md — refine later).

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
    C->>B: push queued events
    C->>C: data.synced (local)
    C-->>UI: render / notify
```

---

## Flow 9 — Settings, export / import config

The user views settings (identity, group URL, members, ledgers, SSH public key) and
can export the config + keys as a QR code to onboard another device, or import such a
QR code. Resetting the user returns to entity selection.

- **Trigger:** settings screen; "export QR"; QR scan; "reset".
- **Steps:**
  1. Export: system reads config + SSH keys, emits `config.exported` (local), shows QR.
  2. Import: system scans QR, emits `config.imported` (local), then runs Flow 1 with
     the imported URL.
  3. Reset: system emits `user.reset` (local) and clears the local identity.
- **Events:** `config.exported`, `config.imported`, `user.reset` (all local)
- **Effects:** `show_qr`, `scan_qr`, `read_ssh_keys`, `write_config`, `render`, `notify`
- **Error cases:** malformed QR → error; import without network → join fails as in
  Flow 1.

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
