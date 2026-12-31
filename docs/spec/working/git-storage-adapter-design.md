# Git storage adapter + pluggable backends — design

**Status: implemented on `vibe/git2-storage`; desktop and Android build gates
green (verified 2026-12-31: `cargo test --workspace` → 568 passed, 0 failed,
1 ignored; Clippy `-D warnings`, desktop build, and arm64-v8a/x86_64 debug APK
all passed).**
Branch: `vibe/git2-storage`. Supersedes the single-backend MVP wiring. Breaking
changes were allowed: no backward-compat layer, format v4
(`STORAGE_FORMAT_VERSION = 4`, `storage/src/lib.rs:51`).

## Open TODOs

- Android app-private dirs for app-state/repos via the activity context.
- Emulator e2e for the setup screen and two-device sync (incl. the Android
  Keystore credential path at runtime).
- In-backend snapshot caching if replay-on-load ever gets slow (contract unchanged).

## Decisions (confirmed)

1. **Engine**: `git2` 0.22 / libgit2 2.0 with vendored libgit2, libssh2 and
   OpenSSL — selected for maturity and required feature parity: SSH with
   in-memory keys and app-owned host-key pinning, HTTPS with PAT, in-process
   `file://`, and **fetch and push**. gix was rejected because its current
   library status still lacks push and native in-process SSH. The native C
   dependency is accepted explicitly; Android/NDK builds are a required gate.
   Existing local Git backends are recreated rather than migrated. The
   canonical `git` CLI is used only as an independent test oracle, never as an
   app runtime dependency. On Android, startup reads the device's current
   system CAs and adds each certificate directly to libgit2's OpenSSL store
   from memory; no roots are bundled, and chain/hostname verification remains
   enabled.
2. **Repo layout**: append-only `changes/<change_id>.json` (change metadata +
   event list only), one git commit per change, **bare repo** at
   `<app-data>/repos/<sha256(remote_url)[:16]>/`. Branch defaults to `main`,
   user-overridable in `backend_config`.
3. **Uniform event-sourced paradigm**: `Change` and `Document` have **no
   `state` field** — storage is an append-only event log + committed change IDs.
   `load()` always returns `VersionedState { version, state, pending, manifest }`
   (`manifest: Option<DatasetManifest>`, `storage/src/lib.rs:209-216`) with
   `state` derived by folding `history` through an injected `Reducer` callback,
   so every backend presents the identical contract to the core/shell. Core has
   **one apply path**: `process_event` and `Model::replay` share the same
   `apply_domain_event`. `STORAGE_FORMAT_VERSION` is now 4
   (`storage/src/lib.rs:51`).
   **Device-local session** (selected identity, current group, screen) rides
   on `Document.session` / `Change.session`: stored by local backends, overlaid
   onto the materialized state on load, and **stripped by export/backup** —
   `backup_dataset()` excludes session, credentials and journals
   (`storage/src/lib.rs:431`) — the git
   backend keeps it in a device-local sidecar, never in the committed tree, so
   it is never synced or exported.
4. **Pull/merge**: fetch → fast-forward if possible, else a **union merge
   commit** whose tree is the union of both sides' `changes/` files (filenames
   are unique change IDs, so git-level conflicts are impossible by
   construction). No rebase. `version` = number of change files reachable from
   HEAD.
