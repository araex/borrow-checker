# BorrowChecker — rewrite (P1 MVP: Slint + Crux)

Greenfield re-implementation per [docs/spec/](docs/spec/index.md) and
[docs/architecture.md](docs/architecture.md). Technology choice: **P1** from
[docs/technology-decisions.md](docs/technology-decisions.md) — **Slint** native UI
plus a **Crux** core called in-process from a Rust shell (no FFI, no webview,
cargo-only toolchain).

This branch (`mvp/slint-crux`, on top of `poc/slint-crux`) is the **MVP**:
a single-device app covering identity, ledgers, expenses (equal split),
balances, manual settlements and member management — the full Crux loop
(Event → core → Effects → ViewModel → Slint UI) with real domain logic,
the spec's event envelope recorded on every change, and a JSON storage
backend behind the full `Storage` trait. Spec coverage is tracked in
[docs/spec/working/mvp-progress.md](docs/spec/working/mvp-progress.md).

## Layout

```
├── Cargo.toml            # workspace
├── core/                 # borrowchecker-core — Crux App (Event/Model/ViewModel/Effect), unit-tested, UI-free
│   └── src/              #   lib.rs (app), domain.rs, accounting.rs, validation.rs
├── storage/              # borrowchecker-storage — Storage trait (full backend contract)
│   └── src/              #   lib.rs (trait + shared commit logic), json.rs (JsonFile), memory.rs (test adapter)
├── slint/                # borrowchecker-slint — Slint shell (cdylib+rlib) + desktop bin
│   ├── ui/               # the UI (default Slint widget theme), compiled by slint-build
│   └── src/lib.rs        # owns the Core, dispatches events, executes effects via storage
├── android/              # Gradle project (NativeActivity) packaging libborrowchecker_slint.so
├── scripts/build-android-apk.sh
├── .github/workflows/ci.yml
└── docs/                 # spec + technology decisions (from the rewrite branch)
```

Data flow: `UI callback → Event → Core::process_event → Vec<Effect> → shell executes → Core::view() → UI properties`.

## Run on desktop (Linux / macOS)

```sh
cargo run
```

State (records + event history) persists to `$XDG_DATA_HOME/borrowchecker/state.json`
(`~/.local/share/...`, falls back to the temp dir when unset). The data dir — not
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

`.github/workflows/ci.yml` — linux (fmt, clippy `-D warnings`, `cargo test`,
`cargo build`, xvfb smoke run), macOS (test + build), Android (APK build +
emulator smoke test). Free on this public repository.

## Out of scope for this MVP (see docs/spec/working/mvp-progress.md)

- git-over-SSH sync backend and QR onboarding (the `Storage` trait already
  covers pull/push/export/import; the JSON backend implements them as local no-ops)
- FX conversion (expenses carry a `currency` field; EUR is the only option)
- settlement optimization (manual `settlement.recorded` only)
- history/conflict UI (the event envelope is stored and readable via
  `Storage::read_history`; conflicts cannot arise without sync)
- F-Droid packaging, release signing. (Flatpak packaging is prepared in
  `flathub/` but not released — see above.)
- Slint attribution: the app is GPL-3.0-or-later (see `LICENSE`), which is one
  of Slint's FOSS options, so no "Made with Slint" badge is required.
