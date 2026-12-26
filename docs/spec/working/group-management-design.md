# BorrowChecker — Group management UI/UX

**Design proposal · Android-first · Slint · Local-only MVP**

> Status: DRAFT v3 — final candidate (2026-12-26). Incorporates Sol#high + Astra#high reviews of v2.
> v1/v2 superseded; see git history.

**Recommendation:** Home-first navigation, contextual member creation, and membership changes that preserve financial history. A first-time user should be able to enter their name → create a group → add friends by name → start recording expenses. No directory visit, invitation flow or configuration wizard.

## 1. Design goals and changes from v1

- **Start quickly.** A group needs a name and at least one member. A one-person group is valid.
- **Manage people in context.** Offer existing people before creating new identities.
- **Protect history.** Never rewrite expenses, settlements or balances to accommodate a membership change.
- **Make saving trustworthy.** Show committed changes only after storage acknowledges them. Preserve inputs on failure.
- **Keep Home focused.** Expenses and balances remain the everyday actions.

### Changes from v1

| Change | Why |
|---|---|
| Group replaces Trip; People replaces the group-wide directory concept. | Matches the requested Splitwise-style vocabulary and works for households as well as travel. |
| Remove the standalone directory and global person removal. | Reduces navigation; tombstoning can strand debts and prevent settlement or conflict resolution. |
| Stage new people inside the creation draft. | Abandoning a group should not leave unintended people behind. |
| Require acknowledgment-gated management saves and explicit retry states. | Prevents false success, lost drafts and duplicate creations. |
| Move removal safety into one core predicate. | The existing command misses payer-only references and other unsafe cases. |
| Remove amounts from settings and member sheets. | Home already owns balances; settings should explain membership and eligibility. |
| Add explicit Crux management screens. | Keeps navigation and Back behavior consistent with the existing architecture. |

## 2. Information architecture

### Terminology

| User-facing term | Domain concept | Meaning |
|---|---|---|
| **Group** | Ledger | A named collection of members, expenses, settlements and balances. |
| **People** | Entity directory | People known to this local installation, reusable across groups. |
| **Member** | Ledger participant | A person included in a particular group. |

**Recommend Group rather than Trip**, subject to user approval. The underlying group container is not a separately creatable product concept in this milestone. Never expose "ledger", "entity" or "trip" in product copy, including accessibility labels and errors.

### Navigation

```text
Onboarding — pick or create your identity
  └─ Home
       ├─ Empty Home → New group
       ├─ Title ▾ → Groups sheet
       │    ├─ Choose group → Home
       │    ├─ New group → New group screen
       │    └─ Group settings → Group settings screen
       ├─ Participant row → Group settings screen
       │    ├─ Rename → inline editor
       │    ├─ Add member → picker / inline new member
       │    └─ Member row → member sheet
       ├─ + → existing expense editor
       └─ Review conflict → existing review screen
```

Use one reusable management layout with creation and settings modes, exposed through `Screen::GroupNew` and `Screen::GroupSettings`. Both belong to the existing Groups navigation area. No new bottom navigation, general settings hub or standalone People screen.

## 3. Shared visual language

Reuse the existing Slint components and `theme.slint` tokens.

- `surface` background, `card` rows and fields, `outline` borders, `sheet` over `scrim`.
- Existing centered content column, 16-unit horizontal margins, maximum width 600 logical units.
- Spacing: 8 between controls, 12 within rows, 16 within cards, 24 before sections.
- `Title` for headings, `Body` for names and actions, `Caption` for hints and status. Reserve `Amount` for the Home balance and expense editor.
- Existing `Avatar` treatment and stable name-based color hashing; never assign colors by list position.
- Filled `Btn` for primary actions, outlined for secondary, negative for destructive, chips for selection.
- Reserve `Amount` and signed balance colors for financial surfaces. Use `error` and `warning` for their respective states.

Wireframe symbols represent existing icons and component states, not literal emoji or additional artwork.

## 4. Home and group switcher

### 4.1 Home integration

```text
  Lisbon ▾

  (A) (B) (C)   Ana · Bo · Cy        ›

  [existing BalanceHeader]
  [ Expenses | Balances | Activity ]
  [existing rows]
                                  (+)
```

