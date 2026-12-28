# BorrowChecker — Group management UI/UX

**Design proposal · Android-first · Slint · Local-only MVP**

> Status: DRAFT v3.1 — SOLID (confirmed by Sol + Astra final passes, 2026-12-26). Nits folded in.
> v1/v2 superseded; see git history. **As-built status: most of this design is now
> implemented** — `Screen::GroupNew`/`Screen::GroupSettings` (`core/src/domain.rs:387-388`,
> wired in `slint/src/lib.rs:83-84`), `NewGroupDraft`/`StagedPerson`
> (`core/src/domain.rs:500-515`), atomic staged creation (`SaveStaging::Staged`,
> `core/src/lib.rs:240-247`), `SaveState::{Idle, Saving, RetryRequired,
> CheckingOutcome, Reconciling, IntegrityError}` (`core/src/lib.rs:174-193`),
> `remove_block_reason` with the seven §6.2 reasons (`core/src/validation.rs:25-33`),
> `RetrySave`/`DismissError` (`core/src/lib.rs:633, 672`), and the fixtures
> `slint/tests/fixtures/{new_group,group_settings,groups_sheet,member_sheet_blocked}.json`
> (plus `add_member_sheet.json`, `member_sheet_self.json`). Where the as-built
> behavior differs from the proposal, the sections below say so; genuinely
> remaining gaps are listed in §13.

**Recommendation:** Home-first navigation, contextual member creation and membership changes that preserve financial history. A first-time user should be able to enter their name → create a group → add friends by name → start recording expenses. No directory visit, invitation flow or configuration wizard.

## 1. Design goals and changes from v2

- **Start quickly.** A group needs a name and at least one member. A one-person group is valid.
- **Manage people in context.** Offer existing people before creating new identities. *(As built: no global people directory exists, so there is no existing-people picker — §5/§7 note the divergence.)*
- **Protect history and drafts.** Never rewrite financial records or silently redistribute an unfinished expense.
- **Make saving trustworthy.** Publish acknowledged changes only. Preserve inputs and provide reachable recovery.
- **Keep Home focused.** Expenses and balances remain the everyday actions.

### Changes from v2

| Change | Why |
|---|---|
| Distinguish confirmed failure, unknown outcome and version mismatch. | A lost acknowledgment is not proof of failure; replaying a stale write cannot repair it. |
| Keep recovery available independently of dismissible errors and sheets. | Back or `DismissError` must not strand an unresolved operation. |
| Gate identity selection and creation on acknowledgment. | Prevent premature navigation, lost names and false success. |
| Make creation drafts transient; batch settings person creation with membership. | Prevent orphaned identities, unrelated-save leakage and two-save crash windows. |
| Specify batch bookkeeping, version reconciliation and publication. | Preserve event chains, loaded records, transient state and unrelated drafts. |
| Project removal impacts into the expense editor. | A removed payer or split participant must remain identifiable and repairable. |
| Specify conflict-review round trips and navigation departures. | Keep safe management actions available and make scope explicit. |
| Complete copy, accessibility and device acceptance requirements. | Separate fixture coverage from shipping evidence. |

## 2. Information architecture

| User-facing term | Domain concept | Meaning |
|---|---|---|
| **Group** | Group | A named collection of members, expenses, settlements and balances. |
| **People** | Group-local member records | There is no global entity directory: members are scoped to a Group UUID and the same human in two groups is two member records (`core/src/domain.rs:5-7, 33-34`). |
| **Member** | Member | A person included in a particular group. |

**Recommend Group rather than Trip; obtain user approval before freezing copy.** The underlying group container is not a separately creatable product concept. Never expose "ledger", "entity" or "trip" in product copy, including accessibility labels and errors.

```text
Onboarding — pick or create your identity
  └─ Home
       ├─ Empty Home → New group / Resume new group
       ├─ Title ▾ → Groups sheet
       │    ├─ Choose group → Home
       │    ├─ New group / Resume new group → creation screen
       │    └─ Group settings → settings screen
       ├─ Participant row → Group settings
       │    ├─ Rename → inline editor
       │    ├─ Add member → picker / inline new member
       │    ├─ Member row → member sheet
       │    └─ Review conflict → existing review screen
       ├─ + → existing expense editor
       └─ Review conflict → existing review screen
```

