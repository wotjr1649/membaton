# Storage

This file is the contract for MemBaton's database schema and the lifetime rules of stored memory.

## Data model

All times are integer UTC milliseconds.

```sql
PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON;
PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;
CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT);
  -- schema_version, tokenizer_version, next_seq, high_water_ms, jump_since_ms, jump_last_w_ms, prune_hold_until_ms, last_prune_ms,
  -- summary_notice_<none|list|cap|vendor|login>_<claude|codex>, summary_notice_<stop|limit>_<backend>_<claude|codex>,
  -- summary_stop_cause_<backend>, summary_stop_ms_<backend>, summary_limit_until_<backend>, summary_vendor_since, summary_vendor_backend, summary_vendor_open,
  -- summary_breaker_<backend>, summary_label_<session digest>_<safe label digest>, summary_bind_<digest> (summarizer-runs.md),
  -- summary_claude_login_deleted, summary_codex_home (link target, or "fallback"), summary_catalog_src (cache mtime, model, codex path and mtime) (summarizer-runs.md),
  -- mcp_era_claude, mcp_era_codex, scrub_cleanup (below),
  -- exclude_session_<digest>, exclude_default_<host>_<worktree_id>, summary_mid_<digest> (scope-session.md), day_window (summarizer-runs.md),
  -- rst_<id> (seq of an actual restore), seg_<id> (a result stored apart, Tasks), digests of task-control requests and small per-session facts under fixed-length hash prefixes (Tasks)
CREATE TABLE scope(id TEXT PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('project','worktree')),
  project_id TEXT NOT NULL, display_path TEXT NOT NULL, last_seen_ms INTEGER NOT NULL);
CREATE TABLE session(host TEXT NOT NULL, session_id TEXT NOT NULL,
  worktree_id TEXT NOT NULL, project_id TEXT NOT NULL, cwd TEXT NOT NULL,
  host_pid INTEGER, host_ctime INTEGER,                                 -- host_*: scope-session.md
  started_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL,
  cursor_seq INTEGER NOT NULL, served_seq INTEGER NOT NULL DEFAULT 0,   -- largest seq served last
  hook_seq INTEGER NOT NULL,
  transcript_path TEXT, summary_offset INTEGER DEFAULT 0,  -- summarizer-runs.md; NULL until a hook stores the first path of a row not started by a startup or clear session-start, or after the migration
  pending_ms INTEGER, retry_ms INTEGER, fails INTEGER NOT NULL DEFAULT 0,
  stop_seq INTEGER NOT NULL DEFAULT 0, turn_open INTEGER NOT NULL DEFAULT 0,
  stop_worktree TEXT, stop_branch TEXT, stop_head TEXT, handoff INTEGER NOT NULL DEFAULT 0,
  recv_rowid INTEGER,                                                 -- receipt acknowledged by `written` or `skip`
  start_served INTEGER NOT NULL DEFAULT 0,                              -- 1 once a session-start answer was served (delivery.md)
  summary_item INTEGER NOT NULL DEFAULT 0, summary_record_sha TEXT, summary_more INTEGER NOT NULL DEFAULT 0,
  retry_reason TEXT, block_len INTEGER, block_parser INTEGER,
  fault_end_offset INTEGER, fault_end_item INTEGER, fault_prefix INTEGER,
  fault_backend TEXT, fault_phase TEXT,
  hold_reason TEXT, hold_record_sha TEXT, hold_settings_sha TEXT,
  open_call_ms INTEGER,
  wait_id INTEGER, wait_reason TEXT, wait_day INTEGER,
  wait_issued_day INTEGER, wait_ack_id INTEGER, wait_ack_day INTEGER,
  PRIMARY KEY(host, session_id));
CREATE TABLE memory(
  id INTEGER PRIMARY KEY AUTOINCREMENT,                  -- never reused
  seq INTEGER NOT NULL UNIQUE,                           -- issued from meta.next_seq, never decreases
  project_id TEXT NOT NULL, worktree_id TEXT,
  kind TEXT NOT NULL CHECK(kind IN ('decision','checkpoint')),
  topic_key TEXT,
  title TEXT NOT NULL, body TEXT NOT NULL,
  norm_text TEXT NOT NULL,                               -- after redaction, NFC and lowercase. For instr search
  fts_text TEXT NOT NULL,                                -- token decomposition of the redacted text
  trust TEXT NOT NULL CHECK(trust IN ('user','agent')),  -- user = entered through the CLI
  state TEXT NOT NULL DEFAULT 'active' CHECK(state IN ('active','superseded','forgotten')),
  forgotten_from TEXT CHECK(forgotten_from IN ('active','superseded')),
  forget_root_id INTEGER,                                -- the row where forget started. NULL for limit eviction
  revision INTEGER NOT NULL,                             -- previous + 1 within the same topic
  chain_created_ms INTEGER NOT NULL,                     -- creation time of the first row of the chain
  host TEXT NOT NULL, session_id TEXT, event_id TEXT, payload_sha TEXT,
  branch TEXT, head_sha TEXT, evidence TEXT,             -- branch and head_sha are filled in by the daemon
  occurred_ms INTEGER NOT NULL, verified_ms INTEGER NOT NULL, created_ms INTEGER NOT NULL,   -- checkpoint: occurred_ms = verified_ms = the work time, created_ms the write time (Lifetime rules item 4); decision: the write time
  expires_ms INTEGER NOT NULL, state_changed_ms INTEGER,
  retired_ms INTEGER,                                                 -- explicit checkpoint retirement
  CHECK((kind='decision' AND topic_key IS NOT NULL AND worktree_id IS NULL)
     OR (kind='checkpoint' AND topic_key IS NULL AND worktree_id IS NOT NULL)),
  UNIQUE(project_id, event_id));
CREATE UNIQUE INDEX one_active_decision ON memory(project_id, topic_key)
  WHERE kind='decision' AND state='active';
CREATE INDEX memory_live ON memory(project_id, state, expires_ms);
CREATE TABLE memory_source(
  memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE,
  source_id INTEGER NOT NULL,                            -- no foreign key: it remains even if the source is deleted
  source_topic TEXT,                                     -- topic_key if the source is a decision
  source_title TEXT NOT NULL,                            -- copy of the title at save time
  -- Direct sources at write time. Prune reconnects surviving checkpoints (Lifetime rules item 7).
  PRIMARY KEY(memory_id, source_id));
CREATE INDEX memory_source_by_source ON memory_source(source_id);
CREATE INDEX memory_source_by_topic ON memory_source(source_topic) WHERE source_topic IS NOT NULL;
CREATE TABLE tombstone(project_id TEXT NOT NULL,
  key_type TEXT NOT NULL CHECK(key_type IN ('topic','event')), key TEXT NOT NULL,
  at_ms INTEGER NOT NULL, until_ms INTEGER NOT NULL,
  PRIMARY KEY(project_id, key_type, key));
CREATE TABLE metrics(at_ms INTEGER, host TEXT, session_id TEXT, point TEXT,
  items INTEGER, chars INTEGER, est_tokens INTEGER, latency_ms INTEGER);
CREATE TABLE summary_log(at_ms INTEGER NOT NULL, host TEXT, session_id TEXT, backend TEXT,  -- summarizer-runs.md
  model TEXT, outcome TEXT, in_chars INTEGER, in_tokens INTEGER, out_tokens INTEGER, latency_ms INTEGER);
CREATE TABLE delivery(host TEXT NOT NULL, session_id TEXT NOT NULL, nonce TEXT NOT NULL,  -- delivery.md; no memory text
  kind TEXT NOT NULL CHECK(kind IN ('start','prompt')), source TEXT,   -- source: the start hook's source, NULL for prompt and a late start
  attempt INTEGER NOT NULL, served_ms INTEGER NOT NULL, due_ms INTEGER,  -- attempt 1 or 2; due_ms NULL until checkable
  transcript_path TEXT, from_offset INTEGER NOT NULL DEFAULT 0,        -- the serving hook's transcript_path and that file's length then
  from_seq INTEGER, upto_seq INTEGER,                                   -- prompt: the cursor when served and served_seq
  state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','delivered','missed','resent','lost','unverifiable','unchecked','withdrawn','abandoned')),
  shown INTEGER NOT NULL DEFAULT 0,
  memory_id INTEGER,                                                    -- the checkpoint the block carried whole (delivery.md); no foreign key, NULL for any other block
  PRIMARY KEY(host, session_id, nonce));
CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, seq) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_ckpt_branch ON memory(project_id, worktree_id, branch, seq) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_ckpt_session ON memory(project_id, worktree_id, host, session_id, seq) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_dec_trust ON memory(project_id, trust, verified_ms, seq) WHERE kind='decision' AND state='active';
CREATE INDEX memory_delta ON memory(project_id, seq, host, session_id, kind, worktree_id, expires_ms) WHERE state='active';
CREATE INDEX summary_log_at ON summary_log(at_ms);
CREATE INDEX summary_log_session ON summary_log(host, session_id, at_ms) WHERE latency_ms IS NOT NULL;
CREATE VIRTUAL TABLE memory_fts USING fts5(fts_text, content='memory', content_rowid='id');
-- memory_fts sync triggers (ai/ad/au). Turn on the FTS5 'secure-delete' option (persisted in the DB)
```

