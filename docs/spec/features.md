# Features

## Multi-currency

Keep separate balances per currency. [Convert at payment time](accounting.md#converted-payments)
using a user-supplied rate first, then an external rate. If lookup fails,
label 1:1 as an estimate. Ask the user to accept it explicitly or enter a rate.

## Settlement optimization

Find the fewest transfers that settle a Group, separately for each original
currency. Count only [nonzero payable balances](accounting.md#payable-balances).
Group sizes are unrestricted.

| People | Action |
|---|---|
| Up to 16 | Start automatically. |
| 17 or more | Show count and currency, warn about time and offer Continue or Skip. |

Keep the app responsive. Allow cancellation and stop safely if memory runs low.
Leave other currencies available. Show only proven minimum plans and discard
stale results when balances change. [Examples](accounting.md#settlement-optimization-examples)

## Split types

[Fixed shares come first](accounting.md#allocating-shares). Ratios divide the rest.

## Validation rules

Check every shared change before saving.

- Member names are nonempty. Duplicate names are allowed; distinguish members by UUID.
- Payer and split participants belong to the Group.
- Expenses have a positive amount, an ISO 4217 currency and complete splits.

On failure show the error and save nothing.

## QR onboarding

Transfer the storage URL and SSH invitation by QR code. Repository access
normally exposes every Group there; membership is not access control.

## Offline-first sync and backends

Save locally even when offline. On sync, pull remote changes, validate the
whole dataset before integration and push queued changes. Keep all
[disputed versions](history.md#expense-conflicts) for review.

### Backend interface

Git is the primary backend. Every [storage adapter](../architecture.md#storage-api)
must preserve data and history when syncing or explicitly transferring data.
Opening another backend does not transfer data.
