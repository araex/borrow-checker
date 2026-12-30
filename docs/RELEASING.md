# Releasing

For maintainers who know the project. Full automation lives in
`.github/workflows/release.yml`; this file is the human runbook.

**What happens on tag push `v*`:** the workflow gates (version consistency via
`scripts/check-release-version.sh`, `cargo test --workspace`, metainfo /
cargo-sources / pin validations), builds the `.flatpak` bundle and the
release APK, and attaches both plus `checksums.txt` to a **draft pre-release**
with auto-generated notes. A human reviews the draft and clicks publish.
Re-runs update a draft's assets; a published release is never touched.

## One-time setup (repo admin)

APK signing. Without it the workflow still runs but attaches an **unsigned**
APK (warning in the log) — Android refuses to install those.

1. Generate the keystore (once, on your machine):
   ```sh
   keytool -genkeypair -v -keystore release.keystore -alias borrowchecker \
     -keyalg RSA -keysize 2048 -validity 10000
   ```
2. **Back up `release.keystore` + passwords offline.** This becomes the Play
   Store upload key if we ever go there; losing it means no updates, ever.
3. Add repo secrets (Settings → Secrets and variables → Actions, or
   `gh secret set`; requires repo admin):
   - `ANDROID_KEYSTORE_BASE64` — `base64 -w0 release.keystore`
   - `ANDROID_STORE_PASSWORD`, `ANDROID_KEY_ALIAS` (`borrowchecker`),
     `ANDROID_KEY_PASSWORD`

The `.flatpak` bundle is intentionally **unsigned** (no PGP key anywhere);
`checksums.txt` (SHA256 of both artifacts) covers download integrity.

## Per release

1. **Release PR** (branch `vibe/release-X.Y.Z`):
   - bump `version` in **all** workspace crates (`core`, `slint`, `storage`,
     `storage-json`, `storage-git`) — `cargo check` refreshes `Cargo.lock`
   - metainfo: add `<release version="X.Y.Z" date="YYYY-MM-DD">` as the
     **first** entry in `<releases>`
   - `android/app/build.gradle`: `versionName "X.Y.Z"` **and** bump
     `versionCode` (integer, must always increase)
   - merge.
2. **Tag the merge commit** (annotated, like `v0.99.0`/`v0.99.1`):
   ```sh
   git tag -a vX.Y.Z -m "BorrowChecker X.Y.Z" && git push origin vX.Y.Z
   ```
   The workflow runs. Download the draft's artifacts and test them.
3. **Post-tag pin PR**: `./scripts/flatpak-update-source.sh vX.Y.Z`, commit,
   PR, merge. The tag only exists after step 2, so the pin cannot be part of
   the release PR (CI's pin-exists check would fail on it). This keeps
   `main`'s manifest deploy-ready for the eventual Flathub submission.
4. **Publish**: edit the draft notes (keep the auto-generated list; the
   pre-1.0 backup warning is already appended by the workflow — keep it),
   then click publish. Keep the **pre-release** flag until 1.0.

## Flathub exit

Submit to Flathub when the maintainers judge the app generally stable and
maintained — a judgment call, not a checklist (see `flathub/README.md`'s
deploy runbook). Until then, GitHub pre-releases are the distribution
channel.
