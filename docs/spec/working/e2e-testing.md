# End-to-end testing with the emulator

How we drove the PoC (`poc/ui-spec-v2` @ `11bab81`). For what the tests must
assert, see [../ui-screen-data.md](../ui-screen-data.md); this page is the
harness playbook.

## Setup on macOS

- Two emulators on one image: boot the second with `-read-only` (visible
  `BorrowChecker_API_33` on 5562, spare `bc-test` on 5570). Check with
  `adb devices` and `getprop sys.boot_completed`.
- Needs: `ANDROID_HOME=$HOME/Library/Android/sdk`,
  `JAVA_HOME=/opt/homebrew/opt/openjdk@21` (Slint's Android build wants it),
  Gradle 8.11.1 on PATH (README has the pinned download). Broken rustup shims:
  call the toolchain binary directly
  (`~/.rustup/toolchains/stable-aarch64-apple-darwin/bin/cargo`).
- cargo index cache can rot: `rm -rf ~/.cargo/registry/index/*/.cache`.
- Build: `sh android/native.sh`, then
  `gradle -p android :slint:assembleDebug :compose:assembleDebug`; APKs are in
  `ui/{slint,compose}/build/outputs/apk/debug/`; install with `adb install -r`.
- Checks: `cargo test --workspace --locked`, `cargo fmt --all --check`,
  `gradle -p android/binding test`, `gradle -p android :compose:compileDebugKotlin`.

## Driving the apps

- Compose has an accessibility tree: `uiautomator dump`, read node bounds, tap
  by text or description. Type with `input text`; clear a field with tap →
  `KEYCODE_MOVE_END` → `KEYCODE_DEL`×n first.
- Slint on Android has no accessibility tree: tap by pixel. Find targets by
  scanning `adb exec-out screencap -p` for token colors (the + button is the
  green cluster) at real resolution (1080×2340), not the scaled preview.
- For a clean run: `am force-stop` **and** `pm clear`. Force-stop alone keeps
  the in-memory draft and input doubles up.
- Making a dispute: create as Ana → sync → switch device → sync → Bo edits
  (pending, don't sync) → switch back to Ana (don't sync) → Ana edits
  (pending) → Ana syncs → still no dispute → switch to Bo → Bo syncs →
  dispute appears. Both edits must sit pending in their own device stores
  before either reaches the remote.
- Screenshots: `adb exec-out screencap -p > shot.png`. macOS windows:
  `screencapture -x -l <windowID>`; get IDs from `CGWindowListCopyWindowInfo`;
  needs Screen Recording permission for the capturing process.
- Font-scale check: `settings put system font_scale 1.3` (restore after).
  Slint uses fixed px and ignores this — a known gap to fix in the product.

## Writing the tests

- Host tests, Slint UI tests and the JNI `BridgeTest` assert exact strings.
  Change `fixtures/screen.json` and the assertions in the same commit as the
  copy.
- Test the rules, not the plumbing: same change ID + same content = no-op,
  changed content under the same ID = reject, old envelope version = no
  write, stale resolve = reject, payer can be outside the split.
- Pin this PoC bug as a regression test in the product: retrying after a lost
  save reply creates the expense twice (fresh ID each retry). The rule is
  "check the change ID before retrying" ([../events.md](../events.md)).
