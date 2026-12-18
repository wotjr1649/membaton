# 0020 Late summaries: Status

- State: P2 next. P1 done (schema 10, work time; review ACCEPT). Spec audit PASS (independent U15 audit, 2026-12-18, after two rounds of fixes). Opened under [U220](../../specs/decisions.md#u220) after [0019](../0019-parser-7-records/status.md) closed.
- Scope: [intent](intent.md), [spec](spec.md), [plan](plan.md). Work time kept apart from write time with schema 10 and work-order readers; recent-first run order; stale sessions (idle past the limit) skipped without a call (lineage still judged); doctor and notice "eligible again"; prompt digest, golden test, one limit source; idle open tasks closed.
- Not done: compressed catch-up, late marks, an old-backlog share, repair of rows already written late.
- Operation: the owner keeps automatic summaries paused (`summarizer.daily_calls` 0) until the fixed build is installed, then removes the setting.
- [U15](../../specs/decisions.md#u15) spec audit: PASS.
- Direction after the 0020 release: change 0021 ([U221](../../specs/decisions.md#u221)); not opened.
- P1 already reads three worktree readers in work order (the new index needs it); the continuation guard and eviction still use `seq` until P2, so P2 must land before any release.
- Next: P2, then each step with an independent review.
