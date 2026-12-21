# 0028 Living handoff document: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`. Evidence stays in ignored `artifacts/0028/` (the retirement inventory is `artifacts/0028/inventory.md`).

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan, owner approval and rulings (U234), independent audit, adversarial review | Audit PASS and review ACCEPT recorded in [status](status.md) before any edit outside these documents |
| P1 | Additive: schema 13's new objects and seed (spec 6), the document store and edits (spec 1, 2), exclusion, forget, purge and clear against documents and `handoff show` and `clear` (spec 8); storage, scope-session and cli contracts. No writer or reader of checkpoints or tasks changes; legacy rows keep their protected sentinel | Step review ACCEPT, then a normal push |
| P2 | Cutover: the summarizer edits the document (spec 3), `handoff_edit` replaces `work_checkpoint`, injection, ack and ledger switch to the document (spec 4), and every checkpoint and task path that depended on new checkpoints goes in the same step (task state, index, continue, finished block, recheck, delta head, outcome codes, controls, idle closure), with held-head expiry and the schema drops (spec 6 Removed); their tests are deleted or rewritten; summarizer-runs, injection, delivery, hosts and mcp-tools contracts | Step review ACCEPT, then a normal push |
| P3 | Sweep: remaining retirements (spec 5: settings, doctor, CLI, search, overview, daemon, network-auth, decision rows), legacy exceptions (spec 7), harness self-check (spec 9) | Step review ACCEPT, then a normal push |
| P4 | Spec 11 integration checks, whole-change review; close with the next action named | Status updated and pushed |

Every push passes the full suite: a schema object, setting, writer or path is removed only in the step that removes its last reader and every test that relies on it. No release happens between P1 and P4, so the schema-13 migration takes its final form in P2; databases migrated by an intermediate build exist only in tests.

## Decision rows at P3

| Class | Rows |
| --- | --- |
| Leave the table (whole effect retired; listed under the full record) | U80, U122, U125, U126, U128, U130, U132, U136, U141, U142, U232, D9 |
| Amend in place, naming U234 | D1, D8, D13, U27, U28, U71, U78, U99, U100, U101, U102, U104, U117, U119, U121, U124, U133, U135, U220, U226, U231 |
| Link only (cite a moved section) | U138 |
