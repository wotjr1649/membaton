# 0033 Small defects: Plan

Follow [process](../../specs/process.md). Evidence in ignored `artifacts/0033/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | This intent, spec and plan | An independent [U15](../../specs/decisions.md#u15) audit PASS, recorded in [status](status.md) |
| P1 | Spec 1 to 5 in one step: the failing tests, the code, the contracts and the README | `cargo test`, Clippy and the harness self-check pass; independent review ACCEPT |
| P2 | The load tests, the breakaway tests and c8 for both hosts, from a job that allows breakaway | All pass on the reviewed commit |
| P3 | Close: status, push to main | Clean tree |

P1 is the only step, so its full run is also the run after integration, unless the review changes code after it.
