# Working notes — divergences from the current app

**Working document, not part of the final spec.** Lists where the desired behavior in
this spec diverges from the current implementation (Tauri app, TOML files in a git
repo). Used while writing the spec; discard or keep as migration notes later.

- **Naming:** current code calls expenses `Transaction` (files `Transaction`,
  commands `create_expense`/`update_expense`/`delete_expense`, storage keys
  `split_ratios`, `paid_by_entity`, …). The spec's canonical term is **Expense**.
- **"New trip":** current backend trait has `create_ledger`/`update_ledger`/
  `delete_ledger` but they are dead code (`#[allow(dead_code)]`); no UI command exists.
  The spec makes `ledger.created` a first-class shared event (Flow 5).
- **Settlement is read-only today:** `get_settlement`/`convert_settlement` only compute
  suggested payments; nothing is persisted. The spec adds `settlement.recorded`.
- **Entity management:** today only `add_new_entity` (which also auto-selects the new
  identity). Rename/remove exist only as spec events, not in the current app.
- **Storage:** today one TOML file per expense under `ledgers/<name>/`, plus
  `group.toml` and `.ledger.toml`. The spec defines data structures and a backend
  interface instead; the file format is open.
- **Event sourcing:** if OD-1 picks the append-only log, existing TOML data needs a
  one-time migration into initial events (group/entities/ledgers/expenses as
  `*.created` events).
- **Amounts:** today `f64` everywhere. The spec makes exact decimal/rational splits a
  goal, not a requirement.
- **Concurrency:** today refresh does pull/rebase/push and assumes no conflicts; the
  spec keeps "rare, refine later" as an explicit open point.
