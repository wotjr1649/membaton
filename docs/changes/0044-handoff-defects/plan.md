# 0044 Handoff defects: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`; evidence in ignored `artifacts/0044/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | The spec and U263 to U268 | Independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product code |
| P1 | Spec 1, 2 and 5 with their contracts | Tests seen failing first; affected tests |
| P2 | Spec 3, 4, 6, 7 and 8 with their contracts | The same |
| P3 | Spec 9: all tests, Clippy, the load tests, the breakaway tests and c8, one review of the whole change, then the paid runs of [U265](../../specs/decisions.md#u265) | ACCEPT and the marks; then pushed and closed |