Use one reusable management layout with `Screen::GroupNew` and `Screen::GroupSettings`, both in the Groups navigation area. No standalone People screen, general settings hub or new bottom navigation.

**Deliberate departures:** `user-flows.md` Flow 3 global person rename/removal is out of scope (there is no global directory, §2; group-local renaming via `RenameMember` is implemented); Flow 5 retains ledger operations but adds contextual, atomic person creation; Flow 9 configuration, keys, transfer and reset are deferred. Unlike `ui.md`'s Groups/Friends/Activity/Me navigation, this milestone keeps Home and its existing tabs. **As built, remote sync exists** (see `git-storage-adapter-design.md`), though this design adds no sync controls to these screens.

## 3. Shared visual language

Reuse the existing Slint components and `theme.slint` tokens.

- `surface` background, `card` rows and fields, `outline` borders, `sheet` over `scrim`.
- Centered content column, 16-unit horizontal margins, maximum width 600 logical units.
- Spacing: 8 between controls, 12 within rows, 16 within cards, 24 before sections.
- `Title` for headings, `Body` for names and actions, `Caption` for hints and status. Reserve `Amount` and signed balance colors for financial surfaces.
- Existing `Avatar` treatment and stable name-based color hashing; never assign colors by list position.
- Filled `Btn` for primary actions, outlined for secondary, negative for destructive, chips for selection. Use `error` and `warning` for their respective states.

Wireframe symbols represent existing icons and component states, not literal emoji or additional artwork.

## 4. Home and group switcher

### 4.1 Home integration

```text
  Lisbon ▾
  (A) (B) (C)   Ana · Bo · Cy        ›
  [existing BalanceHeader]
  [ Expenses | Balances | Activity ]
  [existing rows]                    (+)
```

- Keep the `AppBar` title selector. Make the entire participant row one `Target` opening Group settings. Show up to three avatars, active names and overflow as space permits; expose the full member list to accessibility. Preserve the balance header, tabs, dispute banner, expense draft resumption and expense FAB. No competing management FAB.

### 4.2 Groups sheet

```text
  Groups
  Lisbon                              ✓
    Ana · Bo · Cy
  Apartment
    Ana · Dee
  ─────────────────────────────────────
  [ + New group                      ]
  [ Group settings                   ]
```

- Extend the existing selector `BottomSheet`. Whole-row targets, stable order, member summaries, explicit current-group check. Never identify a group internally by name (as built, group names are unique, so same-named groups cannot occur).
- `New group` is filled; `Group settings` is outlined and omitted without a current group.
- Selecting the current group closes the sheet. Selecting another starts a generation-checked read. Keep the old title and records together until it succeeds.
- On success display the destination with its records, open Expenses at the top and save the session selection. Distinguish read failure from selection-save failure (§9).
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

- Focus `Group name` initially. On narrow layouts move the primary action below the form if necessary. Preselect and lock self; other active people start unselected. Chips wrap.
- `New member` expands the inline editor and focuses `Name`. `Add member` validates and creates a selected **draft chip**, not a persisted person. Explain: `Only selected new people are saved when you create the group.` (keep the hint visible after the inline editor closes). A deselected staged chip can be reselected; `Edit name` on a staged chip reopens its name without toggling selection.
- Give staged people temporary IDs. Deselect to exclude, reselect to restore. `Edit name` reopens a staged name for correction without changing its ID or selection. Existing identities are not renamed.
- Require `Add member` / `Save` or `Cancel` for an open name editor before creating. Never silently drop partial input.
- Keep the entire management draft transient, outside the serialized session snapshot. Unrelated saves must not persist staged names, temporary IDs or unfinished selections.
- **As built:** there is no existing-people picker on this screen — `NewGroupDraft` is `{ name, creator_name, staged_people, … }` (`core/src/domain.rs:512-519`); the creator and every staged person become new group-local member records in the one atomic creation change, and self is locked by construction (removal is blocked with `SelfMember`).
- Back preserves meaningful drafts for this session. Replace `New group` with `Resume new group` on **both** empty Home and the switcher. `Discard draft` clears the staged people too.
- As built, duplicate group names are **not** advisory: creation and rename
  both refuse a name already used by another group (`core/src/lib.rs:1734-1739`
  creation backstop; `core/src/lib.rs:3197-3207` rename backstop, which sets
  `A group named {name} already exists.`). The view disables Submit/Save and
  shows the duplicate warning up front.

