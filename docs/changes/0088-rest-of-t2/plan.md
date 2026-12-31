# 0088 The rest of T2: Plan

Follow [process](../../specs/process.md); branch `0088-rest-of-t2`, evidence in ignored `artifacts/0088/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | [Spec](spec.md) | Independent audit PASS in [status](status.md); no product code before |
| P1 | Copies in other words (spec 1) with the cases to build with; the sealed cases (spec 4) written and checked beside it by others | Step review ACCEPT, then the sealed cases run once |
| P2 | Search words required in the schema (spec 2), `show` (spec 3), verdicts (spec 6) | Reviewed with P1 |
| P3 | The harness of E1 (spec 5), run with fakes | Review ACCEPT; then the owner is asked for the run |
| P4 | The run of E1 and its result to the owner | Spec 5 |
| P5 | Contracts (spec 7), the whole `cargo test`, clippy and the load tests, close | Final review ACCEPT; push to main |

P1, P2 and P3 do not wait for each other. When the owner does not approve the run of E1, the rest closes without it and T2 stays open for it.
