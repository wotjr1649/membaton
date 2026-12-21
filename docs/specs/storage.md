# Storage

This file is the contract for MemBaton's database schema and the lifetime rules of stored memory.

## Data model

All times are integer UTC milliseconds.

```sql
PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON;
PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;
CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT);
  -- schema_version, tokenizer_version, next_seq, high_water_ms, jump_since_ms, jump_last_w_ms, prune_hold_until_ms, last_prune_ms,
  -- summary_notice_<none|list|leftover|vendor|login>_<claude|codex>, summary_notice_<stop|limit>_<backend>_<claude|codex>,
  -- summary_stop_cause_<backend>, summary_stop_ms_<backend>, summary_limit_until_<backend>, summary_vendor_since, summary_vendor_backend, summary_vendor_open,
  -- summary_breaker_<backend> ({streak, until, reason}: the fixed breaker, summarizer-runs.md), summary_label_<session digest>_<safe label digest>, summary_bind_<digest> (summarizer-runs.md),
  -- summary_claude_login_deleted, summary_codex_home (link target, or "fallback"), summary_catalog_src (cache mtime, model, codex path and mtime) (summarizer-runs.md),
  -- mcp_era_claude, mcp_era_codex, scrub_cleanup (below),
  -- exclude_session_<digest>, exclude_default_<host>_<worktree_id>, summary_mid_<digest> (scope-session.md), day_window (the notice day, cli.md#local-time),
  -- handoff_retention_ms (the `retention.checkpoint` the daemon loaded, in milliseconds; Handoff documents)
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
  start_served INTEGER NOT NULL DEFAULT 0,                              -- 1 once a session-start answer was served (delivery.md)
  summary_item INTEGER NOT NULL DEFAULT 0,                              -- legacy completion and rebase only
  retry_reason TEXT,
  hold_reason TEXT, hold_record_sha TEXT, hold_settings_sha TEXT,
  wait_id INTEGER, wait_reason TEXT, wait_ack_id INTEGER,               -- the wait episode and its acknowledgement (delivery.md)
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
  forget_root_id INTEGER,                                -- the row where forget started. NULL: no root, never restored
  revision INTEGER NOT NULL,                             -- previous + 1 within the same topic
  chain_created_ms INTEGER NOT NULL,                     -- creation time of the first row of the chain
  host TEXT NOT NULL, session_id TEXT, event_id TEXT, payload_sha TEXT,
  branch TEXT, head_sha TEXT, evidence TEXT,             -- branch and head_sha are filled in by the daemon
  occurred_ms INTEGER NOT NULL, verified_ms INTEGER NOT NULL, created_ms INTEGER NOT NULL,   -- decision: the write time; a legacy checkpoint: occurred_ms = verified_ms = the work time, created_ms the write time (Lifetime rules item 4)
  expires_ms INTEGER NOT NULL, state_changed_ms INTEGER,
  retired_ms INTEGER,                                                 -- explicit retirement: a decision's, or a legacy checkpoint's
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
  memory_id INTEGER,                                                    -- unused: NULL in every row written now; no foreign key
  PRIMARY KEY(host, session_id, nonce));
CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, occurred_ms, seq, expires_ms) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_ckpt_branch ON memory(project_id, worktree_id, branch, seq) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_ckpt_session ON memory(project_id, worktree_id, host, session_id, seq) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_dec_trust ON memory(project_id, trust, verified_ms, seq) WHERE kind='decision' AND state='active';
CREATE INDEX memory_delta ON memory(project_id, seq, host, session_id, expires_ms) WHERE kind='decision' AND state='active';
CREATE INDEX summary_log_at ON summary_log(at_ms);
CREATE VIRTUAL TABLE memory_fts USING fts5(fts_text, content='memory', content_rowid='id');
-- memory_fts sync triggers (ai/ad/au). Turn on the FTS5 'secure-delete' option (persisted in the DB)
```

A fresh database uses schema 13. The listing shows every object in its final form. Schemas 8 through 11 extend the preceding schema; schema 12 drops what no code path needs; schema 13 adds the handoff document and drops the task objects of schema 9.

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
CREATE INDEX standing_order ON memory(project_id, verified_ms, seq) WHERE kind='decision' AND state='active' AND standing=1;
CREATE INDEX decision_history ON memory(project_id, topic_key, revision) WHERE kind='decision';
CREATE TABLE notice_seen(host TEXT NOT NULL, scope_id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('expiry','handoff','standing')), mark INTEGER NOT NULL,
  held INTEGER NOT NULL DEFAULT 0, held_upto INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(host, scope_id, kind));
CREATE TABLE notice_issued(id INTEGER PRIMARY KEY,   -- from meta.next_seq
  host TEXT NOT NULL, session_id TEXT NOT NULL, kind TEXT NOT NULL, scope_id TEXT NOT NULL,
  mark INTEGER NOT NULL, issued_ms INTEGER NOT NULL);
