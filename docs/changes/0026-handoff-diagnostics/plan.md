# 0026 Handoff diagnostics: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`. Evidence stays in ignored `artifacts/0026/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan, [U231](../../specs/decisions.md#u231), owner approval, independent audit | Audit PASS recorded in [status](status.md) before any edit outside these documents |
| P1 | Spec 5 to 7 (harness, housekeeping) | Step review ACCEPT, then a normal push |
| P2 | Spec 1 (diagnosis and fixes) and spec 2 (outcome codes) | Step review ACCEPT, then a normal push |
| P3 | Spec 3 and 4 (freshness, recent turns) | Step review ACCEPT, then a normal push |
| P4 | Integration checks of spec 8; close with the next action (0027, a release, an evaluation) named | Status updated and pushed |