### Creation semantics

1. Validate the trimmed group name, selected active people, locked self-membership and selected staged names.
2. Allocate permanent IDs once. Build `GroupCreated` followed by `MemberAdded` envelopes in stable draft order (creator first) (`create_group`, `core/src/lib.rs:1758-1773`; there are no `EntityAdded`/`LedgerCreated` events — members are group-local).
3. Persist the candidate snapshot and ordered event batch atomically under one change ID and expected version (§11). The new selected group starts with **empty in-memory expenses and settlements**; retain other groups' records on disk.
4. Only on matching acknowledgment or verified commit publish the people and group, select it, clear the matching draft and open Home on Expenses. No second switch or independent person saves.
5. On failure retain the complete draft and previous committed state. Recover according to §9, not by rerunning creation.

Use the same single-change batch mechanism for a new person added from settings (§7).

## 6. Group settings

Each action saves independently; there is no screen-wide Save.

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

- `Rename` opens a focused, prefilled `Group name` field with `Cancel` / `Save`. Disable Save for an unchanged trimmed value. Collapse and refresh Home and the switcher only on acknowledgment.
- Show active members, self first, then stable participant order. Show `Past members` and read-only `Removed` only for legacy removed identities still referenced by the group.
- No balances here or in member sheets. Preserve historical names and amounts on financial surfaces.
- During a dispute retain `DisputeBanner` and `Review conflict`. Rename and add remain available. Hide balances and block removal throughout the unresolved dispute.
- Review opened from settings returns there on Back or acknowledged resolution, restoring group and scroll context. Home-originated review returns to Home. Failed resolution retains the dispute and recovery action; Back does not resolve it. Recompute eligibility after acknowledged resolution against the resulting records and any remaining disputes.
- As built, disputes are durable, not transient fixtures: `Model.disputes` is
  derived from the envelope DAG during replay (`core/src/lib.rs:80-84`) and
  resolved via the persisted `DomainEvent::ExpenseResolved`
  (`core/src/domain.rs:266-272`); only `session.fixture_disputes` are transient
  e2e fixtures (`core/src/lib.rs:470-473`). Storage gates push on open
  conflicts (resolve-before-push: `Fold.open_conflicts`,
  `storage/src/lib.rs:74-78`; `storage-git/src/sync.rs:1239-1243`).

### 6.1 Member sheet and removal

```text
  (B) Bo
  Lisbon
  This removes Bo from Lisbon only.
  [ Remove from group                 ]
  [ Close                             ]
```

The scope text and explicit negative action are the confirmation; no second modal. Other groups are unaffected — members are group-local records (§2), so removal here touches only this group's member record. Omit removal for self. For other blocked members disable it and show the core-provided reason as readable text, not just a disabled-control label. Never suggest settling a balance to bypass a historical reference.

On acknowledgment close the sheet if still open, refresh membership and announce the result. Focus the sheet heading or `Close` after the action — never the destructive `Remove from group`. If an open expense draft is affected, warn before tapping: `You'll need to update an unfinished expense.` On failure retain the saved membership and recovery context. Preserve existing no-confirm expense deletion.

### 6.2 Required core removal rule

As built: one `remove_block_reason(model, group_id, member_id)` predicate
(`core/src/validation.rs:208-212`), shared by the VM (`Model::remove_block_reason`,
`core/src/lib.rs:100-106`) and the `RemoveMember` command. Re-evaluated at command time, in this order:

| Typed reason | Block when |
|---|---|
| `GroupNotLoaded` | Target is not the currently loaded group or its records are unavailable. |
| `NotActiveMember` | Target is missing, removed or not a participant of that group. |
| `SelfMember` | Target is the selected identity. |
| `LastActiveMember` | Removal leaves no active member; count active identities, not raw IDs. |
| `OpenDispute` | The group has any unresolved conflict, including alternative versions. |
| `ExpenseReference` | An expense in **this group** names the target as payer or in any split, including default/equal splits. |
| `SettlementReference` | A settlement in **this group** names the target as either endpoint. |

