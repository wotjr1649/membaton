# 0061 Finished works: Plan

Follow [process](../../specs/process.md). Briefs, analysis, reviews and logs stay in ignored `artifacts/0061/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Analysis, the owner's choice ([U307](../../specs/decisions.md#u307)), intent, spec, plan | Independent [U15](../../specs/decisions.md#u15) audit PASS in [status](status.md) before any product file changes |
| P1 | Spec 1 and 2: the schema step, what is written, which works count | Affected tests, Clippy; review ACCEPT |
| P2 | Spec 3 and 5: the other works beside a document; E10 in the scripted test and the harness | As P1, and the harness's self-check |
| P3 | Contracts, README; `cargo test` whole (after `cargo build --examples`), the load tests, that of 7.7 in a release build, and Clippy, once; push | Review of the whole change ACCEPT; closed; a paid E10 and a release are asked for apart |
