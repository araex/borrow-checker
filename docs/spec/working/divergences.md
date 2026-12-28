# Working notes — divergences from the current app

**Working document, not part of the final spec.** Lists where the desired behavior in
this spec diverges from the current implementation (Tauri app, TOML files in a git
repo). Used while writing the spec; discard or keep as migration notes later.

- **Naming:** current code calls expenses `Transaction` (files `Transaction`,
  commands `create_expense`/`update_expense`/`delete_expense`, storage keys
  `split_ratios`, `paid_by_entity`, …). The spec's canonical term is **Expense**.
- **Trips/ledgers removed:** the current backend trait has
  `create_ledger`/`update_ledger`/`delete_ledger` but they are dead code
  (`#[allow(dead_code)]`); no UI command exists. The spec has no ledger level at
  all: the group is the sole expense-sharing concept, created with
  `group.created` (Flow 5).
- **Group identity:** the previous spec identified a group by its storage URL
  (one group per repository). The spec now gives each group its own UUID,
  scopes every event by `group_id`, and allows several groups per dataset.
- **Settlement is read-only today:** `get_settlement`/`convert_settlement` only compute
  suggested payments; nothing is persisted. The spec adds `settlement.recorded`.
- **Member management:** today only `add_new_entity` (which also auto-selects the new
  identity). Rename/remove exist as spec events `member.renamed`/`member.removed`,
  not in the current app.
- **Storage:** today one TOML file per expense under `ledgers/<name>/`, plus
  `group.toml` and `.ledger.toml`. The spec defines data structures and a backend
  interface instead; the file format is open. One storage holds one dataset with
  several groups.
- **Event sourcing:** if OD-1 picks the append-only log, existing TOML data needs a
  one-time migration into initial events (groups/members/expenses as
  `group.created`/`member.added`/`expense.created` events).
- **Amounts:** today `f64` everywhere. The spec makes exact decimal/rational splits a
  goal, not a requirement.
- **Concurrency:** today refresh does pull/rebase/push and assumes no conflicts; the
  spec keeps "rare, refine later" as an explicit open point.
