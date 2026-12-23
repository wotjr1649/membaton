# 0036 The user's words and Claude's new records: Plan

Follow [process](../../specs/process.md). Evidence in ignored `artifacts/0036/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | This intent, spec and plan, the owner's rulings | An independent [U15](../../specs/decisions.md#u15) audit PASS, recorded in [status](status.md) |
| P1 | Spec 1 to 3 and doctor's part of 6 (the unit and the sentence), with their tests and contracts | Tests and Clippy; independent review ACCEPT |
| P2 | Spec 4 and 5 and the tool text of 6, with their tests, contracts and the measurement of 5 | Tests and Clippy; independent review ACCEPT |
| P3 | Spec 8: decisions, evaluation, the three sentences | Links resolve; reviewed with the whole change |
| P4 | The final tree: full tests, Clippy, the load tests once; review of the whole change | `cargo test` and `cargo clippy --all-targets` without warnings; load tests pass; ACCEPT |
| P5 | Close: status, push to main, the question of a patch release | Clean tree |

P1 comes first because it closes the memory-off gap. P3 touches no code and can be written while P1 or P2 is built.
