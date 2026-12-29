# BorrowChecker — FX and multi-currency

**Design proposal · Android-first · Slint · Local-only MVP**

> Status: CONFIRMED v1.0 — agreed in a grilling session with Sol, 2026-12-28.
> Every decision below was explicitly confirmed; nothing here is silently assumed.
> Proposed behavior, not yet implemented functionality.
>
> Revision 2026-12-29 (grilling session with Sol): **D6 revised** (unset home
> currency now derives from the first expense's tracking currency instead of
> defaulting to EUR) and **D11 added** (expenses-view balance header lists one
> exact line per non-zero currency). Both confirmed and implemented together.

**Recommendation:** multi-currency enters through **expense-time conversion with an
optional manual rate**, not through a payment-time conversion flow. A rated expense
keeps its original data forever but is *tracked* in the converted currency. Balances
stay exact per currency; a converted overview total is explicitly approximate (`~`).
Settlement offers per-currency plans (today's solver) plus a **settle-all** mode whose
rate is agreed, confirmed and frozen exact into the event.

## 1. Confirmed decisions

| # | Decision | Rationale |
|---|---|---|
| D1 | Conversion happens **at expense time** via an optional manual rate; the payment-time quote/confirm flow is **dropped** (too complicated). | Simplest model that preserves exact accounting; matches how people actually record "I paid in CHF, count it as EUR". |
| D2 | A rated expense **preserves original amount, currency and rate as data** (dual-tracked data, single debt). The debt lives in the converted currency. | Immutable history never loses information; the expense list can show both. |
| D3 | Rate quote is **payment-currency-first**: "1 CHF = 0.952 EUR" for expenses, "1 EUR = 0.952 CHF" for settlements. Math is `debt = paid × rate` in both. | Matches the existing code (`obligation == amount × rate`); the spec docs are updated to the code, not vice versa. |
| D4 | Balance view: **one entry per person** listing all their non-zero currency balances, plus a per-person estimated total in the **home currency** prefixed `~` when they hold foreign balances. (Revised from per-currency sections per user feedback.) | Per-person numbers are exact and offline-safe; the estimate is honestly labeled. |
| D5 | `~` because the overview uses **only the daily rate**, not historic rates. Offline or fetch failure → per-currency sections only, no total. | The estimate label says exactly what the number is. |
| D6 | **Home currency is an explicit group setting saved in the backend** (synced domain event, editable in group settings). When never set, it is **derived from the first expense's tracking currency** (EUR only when the group has no expenses yet) — revised 2026-12-29 (was: default EUR, never derived; that default broke existing non-EUR groups' balance header). An explicit setting always wins. | Derivation is deterministic across devices (same replayed event log) and keeps existing non-EUR groups on their own currency; the setting stays visible and editable. |
| D7 | **Allowed currency list is hardcoded per software version**: USD, EUR, GBP, CHF, JPY (EUR default). Same list for every picker. Lists only **grow** across versions. | Same as the old app; simple; known tradeoff accepted: older versions can't validate newer currencies in synced events (format_version gating). |
| D8 | Rate provider: **exchangerate-api.com v4** (`https://api.exchangerate-api.com/v4/latest/<BASE>`), the provider the pre-rewrite PoC used — switched to per user decision 2026-12-28 after frankfurter rates never appeared on device. No key, free tier, daily updates, same `date` + `rates` JSON shape as the original frankfurter choice (supersedes the earlier frankfurter.app/.dev decision). | Matches the proven PoC integration; no key management; daily cadence matches the daily cache. |
| D9 | Rate cache: **in memory only**, fetched **lazily** (first time rates are needed in a session), at most once per session per base currency, refetched on next launch. Failed fetches are remembered for the session (no auto-retry) and surfaced in the UI. | Bounds API usage to ~one call per session; single-currency users never trigger a fetch; no persistence to go stale or sync. |
| D10 | Settlement: **two modes** — per-currency plans (existing solver) and **settle-all in one wanted currency** (default: home currency). Settle-all rate comes from the provider or a manually typed rate (manual wins), is confirmed by the user and **frozen exact into the event — no `~`**. Offline settle-all → manual entry only. | The settled rate is the agreed rate, not an estimate; freezing it makes history exact. |
| D11 | **Expenses-view balance header lists one exact line per non-zero currency balance of the viewer** (added 2026-12-29; the v1.0 header showed only the home-currency leg, which produced false "Your balance is settled" messages). Lines use the Balances-tab order (home first, then alphabetical), sentence-form copy ("You are owed 10.00 EUR" / "You owe 500.00 JPY"), each colored by its own direction; the first line is the large primary. At most **two lines show collapsed**; when more currencies exist a **down-arrow expands** the header to all lines and an **up-arrow collapses** back (toggle, state resets on navigation). Zero legs are omitted. Settled states: viewer zero in every currency but group not fully settled → "Your balance is settled"; everyone zero everywhere → "All settled". No `~` estimates in the header (D5 estimates stay in the Balances tab). | The header stays exact and offline-safe; checking every currency (not just home) makes the settled messages truthful; the cap keeps the phone header compact. |