`None` means eligible. Zero balance is not evidence of safety. References in other groups do not block local removal. Do not inspect unloaded groups or infer eligibility in Slint.

**Expense draft impact:** an unfinished draft is not a saved financial reference. On acknowledged removal, inspect the matching group's open draft by ID, including payer, equal/default selections and custom-share rows. Preserve description, amount, currency, time, split mode and unrelated inputs. Retain affected values as visibly invalid choices with the removed name and field-level guidance.

Require explicit payer replacement and/or split review and correction before Save. Provide a way to remove stale custom rows and confirm revised participants and shares, including previously defaulted selections. Never silently drop a share, choose a payer or redistribute an amount. Core rejects submission until affected fields are repaired and ordinary validation passes. Recompute on draft resume and storage reconciliation; do not alter unrelated groups' drafts or mark impacts before acknowledgment.

## 7. Add member

```text
  Add member
  Add someone to Lisbon.
  [ Search people                     ]
  (D) Dee                              +
  (J) Jo                               +
  [ + New member                      ]
```

- **As built:** there is no list of existing people to pick from (no global directory, §2) — `Event::AddMember { group_id, name }` creates a new group-local member record by display name (`core/src/lib.rs:3233-3271`). Tap-to-add of an existing person is not implemented.
- `New member` expands the same inline `Name` editor inside the sheet. Never stack sheets. Explain that the person joins this group; members are group-local (the same person in another group is a separate member record).
- For a new person persist a `MemberAdded` envelope **in one atomic change** (as built: `Event::AddMember { group_id, name }` emits `DomainEvent::MemberAdded`, `core/src/lib.rs:3233-3271`). No separate person save, intermediate success or membership-only recovery.
- Core owns the continuation, keyed to the original group ID, operation and draft revision. Consume the matching outcome once even if the sheet closed. Never infer identity from name or list position, change the selected identity or add to a newly selected group.
- After acknowledgment announce the addition. Close and focus the added row if still in the originating settings flow; otherwise refresh the relevant projection without reopening the sheet or stealing focus.

### Search and name validation

Show `Search people` above eight available choices. Search locally and case-insensitively; preserve selections while filtering. No match offers `New member` with the query prefilled, never automatically submitted. **As built:** with no global people directory there is no existing-people search; the add-member flow is name input + `AddMember` only.

Trim person names; they must be non-empty (`Enter a name.`). As built,
duplicate person names are **allowed** — records are distinguished by member
UUID, never by name (`core/src/validation.rs:57-65`; test
`add_member_allows_duplicate_names_and_selects_the_creator`,
`core/src/lib.rs:4953`), so there is no uniqueness check against active people,
tombstones or staged names. Group names, by contrast, **are** unique: creation
and rename both refuse a name already used by another group
(`core/src/lib.rs:1734-1739, 3197-3207`). Use labeled single-line fields;
disable autocorrection where supported.

## 8. Shared copy contract

Add these strings and §9 states to `ui-copy.md`. Use sentence case, complete translatable sentences and real plural forms. The host formats interpolations, lists, counts, dates and amounts; Slint does not concatenate or parse copy.

