# 0011 Memory hygiene: Spec

- Status: drafting; revised after spec audit 1 ([status.md](status.md)). Section 11 lists the defaults taken without a user decision.
- Relies on: [summarizer-runs.md](../../specs/summarizer-runs.md), [storage.md](../../specs/storage.md), [delivery.md](../../specs/delivery.md), [injection.md](../../specs/injection.md), [mcp-tools.md](../../specs/mcp-tools.md), [summarizer-backends.md](../../specs/summarizer-backends.md), [cli.md](../../specs/cli.md), [settings.md](../../specs/settings.md), [daemon.md](../../specs/daemon.md), [decisions.md](../../specs/decisions.md) (U15, U63 to U75).

## 1. What 0011 builds

Scope: [intent.md](intent.md); procedure: [plan.md](plan.md). One schema change (section 2: schema 4, one nullable column), no new setting, no new crate; the hook and relay messages are unchanged, so `api` stays. Version 0.5.2, released only when the user says so. The write-time restatement filter of [U68](../../specs/decisions.md) is not built here ([U75](../../specs/decisions.md)); 0011 classifies no sample of memory text.

## 2. The previous checkpoint of a run

Replaces the "Previous checkpoint" row of summarizer-runs.md (Input). Chosen once per run, when the input is assembled, by the first rule that finds an eligible row (section 3):

| Order | Previous checkpoint | Metrics point |
| --- | --- | --- |
| 1 | This session's own: the live checkpoint ([storage.md](../../specs/storage.md), Lifetime rules item 1) with the greatest `seq` whose `host` and `session_id` are the run's and whose `worktree_id` is `stop_worktree`, an agent's `work_checkpoint` or a summary, on any branch. If it is not eligible, rule 1 finds nothing | `prev:own` |
| 2 | The handoff the session received whole: its `delivery` rows newest first (`served_ms`, then rowid; the ledger keeps 7 days); the first row in state `delivered` whose `memory_id` is set and names an eligible checkpoint of `stop_worktree`, `active` or `superseded`, expired or not: what the session was shown, even if its author has since summarized again | `prev:received` |
| 3 | None, rendered "(none)" | `prev:none` |

- A checkpoint of another session that this session was not served whole is never read, however new. Injection's choice by branch ([injection.md](../../specs/injection.md), Session start) is unchanged; the summarizer no longer uses it. The rendering, the cleaning and the "Tried:" label are unchanged.
- **Ledger column.** The `delivery` table gains `memory_id INTEGER` (no foreign key, nullable): the id of a checkpoint that the block carried whole, set after the fitting and only when the final text holds every stored field of it uncut. That is block 2 of a session-start injection (a normal start, a late start and a start sent again) when no cap of the reduction's step 4 ([injection.md](../../specs/injection.md)) shortened `why`, `verified` or `changed` (each cap absent or at least the field's characters; `goal`, `open` and `next` are never cut); and the newest checkpoint of a delta, which is rendered whole ([injection.md](../../specs/injection.md), Every prompt), also in a delta sent again. Every other row has NULL: no checkpoint, one-line checkpoints only, a checkpoint past `max_items`, a start that cut a field, every row written before 0.5.2. So a start that showed part of a handoff never makes it "received". The column holds an id, never text; a purged checkpoint's id names no row and is skipped. Schema 4 migration: after the one `VACUUM INTO` backup of [daemon.md](../../specs/daemon.md) (`.v3-<ms>.bak`), in the write transaction that re-checks the version, `ALTER TABLE delivery ADD COLUMN memory_id INTEGER` and `schema_version` 4; a database of schema 1 or 2 runs its earlier steps first. No backfill, no way back: an older executable refuses a schema 4 database, as for earlier migrations.
- **Git anchor.** The commit window of the git facts starts after the previous checkpoint's `head_sha` ([summarizer-runs.md](../../specs/summarizer-runs.md), Git facts) only for rule 1; for rules 2 and 3 it starts at the session's `started_ms`, since a received handoff predates the session.
- Each run writes one `metrics` row with its point and 0 items, in the transaction of the outcome that moves the session's offset, as the shadow rule's row ([summarizer-runs.md](../../specs/summarizer-runs.md), Rule skip), when `metrics.enabled` is on.

## 3. Sources, revocation and eligibility