## 2. Domain model changes

Terminology note: the code names the user-facing group `Group` (wire tags
`group.*`, `member.*`); this doc and the spec docs use the code's names.

### Group (code: `core/src/domain.rs` `Group`)

- new field `home_currency`: currency, optional on the wire. When absent, the
  effective home currency is **derived from the first expense's tracking
  currency** (EUR when the group has no expenses yet) — D6 as revised by D11;
  existing groups validate unchanged. Set via a new domain event
  `group.home_currency_set` (`home_currency`), editable in group settings.

### Expense

- new optional fields, all present or all absent together:
  - `exchange_rate`: exact positive rational, **converted currency per unit of
    original currency**, quoted payment-first as "1 CHF = 0.952 EUR"; math:
    `converted_amount = round_half_even(original_amount × rate)` to the converted
    currency's payment unit.
  - `converted_amount`: decimal — the amount the debt is tracked as.
  - `converted_currency`: currency — the currency the debt is tracked in.
- Validation (command path and replay): rate must be positive and reduced;
  original and converted currencies must differ (same-currency "conversion" is
  rejected, mirroring the settlement rule); `converted_amount` must equal
  `round_half_even(amount × rate)` exactly; splits must sum exactly to
  `converted_amount` when rated (fixed splits are then in the converted currency;
  ratio splits are unaffected).
- Unrated expenses are byte-identical to today's shape; old events replay unchanged.

### Settlement

- No schema change. The existing `exchange_rate` field's **documented direction is
  corrected** to match the code: rate is *obligation currency per unit of payment
  currency*, quoted payment-first ("1 EUR = 0.952 CHF"), `obligation = amount × rate`.
- Settle-all across several debt currencies records **one settlement event per
  currency cleared**, each freezing its own rate; the UI presents one action.

### Allowed currencies

- `SUPPORTED_CURRENCIES` widens from `["EUR"]` to
  `["EUR", "USD", "GBP", "CHF", "JPY"]`; validation checks membership (plus the
  existing format check). Hardcoded per software version; only ever grows.

## 3. Rate model and math

All money math stays exact: `BigDecimal` strings, `Ratio<BigInt>`, half-even
rounding applied **once**, whole payment units (0.01).

**Expense conversion (manual rate, frozen at entry):**

| Example | Result |
|---|---|
| CHF 100 at "1 CHF = 0.952 EUR" | tracked as EUR 95.20; original CHF 100 + rate preserved as data |
| CHF 1.50 at "1 CHF = 0.952 EUR" | EUR 1.428 → rounds to EUR 1.43 (half-even, once) |
| CHF 100 at "1 CHF = 1 EUR" (same currency) | rejected |

**Settle-all (provider or manual rate, frozen at recording):**

