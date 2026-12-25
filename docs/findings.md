# Native UI trial results

**Keep the Rust contracts, shared presentation code and event log. Take Slint to
the next Android trial.** Maintaining iced and Compose buys separate platform
controls, but the experiment has yet to show a usability gain worth two
implementations. Test touch, keyboard, rotation, accessibility and startup on
API 33 before choosing a UI. Linux and Flatpak are still open.

## Evidence

The [runbook](../README.md) gives the exact build and test commands.
All 31 Rust tests and both Kotlin/JVM tests passed. Cargo format and Clippy
with warnings denied passed. Both desktop apps opened on this Apple Silicon
Mac. A software-rendered Slint test also exercised the form at 360 × 720.

| Development artifact | Bytes | First visible window, three launches in ms |
|---|---:|---|
| P1 Slint macOS executable | 26,897,088 | 644, 262, 257 |
| P4 iced macOS executable | 21,568,528 | 615, 260, 261 |
| P1 Slint Android ARM64 shared library | 35,907,336 | Untested |
| P4 JNI Android ARM64 shared library | 6,142,392 | Untested |

Rust 1.95.0, unoptimized dev profile, debug info disabled. Each process
opened a fresh trip. The timer polls for a visible layer-zero window every
5 ms. The first launch includes different cache effects. Three observations
give no useful speed advantage. These timings exclude any guarantee of input
readiness. Repeat from the project root after building.

```sh
swiftc tools/startup.swift -o target/startup
target/startup
stat -f '%N %z' target/debug/bc-iced target/debug/bc-slint target/android/*/*/*.so
```

**Android emulator follow-up.** Both debug APKs ran on a Pixel 5 ARM64
AOSP emulator at API 33. Each saved a CHF 12 lunch offline, showed Ana +6
and Bo −6 and reopened with one expense pending after reinstalling with
`adb install -r`. The library sizes above describe the earlier compile check.
The two apps use separate private trips.

- The Android build needs NDK 30.0.16248370 for the C++ runtime used by
  Slint's prebuilt Skia dependency. The earlier NDK 29 preview linked but
  failed to load at runtime with an unresolved `__hash_memory` symbol.
- Rust 1.95's standard shared file lock returned unsupported on Android.
  Explicitly invoking fs2 for all locks allowed both apps to read and save.
- Slint now uses the window's safe area to keep content clear of system bars.

Physical devices, keyboard behavior, rotation, accessibility and network
transport still need testing.

## Independence and maintenance

Five Vibe workers ran concurrently against prewritten fixtures, signatures
and Rust acceptance tests. Each finished in one run on high thinking.
The export step counts include reads and edits. They measure neither staff
time nor quality.

| Worker | Model | Steps | Integration work |
|---|---|---:|---|
| Core | Large 4 | 27 | Fixed Crux completion and integer rounding types. Checked event shape and ledger on replay. |
| Storage | Large 4 | 15 | Corrected Git APIs, pending acknowledgement and offline reopen. Used actual bare clones. |
| Slint | 5 Flash | 7 | Fixed scrolling, string conversions and callback ownership. Added a rendered callback test. |
| iced | 5 Flash | 7 | Updated spacing and radio types for iced 0.14. Tested the message loop. |
| Compose | 5 Flash | 6 | Added insets, retry handling and a guard against overlapping requests. |

The public types stayed stable. Derives initially wrapped in a macro confused
review, so the final declarations spell them out. Importing into a nonempty
destination returns the general storage error. A future API should distinguish
that case. The explicit version IDs on each action were sufficient for stale
review detection. No worker needed to edit another worker's files.

| Comparison | P1 | P4 combined |
|---|---|---|
| UI and binding source before test modules, including whitespace | 651 lines across three Slint Rust files | 815 lines across iced, Compose, Kotlin client and JNI |
| Android packaging | One manifest and one Gradle module | One manifest and one Gradle module, plus the standalone JVM test project |
| Show the pending count | One file, `ui/slint/src/app.rs`, with a property, assignment and label | Two labels in `ui/iced/src/main.rs` and `ui/compose/src/main/kotlin/trip/MainActivity.kt` |