- Keep the existing `AppBar` title selector. Its accessible name is `Choose group: {group}`.
- Make the entire participant row one `Target` with a trailing chevron. Open Group settings.
- Show up to three avatars, active members' names and overflow as space permits. Expose the full member list to accessibility.
- Preserve the balance header, tabs, dispute banner, expense draft resumption and expense FAB.
- No competing management FAB or remote-sync controls.

### 4.2 Groups sheet

Extend the existing selector `BottomSheet`.

```text
  Groups

  Lisbon                              ✓
  Apartment
  Ski weekend

  ─────────────────────────────────────
  [ + New group                      ]
  [ Group settings                   ]
```

- Whole-row targets, stable group order, explicit current-group check. Keep actions reachable while the list scrolls.
- `New group` is filled; `Group settings` is outlined and omitted without a current group.
- Selecting the current group closes the sheet. Selecting another closes it and starts a generation-checked read.
- Keep the old title and content together until that read succeeds. Never show the destination title above the previous group's expenses.
- On successful read, display the destination together with its records, open Expenses at the top and save the session selection. Distinguish read failure from session-save failure (§9).
- Returning from settings restores the previous Home tab and scroll position.

## 5. New group

A full screen for naming, multiple selections and keyboard space.

```text
  ‹  New group                       [Create group]

  ┌ Group name ──────────────────────────────────┐
  │ Lisbon                                       │
  └──────────────────────────────────────────────┘

  Members
  Choose who shares expenses in this group.

  [✓ Ana (you)]  [✓ Bo]  [ Cy ]  [ Jo ]

  [ + New member ]

  ┌ Name ────────────────────────────────────────┐
  │                                              │
  └──────────────────────────────────────────────┘
  [Cancel]                         [Add member]
```

- Focus `Group name` initially. On narrow layouts move the primary action below the form if necessary.
- Preselect and lock the current identity. Other active people start unselected. Chips wrap and expose selection independently of color.
- `New member` expands an inline editor and focuses `Name`. `Add member` validates the name and creates a selected **draft chip**, not a persisted person.
- Supporting copy: `New people are saved when you create the group.`
- Distinguish staged people in the draft VM by temporary IDs. Deselecting a staged chip excludes that person from creation; reselecting restores it.
- Do not silently drop a partially entered name. Require `Add member` or `Cancel` before submitting the enclosing form.

### Creation semantics

**Recommend a single persisted change for the group and its selected new people.** This makes Cancel and Discard predictable, avoids orphaned identities and gives Retry one unambiguous operation.

1. Validate the trimmed group name, selected existing people, locked self-membership and all selected staged names.
2. Allocate permanent IDs once. Build the candidate snapshot and existing `EntityAdded` events followed by `LedgerCreated`, with final participant IDs.
3. Persist the snapshot and event batch together under one change ID and expected version. Do not issue independent person saves from the draft.
4. Only on matching acknowledgment, publish the new people and group, select it, clear its draft and open Home on Expenses. Do not issue another switch.
5. On failure retain the complete draft and previous committed state; `RetrySave` resubmits the identical operation, including IDs and events.

This requires extending the core creation path beyond its current single-event helper, not adding persisted domain event types. Verify batch persistence and replay with the storage adapter before shipping.

Back preserves meaningful creation drafts for the session. Replace `New group` with `Resume new group` while one exists. Provide `Discard draft` on the resumed form; it discards staged people too.

Duplicate group names are a nonblocking advisory on creation and rename. When exactly one existing group matches, offer `Open existing group` without losing the draft.

## 6. Group settings

Use the shared management layout in settings mode. Each action saves independently; there is no screen-wide Save.

```text
  ‹  Group settings

  ┌────────────────────────────────────┐
  │ Group name                         │
  │ Lisbon                    [Rename] │
  └────────────────────────────────────┘

  Members (3)             [+ Add member]

  (A) Ana (you)                        ›
  (B) Bo                               ›
  (C) Cy                               ›
```

