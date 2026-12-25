# BorrowChecker native trial

Two desktop apps and two Android variants use the same offline CHF trip. See
[findings](docs/findings.md), [plan](docs/poc.md) and [architecture](docs/architecture.md).
Use disposable data. This experiment has no authentication, network sync or migration
from earlier projects.

## Run on this Mac

Use Rust 1.95.0, Cargo.lock, Xcode command line tools and JDK 21. The PATH
override below bypasses the missing Cargo shim on the test machine.

```sh
export JAVA_HOME=/opt/homebrew/opt/openjdk@21
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$JAVA_HOME/bin:$PATH"
cargo build --workspace --locked
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --locked --all-targets -- -D warnings
export BC_HOME="$(mktemp -d)"
target/debug/bc-slint
target/debug/bc-iced
```

Keep the same BC_HOME to reopen a trip across apps. Without it the desktop
apps use ~/.borrow-checker-poc. The Android apps each have a private directory.
Switch changes both the device and its acting identity between Ana and Bo.
Cy is available as a payer or participant. Each device has its own local
Git history and shares a bare remote with the other device in that directory.
Sync explicitly on each side. Pending counts only locally unacknowledged writes.

1. As Ana add the default lunch. Check +6.00, −6.00, 0.00 and one pending.
   Reopen with the other desktop app, sync twice, switch to Bo and sync.
2. As Bo edit to 18. Switch to Ana, edit to 15. Sync Ana, then Bo, then Ana.
   Both versions are shown and the balances are withheld.
3. Keep 18 and sync. Switch to Bo and sync. Expect +9.00 and −9.00.
   Delete, sync and check Ana after syncing. The history has five entries.
4. New expenses start on **Equally** with Ana and Bo checked. Check Cy to
   split three ways, or uncheck anyone who isn't participating. The payer
   can be outside the split. Select **Custom** for fixed amounts and ratios.
   For example, split 100 with 20, 1/2 and 1/2. A blank custom field
   excludes that person.

## Kotlin and Android

Use Gradle 8.11.1 on PATH. If missing, this installs it in a temporary
directory for the current shell.

```sh
g="$(mktemp -d)"
curl -fsSL https://services.gradle.org/distributions/gradle-8.11.1-bin.zip -o "$g/gradle.zip"
echo "f397b287023acdba1e9f6fc5ea72d22dd63669d59ed4a289a29b1a76eee151c6  $g/gradle.zip" | shasum -a 256 -c - && unzip -q "$g/gradle.zip" -d "$g"
export PATH="$g/gradle-8.11.1/bin:$PATH"
```

The binding test runs on the Mac without an SDK. Build the JNI library
again after Rust changes.

```sh
cargo build --locked -p bc-binding
gradle -p android/binding test
```

For Android, use NDK 30.0.16248370 (or set ANDROID_NDK_ROOT)
and the Rust aarch64-linux-android target. The PoC packages arm64-v8a
only. Minimum runtime is Android 13 (API 33). The following compile check
works without the SDK platform. It downloads Android 15 compile-time classes from
Robolectric, R8 and AndroidX artifacts into target/android-check. It checks
the native libraries and Kotlin sources independently of APK assembly.

```sh
export ANDROID_HOME="$HOME/Library/Android/sdk"
sh tools/check-android.sh
gradle -p android tasks
```

For APKs, use the SDK manager to install platform 35 and build tools
35.0.0 after reviewing the applicable licenses. Use an API 33 ARM64
device with adb on PATH.

```sh
export ANDROID_HOME="$HOME/Library/Android/sdk"
"$ANDROID_HOME/cmdline-tools/bin/sdkmanager" --sdk_root="$ANDROID_HOME" "platforms;android-35" "build-tools;35.0.0" "platform-tools"
sh android/native.sh
gradle -p android :compose:assembleDebug :slint:assembleDebug
adb install -r ui/compose/build/outputs/apk/debug/compose-debug.apk
adb install -r ui/slint/build/outputs/apk/debug/slint-debug.apk
```

On this Mac the ARM64 AOSP virtual device is named `BorrowChecker_API_33`.
Start it in a separate terminal with the same `ANDROID_HOME` set.

```sh
"$ANDROID_HOME/emulator/emulator" -avd BorrowChecker_API_33 -port 5562
```

Open **Trip · Slint** or **Trip · Compose** in the app drawer, or launch
directly:

```sh
adb shell am start -W -n org.borrowchecker.slint/android.app.NativeActivity
adb shell am start -W -n org.borrowchecker.compose/trip.MainActivity
```

Each app has its own demo trip. Use Android Recents to switch between them.
The in-app device toggle simulates a second device (Ana/Bo) with its own Git
repo; **Sync** exchanges through the shared bare remote in the app directory.
For scripted runs use a separate disposable AVD and leave the visible one
alone. The three frontends implement the same dark UI spec
(`docs/ui-comparison.html` shows emulator and desktop screenshots).

Re-run the native step before packaging any Rust changes. Use
`sh android/native.sh compose` for just the JNI library or
`sh android/native.sh slint` for the shared UI. See findings for checks
possible without a complete Android SDK.

## Code map

- `crates/api` defines events, request/reply, storage and effect types.
  `fixtures/save.json` and `ledger.json` exercise envelope version 2. The preconfigured
  identities and ledger have stable IDs. Times and immutable IDs travel with changes.
- `crates/core` validates commands and projects events to balances and history.
  `crates/storage` implements Git and memory. Export with Storage::load and
  import into an empty destination with Storage::import.
- `crates/host` executes effects. Its Client converts the three input strings
  into structured shares and builds one Screen for all shells. Native UIs
  call this directly. The Kotlin client uses the same actions over versioned
  JSON through `crates/binding`. See `fixtures/create.json` and `screen.json`.
- `crates/host/tests` covers adapter substitution and the presentation boundary.
  `android/binding` tests the real JNI round trip with Kotlin and Gson.
