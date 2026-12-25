# 0050 A key for each work: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`; evidence in ignored `artifacts/0050/`. The change opens after the release of 0.22.0 is closed, since both touch the same files.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan; the anchors and files that 0048 moved read again | Independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product code |
| P1 | Spec 1, 2 and 3 with their contracts, and the least of spec 4 that lets the code build | Tests of spec 7.1 seen failing first; the migration tests; affected tests |
| P2 | The rest of spec 4 with its contracts | Guards of spec 7.5, each shown to fail without its condition; affected tests |
| P3 | Spec 7.6 and 7.7, one review of the whole change by two views, one of them on the migration alone | ACCEPT; pushed and closed |

- The statements of the step were tried on a synthetic schema 15 before this plan: every value kept, a stop before each statement leaves the old database, and the plans of spec 3 hold. The script goes into the evidence folder. It ran on another build of SQLite than the product's, so the tests of spec 7 decide.
- The step cannot be taken back once released. If 0051 is to be released with it, no release is made here.
