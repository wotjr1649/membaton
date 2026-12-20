# 0023 Limits and checks: Status

- State: open on 2026-12-20 under [U223](../../specs/decisions.md#u223), [U224](../../specs/decisions.md#u224), [U225](../../specs/decisions.md#u225) and [U227](../../specs/decisions.md#u227). See the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the rulings are recorded in U227; plan review ACCEPT after one REVISE round (step order of the time-of-day test and the merge, the scale bound kept in the default run, codex kept apart, wait episodes kept while paused, host-check isolation accepting local setup errors); the owner approved the plan; process and AGENTS.md carry the U227 checks. Independent [U15](../../specs/decisions.md#u15) spec audit PASS after one HOLD (the leftover guard behind a malformed parent, no pending from the cursor-only stand-in while paused, old hourly retries and episodes of removed reasons).
- Next: P1a, the clock of the time-of-day test.
- Open in implementation: the host-check isolation of section 8 (proved by a synthetic run in P2) and whether `eval` merges (implementer evidence in P1).
