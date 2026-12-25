# 0050 A key for each work: Status

- State: **closed** on 2026-12-25; opened the same day under [U273](../../specs/decisions.md#u273), after 0.22.0 was released; see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0 done: the independent [U15](../../specs/decisions.md#u15) spec audit is PASS in its second round (the first was HOLD: 1 major, 6 minor), and again after 0048 changed the code.
- P1 and P2 done: schema 16 with its step, its indexes and the reads and writes by work. Spec 3 was amended on the way: as first written, one new index drew other statements to it when statistics were taken on an empty table, and a load test failed; the condition `seq > 0`, true of every row, keeps them off.
- P3 done: two reviews, one on the step alone (ACCEPT, 4 minor), one on everything after it (ACCEPT, 4 minor); all eight are corrected and confirmed. The step was stopped before each of its statements, killed at chance moments, and run from every older schema: no row was lost or changed. An executable of schema 15 refuses the new database and leaves its bytes as they were.
- Checks on the final code: `cargo test` passes, `cargo clippy --all-targets` has no warnings, the load tests pass. In a run before that one load test missed its limit of a second while other programs were running; alone it takes a fifth of it, as before the change.
- Not run: the breakaway tests and c8, since no start path changed; the updater with a real older installation, which the release will show.
- Not released: it goes out with 0051, unless the owner decides otherwise.
- Next: 0051, several works in one worktree.
