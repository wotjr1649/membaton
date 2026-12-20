# 0023 Limits and checks: Intent

## Problem

0022 left the summarizer with limits and state that no longer earn their cost, and left the checks slower than the regressions they catch need.

- The daily call cap, its per-day accounting, the hourly per-session guard, the unused open-turn cap and the four-setting circuit breaker add settings, notices, doctor lines and tests for protection the turn digest made unnecessary: a call now follows a closed turn, and an empty `summarizer.backends` already stops every call ([U225](../../specs/decisions.md#u225), [U227](../../specs/decisions.md#u227)).
- Session state keeps columns and wait-notice bookkeeping that no current path needs ([U223](../../specs/decisions.md#u223)).
- An empty `summarizer.backends` today also deletes turns, identity marks and pending work already held, so pausing loses data.
- One backlog test depends on the time of day: it failed on a real-clock run near the UTC day boundary. One uninstall test is flaky ([U224](../../specs/decisions.md#u224)).
- A full verification run costs the owner and each review round far more time than the regressions it catches justify. Many integration test binaries, a few multi-minute tests, repeated full runs per review round and test homes left in the temp folder all add to it.

## Outcome

- Schema 12 drops the session columns and the index no current path needs; wait notices carry one id and no day.
- `daily_calls`, its accounting, `open_turn_cap_percent`, `session_calls_per_hour` and the four breaker settings are gone. Emptying `summarizer.backends` pauses: nothing new is captured, work already held waits. A leftover `daily_calls` of 0 or an invalid value keeps calls stopped and says how to fix it. The breaker opens after three consecutive reached transient failures for a fixed 15 minutes.
- The `due()` memoization item of U224 is retired as obsolete, with evidence. The uninstall test no longer flakes. The time-of-day backlog test keeps its surviving guarantees under a controlled clock.
- The same regression detection costs less: integration tests merged into a few binaries, the slow tests accelerated without lowering a limit or an assertion, duplicate and obsolete tests merged or deleted against a ledger, test homes removed on exit and swept when a run was killed, and the U227 checks policy in [process](../../specs/process.md#checks).

## Boundaries

- No new product feature, no change to what a checkpoint says, no release without the owner's word.
- No limit lowered, no `#[ignore]` added, no assertion removed to gain speed. A deleted test names the removed contract or the surviving test that keeps its assertion.
- The start-path modules (`src/ensure.rs`, `src/hookcli.rs`, `src/relay.rs`, `src/setup.rs`, `src/upgrade.rs`) stay untouched, so the breakaway tests and host-check c8 are not triggered by this change unless a section says so.
- Legacy sessions, the `legacy` flag and `summary_item` stay for the change that removes legacy work.
- Measured times and counts stay in the ignored `artifacts/0023/`.