The follow-up used the existing Screen.pending field. No schema or binding
changes were needed. P4 repeats field state, reset behavior, payer choices
and conflict controls. Both strategies leave money, rounding, validation and
resolution policy in Rust. The counts exclude shared code, manifests and
test tooling. Slint's custom controls still need mobile ergonomics checks.
Compose currently loses unsaved form state on activity recreation.

## Storage and Crux

The same API tests passed with memory and Git in both sync orders, including
restart on Git, exact thirds, mixed shares, stale review and adapter transfer.
A forced local ref lock demonstrated failure before publication and loss of
the local acknowledgement after remote publication. Retrying preserved
one remote commit. An additional disposable run drove Slint callbacks through
resolution and deletion, then opened the same trip through iced's update
loop. It saw zero balances and all five history entries. The remote tree
contained five UUID files and no pending manifest.

Keep the immutable events and predecessor IDs. They preserve concurrent edits
and deletions even when Git sees no file conflict. The Git adapter uses
libgit2 locally and updates the bare remote ref conditionally. No network
transport was tested. The trial reads and validates the log repeatedly and
rebuilds a tree per write. Benchmark larger histories and move desktop I/O
off the UI thread before scaling it up.

Crux 0.17 handled actual commit and sync requests and propagated failed
completions. For one synchronous effect at a time its operation wrapper and
request handling added code without simplifying the host. Keep the effect
boundary. Prefer a direct executor for this scope and revisit Crux when
there are multiple asynchronous device effects to coordinate.

## Matching the Compose layout in Slint

Kept Compose and the shared Rust code unchanged. On an Android 13 Pixel 5
emulator at 1080 × 2340 and 440 dpi, compared the default empty expense form
in both apps. In both screenshots, the solid fills of Sync, the selected
payer and Add expense span y = 455–564, 1313–1422 and 1808–1917 respectively
at x = 162. The visual button height is 40 dp inside a 48 dp target.

Slint uses custom buttons, a device switch, checkboxes, outlined fields and
radio choices. The light colors match this emulator's palette. Compose uses
Material 3 and follows the Android theme. Slint now also requires an explicit
confirmation after selecting a conflict outcome. The change touched one UI
file. Its component definitions and palette grew from 86 to 243 lines while
the full file including tests went from 848 to 827 lines. These counts
describe code organization, not time spent or future maintenance.

Checked selection, custom shares, the decimal keyboard, scrolling and an
offline save in the emulator. The Slint callback test passed, and software
renders at widths of 360, 420 and 800 showed the form without clipping.
The visual differences in the first prototype were largely design choices.
Physical touch, accessibility and full theme adaptation remain untested.

## UI spec applied (v2 screen envelope)

The dark ui-spec was implemented in all three frontends (Slint, Compose,
iced) on top of the v2 `Screen` envelope (structured expense/balance/history
rows, viewer share with direction and approximate flag, pending flags on
history, structured dispute choices). `crates/api` VERSION is 2;
`fixtures/*.json`, `crates/host/tests/presentation.rs`, the JNI envelope
(`android/binding`) and the Slint headless test were migrated together.

Verified by `cargo test --workspace --locked` (15 suites), the JNI binding
test, and scripted emulator click-tests on a disposable AOSP API 33 ARM64 AVD:
Compose driven end-to-end through uiautomator (add/edit/invalid save/sync/
device switch/concurrent-edit dispute/review keep/review delete/editor
delete/activity), Slint driven by color-token-anchored taps with screenshot
verification. Both APKs were also installed on the visible emulator with
existing data intact. Comparison screenshots: `docs/ui-comparison.html`.

Notes: Slint's Android backend exposes no accessibility tree (uiautomator
cannot see it), and its font fallback misses symbol glyphs on the AOSP
subset fonts, so Slint icons are vector paths. iced's font system does not
load macOS system fonts, so the app loads `/System/Library/Fonts/SFNS.ttf`
and aliases sans-serif to `.SF NS`.