| Example | Result |
|---|---|
| Owe CHF 100, settle all in EUR at "1 EUR = 20/21 CHF" (≈ 0.9524) | pay EUR 105.00 exactly (100 ÷ 20/21); event stores obligation CHF 100, payment EUR 105.00, rate 20/21 |
| Owe CHF 100 and EUR 50, settle all in EUR | two events: one clearing the CHF obligation at the frozen rate, one same-currency EUR 50 at rate 1 |
| Rates unavailable offline | manual rate entry only; no silent 1:1 (the old app's `unwrap_or(1.0)` bug is impossible) |

**Overview total (daily provider rate, never frozen):** convert each per-currency
payable balance into the home currency at the cached daily rate, sum, prefix `~`.
Never an input to any accounting math.

## 4. User flows

### 4.1 Expense editor — optional manual rate (UI revised 2026-12-28 per user feedback)

- The currency selector is the **teal prefix string inside the amount field**
  (as before the FX work); tapping it opens an **inline dropdown popup**
  listing the 5 allowed currencies (current checked) — not a sheet or screen.
- When the expense currency differs from the group's **home currency**, an optional
  **"Fixed rate to home"** field appears, quoted payment-first
  ("1 CHF = ___ EUR"). There is **no target chooser**: the conversion target is
  always the home currency. Leave empty → unrated expense, exactly like today.
- The editor shows the computed converted amount live ("→ tracked as EUR 95.20").
  Editing a rated expense re-freezes the converted amount through the normal edit flow.
- **Clearing rules**: changing the expense currency clears the rate (pair-specific);
  an acknowledged home-currency change clears any conversion input on an open draft
  for that group (the rate is relative to home). Saved rated expenses keep their
  frozen converted currency as immutable history.
- Expense rows show both: "CHF 100 → EUR 95.20" (original preserved, tracking clear).

### 4.2 Group settings — home currency

- New row in group settings: `Home currency` with the current value and a picker
  (the 5 allowed currencies). Saves via `group.home_currency_set`, acknowledged like
  rename. Groups that never set it show the derived effective currency (D6 revised).

### 4.3 Balance view (revised 2026-12-28 per user feedback: per-person entries)

- Startup lands on the group's **expenses view**: a persisted session screen of
  GroupSettings/GroupNew is reset to the group detail on hydration (`ModelLoaded`),
  so the app never resumes on a transient management screen.
- Balances tab lists **one entry per person**, each listing all of that person's
  non-zero balances, one line per currency (home currency first). Fully settled
  persons keep a single neutral home-currency line.
- When a person holds balances outside the home currency and daily rates are
  cached, their entry gains an **estimated total line** in the home currency,
  prefixed `~` ("~ EUR 66.00") — an estimate, daily rates only. A rate-date
  caption ("Estimated totals use daily rates as of …") shows once above the list.
- Rates load lazily on first need; until loaded (or on failure) only the exact
  lines show. A failed fetch is not auto-retried within the session. While rates
  are in flight a muted caption ("Loading exchange rates…") shows above the list;
  when a fetch failed a warning-colored caption ("Estimated totals unavailable —
  exchange rates could not be loaded.") shows instead — failures are never silent.
- The **expenses-view balance header** (above the tabs) follows D11: one exact
  line per non-zero currency balance of the viewer, in Balances-tab order, at most
  two lines collapsed with a down-arrow/up-arrow toggle for the rest. It never
  shows `~` estimates and never claims "Your balance is settled" while any
  currency balance of the viewer is non-zero.

### 4.4 Settlement — two modes

- **Per-currency plans**: today's solver output, one plan per currency with nonzero
  balances ("split in expense currencies").
- **Settle all in {currency}**: defaults to the home currency, target pickable from
  the 5. The app quotes the provider rate per involved currency (or accepts a typed
  rate, which wins), shows both amounts and the rate together, and on confirm records
  one event per currency cleared, each freezing its rate. No `~` anywhere in this
  flow: the confirmed rate is the agreed rate.
- Offline: settle-all offers manual rate entry only.

## 5. FX provider and cache

- **Provider:** `https://api.exchangerate-api.com/v4/latest/<BASE>` — one call returns
  the full daily table for one base currency (so one call per base, not per pair).
  No API key. This is the provider the pre-rewrite PoC used; switched to it per
  user decision 2026-12-28 (frankfurter.app 301-redirects to frankfurter.dev, and
  its rates never appeared on device). The response carries the same `date` +
  `rates` shape, so the shell parser is provider-agnostic.
- **Cache:** in-memory map in the shell, keyed by base currency, holding the table
  plus fetch date. Session-lifetime only; refetched on next launch. Never written to
  the synced event log or any persisted document.
- **Fetch policy:** lazy — first time a screen needs rates (balance overview total,
  settle-all). Triggered on navigation to the group detail, on group load, and on
  startup hydration — the shell dispatches `LoadHistory` right after constructing
  the core on the loaded model at boot (and after a backend switch), which resets
  transient management screens to the group detail and runs the same lazy-fetch
  render path; `ModelLoaded` (retry-load) does too. At most one fetch per session
  per base currency. A failed fetch is remembered
  for the session (not auto-retried) and surfaced in the balances tab. No background
  fetches.
- **Core/host split:** the core requests rates via a new `fetch_fx_rates` effect
  (already listed in `events.md`); the shell executes the HTTP call and answers with
  an event carrying the table or the error. The core stays side-effect-free.
- **HTTP dependency:** first non-git network call in the app. Must be 100% FOSS and
  F-Droid-reproducible (technology-decisions.md R6); candidate: `ureq` with `rustls`
  (pure Rust). Note the frozen-workspace-lockfile concern in `slint/src/config.rs` —
  adding the dependency may require lockfile surgery.

## 6. Shared copy contract (add to `ui-copy.md`)

| Purpose | Exact copy |
|---|---|
| Home currency setting | `Home currency` · `Rates as of {date}` |
| Expense conversion | `Fixed rate to home (optional): 1 {original} = … {home}` · `→ tracked as {amount} {currency}` · `Currency: {code}` (dropdown button) |
| Per-person estimate | `~ {amount} {home}` (line inside the person's balance entry) · `Estimated totals use daily rates as of {date}` |
| Offline rates | `Loading exchange rates…` (muted, while in flight) · `Estimated totals unavailable — exchange rates could not be loaded.` (warning color, on failure) |
| Settle-all | `Settle all in {currency}` · `Rate: 1 {payment} = {rate} {obligation}` · `Pay {amount} {payment} → clears {amount} {obligation}` |
| Manual rate | `Enter rate manually` · `Rates unavailable offline. Enter the rate you agreed.` |

Sentence case, complete translatable sentences; the host formats interpolations.

## 7. Core and storage changes

1. `Group.home_currency` (optional; absent means derived from the first expense's
   tracking currency, EUR when no expenses — D6 revised by D11) +
   `group.home_currency_set` domain
   event: domain, wire schema, replay, validation, ViewModel, group settings UI.
2. `SUPPORTED_CURRENCIES` → 5 currencies; membership validation on the command path.
3. Expense optional `exchange_rate` / `converted_amount` / `converted_currency`:
   domain, wire schema (all-or-nothing), replay validation (`converted ==
   round_half_even(amount × rate)`, splits sum to converted), `exact_balances`
   contributes the converted amount to the converted currency bucket when rated,
   ViewModel and editor UI.
4. New core effect `fetch_fx_rates` + answering event; shell executor with the FOSS
   HTTP client; in-memory session cache in the shell.
5. Balance ViewModel: per-currency sections + `~` home-currency total (computed in
   core from cached rates passed in, or in the shell — decide at implementation;
   recommendation: core computes, shell supplies rates, so display math stays exact
   and testable).
6. Settle-all: core command that takes target currency + per-currency rates,
   validates, and emits one `settlement.recorded` per currency cleared.
7. Spec doc updates (this change): `domain-model.md`, `accounting.md`,
   `features.md`, `events.md` — rate direction corrected to the code, expense-rate
   model, home currency, settle-all, provider/cache policy.

No changes to the storage adapters: payloads are opaque canonical JSON and unknown
fields are retained byte-exact; new optional fields ride along.

## 8. Acceptance scenarios

- Unrated expense in any of the 5 currencies: behaves exactly like today; balances
  per currency; old history replays unchanged.
- Rated expense CHF 100 at "1 CHF = 0.952 EUR": tracked as EUR 95.20; original data
  preserved; balances show the EUR bucket; replay validates the conversion exactly;
  editing the rate re-freezes; removing the rate returns the expense to CHF tracking
  (via the normal edit flow, history preserving both versions).
- Same-currency rate, mismatched converted amount, unreduced rate, splits not summing
  to the converted amount: all rejected on command and replay.
- Balance view with CHF and EUR balances: two exact sections; `~` total in the home
  currency after rates load; no total offline; retry on next open after a failure.
- Home currency change: acknowledged, synced, total re-targets; groups without the
  setting default to EUR.
- Settle-all EUR with CHF + EUR debts: two events, CHF one frozen at the confirmed
  rate, EUR one at rate 1; balances exact afterwards; replay exact.
- Settle-all offline: manual rate entry offered; no silent 1:1 anywhere.
- API usage: with the app open all day, at most one fetch per base currency per
  session; single-currency groups never fetch.
- Version skew: an older version refuses events using currencies it doesn't know
  (format_version gate), never mis-validates them.

## 9. Out of scope

- Historic rate lookup (the `~` total deliberately uses only the daily rate).
- Persistent/offline rate cache (in-memory only, confirmed).
- Currencies beyond the hardcoded 5 (grow the list in a future version).
- Cross-currency settlement *optimization* (netting CHF against EUR debts); settle-all
  converts, it does not optimize across currencies.
- Payment-time individual conversion quotes (dropped in favor of expense-time rates).
- Automatic rate suggestions inside the expense editor (manual rate only; provider
  rates appear in the overview and settle-all).
