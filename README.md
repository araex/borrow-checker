# BorrowChecker — rewrite (P1 POC: Slint + Crux)

Greenfield re-implementation per [docs/spec/](docs/spec/index.md) and
[docs/architecture.md](docs/architecture.md). Technology choice: **P1** from
[docs/technology-decisions.md](docs/technology-decisions.md) — **Slint** native UI
plus a **Crux** core called in-process from a Rust shell (no FFI, no webview,
cargo-only toolchain).

This branch (`poc/slint-crux`) is a proof of concept: a hello-world counter
wired through the full Crux loop (Event → core → Effects → ViewModel → Slint UI),
with persistence, desktop/Android/macOS targets, and CI. The project layout is
meant to grow into the full app.

## Layout

```
├── Cargo.toml            # workspace
├── core/                 # borrowchecker-core — Crux App (Event/Model/ViewModel/Effect), unit-tested, UI-free
├── slint/                # borrowchecker-slint — Slint shell (cdylib+rlib) + desktop bin
│   ├── ui/app.slint      # the UI, compiled by slint-build in build.rs
│   └── src/lib.rs        # owns the Core, dispatches events, executes effects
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

State persists to `$XDG_RUNTIME_DIR/borrowchecker/state.json`
(falls back to the temp dir when unset).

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

## Out of scope for this POC

- F-Droid / Flatpak packaging, release signing
- git-over-SSH storage backend (the `Persist` effect currently writes a local JSON file)
- real ledger domain logic (counter only)
- LICENSE file (R11 still TBD). Note: Slint's royalty-free license (free for
  desktop/mobile/web targets) requires a "Made with Slint" attribution in the
  about dialog — add when the UI has one.
