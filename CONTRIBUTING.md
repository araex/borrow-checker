# Contributing

## AI-assisted code

Commits that contain AI-assisted code must include an `Assisted-By` trailer
identifying the agent used, e.g.:

```
Assisted-By: Mistral Vibe <vibe@mistral.ai>
```

## Formatting

Run `cargo fmt` before committing. CI fails if the code is not formatted.

## Lints

All issues reported by `cargo clippy` must be resolved before merging.

## Tests

Tests must never read or write real user state (the app-state file, the XDG
data home, the OS keychain). Integration tests point `BORROWCHECKER_CONFIG`
and `XDG_DATA_HOME` at per-test temp directories through the shared `EnvGuard`
(`slint/tests/support/env_guard.rs`, included via `#[path]`; it also makes
the secret store pick the file backend, never a real OS keychain). Unit tests
inside `src/` use explicit temp paths and must not mutate process env — tests
within one binary run in parallel and the path helpers read those variables.