- `Rename` replaces the name with a focused, prefilled `Group name` field and `Cancel` / `Save`. Disable Save for an unchanged trimmed value.
- Collapse the editor and refresh Home and the switcher only after acknowledgment.
- Show active members, self first, then stable participant order. Show `Past members` with read-only `Removed` status only when legacy data contains removed identities in the group.
- No balances here or in member sheets. Preserve historical names and amounts on the existing financial surfaces.
- During a dispute retain the existing `DisputeBanner` and `Review conflict` action. Never reveal hidden balances through management.

### 6.1 Member sheet and removal

```text
  (B) Bo
  Lisbon

  This removes Bo from Lisbon only.

  [ Remove from group                 ]
  [ Close                             ]
```

For an eligible member, the consequence text and explicit negative action are the confirmation. No second modal. The person remains available in People and other groups.

For self, omit the destructive action. For other blocked members, disable it and show the core-provided reason in the sheet. Never suggest settling a balance as a way to bypass a historical reference.

On acknowledgment close the sheet, refresh the list and announce `{name} was removed from {group}.` On failure keep the sheet and last saved membership.

**Confirmation asymmetry:** preserve existing no-confirm expense deletion. Membership removal explains its scope before the explicit destructive action.

### 6.2 Required core removal rule

Implement one core `remove_block_reason(ledger_id, entity_id)` predicate before exposing removal. Both the VM and `RemoveLedgerParticipant` must call it; re-evaluate at command time.

| Typed reason | Block when |
|---|---|
| `GroupNotLoaded` | Target is not the currently loaded group, or its records are unavailable. |
| `NotActiveMember` | Target is missing, removed or not a participant of that group. |
| `SelfMember` | Target is the selected identity. |
| `LastActiveMember` | Removal would leave no active member. Count active identities, not raw participant IDs. |
| `OpenDispute` | The group has any unresolved conflict. Conservatively protect all candidate versions, including references absent from the current expense. |
| `ExpenseReference` | An expense in the group names the target in a split **or as payer**, even without a split. |
| `SettlementReference` | A settlement in the group names the target as either endpoint. |

Evaluate in the order above for deterministic explanations. `None` means eligible. A zero balance is not evidence that removal is safe. Do not infer eligibility in Slint or inspect unloaded groups.

## 7. Add member

```text
  Add member
  Add someone to Lisbon.

  ┌ Search people ─────────────────────┐
  │                                    │
  └────────────────────────────────────┘

  (D) Dee                              +
  (J) Jo                               +

  [ + New member                      ]
```

- Open from Group settings. List active people not already included, using stable IDs and whole-row targets.
- Tap an existing person once to add them. Close the sheet and focus the added row only after acknowledgment.
- `New member` expands the same inline `Name` editor as creation, inside the existing sheet. Never stack sheets.
- In settings, supporting copy is `This saves {name} to People and adds them to {group}.` Use `This saves a new person to People and adds them to {group}.` before a name is entered.
- Existing-group creation is an acknowledged two-step chain: `AddEntity` → receive created ID → `AddLedgerParticipant` using that ID and the original group ID.
- If the first save fails, retry it unchanged. If the second fails, the person already exists: retry only that membership operation. Do not match by name, assume list order or create the person again.
- Announce `{name} was added to {group}.` only after membership acknowledgment. Never change the current identity.

### Search and name validation

- Show `Search people` above eight available choices. Search locally and case-insensitively; preserve selected creation chips while filtering.
- No match offers `New member` with the query prefilled, never automatically submitted.
- Person names are trimmed and unique by exact, case-sensitive comparison against active people, tombstones and other staged names. Search matching is not the uniqueness rule.
- Offer an existing eligible person instead of recreating them. Already-included and removed names have distinct explanations.
- Use labeled single-line name fields; disable autocorrection where supported.

## 8. Shared copy contract

Add these strings and the state strings in §9 to `ui-copy.md`. Use sentence case, complete translatable sentences and real plural forms. The host formats all interpolated strings, lists, counts, dates and amounts; Slint displays them without concatenating or parsing.

