# Flathub packaging for BorrowChecker

Everything needed for a Flathub submission lives in this directory and is kept
in sync by CI. **Nothing is submitted yet** — the storage layer may still
change, so the app ID's on-disk data (`~/.var/app/io.github.araex.BorrowChecker`)
gets no stability promises.

| File | Purpose |
|---|---|
| `io.github.araex.BorrowChecker.yml` | flatpak-builder manifest (git source pinned to a tag/commit) |
| `io.github.araex.BorrowChecker.metainfo.xml` | AppStream metadata (installed into the flatpak from the app source) |
| `io.github.araex.BorrowChecker.desktop` | desktop entry (installed from the app source) |
| `icons/` | SVG + PNG 128/256/512 (receipt-splitting crab, font-free) |
| `cargo-sources.json` | vendored crates for the offline build (generated, see below) |
| `screenshots/` | store screenshots, referenced by raw.githubusercontent URLs in the metainfo |

## Layout when deployed

A Flathub submission repo `flathub/io.github.araex.BorrowChecker` needs only:

```
io.github.araex.BorrowChecker.yml      # copied from here, verbatim
cargo-sources.json                     # copied from here, verbatim
```

The manifest's module sources point at the **app repo's git tag/commit**, and the
desktop file, metainfo, icons and screenshots are installed from `flathub/…`
inside that checkout — so they never need duplicating in the submission repo.

## Local build & test (no release)

```sh
./scripts/build-flatpak.sh                 # file:// build of the committed tree, --user install
flatpak run io.github.araex.BorrowChecker  # run it
./scripts/capture-flatpak-screenshots.sh   # refresh screenshots/ (needs a display)
```

`build-flatpak.sh` clones via `file://`, so it only sees **committed** changes —
commit before building.

## Keeping things fresh

- `scripts/flatpak-update-source.sh` — re-pin the manifest's git source
  (accepts a commit SHA or a tag name; run before every deploy). At release
  time this is the post-tag pin PR — see [docs/RELEASING.md](../docs/RELEASING.md).
- `cargo-sources.json` — regenerate with:
  ```sh
  curl -fsSL <pinned flatpak-cargo-generator.py URL> -o /tmp/fcg.py   # see ci.yml for the pinned URL
  python3 /tmp/fcg.py Cargo.lock -o flathub/cargo-sources.json
  ```
  CI fails when `Cargo.lock` changes without regenerating it.
- The metainfo `<releases>` version must equal `slint/Cargo.toml`'s version —
  CI checks this too.
- `appstreamcli validate` and `desktop-file-validate` run in CI.

## Deploy runbook (when the storage layer is stable)

1. Merge everything to `main`; push. Screenshots are referenced from
   `raw.githubusercontent.com/araex/borrow-checker/main/flathub/screenshots/…`,
   so they must exist on `main`.
2. `./scripts/flatpak-update-source.sh` (or set a `tag: vX.Y.Z`), commit, push.
3. Create repo `flathub/io.github.araex.BorrowChecker` (or use the Flathub bot),
   copy the manifest + `cargo-sources.json` to its root.
4. Open the submission PR on flathub; the build bot builds from the pinned
   commit. Answer review, then the app appears on Flathub.
5. Runtime updates: bump `runtime-version` (e.g. 26.08 → next) and rebuild via
   the usual flathub PR flow.
