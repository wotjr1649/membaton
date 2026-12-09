# 0012 Lineage: Spec

- Status: drafting; revised after spec audits 1 and 2 (HOLD). Section 9 lists the defaults taken without a user decision; the decisions it builds on are U78 to U80.
- Relies on: [summarizer-runs.md](../../specs/summarizer-runs.md), [storage.md](../../specs/storage.md), [delivery.md](../../specs/delivery.md), [mcp-tools.md](../../specs/mcp-tools.md), [cli.md](../../specs/cli.md), [distribution.md](../../specs/distribution.md) (doctor), [daemon.md](../../specs/daemon.md) (backup), [decisions.md](../../specs/decisions.md) (U15, U63 to U80).

## 1. What 0012 builds

Scope: [intent.md](intent.md); procedure: [plan.md](plan.md). By U80 it comes first, so source growth is bounded before 0013 (freshness) makes runs more frequent; 0014 follows.

One schema change (schema 5, section 3), one CLI command, two MCP parameters (`retire`, `confirm`), no new setting, no new crate. Hook and relay messages are unchanged, so `api` stays. Version 0.6.0, released only when the user says so.

## 2. The inputs a run inherits

Replaces "Previous checkpoint" of summarizer-runs.md (Input) and amends 0011's rules 1 and 2. Chosen once per run, when the input is assembled. Eligible is storage.md's eligible source (section 3 below gives its new query); a row with `retired_ms` set (section 4) is never chosen.

| Part | Rows | When |
| --- | --- | --- |
| S, own summary | The session's live checkpoint of `stop_worktree` (same `host`, `session_id`) with the greatest `seq` whose `event_id` begins `sum-`; if it is not eligible there is no S | Always tried |
| A, own agent checkpoints | The session's live checkpoints of `stop_worktree` whose `event_id` is NULL or does not begin `sum-` (`work_checkpoint` rows), eligible ones only, the 3 with the greatest `seq`, whatever their `seq` against S | Always tried |
| R, received handoff (U80) | The session's `delivery` rows in state `delivered` with `memory_id` set, newest first by receipt number (`rowid`, below; not `served_ms`, RC6); the first whose `memory_id` names an eligible checkpoint of `stop_worktree`, `active` or `superseded` | Used as the previous checkpoint when S and A are empty (rule 2, as today); with S or A, added only when it is another session's and its `rowid` is above the session's `recv_rowid` |

