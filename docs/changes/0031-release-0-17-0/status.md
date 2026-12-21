# 0031 Release 0.17.0: Status

- State: open at P2; opened 2026-12-22 after the owner chose to prepare a release ([U237](../../specs/decisions.md#u237)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the owner approved the plan on 2026-12-22 (dependencies updated before the release, the API level checked, version 0.17.0) and approved host-check p8 on Codex before the release.
- P0: independent [U15](../../specs/decisions.md#u15) spec audit PASS on the second round (the first asked for the observed versions kept in private evidence, the start-path checks for any dependency that reaches them, and p8's three passes as its gate).
- P1 done (direct pins current with a full lock update, no code forced; API level raised for the handoff document shapes; no update reaches the start paths; tests, clippy and load tests pass). Step review ACCEPT on the second round (the first asked for every changed package's notes read and the rmcp changes told apart by direction).
