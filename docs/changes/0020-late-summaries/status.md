# 0020 Late summaries: Status

- State: closed. P1 to P9 done; [U15](../../specs/decisions.md#u15) spec audit PASS; whole-change review ACCEPT.
- Scope: [intent](intent.md), [spec](spec.md), [plan](plan.md). The proven rules now live in the contracts: [work time](../../specs/summarizer-runs.md#work-time), [order of runs](../../specs/summarizer-runs.md#when-a-run-starts), [stale wait](../../specs/summarizer-runs.md#stale-wait), [eligible again](../../specs/summarizer-runs.md#eligible-again), [prompt digest](../../specs/summarizer-runs.md#prompt-digest); [work order](../../specs/storage.md#work-order), schema 10 and [idle closure](../../specs/storage.md#tasks); [doctor](../../specs/distribution.md#doctor); [wait notices](../../specs/delivery.md#summary-wait-notices); the [settings](../../specs/settings.md) rows; [U220](../../specs/decisions.md#u220).
- Contract wordings settled at the close: a row stamped during a forward clock jump stays the newest work until later work passes it ([storage](../../specs/storage.md#lifetime-rules) item 7); an eligible-again session is silent in the wait notice (keeps an open episode of the same reason, starts none, ends one of another reason).
- Not done: compressed catch-up, late marks, an old-backlog share, and any repair of rows written late before the fix (they keep the write time as their work time).
- Operation: released as 0.14.0 ([U222](../../specs/decisions.md#u222)); after the installation the temporary `summarizer.daily_calls` 0 pause was removed.
- Next: change 0021 ([U221](../../specs/decisions.md#u221)).
