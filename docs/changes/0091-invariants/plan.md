# 0091 Four rules, shown: Plan

Follow [process](../../specs/process.md); branch `0091-invariants`. One Cargo command at a time under `tether`; evidence in ignored `artifacts/0091/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | This spec | Independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product file changes |
| P1 | Spec 2 and the two known defects of 5, tests first | Affected tests and Clippy; review ACCEPT |
| P2 | Spec 3: driver, model, checks, windows; the defects that it finds | Test passes within its time, named states reached; review ACCEPT, which looks above all for a check that cannot fail |
| P3 | Spec 4 and 6: the faults, written apart from P2, and the killed process | Every fault caught or accounted for; review ACCEPT |
| P4 | Spec 7 and 8: the long run, whole checks, contracts, close | All pass; final review ACCEPT; pushed |
