# UI

What the app looks like and how it feels to use. Taken from the PoC on branch
`poc/ui-spec-v2` (commit `11bab81`), where Slint, Compose and iced built the
same design. The [behavior spec](index.md) says what happens; this says what
the user sees.

- [Design system](ui-design-system.md) — colors, text, spacing, components
- [Copy](ui-copy.md) — exact labels and messages
- [Screen data](ui-screen-data.md) — the data each screen renders
- [PoC evidence and caveats](working/poc-ui-evidence.md)

## Platforms

Android 13+ is the main target. Linux and macOS desktop are both built. One
design for all three; each frontend uses its platform's usual controls.
Dark theme only in v1.

## Navigation

Only the three screens marked ✓ were built and tested in the PoC:

```mermaid
flowchart LR
    Nav["Bottom nav: Groups · Friends · Activity · Me"] --> Group["Group detail ✓"]
    Nav --> Onboard["Onboarding / QR join — user-flows Flow 1"]
    Group --> Editor["Add / edit expense ✓"]
    Group --> Dispute["Conflict review ✓"]
    Group --> Settle["Settle up — features"]
```

Group detail is the PoC "trip home". The header picks the ledger
(user-flows Flow 5) — the PoC had just one. The editor also takes currency
and time (Flow 4) — the PoC pinned one currency.

## Screens

### Group detail ✓

App bar: ledger selector, title, sync button with pending count. Then
participant avatars, the balance for this ledger (colored by sign), and tabs
Expenses / Balances / Activity.

| Situation | What shows |
|---|---|
| Loading | Spinner. On failure: keep the last good view and show Retry. Empty is not the same as failed. |
| Unsynced changes | Count badge on sync; "Pending" on history rows |
| Error | Banner with the message; dismissible; screen still works |
| Dispute open | Header shows "balances hidden" note instead of the amount; banner above the list; Balances tab shows a warning card with Review conflict. Other ledgers still work; settle-up is blocked for this ledger |
| All settled | "All settled" |

- **Expenses:** rows with date, icon, description, "Ana paid · split equally",
  total, and your share ("you lent 6.00 CHF" / "you owe 6.00 CHF"). Tap a row
  to edit it. Empty: "No expenses yet — tap + to add one".
- **Balances:** one row per person, signed amount.
- **Activity:** "Ana · added · Lunch · CHF 12 · …", newest first.
- One + button bottom-right opens the editor.

### Add / edit expense ✓

App bar: back, title (Add/Edit expense), Save, and Delete expense in edit
mode only. Fields: amount first — big, focused, labeled "Amount in CHF" with
the currency prefix — then description, currency, time. Then the split
sentence in two phrases that wrap between phrases, never inside one:
"Paid by [Ana ▾]" and "and split [equally ▾]". Each opens a bottom sheet.

- Equal split: participant chips, split bar, "6.00 CHF each", and
  "12.00 CHF of 12.00 CHF ✓".
- Custom split: one share field per person, the helper line, and the live
  remainder.
- Save is disabled only when no participant is picked. Invalid input shows an
  inline error and the form stays open (Flow 4).

### Conflict review ✓

One card per disputed expense; one row per version: radio, avatar,
"Ana · Dec 25 12:53", summary, amount (or "Deleted"). Buttons: **Keep this
version** (enabled once you pick) and **Delete expense**. You can also revise
the expense instead of picking a version (Flow 11). Closing without confirming
leaves the dispute open. If the versions changed meanwhile, show the new ones
and clear the old pick. Balances come back when the last dispute closes.

## Rules that apply everywhere

- The amount field always has a visible label and gets focus first.
- While a ledger is disputed, the header stays in place and shows the
  hidden-balances note — no layout jump.
- Back keeps your draft. Saving returns to the ledger at the same scroll
  spot. Long names cut off in rows; the full text is in the accessibility
  name.
- Split-bar and total previews are draft-only estimates. Never copy formatted
  host text back into an input.
- Icons are vector drawings in one style. Icon-only buttons have text names
  for screen readers.
- Keyboard focus follows reading order. A closed sheet returns focus to the
  button that opened it. Animations stay off when the system asks for reduced
  motion.
- Delete asks no confirmation: the expense stays in [history](history.md) and
  a dispute can restore a version. The button still says "Delete expense".

## Checking parity and platform fit

- Render the same screen data in every frontend and compare screenshots per
  device class. Fixture-based render tests are the rule; dated screenshots are
  evidence (see [working notes](working/poc-ui-evidence.md)).
- Android: Material 3, edge-to-edge including the keyboard, system Back
  works, touch targets ≥ 48 dp with ≥ 8 dp gaps, text in sp. These are
  acceptance criteria for each frontend.
- Linux follows GNOME HIG and macOS the Apple HIG where they conflict with
  this spec.
- Slint on Android has no screen-reader tree (upstream gap). The shipping
  frontend must pass an assistive-technology check, not just have accessible
  names.
