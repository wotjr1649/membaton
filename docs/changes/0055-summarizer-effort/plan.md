# 0055 Effort and structure of the summarizer: Plan

Follow [process](../../specs/process.md). Cases, raw runs, readings and logs stay in ignored `artifacts/0055/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan; ledger path of the harness; scripts for the runs, the blind list and the count; stub runs | Independent audit PASS in [status](status.md); the owner's word on the test login and the control arm |
| P1 | The 150 runs, two readings, the count by spec 2 | Report to the owner, who decides by spec 3 |
| P2 | Spec 5 and 6; the default, tests first; contracts | Second audit PASS; review ACCEPT; affected tests and Clippy |
| P3 | E10 by spec 6 on that build | Declared first; two readers where the marks ask for them; a miss goes to the owner |
| P3b | Spec 7: the refusal, tests first, contract; then E10 again on that build | Audit of spec 7 PASS; review ACCEPT before the run; else as P3 |
| P4 | `cargo test` whole, the load tests and Clippy, once; push | Review of the whole change ACCEPT; closed; the release is asked for apart |
