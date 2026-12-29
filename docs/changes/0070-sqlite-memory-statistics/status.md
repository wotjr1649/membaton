# 0070 SQLite without memory statistics: Status

- State: open. Opened on 2026-12-30 on the owner's word ([U334](../../specs/decisions.md#u334)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: spec audit **PASS** at e58e3da ([U15](../../specs/decisions.md#u15)); its two P3, how the times are compared and what the line in storage says, are corrected. A trial build outside the repository showed the effect before the change was opened; its numbers are private evidence.
- P1: the test failed without the option and passes with it, without `cargo clean`; Clippy has no warning; the release build holds the option. The tests of `tests/suite/db.rs` take about a fifth of the time that they take without it, in both of two turns, so by [spec 5](spec.md) the change stays. Review under way.
- Next: P2.
