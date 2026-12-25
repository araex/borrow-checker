# Native UI comparison

Can two independent frontends stay thin enough to justify maintaining both?
Compare [P1 and P4](technology-decisions.md) with the same [Rust core](architecture.md).
Leave the web stack as a fallback. The demo deadline does not drive this comparison.

| Strategy | Desktop on this Mac | Android API 33 |
|---|---|---|
| P1, shared UI | Slint | Same Slint UI |
| P4, separate UIs | iced | Kotlin and Jetpack Compose |

Run desktop builds natively on macOS. Linux remains a product target.
Check Linux rendering, input and Flatpak packaging separately before shipping.

## One shared exercise

1. Open a sample trip offline. Ana pays CHF 12 for herself and Bo. Check +6 and −6.
2. Restart with Git storage. Edit the expense independently on two devices.
3. Sync, inspect both versions, resolve the dispute and sync again.
4. Delete the expense. Verify zero balances and the full history from another UI.

Use Rust integration tests to run the exercise through the application API
without a UI. Share the contracts, fixtures and expected results with all three
frontends. Run the same storage tests against Git and memory, with restart
tests on durable storage.

Try Crux for effects and an event log for history as separate experiments.

## How to decide

Compare the effort to build each strategy, including bindings and packaging.
Then add one shared change, such as showing pending sync status. Count the
places each strategy needs to change and record any duplicated business rules.

Report actual builds, launch times, artifact sizes and integration problems per
target. Mark untested platforms explicitly. A desktop-only run can compare the
UI frameworks but cannot settle the cost of sharing a UI across platforms.