A fresh database uses schema 11. Schemas 8 through 11 extend the preceding schema.

```sql
-- schema 8: standing decisions, notices
ALTER TABLE memory ADD COLUMN standing INTEGER NOT NULL DEFAULT 0;         -- 1 only on a decision
ALTER TABLE memory ADD COLUMN attest_sha TEXT;                              -- digest of the attesting user text
ALTER TABLE memory ADD COLUMN standing_note TEXT;                           -- fixed code: why a standing intent was not applied
ALTER TABLE memory ADD COLUMN decision_retired INTEGER NOT NULL DEFAULT 0;  -- 1: the current decision was retired explicitly
ALTER TABLE session ADD COLUMN standing_promotions INTEGER NOT NULL DEFAULT 0;
CREATE TABLE decision_attest(memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE,
  session_sha TEXT NOT NULL, first_ms INTEGER NOT NULL, attest_sha TEXT NOT NULL,
  PRIMARY KEY(memory_id, session_sha));            -- distinct sessions that verified one ordinary decision; session_sha hashes host and session
CREATE TABLE decision_flag(memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('conflict','drift','age')), worktree_id TEXT NOT NULL DEFAULT '',
  at_ms INTEGER NOT NULL, detail TEXT,             -- drift: the sanitized, redacted path (at most 200); conflict: a digest of the user's words
  PRIMARY KEY(memory_id, kind, worktree_id));
CREATE TABLE standing_event(seq INTEGER PRIMARY KEY, project_id TEXT NOT NULL,
  memory_id INTEGER NOT NULL, kind TEXT NOT NULL, at_ms INTEGER NOT NULL);   -- no foreign key and no text; seq from meta.next_seq
CREATE INDEX standing_rate ON standing_event(project_id, kind, at_ms);
CREATE INDEX standing_notice ON standing_event(project_id, seq);
CREATE INDEX standing_order ON memory(project_id, standing, verified_ms, seq) WHERE kind='decision' AND state='active';
CREATE INDEX decision_history ON memory(project_id, topic_key, revision) WHERE kind='decision';
CREATE TABLE notice_seen(host TEXT NOT NULL, scope_id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('expiry','handoff','standing')), mark INTEGER NOT NULL,
  held INTEGER NOT NULL DEFAULT 0, held_upto INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(host, scope_id, kind));
CREATE TABLE notice_issued(id INTEGER PRIMARY KEY,   -- from meta.next_seq
  host TEXT NOT NULL, session_id TEXT NOT NULL, kind TEXT NOT NULL, scope_id TEXT NOT NULL,
  mark INTEGER NOT NULL, issued_ms INTEGER NOT NULL);
-- schema 9: tasks
CREATE TABLE task(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, created_ms INTEGER NOT NULL,
  closed_ms INTEGER, head_id INTEGER, head_expires_ms INTEGER, group_id INTEGER);
CREATE INDEX task_head ON task(head_id) WHERE head_id IS NOT NULL;
ALTER TABLE memory ADD COLUMN task_id INTEGER;
CREATE INDEX memory_task ON memory(task_id, seq) WHERE task_id IS NOT NULL;
ALTER TABLE delivery ADD COLUMN task_id INTEGER;
ALTER TABLE session ADD COLUMN task_id INTEGER;                              -- the selected task
ALTER TABLE session ADD COLUMN task_epoch INTEGER NOT NULL DEFAULT 0;        -- counts selection changes
ALTER TABLE session ADD COLUMN recheck_host TEXT;   -- a pending one-use continuation intent (task source session)
ALTER TABLE session ADD COLUMN recheck_session TEXT;
ALTER TABLE session ADD COLUMN recheck_epoch INTEGER;
DROP INDEX memory_ckpt_worktree;
CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, (expires_ms = 253402300799999), seq, expires_ms, task_id)
  WHERE kind='checkpoint' AND state='active';
DROP INDEX standing_order;
CREATE INDEX standing_order ON memory(project_id, verified_ms, seq) WHERE kind='decision' AND state='active' AND standing=1;
DROP INDEX memory_delta;
CREATE INDEX memory_delta ON memory(project_id, seq, host, session_id, expires_ms) WHERE kind='decision' AND state='active';
CREATE TABLE memory_range(memory_id INTEGER PRIMARY KEY REFERENCES memory(id) ON DELETE CASCADE,
  from_offset INTEGER NOT NULL, to_offset INTEGER NOT NULL, range_sha BLOB NOT NULL, path_sha BLOB NOT NULL, parser INTEGER NOT NULL);
-- schema 10: work time, prompt digest, task touches
DROP INDEX memory_ckpt_worktree;
CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, (expires_ms = 253402300799999), occurred_ms, seq, expires_ms, task_id)
  WHERE kind='checkpoint' AND state='active';
ALTER TABLE summary_log ADD COLUMN prompt_sha TEXT;   -- summarizer-runs.md#prompt-digest; NULL for a row of no call
ALTER TABLE task ADD COLUMN touched_ms INTEGER;       -- Tasks, Idle closure; NULL: never touched
-- schema 11, turn digests and missed work
CREATE TABLE turn(host TEXT NOT NULL, session_id TEXT NOT NULL, turn INTEGER NOT NULL,
  rid TEXT,
  prompt TEXT, prompt_spans TEXT, answer TEXT, answer_spans TEXT, quiet INTEGER NOT NULL DEFAULT 0,
  captured_ms INTEGER NOT NULL, closed_ms INTEGER, version INTEGER NOT NULL DEFAULT 0,
  task_id INTEGER, task_epoch INTEGER NOT NULL DEFAULT 0, worktree_id TEXT NOT NULL,
  close_gen INTEGER, close_end INTEGER, stop_worktree TEXT, stop_branch TEXT, stop_head TEXT, anchor INTEGER, anchor_path TEXT,
  malformed INTEGER NOT NULL DEFAULT 0, retry_unit INTEGER,
  PRIMARY KEY(host, session_id, turn),
  FOREIGN KEY(host, session_id) REFERENCES session(host, session_id) ON DELETE CASCADE);
CREATE INDEX turn_newest ON turn(host, session_id, turn DESC) WHERE closed_ms IS NOT NULL;
CREATE INDEX turn_unattributed ON turn(host, session_id) WHERE closed_ms IS NOT NULL AND stop_worktree IS NULL;
CREATE TABLE turn_mark(host TEXT NOT NULL, session_id TEXT NOT NULL, rid TEXT NOT NULL, expires_ms INTEGER NOT NULL,
  PRIMARY KEY(host, session_id, rid),
  FOREIGN KEY(host, session_id) REFERENCES session(host, session_id) ON DELETE CASCADE);
ALTER TABLE session ADD COLUMN turn_gen INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN legacy INTEGER NOT NULL DEFAULT 0;
ALTER TABLE summary_log ADD COLUMN dropped_turns INTEGER;
```

