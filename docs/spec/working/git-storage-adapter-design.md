# Git storage adapter + pluggable backends — design

**Status: implemented on `feat/git-storage-adapter`, workspace green (228 tests, 0 warnings).**
Branch: `feat/git-storage-adapter` (5 commits). Supersedes the single-backend MVP
wiring. Breaking changes were allowed: no backward-compat layer, format v2.

## Open TODOs

- Credential helper / Android Keystore bridge (secrets currently plaintext in the
  0600 app-state file, collected on the setup screen; never in repo/export).
- Android app-private dirs for app-state/repos via the activity context.
- Emulator e2e for the setup screen and two-device sync.
- In-backend snapshot caching if replay-on-load ever gets slow (contract unchanged).

## Decisions (confirmed)

1. **Engine**: `puregit` (KarpelesLab) — pure Rust, no C deps (Android NDK +
   F-Droid reproducible-build friendly), smart protocol client over SSH (via
   `puressh`), HTTPS and `file://`, **fetch and push**. gix was rejected: no
   client push (upstream closed as not-planned) and its SSH transport shells out
   to an `ssh` binary that does not exist on Android. git2/libgit2 rejected: C
   dependency tree is painful on Android/F-Droid. Interop with the canonical
   `git` CLI is guarded by CI tests.
2. **Repo layout**: append-only `changes/<change_id>.json` (change metadata +
   event list only), one git commit per change, **bare repo** at
   `<app-data>/repos/<sha256(remote_url)[:16]>/`. Branch defaults to `main`,
   user-overridable in `backend_config`.
3. **Uniform event-sourced paradigm**: `Change` and `Document` have **no
   `state` field** — storage is an append-only event log + committed change IDs.
   `load()` always returns `VersionedState { version, state, pending }` with
   `state` derived by folding `history` through an injected `Reducer` callback,
   so every backend presents the identical contract to the core/shell. Core has
   **one apply path**: `process_event` and `Model::replay` share the same
   `apply_domain_event`. `STORAGE_FORMAT_VERSION` bumps to 2.
   **Device-local session** (selected identity, current ledger, screen) rides
   on `Document.session` / `Change.session`: stored by local backends, overlaid
   onto the materialized state on load, and **stripped by `export()`** — the git
   backend keeps it in a device-local sidecar, never in the committed tree, so
   it is never synced or exported.
4. **Pull/merge**: fetch → fast-forward if possible, else a **union merge
   commit** whose tree is the union of both sides' `changes/` files (filenames
   are unique change IDs, so git-level conflicts are impossible by
   construction). No rebase. `version` = number of change files reachable from
   HEAD.
5. **Sync flow** (`Event::Sync`, sent by the sync button): pull → reload +
   reconcile if `remote_changed` → push → `data.synced { remote_changed, pushed }`.
   On `PushRejected` (non-fast-forward): pull once more, retry push once, then
   report. `pending` = change IDs in commits ahead of the remote-tracking ref;
   refreshed after pull **and** after push (so the badge clears once synced).
   Covered by `slint/tests/git_sync_shell.rs` (shell-level sync against a bare
   remote: expense committed locally lands on the remote, pending clears).
6. **Trait** (`storage::Storage`): method set unchanged (`load`, `commit`,
   `lookup_change`, `current_version`, `read_history`, `pull`, `push`,
   `export`, `import`, `clear`); `VersionedState` gains `pending: Vec<Uuid>`;
   `StorageError` gains `PushRejected`, `Auth`, `Network(String)`,
   `Clone(String)`; the shell holds `Box<dyn Storage>`; adapters are built from
   a config + a `Reducer`.
7. **Crates** (top level, symmetric peers over one API crate):
   `storage` (trait, types, `adapter_ops`, dep-free `Memory` test adapter,
   `testing` behind feature `testkit`), `storage-json`, `storage-git`
   (`src/{lib,repo,sync,transport,creds}.rs`). Backend dispatch lives in the
   host (`slint`), not in `storage`.
8. **Startup config**: local-only app-state file
   `{"backend": <enum>, "backend_config": {…}}` (serde tagged enum) at
   `$XDG_CONFIG_HOME/borrowchecker/config.json` (desktop) / app-private dir
   (Android); `BORROWCHECKER_CONFIG` env var overrides the path (tests/e2e).
   Missing/invalid → the app boots storage-less and shows a **Crux backend-setup
   screen**; submitting emits an `OpenBackend` effect → shell writes the
   app-state, constructs the backend (clone/init for git), reports
   `BackendOpened`/`BackendOpenFailed`. Reachable again from settings to
   **switch backend** via export → import → swap app-state (no data loss).
