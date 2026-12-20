# 0026 Handoff diagnostics: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`. Evidence stays in ignored `artifacts/0026/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan, [U231](../../specs/decisions.md#u231), owner approval, independent audit, adversarial review | Audit PASS and review ACCEPT recorded in [status](status.md) before any edit outside these documents |
| P1 | Spec 6 to 8 (harness, housekeeping) and spec 5's feasibility proof | Step review ACCEPT, then a normal push; a failed feasibility proof stops P3 and goes to the owner |
| P2 | Spec 1 (diagnosis table and fixes) and spec 2 (outcome codes) | Step review ACCEPT, then a normal push; an intended main miss goes to the owner as a scope question |
| P3 | Spec 3 and 4 on P1's proven reads and in light of P2's findings | Step review ACCEPT, then a normal push |
| P3b | Spec 11 (finished handoff on continue), after its audit PASS | Step review ACCEPT, then a normal push |
| P4 | Integration checks of spec 10; close with unexplained items listed as such and the next action (0027, a release, an evaluation) named | Status updated and pushed |
