# 0069 Tests of old versions: Plan

Follow [process](../../specs/process.md); branch `0069-old-version-tests`, evidence in ignored `artifacts/0069/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | The times, the list by [spec 2 and 3](spec.md) with the test that stays for each | One independent audit of spec and list, PASS in [status](status.md) |
| P1 | The owner's answer on the list and on support | No answer is no approval |
| P2 | The approved tests deleted or made smaller, with the proof of [spec 4](spec.md) | Affected tests and Clippy; review ACCEPT |
| P3 | The whole `cargo test` and `cargo clippy --all-targets` once; the times again | Pass, then final review ACCEPT of the whole change; only then push to main and status closed |

- Product code does not change, so the load tests and the breakaway tests do not run, unless a helper that they use changes.
