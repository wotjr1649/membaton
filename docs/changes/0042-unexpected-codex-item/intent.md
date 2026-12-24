# 0042 One unexpected Codex item: Intent

## Problem

- When a Codex answer holds an item of a kind MemBaton does not allow, the [codex backend](../../specs/summarizer-backends.md#backends) takes it for a setup error, which [stops the backend](../../specs/summarizer-runs.md#limits-setup-errors-and-notices) until a person runs `membaton summarizer test` or edits the settings. The owner's summarizer stopped this way after a single item and stayed stopped for hours, although the next call would have worked.
- The kind of the item is recorded nowhere, so its cause cannot be found afterwards.

## Outcome

- One such answer costs only its own summary a retry; only repeated ones stop the backend, as before. The kind of the item is in the log.
- It is released with [0041](../0041-summarizer-items/status.md) as 0.20.0 ([U259](../../specs/decisions.md#u259)).

## Out of scope

- Allowing more kinds of items, and the other setup errors.
