# 0021 Request blob: Status

- State: open (P2, release). Opened 2026-12-19 under [U223](../../specs/decisions.md#u223) and [U224](../../specs/decisions.md#u224). Scope: [intent](intent.md), [spec](spec.md), [plan](plan.md).
- Plan review before the spec: REVISE, one owner ruling (sessionId not compared, U224) and corrections applied in the spec.
- Operation: the owner's local settings hold `summarizer.skip_after` 30d since 2026-12-19 so blocked sessions are not skipped; remove it after the 0.14.1 installation.
- Release: 0.14.1 approved by the owner on condition of the whole-change review ACCEPT and passing checks.
- P0: independent [U15](../../specs/decisions.md#u15) spec audit PASS after one HOLD (hashing boundary stated).
- P1: red then green; `cargo test` and Clippy clean; whole-change review ACCEPT (`artifacts/0021/whole-review.md`).
- Next: P2, release 0.14.1, update, doctor, remove the temporary local key.
