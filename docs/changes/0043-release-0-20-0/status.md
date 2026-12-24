# 0043 Release 0.20.0: Status

- State: open; opened on 2026-12-24 on the owner's word ([U259](../../specs/decisions.md#u259)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0 done: the independent [U15](../../specs/decisions.md#u15) spec audit gave PASS on the first round (one minor finding, corrected before this line; the findings on the notes' draft are taken too).
- P1 done: no direct dependency moved; the API level stays; the version commit `c54b165` sets 0.20.0 in the six files; at it `release.py --check`, `cargo test`, `cargo clippy --all-targets` without warnings, the load tests and c8 for both hosts pass. It, the notes and the whole change were reviewed together: ACCEPT on the first round (two minor findings, corrected).
- P2 under way: the first release build failed in four tests that took the machine's language; nothing was drafted. The setup is corrected (spec item 6) and its commit is built instead.
