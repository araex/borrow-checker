# BorrowChecker PoC handoff

Start Codex in `/Users/araex/dev/borrow-checker-poc` in Herdr. Use this prompt.

> Read HANDOFF.md and use $vibe-orchestrator to start the agreed PoC. Define the Rust contracts and fixtures first, then coordinate the five Vibe workers. Integrate, test and review their work. Leave everything uncommitted.

## Starting state

- Local branch `poc/rewrite-native` starts at `origin/rewrite` (`c32d799`), a separate docs-only history. Check `pwd` and `git status -sb` before writing.
- Preserve the uncommitted corrections in [technology-decisions.md](docs/technology-decisions.md) from `7c873e1`, the new [PoC plan](docs/poc.md) and this file. No implementation or workers exist yet.
- Leave the original `borrow-checker` checkout on `poc/architecture` alone. No commits or pushes to the project. Test Git commits belong in disposable fixture repositories only.

## What the experiment should answer

Can five people implement against shared interfaces independently? Can we swap storage or UI without changing business logic? Is maintaining two native UIs worth the extra work?

| Strategy | Desktop on this Mac | Android API 33 |
|---|---|---|
| P1 | Slint | Same Slint UI |
| P4 | iced | Kotlin + Jetpack Compose |

Compare P1 and P4 with one shared Rust core. P2 (Tauri + Svelte) is a fallback. Linux and Flatpak checks come later. Use FOSS dependencies, avoid proprietary services and keep builds reproducible. Ignore the demo deadline.

## Scope for every UI

Use a preconfigured group, identities and ledger. Support expense creation, editing and deletion, fixed and ratio splits, balances, history, manual sync and explicit conflict resolution.

Skip the CLI, HTTP server, onboarding, settings, QR, SSH, currency conversion and settlement optimization. The broader product spec covers more than this experiment.

## First steps for Codex

1. Read the [architecture](docs/architecture.md), [domain types](docs/spec/domain-model.md), [events](docs/spec/events.md), [accounting](docs/spec/accounting.md) and [history](docs/spec/history.md). The technology matrix lists candidates. The choices above govern this trial.
2. Check Rust, Cargo, the JDK, Android SDK and Vibe. Previous checks found Rust 1.95 under `~/.rustup/toolchains/stable-aarch64-apple-darwin/bin`, Homebrew OpenJDK 21 and Android NDK 29. Cargo shims were broken. The Android platform and emulator were missing. Recheck before installing anything. Keep desktop work moving if Android is blocked.
3. Create a Cargo workspace. Own the shared manifests, lockfiles, contracts, fixtures, host wiring, Kotlin binding boundary and integration tests. Give workers buildable entry points and example replies so they can start independently.
4. Define commands, queries, results, errors, effect completions and storage traits in Rust first. Keep public types independent of Crux and UI frameworks. Provide a versioned serialized form with exact money and ratios, shared examples and a Kotlin round-trip test. Use native Rust calls for Slint and iced.
5. Write frontend-independent Rust acceptance tests before handing off implementation. Keep contract changes centralized and track where coordination was needed.

## Parallel work

Use the installed user skill at `~/.codex/skills/vibe-orchestrator/SKILL.md`.
Codex orchestrates and performs final review. Delegate only to Mistral Vibe.
Probe available models and effort first. Use separate named Herdr panes in a worker tab, preserving focus. Herdr 0.9.5 needed `pane run` for Vibe. Keep shell access and nested delegation disabled for workers. Codex runs builds and tests.

| Worker | Suggested owned path | Assignment |
|---|---|---|
| Core | `crates/core/` | Try Crux for commands, effects, validation, balances and conflict decisions. |
| Storage | `crates/storage/` | In-memory and Git adapters, offline saves, restart and sync. |
| Slint | `ui/slint/` | One UI for both platforms. |
| Compose | `ui/compose/` | Android UI using the shared Kotlin binding. |
| iced | `ui/iced/` | Native desktop UI. |

Use Large 4 high for core and storage, Flash high for UIs if available. Give each worker the same fixtures, scope and explicit file ownership. Ask them to report interface gaps instead of editing shared contracts.

Evaluate Crux and event sourcing separately. Try an append-only log with one file per event UUID and explicit predecessor IDs. Use two local clones and a temporary bare remote. Storage exchanges versions. The core decides whether they conflict.

## Acceptance checks

1. Offline, Ana pays CHF 12 split equally with Bo. Expect +6 and −6, one expense history entry and one pending change. Restart Git storage, then sync twice. Expect no pending work or duplicates.
2. From that shared version, edit to CHF 15 and CHF 18 on separate devices offline. Sync in either order. Preserve both versions and withhold disputed ledger balances. Reject a resolution if the reviewed versions changed.
3. Choose CHF 18. Both devices converge to +9 and −9. Count the expense once and link the decision to both edits. Delete it and verify zero balances and complete history through another UI.
4. Check mixed splits (CHF 100, fixed 20, then halves of the remainder gives 20/40/40), exact thirds and failed saves. Failed saves must leave data and history unchanged.
5. Run the same applicable checks on both adapters. Transfer data between them and compare IDs, history, conflicts and balances. Only durable storage must survive a restart.

## Finish

Add one comparable UI change, such as displaying pending sync status. Record files touched, duplicated rules, agent iterations and contract changes. Compare P1 against the combined P4 effort.

Deliver runnable code, exact build and test commands, and a short findings document. Report measured startup, artifact sizes and platform results where available. Mark untested paths clearly. Recommend what to keep, what to change and whether Crux helped. Leave the decision to commit any PoC code to the user.
