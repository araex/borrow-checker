# BorrowChecker — rewrite (P1 MVP: Slint + Crux)

Greenfield re-implementation per [docs/spec/](docs/spec/index.md) and
[docs/architecture.md](docs/architecture.md). Technology choice: **P1** from
[docs/technology-decisions.md](docs/technology-decisions.md) — **Slint** native UI
plus a **Crux** core called in-process from a Rust shell (no FFI, no webview,
cargo-only toolchain).

This is the **MVP**: a single-device app covering identity, groups,
expenses (equal and custom splits), balances, settlement plans plus manual
settlements, member management, activity history and conflict review — the
full Crux loop (Event → core → Effects → ViewModel → Slint UI) with real
domain logic and the spec's event envelope recorded on every change. Two
storage backends sit behind the full `Storage` trait, selectable at the
backend-setup screen: a JSON file (`storage-json` crate, `JsonFile`) and
git (`storage-git` crate, `GitStorage` over SSH/HTTPS/file via vendored
puregit). Spec coverage is tracked in
[docs/spec/working/mvp-progress.md](docs/spec/working/mvp-progress.md).

## Layout

```
├── Cargo.toml            # workspace
├── core/                 # borrowchecker-core — Crux App (Event/Model/ViewModel/Effect), unit-tested, UI-free
│   └── src/              #   lib.rs (app), domain.rs, accounting.rs, validation.rs, settlement.rs,
│                         #   replay.rs, view.rs, wire.rs, secret.rs, logfmt.rs (+ test modules)
├── storage/              # borrowchecker-storage — Storage trait (full backend contract)
│   └── src/              #   lib.rs (trait + shared commit logic), memory.rs (test adapter),
│                         #   envelope.rs, canonical.rs, adapter_ops.rs, transfer.rs, validate.rs,
│                         #   testing.rs, timestamp.rs
├── storage-json/         # borrowchecker-storage-json — JsonFile backend (single JSON state file)
├── storage-git/          # borrowchecker-storage-git — GitStorage backend (bare repo, SSH/HTTPS/file)
├── vendor/               # vendored puregit (protocol-v2 banner fix, see root Cargo.toml [patch.crates-io])
├── slint/                # borrowchecker-slint — Slint shell (cdylib+rlib) + desktop bin
│   ├── ui/               # the UI (custom dark design tokens in theme.slint), compiled by slint-build
│   └── src/              #   lib.rs (owns the Core, dispatches events, executes effects via storage),
│                         #   main.rs, config.rs, logging.rs, persist.rs
├── android/              # Gradle project (NativeActivity) packaging libborrowchecker_slint.so
├── flathub/              # Flatpak packaging (manifest, metainfo, .desktop, icons, cargo sources)
├── poster/               # 40C3 poster generator (gen_poster.py + rendered outputs)
├── scripts/              #   build-android-apk.sh, build-flatpak.sh, capture-flatpak-screenshots.sh,
│                         #   e2e-android.sh, e2e_pixels.py, flatpak-update-source.sh, wait-for-ci.sh
├── .github/workflows/ci.yml
└── docs/                 # spec + technology decisions (from the rewrite branch)
```

Data flow: `UI callback → Event → Core::process_event → Vec<Effect> → shell executes → Core::view() → UI properties`.

## Run on desktop (Linux / macOS)

```sh
cargo run
```

State (records + event history) persists to `$XDG_DATA_HOME/borrowchecker/state.json`
(`~/.local/share/...`, falls back to the temp dir when unset) for the JSON backend.
The backend choice persists at `$XDG_CONFIG_HOME/borrowchecker/config.json`
(`~/.config/...`), and git repositories live under the data dir at
`repos/<sha256(url)[:16]>/`. The data dir — not
`$XDG_RUNTIME_DIR` — is used deliberately: the runtime dir is tmpfs and would lose
all state on reboot (and inside a Flatpak sandbox).

## Logging

The app logs via `tracing` (subscriber installed at startup in the Slint shell).

