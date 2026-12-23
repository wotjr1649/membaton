# 0039 Corrections in the handoff document: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`; tests use `MEMBATON_TEST_HOME` and their own port; evidence in ignored `artifacts/0039/`. Every step ends with the tests, Clippy and an independent review ACCEPT.

| Step | Deliverable | Gate besides |
| --- | --- | --- |
| P0 | The causes and the owner's ruling; this spec | Independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product file changes |
| P1 | Spec 1 and 2 with their tests and contracts, the script part of E4 | Failing tests seen first |
| P2 | Spec 3 with its tests and contracts | Failing tests seen first |
| P3 | The rest of spec 5 | Load and breakaway tests, c8 for both hosts, the live check; the paid run if approved |
| P4 | Review of the whole change; the question of a release; close | ACCEPT; pushed |
