# 0038 Messages typed while the agent works: Status

- State: open; opened on 2026-12-23 on the owner's word (this defect before stage T2, with its own release); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the cause is confirmed on both hosts with test sessions. The owner ruled ([U252](../../specs/decisions.md#u252)): fixed first, published as 0.18.2 without another question once its checks and review pass, and installed after a backup.
- P0: independent [U15](../../specs/decisions.md#u15) audit PASS on 2026-12-23 in two rounds (`artifacts/0038/audit-1.md`, `audit-2.md`; nothing major). The first found a smaller design, which was taken: the identity keeps its format and a further message is told by its text. The minor findings of both rounds are applied.
- P1 done: spec 1 to 7 are built, with failing tests seen first on the old code; `cargo test` and `cargo clippy --all-targets` without warnings pass; the independent step review gave ACCEPT on the first round (three minor findings, corrected; the two changes it said no test would catch now fail one test each).
- Next: P2.