- **Default level is `info`** — important lifecycle events only: startup (with
  `version`, git build SHA when built from a checkout, platform, profile),
  local config found/missing, backend opened, identity selected, group selected,
  group created, syncs that integrated remote changes; failures are logged at
  `error!`/`warn!` and are always on.
- **`debug`** logs every event and effect crossing the Crux core boundary
  (in `Core::process_event` and at the shell's dispatch point) plus each
  effect's execution against storage.
- **Secrets never appear in logs**: setup secrets/passphrases are `SecretString`
  (redacting `Debug`/`Display`), `OpenBackend` configs are logged with
  `credentials` replaced, and URL `user:token@` userinfo is scrubbed.

Overrides, highest precedence first (on Android there is no argv, so only the
env var applies):

```sh
borrowchecker --log-level debug        # or: -v (debug), -vv (trace)
BORROWCHECKER_LOG=debug borrowchecker # env var: off|error|warn|info|debug|trace
BORROWCHECKER_LOG_FILE=/tmp/bc.log borrowchecker   # additionally tee to a file
```

Logs go to stderr (visible via the journal or `flatpak run` output on desktop).
No log file is written unless `BORROWCHECKER_LOG_FILE` is set — e.g. on an Android
emulator, where process stderr is invisible: `adb shell` + the env var, or pull
the file from the app's private dir.

## Flatpak (prepared, not released)

Best-practice packaging lives in [`flathub/`](flathub/) — manifest, AppStream
metainfo, .desktop, icons, vendored cargo sources — ready to be copied into a
future `flathub/io.github.araex.BorrowChecker` submission repo, but **nothing is
submitted or released yet** (the storage layer may still change).

```sh
./scripts/build-flatpak.sh              # builds the committed tree via file:// and installs per-user
flatpak run io.github.araex.BorrowChecker
./scripts/capture-flatpak-screenshots.sh  # re-capture store screenshots (needs a display)
```

Note: the local build clones via `file://`, so it only sees **committed** changes —
commit before building. See `flathub/README.md` for the deploy runbook.

## Run on Android (emulator or device)

Prerequisites: JDK 17, Android SDK with `platforms;android-35`,
`build-tools;35.0.0`, an NDK (env `ANDROID_HOME`, `ANDROID_NDK_ROOT`), and
`cargo install cargo-ndk`.

```sh
./scripts/build-android-apk.sh          # builds .so files + app-debug.apk
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n dev.borrowchecker.poc/android.app.NativeActivity
# or just launch the app icon in the emulator
```

minSdk 33 (API 33, per requirement R3), targetSdk 35.

## CI

`.github/workflows/ci.yml` — linux (fmt, clippy `-D warnings`,
`cargo test --workspace`, `cargo build --workspace`, xvfb smoke run),
macOS (test + build, push-only), Android (APK build only, push-only — the
emulator smoke run was removed: runners have no KVM), flatpak
(desktop-file/appstream validation, cargo-sources.json freshness, manifest
pin check, flatpak-builder build; runs on PRs too). Free on this public
repository.

## Out of scope for this MVP (see docs/spec/working/mvp-progress.md)

- QR onboarding (no QR config transfer exists; QR is only used for git
  invitation host-key pinning in `storage-git`). The `Storage` trait methods
  are `load`/`commit`/`lookup_change`/`current_version`/`read_history`/
  `sync`/`export_group`/`import_group`/`backup_dataset`/`restore_dataset`/
  `clear`; `JsonFile::sync()` is a local no-op returning `local_sync_report()`
- FX conversion (expenses carry a `currency` field; EUR is the only option)
- history/conflict UI: the Activity tab and conflict review exist, and
  conflicts can arise with the git backend (push is gated on open conflicts);
  what may still be missing is per-change history detail drilling (the
  Activity tab shows a flat list)
- F-Droid packaging, release signing. (Flatpak packaging is prepared in
  `flathub/` but not released — see above.)
- Slint attribution: the app is GPL-3.0-or-later (see `LICENSE`), which is one
  of Slint's FOSS options, so no "Made with Slint" badge is required.
