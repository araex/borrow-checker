# Features

Cross-cutting features and their rules, beyond the individual
[user flows](user-flows.md).

## Multi-currency

Expenses can be recorded in any currency (ISO 4217). The settlement view can convert
all amounts into one target currency: user-supplied fixed rates win, missing rates are
fetched from an external FX API (`fetch_fx_rates`), and if that fails the rate falls
back to 1:1 with a visible notice.

## Settlement optimization

Given a ledger's expenses and settlements, the app computes a minimal set of pay-up
transfers that brings every participant's balance to zero, computed **per ledger**
(primary scope). Group-wide settlement may be added in the future, but there is no
user story for it yet. A recorded pay-up is a `settlement.recorded` event.

## Split types

Each split is either a **ratio** of the expense total (rational, e.g. 1/3) or a
**fixed amount** in the expense's currency. Ratio splits must sum to 1; fixed-amount
splits must sum to the amount. Exact rational arithmetic is a **goal**, not a hard
requirement — floating point is acceptable where exactness is impractical.

## Validation rules

Enforced on every shared event before it is persisted:

- entity display names are unique within the group and non-empty
- expense amounts are positive; currency is a valid ISO 4217 code
- `paid_by` and every split entity are participants of the expense's ledger
- ledger participants are entities of the group
- split ratios/amounts cover the whole expense (see Split types)

A failed validation rejects the event: nothing is persisted, the user sees an error.

## QR onboarding

The group URL plus the device's SSH keys can be exported as a QR code and imported on
another device to join the same group without retyping anything.

## Offline-first sync and backends

The app works fully offline. Local changes are queued as events and pushed on the next
sync; remote changes are pulled and the state rebuilt. The git repository is the
**primary, serverless backend** and the source of truth shared by the group.

Concurrent edits from multiple devices are assumed to be rare for now and need no
special handling yet — this is explicitly flagged for later refinement.

### Backend interface

The core talks to storage only through a backend interface, so other backends (e.g.
in-memory or local test backends) can be plugged in. The interface exposes:

- **list** the group's shared domain events (or the derived state, depending on OD-1)
- **append** one or more domain events
- **pull** remote changes
- **push** local events

The git backend implements this with a user-managed repository; the on-disk file
format is deliberately left open and is not part of this spec.
