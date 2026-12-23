# 0038 Messages typed while the agent works: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`; tests use `MEMBATON_TEST_HOME` and their own port; evidence in ignored `artifacts/0038/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | The causes on both hosts; the owner's ruling; this spec | Independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product file changes |
| P1 | Spec 1 to 7 | Failing tests seen first; checks of spec 8 but the load tests and live checks; step review ACCEPT |
| P2 | The load tests and the live checks; commit A and the notes of spec 9 | All pass; review of the step and of the whole change ACCEPT; pushed |
| P3 | The release, the local upgrade, close | As in 0037; status pushed |
