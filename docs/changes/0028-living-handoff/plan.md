# 0028 Living handoff document: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`. Evidence stays in ignored `artifacts/0028/` (the retirement inventory is `artifacts/0028/inventory.md`).

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan, owner approval and grace and retirement rulings (U234), independent audit, adversarial review | Audit PASS and review ACCEPT recorded in [status](status.md) before any edit outside these documents |
| P1 | Spec 1, 2 and the added part of 6: schema 13's new objects, seed and held-head expiry, the document store and edits, `handoff_edit` replacing `work_checkpoint`; storage and mcp-tools contracts. Task and checkpoint code keeps running on its untouched tables | Step review ACCEPT, then a normal push |
| P2 | Spec 3: the summarizer edits the document and writes no checkpoint; summarizer-runs contract | Step review ACCEPT, then a normal push |
| P3 | Spec 4: start, prompt, ack, ledger, reduction, freshness, recent turns, `handoff_none`; injection, delivery and hosts contracts. The task block, index and controls stay until P4 | Step review ACCEPT, then a normal push |
| P4 | Spec 5, 7, 8, 9 and the removed part of 6: retirement sweep with the schema drops in the same step as their last readers (code, tests, settings, doctor, CLI, contracts, decision rows), forget and purge against documents, harness self-check | Step review ACCEPT, then a normal push |
| P5 | Spec 11 integration checks, whole-change review; close with the next action named | Status updated and pushed |

Every push passes the full suite: a schema object, setting or path is removed only in the step that removes its last reader. No release happens between P1 and P5, so the schema-13 migration takes its final form in P4; databases migrated by an intermediate build exist only in tests.

## Decision rows at P4

| Class | Rows |
| --- | --- |
| Leave the table (whole effect retired; listed under the full record) | U80, U122, U125, U126, U128, U130, U132, U136, U141, U142, U232, D9 |
| Amend in place, naming U234 | D1, D8, D13, U27, U28, U71, U78, U99, U100, U101, U102, U104, U117, U119, U121, U124, U133, U135, U220, U226, U231 |
| Link only (cite a moved section) | U138 |
