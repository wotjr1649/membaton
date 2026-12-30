# 0076 Whether the rule extraction does harm: Plan

Follow [process](../../specs/process.md); branch `0076-rule-extraction-harm`, evidence in ignored `artifacts/0076/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | [Spec](spec.md); the script, which calls that of 0075 and has a count of its own; a run of all of it with the fake CLI | One independent audit of both PASS in [status](status.md); then the files are fixed |
| P1 | 48 calls, approved with [U343](../../specs/decisions.md#u343); two readings; the count | [Spec 4](spec.md) |
| P2 | The result to the owner; status closed | Final review ACCEPT; push to main |

No product code changes, so `cargo test` does not run; the link check does.