9. **Secrets**: the setup screen collects a credential — PAT for `https://`
   remotes, SSH key path (+ optional passphrase) for ssh remotes — and the core
   puts it into `backend_config.credentials` (`{"https_token": …}` /
   `{"ssh_key": [path, passphrase]}`). Stored in the local app-state file (mode
   0600), never synced, never exported, never in the repo. **TODO: proper
   credential helper / Android Keystore bridge.**
10. **Transports**: `ssh://user@host/path`, scp-style `git@host:path`,
    `https://host/path` (PAT as password); tests use `file://`/bare paths.
11. **Tests**: shared contract suite (`storage::testing` via `testkit`) run
    against all three adapters; `storage-git` sync tests (two adapters vs a bare
    `file://` remote: offline both sides, union merge, pull/push, `PushRejected`
    retry, pending counts, spec conflict scenarios — Ana 15 vs Bo 18 both
    versions everywhere); git-CLI interop round-trip; core tests
    `replay(history) ≡ live model` incl. disputes/deletes. **Emulator e2e:
    deferred.**

## API deltas (vs the MVP storage crate)

- `Document { format_version, version, changes, history }` — `state` removed.
- `Change { change_id, expected_version, events }` — `state` removed.
- `VersionedState { version, state, pending }`.
- `pub type Reducer = Arc<dyn Fn(Value, &[HistoryEntry]) -> Result<Value, String> + Send + Sync>`;
  every adapter constructor takes one. App wires it to `core::Model::replay`;
  tests use a trivial reducer from `testkit`.
- `StorageError::{PushRejected, Auth, Network(String), Clone(String)}`.
- `storage::adapter_ops` (pub, for adapter implementors): `apply_commit`,
  `hash_content`, `validate_format*`, `read_history_from`.
- `storage::testing` (feature `testkit`): contract suite + change builders.

## Implementation log

- [x] core: single apply path (`apply_domain_event`), `Model::replay`/`apply_envelopes`, replay-equivalence test
- [x] storage crate event-sourced refactor (`Document`/`Change` without state, device-local `session`, `Reducer`, `pending`, new `StorageError` variants, `adapter_ops`, `testkit`, format v2) + `Memory`. `HistoryEntry` gained `change_id` so the log can be regrouped into per-change files on import.
- [x] storage-json crate (JsonFile moved out, contract suite via testkit)
- [x] slint adapted: `reducer()` folds via core apply path, `&dyn Storage`/`Arc<dyn Storage>` plumbing, fail-fast prepare
- [x] storage-git crate on puregit 0.0.2 (`repo`/`sync`/`transport`/`creds`): bare repo of `changes/<change_id>.json`, union-merge pull, FF-checked push, pending from remote-tracking ref, session sidecar; contract + two-device sync + git-CLI interop tests all green
- [x] core: sync flow pull→push with `PushRejected` retry (`SyncPulled`/`SyncPushed` events, `data.synced` recorded), storage-less boot + `BackendSetup` screen with `OpenBackend` effect round trip
- [x] slint: `config.rs` (`BackendConfig` tagged enum `{"backend","backend_config"}`, app-state file 0600, `BORROWCHECKER_CONFIG` override, `open_storage()` factory, repo dir `repos/<hash(url)>/`), `SharedStorage` slot swapped on `OpenBackend` (export→import on switch), setup page in `app.slint`, sync effects wired in dispatch
- [x] workspace green (228 tests, 0 warnings)

## Crate map

```
storage/         borrowchecker-storage: trait, types, adapter_ops, Memory, testkit
storage-json/    borrowchecker-storage-json: JsonFile (single-file event log)
storage-git/     borrowchecker-storage-git: puregit bare-repo adapter
                 src/{lib,repo,sync,transport,creds}.rs + tests/{contract,sync,interop}.rs
core/            single apply path (apply_domain_event), Model::replay, sync flow, BackendSetup
slint/           src/config.rs (BackendConfig + app-state + factory), persist.rs (reducer,
                 dyn Storage glue), app.slint backend-setup page
```
