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
states Groups/Me/Settle/Friends/Activity remain headless — they have no
product UI. Settle-up is implemented as a sheet on home, not a page.

```mermaid
flowchart LR
    Onboard["Onboarding"] --> Setup["Backend setup"]
    Setup --> Home["Home — group detail"]
    Home --> GroupNew["New group"]
    Home --> GroupSettings["Group settings"]
    Home --> Editor["Add / edit expense"]
    Home --> Review["Conflict review"]
    Home --> Settle["Settle up (sheet)"]
```

The home header picks the group (user-flows Flow 5): a "Choose group" button
opens the Groups sheet. Bottom sheets (slint/ui/app.slint `BottomSheet`
kinds): payer, mode, ledger (the group chooser, titled "Groups"), member,
add-member, and settle ("Settle up", with a "Record payments" button). The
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
| Dispute open | Header shows "balances hidden" note instead of the amount; banner above the list; Balances tab shows a warning card with Review conflict. Other groups still work; settle-up is blocked for this group |
| All settled | "All settled" |

- **Expenses:** rows with date, icon, description, "Ana paid, split equally",
  total, and your share ("you lent 6.00 EUR" / "you owe 6.00 EUR"). Tap a row
  to edit it. Empty: "No expenses yet. Tap + to add one." (or just
  "No expenses yet." when the group has no participants yet).
- **Balances:** one row per person, signed amount.
- **Activity:** "Ana added Lunch, 12.00 EUR", newest first.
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

- Splits: the member pills stay on the form in every mode. Equal mode: pills
  toggle membership inline, with one per-person preview such as
  "6.00 EUR each", shown once a positive amount and at least one picked
  participant produce a preview; the empty-selection warning stays. Custom
  and Remainder: pills show who participates (checked) and open the split
  screen, with a live status line such as "0.00 EUR remaining" below them.
- The "and split [equally ▾]" chip and the Custom/Remainder pills open the
  split screen: a full screen with its own top bar (Back, "Split", Done),
  the Equally/Custom/Remainder selector, and per-mode editors — the member
  checklist for Equal, per-person share fields with the live remaining
  amount for Custom and Remainder. Edits apply to the draft live; Done
  returns keeping them, Back returns discarding that visit's changes (core
  restores the snapshot taken when the screen opened). Invalid members keep
  their impact note on the form pills and in the screen list.
- Custom split: one share field per person, the helper line, and the live
  remainder.
- Save is disabled when no participant is picked or a picked member is no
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
