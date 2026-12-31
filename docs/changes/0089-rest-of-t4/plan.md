# 0089 The rest of T4: Plan

Follow [process](../../specs/process.md); branch `0089-rest-of-t4`, evidence in ignored `artifacts/0089/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | [Spec](spec.md) | Independent audit PASS in [status](status.md); no product code before |
| P1 | Schema 21 with its tests (spec 1, 7.1 to 7.4), the tests of the older steps kept whole at schema 20 (1.3) and the load tests' speed (6) | Step review ACCEPT |
| P2 | Tools, command line and the code that goes (2 to 4, 7.5 to 7.7) | Step review ACCEPT |
| P3 | Contracts (8), the whole `cargo test`, clippy, the load tests | Final review ACCEPT; push to main |
| P4 | The harness of E11 on today's build, run with a stand-in; the owner is asked; the run | Spec 5 |

P4 needs the finished build and may end after the push.