| Purpose | Exact copy |
|---|---|
| Navigation | `Groups` · `Choose group` · `New group` · `Resume new group` · `Group settings` |
| Group form | `Group name` · `Create group` · `Rename` · `Save` · `Discard draft` |
| Membership | `Members` · `Past members` · `Add member` · `New member` · `Search people` · `Name` · `Remove from group` |
| Common actions | `Back` · `Cancel` · `Close` · `Retry` · `Dismiss error` |
| Member count | `1 member` / `{n} members` |
| Group name required | `Enter a group name.` |
| Duplicate group advisory | `A group named {name} already exists.` + `Open existing group` |
| Missing selection | `Select at least one member.` |
| Person name required | `Enter a name.` |
| Existing person | `{name} is already in People.` |
| Already selected | `{name} is already in this group.` |
| Duplicate draft name | `{name} is already selected.` |
| Reserved name | `{name} belonged to a removed person. Choose another name.` |
| Self / last member | `You can't remove yourself from this group.` / `A group needs at least one active member.` |
| Expense / settlement reference | `{name} is included in an expense in this group.` / `{name} is included in a settlement in this group.` |
| Open dispute | `Resolve the open conflict before removing members.` |
| Membership changed | `{name} is no longer an active member of this group.` |

Use field-level `error` text for validation, `warning` for advisory duplicates, `ErrorBanner` for operational failures and the existing `StatusLine` for acknowledged announcements. No success dialogs or raw core errors.

## 9. Empty, loading and error states

| Situation | Component and exact copy |
|---|---|
| Identity selected; no groups | `EmptyState`: `No groups yet.` Body: `Create a group to start sharing expenses.` Filled `New group`. No balance, tabs or expense FAB. |
| Groups exist; none selected | `Choose a group to see its expenses.` + `Choose group`. |
| New group; only yourself available | Selected self chip. `Add someone now or later.` + `New member`. |
| Only yourself in the group | `You're the only member in this group.` + `Add member`. Keep normal expense action. |
| Legacy group without active members | `This group has no active members.` + `Add member`. Hide expense FAB until eligible. |
| Everyone included | `Everyone in People is already in this group.` + `New member`. |
| No search match | `No people match "{query}".` + `New member`. |
| No expenses / activity | Preserve `No expenses yet — tap + to add one` / `No activity yet.`. |
| Initial load | `Loading…` Never flash empty Home before the result. |
| Initial load failure | `Something went wrong. Try again.` + `Retry` → `RetryLoad`. Preserve existing corruption/version-specific messages. |
| Switching groups | `Loading group…` Keep old content; disable conflicting writes. |
| Destination read failed | `Couldn't open {group}. Try again.` + `Retry` → `RetryLedgerLoad`. Keep old group. |
| Destination read succeeded; session save failed | `Opened {group}, but couldn't save your selection. Try again.` + `Retry` → `RetrySave`. Keep the loaded destination; do not reread it. |
| Management save pending | `Saving…` Disable submission, conflicting writes and duplicate retries. |
| Management save failed | `Couldn't save locally — the change wasn't saved. Try again.` + `Retry` → `RetrySave`. Preserve form and last saved state. |
| Person saved; membership save failed | `{name} was saved to People but couldn't be added to {group}. Try again.` + `Retry` → `RetrySave` for membership only. |
| Person no longer eligible | `{name} is no longer available. Choose another person.` Refresh choices; preserve valid selections. |
| Missing or unloaded group | `This group is no longer available. Choose another group.` + `Choose group`. |
| Disputed group | `Balances are hidden while a conflict is open` + `Review conflict`. |

## 10. Interaction, accessibility and platform behavior