- The summarizer's write passes the previous checkpoint's id as its only direct `source_ids` (rules 1 and 2; none for rule 3). The write path copies the closure ([storage.md](../../specs/storage.md), item 4), so a chain keeps one `memory_source` row per ancestor.
- **Eligible source.** A checkpoint of the project is eligible when its state is `active` or `superseded` (expired or not) and none of its `memory_source` rows names an ancestor that still exists in state `forgotten` with a `forget_root_id`. A limit eviction has no root and does not count. A missing ancestor is ignored: purge deletes every dependent with its target, so no surviving row has a purged ancestor, and prune removes only forgotten, superseded or expired rows. No tombstone is consulted; the state is the revocation record. The check runs at selection (a failing candidate is skipped by its rule) and again in the write transaction. The MCP path is unchanged: live sources only.
- **In-flight.** In the write transaction ([summarizer-runs.md](../../specs/summarizer-runs.md), What a run changes), before the write, the previous checkpoint is read again. If it is missing or no longer eligible, nothing is written and the offset, pending, `handoff`, `fails` and `retry_ms` stay; the call's `summary_log` row has outcome `source_gone`. The next scheduler check runs the session again with a previous checkpoint chosen anew, so forgotten text is not merged in. The call counts toward the daily cap.
- **Reach of forget, purge, supersession and expiry** ([storage.md](../../specs/storage.md), items 4 to 7):

| Event | Effect on derived checkpoints |
| --- | --- |
| Forget a checkpoint | Every dependent whose closure holds it and whose state is `active` or `superseded` becomes `forgotten` with the same root and `forgotten_from` its state, however far down the chain, the session's latest handoff included. `active` is a state, not a time: an expired row not yet pruned is forgotten like any other. The cascade list of CLI and MCP names the formerly active ones, as today; the CLI also prints the superseded ids (MCP's live-only output is unchanged). A row already forgotten keeps its root. When the cascade forgot any checkpoint, the CLI then prints one guidance line: "These later checkpoints may also hold later work. `membaton restore <root>` undoes the whole forget, the forgotten text included; to keep only the later work, ask an agent in that session for a new handoff; for a secret, use `forget --purge`." (no line when nothing cascaded; MCP output unchanged) |
| Restore | Each row returns to its `forgotten_from` state (a superseded one to `superseded`) with the existing grace rule; its event tombstone is removed with it. A restored row whose ancestor is still forgotten under another root is not eligible, though injection and recall show it as today |
| Purge | Unchanged: the row, every dependent in any state and the `memory_source` rows pointing at them are deleted, so no orphan descendant remains |
| Supersession | Deletes no `memory_source` row and cascades nothing; a superseded row stays a source of its descendants until pruned |
| Prune of a superseded or expired source | Descendants keep the row by id; what it said stays only inside descendants that the person can still forget by their own ids |
| Rows written before 0.5.2 | No sources, not backfilled; they expire within 30 days. A summary built on one has that row as its source |

- The case: A is inherited by B, B is superseded by C. Forgetting A forgets C and B, so a session that received B gets rule 3, and a run in flight with B or C as previous ends in `source_gone`; D never carries A's text.
- `memory_source` grows with a chain's length (a few dozen bytes a row); a cap is reconsidered only if a live checkpoint holds over 500 rows.
- `membaton show` and `memory_get` list a checkpoint's source titles as distinct titles of its closure: the 10 whose newest `source_id` is greatest, shown oldest first, then "+N more" for the others (CLI line; MCP `sources_more: N` when above 0). A title is the copy held in `memory_source`, so a pruned source still shows. One shared helper serves both.

## 4. Supersession

Replaces the supersession paragraph of storage.md item 4 and 0009's default "Which writes supersede". When a summarizer checkpoint is written (not a replay), every active checkpoint with the same `host`, `session_id` and `worktree_id` and a `seq` at most that of this run's own previous checkpoint (rule 1) becomes `superseded` (`state_changed_ms` = `:now`), an agent's or a summary. So:

