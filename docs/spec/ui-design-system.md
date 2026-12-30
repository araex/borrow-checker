# UI design system

The dark theme uses the receipt-splitting crab on forest green for launcher and window icons. Components
use token names, never raw colors. Cards have a border because card and
background are close in brightness.

## Colors

| Token | Value | Use |
|---|---|---|
| `surface` | `#111511` | background |
| `card` | `#222721` | cards, rows, text fields |
| `sheet` | `#30362F` | bottom sheets |
| `scrim` | black at 60% | behind bottom sheets |
| `ink` | `#F3F4D6` | main text |
| `muted` | `#B4C4B6` | meta text, placeholders |
| `outline` | `#495348` | borders, dividers, split-bar track |
| `positive` | `#A5D87A` | owed to you, lent, successful status |
| `action` | `#F3F4D6` | selections and emphasis |
| `primary` | `#75B54B` | primary buttons and floating add button |
| `on-action` | `#111511` | text on `action` |
| `negative` | `#FFA18D` | you owe, delete |
| `error` / `error-bg` / `error-ink` | `#FF8A80` / `#3A1D1D` / `#FFB4AB` | error banner |
| `warning-bg` / `warning-ink` | `#3A1D1D` / `#FFB4AB` | dispute banner and cards |
| `warning` | `#FFD166` | attention dot for unsynced changes, "Pending" tag |
| `disabled` | `ink` at 38% | disabled controls |
| `focus` | `#DFEED5` | focus ring |

`negative`, `error` and `warning` are different roles even when values match —
don't merge them. Focus (the ring) and selected (filled chip) are different
states.

## Avatars

Palette: `#F2A65A, #6CB4EE, #B48BE0, #7BD88F, #F28B82, #FFD166, #80CBC4,
#F48FB1`. Color = palette[FNV-1a(name) mod 8] over the name's UTF-8 bytes —
same in every frontend. The avatar circle and the person's split-bar segment
use that color. The avatar shows the name's first letter.

## Text

Slint bundles Inter Regular and Bold for controls, body and amounts, and Manrope Bold for display titles and the leading balance.

| Role | Size | Weight |
|---|---|---|
| Amount (editor, balance header) | 30 | 700 |
| Title | 16 | 700 |
| Body | 14 | 400 |
| Caption / meta | 12 | 400 |

On Android, text roles are logical px rather than sp (slint/ui/theme.slint:
Android converts logical px to physical pixels using density/160, so 48px is
48dp); following the system font_scale remains a documented exception.

## Spacing, corners, touch targets

- Spacing on a 4-unit grid. Related items close, groups far apart; more space
  above a heading than below it.
- Corner radius: cards and fields 16, buttons fully rounded.
- Touch targets ≥ 48 dp, at least 8 dp apart.

## Components

AppBar · BalanceHeader · SegmentedControl · ExpenseRow · BalanceRow ·
ActivityRow · Avatar · Fab · TextField · BottomSheet · SplitScreen ·
DisputeBanner · ErrorBanner · EmptyState · PendingDot · PendingChip · ChoiceRow ·
StatusLine · Card · Target · Btn · Icon · LoadingSpinner · InlineNameEditor ·
SettingsMemberRow · EnsureVisible

(All defined in slint/ui/app.slint; `Target` is the touch-target base, `Btn`
the button, `Card` the bordered surface, `EnsureVisible` scrolls a focused
control into view, `InlineNameEditor` the inline rename field, and
`SettingsMemberRow` a member row in group settings.)

Button styles: filled (positive), negative (delete), chip. Chip selected =
filled, unselected = outlined. Review rows use radios. Status line shows ✓ in
`positive` or ✗ in `negative`.

### Text fields

Always show a small label inside the field outline (it turns focus-colored).
Optional leading icon or prefix. One line. Amount fields use the decimal
keyboard. Placeholders are examples, never labels.

### Expense rows (row 05, design A)

Flat rows on the surface background — no card, no border, no icon. A single
1 px `outline` rule separates neighbors (none after the last). Each row is a
`Target` with one complete accessible label. Layout: 48 px date column
(`muted` 12 px), flexible middle (description 15 px medium `ink`, ellipsized;
payer line 12 px `muted`, wraps; optional "Tracked as …" line), and a
content-sized right column (position label 12 px `muted` above the amount
16 px semibold in `positive`/`negative`, or a single muted label for neutral
states). 12 px vertical padding; content can grow the row beyond the 48 dp
minimum.

### Bottom sheets

One sheet at a time. Tap the scrim, press Back, or navigate away to close.
Content scrolls and respects safe areas including the keyboard. Closing
returns focus to the control that opened the sheet. Sheet kinds
(slint/ui/app.slint `BottomSheet`): "Choose payer", "Groups" (the group
chooser, kind `ledger`), member details, "Add member", and "Record payment"
(opened from a Balances-tab transfer row).

### Split screen

Split configuration is a full screen (`SplitScreen` in slint/ui/app.slint),
not a sheet: its own top bar (Back, "Split", Done), the description left and
formatted total right, a two-tab Equally/Custom selector, and — only on
Custom — the labeled "Split leftover equally" switch (accessible role
`switch`). Rows carry a checkable person target (accessible role `checkbox`),
avatar, name, computed share, and a right-aligned field when applicable; the
two-line result stays pinned in a Card outside the scrolling Flickable,
above the keyboard and safe area, with `accessible-live-region: polite`.
Opened from the expense form's split chip or its advanced-choice summary
card; closing returns focus to the opener. Edits apply to the draft live:
Done keeps them, Back restores the core-side snapshot taken when the screen
opened (`Event::SnapshotSplitDraft` / `Event::CloseSplitScreen`), and the
shell forces a full raw refresh on Back so restored text repaints even when
mode and row IDs stayed unchanged.