- **Sheets:** one at a time. Scroll independently and respect system bars and keyboard insets. Scrim, Back and Escape dismiss without submitting.
- **Back priority:** dismiss IME → dismiss sheet → close inline editor → previous screen → platform Home behavior.
- **Draft retention:** preserve unfinished inputs for the session, keyed by operation and target. Explicit `Cancel` discards only the relevant editor. `Discard draft` clears the creation draft.
- **Pending operations:** do not let dismissal cancel, duplicate or replace an unresolved save. Retain its recovery context and make Retry reachable. Lock submitted inputs until acknowledgment or retry resolution.
- **Focus:** focus the first creation/rename field or newly expanded name field. Do not autofocus optional search. Restore focus to the opener on dismissal, the added member on success or the next available row after removal.
- **Keyboard:** Tab follows visual order; Space/Enter activate buttons and chips. IME Done submits only the focused inline editor, never its parent form.
- **Layout:** scroll focused fields and errors above the IME. Wrap chips without horizontal scrolling. Every target is at least 48 dp with 8 dp gaps.
- **Accessibility:** expose selected, disabled, current and self states independently of color. Use `Group settings for {group}. {memberList}.`, `Current group: {group}`, `Manage {name}`, `Add {name} to {group}` and `Remove {name} from {group}`.
- **Long names:** allow compact-row ellipsis; expose full names in sheets and accessibility labels. Respect reduced motion.
- **Android limitations:** retain semantic labels and focus behavior, but do not claim TalkBack or system font-scale compliance while the Slint backend lacks the required accessibility tree and scalable text support. Track both as shipping gaps.

## 11. Crux event and view-model mapping

### Required core changes

1. **Acknowledgment-gated mutations.** Extend the deferred-save pattern used by `SubmitExpense` to `CreateLedger`, `AddEntity`, `RenameLedger`, `AddLedgerParticipant` and `RemoveLedgerParticipant`. Stage candidate state separately from the last acknowledged management projection. Reuse `pending_nav`, `pending_retry`, active change IDs and revision guards.
2. **Shared removal predicate.** Implement §6.2 once in core. Expose the typed result per member and reject unsafe commands even if invoked outside the UI.
3. **Acknowledged outcomes.** Expose `save_state` (`idle`, `saving`, `retry_required`) and a correlated success outcome containing change ID, operation kind, target ID and created IDs where applicable. Consume each chained continuation exactly once.
4. **Structured validation.** Expose typed management field errors with field, reason and relevant IDs/arguments. Do not rely solely on `Effect::Notify`.
5. **Creation draft extension.** Support staged people, selection and discard, and batch existing creation events into one persisted change. Keep unsaved management state distinct from committed membership.

No new persisted `DomainEvent` types. New UI events, screen variants, draft fields and VM projections are appropriate.

| UI action | Core event / VM contract |
|---|---|
| Pick identity | Existing `SelectEntity(id)`; preserve onboarding behavior. |
| Open management | `Navigate(Screen::GroupNew)` / `Navigate(Screen::GroupSettings)`; Back returns to `Screen::GroupDetail`. |
| Edit group draft | `SetNewLedgerName` / `ToggleNewLedgerParticipant`; enforce locked self-membership in core. |
| Stage or discard draft people | New non-domain draft events; extend `NewLedgerDraft` / `NewLedgerVm`. |
| Create group | Extended `CreateLedger`; publish selected group and clear draft on acknowledgment only. |
| Rename group | `RenameLedger { ledger_id, new_display_name }`. |
| Create person in settings | `AddEntity { display_name }`; acknowledged ID drives the membership continuation. |
| Add existing person | `AddLedgerParticipant { ledger_id, entity_id }`. |
| Remove member | `RemoveLedgerParticipant { ledger_id, entity_id }`; shared `remove_block_reason`. |
| Switch group | `SwitchLedger(id)`; existing `loading_ledger`, typed `ledger_load_error` and `RetryLedgerLoad`. |
| Retry failed write | `RetrySave`; identical change ID, expected version, snapshot and events. |
| Dismiss error | `DismissError` where appropriate; never discard an unresolved save or its retry operation. |

Reuse `entities`, `selected_entity`, `ledgers`, `new_ledger`, `group.participants` and `group.disputed`. Exclude tombstones from active choices, not historical financial records. Keep sheet kind, filter text, focus and scroll offsets local to Slint. Crux owns full-screen navigation, draft selections, operation state and committed membership.

Ignore stale acknowledgments and duplicate submissions. A retry in flight is single-flight. Never rebuild a failed operation from current form values or infer success from a list changing.

## 12. Acceptance scenarios

### Creation and navigation

