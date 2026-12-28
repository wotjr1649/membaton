# 0065 Host text in summaries: Plan

Follow [process](../../specs/process.md); work on branch `0065-host-text-in-summaries`, evidence in ignored `artifacts/0065/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | The free investigation, the owner's choices, [spec](spec.md) and this plan | Independent [U15](../../specs/decisions.md#u15) audit PASS in [status](status.md) |
| P1 | Spec 1: text of the host out of the stored prompt and before the controls; contracts | Affected tests and Clippy pass; review ACCEPT |
| P2 | Spec 4 to 6: effort, output limits, cache, records, schema 20; contracts | The same |
| P3 | Spec 2 and 3: the constants of the estimate, then instruction, input, limits, golden files; contracts | The same, with the map of the old sentences |
| P4 | Spec 7: ten new cases, scripts, stub runs, then the runs by the stages of 7.5, two readings, the count | Review of the scripts before the first paid call; the owner starts the Claude arm; the result goes to the owner |
| P5 | The whole change, and the split if 7.6 asks for it | `cargo test` and Clippy once, the load tests once; review of the whole ACCEPT; status closed; push to main |

- Arm A of the measurement is the build at the end of P2.
- P1 changes `src/hookcli.rs`, so P5 also runs the breakaway tests and host-check c8 for both hosts once, from a job that allows breakaway ([process](../../specs/process.md#checks)); Claude's part needs the owner's terminal.
- A real call to an API, a release and the update of the owner's PC are asked for apart.
- After it, as a change of its own that the owner opens: review sessions that take up a finished work.
