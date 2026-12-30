# Group management UI copy contract

Working companion to `group-management-design.md` §8–§10. The host formats names, counts, lists, dates, and interpolations. Slint displays these strings without assembling or parsing them. Use sentence case and real singular/plural forms.

## Navigation and group form

- `Groups` · `Choose group` · `New group` · `Resume new group` · `Group settings` · `Review conflict`
- `Group name` · `Create group` · `Rename` · `Save` · `Discard draft`
- `Choose who shares expenses in this group.`
- `Only selected new people are saved when you create the group.`
- `Save or cancel the open name editor before creating the group.`
- `A group named {name} already exists.` · `Open existing group`
- `Enter a group name.` · `Select at least one participant.`

## People and membership

- `Members` · `Members ({n})` · `Past members` · `Removed`
- `1 member` / `{n} members` · `+{n}` · `1 more member` / `{n} more members`
- `{name} (you)` · `Add member` · `Edit name` · `Search people` · `Name`
- `Add someone to {group}.`
- Identity gate with a current group (invited / switch identity): `Join {group}` · `Set your name to join as a new member, or pick your name below if you're already a member.` · `Join as new member` · `Already a member of {group}? Pick your name:` · `{name} joined {group}.`
- Identity gate without a group (first run): `Who are you?` · `Pick your name to continue, or create a new member.` · `New member` · `Create member`
- `Manage {name}`
- `Remove from group` · `Remove {name} from {group}` · `Edit name for {name}`
- `This removes {name} from {group} only.`
- `You'll need to update an unfinished expense.`
- `Enter a name.`
- Duplicate member names are allowed (members are distinguished by UUID, never by name), so there is no member-name-uniqueness copy. Group names remain unique: `A group named {name} already exists.`
- `You can't remove yourself from this group.` · `A group needs at least one active member.`
- `{name} is included in an expense in this group.` · `{name} is included in a settlement in this group.`
- `Resolve the open conflict before removing members.`
- `{name} is no longer an active member of this group.`
- `No people match \"{query}\".`
- `Add someone now or later.` · `You're the only member in this group.`
- `This group has no active members.` · `This group is no longer available. Choose another group.`

## States and recovery

- `No groups yet.` · `Create a group to start sharing expenses.`
- `Choose a group to see its expenses.` · `No expenses yet.` · `No expenses yet. Tap + to add one.`
- `No activity yet.` · `Loading…` · `Loading group…` · `Saving…`
- `Something went wrong. Try again.` · `Couldn't open {group}. Try again.`
- `Opened {group}, but couldn't save your selection. Try again.`
- `Couldn't save locally. The change wasn't saved. Try again.`
- `Checking whether your change was saved…`
- `Couldn't check whether your change was saved.`
- `Saved data changed. Review your changes and try again.`
- `Couldn't refresh saved data. Try again.`
- `Balances are hidden while a conflict is open`
- `Back` · `Cancel` · `Close` · `Retry` · `Dismiss error`

## Accessibility and acknowledged status

- `Choose group: {group}` · `Current group: {group}` · `Retry group load`
- `{group}. {memberList}.` · `Group settings for {group}. {memberList}.`
- `{group} was created.` · `Group renamed to {group}.`
- `{name} was added to {group}.` · `{name} was removed from {group}.`
- `{name} is no longer in this group. Choose another payer.`
- `{name} is no longer in this group. Review the split before saving.`

The visible overflow is `+{n}`; its accessible label is `1 more member` or `{n} more members`. Self state is exposed as `{name} (you)` independently of color, including an accessibility description on settings rows and the member sheet.
