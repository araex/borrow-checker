# PoC evidence and caveats

Background for the [UI spec](../ui.md). The PoC branch `poc/ui-spec-v2` at
commit `11bab81` is the reference build; its `docs/ui-shots/` and
`docs/ui-comparison.html` are the screenshots.

> **Historical note:** this is historical PoC evidence. The artifacts it
> references — `docs/ui-shots/` and `docs/ui-comparison.html` — and the
> Compose/iced test runs belong to retired PoC branches and are **not
> present in this workspace**; kept for reference only. (The
> [UI spec](../ui.md) link above is still valid.)

## What was tested

- Slint, Compose and iced showing the same screen data on Android 13 emulators,
  plus Slint/iced window captures on macOS.
- Scripted click-throughs on a spare AVD: add/edit/invalid save, sync, device
  switch, conflicting edits, review keep/delete, delete, activity. No crashes.
- Rust and JNI test suites green at `11bab81`.

## Caveats

- The Slint and Compose conflict-review screenshots are pixel-identical in the
  app area even though the code differs (`magick compare -metric AE` → 0).
  Treat them as one render; recapture each app separately before relying on
  the pair.
- Not tested: real touchscreen, rotation, saves interrupted mid-flight,
  screen readers on the shipping frontend (Slint on Android has no
  accessibility tree — upstream gap), Linux packaging.
- Repro gotchas (not product facts): clear a poisoned cargo index cache with
  `rm -rf ~/.cargo/registry/index/*/.cache`; Slint on Android shows font
  glyphs as tofu, so icons must be vector paths; iced on macOS does not load
  system fonts by itself — load a font file explicitly; capturing macOS windows
  needs Screen Recording permission.