| Purpose | Exact copy |
|---|---|
| Navigation | `Groups` · `Choose group` · `New group` · `Resume new group` · `Group settings` · `Review conflict` |
| Group form | `Group name` · `Create group` · `Rename` · `Save` · `Discard draft` |
| Membership | `Members` · `Members ({n})` · `Past members` · `Removed` · `{name} (you)` · `Add member` · `New member` · `Edit name` · `Search people` · `Name` · `Remove from group` |
| Common actions | `Back` · `Cancel` · `Close` · `Retry` · `Dismiss error` |
| Count / overflow | `1 member` / `{n} members` · `+{n}` · `1 more member` / `{n} more members` |
| Creation / picker | `Choose who shares expenses in this group.` · `Only selected new people are saved when you create the group.` · `Add someone to {group}.` |
| New person consequence | Retired as built — the old "…You can add them to other groups later." copy is dead (members are group-local, no cross-group reuse). Live add-member copy: `Add someone now or later.` · `Everyone is already in this group.` |
| Removal scope | `This removes {name} from {group} only.` |
| Required fields | `Enter a group name.` · `Select at least one participant.` · `Enter a name.` |
| Duplicate group | `A group named {name} already exists.` + `Open existing group` |
| Existing / included / staged | Retired as built — duplicate member names are allowed (UUID-distinguished), so no name-uniqueness copy exists; group names remain unique (see Duplicate group row). Live: `Everyone is already in this group.` |
| Reserved name | Retired as built — `{name} belonged to a removed person. Choose another name.` is dead copy (duplicates allowed; removed members are group-local tombstones). |
| Self / last member | `You can't remove yourself from this group.` / `A group needs at least one active member.` |
| Financial references | `{name} is included in an expense in this group.` / `{name} is included in a settlement in this group.` |
| Dispute / inactive | `Resolve the open conflict before removing members.` / `{name} is no longer an active member of this group.` |
| Draft impact | `{name} is no longer in this group. Choose another payer.` / `{name} is no longer in this group. Review the split before saving.` |
| Accessibility: navigation | `Choose group: {group}` · `Current group: {group}` · `{group}. {memberList}.` · `Group settings for {group}. {memberList}.` · `Retry group load` |
| Accessibility: actions | `Manage {name}` · `Remove {name} from {group}` · `Edit name for {name}` |
| Acknowledged status | `{group} was created.` · `Group renamed to {group}.` · `{name} was added to {group}.` · `{name} was removed from {group}.` |

Use field-level `error`, advisory `warning`, operational `ErrorBanner` and visual `StatusLine`. Provide a separate accessibility announcement path (§10). No success dialogs or raw core errors. Audit inherited window titles, fallback titles, sheets, errors and accessibility strings, including the ledger-era `Choose ledger` / `Retry ledger load` (shipped copy is `Choose group` / `Retry group load`).

## 9. Empty, loading and error states

| Situation | Component, copy and behavior |
|---|---|
| Identity selected; no groups | `EmptyState`: `No groups yet.` · `Create a group to start sharing expenses.` + `New group` or `Resume new group`. No balance, tabs or expense FAB. |
| Groups exist; none selected | `Choose a group to see its expenses.` + `Choose group`. |
| Only yourself available / included | `Add someone now or later.` + `New member` / `You're the only member in this group.` + `Add member`. Keep normal expense action. |
| Legacy group without active members | `This group has no active members.` + `Add member`. Hide expense FAB until eligible. |
| Everyone included / no match | `Everyone is already in this group.` / `No people match "{query}".` + `New member`. |
| No expenses / activity | `No expenses yet — tap + to add one` / `No activity yet.` |
| Initial load / failure | `Loading…` / `Something went wrong. Try again.` + `Retry` → `RetryLoad`. Preserve existing corruption/version-specific messages. Never flash empty Home. |
| Switching / read failed | `Loading group…` / `Couldn't open {group}. Try again.` + `Retry` → `RetryGroupLoad`. Keep old title and records. |
| Destination loaded; selection-save failure confirmed | `Opened {group}, but couldn't save your selection. Try again.` + `Retry`. Keep destination; retry only the session save unless reconciliation is required. |
| Identity or management save pending | `Saving…` Lock submitted inputs, conflicting writes and duplicate attempts. A synchronous save may finish before a frame paints; correctness must not depend on visible progress. |
| Confirmed noncommit | `Couldn't save locally — the change wasn't saved. Try again.` + `Retry` → `RetrySave` for the frozen operation. Preserve last saved state and inputs. |
| Unknown save outcome | `Checking whether your change was saved…` Check the durable change ID before retrying. If checking fails: `Couldn't check whether your change was saved.` + `Retry` repeats the check, not the write. |
| Version mismatch / stale candidate | `Saved data changed. Review your changes and try again.` Re-read authoritative state and version, retire the stale operation and restore editable inputs for revalidation. Never replay it unchanged. |
| Reconciliation read failed | `Couldn't refresh saved data. Try again.` + `Retry` repeats the read. Keep the last good view, never replace it with empty data. |
| Ineligible person / missing group | `{name} is no longer available. Choose another person.` / `This group is no longer available. Choose another group.` + `Choose group`. |
| Disputed group | `Balances are hidden while a conflict is open` + `Review conflict`. |

