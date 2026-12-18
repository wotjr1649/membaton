# 0020 Late summaries: Status

- State: P5 next. P1 to P4 done, each with review ACCEPT.
- Scope: [intent](intent.md), [spec](spec.md), [plan](plan.md). Work time kept apart from write time with schema 10 and work-order readers; recent-first run order; stale sessions (idle past the limit) skipped without a call (lineage still judged); doctor and notice "eligible again"; prompt digest, golden test, one limit source; idle open tasks closed.
- Not done: compressed catch-up, late marks, an old-backlog share, repair of rows already written late.
- Operation: the owner keeps automatic summaries paused (`summarizer.daily_calls` 0) until the fixed build is installed, then removes the setting.
- [U15](../../specs/decisions.md#u15) spec audit: PASS.
- Direction after the 0020 release: change 0021 ([U221](../../specs/decisions.md#u221)); not opened.
- Owed: a test that a late write under an invalid cap counts as an increase (P8); the check timing of a backlog drain (P8); storage wording that a row stamped during a forward clock jump stays the newest work until later work passes it (P9).
- Next: P5, then each step with an independent review.
