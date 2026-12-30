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

The shipped Slint UI has no bottom nav. Its pages (`page_for_screen` in
slint/src/lib.rs) are: onboarding, backend-setup, home (group detail),
group-new, group-settings, editor, and review (conflict review). The core
states Groups/Me/Friends/Activity remain headless — they have no
product UI. Recording a payment is implemented as a sheet on home, not a
page.

```mermaid
flowchart LR
    Onboard["Onboarding"] --> Setup["Backend setup"]
    Setup --> Home["Home — group detail"]
    Home --> GroupNew["New group"]
    Home --> GroupSettings["Group settings"]
    Home --> Editor["Add / edit expense"]
    Home --> Review["Conflict review"]
```

The home header picks the group (user-flows Flow 5): a "Choose group" button
opens the Groups sheet. Bottom sheets (slint/ui/app.slint `BottomSheet`
kinds): payer, mode, ledger (the group chooser, titled "Groups"), member,
add-member, and record-payment ("Record payment", opened from a transfer row
in the Balances tab). The
editor has no currency or time inputs (Flow 4): the core has
`SetDraftCurrency`/`SetDraftDatetime` events without UI, and EUR is the only
supported currency (core/src/validation.rs `SUPPORTED_CURRENCIES`).

## Screens

### Group detail

App bar: group chooser ("Choose group"), title, sync button with a pending
dot (the exact count lives in the dot's accessibility label). Then participant
avatars, the balance for this group (colored by
sign), and tabs Expenses / Balances / Activity.

| Situation | What shows |
|---|---|
| Loading | Spinner. On failure: keep the last good view and show Retry. Empty is not the same as failed. |
| Unsynced changes | Attention dot on the sync button (count in its accessibility label); "Pending" tag on history rows |
| Sync in progress | The sync button's arrow spins while the sync is computing |
| Error | Banner with the message; dismissible; screen still works |
| Dispute open | Header shows "balances hidden" note instead of the amount; banner above the list; Balances tab shows a warning card with Review conflict. Other groups still work; recording payments is blocked for this group |
| All settled | "All settled" |

- **Expenses:** flat rows separated by a single 1 px rule (no cards, no
  icons). Each row shows a 48 px date column ("Dec 29"), the description,
  the payer line ("Ana paid 18.00 EUR"), and — on the right — the viewer's
  personal result: "You lent" / "You owe" above the amount in mint / coral,
  or a single muted label ("Not involved", "No net change"). A saved
  conversion adds "Tracked as 95.20 EUR" below the payer line. Tap a row to
  edit it. Empty: "No expenses yet. Tap + to add one." (or just
  "No expenses yet." when the group has no participants yet).
- **Balances:** three sections in one scrolling tab (the tabs are the only
  view switchers). "Member balances": one flat row per person (avatar, name,
  signed per-currency amounts — side by side where they fit, stacked on
  narrow windows — and the estimated home-currency total when daily rates
  are cached). "Who owes whom": the proposed open transfers, one tappable
  row each (avatar, direction copy such as "Bo owes you", amount with its
  currency code, chevron); tapping a row opens the record-payment sheet for
  that obligation. Per-currency plan errors render under the section and
  never hide valid rows; when a proposal ran and found nothing, an
  "All settled" empty state shows "Nobody in {group} owes anything."
  "Recorded": the group's recorded payments, newest first, hidden entirely
  when empty. Selecting the tab proposes the plan (`ProposeSettlementPlan`);
  the shell re-proposes after events that clear it while the tab is active.
- **Activity:** "Ana added Lunch, 12.00 EUR", newest first (recorded
  payments remain here too).
- One + button bottom-right opens the editor.

### Add / edit expense

App bar: back, title (Add/Edit expense), Save, and Delete expense in edit
mode only. Fields: amount first — big, focused, labeled "Amount in EUR" with
the currency prefix — then Description. Then the split sentence on one line
when it fits, in two phrases that wrap between phrases, never inside one:
"Paid by [Ana ▾]" and "and split [equally ▾]". The payer phrase shows "You"
when the payer is the selected identity of the group, the member's name
otherwise. Each phrase keeps its own tap target: the payer phrase opens a
bottom sheet, the split phrase opens the split screen.
There are no currency or time inputs in the shipped editor.

- Splits: Equal mode keeps the member pills on the form — pills toggle
  membership inline, with one per-person preview such as "6.00 EUR each",
  shown once a positive amount and at least one picked participant produce a
  preview; the empty-selection warning stays. Both advanced choices read
  "custom" on the form and render one tappable summary card instead of pills:
  "3 people · Fully assigned" with up to three "Name amount" parts (plus
  "· +N more"), or the actual problem with repair guidance on error. The chip
  and the summary card open the same split screen.
- The "and split [equally ›]" chip and the summary card open the split
  screen: a full screen with its own top bar (Back, "Split", Done), the
  description left and formatted total right, a two-tab Equally/Custom
  selector, and — only on Custom — the labeled "Split leftover equally"
  switch. The Custom tab opens the last advanced choice (default: switch on).
  Each row has a checkable person target, avatar, name, computed share, and a
  separate right-aligned field when applicable (Amount with an Auto
  placeholder when the switch is on; Share accepting fractions like 1/2 when
  off). Unchecked rows say "Excluded" with no active input; unchecking
  suspends the raw text and rechecking restores it. A two-line result stays
  pinned outside the scrolling rows, above the keyboard and safe area.
  Edits apply to the draft live; Done returns keeping them (even when
  incomplete), Back returns discarding that visit's changes (core restores
  the snapshot taken when the screen opened). Each choice keeps its own
  memory across switches (core `SplitChoicesDraft`); a restore that changes
  the selection shows "Restored your earlier selection for this split."
  Removed members keep their name and previous share visible with an explicit
  Remove action in every choice until repaired.
- Save is disabled when the active allocation is invalid, no participant is
  picked, the amount is missing, or a member in any visited choice is no
  longer in the group (core/src/view.rs `can_save`). Invalid input shows an
  inline error and the form stays open (Flow 4).

### Conflict review

One card per disputed expense; one row per version: radio, avatar,
"Ana, Dec 25 12:53", summary, amount (or "Deleted"). Buttons: **Keep this
version** and **Revise instead** (both enabled only once you pick a version,
and disabled when the pick is a deletion) and **Delete expense** (always
enabled). Closing without confirming
leaves the dispute open. If the versions changed meanwhile, show the new ones
and clear the old pick. Balances come back when the last dispute closes.

## Rules that apply everywhere

- The amount field always has a visible label and gets focus first.
- While a group is disputed, the header stays in place and shows the
  hidden-balances note — no layout jump.
- Back discards the expense draft or edit. Saving returns to the group at
  the same scroll spot. Long names cut off in rows; the full text is in the
  accessibility name.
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
  works, touch targets ≥ 48 dp with ≥ 8 dp gaps, text in logical px (following
  the system font size is a documented exception — see
  [design system](ui-design-system.md)). These are
  acceptance criteria for each frontend.
- Linux follows GNOME HIG and macOS the Apple HIG where they conflict with
  this spec.
- Slint on Android has no screen-reader tree (upstream gap). The shipping
  frontend must pass an assistive-technology check, not just have accessible
  names.
