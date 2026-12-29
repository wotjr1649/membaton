# 0071 Three defects of the summarizer: Plan

Follow [process](../../specs/process.md); branch `0071-summarizer-defects`, evidence in ignored `artifacts/0071/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec and plan | One independent audit, PASS in [status](status.md) |
| P1 | The tests of [spec 4](spec.md), seen to fail; the three corrections; the contract | Affected tests and Clippy; review ACCEPT |
| P2 | The whole `cargo test`, `cargo clippy --all-targets` and the load tests once | Pass, then final review ACCEPT of the whole change; only then push to main and status closed |

- No paid call: every test uses the test backend. The owner is asked for a release apart.
