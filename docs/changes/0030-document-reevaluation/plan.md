# 0030 Living handoff document re-evaluation: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`. Evaluation evidence stays in ignored `artifacts/eval/` and `artifacts/0030/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan; owner approval; independent audit; adversarial review | Audit PASS and review ACCEPT recorded in [status](status.md) before any other step |
| P1 | Spec 2 (harness step) with its self-checks | Step review ACCEPT, then a normal push |
| P2 | Spec 1's homes (the owner's sign-in and hook approval, as 0027 spec 2); spec 6's checks; spec 3 to 5 in the declaration | Step review ACCEPT of the declaration; home, trust and selection checks pass; declaration hash recorded |
| P3 | The run (spec 1), after the owner's separate approval of the paid run | A complete run, or a stop handled by 0027 spec 6 |
| P4 | Report (spec 3, 4; 0027 spec 7) | Independent review ACCEPT; results to the owner |
| P5 | Spec 7: decisions recorded, homes removed with the owner's approval; close naming the next action (the release decision, U235, and the staleness change) | Status updated and pushed |
