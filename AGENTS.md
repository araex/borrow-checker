# AGENTS.md

Instructions for coding agents working in this repository.

## All work goes through pull requests

`main` is branch-protected: direct pushes and force-pushes to `main` are
rejected for everyone, admins included. Everything reaches `main` via a PR.

1. **Branch** from the latest `origin/main` (`git fetch origin` first). Use a
   descriptive branch name, e.g. `vibe/<short-topic>`.
2. **Commit and push** the branch with a clear commit message.
3. **Open a PR** against `main` using the `gh` CLI (requires auth:
   `gh auth status`):
   `gh pr create --base main --title "<title>" --body "<body>"`
4. **Get the CI state** of the PR. On PRs, CI runs the `linux` and `flatpak`
   jobs (`.github/workflows/ci.yml`); `macos` and `android` are push-only
   (android builds the APK without an emulator run). Wait with the repo
   script — it fails fast on the first red check:
   `scripts/wait-for-ci.sh <pr-number>`
   Raw alternative: `gh pr checks <pr-number>` (add `--watch` to block until
   all checks finish; it does not fail fast).
5. **Merge only when every check is green**:
   `gh pr merge <pr-number> --merge`
   - No reviews are required — trusted contributors may merge their own PRs.
   - Repo convention is merge commits (`--merge`), not squash or rebase.
   - When reporting, quote the `gh pr checks` output as proof of green.
6. **If any check is red, do not merge.** Fix and push (CI re-runs), or report
   the failure and stop. If `main` itself is red, say so explicitly —
   pre-existing breakage on `main` is not a green light.
