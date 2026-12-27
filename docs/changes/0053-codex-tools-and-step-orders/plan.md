# 0053 Codex tools and orders for one step: Plan

Follow [process](../../specs/process.md). Evidence, versions and logs stay in ignored `artifacts/0053/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Free search for the cause; intent, spec, plan; the owner's answers on scope and paid runs | Independent [U15](../../specs/decisions.md#u15) audit PASS in [status](status.md) before any product code |
| P1 | Spec 1: isolated thread, catalog and keys, another catalog, check script | Tests seen failing first; affected tests and Clippy; the check with the installed Codex; review ACCEPT |
| P2 | Spec 2: the state for a step, instruction, golden files | Tests seen failing first; affected tests and Clippy; review ACCEPT |
| P3 | Harness for spec 3; drafts, then the declaration with hashes, then the judged runs. When a draft changes the wording: golden files and review again | Harness reviewed and run on a stub before the first call; the outcome of spec 3.7, else to the owner |
| P4 | Contracts; `cargo test` whole, `cargo clippy --all-targets`, load tests, once each; push | Review of the whole change ACCEPT; closed |

- After the update of the owner's PC, which the owner confirms, about 500 automatic calls or two days are watched: calls, tool items and stops are counted apart. This is an observation; that nothing stopped does not prove the cause gone, spec 1.1 and its check do.