- **Receipt watermark** (U80: "served whole after the session's previous run"). `session.recv_rowid INTEGER` (schema 5; NULL counts as 0) is the `rowid` of the last R a model read: the transaction of an outcome `written` or `skip` of a run whose input held R sets it to R's `rowid`; no other outcome, write, agent reference or prune changes it. Merge is proven by this record, never by provenance, so an agent row citing R does not stop R from being read.
- **Receipt order.** A ledger row's `rowid` is its receipt number, never reused: the one insert helper of [delivery.md](../../specs/delivery.md) (normal, late and resent starts and deltas, both hosts) sets it explicitly to `policy::next_seq` in the serving transaction, so no automatic allocation remains; `meta.next_seq` never decreases and prune never touches it. Selection, the watermark and its acknowledgement all use this number; a run keeps R's number from assembly, so R's row pruned during the run changes nothing. Memory `seq` values merely skip the numbers taken.
- Rule 3 (nothing found) is unchanged: "(none)".
- Input layout: `Previous checkpoint:` with S (rule 1), R (rule 2) or "(none)" (also when only A exists); then each A, oldest first, under `Agent checkpoint (this session, not yet merged):`; then R, when added to an own part, under `Handoff received from another session:`; then the session part and git facts as today. Each checkpoint is rendered whole, as today. At most 5 checkpoints, about 6,000 characters; they are not counted in the session part's limit.
- The path check of summarizer-runs.md (Output) counts every inherited part, not only the first, as text the input holds.
- Instruction rule 4 becomes, in the one instruction text: "Merge with the previous checkpoint and every agent checkpoint: keep each item of them that still applies; drop one only when the transcript or the git facts show it done, wrong or committed. From a handoff received from another session keep only what this session's transcript takes up."
- **Sources.** The write's direct `source_ids` are the ids of S, each A and R, whichever are in the input (none for rule 3). In the transaction of every outcome that moves the offset (`written`, `skip`, `skipped_clean`, `rejected`), each of them is read again before anything else; if any is missing or no longer eligible the outcome is `source_gone` (section 6). A retire during the run does not make a source ineligible.
- **Supersession** (replaces the bound of storage.md item 4): a written summarizer checkpoint (not a replay) with S or A supersedes exactly S, each A (each only while still `active`, so a retired input keeps its timestamps), and every other `active` own checkpoint of the worktree whose `event_id` begins `sum-` and whose `seq` is at most S's. Own agent rows beyond the 3 taken, rows written after the input was assembled and R stay live; the next run takes them. With rule 2 or 3 nothing is superseded.
- **Git anchor**: the commit window starts after the `head_sha` of the own input (S or A) with the greatest `seq`; for rules 2 and 3 at `started_ms`, as today.
- **Metrics** (with `metrics.enabled`, written with the run's other rows): the point stays `prev:own` (S or A present), `prev:received` or `prev:none`; plus `prev:agent` with items = the number of A rows, when above 0, and `prev:received_new` with items 1 when R was added to an own part; these two carry their item count, the other run rows keep 0.
- **Reach (U80, accepted).** R becomes a source of this session's next summary, so forgetting R later also hides that summary and its descendants, across sessions and hosts.
- RC3: S1 holds a correction, the agent then writes A1 without sources; the next run reads and supersedes both. RC5: B1 served whole to X is read once, by X's next acknowledged run, even if an earlier summary merged an agent row citing B1.

## 3. Direct provenance (schema 5)

Replaces the closure copy of storage.md items 4 to 7 (U79). Reach of forget, restore and purge is unchanged.

- **Write.** `memory_source` gets one row per direct source (title and topic copied, as today); the sources' own rows are no longer copied. MCP `work_checkpoint` keeps its rule (live sources, at most 50).
- **Indexes.** `CREATE INDEX memory_source_by_source ON memory_source(source_id)` and `CREATE INDEX memory_source_by_topic ON memory_source(source_topic) WHERE source_topic IS NOT NULL`.
- **Ancestors** of a row x: `WITH RECURSIVE up(id) AS (SELECT source_id FROM memory_source WHERE memory_id = :x UNION SELECT s.source_id FROM memory_source s JOIN up ON s.memory_id = up.id)`. A missing id ends its path (its own rows were deleted with it). **Eligible source**: `active` or `superseded`, and no ancestor exists in state `forgotten` with a `forget_root_id`.
- **Descendants** of a forget or purge target (its chain ids T and, for a decision, its topic t): `WITH RECURSIVE down(id) AS (SELECT memory_id FROM memory_source WHERE source_id IN (T) OR (:t IS NOT NULL AND source_topic = :t) UNION SELECT s.memory_id FROM memory_source s JOIN down ON s.source_id = down.id)`, limited to the project's checkpoints. Forget marks those in state `active` or `superseded` as today; purge deletes all of them and the `memory_source` rows naming any deleted row by `source_id` or the topic, as today. Restore is unchanged.
- **Prune relink.** In prune's transaction, before its `DELETE`, each memory row m the prune will delete is taken in ascending `seq`; for every child c (a row with `source_id` = m) and every row p of m, insert `(c, p.source_id, p.source_topic, p.source_title)` with `ON CONFLICT(memory_id, source_id) DO NOTHING` when p's source exists and is not deleted by this prune (a parent this prune deletes is older, so its own parents already reached m), or when p has a `source_topic` (a **topic anchor**, carried even when its decision is missing or deleted now, so a later revision of the topic still reaches c). The child's row naming m stays for its title; m's own rows go with m (`ON DELETE CASCADE`). Purge needs no relink, since it deletes every descendant.
- **Missing-source cleanup.** Rows whose source no longer exists are of two kinds: an **anchor** has a `source_topic`, a **ghost** has none (a title, no reach). A checkpoint keeps, per normalized topic, only its anchor with the greatest `source_id`, and only its 10 ghosts with the greatest `source_id`; rows naming existing sources are never removed by it. It runs after prune's `DELETE` on every checkpoint that held a row naming a deleted row, and in the migration.
- **Bound.** A checkpoint holds its existing direct sources, the existing rows that were its ancestors only through pruned rows (bounded by the rows the database still holds), at most 10 ghosts and one anchor per topic, whatever the order or number of prunes; the 0011 closure held every ancestor forever.
- **Titles** (`membaton show`, `memory_get`): the helper is unchanged but reads the rows above, not the closure, so "+N more" counts only rows still held.
- **Migration** (schema 4 to 5), after the one `VACUUM INTO` backup of [daemon.md](../../specs/daemon.md) (`.v4-<ms>.bak`), in the one write transaction that checks the version again: (1) the two indexes; (2) the reduction: checkpoints x in descending id (sources are always older, so every source's rows read are still its pre-reduction closure), each x's rows walked by `source_id` descending with a covered set: a row whose source is covered is deleted, otherwise it stays and, when its source exists, the `source_id`s of that source's rows join the covered set (equal to deleting each row whose source another existing source of x holds, in O(rows) reads per x for a chain); (3) the missing-source cleanup of every checkpoint, a separate phase; (4) `ALTER TABLE memory ADD COLUMN retired_ms INTEGER` and `ALTER TABLE session ADD COLUMN recv_rowid INTEGER`, and `meta.next_seq` raised to `max(next_seq, max(delivery.rowid) + 1)` (never lowered; existing rows keep their `rowid`); (5) `schema_version` 5. No other column, state, root, tombstone, `payload_sha` or `event_id` changes; an error at any step rolls the whole transaction back. Schemas 1 to 3 run their earlier steps first; a fresh database runs the step after its DDL, as schema 4 does. An existing ancestor E stays reachable through x's kept source of greatest id that held E, by induction; a topic held only by missing decisions keeps one anchor (no existing source covers it). An older executable refuses a schema 5 database.

## 4. Retire

Decided by U78 and U79. Retire marks an outdated checkpoint `superseded` without a cascade.

- `memory.retired_ms INTEGER`: NULL, or the `:now` of the retire. A retired row is a superseded row for recall, injection, deltas, eligibility (it stays an eligible source of its descendants), prune and forget.
- **CLI** `membaton retire <id>` (admin route `retire`, `trust='user'`): the target must be a checkpoint of the project in state `active`, expired or not. One transaction: `state='superseded'`, `state_changed_ms` and `retired_ms` = `:now`; no tombstone, no `memory_source` change, no other row touched. Prints "retired <id>; no other checkpoint changed; undo with `membaton restore <id>` until <UTC>" (the `list` rule: `min(state_changed_ms, expires_ms) + retention.grace`). Refusals, exit 1: not found; a decision ("retire takes a checkpoint; give a decision a new revision or forget it"); any other state ("<id> is not active").
- **MCP** `memory_forget` gains `retire?: bool`. With `retire: true` it needs `id` (with `topic_key`: "retire takes a checkpoint id"), and the target must be a live checkpoint (the agent path sees live rows only); the effect is the CLI's; the result is `{"retired": <id>}`. Without it the tool behaves as today.
- **Description** of `memory_forget` becomes: "Forget a wrong or secret item: a checkpoint by id, or a decision by id or topic_key (whole chain); checkpoints built on it are forgotten too. For an outdated checkpoint, retire: true retires only it. CLI decisions cannot be forgotten here." Parameter document: "true: retire this outdated checkpoint alone (no cascade)". The 500-token total of mcp-tools.md holds (about 498 estimated, 495 at 0011); if `tests/fixed_cost.rs` finds it over, this description is shortened, never the limit raised.
- **Restore** `membaton restore <id>`: the forget-root rule first, as today; when no forgotten row has that root, a checkpoint of the project in state `superseded` with `retired_ms` set, before `min(state_changed_ms, expires_ms) + retention.grace`, returns to `active` (`retired_ms` NULL, `state_changed_ms` `:now`) and prints "restored <id>"; past that, "the grace period is over"; otherwise not found. A retired row later forgotten returns by its forget root to `superseded` with `retired_ms` kept, so a second `restore <id>` makes it `active`.
- `list --all` adds "retired, restorable until <UTC>" (or "not restorable") to a retired row.

## 5. Two-step forget

Decided by U80, on the CLI and MCP alike; forget's effect (storage.md item 5) is unchanged, only when it runs.

- **Affected set**: the rows a forget would newly mark, its chain rows not yet forgotten and the descendants (section 3) in state `active` or `superseded`. **Others**: the affected rows outside the chain.
- **Token**: the first 16 lowercase hexadecimal characters of SHA-256 over the UTF-8 text `forget|<project_id>|<target>|<id>:<state>,…`, where `<target>` is `id:<n>` or `topic:<normalized topic>` and the list is the whole affected set, chain included, ascending by id. It holds no secret, is not stored and is a precondition, not an approval.
- **Order**, all inside forget's one `BEGIN IMMEDIATE` transaction (no plan is computed outside it): resolve the target with today's trust checks (MCP: live targets and agent-only chains, on every call); compute the set and the token; then (a) a token was given and differs: return the plan with `changed`, even when there are no others now; (b) a token was given and matches, or no token and no others: mark as today; (c) no token and others: return the plan. A plan changes no memory row and writes no tombstone.
- **Plan**: n (the number of others), their ids ascending (at most 20, then the number of the rest) and the token.
- **CLI** `forget <id>|--topic <topic> [--confirm <token>]`. A plan exits 1 and prints, after "The checkpoints changed since the plan; nothing was forgotten." when `changed`: "This forget would also hide <n> other checkpoint(s): <ids>" (then " +<N> more"; with n 0, "This forget now hides no other checkpoint."), "For an outdated checkpoint use `membaton retire <id>`; it hides nothing else." and "To forget, run the same command with --confirm <token>". A forget that marks prints today's output, exit 0. `--confirm` with `--purge` is refused ("--confirm does not apply to --purge", exit 1); purge keeps its own plan and question.
- **MCP** `memory_forget` gains `confirm?: string` (parameter document, not counted in the budget: "the token of an earlier plan; the forget runs only while the checkpoints it hides are unchanged"). A plan is a result, not a tool error: `{"forgotten": [], "would_hide": n, "ids": [...], "more": N, "confirm": "<token>", "changed": <bool>, "next": "Call again with confirm to forget; for an outdated checkpoint use retire: true."}`. With `retire: true`, `confirm` is ignored. The description of section 4 is unchanged.

## 6. `source_gone` backoff and doctor

- A `source_gone` outcome also sets `retry_ms` = the time + 5, 15 or 60 minutes for the 1st, 2nd and 3rd or later consecutive `source_gone` of the session: its `summary_log` rows with that outcome since its last row with outcome `written`, `skip`, `skipped_clean` or `rejected`, this one included. Offset, pending, `handoff` and `fails` stay; it never clears pending.
- `membaton doctor` adds "[warn] summarizer: <n> runs ended source_gone in the last 7 days (a source was forgotten during a run; the session retries later)" only when n is above 0, from the `summary_log` rows it already reads.

## 7. Measurement after release

Ids and counts only, read-only queries, kept private; reported once 20 summarizer checkpoints or 2 weeks exist after the release.

| Measure | How | Aim |
| --- | --- | --- |
| Provenance size | `memory_source` rows, total and per checkpoint (max, median), in the `.v4-*.bak` backup and live | total below the backup's |
| Inheritance | Counts of `prev:own`, `prev:received`, `prev:none`, `prev:agent`, `prev:received_new`; summarizer checkpoints with more than one direct source | reported |
| Retire and forget | Rows with `retired_ms` set; forgets by root with their cascade size; `source_gone` rows | reported |

## 8. Load and migration tests

`#[ignore]`d synthetic tests in `tests/concurrency.rs`, detailed in [plan.md](plan.md) P7: a 2,000-checkpoint lineage with merges and decision sources, before and after one-pass and separate-pass prunes, and the same lineage as a schema 4 closure, migrated. Bounds are in section 9; times go to private evidence.

## 9. Defaults taken without a user decision

Decided and not listed here: the split and order (U80), the merge of an agent checkpoint and the previous summary (U79), a received handoff merged and recorded as a source with the wider forget reach (U80), direct provenance with relinking (U79), retire without a cascade through the CLI and `memory_forget` (U78, U79), the two-step forget (U80).

| Item | Default |
| --- | --- |
| Agent rows (2) | The 3 newest live own agent rows per run; more stay live and enter the next run; none is superseded unread |
| Which received handoff (2) | Only the newest delivered whole row by `rowid` above `recv_rowid`; an older row passed over is never read; the watermark moves only on `written` and `skip` (a `rejected`, `skipped_clean` or `source_gone` run read nothing it keeps), so a handoff served before the previous run and never merged into a summary (rows before 0.6.0) is merged once. The instruction keeps only what the session takes up |
| Retired rows (2, 4) | Never chosen as inputs; a retire during a run is not `source_gone` |
| Supersession (2) | Exactly the inputs read plus older own summaries; never R |
| Relink and cleanup (3) | Existing parents and topic anchors, oldest pruned row first; per checkpoint one missing-source anchor per topic and 10 ghosts, the newest by `source_id`; older ghost titles are dropped |
| Retire scope (4) | Checkpoints only; `active` rows (expired allowed) on the CLI, live rows over MCP; undone by `restore <id>` within grace; `list --all` marks it |
| Token and plan (5) | 16 hexadecimal characters of SHA-256, recomputed, not stored; a given token is compared first; a plan exits 1 on the CLI; at most 20 ids listed |
| `source_gone` (6) | 5, 15, 60 minutes by consecutive count; pending kept |
| Load bounds (8) | After the prunes of plan P7, at most 3 rows per surviving checkpoint besides its ghosts and anchors; 2,000 ms per forget, restore or purge, 100 ms per eligibility check; the whole open of the schema 4 fixture of plan P7(d), backup included, within 120 s; all in a debug build (the upgrader waits 600 s for a migration) |
| Version (1) | 0.6.0 |

## 10. Contracts changed at closing

summarizer-runs.md (Input: inherited parts, receipt watermark, instruction rule 4; Previous checkpoint; What a run changes: `source_gone` backoff), storage.md (`memory_source` comment and indexes, `memory.retired_ms`, `session.recv_rowid`, the ledger's `rowid` from `next_seq`, schema 5; items 4 to 7: direct sources, recursive reach, eligibility, supersession, prune relink, missing-source cleanup, titles; retire and restore; metrics points `prev:agent`, `prev:received_new`), delivery.md (receipt order), mcp-tools.md (`memory_forget` row, `retire` and `confirm`, description), cli.md (`retire`, `restore <id>`, `forget --confirm`, `list`), distribution.md (doctor line), decisions.md (the defaults of section 9 the user confirms).
