# 0027 Handoff re-evaluation: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`. Evaluation evidence stays in ignored `artifacts/eval/` and `artifacts/0027/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan, [U233](../../specs/decisions.md#u233), owner approval, independent audit | Audit PASS recorded in [status](status.md) before any other step |
| P1 | Spec 3 (harness record) and spec 8's checks; spec 2's homes; spec 4's declaration | Step review ACCEPT of the harness record and the declaration, then a normal push; the owner's sign-in and hook approval; home, trust and selection checks pass; declaration hash recorded |
| P2 | The owner's run (spec 1, 5, 6) | A complete run, or a stop handled by spec 6 |
| P3 | Report (spec 7) | Independent review ACCEPT; results to the owner |
| P4 | Cleanup (spec 9); close with the next action named | Status updated and pushed |
