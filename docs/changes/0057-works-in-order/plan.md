# 0057 Works in order: Plan

Follow [process](../../specs/process.md). Briefs, analysis, reviews and logs stay in ignored `artifacts/0057/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan, [U301](../../specs/decisions.md#u301) | Independent [U15](../../specs/decisions.md#u15) audit PASS in [status](status.md) before any product file changes |
| P1 | Spec 1 and 2: the schema step, positions, `work_turn`, the order of runs | Affected tests, Clippy; review ACCEPT |
| P2 | Spec 3: later stays, guests, agents | As P1 |
| P3 | Spec 4: done, ended, brought back | As P1 |
| P4 | Contracts; `cargo test` whole, the load tests and Clippy, once; push | Review of the whole change ACCEPT; closed; a release and a paid E10 are asked for apart |