**Recovery is persistent within the running session.** Show the pending/recovery action inside the active sheet or editor and on the underlying screen after Back, including onboarding and empty Home. After process death, reload authoritative storage; do not promise restart recovery of uncommitted transient inputs. `DismissError` hides explanatory detail only; it cannot clear the operation or its sole recovery control. Reopening restores the target and inputs. Retry is single-flight.

On confirmed noncommit allow explicit `Cancel` to retire the frozen operation and return to editable state without losing inputs. Never cancel an unknown outcome as if it failed. After verified commit, confirmed cancellation or successful resynchronization, release the write gate. No permanently blocked retry-only state.

## 10. Interaction, accessibility and platform behavior

- **Sheets:** one at a time; scroll independently above system bars and keyboard insets. Scrim, Back and Escape dismiss without submitting. Focus the heading or first meaningful action initially, not optional search. Contain focus within the modal, including recovery controls.
- **Back priority:** dismiss IME → dismiss sheet → close inline editor → previous screen → platform Home behavior. Preserve unfinished session inputs by operation and target. Explicit `Cancel` clears the relevant unsubmitted editor; §9 governs submitted operations.
- **Focus:** focus creation, rename and expanded name fields. Restore the opener on dismissal, added row on success or next valid row after removal. Keep blocked-removal explanations readable and reachable independently of disabled controls.
- **Keyboard/layout:** Tab follows visual order; Space/Enter activate buttons and chips. IME Done submits only the focused inline editor. Scroll focused fields and errors above the IME. Wrap chips; use minimum 48 dp targets with 8 dp gaps.
- **Accessibility:** expose selected, disabled, current and self states independently of color. Allow compact-row ellipsis but expose full names. Respect reduced motion.
- **Announcements:** route correlated status, failure and draft-impact messages once through a supported accessibility live region or Android host announcement bridge. `StatusLine` alone is not an announcement.
- **Shipping gaps:** retain semantic labels and focus behavior, but do not claim TalkBack or system font-scale compliance without device evidence and backend support for the accessibility tree and scalable text.

## 11. Crux event and view-model mapping

### Required core and storage changes

As built, these are implemented in `core/src/lib.rs` / `storage/src/lib.rs`
(e.g. acknowledgment-gated mutations via `SaveState`/`ManagementContinuation`,
the atomic batch builder, typed outcomes, and the committed-change lookup
`Storage::lookup_change`, `storage/src/lib.rs:404`); the list is kept as
the design rationale.

1. **Acknowledgment-gated mutations.** Stage identity pick/create, group creation, rename, add and removal separately from committed state. Onboarding retains the chosen identity or entered name until acknowledgment; creation selects the resulting person in the same change. Do not navigate or clear inputs on dispatch.
2. **Atomic batch builder.** One immutable change ID, expected version, snapshot and ordered envelopes; one version increment per successful change. Allocate distinct envelope IDs once. Use empty `previous` on record creation; otherwise link the record's prior `last_event`. Update the candidate index per envelope and record. Membership links the group chain, not the new person's chain.
3. **Publication.** Accept only matching outcomes. Publish acknowledged durable fields and operation-specific navigation/cleanup, guarded by target and draft revision. Preserve live transient history, disputes, review context and unrelated drafts; never replace the live model wholesale with a frozen candidate. Refresh history after acknowledgment. Preserve the current-group-only record invariant and disk merge.
4. **Typed outcomes.** Expose `idle`, `saving`, `retry_required`, `checking_outcome`, `reconciling` and recoverable read-error states (as built, `SaveState` also includes `IntegrityError`, `core/src/lib.rs:186-190`). Return operation kind, durable change ID, separate attempt ID, target ID, created IDs and authoritative storage version. Consume core-owned continuations once; ignore stale attempts, duplicate callbacks and repeated submissions.
5. **Unknown outcomes and versions.** Forward typed storage errors and returned versions instead of dropping them. Extend storage with a committed-change lookup over `changes` or equivalent indexed history, including session-only changes; envelope IDs alone are insufficient. Verify matching content. If committed, acknowledge once; if storage advanced, hydrate latest state/version before publication. If absent and version unchanged, permit identical retry. If absent and advanced or `VersionMismatch`, reload, reconcile and retire the stale candidate. Never overwrite newer data or infer success from list changes.
6. **Recovery invariants.** Freeze the exact persisted change, including merged snapshot and envelopes, for retry; assign a fresh attempt ID per dispatch. Reconcile from authoritative storage metadata, not just serialized `Model.version`. Preserve editable intent across re-read; revalidate before a fresh submission with a new change ID. A content mismatch is an integrity error, not success.
7. **Structured validation.** Expose typed field, reason, relevant IDs and interpolation arguments. Share §6.2's removal predicate between VM and command and project draft impacts by group, payer and split field. Core enforces repair before expense submission.

