# 0057 Works in order: Status

- State: **open** since 2026-12-27 on the owner's word ([U301](../../specs/decisions.md#u301)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md). [0054](../0054-release-0-23-0/status.md) stays paused beside it for its observation, which goes on with 0.24.0 since the owner's PC was updated on the same day.
- P0 done: the independent [U15](../../specs/decisions.md#u15) audit of the spec, the plan and U301 is **PASS** in its seventh round; all findings are taken. The first round led to a simpler model: turns on record instead of memberships, and an end that follows from the turns instead of a wait.
- P1 done: schema 17, the positions, `work_turn`, the close at `/clear` and the order of runs; review ACCEPT in its fifth round. The order was made anew without anything kept between checks after two rounds; affected tests and Clippy pass.
- P2 done: later content stays, guests, the refusal of `handoff_edit`; review ACCEPT in its fourth round. The spec now says since when a turn is on a work and who was there before.
- P3 done: "done" as a mark, the end when no turn holds it up, the return at a prompt; review ACCEPT in its second round. An end that a prompt undoes is not told there.
- Next: P4.