- The schema 2 migration drops `session.start_head`, `session.start_status_hash` and `session.nudged` and adds the columns and `summary_log` of [summarizer-runs.md](summarizer-runs.md), after the backup of [daemon.md](daemon.md). Existing session rows get `summary_offset` NULL (set by an UPDATE after the column is added): the first hook that stores their transcript path sets the offset to the end of the file's last complete line (after the last LF), so history from before the upgrade is not summarized.
- Schema 3 (the delivery guarantee, [delivery.md](delivery.md)) adds the table `delivery` and the column `session.start_served`, after one `VACUUM INTO` backup as above, and sets `start_served = 1` on every existing session, so none gets a second start injection. The version is checked again inside the write transaction, so two processes that open the old schema migrate it once.
- Schema 4 (the ledger column of [delivery.md](delivery.md)) adds `delivery.memory_id`, after the same one `VACUUM INTO` backup, in the write transaction that checks the version again; a database of schema 1, 2 or 3 runs its earlier steps first. Existing rows get NULL: there is no backfill, since seq bounds cannot name what a start block carried. An older executable refuses a schema 4 database, as for earlier migrations.
- Schema 5, after the same backup and version check, creates the two `memory_source` indexes and reduces the former transitive closure to direct links. Visit checkpoints by descending id and their sources by descending `source_id`. Drop a covered source, otherwise keep it and mark its own sources covered. Older checkpoints still have their original links at that point. Then run item 7's missing-source cleanup on every checkpoint. Add `memory.retired_ms` and `session.recv_rowid` (both initially NULL), raise `next_seq` to at least `max(delivery.rowid) + 1` and set the version, all in one write transaction. Existing receipt numbers, states, hashes and tombstones stay. Earlier schemas migrate in order, failures roll back, and older executables refuse schema 5.
- Schema 6 (the `abandoned` state, [delivery.md](delivery.md)) rebuilds `delivery` with `abandoned` in its state `CHECK`, every column and `rowid` copied as is (the receipt numbers that `session.recv_rowid` holds) and `next_seq` never lowered, in the write transaction that checks the version again; a failed migration rolls back to the old schema. A database of schema 1 to 5 runs its earlier steps first, and an older executable refuses a schema 6 database.
- Schema 7 adds session fields for [ordered summarization, retries, holds and open turns](summarizer-runs.md) and [wait receipts](delivery.md#summary-wait-notices), plus the seven indexes above. Existing rows and receipt numbers survive. Run earlier steps in order after one backup, rechecking the version in the immediate write transaction. Roll back a failed migration. An older executable refuses schema 7.
- Schema 8 adds [standing decisions](#standing-decisions) and the [notice](delivery.md#session-start-notices) state, schema 9 the [tasks](#tasks) with their delivery, session and range columns, and rebuilds three indexes for the bounded reads. A new database starts at schema 11 with 2 KiB pages, requested before WAL starts and only on an empty file; existing databases and backups keep their page size, with no conversion. Each step runs after the same single backup, rechecking the version in the immediate write transaction. Existing rows, ids, receipts, positions and holds survive; existing decisions start ordinary with no attestation, and existing unfinished checkpoints become [protected task heads](#tasks). A failed migration rolls back and an older executable refuses schema 8 and 9.
- Schema 10 (late summaries, [U220](decisions.md#u220)) recreates `memory_ckpt_worktree` with `occurred_ms` before `seq` in each of its two groups for the [work order](#work-order) reads, adds `summary_log.prompt_sha` and `task.touched_ms`, and backfills `touched_ms` with `created_ms` for the tasks that have a name, a group, a `delivery` row with `source = 'task'` naming the task and served within its 7-day retention, or a session whose `task_id` is the task. Owner ruling: a selection known only from deliveries older than their retention, and no longer a current selection, is not counted, so such a task can close automatically; closing is not deletion. It runs after the same single backup with the version rechecked in the immediate write transaction, and no row, id, receipt or position changes. Rows written before it have equal write and work time, so their order is unchanged. An older executable refuses schema 10; returning to it means restoring the pre-upgrade backup ([U216](decisions.md#u216)).
- Schema 11 ([U226](decisions.md#u226)) migrates databases from schemas 1 through 10 in sequence, after the pre-migration backup. Concurrent openers recheck the version in one immediate transaction. A failure rolls back all migration steps. Preserve existing ids, receipts, holds and positions. Set `session.legacy` for every stored path or active old state, including a NULL position, for [one-time consumption](summarizer-runs.md#legacy-pending-work). An older executable cannot open schema 11. Restoring the pre-migration copy is manual and loses every change since the copy.
- A `turn` holds the [filtered main prompt and final answer](summarizer-runs.md#capture) with their preserved spans, indexed by the per-session turn number from `meta.next_seq`. `rid` is the digest of the host identity. `turn_gen` guards prompt order across deletion. `anchor_path` binds the turn-end anchor and `close_gen` guards the first close’s attribution. The row also fixes task selection, worktree, version and retry unit. Only identity, expiry and session keys survive in `turn_mark` after consumption. A content-free `summary_bind_<digest>` entry in `meta` records the latest path or position rebase generation. It prevents an old scan from rewinding a new binding even when the path and offset match again.
- A digest policy hold uses the existing `session.hold_reason`, `hold_record_sha` and `hold_settings_sha` columns for the policy reason, held (turn number, capture time) pairs and restorable event id when available. [Summary outcomes](summarizer-runs.md#what-a-run-changes) govern release. `summary_log.dropped_turns` is the count for a `dropped_old` row, NULL otherwise.
- Downgrading after a successful migration requires the pre-upgrade backup and loses changes made since. Never automate the restore. Prepare a copy of the settings without unsupported new keys. Replace each explicit `"off"` with a supported number or omit the key to use the older finite default. Keep daily zero as zero. Leave the original file intact.
- Opening the database ([daemon.md](daemon.md), Schema) runs these steps in order:
  1. Identify the database without writing. A database with no `meta` table is fresh and starts at the current schema. Accept `schema_version` from 1 through the current version. Only older supported versions need the migration in step 4. Refuse any other version without scrubbing, backing up or writing.
  2. Scrub, at every open, idempotent, in one immediate transaction: every `event` tombstone whose key is not a digest (the `event_id` rule below) gets the digest of its whole key, a raw id that starts `sha256:` included; when the digest row already exists in the same project the larger `until_ms` stays, and other projects never merge. Every `memory.event_id` that the `event_id` check below rejects becomes NULL. A scrub that changed a row sets `meta.scrub_cleanup` to `1` in the same transaction.
  3. Cleanup: while `meta.scrub_cleanup` is set, the file cleanup of Lifetime rules item 6; only a complete cleanup clears the key, so a crash, or a reader that blocks the WAL, leaves it set and the next open or `membaton prune` retries. Doctor warns while it is set ([distribution.md](distribution.md), Doctor).
  4. Migration, when the version is below 11, after steps 2 and 3, so its one backup holds no scrubbed value; a migration that fails leaves the committed scrub. Backups made before the scrub and host transcripts may still hold such values; they cannot be erased (Lifetime rules item 6).
- The `metrics` rows, written only while `metrics.enabled` is on and pruned with the auxiliary rows (Lifetime rules item 7), by `point`:

| Point | Row |
| --- | --- |
| `session_start`, `prompt` | One per injection or delta served, with its items, characters, estimated tokens and latency ([injection.md](injection.md)) |
| `session_resume_skip` | A resume start answered with no block, 0 items ([injection.md](injection.md), A resumed session) |
| `mcp:<tool name>` | One per MCP `tools/call` ([mcp-tools.md](mcp-tools.md)) |
| `skip_rule:no:1` | Zero items for the digest [shadow verdict](summarizer-runs.md#rule-skip) on write or skip |
| `prev:own`, `prev:received`, `prev:none` | Zero items for the [previous checkpoint choice](summarizer-runs.md#previous-checkpoint) recorded with the shadow verdict |
| `prev:agent`, `prev:received_new` | With `prev:own` when the corresponding input is present, the number of agent checkpoints and 1 for the added handoff respectively |
| `fit:dropped`, `fit:cut` | One each per written (not replayed) summarizer checkpoint, only when their items are above 0: the items dropped and cut by the fitting, with their characters ([summarizer-runs.md](summarizer-runs.md), Output) |
| `fit:language` | One per written (not replayed) summarizer checkpoint, only when items were left out for the language rule: the items (0 characters) ([summarizer-runs.md](summarizer-runs.md), Output) |

- `meta` keys `mcp_era_claude` and `mcp_era_codex` (this file owns them): the MCP protocol version a host's bound `tools/call` carried in `MCP-Protocol-Version` ([network-auth.md](network-auth.md)), value `<version> <ms>`. The daemon writes a host's key when the version differs from the one it last wrote for that host or 24 hours have passed since; that last write is kept daemon-wide in memory, empty at start (so the first call after a start writes), and moves only after a successful write. An unbound call or one without the header writes nothing; a failed write is ignored, never changes the call's answer, and is retried by the next call. So `<ms>` is the time of the last successful write, which may be older than the host's last observed call. The value is a sample, not the host's settings. No schema change; doctor reads it ([distribution.md](distribution.md), Doctor).
- There are two memory kinds, decision and checkpoint. The 24-hour `event` kind is left out of the PoC.
- `event_id` is a retransmission-prevention key, not a kind. Its form is `^[A-Za-z0-9._:-]{1,64}$`. Both write paths also reject an id that the redaction of the topic key (entropy rule off, with the daemon token) would change, with `event_id looks like a secret; use a non-secret id`, never echoing the value; no prefix is exempt, and the summarizer's ids pass by their form. A tombstone never holds the id: its key is `sha256:` and the 64 lowercase hex digits of the SHA-256 of the id (71 characters, which no valid id can be, so a key is a digest exactly when it has this form). One function maps an id to its key, and forget, purge, restore and the retransmission check all use it, for both kinds and every cascaded row. If the same `event_id` with the same `payload_sha` (SHA-256 of the sanitized content) arrives again in the same project, the first result is returned; if the content differs, a conflict is returned. An `event_id` beginning `sum-` is the summarizer's ([summarizer-runs.md](summarizer-runs.md), Output), and `work_checkpoint` over MCP rejects one. `payload_sha` is the SHA-256 of a JSON array of the stored (sanitized, then redacted) fields: a decision's topic, title, body and evidence; a checkpoint's goal, body and sorted unique `source_ids`. `expected_revision` is not included. A superseded or expired row answers a retransmission of its `event_id` with its own id and revision until it is physically deleted; after that the `event_id` is new.
- `topic_key` normalization: NFC, lowercase, each run of whitespace, `_`, `-`, `.`, `/` becomes a single `-`, leading and trailing `-` removed, at most 64 characters, starting with a letter or digit. Anything else is rejected. Letters and digits are Unicode letters and digits, the 64-character limit counts characters, and the stored key is the redacted normal form.
- `synchronous=NORMAL` can lose the last few commits on a power failure but does not corrupt the DB. This is accepted for a memory tool.

### Bounded reads

Under [U104](decisions.md#u104), use the shared live predicate, projected fields, indexed counts, ordered limits and keyset pages. Do not load an entire scope’s bodies to select a single row, a small result or an omitted count. Continue past ineligible candidates. Preserve project scope, [search ranking and fallback](search.md), [injection order](injection.md), receipt ranges and [summary selection](summarizer-runs.md#previous-checkpoint). Use the project index for [list pages](daemon.md#list-pages) and aggregate [doctor](distribution.md#doctor) counts. Refresh statistics after committing the index migration and on the daemon tick with `PRAGMA analysis_limit=10000` and `ANALYZE`, then reset the limit. Keep this outside hook requests. A failed refresh cannot roll back a committed migration.

### Work order

[U220](decisions.md#u220). Write order (`seq`) is the clock of "what changed since you looked" and of one session's own chain. Work order (`occurred_ms`, then `seq`) is the clock of "which work is newer" wherever the answer decides what is injected or what the current state is. The bounded reads of checkpoints order by `occurred_ms DESC, seq DESC` on `memory_ckpt_worktree`, which holds `occurred_ms` before `seq` in each of its two groups (held and ordinary), and merge the groups in that order. Re-ranking the newest rows by `seq` would fail exactly in a backlog drain, where many late rows sit above the newest work. Displayed dates (the head line, the `since` filter, task timeline dates) and the ranked search order (`max(verified_ms, occurred_ms)`) read the work time.

| Use | Order |
| --- | --- |
| Start index, newest open tasks ([injection](injection.md#session-start-and-right-after-compaction)) | Work order |
| Handoff notice and its doctor line (newest live checkpoint per worktree, [delivery](delivery.md#session-start-notices)) | Work order; its expiry is work-based |
| "Previous session" analysis ([search](search.md#history-and-analysis)) | Work order |
| Task head and continuation | A write takes over a head only when its work time is not before the head's `occurred_ms`; otherwise it is written as an ordinary row (not held, no task) and the head stays |
| Count eviction (Lifetime rules item 8) | Work order: each branch protects its newest work, eviction takes the least; the row this write inserted is not evicted by it; held heads stay protected |
| Own previous checkpoint S, agent rows A, supersession up to S ([runs](summarizer-runs.md#previous-checkpoint)) | `seq`: one session writes in position order |
| Received handoff R | Receipt number: delivery time |
| Prompt delta and cursors, `list`, `memory_recall` without a query, prune and relinking, task timeline order | `seq`: change feed, record order and ancestry are write order; displayed dates are the work time |

## Lifetime rules

1. The recall paths (search, id lookup, injection, delta, checkpoint source check) share the live predicate. The condition is `state='active' AND expires_ms > :now AND project_id = :bound_project`. `:now` is the value obtained by the clock rule in item 7. The time of every write (`occurred_ms`, `created_ms`, `verified_ms`, `state_changed_ms`) is also stamped with `:now`, except the work time of a checkpoint (item 4). Forgotten rows are seen only through management paths outside recall.
2. Reads do not change memory. The injection record is left only in `metrics`, `session` and the delivery ledger (nonces and seq bounds, no text; a block sent again is rendered from live memory, so forget and purge apply to the ledger unchanged).
3. Decision write. It is done in one transaction, in the order below.
   1. Find the active row (the head) of the same `(project_id, topic_key)`.
   2. The retransmission check comes first: if an `event_id` tombstone exists or the row with that `event_id` is forgotten, return `forgotten`. If a row with the same `event_id` is live, finish with the retransmission rule of [Data model](#data-model) (same content: the first result; different: conflict). An expired head is treated as absent in the checks below (only the revision number continues). While a forward jump is pending, the rejection checks of steps 2 and 3 judge whether a `trust='user'` head or a tombstone (`until_ms`) is still live against `hw` instead of `:now`, so a jump cannot unlock them. Every other check, including the revision comparison and steps 5 and 7, uses `:now`, so a write after a real long gap starts a new chain instead of inheriting an expired head's dates. Until the jump is accepted, an agent write to a topic whose user-trust head or tombstone has really expired is still rejected; this is accepted, and `membaton prune` ends it at once by accepting the jump.
   3. Rejection: if an agent writes and the head has `trust='user'`: "This decision was entered through the CLI; change it with the CLI.". If an agent writes and a topic tombstone is live: "forgotten topic". If `expected_revision` is given and differs from the head's revision (0 if there is no head): a conflict and the current revision. It is checked only when the request gives it.
   4. UPDATE the head to `superseded`, then INSERT the new row. The new row gets `revision = head+1` (1 if there is no head) and a new `seq`.
   5. `chain_created_ms`: inherited if the head is live (`expires_ms > :now`); if there is no head or it has already expired, it starts anew at now.
   6. `branch` and `head_sha` are obtained by the daemon from the bound worktree as in the git rules of [scope-session.md](scope-session.md). git runs before the transaction is opened so that a slow git does not hold the write lock. They are not accepted as tool arguments.
   (After git runs, 1-5 and 7-9 are done in one transaction.)
   7. `verified_ms`: for the first row of a chain, `occurred_ms`. After that it changes to now only when written through the CLI, when the HEAD obtained in step 6 and the head's `head_sha` both exist and differ from each other, or when the write carries a verified user quote ([standing decisions](#standing-decisions)) on a live ordinary decision. Otherwise it inherits the head's value. An agent's `evidence` does not extend expiry. A quote renews only within the 365-day limit of item 8; an expired decision starts a new chain.
   8. Expiry: `min(verified_ms + retention.decision, chain_created_ms + 365 days)`. 365 days is a fixed absolute limit. A decision that must be kept beyond that is moved by a person to AGENTS.md or CLAUDE.md.
   9. [U104](decisions.md#u104) leaves `limits.decisions_per_project` off by default. With a finite cap count only live agent decisions of this project, standing ones included. At the cap reject an agent write that adds a live topic. A revision with no count increase remains possible under the usual rules. CLI decisions do not count. A rejection names the setting to raise or turn off and changes nothing, including tombstones. Never suggest forgetting another decision. See [invalid limits](settings.md).
4. Checkpoint write
   - Work time: `occurred_ms` and `verified_ms` of a checkpoint are its work time W, never after `:now`, and `created_ms` is `:now`; the summarizer's W comes from the group’s latest turn close ([source and bounds](summarizer-runs.md#work-time)), a `work_checkpoint` over MCP has W = `:now`. Expiry: `max(W + retention.checkpoint, :now)`, independent of the sources' expiry, so a row whose work-time deadline has passed is written already past expiry (hidden at once, physically deleted after `retention.grace`). A held (unfinished) checkpoint keeps its protected expiry and stores that deadline in `task.head_expires_ms`. `state_changed_ms`, `chain_created_ms`, supersession and forget times stay write times.
   - `work_checkpoint` accepts at most 50 `source_ids`, all live and in this project. Each write copies the title and topic of each direct source into `memory_source` once. Old summaries without sources stay that way.
   - The summarizer checks every [inherited checkpoint](summarizer-runs.md#previous-checkpoint) at selection and again in the write transaction. An eligible source belongs to this project, is `active` or `superseded` (even if expired), and has no existing `forgotten` ancestor with a `forget_root_id`. Follow `memory_source` from `memory_id` to `source_id` recursively with deduplication. A missing id ends that path. Limit eviction has no root. Tombstones play no part.
   - Source titles shown by `membaton show` ([cli.md](cli.md)) and `memory_get` ([mcp-tools.md](mcp-tools.md)), by one helper: the distinct titles of the checkpoint's `memory_source` rows, the 10 whose newest `source_id` is greatest, oldest first, then the number of the others. A title is the copy held in `memory_source`, so a pruned source can still show until cleanup (item 7).
   - `branch` and `head_sha` are obtained with git at write time, as for decisions.
   - On a new summary under [rule 1](summarizer-runs.md#previous-checkpoint), supersede the own inputs still active and every active summary (`sum-` event id) of that session and worktree up to the selected own summary's `seq` if present. Set `state_changed_ms` to `:now`. Other agent rows and the added handoff stay. Replays and rules 2 and 3 supersede nothing. An agent's `work_checkpoint` supersedes nothing and rejects an `event_id` beginning `sum-`; a later summary may supersede an agent's row. The limit eviction of item 8 runs after the supersession, so a retired row is superseded, not evicted. Superseded rows leave recall, injection and deltas; prune deletes them after `retention.grace` (item 7); forget and restore (item 5) handle them like any `superseded` row. Supersession deletes no `memory_source` row and does not cascade: a superseded row stays a source of its descendants until pruned, and what it said then stays only inside descendants that a person can still forget by their own ids.
   - An unfinished checkpoint is protected as a [task head](#tasks): it is inserted with the protected expiry and is not evicted by item 8. It takes over the head only when its W is not before the head's `occurred_ms` ([work order](#work-order)); a write that proves it continues a head with newer work is an ordinary row (not held, no task), frees nothing, and under an invalid cap counts as an increase.
   - Retire changes only an active checkpoint, setting `state='superseded'` and `retired_ms = state_changed_ms = :now`, without a tombstone or cascade. MCP requires a live checkpoint. A retired checkpoint stays eligible as an ancestor but is skipped when assembling new inputs.
5. forget
   - Target: an id or a topic. For a decision it is the whole chain (all rows of the same topic).
   - After checking the target and trust, compute the affected set in the same immediate write transaction as the forget. It includes every chain row and descendant the operation would newly mark. The confirmation value is the first 16 lowercase hex characters of SHA-256 of UTF-8 `forget|<project_id>|<target>|<id>:<state>,…`, target `id:<n>` or `topic:<normalized topic>`, affected rows in ascending id order. A mismatch returns a changed plan even when no others remain. Without confirmation, return a plan if any rows outside the chain would be marked. Otherwise proceed. A plan writes no memory or tombstone and gives the count of those others, their first 20 ids in ascending order, the remaining count and the value for confirmation.
   - A row that is already forgotten is skipped. In each row record `forgotten_from = previous state`, `state='forgotten'`, `forget_root_id = target row id` and `state_changed_ms`. It drops out of recall immediately.
   - Cascade: start with this project's checkpoints referencing any target id by `source_id` or the decision topic by `source_topic`. Recursively include checkpoints referencing those checkpoints, deduplicating and following links through all states. Of the rows found, those in state `active` or `superseded` become forgotten with the same `forget_root_id` and `forgotten_from` their state; `active` is a state, not a time, so an expired row not yet pruned is forgotten like any other. A row already forgotten keeps its root. It is the same scope as purge. Expiry and supersession do not cascade.
   - Tombstone: for a decision `('topic', topic_key)`; for a row that had an `event_id`, `('event', key)` with the key of Data model. `until_ms = now + retention.grace`. If one already exists, only `until_ms` is extended. While a tombstone is live, retransmission of the same `event_id` and an agent's write to the same topic are rejected.
   - An agent can forget only when every row of the chain has `trust='agent'`, and only live targets. For a topic target, `forget_root_id` is the chain row with the highest seq. Event tombstones cover the `event_id` of every row the forget marks, chain and cascade. The response also returns the ids and titles of the checkpoints forgotten by cascade that were active; the CLI also prints the ids of the superseded ones ([cli.md](cli.md)).
   - Restore before `min(coalesce(state_changed_ms, created_ms), expires_ms) + retention.grace`. Use the same deadline for `list`, `restore` and prune. All remaining forgotten rows of a root must still be within grace or the whole restore fails.
   - Restore by `forget_root_id` (`membaton restore`, [cli.md](cli.md), within the grace period; a root of another project is not found): puts the rows of that root back to the `forgotten_from` state (a superseded row to `superseded`) and removes the tombstone. It does not re-check ancestors: a restored row whose ancestor is still forgotten under another root is not an eligible source, though injection and recall show it, and a descendant restored after its forgotten ancestor was pruned is eligible. If, during the grace period, a person has written the same topic anew so that there would be two active rows, it does not restore and reports that fact. A limit eviction (root NULL) is not restored.
   - Only when no forgotten row has that root, restore may undo a retirement by checkpoint id. Before the same deadline, return the superseded retired row to `active`, clear `retired_ms` and stamp `state_changed_ms`. A forget-root restore preserves an earlier retirement, so undoing both takes two restores.
6. Purge (for when a secret was stored by mistake; CLI only)
   - `membaton forget --purge` ([cli.md](cli.md)) shows the rows first and deletes only when the rows computed in the delete transaction equal the planned ones. It immediately physically deletes the same target as forget (the chain and the cascade followed to the end), regardless of state. This includes dependent checkpoints that are already forgotten or were evicted by the limit. It also deletes every `memory_source` row that points to a deleted row by `source_id` or `source_topic`. The tombstone is left as with forget, so the topic key and the keys of the event ids stay in `tombstone` until its `until_ms`, when prune deletes them. This is to prevent an agent that knows the secret from writing again with the same topic or `event_id`.
   - Then the file cleanup runs: FTS5 `optimize` and `wal_checkpoint(TRUNCATE)` with a busy timeout of 200 ms instead of 5 s, restored to 5 s on every path, errors included, so a reader in another program blocks hooks at most that long. A cleanup that is blocked or fails after the delete has committed counts as incomplete, not as an error. If it does not finish (for example, another program has the DB open), it does not report success but reports "Data may remain in the DB files (.db, -wal). Close other programs that have the DB open and run `membaton prune`.".
   - The guaranteed scope is MemBaton's live DB files (`.db`, `-wal`). The user is told that values remaining in host conversation records and `VACUUM INTO` backups cannot be erased.
7. prune
   - Clock: every time `:now` is obtained (read, write, prune), the wall clock `w` is compared with `high_water_ms` (`hw`). Every write time is stamped with `:now`.
     - Normal (`|w - hw| ≤ 1 day`): `hw = max(hw, w)`, `:now = hw`. A small backward step does not revive expired items. If it was in a jump state, the state is cleared (a clock that was briefly wrong and came back).
     - Forward jump (`w > hw + 1 day`): read and write with `:now = w`. So after being off for a long time, items that actually expired in the meantime are hidden at once, and newly written items get their proper lifetime. Only physical deletion is suspended until the jump is accepted. If it was a brief glitch, rows written meanwhile are stamped with a future time, so their lifetime is longer by that much and the displayed dates are wrong. Nothing is deleted, so this is accepted. Such a row, whose work time is the jump's time, stays the newest work of its branch (first in the [work order](#work-order), and that branch's protected row against count eviction) until later work passes it; this is accepted too.
     - Backward jump (`w < hw - 1 day`): read and write with `:now = hw`. Expired items do not revive.
     - Jump state record: on first sight, record `jump_since_ms = w` and `jump_last_w_ms = w`. On each later call in the jump state, if `w - jump_last_w_ms > 1 day` or `w < jump_last_w_ms - 1 hour` (a new jump, or the machine was off or idle for more than a day), record `jump_since_ms = w` anew; then set `jump_last_w_ms = w`.
     - Accept: if the jump state has not cleared and `w - jump_since_ms ≥ 1 hour`, accept with `hw = w` and hold physical deletion with `prune_hold_until_ms = w + 24 hours`. If the user runs `membaton prune`, it is accepted immediately (the hold is the same). A gap of more than a day while the jump is pending restarts the window, so acceptance then needs another hour of use; until then only physical deletion waits, because reads and writes follow the forward or backward rule above. If the machine is off for more than a day before every session, each session starts a new jump, so physical deletion keeps waiting (expired rows stay hidden but remain in the DB) until two sessions less than a day apart follow the 24-hour hold.
     - Order on each call: the normal check, then the jump state record (including re-recording), then the update of `jump_last_w_ms`, then the accept check.
     - If a wrong clock was accepted and later corrected, it is accepted again as a jump in the opposite direction. There is no physical deletion during the 24-hour hold. If a backward jump is accepted, the items that looked expired while the clock was wrongly ahead and the items that actually expired in that interval reappear together. They cannot be told apart, so this is accepted and written in the user documentation. If the wrong clock persists for more than 24 hours after acceptance, the two cannot be told apart, so that clock is followed.
     - The monotonic clock is not used (whether sleep time is included differs by platform).
     - "Latest" and "oldest" never read the wall clock: they are decided by `seq` or, where the [work order](#work-order) says so, by `occurred_ms` and then `seq`.
   - Physical deletion targets: rows for which `retention.grace` has passed since expiry or a state change (a row without `state_changed_ms` counts from `created_ms`); standing rows after `retention.standing_grace` ([deadlines](#standing-decisions)). Nothing is deleted before `prune_hold_until_ms`. If any memory or tombstone row was deleted, the file cleanup of item 6 runs. A prune that ran its deletion records `meta.last_prune_ms`.
   - Before deletion in the prune transaction, process doomed rows in ascending `seq`. For each child of such a row copy its links to surviving parents and all links with `source_topic` (including missing decisions), keeping titles and ignoring conflicts on `(memory_id, source_id)`. Older doomed parents have already passed their links on. The child's link to the deleted row stays, and the deleted row's outgoing links cascade away. Purge removes the descendants themselves (item 6).
   - Missing-source cleanup after deletion visits each checkpoint that referenced a deleted row. Among missing sources keep the greatest `source_id` per topic so a later revision still reaches the checkpoint, and the ten greatest ids without topics for their titles. All links to existing sources stay.
   - The transaction selects the exact due memory ids once, ascending by `seq` through `memory_live`, and reuses them for the relinking above, the affected children, the tasks whose heads are due, the `rst_` and `seg_` marks and the deletion, with no id list across transactions. The single post-commit FTS and WAL cleanup of item 6 stays, and its incomplete outcome is independent.
   - Auxiliary tables. Fold, then prune `standing_event`, `notice_issued` and `notice_seen` as [delivery.md](delivery.md#session-start-notices) orders. Prune `metrics` and `summary_log` rows older than 30 days, `delivery` rows served more than 7 days ago, unreferenced `scope` rows and expired tombstones. Keep auxiliary rows during a forward jump or deletion hold.
   - Delete digest rows when consumed or [dropped by age](summarizer-runs.md#turn-retention), leaving content-free identity marks with expiry `closed_ms + retention.checkpoint`. Sweep expired marks before adding marks for that look. Opt-out and [session exclusion](scope-session.md#session-exclusion) clear both rows and marks. An older transcript checkpoint may retain its verified [excerpt range](#tasks).
   - Both automatic and explicit prune consider session rows only after 30 days without a hook. Preserve pending, retrying, held, in-flight and live sessions, unconsumed turns, unexpired identity marks and unexamined legacy state. Check file and process state outside the write lock. Keep uncertain candidates. Require proof of host exit for an open turn, so a row with no recorded process can remain indefinitely. For closed turns without a recorded process use the [quiet interval](summarizer-runs.md#session-state). In the transaction recheck host, session, hook sequence, offset, age and absence of unsent state. Log expiry never clears progress. These exclusions do not extend memory lifetimes or block forget and purge.
   - Runs: the daemon's tick, right after it starts serving and then hourly ([daemon.md](daemon.md)), and `membaton prune` ([cli.md](cli.md)).
     - The tick never records or accepts a jump: when the wall clock is more than a day from `hw` it skips prune without calling the clock rule, so acceptance still needs an hour of use. It runs the file cleanup only after deleting rows.
     - `membaton prune` accepts a pending jump at once (the hold is the same) and runs the file cleanup on every path, including a settings stop and a hold, deleting nothing itself there; so it finishes what an earlier incomplete purge left.
   - Settings: the daemon loads `settings.json` once at start and keeps the result, errors included. Prune runs only when that start load had no error and the file, reloaded only to check it, loads without error and with the same `retention.*` ([settings.md](settings.md): memory is never deleted by values other than the user's). Otherwise it stops, before the clock rule, with "settings error" (adding "; fix it, then run `membaton daemon stop`" when the start load had the error) or "settings.json changed since the daemon started; run `membaton daemon stop`". Deletion uses the daemon's loaded values, the same `retention.grace` that dates "restorable until" ([cli.md](cli.md), `list`).
8. `limits.checkpoints_per_worktree` defaults to `"off"` ([U104](decisions.md#u104)). Only a finite cap triggers count eviction. On a checkpoint write, after supersession, protect each branch's newest work (greatest `occurred_ms`, then `seq`; NULL and `(unknown)` grouped together), the held heads and the row this write inserted. Evict the unprotected live rows with the oldest work (least `occurred_ms`, then `seq`) until the count fits the greater of the cap and the protected count ([work order](#work-order)). Mark them forgotten with `forget_root_id` NULL in the same transaction. A setting change alone never evicts. [Warning thresholds](distribution.md#doctor) never reject or evict.
9. Changing a retention period in settings applies from new records on. Existing rows change only through `membaton retention apply` ([cli.md](cli.md)), which shows its plan before its question in the same run (`--dry-run` shows it without the question):
   - It recomputes `expires_ms` of every active ordinary row whose `expires_ms > :now` by the write rules of items 3.8 and 4 (standing decisions and protected task heads are never recomputed); expired, superseded and forgotten rows are untouched, so nothing revives. A result at or before `:now` is stored as `:now`: the row is hidden at once and physically deleted after `retention.grace`. There is no undo, and a later apply never touches that row again.
   - It refuses during a pending clock jump or before `prune_hold_until_ms`, and under prune's settings stop (item 7).

## Standing decisions

[U100](decisions.md#u100), [U101](decisions.md#u101) and [U105](decisions.md#u105). A **standing** decision (`memory.standing=1`) is an agent-written decision that the user's own verified words marked lasting. Its `expires_ms` is the end of year 9999 (`253402300799999`), it is excluded from expiry and retention recalculation, and it leaves `active` only through a new revision or the user's verified reversal. The CLI, the summarizer, `work_checkpoint`, files, the web and tool output never create, change, retire or restore one. Other lasting rules belong in AGENTS.md or CLAUDE.md ([D4](decisions.md#d4)).

- **Evidence.** A quote is *verified* when [typed user text](transcript.md#typed-user-text) of the bound session contains it. It is *strong* when its source is an identified interactive session and the whole input was at most `limits.standing_quote_text_max` characters. Promotion and repeat evidence need a strong quote; renewal, change, demotion, reversal, restoration, forget and conflict labels accept any verified quote. `attest_sha` is the SHA-256 of the redacted, normalized user text with host and session. A quote, transcript text or digest is never returned, shown or logged; a failed check logs only a fixed code.
- **Pair.** A write names the topic's pair: `expected_revision` and `expected_state` (`active` for a live or expired head, `retired` within grace, `none` when absent, revision 0). It is compared to the topic, never to a displayed row; an unknown state is refused; without `expected_state` an ordinary upsert keeps its revision-only check. Answers carry `current_revision` and `current_state`.
- **Promotion.** `standing: true` on a new or ordinary topic needs a strong quote and the pair. A missing, failed or weak quote on an unprotected topic falls back to an ordinary decision, reporting `standing: false`, a fixed `reason` and the actual expiry; a stale pair refuses the write. With no flag, each strong verified upsert of the same ordinary decision counts once per distinct `(host, session)` (identity: project, topic, live chain, identical stored title and body; evidence-only edits keep it, a changed identity, expiry, retirement, demotion, forget or purge resets it). When the distinct count reaches `limits.standing_repeat_sessions` and the span between the earliest and latest first verification reaches `limits.standing_repeat_gap`, the write promotes in its transaction, bound to the head seen before transcript I/O. Reads, revisions, deliveries, checkpoints, references and summaries never count or renew. `standing: false` adds no evidence and prevents promotion.
- **Standing topic.** A live standing head, or one retired within grace, protects its topic; older superseded rows never revive it, and the revision continues from the newest retained non-forgotten row. Change, retire, restore or forget needs a verified quote and the matching pair, with no fallback. An edit keeps it standing unless `standing: false` demotes it, which starts a new ordinary chain. A retired head returns only by an explicit quoted restoration. A live CLI head keeps its CLI protection.
- **Admission.** One immediate transaction admits a promotion or restoration only if the live standing count stays within `limits.standing_per_project`, the `added` and `restored` events newer than `now - limits.standing_window` number fewer than `limits.standing_per_project_window`, and a finite `limits.standing_per_session` has room (`session.standing_promotions` counts successful promotions, also when unlimited, and resets only when the session row is pruned). Editing a live head adds nothing. Retire, demote, forget, purge, acknowledgement and cleanup never refund a slot. Future event times count; during a pending clock jump the earlier of wall time and the high-water mark dates the window and the repeat gap. An over-limit restore is refused unchanged; a blocked promotion stays ordinary under the [agent decision cap](#lifetime-rules) (item 3.9), which also counts new standing topics and restorations. Lowering a limit never demotes. An invalid [policy](settings.md) admits nothing.
- **Replay.** The requested standing intent is part of `payload_sha` (hashes of writes without it are unchanged); raw quotes never are. A replay returns the stored result, with a fixed outcome code in `standing_note`, and changes no evidence or count; a different intent conflicts.
- **Other paths.** `memory_forget` retires a decision, or forgets a chain holding standing history, only with a verified quote and the pair, keeping the cascade, plan and tombstone rules. The CLI refuses `decision add` on a standing topic, `forget` of a standing chain (a secret needs `forget --purge`, which precedes everything) and `restore` of a root holding a standing row; CLI `retire` stays checkpoint-only and `retention apply` changes only ordinary live rows. The admin routes call the same policy functions.

**Retirement.** A revision supersedes the head. A verified user reversal through `memory_forget` with `retire: true` supersedes the live decision with `retired_ms = :now`, without tombstone or cascade, and sets `decision_retired=1` (cleared on replacement, the departure time kept). Neither forget nor restore moves an earlier `retired_ms`; forget's grace and purge take precedence. Rows leaving `active` stay out of recall and injection:

| Row | `memory_get` state | Deleted at | Back by |
| --- | --- | --- | --- |
| Ordinary, expired within grace | `expired` | `expires_ms + retention.grace` | A rewrite starts a new chain |
| Ordinary, retired | `retired` | `retired_ms + retention.grace` | A plain rewrite |
| Ordinary, superseded | none | as for any superseded row | none |
| Standing, retired head | `retired` | `retired_ms + retention.standing_grace` | Restoration: a rewrite with a quote and the pair (`retired`), within the standing limits |
| Standing, superseded | `superseded` | `retired_ms + retention.standing_grace` | Head active: its text as a verified new revision (`active`); head retired: as above |
| Forgotten | none | forget's grace | `membaton restore` |

**Labels.** Conflicts, drift and age only label; nothing is deleted by time. A standing `[reverify]` ([injection.md](injection.md#labels)) means a conflict flag, drift in any worktree, or `inject.stale.standing_review_after` since `verified_ms` (the tick sets the `age` flag once); a standing row never shows `[expiring]`. At a new HEAD of a live worktree the daemon checks the relative [path tokens](summarizer-runs.md#output) without `..` of standing decisions outside the connection and revalidates HEAD, worktree and row: `NotFound` sets drift for that worktree, all found clears it, reparse points and access errors supply no evidence. Conflict flags come only from [summarizer conflicts](summarizer-runs.md#output). Each admission and change writes a `standing_event` (`added`, `changed`, `demoted`, `retired`, `restored`, `flagged` for the first flag of a kind, `unflagged` for the last drift flag cleared), kept 30 days whatever the acknowledgement or memory deletion; [notices](delivery.md#session-start-notices) read them.

## Tasks

[U122](decisions.md#u122) as amended by [U125](decisions.md#u125) to [U138](decisions.md#u138). A task is one independent line of unfinished work of a worktree: a stable number (shown `T<n>`, never confusable with a checkpoint id), a short name, a status and a reference to its latest eligible checkpoint, its **head**. The body stays once in `memory`.

- **Scope.** A task takes its project and worktree only from its exact current head. Every read and write (controls, grouping, continuation, closure, restore, notices, pages, counts, asynchronous completions) checks the requested project, worktree, checkpoint kind and the two-way task association, even for an explicit number. A missing or mismatched head grants nothing. An [excluded session](scope-session.md#session-exclusion) cannot select, read, change or seed tasks.
- **Protection.** An *unfinished* checkpoint has nonempty sanitized `open` or `next` work. The latest eligible unfinished checkpoint of a task is inserted with `expires_ms = 253402300799999` and its ordinary deadline is stored once in `task.head_expires_ms`. It is exempt from expiry, `retention apply` and count eviction: above a finite `limits.checkpoints_per_worktree` protected rows may exceed the cap (doctor warns with counts, saves continue, the newest live row per branch stays protected too). A skip, failed or partial result, or a checkpoint with neither field, never closes or replaces unfinished work.
- **Continuity.** A write continues a task only by an explicit user selection or, without it, by the exact nonempty normalized goal of the task plus proven input: the session's own current head, or for another session a [whole delivered](delivery.md#the-ledger) checkpoint of that task. Topic similarity, recency, branch, preview, hit or source id alone never merge. A valid unfinished successor becomes the sole head atomically; the former head becomes `superseded` with ordinary grace from that moment and a direct source link, and drops out of search, injection and new inputs. A [group](summarizer-runs.md#when-a-run-starts) whose captured selection no longer matches at apply has its result stored apart (`seg_<id>` mark) and overwrites neither task. A retried write creates no second task.
- **End of protection.** Explicit closing returns the active head to ordinary retention and removes it from open results; if the stored ordinary deadline has passed, ordinary grace starts at the closure. Forget, purge and expiry win over undo. `membaton restore` within grace returns protection only to the exact last protected head of a still-open task with no successor or closure; a purged successor never reinstates an earlier head. Close is not delete; rename changes only the label; grouping and splitting change navigation links only and keep ids, heads, sources and lifetimes.
- **Idle closure.** [U220](decisions.md#u220), amending the protection of [U122](decisions.md#u122) and [U136](decisions.md#u136) for tasks nobody touched. `task.touched_ms` is set to `:now` when a user renames or groups the task, or selects it by a [control](hosts.md#first-line-controls) or an automatic selection (the selection control, a single open task chosen on "continue", the handoff recheck); each served selection sets it again, never earlier, since the touch is written only after the block is placed, past the point where a failed send undoes the selection. Ungroup, split, analyze, timeline, detail, a continuation by goal and proven input and the re-send of a missed block do not touch. The field is never cleared. An open task (`closed_ms` null) with `touched_ms` null whose active held head has `occurred_ms + retention.task_idle <= :now` (no successor for that long) is closed as an explicit closure is (End of protection): the head returns to ordinary retention with its own deadline, raised to `:now` when it has passed; nothing is deleted or forgotten. The daemon tick does it ([daemon](daemon.md)) after a prune that ran, so item 7's settings stop, hold and clock rules apply (`retention.task_idle` is a `retention.*` key), in pages of 200 task ids, each page its own short transaction, until none is left, and writes one `hook.log` line with the count; no notice is shown. Tasks open at the installation fall under the rule from the first tick. A touched task keeps its protection until the user closes it. The walk reads open tasks and their heads by primary key and needs no index.
- **Migration to schema 9.** Every active, unexpired unfinished checkpoint becomes the protected head of its own task (never regrouped by name; expired, retired, superseded, forgotten and purged rows are not revived), keeping bodies, provenance, receipts, offsets and hashes.
- **Reads.** A task name matches by whitespace-delimited word, ignoring ASCII case with equal word counts, when the candidate is only ASCII and precomposed Hangul; any other name uses the full normalization. The open-task and latest-head reads (newest work first, [work order](#work-order)) merge the protected and the ordinary group of `memory_ckpt_worktree` (protected: `expires_ms = 253402300799999`), never sort a whole worktree, never load bodies to count, and prefer a live head over one in grace. The prompt delta merges the eligible active decisions with at most the selected task's current checkpoint, read by primary key.
- **Excerpt ranges.** Digest checkpoints have no range. For a verified whole-record range of an older checkpoint, `memory_range` keeps offsets, the parser version and two 32-byte SHA-256 values (range and path binding), never text or a path; rows with unverifiable boundaries, identity, retention or consent get none. Only an explicit [session analysis](search.md#history-and-analysis) reads the range, outside the connection and within 600 ms measured from the start of verification: same session, project and worktree, unchanged binding, complete bytes and digests, no excluded, ambiguous, copied or rewritten source, and every cited standing decision still live. The parser version of a range must be the current one; a range stored under parser 6 or 7 also stays valid under parser 8 and no other earlier version does, because every line of such a range gives under parser 8 the same items or none: the only changed record, `api-request-blob`, yields no text in any version, a line that is now unknown yields nothing, and a line that is now ambiguous gives the whole range none ([transcript](transcript.md)). A rewind permanently invalidates the reference. This includes a cursor reset when the [lineage scan](summarizer-runs.md#lineage-scan) finds the file missing. If the path moves away and back without a rewind, full reverification is still required. Forget, retire or purge of the checkpoint or any descendant withdraws its ranges, and restoring a withdrawn source never recreates a range. Excerpts are short, sanitized user or assistant text, never interactive evidence; on any failure or timeout none is shown and the saved state is returned.

## Backups and logs

[U102](decisions.md#u102). The tick, after a prune that ran (its settings stop, hold and clock skip apply, and only while `settings.json` still holds the values the daemon started with), deletes migration backups older than `retention.backup`. Only exact names directly beside the database count: `membaton.db.v<N>-<ms>.bak`, or `-<i>.bak` after a collision. Both the name's time and the file's modification time must be older than the setting (a future name time is skipped), neither the folder nor the file may be a reparse point, and the file is opened with delete access and no sharing and deleted through that handle. The live database, `-wal`, `-shm` and every other file are never touched, and each deletion is named in `hook.log`. A snapshot can still hold text forgotten or purged since; [doctor](distribution.md#doctor) shows the backups' count, bytes and oldest age with that warning. Doctor also shows the size of `logs_2.sqlite` and of rotated `sandbox.<YYYY-MM-DD>.log` files in MemBaton's own Codex home; MemBaton deletes none of them and never touches the user's Codex home, because Codex maintains them.

## Memory language

- Rule: model-written memory (`trust='agent'`: summarizer checkpoints, MCP `decision_upsert` and `work_checkpoint`) is in English or the user's language. `decision add`, the user's own, is not checked. An MCP write that violates is rejected ([mcp-tools.md](mcp-tools.md)); a summarizer answer that violates gets one corrective call and then has the violating items left out ([summarizer-runs.md](summarizer-runs.md), Output).
- The user's language is read once at daemon start: `GetUserDefaultLocaleName` gives the locale name (a returned length of 0 is a failure) and `GetLocaleInfoEx` with `LOCALE_SENGLISHLANGUAGENAME` its English name. A failure, or English, means English only. Debug builds use `MEMBATON_TEST_LOCALE` instead when it is not empty; release builds ignore it ([settings.md](settings.md)). No setting changes it.
- Scripts: a character counts for its Unicode Script property value (Latin, Hangul, Han, Hiragana, Katakana, Cyrillic and so on, each its own script); Common, Inherited and Unknown are not counted. The values come from the static table `src/language/scripts.txt`, generated by `scripts/gen_scripts.py` (`python -B -I scripts/gen_scripts.py <Scripts.txt> <out>`) from one Unicode version's `Scripts.txt` and committed; its first line names that version, a contract value. A newer Unicode version is taken only by a change that regenerates the table and reruns the language fixtures.
- Allowed: Latin plus, by the locale's language subtag: `ko` Hangul; `ja` Hiragana, Katakana and Han; `zh` Han; `ru`, `uk`, `be`, `bg`, `mk`, `kk`, `ky`, `mn` and `sr` (unless the locale name holds `Latn`) Cyrillic; `el` Greek; `hy` Armenian; `he` Hebrew; `ar`, `fa`, `ur` Arabic; `hi`, `mr`, `ne` Devanagari; `th` Thai. Any other subtag allows Latin only; a language is added by a table row.
- Check: the unit is one memory as it would be stored, after sanitization, redaction and fitting: a decision's title and body together, a checkpoint's goal and its JSON body. It violates when one script outside the allowed ones has 3 or more characters. Limit: a third language in Latin script is not detected.
