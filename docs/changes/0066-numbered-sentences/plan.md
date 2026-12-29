# 0066 Numbered sentences: Plan

Follow [process](../../specs/process.md); work on branch `0066-numbered-sentences`, evidence in ignored `artifacts/0066/` and `artifacts/0066pre/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | The owner's choices, the reviewed draft of the instruction, [spec](spec.md) and this plan | Independent [U15](../../specs/decisions.md#u15) audit PASS in [status](status.md) |
| P1 | Schema 21, marks and sources in the document: storage, display, limits, removal (spec 4.4, 5.1 to 5.3, 5.5, 10); contracts | Affected tests and Clippy pass; review ACCEPT |
| P2 | Numbers, instruction, schema text on the wire, reading the answer, `agreed` from `said`, marks settled (spec 1, 2, 4, 5, 9); golden files; contracts | The same |
| P3 | The asking for missing numbers, `other`, the second call, the language correction, log and doctor (spec 3, 6 to 8, 10); contracts | The same |
| P4 | Spec 11: twelve new cases, scripts, stub runs, then stage 1 and stage 2, two readings, the count | Review of cases and scripts before the first paid call; the owner starts the Claude arm; the result goes to the owner |
| P5 | The whole change | `cargo test` and Clippy once, the load tests once; review of the whole ACCEPT; status closed; push to main |

- P2 and P3 make one working summarizer only together, so no build between them is measured or released.
- Today's build of the measurement is 8819eb8.
- After it the owner is asked for release 0.28.0, which holds 0065 and this change.