No new persisted `DomainEvent` types. New UI events, screen variants, transient draft fields and VM projections are appropriate.

| UI action | Core event / VM contract |
|---|---|
| Pick / create identity | `SelectIdentity { group_id, member_id }` / `ResetIdentity { group_id }` (there is no `AddEntity`; the identity is a group-local member record), acknowledgment-gated onboarding intent. |
| Open management | `Navigate(Screen::GroupNew)` / `Navigate(Screen::GroupSettings)`; return to `Screen::GroupDetail`. |
| Edit creation draft | `SetNewGroupName` / `SetCreatorName` / `StageNewPerson` / `EditStagedPerson` / `ToggleStagedPerson` / `CancelInlineEditor` / `DiscardGroupDraft` / `ResumeGroupDraft`; transient `session.new_group` (`NewGroupDraft`). Lock self in core. |
| Create / rename group | `CreateGroup` / `RenameGroup { group_id, new_display_name }`. |
| Add new / existing person | `AddMember { group_id, name }` — atomically adds a new group-local member record by display name (duplicate names allowed; identity is the fresh member UUID). |
| Remove member | `RemoveMember { group_id, member_id }`; typed eligibility (`RemoveBlockReason`) and draft-impact projection. |
| Review conflict | `OpenDisputeReview(expense_id)` with return context; preserve existing resolution guards and acknowledgment semantics. |
| Switch group | `SwitchGroup(id)`; generation-checked `GroupLoaded` / `GroupLoadFailed` and `RetryGroupLoad`. |
| Recover / dismiss | `RetrySave`, outcome-check and reconciliation events; `DismissError` never removes unresolved recovery. |

Reuse `Model.groups`, `session.identities` (group ID → member ID),
`session.current_group`, `session.new_group`, `group.members` and
`Model.disputes`. Exclude tombstones from active choices, not historical records. Slint owns sheet kind, filter text, focus and scroll offsets. Crux owns full-screen navigation, drafts, operation state, continuations and committed membership.

## 12. Acceptance scenarios

### Creation and navigation

- First launch → identity → empty Home → create a group with yourself and two new people. Delayed or failed identity pick/create retains onboarding input and does not navigate early.
- Back shows `Resume new group` on both entry points. Resume restores staged names, edits and selections. Unrelated saves and restart never persist staged people. Discard leaves no identities behind.
- One-person creation succeeds; direct events cannot deselect self. As built, duplicate person names are allowed (identity is the member UUID, `core/src/validation.rs:57-65`); group names are unique (creation/rename backstops, `core/src/lib.rs:1734-1739, 3197-3207`).
- Same-named groups cannot occur as built (names are unique, §5); rows are never identified internally by name. Rename updates Home and switcher only on acknowledgment, preserving tab, scroll and expense drafts.

### Persistence and recovery

- Delayed or failed creation, rename, add and removal preserve the last committed projection and inputs. No early success announcement or navigation. Closing a sheet never loses or duplicates its continuation.
- Confirmed failure → dismiss error → Back → Retry remains reachable. Double taps and stale callbacks cannot publish twice. Explicit cancellation after confirmed noncommit releases writes.
- Lost acknowledgment → lookup finds commit → publish once without another write. Lookup absent at unchanged version permits identical retry. Failed lookup retries checking only.
- Version mismatch or advanced storage → authoritative re-read → current model/version, preserved intent and actionable error. Revalidation and a subsequent save succeed; no stale overwrite or permanent write lock.
- Storage adapter tests cover ordered creation and settings batches, atomic rollback, one version bump, distinct envelope IDs, creation links, subsequent rename linking, lost-ack retry, restart and preservation of other groups' records. New group records start empty.
- The write gate stays engaged during group reads. Confirmed-noncommit `Cancel` may retire only staged writes; legacy optimistic mutations must not be silently rolled back. Add acceptance cases: verified commit followed by a newer storage version (reconcile, no overwrite); failed reconciliation read whose Retry only re-reads.
- Failed group read preserves the previous title and records. Confirmed selection-save failure keeps the loaded destination; Retry performs only the save. Synchronous and delayed dispatch obey the same outcome guards.

