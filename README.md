# BorrowChecker

Splitwise-style expense sharing. Slint UI, Crux core, Rust shell. No FFI, no
webview. Specs in [docs/spec/](docs/spec/index.md), architecture in
[docs/architecture.md](docs/architecture.md).

Features: identity, groups, expenses (equal and custom splits), balances,
settlement plans, manual settlements, member management, activity history,
conflict review. Every change is recorded as an event envelope. Two storage
backends behind the `Storage` trait, picked at the backend-setup screen:
JSON file (`storage-json`) and git (`storage-git`, SSH/HTTPS/file via
vendored puregit). Progress tracked in
[docs/spec/working/mvp-progress.md](docs/spec/working/mvp-progress.md).

## Run on desktop (Linux / macOS)

```sh
cargo run
```

State persists to `$XDG_DATA_HOME/borrowchecker/state.json` (JSON backend).
Backend choice persists to `$XDG_CONFIG_HOME/borrowchecker/config.json`.
Git repos live under the data dir at `repos/<sha256(url)[:16]>/`. Uses the
data dir, not `$XDG_RUNTIME_DIR`, because the runtime dir is tmpfs and state
would be lost on reboot.

## Logging

Logs via `tracing` to stderr.

- Default level `info`: startup, config found/missing, backend opened,
  identity/group selected, group created, syncs. Failures at
  `error!`/`warn!`.
- `debug`: every event and effect crossing the core boundary, plus each
  effect's storage execution.
- Secrets are redacted: `SecretString` for passphrases, `credentials`
  replaced in `OpenBackend` configs, URL `user:token@` userinfo scrubbed.

Overrides (highest precedence first; on Android only the env var applies):

```sh
borrowchecker --log-level debug        # or: -v (debug), -vv (trace)
BORROWCHECKER_LOG=debug borrowchecker # off|error|warn|info|debug|trace
BORROWCHECKER_LOG_FILE=/tmp/bc.log borrowchecker   # also tee to a file
```

No log file unless `BORROWCHECKER_LOG_FILE` is set. On Android, where stderr
is invisible, set the env var via `adb shell` or pull the file from the app's
private dir.

## Flatpak (not released)

Packaging in [`flathub/`](flathub/): manifest, AppStream metainfo, .desktop,
icons, vendored cargo sources. Not submitted anywhere yet.

```sh
./scripts/build-flatpak.sh              # builds committed tree via file://, installs per-user
flatpak run io.github.araex.BorrowChecker
./scripts/capture-flatpak-screenshots.sh  # re-capture store screenshots (needs a display)
```

The build clones via `file://` so it only sees committed changes. See
`flathub/README.md` for the deploy runbook.

## Run on Android

Prerequisites: JDK 17, Android SDK with `platforms;android-35` and
`build-tools;35.0.0`, NDK (`ANDROID_HOME`, `ANDROID_NDK_ROOT`), `cargo-ndk`.

```sh
./scripts/build-android-apk.sh          # builds .so files + app-debug.apk
BUILD_TYPE=release ./scripts/build-android-apk.sh   # release profile; signed when the keystore env is set
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n dev.borrowchecker.poc/android.app.NativeActivity
```

minSdk 33, targetSdk 35.

## CI

`.github/workflows/ci.yml`:

- linux: fmt, clippy `-D warnings`, `cargo test --workspace`,
  `cargo build --workspace`, xvfb smoke run
- macOS: test + build (push-only)
- Android: APK build (push-only, no emulator — runners have no KVM)
- flatpak: desktop-file/appstream validation, cargo-sources.json freshness,
  manifest pin check, flatpak-builder build (runs on PRs)

## Releases

Tag push `v*` triggers `.github/workflows/release.yml`: gates, builds the
`.flatpak` bundle + release APK, and attaches them with `checksums.txt` to a
draft pre-release for human review. Runbook: [docs/RELEASING.md](docs/RELEASING.md).
