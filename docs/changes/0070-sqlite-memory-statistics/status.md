# 0070 SQLite without memory statistics: Status

- State: **closed** on 2026-12-30, final review ACCEPT. Opened on 2026-12-30 on the owner's word ([U334](../../specs/decisions.md#u334)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: spec audit **PASS** at e58e3da ([U15](../../specs/decisions.md#u15)); its two P3, how the times are compared and what the line in storage says, are corrected. A trial build outside the repository showed the effect before the change was opened; its numbers are private evidence.
- P1: the test failed without the option and passes with it, without `cargo clean`; the release build holds the option. The tests of `tests/suite/db.rs` take about a fifth of the time that they take without it, in both of two turns, so by [spec 5](spec.md) the change stays. Review **ACCEPT** at 0bf9d58; its P3 on the line in storage is corrected.
- P2: the whole `cargo test`, Clippy and the load tests passed once. The large test binary took about a quarter less time than in the shorter of the two runs of [0069](../0069-old-version-tests/status.md), whose tests are nearly the same; one run each, with other work on the computer.
- Not released: an installed MemBaton has the option only from the next release on, which is asked for apart.
- Next: the owner chooses what comes next. The usage count of 0059 is not due yet.
