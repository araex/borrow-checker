# Features

## Multi-currency

Full design: [working/fx-multi-currency-design.md](working/fx-multi-currency-design.md)
(confirmed 2026-12-28). Summary of the confirmed decisions:

- **Allowed currencies** are hardcoded per software version — EUR, USD, GBP, CHF,
  JPY (EUR default) — and only ever grow across versions. The same list feeds every
  currency picker.
- **Expenses** keep their original currency, or carry an optional **manual exact
  rate** and are then [tracked in the converted currency](accounting.md#converted-expenses),
  with the original data preserved.
- **Balances** stay exact per currency. The balance view shows one entry per person
  listing all their non-zero currency balances, plus a per-person estimated total
  in the group's **home currency** — an estimate, because it uses
  only the daily rate, not historic rates. Offline or on fetch failure, only the
  exact per-currency lines show (with an explicit status caption).
- **Home currency** is an explicit group setting saved in the backend (default EUR),
  not derived from expenses.
- **Rates** come from exchangerate-api.com (v4 free tier, no key — the pre-rewrite
  PoC's provider), fetched lazily on first need and cached in memory for the
  session only — at most one fetch per base currency per session, refetched on
  next launch.
- **Settlement** offers per-currency plans and a [settle-all mode](accounting.md#settle-all-payments)
  whose rate is confirmed and frozen exact into the event (manual entry wins over
  the provider rate; offline, manual entry only; never a silent 1:1).

> **Implementation status (2026-12):** Expense currencies, the home-currency
> setting, rated expenses, per-person balance entries with estimated totals and
> the lazy rate fetch are implemented. Settle-all is design only (not yet
> implemented).

## Settlement optimization

Find the fewest transfers that settle a group, separately for each tracking
currency. Count only [nonzero payable balances](accounting.md#payable-balances).
Group member count is unrestricted; the solver caps nonzero payable balances
at 32 per currency (see below).

> **Implementation status (2026-12):** Core solver, Crux events and Slint UI
> wiring are implemented: selecting the Balances tab proposes the plan
> (`ProposeSettlementPlan`), the shell pushes `settlement_plans` into the
> tab's "Who owes whom" section (`slint/src/lib.rs`), and tapping a transfer
> row opens the single-payment record-payment sheet (`OpenSettle` /
> `SetSettleAmount` / `RecordSettlement` / `DismissSettle`) bound to that one
> obligation in its original currency. The 32-balance cap is enforced by the
> solver (`MAX_MEMBERS` in `core/src/settlement.rs`, surfaced as
> `PlanError::TooManyMembers`) and shown as a per-currency error under the
> section. The table below describes target UX.

| People | Action (target UX) |
|---|---|
| Up to 16 | Start automatically. |
| 17 or more | Show count and currency, warn about time and offer Continue or Skip. |

Keep the app responsive. Stopping safely if memory runs low is handled by the
search budget (no partial plan escapes). User cancellation is planned
follow-up work — see [Known limitation](#known-limitation-synchronous-search)
below. Leave other currencies available. Discard stale results when balances
change.
[Examples](accounting.md#settlement-optimization-examples)

### Proven minimum with heuristic fallback

The app tries to prove the minimum number of transfers first. When the exact
search cannot finish within its time budget, the app falls back to a
heuristic and clearly labels the plan as **not guaranteed minimal**. The user
can still review and accept the heuristic plan. This is a deliberate product
decision: realistic groups (under 10 nonzero balances) always get proven plans
in milliseconds; the heuristic path only triggers for unusually large groups
where an unproven but close-to-optimal plan is more useful than no plan.

The solver supports at most 32 nonzero balances per currency. Above that
limit, no plan is produced and the user is asked to settle some balances
manually first. (The 32-member limit comes from the solver's use of 32-bit
bitmasks; lifting it requires a different algorithm and is future work.)

Plans are bound to the group and balance snapshot they were computed from.
Recording a stale plan (after a group switch or balance change) is rejected
with a prompt to generate a new plan. Every transfer is validated before a
plan is shown and again before recording.

### Known limitation: synchronous search

Plan computation runs synchronously on the event path. A request-wide budget
(1 second, shared across all currencies and all search phases) bounds the
search time, but the UI thread is blocked during search; when the budget is
exhausted no partial plan is produced. The solver's `Budget` has a
`cancelled` callback hook, but no caller wires it today, so there is no
user-facing cancellation. Moving search to a background worker with
cancellation is planned follow-up work.

## Split types

[Fixed shares come first](accounting.md#allocating-shares). Ratios divide the rest.

## Validation rules

Check every shared change before saving.

- Group names are non-empty and unique within the dataset; exact duplicates are
  refused on create and rename.
- Member names are non-empty; duplicate names are allowed — records are
  distinguished by member UUID, never by name.
- Payer and split participants are members of the group.
- Expenses have a positive amount, a currency from the allowed list and complete
  splits; rated expenses additionally validate their [conversion](accounting.md#converted-expenses)
  exactly.
- Settlements have positive amounts and group members as parties.
- Every shared event carries its group's `group_id`; records reference only
  members of their own group.
- Incoming changes must be causally closed: every event referenced by
  `previous` and every change referenced by `basis` is present before integration.

On failure show the error and save nothing.

## QR onboarding

> **Implementation status:** Not implemented. Backend setup today is
> form-based (the core's `SubmitBackendSetup` event with backend kind, remote
> URL and secret fields); there is no QR config transfer in the core or the
> Slint shell. The flow below is target behavior.

Transfer the storage URL and SSH keys to another device by QR code. After
import, the device lists the storage's groups and the user picks one. Repository
access exposes all groups in the dataset — sharing a storage shares every group
in it.

## Offline-first sync and backends

Once connected to a storage, save locally even when offline. On sync, pull remote
changes and push queued ones. Validate the combined result even after a clean
merge. Concurrent edits of different top-level fields of one expense auto-merge
without a dispute; only same-field, delete-vs-edit or invalid merges open one
([expense conflicts](history.md#expense-conflicts)). Keep all
[disputed versions](history.md#expense-conflicts) for review.
A dispute blocks only its own group; other groups in the dataset stay available.
A remote bound to a different dataset is rejected.

Handling conflicts outside expenses, such as duplicate names created concurrently
on two devices, remains open.

### Backend interface

Git is the primary backend. One storage holds one dataset with several groups;
no adapter assumes a single group per storage or per device. Every
[storage adapter](../architecture.md#storage-api)
must preserve the same data and history when syncing or switching backends.
