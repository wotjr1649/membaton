# 0068 A trial of design C: Plan

Follow [process](../../specs/process.md); branch `0068-design-c-trial`, evidence in ignored `artifacts/0068/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | [Spec](spec.md), the texts of the arms, the two new cases, the readers' points | Independent audit PASS in [status](status.md) |
| P1 | The script: capture of the inputs from the build of 0066, sending, ledger, sheets, count; a run of all of it with the fake CLIs | Review ACCEPT; then the files are fixed |
| P2 | The owner's approval of at most 48 paid calls | Asked with the number of calls, what they show and what the owner has to do; no answer is no approval |
| P3 | Luna, 31 calls; two readings; the count | Spec 5; without an effect the change ends here |
| P4 | Haiku, 14 calls, started by the owner in a terminal with the Claude login; two readings; the count | Spec 5 |
| P5 | The result to the owner; status closed, or the question whether to go on | Final review ACCEPT; push to main |

- No product code changes, so the whole `cargo test` and the load tests do not run; the link check of the documents does.
- The change that looks through the tests of old versions comes after this one ([U326](../../specs/decisions.md#u326)).
