# 0025 Release evaluation: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`. Evaluation evidence stays in ignored `artifacts/eval/` and `artifacts/0025/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | This plan and spec, [U229](../../specs/decisions.md#u229), owner approval, independent audit | Audit PASS recorded in [status](status.md) before any edit outside these documents |
| P1 | Spec 1 to 3; checks of spec 6 | Step review ACCEPT, then a normal push |
| P1b | Spec 7 and the harness entries of spec 3 ([U230](../../specs/decisions.md#u230)); checks of spec 6 | Audit PASS of the amended spec before any edit outside these documents; step review ACCEPT, then a normal push |
| P2 | Criteria declared (spec 5); the owner's run (spec 4); report with the criteria verdicts and limits | Independent review of the report ACCEPT; results to the owner |
| P3 | Close with the next action named | Status updated and pushed |
