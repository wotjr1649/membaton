# 0079 The vendors' own spend limits: Plan

Follow [process](../../specs/process.md); branch `0079-vendor-limits`, evidence in ignored `artifacts/0079/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec and plan | One independent audit, PASS in [status](status.md) |
| P1 | Contracts; the tests of [spec 6](spec.md), seen to fail; the code | Affected tests and Clippy; review ACCEPT |
| P2 | The whole `cargo test`, `cargo clippy --all-targets` and the load tests once | Pass, then final review ACCEPT; push to main and status closed |

- No paid call: the vendors' answers are taken from their pages and played by the tests. Whether a real account answers so is not seen, and the status says it.
- The owner is asked for the release with the hold of Codex, the next change.
