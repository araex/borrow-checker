# BorrowChecker — Specification

This spec defines the **desired behavior** of a future re-implementation of BorrowChecker,
an app for sharing expenses within a group of people. It is written so that the
implementation can be rebuilt from this document alone.

It specifies **behavior and data only**. Platform specifics (Android/iOS, QR scanner
hardware), SSH-key plumbing internals, and visual design are out of scope.

## Reading order

1. [glossary.md](glossary.md) — the vocabulary, each term defined once
2. [domain-model.md](domain-model.md) — the data structures
3. [events.md](events.md) — the event/effect model: domain events in, effects out
4. [user-flows.md](user-flows.md) — the nine user flows, step by step
5. [features.md](features.md) — cross-cutting features and the backend interface

## Open decisions

Decisions that are deliberately **not yet made**. Both options are on the table; the
implementation picks one later.

### OD-1: Event-sourced log vs. direct state

- **Option A — event-sourced:** the backend stores an append-only log of domain events;
  all state (group, entities, ledgers, expenses, settlements) is derived by folding the
  log. Audit, undo, and multi-device sync come naturally; needs a one-time migration of
  existing data.
- **Option B — direct state:** state is stored directly (as today); events are emitted
  alongside each change as a vocabulary for the event/effect architecture, not as the
  source of truth.

The event/effect model in [events.md](events.md) is framework-neutral and works with
either option (e.g. a Crux-style core, or any other framework).

## Working documents

Notes used while writing this spec live in [working/](working/) and are **not** part of
the final spec — see [working/divergences.md](working/divergences.md) for where the
desired behavior diverges from the current app.