- Another session's checkpoints, other worktrees' and checkpoints written after the previous one was read (an agent's, during the run) stay live; the next summary of the session retires them.
- With rule 2 or 3 nothing is superseded.
- An agent's `work_checkpoint` supersedes nothing and still rejects an `event_id` beginning `sum-`; a later summary may supersede an agent's row. Superseded rows follow the existing rules (recall, injection and delta skip them; prune after `retention.grace`), and section 3's forget reach.

## 5. Harness records in the input

Replaces the first bullet of summarizer-runs.md (Input, left-out kinds). Shapes in this project's 15 top-level Claude transcripts (counts only): of 196 user texts, 123 typed, 24 `<command-name>`, 21 `<task-notification>`, 14 `<local-command-stdout>`, 5 `<bash-input>`, 5 `<bash-stdout>` (each with a `<bash-stderr>`) and 4 `<pasted_content>` (one wrapping a `<membaton-data>` block); `isMeta` records: 24 `<local-command-caveat>`, 36 typed. The 19 Codex rollouts hold 15 `UserMessage` items, all typed.

**Whole-record rules** (Claude user texts). Under the new rules below (the first row's existing prefix exclusions are unchanged), a text is a host record only when, after trimming white space, it is a complete envelope: the opening tag first, its closing tag last, and the inner fields below present. Anything else, a bare or truncated tag included, is typed text and stays "User:".

| Text, trimmed | Rule |
| --- | --- |
| `<command-name>`, `<local-command-stdout>`, `<system-reminder>`, the interrupt marker | Left out (unchanged prefix rule, not tightened) |
| `<local-command-stderr>`, `<local-command-caveat>` (one element) | Left out |
| `<task-notification>` holding `<status>` and `<summary>` elements | One tool item `Tool: task <status>: <summary>`, 200 characters at most; `<result>`, `<note>` and usage are never read |
| `<bash-input>` (one element) | One tool item `Tool: shell: <command>` (200 characters), as Codex's shell line |
| `<bash-stdout>` alone or followed only by `<bash-stderr>` | Left out: successful output is not input |
| Every other text, `<pasted_content>` included | Kept as "User:" |

**Embedded data block**, a separate step on every User and Assistant text of both hosts, after the whole-record rules: a block is removed only when it opens with `<membaton-data nonce=N>`, N being 16 lowercase hexadecimal digits (as `sanitize::nonce` makes), and the first later `</membaton-data nonce=N>` with the same N closes it. The span from the opening tag to the closing tag is removed; the typed text around it stays. A literal tag in a discussion, a tag with another nonce shape, a mismatched or missing closing tag and a truncated block are text and stay. Rules quoted in a conversation are not banned ([U69](../../specs/decisions.md)); a pasted block that is well formed is memory returning, not a quote.

A window left with no item has an empty session part: no call, and the offset moves (summarizer-runs.md, What a run changes).

## 6. Dropped items counted

- `fit_list` ([summarizer-runs.md](../../specs/summarizer-runs.md), Output) cuts the item that crosses a field's limit only when at least 2 characters of room remain (one character and "…"); with 1 left the item is dropped, so no item is only "…".
- With `metrics.enabled` on, the transaction that writes a summarizer checkpoint adds a `metrics` row `fit:dropped` (items: dropped whole, by count or by the field limit; chars: their characters) and `fit:cut` (items: fields cut and ended in "…", text fields included; chars: characters removed), each only when its items are above 0, and none for a replay. The fitting changes nothing else.

## 7. The decision_upsert criterion

The tool description ([mcp-tools.md](../../specs/mcp-tools.md)) becomes "Create or update a decision by topic_key; a new write supersedes the old revision. Only what AGENTS.md, CLAUDE.md, docs and code do not already state; name the path instead. Not for secrets." (the expected-revision sentence is dropped: the parameter's own document says it). The gate of 0009 section 9 holds: the total was 493 of 500 at 0009's closing and this text adds about 2 estimated tokens; the test measures it, and if it passes 500 the description is shortened, never the limit raised.

## 8. The person-facing expiry warning

One `membaton doctor` line: doctor already opens the database read only and needs no daemon route.

- Rows: decisions with `state='active'` and `expires_ms > now` (wall clock), where `expires_ms - now <= inject.stale.promote_before_expiry` or `now - verified_ms >= inject.stale.reverify_after`, both inclusive and the settings doctor loaded, as the injection labels ([injection.md](../../specs/injection.md)); either trust; no checkpoint.
- Line, only when N is above 0: "[warn] decisions: N near expiry or due for re-verification (inject.stale settings); re-add them or move what must stay to AGENTS.md or CLAUDE.md, then open one with `membaton show <id>` in its project." then the projects' display paths (`scope.display_path`), each with ids and expiry dates. Order: projects by display path (then id), ids by `expires_ms` then id; at most 5 projects and 5 ids each; "+M more" is N minus the ids printed. No title or body. The line is never injected and no MCP tool returns it.
- Doctor reads the wall clock, not the clock rule; after a clock jump the line may differ from recall (accepted).

## 9. The Codex fallback home

- summarizer-backends.md (Login, step 4) states: in the fallback (no `auth.json` link) Codex runs in the user's home, so that home's `AGENTS.md` or `AGENTS.override.md` is loaded as the summarizer's instructions besides MemBaton's; its rules can steer the summary text. Making the link ends it.
- `summarizer test` says so: both fallback messages of `src/summarizer/setup.rs` gain "That folder's AGENTS.md, if it exists, then loads as the summarizer's instructions; the link avoids that." (always in fallback, without checking for the file).

## 10. Measurement after release

Numbers only, from read-only count queries and ids; no memory body is read for measurement and no sample is classified.

| Measure | How | Aim |
| --- | --- | --- |
| Previous checkpoints a session never saw | Ids-only queries at most 6 days apart from the release on, so each summarizer checkpoint is normally checked before `delivery` rows and superseded sources are pruned; results kept by checkpoint id. The direct source is the checkpoint's `memory_source` row with the greatest ancestor `seq` (every ancestor predates its descendant). Pass: the direct source is the session's own, or a `delivered` row of the same host and session names it with `served_ms` at most the checkpoint's `created_ms`. Violation: the direct source is another session's and every row of the session that names it is settled and is not such a delivered row. Unknown, never a pass or a violation: any `memory_source` row whose ancestor is gone (no fallback to the next surviving ancestor), a naming row still pending, or a checkpoint no query covered before its evidence was pruned. No baseline is reconstructed | 0 violations; unknowns reported |
| Sources recorded | Share of summarizer checkpoints after the release with a `memory_source` row, and `prev:*` counts | all but `prev:none` runs |
| Drops and losses | `fit:dropped` and `fit:cut` per written checkpoint; `source_gone` and `rejected` counts; active checkpoints per (host, session, worktree) | reported; 1 live handoff per session plus any agent row written during a run |

## 11. Defaults taken without a user decision

| Item | Default |
| --- | --- |
| Reach of forget (3) | Decided by the user on 2026-12-09 (U76): a forgotten ancestor hides every active and superseded dependent, the live latest handoff included, restorable within the grace period, with the guidance line; dependency is per checkpoint, so later work in a dependent is hidden too until restored or written again. Per-item preservation is judged with 0012 |
| Restore order (3) | Restore does not re-check ancestors; eligibility keeps such a row from being a source. A descendant restored after its forgotten ancestor was pruned (the ancestor had expired before it was forgotten, the descendant was forgotten under an earlier root) is eligible; accepted |
| Received handoff (2) | Only a `delivered` row with a whole-checkpoint `memory_id` counts; a forgotten, pruned or ineligible one is skipped (decided by the orchestrating agent on 2026-12-09) |
| Own previous (2) | The latest by `seq` on any branch, an agent's row included; if ineligible, rules 2 and 3 |
| Schema 4 (2) | One nullable ledger column, no backfill: seq bounds cannot name what a start block carried |
| `source_gone` (3), bound (4) | No backoff, the run repeats at the next check; supersession stops at the previous checkpoint's `seq` |
| Harness records (5) | Complete envelopes only; task notification and shell input become one line each; shell output, stderr and caveat are dropped; only a well-formed `<membaton-data>` span is removed |
| Doctor line (8) | A warning only when there is something to show; neutral wording; ids, display paths and dates, no titles |

## 12. Contracts changed at closing

summarizer-runs.md (Input: previous checkpoint, harness records; Output: fitting; What a run changes: `source_gone`; Rule skip: metrics points), storage.md (delivery column and schema 4; item 4 supersession and source check; item 5 cascade and restore; metrics points `prev:*`, `fit:*`), delivery.md (ledger column), injection.md (the ledger note), mcp-tools.md (the `decision_upsert` text; `sources_more`; the `sum-` sentence), summarizer-backends.md (fallback), distribution.md and cli.md (doctor's decisions line; `show` sources; `forget` output), decisions.md (the defaults of section 11 the user confirms; this change's decisions).