### Membership safety and disputes

- Unused members remain reusable elsewhere. This group's payer-only, split-only, default-split and either settlement endpoint references block removal even at zero balance; another group's references do not.
- Core and UI reject self, last active member, nonmember, removed identity and unloaded-group removal.
- Acknowledged removal affecting a draft identifies payer, equal/default or custom-share fields, preserves unrelated input and blocks Save until explicit repair. Failed removal leaves the draft unchanged. No silent redistribution.
- Fixture dispute: rename/add remain available, balances hidden and removal blocked even for alternative-only references. Settings → review → Back restores settings. Failed resolution keeps removal blocked; acknowledged resolution recomputes eligibility.

### Android and accessibility

- **Fixture checks:** narrow layouts, long names, wrapping chips, empty/error/recovery states, modal focus order and restoration, readable blocked reasons, semantic states, keyboard activation and touch-target dimensions.
- **Shipping checks on device:** IME Back priority, keyboard/system-bar insets, focused-field scrolling, modal focus containment, reduced motion, actual status/error announcements, TalkBack navigation and system font scaling. Record backend limitations separately; fixture results do not establish device compliance.

## 13. Out of scope and decisions for the team

**Deferred / not implemented as built:** group deletion/archive (no
`DeleteGroup`/`ArchiveGroup` event exists). A standalone People directory and
global person removal remain out of scope by design — there is no global entity
directory (`core/src/domain.rs:5-7`); removal is group-local tombstoning
(`Member.removed`, `core/src/domain.rs:26-33`; `DomainEvent::MemberRemoved`,
`core/src/domain.rs:253-255`). **Implemented since this draft** (no longer
deferred): person renaming (`Event::RenameMember`, `core/src/lib.rs:732-736`;
`DomainEvent::MemberRenamed`, `core/src/domain.rs:249-252`), identity
switch/reset UI (`Event::SelectIdentity`/`ResetIdentity`, wired in
`slint/src/lib.rs:2080, 2156`), settlement UI (settle-up sheet,
`slint/src/lib.rs:1851-1873`) and remote sync (see
`git-storage-adapter-design.md`). Identity correction beyond group-local rename
needs a separate follow-up.

Also deferred: invitations, QR/URL joining, contact integration, permissions,
identity merging/restoration, multiple repositories, export/import product UI
(the storage-level `export_group`/`import_group`/`backup_dataset`/
`restore_dataset` exist, `storage/src/lib.rs:423-437`), FX, currency
configuration, photos, categories and new bottom navigation.

| Decision | Recommendation |
|---|---|
| Group or Trip? | **Group**, with people and member. Obtain user approval before freezing copy. |
| Lock self-membership? | **Yes.** Preselect and lock self on creation; prohibit self-removal in core. |
| Removal safety? | **Required before exposure.** Shared predicate plus explicit expense-draft repair. |
| Global removal? | **Defer.** Local membership removal is not identity deletion. |
| Duplicate group names? | **Enforced unique as built.** Creation and rename refuse duplicates (`core/src/lib.rs:1734-1739, 3197-3207`). |
| Creation and new-person addition? | **Atomic batches.** Stage creation inputs transiently; publish only verified commits. |
| Navigation ownership? | **Explicit Crux screens**, shared Slint layout and shell-local transient sheets. |

**Design baseline:** `origin/rewrite` at `93d8121` — `ui.md`, `ui-design-system.md`, `ui-copy.md`, `ui-screen-data.md` and `user-flows.md`. Implementation reference: `mvp/ui-spec` at `5123507`, including `events.md`, `core/src/{domain,lib,validation,view}.rs`, `storage/src/lib.rs`, `slint/src/{lib,persist}.rs` and the Slint Home and sheet components.
