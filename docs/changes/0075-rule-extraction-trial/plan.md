# 0075 A trial of a rule extraction of its own: Plan

Follow [process](../../specs/process.md); branch `0075-rule-extraction-trial`, evidence in ignored `artifacts/0075/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | [Spec](spec.md), the extractor's text and schema | Independent audit PASS in [status](status.md) |
| P1 | The inputs, the readers' points, the script that sends, counts, makes and lays out the end states; a run of all of it with the fake CLI | Review ACCEPT; then the files are fixed |
| P2 | The owner's approval of the paid calls, at most 100 | Asked with their number and what they show, stage 2 as a choice of its own; no answer is no approval |
| P3 | Stage 1, 40 calls; two readings; the count | [Spec 6.1](spec.md); without an effect the change ends here |
| P4 | Stage 2, 48 calls, if approved; two readings; the count | [Spec 6.2](spec.md) |
| P5 | The result to the owner; status closed | Final review ACCEPT; push to main |

No product code changes, so `cargo test` does not run; the link check does.
