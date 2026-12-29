# 0070 SQLite without memory statistics: Plan

Follow [process](../../specs/process.md); branch `0070-sqlite-memory-statistics`, evidence in ignored `artifacts/0070/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec and plan | One independent audit, PASS in [status](status.md) |
| P1 | The test of [spec 4.1](spec.md), seen to fail; then the option and the line in storage | The tests of `db` and Clippy; the release exe looked at; review ACCEPT |
| P2 | The whole `cargo test`, `cargo clippy --all-targets` and the load tests once; the times | Pass, then final review ACCEPT of the whole change; only then push to main and status closed |

- The change goes to main without a release; the owner is asked for one apart.
