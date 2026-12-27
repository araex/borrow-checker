# Traceable history

A member can see **who changed what and when**, even after deletion, offline
work or a switch to another backend.

## What to keep

- Save each change and its [history entry](domain-model.md#event-envelope)
  together. A retry with the same ID and content does nothing. Reject changed
  content under an existing ID.
- Show before and after values, Group, recording time and historical names.
  Creation has no previous value. Deletion has no new value.
- The actor is the selected identity. They may differ from the payer. Selection
  alone does not verify identity.
- Resolve display names from the causally maximal member creation or rename in
  the change's `basis` closure. If several candidates are incomparable, use
  the event with the lexicographically greatest UUID. The initial creator can
  use the registration in the same atomic change. When no name can be derived,
  show the stable UUID or `unknown`, never a later name. `previous` links are
  per record, and these replay-derived labels are not proof of the exact
  display text an author saw.
- Follow links between changes for order, even when device clocks disagree.
  Corrections link to the original entry and leave it intact. A candidate is
  complete only when it contains every causally referenced change, regardless
  of file or time order; genuinely incomplete history is refused before
  integration, never published early with missing referenced versions.
- Preserve IDs, values, authors, times and links on sync and explicit transfer. Label
  imported starting values when earlier history is unknown.
- Removed members remain resolvable. New writes require active members in
  their command context; a concurrent removal does not invalidate historical
  writes from another causal branch.
- Keep device setup, browsing, sync attempts and credentials private.

## Expense conflicts

If Ana and Bo edit the same expense offline, keep both versions. Each edit
points to the version it replaced. Show every version with no successor,
including deletions. Timestamps and file merges never decide the outcome.

While disputed, pause edits to that expense, hide the Group's balances and
block settlement suggestions and new payments. Keep existing payments,
unrelated edits and other Groups available.

A member [reviews the versions](user-flows.md#flow-11--resolve-an-expense-conflict)
and confirms an outcome. At save time check that the reviewed IDs still match
all current versions. Link the decision to each one. If a new branch appears
later, reopen the dispute.

## Acceptance scenarios

Use the same cases with each frontend and backend.

| Action | Expected result |
|---|---|
| Ana records Bo's CHF 12 expense, edits it to CHF 15 and deletes it. | History shows all three changes, Ana as actor and Bo as payer. The expense no longer affects balances. |
| Rename Ana. | Her old name and ID remain visible alongside the rename. |
| Reject input or fail a save. | Neither records nor history change. |
| Save offline, restart, sync twice after a lost reply. | Both devices show the same single entry. |
| Follow a correction link. | The original is readable. Balances stay unchanged. |
| Explicitly transfer the Group after deletion and open it in another frontend. | All three changes remain visible. The expense stays deleted. |
| Join, switch identity and browse. | Shared history stays unchanged. |

### Conflicts

| Action | Expected result |
|---|---|
| Ana edits CHF 12 to 15, Bo to 18. Sync in either order and restart. | Both devices show both authors and amounts. |
| Ana chooses Bo's CHF 18 version. Sync twice. | Count CHF 18 once. One decision by Ana links both edits. |
| Confirm deletion over a competing edit. | Both versions remain in history only. |
| Another version arrives during review. | Refresh the choices and require confirmation again. |
| Two members resolve independently. | Preserve both decisions for another review. |
