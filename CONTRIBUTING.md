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
