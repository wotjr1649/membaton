# 0028 Living handoff document: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`. Evidence stays in ignored `artifacts/0028/` (the retirement inventory is `artifacts/0028/inventory.md`).

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan, owner approval and grace and retirement rulings (U234), independent audit, adversarial review | Audit PASS and review ACCEPT recorded in [status](status.md) before any edit outside these documents |
| P1 | Spec 1, 2, 6 and 7: schema 13 with seed and legacy expiry, the document store and edits, `handoff_edit` replacing `work_checkpoint`; storage and mcp-tools contracts | Step review ACCEPT, then a normal push |
| P2 | Spec 3: the summarizer edits the document; summarizer-runs contract | Step review ACCEPT, then a normal push |
| P3 | Spec 4: start, prompt, ledger, reduction, freshness, recent turns, `handoff_none`; injection, delivery and hosts contracts | Step review ACCEPT, then a normal push |
| P4 | Spec 5, 8 and 9: retirement sweep (code, tests, settings, doctor, CLI, contracts, decision rows), harness self-check | Step review ACCEPT, then a normal push |
| P5 | Spec 11 integration checks, whole-change review; close with the next action named | Status updated and pushed |

Between P1 and P4 the product is internally consistent at each push: a step that removes a caller removes the callee in the same step or leaves it unused until P4, and every push passes the full suite.

## Decision rows at P4

| Class | Rows |
| --- | --- |
| Leave the table (whole effect retired; listed under the full record) | U80, U122, U125, U126, U128, U130, U132, U136, U141, U142, U232, D9 |
| Amend in place, naming U234 | D1, D8, D13, U27, U28, U71, U78, U101, U104, U121, U124, U133, U220, U226, U231 |
| Link only (cite a moved section) | U100, U117, U119, U138 |
