# 0077 One set of states for the summarizer's backends: Plan

Follow [process](../../specs/process.md); branch `0077-backend-states`, evidence in ignored `artifacts/0077/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec and plan | One independent audit, PASS in [status](status.md) |
| P1 | Contracts; the tests of [spec 7](spec.md), seen to fail; the reading, the route, the command, the notices | Affected tests and Clippy; review ACCEPT |
| P2 | The whole `cargo test`, `cargo clippy --all-targets` and the load tests once | Pass, then final review ACCEPT; push to main and status closed |

- No paid call. The owner is asked for the release, with [0074](../0074-summarizer-defects-2/status.md), after P2.