- First launch → identity → empty Home → New group. Create a group with yourself and two new people without visiting a directory.
- Back and resume recover the name, staged people and selected chips. Discard leaves no new people behind.
- A one-person group succeeds. Self cannot be deselected, including through direct draft events.
- Existing people can join another group without duplicate identities. Exact trimmed duplicate person names, including tombstones, are rejected; case-distinct names remain valid.
- A duplicate group name warns but does not block creation or rename.
- Rename updates Home and the switcher after acknowledgment without disturbing the current tab, scroll position or expense drafts.

### Persistence and recovery

- Delayed or failed creation preserves the complete draft and previous committed group. No early navigation, new directory entries or success announcements.
- Retrying creation commits exactly one group and one copy of each selected new person, using the original operation and IDs. Restart after success restores the created group without resurrecting its draft.
- Failed rename, add and removal retain the last saved membership and relevant input. Repeated taps and stale acknowledgments do not duplicate or clear changes.
- Failure after person creation retries membership only. The selected identity never changes.
- Failed group read preserves the previous title and records; Retry performs a fresh read. Failed session save after a successful read keeps the destination; Retry performs only the original save.

### Membership safety

- An unused member can be removed from one group and remains available elsewhere.
- Split-only, payer-only and either settlement endpoint block removal, including at zero balance.
- Self, last active member, nonmember, removed identity and unloaded-group targets are rejected by core as well as the UI.
- An unresolved conflict blocks removal, including when a reference exists only in an alternative version. Re-evaluate after resolution.
- No management surface exposes disputed balances. No global removal shortcut exists.

### Android and accessibility

- Narrow screen, long names, many chips and visible IME: all fields, errors and primary actions remain reachable.
- Android Back dismisses the keyboard before the sheet or editor; a subsequent Back returns to Home without losing the creation draft.
- Picker dismissal restores opener focus. Successful addition focuses the new row; removal leaves focus on a valid target.
- Keyboard activation, labeled controls, current/selected/disabled states and minimum touch targets are verified independently of color. Record backend accessibility limitations separately.

## 13. Out of scope and decisions for the team

### Deferred

- **Standalone People directory and person renaming:** avoid a separate management destination until cross-group identity management is designed.
- **Global person removal (`RemoveEntity` / tombstone):** blocked on all-group reference, outstanding-balance, settlement eligibility and conflict-resolution safety. Local membership removal is not a substitute for those checks.
- **Group deletion or archival:** requires a separate data-retention and recovery policy.
- **Identity switch/reset UI:** no management entry point this milestone. Flag the lack of an in-app identity correction path for a follow-up.
- **Settlement UI:** separate financial workflow; existing settlement records still participate in removal safety.
- Remote sync, invitations, QR/URL joining, contact integration, permissions, identity merging/restoration, multiple repositories, export/import, FX, currency configuration, photos, categories and new bottom navigation.

### Open questions — recommended decisions

| Decision | Recommendation |
|---|---|
| Group or Trip? | **Group**, with People and member. Confirm user preference before freezing copy. |
| Lock self-membership? | **Yes.** Preselect and lock self on creation; prohibit self-removal in core. |
| Reference safety? | **Required before exposing removal.** Include payer-only, splits, both settlement endpoints, loaded membership, last active member and open disputes. |
| Global removal? | **Defer.** Do not expose tombstoning without cross-group safety checks. |
| Duplicate group names? | **Advisory only.** Preserve existing domain semantics. |
| Creation semantics? | **Stage new people; commit with the group in one change.** No persistence merely for pressing Add member in the creation draft. |
| Navigation ownership? | **Explicit `GroupNew` and `GroupSettings` Crux screens**, sharing a Slint layout. Keep transient sheets shell-local. |

**Design baseline:** `origin/rewrite` at `93d8121` — `ui.md`, `ui-design-system.md`, `ui-copy.md`, `ui-screen-data.md` and `user-flows.md`. Implementation reference: `mvp/ui-spec` at `9a2e989`, including `core/src/{domain,lib,validation,view}.rs`, `storage/src/lib.rs` and the Slint Home and sheet components. This document specifies proposed behavior, not implemented functionality.
