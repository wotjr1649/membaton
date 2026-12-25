# 0048 Two costs in the daemon: Status

- State: **closed** on 2026-12-25; opened the same day under [U266](../../specs/decisions.md#u266) and [U272](../../specs/decisions.md#u272), after 0047 was closed; see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0 done: the independent [U15](../../specs/decisions.md#u15) spec audit is PASS in its second round (the first was HOLD); after 0046 changed the code it was checked again: PASS.
- P1 and P2 done: a transcript that only grew is judged by its new part; a start continues finished judgments for at most 50 ms; the reason why recent turns were withheld has five codes; the hourly prune no longer rewrites the search index.
- P3 done: two reviews, one on evidence and privacy (ACCEPT, 3 minor), one on time, locks and contracts (first REJECT: the daemon's stop did not wait for a catch-up, so its lock could be free while one still wrote; 4 minor). Everything was corrected, with one race that the reviews asked about, and both are ACCEPT.
- Checks on the final code: `cargo test` passes, `cargo clippy --all-targets` has no warnings, `p5_capacity` ran three times before and after: the slowest hook that overlaps the tick is under the mark of 1.5 s in all three (before, in one of three). The load tests pass; they ran before the last three small corrections, `p5_capacity` after them. One run of the old code met the mark by chance, so a single run proves little.
- Two tests beyond spec 5.5 changed what they expect, as spec 1.1 and 1.6 demand; a review judged both.
- Not run: the breakaway tests and c8, since no start path changed; spec 5.8 (bytes read on the owner's PC, and the codes after 7 days), which follows an approved release.
- Next: T4, the handoff per work ([U273](../../specs/decisions.md#u273)), beginning with change 0049.
