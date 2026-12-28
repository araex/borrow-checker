# Traceable history

A member can see **who changed what and when**, even after deletion, offline
work or a switch to another backend.

## What to keep

- Save each change and its [history entry](domain-model.md#event-envelope)
  together. A retry with the same ID and content does nothing. Reject changed
  content under an existing ID.
- Show before and after values, group, recording time and historical names.
  Creation has no previous value. Deletion has no new value.
- The actor is the selected member identity in that group. They may differ from
  the payer. Selection alone does not verify identity.
- Follow links between changes for order, even when device clocks disagree.
  Corrections link to the original entry and leave it intact.
- Preserve IDs, values, authors, times and links on sync and migration. Label
  imported starting values when earlier history is unknown.
- Keep device setup, browsing, sync attempts and credentials private.

## Expense conflicts

If Ana and Bo edit the same expense offline, keep both versions. Each edit
points to the version it replaced. Show every version with no successor,
including deletions. Timestamps and file merges never decide the outcome.

Concurrent edits of **different top-level fields** of one expense (for
example the description and the amount) merge automatically: each top-level
field is merged independently against the common-ancestor version, so every
device derives the same result, and the merged record must still pass full
validation. The nested `money` object (amount, splits, split mode) is a single
field, so amount edits always conflict with split edits. Edits of the same
field, delete-vs-edit, and merges that would produce an invalid expense remain
a human-reviewed dispute.

Conflicts are detected when the pulled log is replayed and shown immediately,
but **pushing is blocked until every conflict is resolved locally**
(resolve-before-push): the shared log never contains an open dispute. The sync
re-checks the conflict count after every fetch, right before the push, so
conflicts that appear between resolving and pushing abort the push instead of
being synced.

While disputed, pause edits to that expense, hide the group's balances and
block settlement suggestions and new payments. Keep existing payments,
unrelated edits and other groups available.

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
| Switch backends and frontends after deletion. | All three changes remain visible. The expense stays deleted. |
| Open a storage, switch identity and browse. | Shared history stays unchanged. |

### Conflicts

| Action | Expected result |
|---|---|
| Ana edits CHF 12 to 15, Bo to 18. Sync in either order and restart. | The second device shows both authors and amounts on pull and must resolve before it can push. |
| Ana edits the description and Bo the amount of the same expense offline. Sync in either order. | Both edits apply to the expense; no dispute is raised and pushing is not blocked. |
| Ana chooses Bo's CHF 18 version. Sync twice. | Count CHF 18 once. One decision by Ana links both edits. |
| Confirm deletion over a competing edit. | Both versions remain in history only. |
| Another version arrives during review. | Refresh the choices and require confirmation again. |
| Two members resolve independently. | Preserve both decisions for another review. |
