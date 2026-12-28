---
name: pr-ui-screenshots
description: Capture deterministic Before/After PNGs for visual UI pull requests and attach them directly to the PR. Use when a UI change alters appearance or visual PR evidence is needed.
---

# PR UI screenshots

Use one labeled Before/After pair per affected screen. Keep captions short;
captions and image attachments do not count toward the PR description's
three-line prose limit.

## Capture

Run from the repository root.

1. Choose a fixture from `slint/tests/fixtures/`. Use the same fixture, window
   size, `SLINT_SCALE_FACTOR`, and renderer for both images.
2. Capture the base in this worktree before making UI edits. An older base
   worktree must also contain the capture example and its dev-dependency:

   ```sh
   .agents/skills/pr-ui-screenshots/scripts/pr-shots.sh capture home.json before-home
   ```

3. After the UI change, capture the same fixture with a different name:

   ```sh
   .agents/skills/pr-ui-screenshots/scripts/pr-shots.sh capture home.json after-home
   ```

4. Inspect both PNGs visually before uploading. Repeat a capture with a fresh
   name if it looks wrong.

The helper runs the desktop `capture_fixture` example in process through Slint's
`Window::take_snapshot()`. It defaults to `SLINT_SCALE_FACTOR=1`, needs no Screen
Recording permission, and writes only to ignored `build/pr-shots/`. Never commit
PR PNGs or put them in tracked screenshot directories.

## Attach

Check both images for sensitive data; public-repo attachments are readable
without authentication. Then update the authorized PR:

```sh
.agents/skills/pr-ui-screenshots/scripts/pr-shots.sh attach <pr> \
  build/pr-shots/before-home.png build/pr-shots/after-home.png \
  "Home balance header is dark" "Home balance header is red for verification"
```

This prepends each visible caption immediately above its image and preserves the
existing body below them. It uses `gh pr edit --body-file --attach` to upload
and rewrite the local image references. Only ignored PNGs under
`build/pr-shots/` can be attached; the helper also refuses missing, empty, and
tracked images. Do not use a third-party image host while direct upload is
available.
