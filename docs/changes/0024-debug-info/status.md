# 0024 Debug info: Status

- State: closed on 2026-12-20. Opened under [U228](../../specs/decisions.md#u228); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the owner approved the plan on measurements taken with an environment override during 0023's close; independent [U15](../../specs/decisions.md#u15) spec audit PASS on the first round.
- P1: `[profile.dev] debug = "line-tables-only"` with the process text. Back-to-back measurements in fresh target folders showed a cold test build and both incremental rebuilds about half as long; the full suite gave the same names and results, Clippy was clean and the breakaway runner passed. Step and whole-change review ACCEPT on the first round.
- Unverified: run-time equality is supported only by single runs on a loaded machine, not by repeated paired runs.
- Next: none open.