-- schema 10: prompt digest
ALTER TABLE summary_log ADD COLUMN prompt_sha TEXT;   -- summarizer-runs.md#prompt-digest; NULL for a row of no call
-- schema 11, turn digests and missed work
CREATE TABLE turn(host TEXT NOT NULL, session_id TEXT NOT NULL, turn INTEGER NOT NULL,
  rid TEXT,
  prompt TEXT, prompt_spans TEXT, answer TEXT, answer_spans TEXT, quiet INTEGER NOT NULL DEFAULT 0,
  captured_ms INTEGER NOT NULL, closed_ms INTEGER, version INTEGER NOT NULL DEFAULT 0,
  worktree_id TEXT NOT NULL,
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
-- schema 12 (U227): the session table and the index list above already leave these out
ALTER TABLE session DROP COLUMN summary_record_sha;   -- also summary_more, block_len, block_parser, fault_end_offset, fault_end_item,
                                                      -- fault_prefix, fault_backend, fault_phase, open_call_ms, wait_day, wait_issued_day, wait_ack_day
DROP INDEX summary_log_session;                       -- only the removed hourly call count used it; summary_log_at stays
-- schema 13 (0028, U234): the living handoff document, see Handoff documents
CREATE TABLE handoff(worktree_id TEXT PRIMARY KEY, project_id TEXT NOT NULL,        -- one per worktree, checked against its project on every read and write
  goal TEXT NOT NULL DEFAULT '', goal_host TEXT, goal_session TEXT, goal_ms INTEGER, goal_source INTEGER,   -- the goal and its writer
  revision INTEGER NOT NULL, base_rev INTEGER NOT NULL,                              -- the last edit, and where the current content began; both from meta.next_seq
  updated_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL, host TEXT NOT NULL);     -- the last edit's :now and updated_ms + retention.checkpoint; the last edit's host
CREATE INDEX handoff_project ON handoff(project_id);
CREATE INDEX handoff_goal_author ON handoff(goal_host, goal_session) WHERE goal_session IS NOT NULL;
CREATE TABLE handoff_item(id INTEGER PRIMARY KEY, worktree_id TEXT NOT NULL REFERENCES handoff(worktree_id) ON DELETE CASCADE,   -- id from meta.next_seq
  section TEXT NOT NULL CHECK(section IN ('changed','agreed','tried','open','next')),
  text TEXT NOT NULL, host TEXT NOT NULL, session_id TEXT, written_ms INTEGER NOT NULL,
  source_memory_id INTEGER);                                                          -- the checkpoint a migrated item came from; no foreign key
CREATE INDEX handoff_item_worktree ON handoff_item(worktree_id, id);
CREATE INDEX handoff_item_author ON handoff_item(host, session_id) WHERE session_id IS NOT NULL;     -- session exclusion
CREATE INDEX handoff_item_source ON handoff_item(source_memory_id) WHERE source_memory_id IS NOT NULL; -- forget
CREATE TABLE handoff_rev(worktree_id TEXT NOT NULL, revision INTEGER NOT NULL,       -- one row per applied edit, no text
  actor TEXT NOT NULL CHECK(actor IN ('agent','summarizer','user','migration')), host TEXT, session_id TEXT,
  removed INTEGER NOT NULL DEFAULT 0, goal_changed INTEGER NOT NULL DEFAULT 0, cleared INTEGER NOT NULL DEFAULT 0, at_ms INTEGER NOT NULL,
  PRIMARY KEY(worktree_id, revision)) WITHOUT ROWID;
CREATE INDEX handoff_rev_at ON handoff_rev(at_ms);
CREATE TABLE handoff_event(worktree_id TEXT NOT NULL, key TEXT NOT NULL,             -- key: the digest of the event id (event_key)
  payload_sha TEXT NOT NULL, revision INTEGER, at_ms INTEGER NOT NULL,               -- revision NULL: the edit changed nothing
  PRIMARY KEY(worktree_id, key)) WITHOUT ROWID;
CREATE INDEX handoff_event_at ON handoff_event(at_ms);
ALTER TABLE session ADD COLUMN doc_seen INTEGER NOT NULL DEFAULT 0;    -- delivery.md
ALTER TABLE session ADD COLUMN doc_served INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN doc_owed INTEGER NOT NULL DEFAULT 0;
ALTER TABLE delivery ADD COLUMN doc_rev INTEGER;
```

- The schema 2 migration drops `session.start_head`, `session.start_status_hash` and `session.nudged` and adds the columns and `summary_log` of [summarizer-runs.md](summarizer-runs.md), after the backup of [daemon.md](daemon.md). Existing session rows get `summary_offset` NULL (set by an UPDATE after the column is added): the first hook that stores their transcript path sets the offset to the end of the file's last complete line (after the last LF), so history from before the upgrade is not summarized.
- Schema 3 (the delivery guarantee, [delivery.md](delivery.md)) adds the table `delivery` and the column `session.start_served`, after one `VACUUM INTO` backup as above, and sets `start_served = 1` on every existing session, so none gets a second start injection. The version is checked again inside the write transaction, so two processes that open the old schema migrate it once.
- Schema 4 (the ledger column of [delivery.md](delivery.md)) adds `delivery.memory_id`, after the same one `VACUUM INTO` backup, in the write transaction that checks the version again; a database of schema 1, 2 or 3 runs its earlier steps first. Existing rows get NULL: there is no backfill, since seq bounds cannot name what a start block carried. An older executable refuses a schema 4 database, as for earlier migrations.
- Schema 5, after the same backup and version check, creates the two `memory_source` indexes and reduces the former transitive closure to direct links. Visit checkpoints by descending id and their sources by descending `source_id`. Drop a covered source, otherwise keep it and mark its own sources covered. Older checkpoints still have their original links at that point. Then run item 7's missing-source cleanup on every checkpoint. Add `memory.retired_ms` and a receipt column on `session` that schema 13 drops (both initially NULL), raise `next_seq` to at least `max(delivery.rowid) + 1` and set the version, all in one write transaction. Existing receipt numbers, states, hashes and tombstones stay. Earlier schemas migrate in order, failures roll back, and older executables refuse schema 5.
- Schema 6 (the `abandoned` state, [delivery.md](delivery.md)) rebuilds `delivery` with `abandoned` in its state `CHECK`, every column and `rowid` copied as is and `next_seq` never lowered, in the write transaction that checks the version again; a failed migration rolls back to the old schema. A database of schema 1 to 5 runs its earlier steps first, and an older executable refuses a schema 6 database.
- Schema 7 adds session fields for [ordered summarization, retries, holds and open turns](summarizer-runs.md) and [wait receipts](delivery.md#summary-wait-notices), plus the seven indexes above. Existing rows and receipt numbers survive. Run earlier steps in order after one backup, rechecking the version in the immediate write transaction. Roll back a failed migration. An older executable refuses schema 7.
- Schema 8 adds [standing decisions](#standing-decisions) and the [notice](delivery.md#session-start-notices) state, schema 9 the task objects (schema 13 drops them) and rebuilds three indexes for the bounded reads, whose final forms the listing shows. A new database starts at schema 13 with 2 KiB pages, requested before WAL starts and only on an empty file; existing databases and backups keep their page size, with no conversion. Each step runs after the same single backup, rechecking the version in the immediate write transaction. Existing rows, ids, receipts, positions and holds survive; existing decisions start ordinary with no attestation, and existing unfinished checkpoints become protected task heads until schema 13 releases them. A failed migration rolls back and an older executable refuses schema 8 and 9.
- Schema 10 (late summaries, [U220](decisions.md#u220)) recreates `memory_ckpt_worktree` with `occurred_ms` before `seq` for the [work order](#work-order) reads and adds `summary_log.prompt_sha` and the task touch time that schema 13 drops with the task table. It runs after the same single backup with the version rechecked in the immediate write transaction, and no row, id, receipt or position changes. Rows written before it have equal write and work time, so their order is unchanged. An older executable refuses schema 10; returning to it means restoring the pre-upgrade backup ([U216](decisions.md#u216)).
- Schema 11 ([U226](decisions.md#u226)) migrates databases from schemas 1 through 10 in sequence, after the pre-migration backup. Concurrent openers recheck the version in one immediate transaction. A failure rolls back all migration steps. Preserve existing ids, receipts, holds and positions. Set `session.legacy` for every stored path or active old state, including a NULL position, for [one-time consumption](summarizer-runs.md#legacy-pending-work). An older executable cannot open schema 11. Restoring the pre-migration copy is manual and loses every change since the copy.
- Schema 12 ([U227](decisions.md#u227)) runs after schema 11 in the same single write transaction, behind the same single backup, with the version rechecked under the write lock and the migration indexed flag set; every older schema passes through 11 first, and a fresh database runs the whole chain. It drops the thirteen `session` columns and the index `summary_log_session` named above. A session that used any of the columns was flagged `legacy` by schema 11, and the legacy guard keeps pruning off it, so the columns hold nothing a current code path needs. Every other column, row, id, receipt and position is unchanged, and `summary_item`, the live retry, hold and pending columns, `wait_id`, `wait_reason`, `wait_ack_id`, `turn_gen` and `legacy` stay. A failure rolls back every step. An older executable refuses schema 12 untouched; the way back is restoring the pre-upgrade backup by hand, which loses every change made since that copy.
- Schema 13 ([U234](decisions.md#u234)) runs after schema 12 in the same single write transaction, behind the same single backup, with the version rechecked under the write lock; every older schema passes through 12 first, and a fresh database runs the whole chain and seeds nothing. It adds the handoff objects above, then seeds the documents ([Handoff documents](#handoff-documents)) as one edit at the clock rule's `:now` for the wall clock (the rule's value computed read only, so a backward jump gives `high_water_ms`, a pending jump what the rule would answer at that moment, and no clock key is written) by actor `migration`, living `retention.checkpoint` of the settings file beside the database (30 days when it cannot be read) from then, and appends one `hook.log` line with the counts. The seed reads the task rows; in the same transaction, after it:
  - A checkpoint row that holds the protected expiry (`253402300799999`) gets `expires_ms = max(task.head_expires_ms of the task whose head it is, :now + retention.checkpoint)` (a row that is no head: `:now + retention.checkpoint`), with the `:now` and retention of the seed, so it expires and is pruned by the ordinary rules ([Lifetime rules](#lifetime-rules) item 4). No other row changes expiry.
  - Pending and missed `delivery` rows whose `source` is `task` or `finished` become `withdrawn`; `notice_seen` rows of kind `handoff` are deleted; `meta` keys that begin `seg_`, `rst_`, `ctlr_` or `ctlx_` are deleted.
  - The tables `task` and `memory_range` (with the indexes `task_head` and `memory_task`) and the columns `memory.task_id`, `session.task_id`, `session.task_epoch`, `session.recheck_host`, `session.recheck_session`, `session.recheck_epoch`, `session.recv_rowid`, `turn.task_id`, `turn.task_epoch` and `delivery.task_id` are dropped, and `memory_ckpt_worktree` is created again without the task column and its protected group.
  
  An older executable refuses schema 13 untouched; the way back is the pre-upgrade backup, which loses every change made since that copy.
- A `turn` holds the [filtered main prompt and final answer](summarizer-runs.md#capture) with their preserved spans, indexed by the per-session turn number from `meta.next_seq`. `rid` is the digest of the host identity. `turn_gen` guards prompt order across deletion. `anchor_path` binds the turn-end anchor and `close_gen` guards the first close’s attribution. The row also fixes worktree, version and retry unit. Only identity, expiry and session keys survive in `turn_mark` after consumption. A content-free `summary_bind_<digest>` entry in `meta` records the latest path or position rebase generation. It prevents an old scan from rewinding a new binding even when the path and offset match again.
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
| `handoff_none:<code>` | A start or late start that carried no handoff document, 0 items and 0 characters, one of the closed codes ([injection.md](injection.md#outcome-codes)) |
| `recent_withheld:unjudged`, `recent_withheld:bound` | A normal or late start that had to withhold recent turns of other sessions (a source not yet judged, or a read bound that left candidates unread), 0 items and 0 characters, beside the start's usual row ([injection.md](injection.md#recent-turns-at-a-switch)) |
| `mcp:<tool name>` | One per MCP `tools/call` ([mcp-tools.md](mcp-tools.md)) |
| `skip_rule:no:1` | Zero items for the digest [shadow verdict](summarizer-runs.md#rule-skip) on write or skip |
| `fit:dropped`, `fit:cut` | One each per applied or unchanged (not replayed) summarizer edit, only when their items are above 0: the items dropped and cut by the fitting, with their characters ([summarizer-runs.md](summarizer-runs.md), Output) |
| `fit:language`, `fit:duplicate`, `fit:unknown_id` | One each per applied or unchanged (not replayed) summarizer edit, only when their items are above 0, with 0 characters: the items left out for the language rule, the items equal to one already in their section, the `remove` ids not in the document ([summarizer-runs.md](summarizer-runs.md), Output) |

- `meta` keys `mcp_era_claude` and `mcp_era_codex` (this file owns them): the MCP protocol version a host's bound `tools/call` carried in `MCP-Protocol-Version` ([network-auth.md](network-auth.md)), value `<version> <ms>`. The daemon writes a host's key when the version differs from the one it last wrote for that host or 24 hours have passed since; that last write is kept daemon-wide in memory, empty at start (so the first call after a start writes), and moves only after a successful write. An unbound call or one without the header writes nothing; a failed write is ignored, never changes the call's answer, and is retried by the next call. So `<ms>` is the time of the last successful write, which may be older than the host's last observed call. The value is a sample, not the host's settings. No schema change; doctor reads it ([distribution.md](distribution.md), Doctor).
- Memory rows have two kinds: decision and, as legacy rows only, checkpoint (Lifetime rules item 4). The 24-hour `event` kind is left out of the PoC.
- `event_id` is a retransmission-prevention key, not a kind. Its form is `^[A-Za-z0-9._:-]{1,64}$`. Both write paths (a decision's and a document edit's) also reject an id that the redaction of the topic key (entropy rule off, with the daemon token) would change, with `event_id looks like a secret; use a non-secret id`, never echoing the value; no prefix is exempt, and the summarizer's ids pass by their form. A tombstone never holds the id: its key is `sha256:` and the 64 lowercase hex digits of the SHA-256 of the id (71 characters, which no valid id can be, so a key is a digest exactly when it has this form). One function maps an id to its key, and forget, purge, restore and the retransmission check all use it, for both kinds and every cascaded row. If the same `event_id` with the same `payload_sha` (SHA-256 of the sanitized content) arrives again in the same project, the first result is returned; if the content differs, a conflict is returned. An `event_id` beginning `sum-` is the summarizer's ([summarizer-runs.md](summarizer-runs.md), Output), and `handoff_edit` over MCP rejects one. `payload_sha` is the SHA-256 of a JSON array of the stored (sanitized, then redacted) fields of a decision: topic, title, body and evidence; `expected_revision` is not included. A document edit's payload is digested as [Handoff documents](#handoff-documents) says (Event keys). A superseded or expired row answers a retransmission of its `event_id` with its own id and revision until it is physically deleted; after that the `event_id` is new.
- `topic_key` normalization: NFC, lowercase, each run of whitespace, `_`, `-`, `.`, `/` becomes a single `-`, leading and trailing `-` removed, at most 64 characters, starting with a letter or digit. Anything else is rejected. Letters and digits are Unicode letters and digits, the 64-character limit counts characters, and the stored key is the redacted normal form.
- `synchronous=NORMAL` can lose the last few commits on a power failure but does not corrupt the DB. This is accepted for a memory tool.

### Bounded reads

Under [U104](decisions.md#u104), use the shared live predicate, projected fields, indexed counts, ordered limits and keyset pages. Do not load an entire scope’s bodies to select a single row, a small result or an omitted count. Continue past ineligible candidates. Preserve project scope, [search ranking and fallback](search.md) and [injection order](injection.md). Use the project index for [list pages](daemon.md#list-pages) and aggregate [doctor](distribution.md#doctor) counts. Refresh statistics after committing the index migration and on the daemon tick with `PRAGMA analysis_limit=10000` and `ANALYZE`, then reset the limit. Keep this outside hook requests. A failed refresh cannot roll back a committed migration.

### Work order

[U220](decisions.md#u220). Write order (`seq`) is the clock of "what changed since you looked" and of one session's own chain. Work order (`occurred_ms`, then `seq`) is the clock of "which work is newer" for the checkpoint rows: their bounded reads order by `occurred_ms DESC, seq DESC` on `memory_ckpt_worktree`, which holds `occurred_ms` before `seq`. Displayed dates (a checkpoint's head line, the `since` filter) and the ranked search order (`max(verified_ms, occurred_ms)`) read the work time.

| Use | Order |
| --- | --- |
| Seed of the [handoff documents](#handoff-documents) | Work order |
| Prompt delta and cursors, `list`, `memory_recall` without a query, prune and relinking | `seq`: change feed, record order and ancestry are write order; displayed dates are the work time |

## Lifetime rules

1. The recall paths (search, id lookup, injection, delta) share the live predicate. The condition is `state='active' AND expires_ms > :now AND project_id = :bound_project`. `:now` is the value obtained by the clock rule in item 7. The time of every write (`occurred_ms`, `created_ms`, `verified_ms`, `state_changed_ms`) is also stamped with `:now`, except the work time of a legacy checkpoint (item 4). Forgotten rows are seen only through management paths outside recall.
2. Reads do not change memory. The injection record is left only in `metrics`, `session` and the delivery ledger (nonces and seq bounds, no text; a block sent again is rendered from live memory, so forget and purge apply to the ledger unchanged).
3. Decision write. It is done in one transaction, in the order below.
   1. Find the active row (the head) of the same `(project_id, topic_key)`.
   2. The retransmission check comes first: if an `event_id` tombstone exists or the row with that `event_id` is forgotten, return `forgotten`. If a row with the same `event_id` is live, finish with the retransmission rule of [Data model](#data-model) (same content: the first result; different: conflict). An expired head is treated as absent in the checks below (only the revision number continues). While a forward jump is pending, the rejection checks of steps 2 and 3 judge whether a `trust='user'` head or a tombstone (`until_ms`) is still live against `hw` instead of `:now`, so a jump cannot unlock them. Every other check, including the revision comparison and steps 5 and 7, uses `:now`, so a write after a real long gap starts a new chain instead of inheriting an expired head's dates. Until the jump is accepted, an agent write to a topic whose user-trust head or tombstone has really expired is still rejected; this is accepted, and `membaton prune` ends it at once by accepting the jump.
   3. Rejection: if an agent writes and the head has `trust='user'`: "This decision was entered through the CLI; change it with the CLI.". If an agent writes and a topic tombstone is live: "forgotten topic". If `expected_revision` is given and differs from the head's revision (0 if there is no head): a conflict and the current revision. It is checked only when the request gives it.
   4. UPDATE the head to `superseded`, then INSERT the new row. The new row gets `revision = head+1` (1 if there is no head) and a new `seq`.
   5. `chain_created_ms`: inherited if the head is live (`expires_ms > :now`); if there is no head or it has already expired, it starts anew at now.
   6. `branch` and `head_sha` are obtained by the daemon from the bound worktree as in the git rules of [scope-session.md](scope-session.md). git runs before the transaction is opened so that a slow git does not hold the write lock. They are not accepted as tool arguments.
   (After git runs, 1-5 and 7-9 are done in one transaction.)
   7. `verified_ms`: for the first row of a chain, `occurred_ms`. After that it changes to now only when written through the CLI, when the HEAD obtained in step 6 and the head's `head_sha` both exist and differ from each other, or when the write carries a verified user quote ([standing decisions](#standing-decisions)) on a live ordinary decision. Otherwise it inherits the head's value. An agent's `evidence` does not extend expiry. A quote renews only within the 365-day limit of step 8; an expired decision starts a new chain.
   8. Expiry: `min(verified_ms + retention.decision, chain_created_ms + 365 days)`. 365 days is a fixed absolute limit. A decision that must be kept beyond that is moved by a person to AGENTS.md or CLAUDE.md.
   9. [U104](decisions.md#u104) leaves `limits.decisions_per_project` off by default. With a finite cap count only live agent decisions of this project, standing ones included. At the cap reject an agent write that adds a live topic. A revision with no count increase remains possible under the usual rules. CLI decisions do not count. A rejection names the setting to raise or turn off and changes nothing, including tombstones. Never suggest forgetting another decision. See [invalid limits](settings.md).
4. Checkpoints (legacy rows)
   - No path writes a checkpoint: an agent edits the [handoff document](#handoff-documents) with `handoff_edit`, the summarizer edits it from the turns ([summarizer-runs.md](summarizer-runs.md)), and neither creates, supersedes or retires a `memory` row. Checkpoints written before stay, with `occurred_ms` and `verified_ms` their work time W (never after the write) and `created_ms` the write time; their `state_changed_ms`, `chain_created_ms`, supersession and forget times are write times.
   - A legacy checkpoint is readable: `memory_recall` ([search.md](search.md)), `memory_get` ([mcp-tools.md](mcp-tools.md)), `membaton list` and `membaton show` ([cli.md](cli.md)), all under the live predicate where it applies. It is forgettable and purgeable with the cascade of items 5 and 6, and a forget whose set holds one cuts the documents' migrated items (item 5). It is never injected, never sent again from the ledger, and never an input of the summarizer.
   - It expires and is pruned by the ordinary rules: its `expires_ms` is the one it had, except that a row that held the protected expiry got `max(task head deadline, :now + retention.checkpoint)` at the migration ([Data model](#data-model)); prune deletes it `retention.grace` after expiry (item 7), a superseded or forgotten one by item 7's state rule. `membaton retention apply` leaves it unchanged (item 9).
   - Source titles shown by `membaton show` ([cli.md](cli.md)) and `memory_get` ([mcp-tools.md](mcp-tools.md)), by one helper: the distinct titles of the checkpoint's `memory_source` rows, the 10 whose newest `source_id` is greatest, oldest first, then the number of the others. A title is the copy held in `memory_source`, so a pruned source can still show until cleanup (item 7).
   - A row retired before (`superseded` with `retired_ms`) stays as it is until prune deletes it; no command retires or restores a checkpoint.
5. forget
   - Target: an id or a topic. For a decision it is the whole chain (all rows of the same topic).
   - After checking the target and trust, compute the affected set in the same immediate write transaction as the forget. It includes every chain row and descendant the operation would newly mark. The confirmation value is the first 16 lowercase hex characters of SHA-256 of UTF-8 `forget|<project_id>|<target>|<id>:<state>,…`, target `id:<n>` or `topic:<normalized topic>`, affected rows in ascending id order. A mismatch returns a changed plan even when no others remain. Without confirmation, return a plan if any rows outside the chain would be marked. Otherwise proceed. A plan writes no memory or tombstone and gives the count of those others, their first 20 ids in ascending order, the remaining count and the value for confirmation.
   - A row that is already forgotten is skipped. In each row record `forgotten_from = previous state`, `state='forgotten'`, `forget_root_id = target row id` and `state_changed_ms`. It drops out of recall immediately.
   - Cascade: start with this project's checkpoints referencing any target id by `source_id` or the decision topic by `source_topic`. Recursively include checkpoints referencing those checkpoints, deduplicating and following links through all states. Of the rows found, those in state `active` or `superseded` become forgotten with the same `forget_root_id` and `forgotten_from` their state; `active` is a state, not a time, so an expired row not yet pruned is forgotten like any other. A row already forgotten keeps its root. It is the same scope as purge. Expiry and supersession do not cascade.
   - Tombstone: for a decision `('topic', topic_key)`; for a row that had an `event_id`, `('event', key)` with the key of Data model. `until_ms = now + retention.grace`. If one already exists, only `until_ms` is extended. While a tombstone is live, retransmission of the same `event_id` and an agent's write to the same topic are rejected.
   - An agent can forget only when every row of the chain has `trust='agent'`, and only live targets. For a topic target, `forget_root_id` is the chain row with the highest seq. Event tombstones cover the `event_id` of every row the forget marks, chain and cascade. The response also returns the ids and titles of the checkpoints forgotten by cascade that were active; the CLI also prints the ids of the superseded ones ([cli.md](cli.md)).
   - A forget whose set holds a checkpoint also removes the [handoff document](#handoff-documents) goal and items whose `source_memory_id` is in the set, in the same transaction (actor `user` from the CLI, `agent` with the calling session over MCP).
   - Restore before `min(coalesce(state_changed_ms, created_ms), expires_ms) + retention.grace`. Use the same deadline for `list`, `restore` and prune. All remaining forgotten rows of a root must still be within grace or the whole restore fails.
   - Restore by `forget_root_id` (`membaton restore`, [cli.md](cli.md), within the grace period; a root of another project is not found): puts the rows of that root back to the `forgotten_from` state (a superseded row to `superseded`) and removes the tombstone. It does not re-check ancestors: a restored row whose ancestor is still forgotten under another root is not an eligible source, though injection and recall show it, and a descendant restored after its forgotten ancestor was pruned is eligible. If, during the grace period, a person has written the same topic anew so that there would be two active rows, it does not restore and reports that fact. Restore handles forgotten rows only: a forgotten row with no root is not restored, and no command restores a retired checkpoint.
6. Purge (for when a secret was stored by mistake; CLI only)
   - `membaton forget --purge` ([cli.md](cli.md)) shows the rows first and deletes only when the rows computed in the delete transaction equal the planned ones. It immediately physically deletes the same target as forget (the chain and the cascade followed to the end), regardless of state. This includes dependent checkpoints in any state. It also deletes every `memory_source` row that points to a deleted row by `source_id` or `source_topic`. The tombstone is left as with forget, so the topic key and the keys of the event ids stay in `tombstone` until its `until_ms`, when prune deletes them. This is to prevent an agent that knows the secret from writing again with the same topic or `event_id`.
   - It also clears every [handoff document](#handoff-documents) of the project and consumes the project's closed turns, in the same transaction; the plan lists the documents and the delete is bound to their revisions as to the planned ids.
   - Then the file cleanup runs: FTS5 `optimize` and `wal_checkpoint(TRUNCATE)` with a busy timeout of 200 ms instead of 5 s, restored to 5 s on every path, errors included, so a reader in another program blocks hooks at most that long. A cleanup that is blocked or fails after the delete has committed counts as incomplete, not as an error. If it does not finish (for example, another program has the DB open), it does not report success but reports "Data may remain in the DB files (.db, -wal). Close other programs that have the DB open and run `membaton prune`.".
   - The guaranteed scope is MemBaton's live DB files (`.db`, `-wal`). The user is told that values remaining in host conversation records and `VACUUM INTO` backups cannot be erased.
7. prune
   - Clock: every time `:now` is obtained (read, write, prune), the wall clock `w` is compared with `high_water_ms` (`hw`). Every write time is stamped with `:now`.
     - Normal (`|w - hw| ≤ 1 day`): `hw = max(hw, w)`, `:now = hw`. A small backward step does not revive expired items. If it was in a jump state, the state is cleared (a clock that was briefly wrong and came back).
     - Forward jump (`w > hw + 1 day`): read and write with `:now = w`. So after being off for a long time, items that actually expired in the meantime are hidden at once, and newly written items get their proper lifetime. Only physical deletion is suspended until the jump is accepted. If it was a brief glitch, rows written meanwhile are stamped with a future time, so their lifetime is longer by that much and the displayed dates are wrong. Nothing is deleted, so this is accepted.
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
   - The transaction selects the exact due memory ids once, ascending by `seq` through `memory_live`, and reuses them for the relinking above, the affected children and the deletion, with no id list across transactions. The single post-commit FTS and WAL cleanup of item 6 stays, and its incomplete outcome is independent.
   - Handoff documents ([Handoff documents](#handoff-documents)): prune deletes the documents `retention.grace` after their expiry and the old `handoff_rev` and `handoff_event` rows in the same transaction; a deleted document counts toward the file cleanup like a deleted row.
   - Auxiliary tables. Fold, then prune `standing_event`, `notice_issued` and `notice_seen` as [delivery.md](delivery.md#session-start-notices) orders. Prune `metrics` and `summary_log` rows older than 30 days, `delivery` rows served more than 7 days ago, unreferenced `scope` rows and expired tombstones. Keep auxiliary rows during a forward jump or deletion hold.
   - Delete digest rows when consumed or [dropped by age](summarizer-runs.md#turn-retention), leaving content-free identity marks with expiry `closed_ms + retention.checkpoint`. Sweep expired marks before adding marks for that look. [Session exclusion](scope-session.md#session-exclusion) clears both rows and marks; an empty or absent `summarizer.backends` clears nothing ([pause](summarizer-runs.md#capture)).
   - Both automatic and explicit prune consider session rows only after 30 days without a hook. Preserve pending, retrying, held, in-flight and live sessions, unconsumed turns, unexpired identity marks and unexamined legacy state. Check file and process state outside the write lock. Keep uncertain candidates. Require proof of host exit for an open turn, so a row with no recorded process can remain indefinitely. For closed turns without a recorded process use the [quiet interval](summarizer-runs.md#session-state). In the transaction recheck host, session, hook sequence, offset, age and absence of unsent state. Log expiry never clears progress. These exclusions do not extend memory lifetimes or block forget and purge.
   - Runs: the daemon's tick, right after it starts serving and then hourly ([daemon.md](daemon.md)), and `membaton prune` ([cli.md](cli.md)).
     - The tick never records or accepts a jump: when the wall clock is more than a day from `hw` it skips prune without calling the clock rule, so acceptance still needs an hour of use. It runs the file cleanup only after deleting rows.
     - `membaton prune` accepts a pending jump at once (the hold is the same) and runs the file cleanup on every path, including a settings stop and a hold, deleting nothing itself there; so it finishes what an earlier incomplete purge left.
   - Settings: the daemon loads `settings.json` once at start and keeps the result, errors included. Prune runs only when that start load had no error and the file, reloaded only to check it, loads without error and with the same `retention.*` ([settings.md](settings.md): memory is never deleted by values other than the user's). Otherwise it stops, before the clock rule, with "settings error" (adding "; fix it, then run `membaton daemon stop`" when the start load had the error) or "settings.json changed since the daemon started; run `membaton daemon stop`". Deletion uses the daemon's loaded values, the same `retention.grace` that dates "restorable until" ([cli.md](cli.md), `list`).
8. No checkpoint is evicted by count: `limits.checkpoints_per_worktree` and `limits.warn_checkpoints_per_worktree` are retired and unused.
9. Changing a retention period in settings applies from new records on. Existing rows change only through `membaton retention apply` ([cli.md](cli.md)), which shows its plan before its question in the same run (`--dry-run` shows it without the question):
   - It recomputes `expires_ms` of every active ordinary decision whose `expires_ms > :now` by the write rule of item 3.8 (standing decisions are never recomputed); expired, superseded and forgotten rows and every checkpoint row are untouched, so nothing revives. A result at or before `:now` is stored as `:now`: the row is hidden at once and physically deleted after `retention.grace`. There is no undo, and a later apply never touches that row again.
   - It also recomputes `expires_ms` of every live [handoff document](#handoff-documents) as `max(updated_ms + retention.checkpoint, :now)`, counted in the plan as the second kind `handoff`.
   - It refuses during a pending clock jump or before `prune_hold_until_ms`, and under prune's settings stop (item 7).

## Standing decisions

[U100](decisions.md#u100), [U101](decisions.md#u101) and [U105](decisions.md#u105). A **standing** decision (`memory.standing=1`) is an agent-written decision that the user's own verified words marked lasting. Its `expires_ms` is the end of year 9999 (`253402300799999`), it is excluded from expiry and retention recalculation, and it leaves `active` only through a new revision or the user's verified reversal. The CLI, the summarizer, `handoff_edit`, files, the web and tool output never create, change, retire or restore one. Other lasting rules belong in AGENTS.md or CLAUDE.md ([D4](decisions.md#d4)).

- **Evidence.** A quote is *verified* when [typed user text](transcript.md#typed-user-text) of the bound session contains it. It is *strong* when its source is an identified interactive session and the whole input was at most `limits.standing_quote_text_max` characters. Promotion and repeat evidence need a strong quote; renewal, change, demotion, reversal, restoration, forget and conflict labels accept any verified quote. `attest_sha` is the SHA-256 of the redacted, normalized user text with host and session. A quote, transcript text or digest is never returned, shown or logged; a failed check logs only a fixed code.
- **Pair.** A write names the topic's pair: `expected_revision` and `expected_state` (`active` for a live or expired head, `retired` within grace, `none` when absent, revision 0). It is compared to the topic, never to a displayed row; an unknown state is refused; without `expected_state` an ordinary upsert keeps its revision-only check. Answers carry `current_revision` and `current_state`.
- **Promotion.** `standing: true` on a new or ordinary topic needs a strong quote and the pair. A missing, failed or weak quote on an unprotected topic falls back to an ordinary decision, reporting `standing: false`, a fixed `reason` and the actual expiry; a stale pair refuses the write. With no flag, each strong verified upsert of the same ordinary decision counts once per distinct `(host, session)` (identity: project, topic, live chain, identical stored title and body; evidence-only edits keep it, a changed identity, expiry, retirement, demotion, forget or purge resets it). When the distinct count reaches `limits.standing_repeat_sessions` and the span between the earliest and latest first verification reaches `limits.standing_repeat_gap`, the write promotes in its transaction, bound to the head seen before transcript I/O. Reads, revisions, deliveries, checkpoints, references and summaries never count or renew. `standing: false` adds no evidence and prevents promotion.
- **Standing topic.** A live standing head, or one retired within grace, protects its topic; older superseded rows never revive it, and the revision continues from the newest retained non-forgotten row. Change, retire, restore or forget needs a verified quote and the matching pair, with no fallback. An edit keeps it standing unless `standing: false` demotes it, which starts a new ordinary chain. A retired head returns only by an explicit quoted restoration. A live CLI head keeps its CLI protection.
- **Admission.** One immediate transaction admits a promotion or restoration only if the live standing count stays within `limits.standing_per_project`, the `added` and `restored` events newer than `now - limits.standing_window` number fewer than `limits.standing_per_project_window`, and a finite `limits.standing_per_session` has room (`session.standing_promotions` counts successful promotions, also when unlimited, and resets only when the session row is pruned). Editing a live head adds nothing. Retire, demote, forget, purge, acknowledgement and cleanup never refund a slot. Future event times count; during a pending clock jump the earlier of wall time and the high-water mark dates the window and the repeat gap. An over-limit restore is refused unchanged; a blocked promotion stays ordinary under the [agent decision cap](#lifetime-rules) (item 3.9), which also counts new standing topics and restorations. Lowering a limit never demotes. An invalid [policy](settings.md) admits nothing.
- **Replay.** The requested standing intent is part of `payload_sha` (hashes of writes without it are unchanged); raw quotes never are. A replay returns the stored result, with a fixed outcome code in `standing_note`, and changes no evidence or count; a different intent conflicts.
- **Other paths.** `memory_forget` retires a decision, or forgets a chain holding standing history, only with a verified quote and the pair, keeping the cascade, plan and tombstone rules. The CLI refuses `decision add` on a standing topic, `forget` of a standing chain (a secret needs `forget --purge`, which precedes everything) and `restore` of a root holding a standing row; `retention apply` changes only ordinary live rows. The admin routes call the same policy functions.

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

## Handoff documents

<a id="tasks"></a>

[U234](decisions.md#u234), [0028 spec](../changes/0028-living-handoff/spec.md). One living document per worktree (`scope` kind `worktree`), keyed by `worktree_id` and checked against the bound project on every read and write: a document of another worktree or project is never seen. This section is the store; [injection.md](injection.md) says how it is served, [delivery.md](delivery.md) how a session is kept current, [mcp-tools.md](mcp-tools.md) and [summarizer-runs.md](summarizer-runs.md) how it is edited.

- **Content.** A `goal` and items in five sections, each one line of stored text, sanitized and redacted like every stored string ([injection](injection.md#sanitization-and-data-block), [network-auth](network-auth.md)), LF replaced by a space, counted after sanitization and before redaction. Empty or blank text is not stored. A section's character limit is the sum of its items and also the limit of one item; the whole is at most 1,960 characters.

  | Section | Rendered as | Holds | Items | Characters |
  | --- | --- | --- | --- | --- |
  | goal | `Goal:` | The work | 1 | 120 |
  | `changed` | `Changed:` | Uncommitted changes | 5 | 400 |
  | `agreed` | `Agreed:` | What the user decided, corrected or prefers and still applies, in its exact values | 6 | 600 |
  | `tried` | `Tried:` | Failures and why | 4 | 300 |
  | `open` | `Open:` | Open work | 4 | 240 |
  | `next` | `Next:` | Next steps | 4 | 300 |

  A document with empty `open` and `next` is **finished**; one with no goal and no items is **empty**. `membaton handoff show` prints the head line `[Handoff document · YYYY-MM-DD HH:MM UTC · host]` (the last edit's time and host; `migration` or `user` for those edits), `Finished work (nothing open):` for a finished document, `Goal:`, then each non-empty section with its items as `- [id] text`.
- **Who wrote what.** The goal and each item record the host and session that wrote it, its time and, for a migrated one, the checkpoint it came from (`source_memory_id`). The index on (host, session) serves exclusion.
- **Revisions and ids.** The revision of every applied edit and each item id are drawn from `meta.next_seq`, so neither is reused in the database, also after a document is deleted and created again. `base_rev` is the revision where the current content began: the creating edit, a clear, or the restart after expiry. Each applied edit writes one `handoff_rev` row (actor `agent`, `summarizer`, `user` or `migration`; host and session for an agent or a summary; whether it removed anything, changed the goal or cleared; its time; no text). There is no text history: a removed item survives only in `VACUUM INTO` backups and host records, as forgotten memory does.
- **Edit.** `{goal?, add?: {<section>: [text]}, remove?: [id]}` applied in one transaction to the current document, created when absent: `remove` first (an id not in the document is ignored), then `goal` (absent or empty keeps it), then `add` in order; an added item whose stored text (after sanitization, NFC and redaction; case and spaces kept) equals an item of its section, or an earlier added one, is not added. An edit with nothing in it returns the document (with an `event_id` it is still recorded and judged, see Event keys). An edit that changes nothing writes no revision. A goal or item over its limit, a section over its count or characters after the edit, a script the [memory language](#memory-language) rule does not allow (agent edits only), or an `event_id` that fails the `event_id` form, that redaction would change or that begins `sum-` (the summarizer's) is rejected before anything is stored, naming the section and the amount (characters to cut or items to remove), never cutting.
- **Event keys.** An edit with an `event_id` is recorded in `handoff_event` (worktree, digest of the key, digest of its payload, resulting revision or none, time), kept for `retention.checkpoint`, also when it changed nothing and when it had nothing in it (a goal or text that is blank once sanitized counts as nothing): the same key with the same payload applies nothing and returns the current document; the same key with another payload is a conflict and changes nothing.
- **Expiry.** `updated_ms` is the clock rule's `:now` at the last edit and `expires_ms = updated_ms + retention.checkpoint`; `membaton retention apply` recomputes it ([item 9](#lifetime-rules)). An expired document is hidden. An edit to an expired document first deletes its goal and items and starts a new `base_rev`; so does a deleting edit (exclusion, forget, clear): it never exposes the rest of an expired document again, and it lives the current `retention.checkpoint` from now (the daemon records the value it loaded in `meta.handoff_retention_ms` for the exclusion that runs in a hook, 30 days where none was recorded). A request with nothing in it never restarts a document. Prune deletes a document, its items and its `handoff_rev` rows `retention.grace` after its expiry, and deletes `handoff_rev` and `handoff_event` rows older than `retention.checkpoint` whatever their document, under the clock rule and the prune hold of item 7; a `scope` row a document names stays.
- **Exclusion.** When a session becomes [excluded](scope-session.md#session-exclusion) (its durable switch, or the daemon adopting its local marker) the goal and items it wrote are deleted from every document in the transaction that records it (actor `user`, a revision per document that lost anything), the documents found through the goal-author and item-author indexes and never by a scan of all documents. Before a document is returned (`handoff show`, its injection, `handoff_edit` and the summarizer's input) the exclusion state of each distinct author (at most 24) is looked at as the delta and recent-turns reads do: an author found excluded is deleted as above and the document is read again from what remains; when any author's state cannot be established the whole document is withheld from that read, deleting nothing, with the fixed answer "the handoff document is withheld: the memory state of one of its authors cannot be read now; try again". `membaton handoff clear` reads no author state.
- **Forget, purge, clear.** A forget or purge whose set holds a checkpoint removes, in the same transaction, the goal and items whose `source_memory_id` is in that set (actor `user` from the CLI, `agent` with the calling session over MCP); forget searches documents no further, and its answer, from the CLI and over MCP, says a document may still hold copies and names `handoff_edit` remove and `membaton handoff clear` whenever the bound project has a document that holds anything (over MCP the content-free fields `documents_may_hold_copies` and `documents_note`). Purge also clears every document of the project (a copy of the purged text may be in any): its plan lists the project's documents that hold anything with their (worktree, revision), its confirmation covers each pair and is checked again in the delete transaction, so a document created, deleted or edited meanwhile gives a new plan and deletes nothing. `membaton handoff clear --yes` deletes the current worktree's goal and items (actor `user`, a new `base_rev`) and runs the file cleanup of [item 6](#lifetime-rules) with its incomplete message. A clear, and a purge for its project, also consume in the same transaction every unconsumed closed turn attributed to the worktree (project), as the "no eligible text" outcome consumes turns ([summarizer-runs](summarizer-runs.md#what-a-run-changes)), so neither a run in flight (its snapshot is gone) nor a later look or restart can write the cleared work back; open turns and turns that close later go on as usual.
- **Seed.** The migration to schema 13 gives each worktree one document: the first checkpoint in [work order](#work-order) that is live (`active` and unexpired; a protected head is live while its task is open, whatever its ordinary deadline) and eligible (not kept apart, not written by a session whose durable exclusion is recorded, no forgotten ancestor; an expired row is skipped, so a newer expired row never hides an older live head) gives the goal, `changed`, `verified` as `tried`, `open`, `next` and `why` as one `agreed` item; then the `open` and `next` items of the worktree's other open task heads that pass the same test, newest work first, while the limits allow. The reads are bounded: the worktrees are walked by key, each worktree's checkpoints in keyset pages of metadata from the work-order index (eligibility is judged on that); a cursor is one row value, `(project_id, worktree_id) > (…)` and `(occurred_ms, seq) < (…)`, so the index is entered after the whole cursor and rows already passed (rows of one work time included) are not walked again, and a body is read by key only for the chosen checkpoint and the heads that are needed (the heads stop once `open` and `next` are full). LF becomes a space, an over-long item is cut with "…", and an item with no room left (count or characters) is dropped or, equal to an item of its section, skipped; the counts go to the log line. Each migrated item keeps the host, session and work time of its checkpoint and its id. Legacy checkpoint rows are not changed ([Lifetime rules](#lifetime-rules) item 4).

## Backups and logs

[U102](decisions.md#u102). The tick, after a prune that ran (its settings stop, hold and clock skip apply, and only while `settings.json` still holds the values the daemon started with), deletes migration backups older than `retention.backup`. Only exact names directly beside the database count: `membaton.db.v<N>-<ms>.bak`, or `-<i>.bak` after a collision. Both the name's time and the file's modification time must be older than the setting (a future name time is skipped), neither the folder nor the file may be a reparse point, and the file is opened with delete access and no sharing and deleted through that handle. The live database, `-wal`, `-shm` and every other file are never touched, and each deletion is named in `hook.log`. A snapshot can still hold text forgotten or purged since; [doctor](distribution.md#doctor) shows the backups' count, bytes and oldest age with that warning. Doctor also shows the size of `logs_2.sqlite` and of rotated `sandbox.<YYYY-MM-DD>.log` files in MemBaton's own Codex home; MemBaton deletes none of them and never touches the user's Codex home, because Codex maintains them.

## Memory language

- Rule: model-written memory (`trust='agent'`: summarizer document edits, MCP `decision_upsert` and `handoff_edit`) is in English or the user's language. `decision add`, the user's own, is not checked. An MCP write that violates is rejected ([mcp-tools.md](mcp-tools.md)); a summarizer answer that violates gets one corrective call and then has the violating items left out ([summarizer-runs.md](summarizer-runs.md), Output).
- The user's language is read once at daemon start: `GetUserDefaultLocaleName` gives the locale name (a returned length of 0 is a failure) and `GetLocaleInfoEx` with `LOCALE_SENGLISHLANGUAGENAME` its English name. A failure, or English, means English only. Debug builds use `MEMBATON_TEST_LOCALE` instead when it is not empty; release builds ignore it ([settings.md](settings.md)). No setting changes it.
- Scripts: a character counts for its Unicode Script property value (Latin, Hangul, Han, Hiragana, Katakana, Cyrillic and so on, each its own script); Common, Inherited and Unknown are not counted. The values come from the static table `src/language/scripts.txt`, generated by `scripts/gen_scripts.py` (`python -B -I scripts/gen_scripts.py <Scripts.txt> <out>`) from one Unicode version's `Scripts.txt` and committed; its first line names that version, a contract value. A newer Unicode version is taken only by a change that regenerates the table and reruns the language fixtures.
- Allowed: Latin plus, by the locale's language subtag: `ko` Hangul; `ja` Hiragana, Katakana and Han; `zh` Han; `ru`, `uk`, `be`, `bg`, `mk`, `kk`, `ky`, `mn` and `sr` (unless the locale name holds `Latn`) Cyrillic; `el` Greek; `hy` Armenian; `he` Hebrew; `ar`, `fa`, `ur` Arabic; `hi`, `mr`, `ne` Devanagari; `th` Thai. Any other subtag allows Latin only; a language is added by a table row.
- Check: the unit is one memory as it would be stored, after sanitization, redaction and fitting: a decision's title and body together; for `handoff_edit` the goal or one added item at a time; for a summarizer answer the goal and the added items together. It violates when one script outside the allowed ones has 3 or more characters. Limit: a third language in Latin script is not detected.
