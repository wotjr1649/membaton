# 0074 Seven more defects of the summarizer: Plan

Follow [process](../../specs/process.md); branch `0074-summarizer-defects`, evidence in ignored `artifacts/0074/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec and plan | One independent audit, PASS in [status](status.md) |
| P1 | The tests of [spec 8](spec.md), seen to fail; the seven corrections; the contracts | Affected tests and Clippy; review ACCEPT |
| P2 | The whole `cargo test`, `cargo clippy --all-targets` and the load tests once | Pass, then final review ACCEPT of the whole change; only then push to main and status closed |

- No paid call: every test uses a test backend. The owner is asked for a release apart.
