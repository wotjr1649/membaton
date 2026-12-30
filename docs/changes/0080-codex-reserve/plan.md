# 0080 Codex summaries hold at 85 percent: Plan

Follow [process](../../specs/process.md); branch `0080-codex-reserve`, evidence in ignored `artifacts/0080/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec and plan | One independent audit, PASS in [status](status.md) |
| P1 | Contracts; the tests of [spec 8](spec.md), seen to fail; the code | Affected tests and Clippy; review ACCEPT |
| P2 | The whole `cargo test`, `cargo clippy --all-targets` and the load tests once | Pass, then final review ACCEPT; push to main and status closed |

- No paid call and no reading of the owner's account: the shape of the answer is taken from the schema that the installed Codex writes, and played by the tests. The first real reading is after the release, on a PC that lists `codex`, and the status says so.
- The owner is asked for the release of 0079 and 0080 after P2.
