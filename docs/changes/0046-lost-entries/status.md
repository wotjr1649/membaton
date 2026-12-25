# 0046 Lost handoff entries and seven defects: Status

- State: **closed** on 2026-12-25; opened the same day on the owner's word ([U272](../../specs/decisions.md#u272)), after 0045 was closed; see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0 done: the independent [U15](../../specs/decisions.md#u15) spec audit is PASS in its second round (the first was HOLD: 6 major, 8 minor; the 6 minor of the second are taken and checked).
- P1 and P2: built. The first review of the whole change, by two views, was REJECT with one major finding each: turns that close in one millisecond after a clock correction were ordered wrongly, and `memory off` could be confirmed while an earlier session of the same process still served the tools. The spec is amended for both and for the smaller findings; the amendment passed its audit after one round of corrections.
- P3 done: the second review is ACCEPT in both views; its four minor findings are corrected and checked: ACCEPT. On the final code all tests, Clippy without warnings, the breakaway tests and c8 for both hosts pass, and Claude's tool calls bind; the golden files did not change. The load tests passed before the last small round and run again at the release.
- Not run: any paid run, so whether handoffs get better with real models is not shown; `era-check.ps1`, whose first case was corrected; a nested Claude session with real hosts (shown by a test only).
- Next: the release of 0.21.0 as a change of its own.