5. **Sync flow** (`Event::Sync`, sent by the sync button): the core emits
   `Effect::Sync(SyncOperation { attempt_id })`; the shell runs
   `Storage::sync()` on a worker thread (the UI event loop stays free, so the
   sync button's arrow keeps spinning while it computes) and answers on the
   UI thread with `Event::Synced { attempt_id, integrated,
   pushed, pending, version, model, conflicts, error }`
   (`core/src/lib.rs:679-690, 901-908`; shell: `compute_sync_outcome` /
   `drain_sync_outcomes` in `slint/src/lib.rs`). There is no persisted `data.synced`
   event. Push is gated **resolve-before-push**: storage folds the complete
   candidate union and refuses to publish while `Fold.open_conflicts > 0`
   (`storage/src/lib.rs:74-78`; `storage-git/src/sync.rs:1239-1243`); the
   count is reported back in `Synced.conflicts`. There is no `PushRejected`
   retry — remote races surface as typed `StorageError`s (`RemoteBusy`,
   `RemoteRewritten`, `DatasetMismatch`, …). `pending` = event IDs committed
   locally but not yet pushed; refreshed after sync (so the badge clears once
   synced). Covered by `slint/tests/git_sync_shell.rs` (shell-level sync
   against a bare remote: expense committed locally lands on the remote,
   pending clears).
6. **Trait** (`storage::Storage`, `storage/src/lib.rs:385-441`): methods are
   `load`, `commit`, `lookup_change`, `current_version`, `read_history`,
   `sync`, `export_group`, `import_group`, `backup_dataset`, `restore_dataset`,
   `clear` (the old `pull`/`push`/`export`/`import` are gone; there is
   deliberately no public ungated push/integrate API); `VersionedState` gains
   `pending: Vec<Uuid>` and `manifest: Option<DatasetManifest>`;
   `StorageError` variants include `VersionMismatch`, `DuplicateChange`,
   `InvalidData`, `IdConflict`, `DatasetMismatch`, `RemoteUninitialized`,
   `RemoteRewritten`, `RemoteBusy`, `Rejected(String)`, `Uncertain`,
   `HostKeyChanged`, `Unsupported(String)`, `Auth`, `Network(String)`,
   `Clone(String)` (`storage/src/lib.rs:278-326`) — no `PushRejected` exists;
   the shell holds `Arc<dyn Storage>` (`SharedStorage`, `slint/src/lib.rs:36`;
   the `open_storage()` factory returns `Box<dyn Storage>`); adapters are built
   from a config + a `Reducer`.
7. **Crates** (top level, symmetric peers over one API crate):
   `storage` (trait, types, `adapter_ops`, dep-free `Memory` test adapter,
   `testing` behind feature `testkit`), `storage-json`, `storage-git`
   (`src/{lib,repo,sync,transport,creds,journal,state,store_lock}.rs`).
   Backend dispatch lives in the
   host (`slint`), not in `storage`.
8. **Startup config**: local-only app-state file
   `{"backend": <enum>, "backend_config": {…}}` (serde tagged enum) at
   `$XDG_CONFIG_HOME/borrowchecker/config.json` (desktop) / app-private dir
   (Android); `BORROWCHECKER_CONFIG` env var overrides the path (tests/e2e).
   Missing/invalid → the app boots storage-less and shows a **Crux backend-setup
   screen**; submitting emits an `OpenBackend` effect → shell writes the
   app-state, constructs the backend (clone/init for git), reports
   `BackendOpened { ok, error }` (`core/src/lib.rs:693-696`). Reachable again from settings to
   **switch backend**: opening another backend never transfers the current
   dataset implicitly — the destination is opened (bound, and initialized when
   fresh) and validate-loaded BEFORE the current handle is replaced, and the
   old handle is retained untouched when any step fails
   (`slint/src/config.rs:5-9`).
9. **Secrets**: the setup screen collects a credential — PAT for `https://`
   remotes, SSH key (+ optional passphrase) for ssh remotes — and the core
   puts it into `backend_config.credentials` (`{"https_token": …}` /
   `{"ssh_key": {"private_key": <byte array>, "passphrase": …}}` — key
   CONTENTS, never a path; the legacy `["path", "passphrase"]` pair shape is
   explicitly rejected, `slint/src/config.rs` `backend_config_from_setup`).
   At rest the credential lives in the **OS secret store** (macOS Keychain,
   freedesktop Secret Service, Android Keystore — `slint/src/secret_store.rs`,
   keyring-rs stable store crates, target-gated): the app-state file carries
   only a `credentials_ref` key derived from the remote URL
   (sha256[:16], so credentials never carry to a different endpoint), never
   the secret itself; legacy plaintext files are migrated into the store once
   at startup (`config::migrate_app_state`). When no OS store is reachable
   the store degrades to the file fallback — credentials stay inline in the
   0600 app-state file (the pre-store behavior) and the UI shows a warning
   banner. Never synced, never exported, never in the repo.
10. **Transports**: `ssh://user@host/path`, scp-style `git@host:path`,
    `https://host/path` (PAT as password); tests use `file://`/bare paths.
11. **Tests**: shared contract suite (`storage::testing` via `testkit`) run
    against all three adapters; `storage-git` sync tests
    (`storage-git/tests/sync.rs`: two adapters vs a bare `file://` remote:
    offline both sides, union merge, convergence, resolve-before-push gating,
    `RemoteRewritten`/`DatasetMismatch`/uninitialized-remote refusal, lost
    push reply reconciled on reopen, pending counts); git-CLI interop round-trip;
    core tests `replay(history) ≡ live model` incl. disputes/deletes.
    **Emulator e2e: deferred.**

## API deltas (vs the MVP storage crate)

- `Document { format_version, version, changes, history, session, manifest }`
  (`storage/src/lib.rs:141-150`) — `state` removed.
- `Change { change_id, expected_version, events, session }`
  (`storage/src/lib.rs:197-203`) — `state` removed.
- `VersionedState { version, state, pending, manifest }`
  (`storage/src/lib.rs:209-216`).
- `pub type Reducer = Arc<dyn Fn(Value, &[Envelope]) -> Result<Fold, String> + Send + Sync>`
  with `Fold { state: Value, open_conflicts: usize }`
  (`storage/src/lib.rs:74-85`); every adapter constructor takes one. App wires
  it to `core::Model::replay`; tests use a trivial reducer from `testkit`.
- `StorageError` variants (`storage/src/lib.rs:278-326`): `Io`, `Corrupt`,
  `UnsupportedFormatVersion`, `VersionMismatch`, `DuplicateChange`,
  `InvalidData`, `IdConflict`, `DatasetMismatch`, `RemoteUninitialized`,
  `RemoteRewritten`, `RemoteBusy`, `Rejected`, `Uncertain`, `HostKeyChanged`,
  `Unsupported`, `Auth`, `Network(String)`, `Clone(String)` — no `PushRejected`.
- `storage::adapter_ops` (pub, for adapter implementors): `apply_commit`,
  `hash_content`, `validate_format*`, `read_history_from`, `lookup_change_from`,
  `validate_candidate`, `export_group_from`/`import_group_into`,
  `backup_dataset_from`/`restore_dataset_into` (`storage/src/adapter_ops.rs`).
- `storage::testing` (feature `testkit`): contract suite + change builders.

## Implementation log

- [x] core: single apply path (`apply_domain_event`), `Model::replay`/`apply_envelopes`, replay-equivalence test
- [x] storage crate event-sourced refactor (`Document`/`Change` without state, device-local `session`, `Reducer` returning `Fold`, `pending`, `manifest`, new `StorageError` variants, `adapter_ops`, `testkit`, format v4) + `Memory`. `HistoryEntry` gained `change_id` so the log can be regrouped into per-change files on import.
- [x] storage-json crate (JsonFile moved out, contract suite via testkit)
- [x] slint adapted: `reducer()` folds via core apply path, `&dyn Storage`/`Arc<dyn Storage>` plumbing, fail-fast prepare
- [x] storage-git crate on git2/libgit2 (`repo`/`sync`/`transport`/`local`/`android_tls`/`creds`/`journal`/`state`/`store_lock`): bare repo of `changes/<change_id>.json`, union-merge pull, FF-checked push gated resolve-before-push on `Fold.open_conflicts`, pending from remote-tracking ref, session sidecar; contract + two-device sync + git-CLI interop tests all green
- [x] Android HTTPS installs the device's current system CAs directly into libgit2 from memory, avoiding legacy directory hashes and `no-stdio` file loading; no roots are bundled. Emulator logcat confirmed 145 installed certificates and the user confirmed the HTTPS connection works
- [x] core: sync flow `Event::Sync` → `Effect::Sync(SyncOperation)` → shell `Storage::sync()` → `Event::Synced` report (integrated/pushed/pending/version/model/conflicts/error; no persisted `data.synced`), storage-less boot + `BackendSetup` screen with `OpenBackend` effect round trip
- [x] slint: `config.rs` (`BackendConfig` tagged enum `{"backend","backend_config"}`, app-state file 0600, `BORROWCHECKER_CONFIG` override, `open_storage()` factory, repo dir `repos/<hash(url)>/`), `SharedStorage` slot swapped on `OpenBackend` (destination validate-loaded before swap; no implicit dataset transfer), setup page in `app.slint`, sync effects wired in dispatch
- [x] workspace green (verified 2026-12-31: 568 tests passed, 0 failed, 1 ignored; clippy `-D warnings` clean; desktop and arm64-v8a/x86_64 Android APK builds passed)

## Crate map

```
storage/         borrowchecker-storage: trait, types, adapter_ops, Memory, testkit
storage-json/    borrowchecker-storage-json: JsonFile (single-file event log)
storage-git/     borrowchecker-storage-git: git2/libgit2 bare-repo adapter
                 src/{lib,repo,sync,transport,local,android_tls,creds,journal,state,store_lock}.rs
                 + tests/{contract,core_reducer,creds,discovery_auth,faults,interop,sync}.rs + tests/common/
core/            single apply path (apply_domain_event), Model::replay, sync flow (Event::Sync/Synced), BackendSetup
slint/           src/config.rs (BackendConfig + app-state + factory), persist.rs (reducer,
                 dyn Storage glue), app.slint backend-setup page
```
