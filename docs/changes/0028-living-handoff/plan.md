# 0028 Living handoff document: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`. Evidence stays in ignored `artifacts/0028/` (the retirement inventory is `artifacts/0028/inventory.md`).

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan, owner approval and rulings (U234), independent audit, adversarial review | Audit PASS and review ACCEPT recorded in [status](status.md) before any edit outside these documents |
| P1 | Additive: schema 13's new objects and seed (spec 6), the document store and edits (spec 1, 2), exclusion, forget, purge and clear against documents and `handoff show` and `clear` (spec 8); storage, scope-session and cli contracts. No writer or reader of checkpoints or tasks changes; legacy rows keep their protected sentinel | Step review ACCEPT, then a normal push |
| P2 | Cutover: the summarizer edits the document (spec 3), `handoff_edit` replaces `work_checkpoint`, injection, ack and ledger switch to the document (spec 4), and every checkpoint and task path that depended on new checkpoints or reads a dropped object goes or is rewritten in the same step: retired are task state, index, continue, finished block, recheck, delta head, outcome codes, controls, idle closure, checkpoint retirement and its undo (CLI and MCP), the recall task rank; rewritten without task references are forget (`release`), restore (`rehold`), purge, prune, session prune, exclusion and the worktree move; with held-head expiry and the schema drops (spec 6 Removed). Contracts: summarizer-runs, injection, delivery, hosts, mcp-tools, search (rank), cli (retire, restore), storage (Tasks, Lifetime items 4 to 8) | Step review ACCEPT, then a normal push |
| P3 | Sweep: remaining retirements (spec 5: settings, doctor, overview, daemon, network-auth, decision rows), legacy exceptions (spec 7), harness self-check (spec 9) | Step review ACCEPT, then a normal push |
| P4 | Spec 11 integration checks, whole-change review; close with the next action named | Status updated and pushed |

Every push passes the full suite: a schema object, setting, writer or path is removed only in the step that removes its last reader and every test that relies on it. No release happens between P1 and P4, so the schema-13 migration takes its final form in P2; databases migrated by an intermediate build exist only in tests.

## Tests at P2

| Disposition | Tests |
| --- | --- |
| Deleted (retired behaviour only) | `tests/suite/tasks.rs`, `idle_tasks.rs`, `outcome.rs`, `work_order.rs`; in `control.rs` all but memory off; the 50-source cap in `m2b_lib.rs`; the task, continue, finished, recheck and delta-head cases elsewhere |
| Rewritten onto `handoff_edit` | Common MCP guarantees that used `work_checkpoint` as a fixture: trust and token redaction, project scope refusal, per-call metrics, exclusion denial (`mcp.rs`, `session_off.rs`, `language.rs`, `eval.rs`), the fixed-cost digest and tool list (`fixed_cost.rs`, `daemon.rs`), token redaction of stored writes (`m2b_lib.rs`), the load tests' agent writes (`tests/concurrency.rs`), `hooks.rs`, `korean_eval.rs` |
| Kept on legacy rows | Recall, get, show, list, forget, purge, restore and cascade cases (`policy.rs`, `policy_standing.rs` standing-chain cascade, `retrieval.rs`, `mcp.rs` recall filters, `memcli.rs`, `clock.rs` prune hold), seeded by direct schema-13 checkpoint rows with their `memory_source` links or a schema-12 migration fixture |
| Rewritten onto the document | Summarizer output and apply (`summarizer.rs`, `digest.rs`, `backends.rs`), injection (`inject.rs`, `recent.rs`, `bounded.rs`, `visibility.rs`), delivery, doctor and notices cases that read checkpoints, the worktree move (`scope.rs`), `recent_turns_feasibility.rs` |

The step report classifies every remaining caller of `write_checkpoint` and `work_checkpoint` by these rows.

A test mixing kinds keeps its surviving assertions in a rewritten test; no gate of kept behaviour is dropped.

## Decision rows at P3

| Class | Rows |
| --- | --- |
| Leave the table (whole effect retired; listed under the full record) | U80, U122, U125, U126, U128, U130, U132, U136, U141, U142, U232, D9 |
| Amend in place, naming U234 | D1, D8, D13, U27, U28, U71, U78, U99, U100, U101, U102, U104, U117, U119, U121, U124, U133, U135, U220, U226, U231 |
| Link only (cite a moved section) | U138 |
