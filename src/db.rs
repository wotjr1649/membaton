//! SQLite storage: pragmas, schema and meta keys (spec section 5).

use crate::policy::{self, Row};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, named_params, params};
use std::collections::HashSet;
use std::path::Path;

pub const SCHEMA_VERSION: &str = "21";
/// Bump when the token decomposition in `search::bigram` changes; `reindex_if_stale` then rebuilds.
pub const TOKENIZER_VERSION: &str = "1";

const PRAGMAS: &str = "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON;
PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON; PRAGMA cache_size=-32768;";

const SCHEMA: &str = "
CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT);
CREATE TABLE scope(id TEXT PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('project','worktree')),
  project_id TEXT NOT NULL, display_path TEXT NOT NULL, last_seen_ms INTEGER NOT NULL);
CREATE TABLE session(host TEXT NOT NULL, session_id TEXT NOT NULL,
  worktree_id TEXT NOT NULL, project_id TEXT NOT NULL, cwd TEXT NOT NULL,
  host_pid INTEGER, host_ctime INTEGER,
  started_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL,
  cursor_seq INTEGER NOT NULL, served_seq INTEGER NOT NULL DEFAULT 0,
  hook_seq INTEGER NOT NULL,
  transcript_path TEXT, summary_offset INTEGER DEFAULT 0,
  pending_ms INTEGER, retry_ms INTEGER, fails INTEGER NOT NULL DEFAULT 0,
  stop_seq INTEGER NOT NULL DEFAULT 0, turn_open INTEGER NOT NULL DEFAULT 0,
  stop_worktree TEXT, stop_branch TEXT, stop_head TEXT, handoff INTEGER NOT NULL DEFAULT 0,
  start_served INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(host, session_id));
CREATE TABLE memory(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  seq INTEGER NOT NULL UNIQUE,
  project_id TEXT NOT NULL, worktree_id TEXT,
  kind TEXT NOT NULL CHECK(kind IN ('decision','checkpoint')),
  topic_key TEXT,
  title TEXT NOT NULL, body TEXT NOT NULL,
  norm_text TEXT NOT NULL,
  fts_text TEXT NOT NULL,
  trust TEXT NOT NULL CHECK(trust IN ('user','agent')),
  state TEXT NOT NULL DEFAULT 'active' CHECK(state IN ('active','superseded','forgotten')),
  forgotten_from TEXT CHECK(forgotten_from IN ('active','superseded')),
  forget_root_id INTEGER,
  revision INTEGER NOT NULL,
  chain_created_ms INTEGER NOT NULL,
  host TEXT NOT NULL, session_id TEXT, event_id TEXT, payload_sha TEXT,
  branch TEXT, head_sha TEXT, evidence TEXT,
  occurred_ms INTEGER NOT NULL, verified_ms INTEGER NOT NULL, created_ms INTEGER NOT NULL,
  expires_ms INTEGER NOT NULL, state_changed_ms INTEGER,
  CHECK((kind='decision' AND topic_key IS NOT NULL AND worktree_id IS NULL)
     OR (kind='checkpoint' AND topic_key IS NULL AND worktree_id IS NOT NULL)),
  UNIQUE(project_id, event_id));
CREATE UNIQUE INDEX one_active_decision ON memory(project_id, topic_key)
  WHERE kind='decision' AND state='active';
CREATE INDEX memory_live ON memory(project_id, state, expires_ms);
CREATE TABLE memory_source(
  memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE,
  source_id INTEGER NOT NULL,
  source_topic TEXT,
  source_title TEXT NOT NULL,
  PRIMARY KEY(memory_id, source_id));
CREATE TABLE tombstone(project_id TEXT NOT NULL,
  key_type TEXT NOT NULL CHECK(key_type IN ('topic','event')), key TEXT NOT NULL,
  at_ms INTEGER NOT NULL, until_ms INTEGER NOT NULL,
  PRIMARY KEY(project_id, key_type, key));
CREATE TABLE metrics(at_ms INTEGER, host TEXT, session_id TEXT, point TEXT,
  items INTEGER, chars INTEGER, est_tokens INTEGER, latency_ms INTEGER);
CREATE VIRTUAL TABLE memory_fts USING fts5(fts_text, content='memory', content_rowid='id');
-- Only a change of fts_text touches the index; state and expiry updates leave it alone.
CREATE TRIGGER memory_ai AFTER INSERT ON memory BEGIN
  INSERT INTO memory_fts(rowid, fts_text) VALUES (new.id, new.fts_text);
END;
CREATE TRIGGER memory_ad AFTER DELETE ON memory BEGIN
  INSERT INTO memory_fts(memory_fts, rowid, fts_text) VALUES ('delete', old.id, old.fts_text);
END;
CREATE TRIGGER memory_au AFTER UPDATE OF fts_text ON memory BEGIN
  INSERT INTO memory_fts(memory_fts, rowid, fts_text) VALUES ('delete', old.id, old.fts_text);
  INSERT INTO memory_fts(rowid, fts_text) VALUES (new.id, new.fts_text);
END;
INSERT INTO memory_fts(memory_fts, rank) VALUES ('secure-delete', 1);
";

/// Created by the schema and by the schema 1 migration alike.
const SUMMARY_LOG: &str = "
CREATE TABLE summary_log(at_ms INTEGER NOT NULL, host TEXT, session_id TEXT, backend TEXT,
  model TEXT, outcome TEXT, in_chars INTEGER, in_tokens INTEGER, out_tokens INTEGER, latency_ms INTEGER);
";

/// The delivery ledger (0004 section 2): created by the schema and by the schema 2 migration alike.
const DELIVERY: &str = "
CREATE TABLE delivery(host TEXT NOT NULL, session_id TEXT NOT NULL, nonce TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('start','prompt')), source TEXT, attempt INTEGER NOT NULL,
  served_ms INTEGER NOT NULL, due_ms INTEGER, transcript_path TEXT, from_offset INTEGER NOT NULL DEFAULT 0,
  from_seq INTEGER, upto_seq INTEGER,
  state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','delivered','missed','resent','lost','unverifiable','unchecked','withdrawn','abandoned')),
  shown INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(host, session_id, nonce));
";

/// Schema 12 to 13 (0028 living handoff, spec 6), the objects P1 adds; nothing is dropped and no checkpoint or task row changes.
///
/// - `handoff`: one document per worktree (`worktree_id`, checked against `project_id` on every read and write): the goal with the host, session,
///   time and source checkpoint of its writer, the revision of its last edit and the `base_rev` where its current content began, `updated_ms`
///   and `expires_ms` (`updated_ms` plus `retention.checkpoint`) and the host of the last edit (`migration` only on a document a pre-0029 build seeded, else `user` or an agent's host).
///   The row stays when the document is emptied, so revisions keep their order.
/// - `handoff_item`: one line of text in a section, numbered from `meta.next_seq` (never reused), with its writer and the checkpoint it was
///   migrated from by a pre-0029 build (`source_memory_id`, no foreign key; nothing writes one now). The (host, session) index serves session exclusion, the source index forget.
/// - `handoff_rev`: one row per applied edit, no text: the actor, the host and session of an agent or a summary, and whether it removed anything,
///   changed the goal or cleared.
/// - `handoff_event`: the edits that carried an event key, by (worktree, digest of the key), with the digest of their payload and the revision
///   they made (NULL: they changed nothing).
/// - `session.doc_seen`, `doc_served`, `doc_owed` and `delivery.doc_rev`: the revision a session has seen, the one last served, the owed-document
///   flag and the revision a ledger row carried; written from P2.
///
/// No document is created: a worktree's document begins with its first edit (0029). A fresh database runs this batch after `MIGRATE_12`.
const MIGRATE_13: &str = "
CREATE TABLE handoff(worktree_id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
  goal TEXT NOT NULL DEFAULT '', goal_host TEXT, goal_session TEXT, goal_ms INTEGER, goal_source INTEGER,
  revision INTEGER NOT NULL, base_rev INTEGER NOT NULL, updated_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL, host TEXT NOT NULL);
CREATE INDEX handoff_project ON handoff(project_id);
CREATE INDEX handoff_goal_author ON handoff(goal_host, goal_session) WHERE goal_session IS NOT NULL;
CREATE TABLE handoff_item(id INTEGER PRIMARY KEY, worktree_id TEXT NOT NULL REFERENCES handoff(worktree_id) ON DELETE CASCADE,
  section TEXT NOT NULL CHECK(section IN ('changed','agreed','tried','open','next')),
  text TEXT NOT NULL, host TEXT NOT NULL, session_id TEXT, written_ms INTEGER NOT NULL, source_memory_id INTEGER);
CREATE INDEX handoff_item_worktree ON handoff_item(worktree_id, id);
CREATE INDEX handoff_item_author ON handoff_item(host, session_id) WHERE session_id IS NOT NULL;
CREATE INDEX handoff_item_source ON handoff_item(source_memory_id) WHERE source_memory_id IS NOT NULL;
CREATE TABLE handoff_rev(worktree_id TEXT NOT NULL, revision INTEGER NOT NULL,
  actor TEXT NOT NULL CHECK(actor IN ('agent','summarizer','user','migration')), host TEXT, session_id TEXT,
  removed INTEGER NOT NULL DEFAULT 0, goal_changed INTEGER NOT NULL DEFAULT 0, cleared INTEGER NOT NULL DEFAULT 0, at_ms INTEGER NOT NULL,
  PRIMARY KEY(worktree_id, revision)) WITHOUT ROWID;
CREATE INDEX handoff_rev_at ON handoff_rev(at_ms);
CREATE TABLE handoff_event(worktree_id TEXT NOT NULL, key TEXT NOT NULL, payload_sha TEXT NOT NULL, revision INTEGER, at_ms INTEGER NOT NULL,
  PRIMARY KEY(worktree_id, key)) WITHOUT ROWID;
CREATE INDEX handoff_event_at ON handoff_event(at_ms);
ALTER TABLE session ADD COLUMN doc_seen INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN doc_served INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN doc_owed INTEGER NOT NULL DEFAULT 0;
ALTER TABLE delivery ADD COLUMN doc_rev INTEGER;
UPDATE meta SET v='13' WHERE k='schema_version';
";

/// The end of schema 13 (0028 spec 6 "Removed", P2): the task objects go in the same transaction (a migration from schema 12 or
/// earlier reads them to release the held expiries; a fresh database runs it on empty tables). A legacy checkpoint that held a protected position (its expiry is the long
/// sentinel) gets `max(task.head_expires_ms, ?1)` (`?1` is `:now + retention.checkpoint`) as its expiry, so it expires and is pruned by the ordinary rules;
/// `memory_ckpt_worktree` is made again without the task column and its protected group; the pending and missed ledger rows of a task or finished block
/// are withdrawn; the segregation, restoration and task-control keys of `meta` and the handoff-expiry `notice_seen` rows go. No other row changes.
const DROP_13: &str = "
UPDATE delivery SET state='withdrawn' WHERE source IN ('task','finished') AND state IN ('pending','missed');
DELETE FROM notice_seen WHERE kind='handoff';
DELETE FROM meta WHERE k >= 'seg_' AND k < 'seg`' OR k >= 'rst_' AND k < 'rst`' OR k >= 'ctlr_' AND k < 'ctlr`' OR k >= 'ctlx_' AND k < 'ctlx`';
DROP INDEX memory_ckpt_worktree;
DROP INDEX memory_task;
ALTER TABLE memory DROP COLUMN task_id;
CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, occurred_ms, seq, expires_ms) WHERE kind='checkpoint' AND state='active';
DROP TABLE memory_range;
DROP TABLE task;
ALTER TABLE session DROP COLUMN task_id;
ALTER TABLE session DROP COLUMN task_epoch;
ALTER TABLE session DROP COLUMN recheck_host;
ALTER TABLE session DROP COLUMN recheck_session;
ALTER TABLE session DROP COLUMN recheck_epoch;
ALTER TABLE session DROP COLUMN recv_rowid;
ALTER TABLE turn DROP COLUMN task_id;
ALTER TABLE turn DROP COLUMN task_epoch;
ALTER TABLE delivery DROP COLUMN task_id;
";

/// The first statement of the end of schema 13: see `DROP_13`.
const RELEASE_13: &str = "UPDATE memory SET expires_ms = max(coalesce((SELECT t.head_expires_ms FROM task t WHERE t.head_id = memory.id AND t.id = memory.task_id), 0), ?1)
  WHERE kind='checkpoint' AND expires_ms = 253402300799999";

/// The end of schema 13 inside the caller's transaction; `expires` is `:now + retention.checkpoint` (0 for a fresh database, which has no rows).
fn finish_13(tx: &Connection, expires: i64) -> rusqlite::Result<()> {
    tx.execute(RELEASE_13, [expires])?;
    tx.execute_batch(DROP_13)
}

/// Schema 13 to 14 (0034 knowledge items, spec 1). `memory` is built again, since its `CHECK`s cannot be altered, with the item kinds and
/// the columns of an item; `tombstone` likewise for the `text` key. Every row, column, id and the id sequence are kept. It runs with foreign keys
/// off (dropping the parent would otherwise empty the child tables), and `migrate_14` compares the child rows and checks the keys before the commit.
///
/// - `memory`: `words` (search words, never shown), `verification` (`conflicted` and `drifted` are worked out at each read and never stored),
///   `thread` (the chain: the id of its first row; NULL on a checkpoint; the trigger starts one for a row that names none), `aside` (stored beside
///   the active item of its chain) and `conflict_id` (the other item of a conflict, no foreign key).
/// - `item_anchor`: the cited runs of lines of an item, as digests; `item_shown`: which session was given which item.
/// - `scope.forget_gen`, `handoff.goal_expires_ms` and `lapsed`, `handoff_item.expires_ms`.
///
/// The indexes hold one active row on each side of a chain, one active row of a topic that is not aside, and serve the topic and chain reads and the
/// equality of a title or of the first 64 characters of a body. A fresh database runs it after the end of schema 13.
///
/// `item_title` and `item_body` hold items alone, and the trigger `memory_thread` starts no chain for a checkpoint. Outside the migration steps a
/// condition `kind <> 'checkpoint'` is written for that alone: to let a query use one of these indexes.
const MIGRATE_14: &str = "
CREATE TABLE memory_14(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  seq INTEGER NOT NULL UNIQUE,
  project_id TEXT NOT NULL, worktree_id TEXT,
  kind TEXT NOT NULL CHECK(kind IN ('decision','fact','lesson','reference','preference','checkpoint')),
  topic_key TEXT,
  title TEXT NOT NULL, body TEXT NOT NULL,
  norm_text TEXT NOT NULL,
  fts_text TEXT NOT NULL,
  trust TEXT NOT NULL CHECK(trust IN ('user','agent')),
  state TEXT NOT NULL DEFAULT 'active' CHECK(state IN ('active','superseded','forgotten')),
  forgotten_from TEXT CHECK(forgotten_from IN ('active','superseded')),
  forget_root_id INTEGER,
  revision INTEGER NOT NULL,
  chain_created_ms INTEGER NOT NULL,
  host TEXT NOT NULL, session_id TEXT, event_id TEXT, payload_sha TEXT,
  branch TEXT, head_sha TEXT, evidence TEXT,
  occurred_ms INTEGER NOT NULL, verified_ms INTEGER NOT NULL, created_ms INTEGER NOT NULL,
  expires_ms INTEGER NOT NULL, state_changed_ms INTEGER,
  retired_ms INTEGER,
  standing INTEGER NOT NULL DEFAULT 0, attest_sha TEXT, standing_note TEXT, decision_retired INTEGER NOT NULL DEFAULT 0,
  words TEXT,
  verification TEXT NOT NULL DEFAULT 'unverified' CHECK(verification IN ('confirmed','anchored','unverified')),
  thread INTEGER,
  aside INTEGER NOT NULL DEFAULT 0 CHECK(aside IN (0,1)),
  conflict_id INTEGER,
  CHECK((kind='checkpoint' AND topic_key IS NULL AND worktree_id IS NOT NULL AND thread IS NULL)
     OR (kind<>'checkpoint' AND worktree_id IS NULL)),
  CHECK(standing=0 OR (topic_key IS NOT NULL AND kind IN ('decision','preference'))),
  CHECK(kind<>'preference' OR standing=1),
  UNIQUE(project_id, event_id));
INSERT INTO memory_14(id, seq, project_id, worktree_id, kind, topic_key, title, body, norm_text, fts_text, trust, state, forgotten_from,
  forget_root_id, revision, chain_created_ms, host, session_id, event_id, payload_sha, branch, head_sha, evidence, occurred_ms, verified_ms,
  created_ms, expires_ms, state_changed_ms, retired_ms, standing, attest_sha, standing_note, decision_retired)
  SELECT id, seq, project_id, worktree_id, kind, topic_key, title, body, norm_text, fts_text, trust, state, forgotten_from,
  forget_root_id, revision, chain_created_ms, host, session_id, event_id, payload_sha, branch, head_sha, evidence, occurred_ms, verified_ms,
  created_ms, expires_ms, state_changed_ms, retired_ms, standing, attest_sha, standing_note, decision_retired FROM memory;
-- the id sequence goes on from the highest id ever given, a deleted row's included
INSERT INTO sqlite_sequence(name, seq) SELECT 'memory_14', 0 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name='memory_14');
UPDATE sqlite_sequence SET seq = max(seq, coalesce((SELECT seq FROM sqlite_sequence WHERE name='memory'), 0)) WHERE name='memory_14';
DROP TABLE memory;
ALTER TABLE memory_14 RENAME TO memory;
CREATE UNIQUE INDEX one_active_decision ON memory(project_id, topic_key) WHERE topic_key IS NOT NULL AND state='active' AND aside=0;
CREATE UNIQUE INDEX one_active_chain ON memory(thread, aside) WHERE thread IS NOT NULL AND state='active';
CREATE INDEX one_aside_topic ON memory(project_id, topic_key) WHERE topic_key IS NOT NULL AND state='active' AND aside=1;
CREATE INDEX memory_live ON memory(project_id, state, expires_ms);
CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, occurred_ms, seq, expires_ms) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_ckpt_branch ON memory(project_id, worktree_id, branch, seq) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_ckpt_session ON memory(project_id, worktree_id, host, session_id, seq) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_dec_trust ON memory(project_id, trust, verified_ms, seq) WHERE kind='decision' AND state='active';
CREATE INDEX memory_delta ON memory(project_id, seq, host, session_id, expires_ms) WHERE kind IN ('decision','preference') AND state='active';
CREATE INDEX standing_order ON memory(project_id, verified_ms, seq) WHERE state='active' AND standing=1;
CREATE INDEX decision_history ON memory(project_id, topic_key, revision) WHERE topic_key IS NOT NULL;
CREATE INDEX chain_history ON memory(thread, revision) WHERE thread IS NOT NULL;
CREATE INDEX item_title ON memory(project_id, title) WHERE kind<>'checkpoint' AND state='active';
CREATE INDEX item_body ON memory(project_id, substr(body, 1, 64)) WHERE kind<>'checkpoint' AND state='active';
CREATE TRIGGER memory_ai AFTER INSERT ON memory BEGIN
  INSERT INTO memory_fts(rowid, fts_text) VALUES (new.id, new.fts_text);
END;
CREATE TRIGGER memory_ad AFTER DELETE ON memory BEGIN
  INSERT INTO memory_fts(memory_fts, rowid, fts_text) VALUES ('delete', old.id, old.fts_text);
END;
CREATE TRIGGER memory_au AFTER UPDATE OF fts_text ON memory BEGIN
  INSERT INTO memory_fts(memory_fts, rowid, fts_text) VALUES ('delete', old.id, old.fts_text);
  INSERT INTO memory_fts(rowid, fts_text) VALUES (new.id, new.fts_text);
END;
CREATE TRIGGER memory_thread AFTER INSERT ON memory WHEN new.thread IS NULL AND new.kind<>'checkpoint' BEGIN
  UPDATE memory SET thread = new.id WHERE id = new.id;
END;
-- the chain of a topic is numbered by its first row; what the user said or entered stays confirmed
UPDATE memory SET thread = (SELECT min(f.id) FROM memory f WHERE f.project_id = memory.project_id AND f.topic_key = memory.topic_key),
  verification = CASE WHEN standing=1 OR trust='user' THEN 'confirmed' ELSE 'unverified' END WHERE kind<>'checkpoint';
CREATE TABLE tombstone_14(project_id TEXT NOT NULL,
  key_type TEXT NOT NULL CHECK(key_type IN ('topic','event','text')), key TEXT NOT NULL,
  at_ms INTEGER NOT NULL, until_ms INTEGER NOT NULL,
  PRIMARY KEY(project_id, key_type, key));
INSERT INTO tombstone_14 SELECT project_id, key_type, key, at_ms, until_ms FROM tombstone;
DROP TABLE tombstone;
ALTER TABLE tombstone_14 RENAME TO tombstone;
CREATE TABLE item_anchor(memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE, n INTEGER NOT NULL,
  path TEXT NOT NULL, lines INTEGER NOT NULL, sha TEXT NOT NULL, first_sha TEXT NOT NULL,
  PRIMARY KEY(memory_id, n)) WITHOUT ROWID;
CREATE TABLE item_shown(host TEXT NOT NULL, session_id TEXT NOT NULL,
  memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE,
  PRIMARY KEY(host, session_id, memory_id),
  FOREIGN KEY(host, session_id) REFERENCES session(host, session_id) ON DELETE CASCADE) WITHOUT ROWID;
CREATE INDEX item_shown_item ON item_shown(memory_id);
ALTER TABLE scope ADD COLUMN forget_gen INTEGER NOT NULL DEFAULT 0;
ALTER TABLE handoff ADD COLUMN goal_expires_ms INTEGER;
ALTER TABLE handoff ADD COLUMN lapsed INTEGER NOT NULL DEFAULT 0;
ALTER TABLE handoff_item ADD COLUMN expires_ms INTEGER;
UPDATE meta SET v='14' WHERE k='schema_version';
";

/// Schema 14 to 15 (0041 knowledge items by the summarizer, spec 2). Added columns and one partial index only: `memory.by_summary`,
/// `source_turn` and `source_ms` (the last turn of the group and its close; NULL on every other row) and the four item counts of a run.
/// A fresh database runs it after schema 14.
const MIGRATE_15: &str = "
ALTER TABLE memory ADD COLUMN by_summary INTEGER NOT NULL DEFAULT 0 CHECK(by_summary IN (0,1));
ALTER TABLE memory ADD COLUMN source_turn INTEGER;
ALTER TABLE memory ADD COLUMN source_ms INTEGER;
CREATE INDEX memory_summary ON memory(host, session_id) WHERE by_summary=1;
ALTER TABLE summary_log ADD COLUMN items_stored INTEGER;
ALTER TABLE summary_log ADD COLUMN items_corrected INTEGER;
ALTER TABLE summary_log ADD COLUMN items_unchanged INTEGER;
ALTER TABLE summary_log ADD COLUMN items_refused INTEGER;
UPDATE meta SET v='15' WHERE k='schema_version';
";

/// Schema 15 to 16 (0050 a key for each work, spec 1 to 3): every handoff document becomes a row with an id, the work, and its entries and
/// revisions hang on that id. It runs with foreign keys off; [`migrate_16`] compares the rows and checks the keys before the commit. A fresh
/// database runs it after schema 15, on empty tables.
///
/// - `handoff`: `id` from `meta.next_seq`, given to the documents in the order of their revisions; `worktree_id` an ordinary column;
///   `branch`, `ended_ms` and `ended_by` (the last two only together), NULL until a build that ends works.
/// - `handoff_item`, `handoff_rev`: `work_id` instead of `worktree_id`; `handoff_item.basis` (NULL: unknown). A revision whose document does
///   not exist is not copied; no path of the product leaves one.
/// - `handoff_event` keeps its key and gains `work_id`, without a reference; `session.work_id` is unbound by the database when its work is
///   deleted, `turn.work_id` keeps the number. Nothing writes either yet.
/// - Indexes: the works of a worktree, the entries of a work, the sessions of a work, of a host process and the waiting ones of a worktree,
///   and the live items of a project in `seq` order. The two checkpoint indexes no read uses go.
#[doc(hidden)]
pub const MIGRATE_16: [&str; 31] = [
    "CREATE TABLE handoff_16(id INTEGER PRIMARY KEY, worktree_id TEXT NOT NULL, project_id TEXT NOT NULL,
       goal TEXT NOT NULL DEFAULT '', goal_host TEXT, goal_session TEXT, goal_ms INTEGER, goal_source INTEGER,
       revision INTEGER NOT NULL, base_rev INTEGER NOT NULL, updated_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL, host TEXT NOT NULL,
       goal_expires_ms INTEGER, lapsed INTEGER NOT NULL DEFAULT 0,
       branch TEXT, ended_ms INTEGER, ended_by TEXT CHECK(ended_by IN ('user','summarizer')),
       CHECK((ended_ms IS NULL) = (ended_by IS NULL)))",
    "INSERT INTO handoff_16(id, worktree_id, project_id, goal, goal_host, goal_session, goal_ms, goal_source, revision, base_rev, updated_ms,
       expires_ms, host, goal_expires_ms, lapsed)
     SELECT (SELECT CAST(v AS INTEGER) FROM meta WHERE k='next_seq') - 1 + row_number() OVER (ORDER BY revision), worktree_id, project_id, goal,
       goal_host, goal_session, goal_ms, goal_source, revision, base_rev, updated_ms, expires_ms, host, goal_expires_ms, lapsed FROM handoff",
    "UPDATE meta SET v = CAST(v AS INTEGER) + (SELECT count(*) FROM handoff_16) WHERE k='next_seq'",
    "CREATE TABLE handoff_item_16(id INTEGER PRIMARY KEY, work_id INTEGER NOT NULL REFERENCES handoff_16(id) ON DELETE CASCADE,
       section TEXT NOT NULL CHECK(section IN ('changed','agreed','tried','open','next')),
       text TEXT NOT NULL, host TEXT NOT NULL, session_id TEXT, written_ms INTEGER NOT NULL, source_memory_id INTEGER, expires_ms INTEGER,
       basis TEXT CHECK(basis IN ('user','agent')))",
    "INSERT INTO handoff_item_16(id, work_id, section, text, host, session_id, written_ms, source_memory_id, expires_ms)
     SELECT i.id, h.id, i.section, i.text, i.host, i.session_id, i.written_ms, i.source_memory_id, i.expires_ms
     FROM handoff_item i JOIN handoff_16 h ON h.worktree_id = i.worktree_id",
    "CREATE TABLE handoff_rev_16(work_id INTEGER NOT NULL, revision INTEGER NOT NULL,
       actor TEXT NOT NULL CHECK(actor IN ('agent','summarizer','user','migration')), host TEXT, session_id TEXT,
       removed INTEGER NOT NULL DEFAULT 0, goal_changed INTEGER NOT NULL DEFAULT 0, cleared INTEGER NOT NULL DEFAULT 0, at_ms INTEGER NOT NULL,
       PRIMARY KEY(work_id, revision)) WITHOUT ROWID",
    "INSERT INTO handoff_rev_16(work_id, revision, actor, host, session_id, removed, goal_changed, cleared, at_ms)
     SELECT h.id, r.revision, r.actor, r.host, r.session_id, r.removed, r.goal_changed, r.cleared, r.at_ms
     FROM handoff_rev r JOIN handoff_16 h ON h.worktree_id = r.worktree_id",
    "ALTER TABLE handoff_event ADD COLUMN work_id INTEGER",
    "UPDATE handoff_event SET work_id = (SELECT id FROM handoff_16 h WHERE h.worktree_id = handoff_event.worktree_id)",
    "DROP TABLE handoff_item",
    "DROP TABLE handoff_rev",
    "DROP TABLE handoff",
    "ALTER TABLE handoff_16 RENAME TO handoff",
    "ALTER TABLE handoff_item_16 RENAME TO handoff_item",
    "ALTER TABLE handoff_rev_16 RENAME TO handoff_rev",
    "CREATE INDEX handoff_worktree ON handoff(worktree_id, revision)",
    "CREATE INDEX handoff_project ON handoff(project_id)",
    "CREATE INDEX handoff_goal_author ON handoff(goal_host, goal_session) WHERE goal_session IS NOT NULL",
    "CREATE INDEX handoff_item_work ON handoff_item(work_id, id)",
    "CREATE INDEX handoff_item_author ON handoff_item(host, session_id) WHERE session_id IS NOT NULL",
    "CREATE INDEX handoff_item_source ON handoff_item(source_memory_id) WHERE source_memory_id IS NOT NULL",
    "CREATE INDEX handoff_rev_at ON handoff_rev(at_ms)",
    "ALTER TABLE session ADD COLUMN work_id INTEGER REFERENCES handoff(id) ON DELETE SET NULL",
    "ALTER TABLE turn ADD COLUMN work_id INTEGER",
    "CREATE INDEX session_work ON session(work_id) WHERE work_id IS NOT NULL",
    "CREATE INDEX session_process ON session(host_pid, host_ctime) WHERE host_pid IS NOT NULL",
    "CREATE INDEX session_waiting ON session(worktree_id) WHERE pending_ms IS NOT NULL",
    // `seq > 0` holds for every row. It is there so that no other statement of the product takes this index (one that binds 0 to `seq > ?`
    // could; the delta, which does, names its own): statistics taken on an empty table call a partial index empty, and the planner then
    // scanned it for any statement that asks for active rows
    "CREATE INDEX memory_newest ON memory(project_id, seq) WHERE state='active' AND seq > 0",
    "DROP INDEX memory_ckpt_worktree",
    "DROP INDEX memory_ckpt_branch",
    "UPDATE meta SET v='16' WHERE k='schema_version'",
];

/// Schema 15 to 16 inside the caller's transaction, which runs with foreign keys off: a document, entry, revision or event lost, or a key left
/// dangling, is an error, which rolls it back. `stop` ends it with an error before the statement of that number, as a process that ends there
/// would (tests); the product passes `usize::MAX`.
#[doc(hidden)]
pub fn migrate_16(tx: &Connection, stop: usize) -> rusqlite::Result<()> {
    let refused = |m: &str| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT), Some(m.into()));
    let rows = |revisions: &str| {
        tx.query_row(
            &format!(
                "SELECT json_array((SELECT count(*) FROM handoff), (SELECT count(*) FROM handoff_item), (SELECT count(*) FROM handoff_rev{revisions}),
                   (SELECT count(*) FROM handoff_event))"
            ),
            [],
            |r| r.get::<_, String>(0),
        )
    };
    let before = rows(" WHERE worktree_id IN (SELECT worktree_id FROM handoff)")?;
    for (i, sql) in MIGRATE_16.iter().enumerate() {
        if i == stop {
            return Err(refused("schema 16 stopped"));
        }
        tx.execute_batch(sql)?;
    }
    let dangling: i64 = tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
    let after = rows("")?;
    if after != before || dangling != 0 {
        return Err(refused(&format!("schema 16 would lose or orphan rows: {before} became {after}, {dangling} dangling keys")));
    }
    Ok(())
}

/// Schema 16 to 17 (0057 works in order, spec 1): when what an edit says happened, as (time, number), and which turns were on a work. No text.
///
/// - `handoff`: the position of the goal (kept when the goal is cleared), of the last summary applied (`applied`), of "done" with the session
///   that said it, and of the end of a work that a summary ended. `handoff_item`: the position of the entry. A goal or entry without one counts
///   by its `goal_ms` or `written_ms` and its revision or id.
/// - `work_turn`: the consumed and aged-out turns of a work, with the time each came to it (`came_ms`), which can be after its close. The session has no reference: its row can go before.
/// - `turn.work_ms`: when the turn got its work, open or closed, when that was after its capture; NULL: at its capture. The index finds the sessions
///   with closed turns that wait on a work, each with its first.
/// - An end that a summary made stands at its time and the work's present revision. Nothing else is made up.
#[doc(hidden)]
pub const MIGRATE_17: [&str; 19] = [
    "ALTER TABLE handoff ADD COLUMN goal_pos_ms INTEGER",
    "ALTER TABLE handoff ADD COLUMN goal_pos INTEGER",
    "ALTER TABLE handoff ADD COLUMN applied_ms INTEGER",
    "ALTER TABLE handoff ADD COLUMN applied INTEGER",
    "ALTER TABLE handoff ADD COLUMN done_ms INTEGER",
    "ALTER TABLE handoff ADD COLUMN done_pos INTEGER",
    "ALTER TABLE handoff ADD COLUMN done_host TEXT",
    "ALTER TABLE handoff ADD COLUMN done_session TEXT",
    "ALTER TABLE handoff ADD COLUMN end_pos_ms INTEGER",
    "ALTER TABLE handoff ADD COLUMN end_pos INTEGER",
    "ALTER TABLE handoff_item ADD COLUMN pos_ms INTEGER",
    "ALTER TABLE handoff_item ADD COLUMN pos INTEGER",
    "CREATE TABLE work_turn(work_id INTEGER NOT NULL REFERENCES handoff(id) ON DELETE CASCADE, host TEXT NOT NULL, session_id TEXT NOT NULL,
       turn INTEGER NOT NULL, came_ms INTEGER NOT NULL, closed_ms INTEGER NOT NULL, PRIMARY KEY(host, session_id, turn)) WITHOUT ROWID",
    "CREATE INDEX work_turn_work ON work_turn(work_id, closed_ms)",
    "CREATE INDEX work_turn_closed ON work_turn(closed_ms)",
    "ALTER TABLE turn ADD COLUMN work_ms INTEGER",
    "CREATE INDEX turn_work ON turn(work_id, host, session_id, closed_ms, turn)",
    "UPDATE handoff SET end_pos_ms = ended_ms, end_pos = revision WHERE ended_by = 'summarizer'",
    "UPDATE meta SET v='17' WHERE k='schema_version'",
];

/// Schema 16 to 17 inside the caller's transaction; `stop` as for [`migrate_16`].
#[doc(hidden)]
pub fn migrate_17(tx: &Connection, stop: usize) -> rusqlite::Result<()> {
    for (i, sql) in MIGRATE_17.iter().enumerate() {
        if i == stop {
            return Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT), Some("schema 17 stopped".into())));
        }
        tx.execute_batch(sql)?;
    }
    Ok(())
}

/// Schema 17 to 18 (0059 memory in sight, spec 3): `item_shown.title_only`, 1 for an item of which the session was given the title alone, and the
/// index of the two reads of a start's list of titles. No row changes.
#[doc(hidden)]
pub const MIGRATE_18: [&str; 3] = [
    "ALTER TABLE item_shown ADD COLUMN title_only INTEGER NOT NULL DEFAULT 0",
    "CREATE INDEX memory_titles ON memory(project_id, kind, seq, expires_ms) WHERE state='active' AND kind IN ('fact','lesson','reference')",
    "UPDATE meta SET v='18' WHERE k='schema_version'",
];

/// Schema 17 to 18 inside the caller's transaction; `stop` as for [`migrate_16`].
#[doc(hidden)]
pub fn migrate_18(tx: &Connection, stop: usize) -> rusqlite::Result<()> {
    for (i, sql) in MIGRATE_18.iter().enumerate() {
        if i == stop {
            return Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT), Some("schema 18 stopped".into())));
        }
        tx.execute_batch(sql)?;
    }
    Ok(())
}

/// Schema 18 to 19 (0061 finished works, spec 2): when a session last went from a work to another one, when a work was last opened by its number or
/// restored, whether a revision put something in, and which hook brought a session to its worktree and which one chose its work there; with the
/// indexes of a work's edits by agents and of its waiting turns by time. All are NULL in every row there is, but that a revision counts as one that
/// wrote: nothing is made up of what was left before.
#[doc(hidden)]
pub const MIGRATE_19: [&str; 8] = [
    "ALTER TABLE session ADD COLUMN came_seq INTEGER",
    "ALTER TABLE session ADD COLUMN chose_seq INTEGER",
    "ALTER TABLE handoff ADD COLUMN left_ms INTEGER",
    "ALTER TABLE handoff ADD COLUMN opened_ms INTEGER",
    "ALTER TABLE handoff_rev ADD COLUMN wrote INTEGER NOT NULL DEFAULT 1",
    "CREATE INDEX handoff_rev_edit ON handoff_rev(work_id, at_ms) WHERE actor = 'agent' AND wrote = 1",
    "CREATE INDEX turn_closed ON turn(work_id, closed_ms) WHERE closed_ms IS NOT NULL",
    "UPDATE meta SET v='19' WHERE k='schema_version'",
];

/// Schema 18 to 19 inside the caller's transaction; `stop` as for [`migrate_16`].
#[doc(hidden)]
pub fn migrate_19(tx: &Connection, stop: usize) -> rusqlite::Result<()> {
    for (i, sql) in MIGRATE_19.iter().enumerate() {
        if i == stop {
            return Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT), Some("schema 19 stopped".into())));
        }
        tx.execute_batch(sql)?;
    }
    Ok(())
}

/// Schema 19 to 20 (0065): the parts of a call's tokens beside its whole input and output, as the backend reports them. NULL in every row there is:
/// nothing is made up of what was not kept.
#[doc(hidden)]
pub const MIGRATE_20: [&str; 4] = [
    "ALTER TABLE summary_log ADD COLUMN reasoning_tokens INTEGER",
    "ALTER TABLE summary_log ADD COLUMN cached_tokens INTEGER",
    "ALTER TABLE summary_log ADD COLUMN written_tokens INTEGER",
    "UPDATE meta SET v='20' WHERE k='schema_version'",
];

/// Schema 19 to 20 inside the caller's transaction; `stop` as for [`migrate_16`].
#[doc(hidden)]
pub fn migrate_20(tx: &Connection, stop: usize) -> rusqlite::Result<()> {
    for (i, sql) in MIGRATE_20.iter().enumerate() {
        if i == stop {
            return Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT), Some("schema 20 stopped".into())));
        }
        tx.execute_batch(sql)?;
    }
    Ok(())
}

/// Schema 20 to 21 (0089, spec 1): every checkpoint goes, in any state, and `memory_source`, which only checkpoints had, with its indexes. Foreign keys
/// are off in a migration, so the rows of the other tables that name one are deleted here. A goal or entry that recorded one keeps its text. The
/// CHECK of `memory.kind` still allows the word: taking it out would copy the whole table.
#[doc(hidden)]
pub const MIGRATE_21: [&str; 12] = [
    "DELETE FROM item_shown WHERE memory_id IN (SELECT id FROM memory WHERE kind='checkpoint')",
    "DELETE FROM item_anchor WHERE memory_id IN (SELECT id FROM memory WHERE kind='checkpoint')",
    "DELETE FROM decision_attest WHERE memory_id IN (SELECT id FROM memory WHERE kind='checkpoint')",
    "DELETE FROM decision_flag WHERE memory_id IN (SELECT id FROM memory WHERE kind='checkpoint')",
    "UPDATE handoff_item SET source_memory_id = NULL WHERE source_memory_id IN (SELECT id FROM memory WHERE kind='checkpoint')",
    "UPDATE handoff SET goal_source = NULL WHERE goal_source IN (SELECT id FROM memory WHERE kind='checkpoint')",
    "DROP TABLE memory_source",
    "DELETE FROM memory WHERE kind='checkpoint'",
    "DROP INDEX IF EXISTS memory_ckpt_worktree",
    "DROP INDEX IF EXISTS memory_ckpt_branch",
    "DROP INDEX IF EXISTS memory_ckpt_session",
    "UPDATE meta SET v='21' WHERE k='schema_version'",
];

/// Schema 20 to 21 inside the caller's transaction, which runs with foreign keys off: an item, entry or work lost, or a key left dangling, is an
/// error, which rolls it back; `stop` as for [`migrate_16`].
#[doc(hidden)]
pub fn migrate_21(tx: &Connection, stop: usize) -> rusqlite::Result<()> {
    let refused = |m: &str| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT), Some(m.into()));
    let rows = || {
        tx.query_row("SELECT json_array((SELECT count(*) FROM memory WHERE kind<>'checkpoint'), (SELECT count(*) FROM handoff_item), (SELECT count(*) FROM handoff))", [], |r| r.get::<_, String>(0))
    };
    let before = rows()?;
    for (i, sql) in MIGRATE_21.iter().enumerate() {
        if i == stop {
            return Err(refused("schema 21 stopped"));
        }
        tx.execute_batch(sql)?;
    }
    let dangling: i64 = tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
    let after = rows()?;
    if after != before || dangling != 0 {
        return Err(refused(&format!("schema 21 would lose or orphan rows: {before} became {after}, {dangling} dangling keys")));
    }
    Ok(())
}

/// The expiries of a migrated document (0034 spec 1; `?1` `retention.checkpoint`, `?2` `:now + retention.grace`): a goal or entry keeps its own
/// last edit plus the retention, at least the grace, never past its document; the document then holds the latest of them, or, holding nothing,
/// its last edit plus the retention.
const EXPIRIES_14: [&str; 3] = [
    "UPDATE handoff SET goal_expires_ms = min(expires_ms, max(coalesce(goal_ms, updated_ms) + ?1, ?2)) WHERE goal <> ''",
    "UPDATE handoff_item SET expires_ms = (SELECT min(h.expires_ms, max(handoff_item.written_ms + ?1, ?2)) FROM handoff h WHERE h.worktree_id = handoff_item.worktree_id)",
    "UPDATE handoff SET expires_ms = coalesce(nullif(max(coalesce(goal_expires_ms, 0),
       coalesce((SELECT max(i.expires_ms) FROM handoff_item i WHERE i.worktree_id = handoff.worktree_id), 0)), 0), updated_ms + ?1) WHERE ?2 IS NOT NULL",
];

/// Schema 13 to 14 inside the caller's transaction, which runs with foreign keys off; a child row lost or a key left dangling rolls it back.
fn migrate_14(tx: &Connection, retention: i64, floor: i64) -> rusqlite::Result<()> {
    let children = |tx: &Connection| {
        tx.query_row(
            "SELECT (SELECT count(*) FROM memory_source), (SELECT count(*) FROM decision_attest), (SELECT count(*) FROM decision_flag)",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        )
    };
    let before = children(tx)?;
    tx.execute_batch(MIGRATE_14)?;
    for sql in EXPIRIES_14 {
        tx.execute(sql, params![retention, floor])?;
    }
    let dangling: i64 = tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
    if children(tx)? != before || dangling != 0 {
        return Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT), Some("schema 14 would lose or orphan rows".into())));
    }
    Ok(())
}

/// Runs `f` with foreign keys off, read back before any transaction begins (inside one the pragma does nothing), and on again on every path.
fn without_foreign_keys<T>(conn: &mut Connection, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    conn.execute_batch("PRAGMA foreign_keys=OFF")?;
    let out = match conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, bool>(0)) {
        Ok(false) => f(conn),
        Ok(true) => Err(rusqlite::Error::InvalidParameterName("foreign keys could not be turned off".into())),
        Err(e) => Err(e),
    };
    conn.execute_batch("PRAGMA foreign_keys=ON")?;
    out
}

/// Schema 11 to 12 (0023): the `session` columns and the index no current code path reads or writes are dropped. The columns belong to the
/// ordered processing of before 0022 (the split position, the failed range, the fixed sample, the unknown-format block, the open-turn call
/// time) and to the daily wait notices (`wait_day`, `wait_issued_day`, `wait_ack_day`); a session that used any of them was flagged
/// `legacy` by `MIGRATE_11`, and the legacy guard keeps pruning off it. `summary_log_session` served only the removed hourly count;
/// `summary_log_at` stays. `summary_item`, `retry_*`, `fails`, `hold_*`, `wait_id`, `wait_reason`, `wait_ack_id`, `pending_ms`, `handoff`,
/// `turn_gen` and `legacy` stay. No row of any other column changes. A fresh database runs it after `MIGRATE_11`.
const MIGRATE_12: &str = "
DROP INDEX summary_log_session;
ALTER TABLE session DROP COLUMN summary_record_sha;
ALTER TABLE session DROP COLUMN summary_more;
ALTER TABLE session DROP COLUMN block_len;
ALTER TABLE session DROP COLUMN block_parser;
ALTER TABLE session DROP COLUMN fault_end_offset;
ALTER TABLE session DROP COLUMN fault_end_item;
ALTER TABLE session DROP COLUMN fault_prefix;
ALTER TABLE session DROP COLUMN fault_backend;
ALTER TABLE session DROP COLUMN fault_phase;
ALTER TABLE session DROP COLUMN open_call_ms;
ALTER TABLE session DROP COLUMN wait_day;
ALTER TABLE session DROP COLUMN wait_issued_day;
ALTER TABLE session DROP COLUMN wait_ack_day;
UPDATE meta SET v='12' WHERE k='schema_version';
";

/// Schema 10 to 11 (0022 turn digest): the per-turn digest and the flag of the work that was pending before it.
///
/// - `turn`: one row per main prompt, keyed (host, session, turn) with the number from `meta.next_seq`. `rid` is the digest of the host's
///   own turn identity (never the id); `prompt` and `answer` are redacted, cut text (or NULL) with the boundaries of their preserved spans as
///   JSON byte ranges (`prompt_spans`, `answer_spans`); `quiet` marks a control or analysis turn, whose answer is not kept. `closed_ms` is set
///   once and `version` changes with every change of the digest. `task_id` and `task_epoch` are the selection this hook committed and
///   `worktree_id` the worktree bound at the prompt. `close_gen` and `close_end` (the transcript end then) belong to the first close;
///   `stop_worktree`, `stop_branch` and `stop_head` are the attribution read for that close (NULL until read), and `anchor` the transcript
///   byte from which the structure-only turn-end check looks (0 for a file the host had not created yet) on `anchor_path`, the transcript it
///   was taken on. `malformed` and `retry_unit` are the malformed-answer retry state the next step uses.
/// - `session.turn_gen`: the generation of what opened the session's newest turn row: a prompt hook's `hook_seq`, or the one a question-tool answer
///   took when it arrived. It outlives the row (consumed or dropped), so an older prompt or answer opens nothing, checked and set in the capture transaction.
/// - `turn_mark`: the content-free identity mark of a consumed or dropped turn, until its expiry.
/// - `summary_log.dropped_turns`: the number of turns a `dropped_old` row (the retention drop of one session at one look) removed; NULL on every
///   other row, existing ones included.
/// - `session.legacy`: the work captured before the digest, to be consumed without a call at the first look. It is set on every session with
///   a stored transcript path (the end of its source is not known inside a migration) and on every session with any other legacy state
///   active: a position (a NULL one included), a split, a record digest, a retry, a fault, a hold, a block or pending work.
///   No existing row, id, receipt or position is changed.
const MIGRATE_11: &str = "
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
UPDATE session SET legacy = 1
  WHERE transcript_path IS NOT NULL OR summary_offset IS NULL OR summary_offset > 0 OR summary_item > 0 OR summary_more = 1
     OR summary_record_sha IS NOT NULL OR retry_ms IS NOT NULL OR retry_reason IS NOT NULL OR fault_end_offset IS NOT NULL
     OR fault_phase IS NOT NULL OR hold_reason IS NOT NULL OR block_len IS NOT NULL OR pending_ms IS NOT NULL;
UPDATE meta SET v='11' WHERE k='schema_version';
";

/// Schema 9 to 10 (0020 late summaries): the work time of a checkpoint (`memory.occurred_ms`) apart from its write time needs the bounded
/// reads of the worktree's checkpoints in work order, so `memory_ckpt_worktree` is made again with `occurred_ms` before `seq` in each of its
/// two groups (held and ordinary; the rows written before the change have equal write and work time, so their order is unchanged).
/// `summary_log.prompt_sha` holds the digest of a call's prompt (NULL for a row of no call and for rows before the change) and
/// `task.touched_ms` the time a user last touched an open task (NULL: never). The backfill counts what is known now as a touch: a name,
/// a group, a served task block (`delivery.source = 'task'`) or a session whose selection is the task; a selection known only from
/// deliveries older than their retention is not counted (the owner's ruling, U220). No row, id, receipt or position changes.
const MIGRATE_10: &str = "
DROP INDEX memory_ckpt_worktree;
CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, (expires_ms = 253402300799999), occurred_ms, seq, expires_ms, task_id) WHERE kind='checkpoint' AND state='active';
ALTER TABLE summary_log ADD COLUMN prompt_sha TEXT;
ALTER TABLE task ADD COLUMN touched_ms INTEGER;
UPDATE meta SET v='10' WHERE k='schema_version';
";

/// The backfill of `task.touched_ms` (`?1`: the oldest `served_ms` of a delivery still within its retention, the guarded clock minus
/// `delivery::KEEP`): a delivery that prune has not deleted yet but is older than its retention is not a touch, as one already pruned is not.
const BACKFILL_10: &str = "
UPDATE task SET touched_ms = created_ms
  WHERE name IS NOT NULL OR group_id IS NOT NULL
     OR EXISTS (SELECT 1 FROM delivery d WHERE d.source = 'task' AND d.task_id = task.id AND d.served_ms >= ?1)
     OR EXISTS (SELECT 1 FROM session s WHERE s.task_id = task.id);
";

/// Schema 8 to 9 (0017 task-continuity): tasks, and the storage the later steps of that change use, all in this one migration so
/// version 9 means one layout. A fresh database runs it right after `MIGRATE_8`; a migrated one then protects its unfinished
/// checkpoints (`protect_legacy`), a fresh one has none. No existing column, id, receipt number or position is touched.
///
/// - `task`: a never-reused number (`AUTOINCREMENT`); `head_id` is the exact checkpoint that holds its
///   protected position (no foreign key: a purged head leaves the number, which is how an older row is kept from taking its place; the
///   row is deleted with its head) and the only place its project and worktree are read from (a task is only ever judged together with
///   that head, which names it back through `memory.task_id`), `head_expires_ms` that head's own ordinary deadline while its stored expiry is the long sentinel of
///   a standing decision, `closed_ms` an explicit closure, `name` an optional short label (the head's title is the default) and
///   `group_id` a navigation link. The body of a checkpoint stays in `memory`, once.
/// - `session`: `task_id` and `task_epoch` (the selection of a session and its switch counter), `recheck_*` (the one-use intent to
///   look once more at a pending handoff of another session). Written by P8d2; P8d1 only reads the selection.
/// - `memory.task_id`: the one task a checkpoint belongs to, set when it is written as that task's head and never changed; the history
///   of a task is exactly its members (`memory_task`), never the `memory_source` links, which are dependencies of any kind. A row of no
///   task (a completed record, a decision) has none; a deleted head leaves its older members a number no task answers to.
/// - `delivery.task_id`: the task a served block belongs to (P8d2).
/// - `memory_range`: the bounded location and integrity of the input range a checkpoint was written from, with a digest of the path
///   binding (both the raw 32 bytes of a SHA-256, never a path or text; P8d3, P8d4).
///
/// Two earlier indexes are made again under the same names (P8d4): `memory_ckpt_worktree` holds the worktree's active checkpoints in two
/// ordered groups, by the expression `expires_ms = <the literal of HELD_EXPIRES>` (protected or not) and then `seq`, and also
/// carries the deadline and the task of a row. The protected rows (the open tasks) are read and counted without touching an ordinary row,
/// the newest rows of both groups are the merge of two ordered reads (a query names the expression exactly as it is
/// written here), and `standing_order` holds only the standing decisions it is read for. `memory_delta` is made again
/// the same way (U133): the active decisions by project and `seq`, with the host, session and expiry the prompt delta filters and counts
/// on; the selected task's head is read by its key.
const MIGRATE_9: &str = "
CREATE TABLE task(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT,
  created_ms INTEGER NOT NULL, closed_ms INTEGER, head_id INTEGER, head_expires_ms INTEGER, group_id INTEGER);
CREATE INDEX task_head ON task(head_id) WHERE head_id IS NOT NULL;
ALTER TABLE session ADD COLUMN task_id INTEGER;
ALTER TABLE session ADD COLUMN task_epoch INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN recheck_host TEXT;
ALTER TABLE session ADD COLUMN recheck_session TEXT;
ALTER TABLE session ADD COLUMN recheck_epoch INTEGER;
ALTER TABLE delivery ADD COLUMN task_id INTEGER;
ALTER TABLE memory ADD COLUMN task_id INTEGER;
CREATE INDEX memory_task ON memory(task_id, seq) WHERE task_id IS NOT NULL;
DROP INDEX memory_ckpt_worktree;
CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, (expires_ms = 253402300799999), seq, expires_ms, task_id) WHERE kind='checkpoint' AND state='active';
DROP INDEX standing_order;
CREATE INDEX standing_order ON memory(project_id, verified_ms, seq) WHERE kind='decision' AND state='active' AND standing=1;
DROP INDEX memory_delta;
CREATE INDEX memory_delta ON memory(project_id, seq, host, session_id, expires_ms) WHERE kind='decision' AND state='active';
CREATE TABLE memory_range(memory_id INTEGER PRIMARY KEY REFERENCES memory(id) ON DELETE CASCADE,
  from_offset INTEGER NOT NULL, to_offset INTEGER NOT NULL, range_sha BLOB NOT NULL, path_sha BLOB NOT NULL, parser INTEGER NOT NULL);
UPDATE meta SET v='9' WHERE k='schema_version';
";

/// Schema 7 to 8 (0017 spec 5.3): the standing and notice state, prepared for the steps that fill it. Every column is 0 or NULL for
/// existing rows (all start ordinary, with no attestation, flag or event) and no existing column, id, receipt number or position
/// is touched. A fresh database runs it right after `MIGRATE_7`, so the columns sit last in both.
///
/// - `memory`: `standing` and `attest_sha` (the quote evidence of a standing row), `standing_note`, `decision_retired` (an explicit
///   retirement of the current decision).
/// - `decision_attest`: the distinct sessions that verified one ordinary decision (`session_sha` hashes the host/session pair).
/// - `decision_flag`: conflict, drift and age labels of a standing decision.
/// - `standing_event`: the admission and change history, numbered from `meta.next_seq`; no foreign key and no text, so a purge
///   or a deleted row leaves no title, quote or digest in it.
/// - `notice_seen`: per host and scope the mark of what the user was shown (the UTC day of an `expiry` or `handoff` notice; for
///   `standing` the last event number, with the counts `held` and `held_upto` that pruned events were folded into).
/// - `notice_issued`: the receipts `notice1:<id>` the hook acknowledges after it wrote its output.
///
/// The indexes serve the admission window, the notice count above a mark, the standing order and a decision topic's history (the newest
/// retained row of a topic without an active one: retired head, markers and the next revision), in every state and not unique. The planner statistics are
/// refreshed after the migration, as for schema 7.
const MIGRATE_8: &str = "
ALTER TABLE memory ADD COLUMN standing INTEGER NOT NULL DEFAULT 0;
ALTER TABLE memory ADD COLUMN attest_sha TEXT;
ALTER TABLE memory ADD COLUMN standing_note TEXT;
ALTER TABLE memory ADD COLUMN decision_retired INTEGER NOT NULL DEFAULT 0;
CREATE TABLE decision_attest(memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE,
  session_sha TEXT NOT NULL, first_ms INTEGER NOT NULL, attest_sha TEXT NOT NULL,
  PRIMARY KEY(memory_id, session_sha));
ALTER TABLE session ADD COLUMN standing_promotions INTEGER NOT NULL DEFAULT 0;
CREATE TABLE decision_flag(memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('conflict','drift','age')), worktree_id TEXT NOT NULL DEFAULT '',
  at_ms INTEGER NOT NULL, detail TEXT,
  PRIMARY KEY(memory_id, kind, worktree_id));
CREATE TABLE standing_event(seq INTEGER PRIMARY KEY, project_id TEXT NOT NULL,
  memory_id INTEGER NOT NULL, kind TEXT NOT NULL,
  at_ms INTEGER NOT NULL);
CREATE INDEX standing_rate ON standing_event(project_id, kind, at_ms);
CREATE INDEX standing_notice ON standing_event(project_id, seq);
CREATE INDEX standing_order ON memory(project_id, standing, verified_ms, seq) WHERE kind='decision' AND state='active';
CREATE INDEX decision_history ON memory(project_id, topic_key, revision) WHERE kind='decision';
CREATE TABLE notice_seen(host TEXT NOT NULL, scope_id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('expiry','handoff','standing')), mark INTEGER NOT NULL,
  held INTEGER NOT NULL DEFAULT 0, held_upto INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(host, scope_id, kind));
CREATE TABLE notice_issued(id INTEGER PRIMARY KEY,
  host TEXT NOT NULL, session_id TEXT NOT NULL, kind TEXT NOT NULL, scope_id TEXT NOT NULL,
  mark INTEGER NOT NULL, issued_ms INTEGER NOT NULL);
UPDATE meta SET v='8' WHERE k='schema_version';
";

/// Schema 6 to 7 (0018 spec 3, 4, 7): the durable state of ordered processing, input faults, scheduling and wait notices, and
/// the indexes of the bounded reads. Every column is NULL or 0 for existing rows (nothing is in progress), and no
/// existing column, receipt number or offset is touched. A fresh database runs it right after `MIGRATE_5`, so the columns
/// sit last in both.
///
/// - Position (spec 3): `summary_item` is the next item of the record at `summary_offset`, `summary_record_sha` the digest of
///   that record while mid-record, `summary_more` the remaining-work flag of a split.
/// - Retry (spec 3, 4): `retry_reason` names why `retry_ms` is set (the time itself stays in `retry_ms`); `block_len` and
///   `block_parser` are the source length and parser version at the last unknown-format or missing-source block, so a
///   retry happens on a change of either.
/// - Input fault and hold (U106): `fault_end_offset` and `fault_end_item` end the failed range, `fault_prefix` is the next
///   prefix item count, `fault_backend` the backend that failed, `fault_phase` is `sample` while the fixed sample is due
///   first; `hold_reason` is set while the session is held, with the digests of the blocked record and of the model and
///   backend settings. No source text and no credential.
/// - Open turn (spec 4): `open_call_ms` is the time of the last open-turn call.
/// - Wait episode (spec 7): `wait_id` (from `meta.next_seq`), its reason and start UTC day, the day last issued to the host
///   and the last acknowledged id and day.
///
/// Backend state (circuit streak, stage, reason and deadline, usage-limit time) stays in `meta`; receipts of the
/// ledger and `recv_rowid` need no new column. The indexes serve the active-only partial reads (`expires_ms` stays a
/// filter) and the daily and hourly call counts.
const MIGRATE_7: &str = "
ALTER TABLE session ADD COLUMN summary_item INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN summary_record_sha TEXT;
ALTER TABLE session ADD COLUMN summary_more INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN retry_reason TEXT;
ALTER TABLE session ADD COLUMN block_len INTEGER;
ALTER TABLE session ADD COLUMN block_parser INTEGER;
ALTER TABLE session ADD COLUMN fault_end_offset INTEGER;
ALTER TABLE session ADD COLUMN fault_end_item INTEGER;
ALTER TABLE session ADD COLUMN fault_prefix INTEGER;
ALTER TABLE session ADD COLUMN fault_backend TEXT;
ALTER TABLE session ADD COLUMN fault_phase TEXT;
ALTER TABLE session ADD COLUMN hold_reason TEXT;
ALTER TABLE session ADD COLUMN hold_record_sha TEXT;
ALTER TABLE session ADD COLUMN hold_settings_sha TEXT;
ALTER TABLE session ADD COLUMN open_call_ms INTEGER;
ALTER TABLE session ADD COLUMN wait_id INTEGER;
ALTER TABLE session ADD COLUMN wait_reason TEXT;
ALTER TABLE session ADD COLUMN wait_day INTEGER;
ALTER TABLE session ADD COLUMN wait_issued_day INTEGER;
ALTER TABLE session ADD COLUMN wait_ack_id INTEGER;
ALTER TABLE session ADD COLUMN wait_ack_day INTEGER;
CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, seq) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_ckpt_branch ON memory(project_id, worktree_id, branch, seq) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_ckpt_session ON memory(project_id, worktree_id, host, session_id, seq) WHERE kind='checkpoint' AND state='active';
CREATE INDEX memory_dec_trust ON memory(project_id, trust, verified_ms, seq) WHERE kind='decision' AND state='active';
CREATE INDEX memory_delta ON memory(project_id, seq, host, session_id, kind, worktree_id, expires_ms) WHERE state='active';
CREATE INDEX summary_log_at ON summary_log(at_ms);
CREATE INDEX summary_log_session ON summary_log(host, session_id, at_ms) WHERE latency_ms IS NOT NULL;
UPDATE meta SET v='7' WHERE k='schema_version';
";

/// Schema 5 to 6 (0014 spec 3.2): `delivery` rebuilt with `abandoned` in its state `CHECK`, every column and `rowid` (the
/// receipt numbers that `session.recv_rowid` holds) copied as is; `next_seq` is not touched.
const MIGRATE_6: &str = "
CREATE TABLE delivery_6(host TEXT NOT NULL, session_id TEXT NOT NULL, nonce TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('start','prompt')), source TEXT, attempt INTEGER NOT NULL,
  served_ms INTEGER NOT NULL, due_ms INTEGER, transcript_path TEXT, from_offset INTEGER NOT NULL DEFAULT 0,
  from_seq INTEGER, upto_seq INTEGER,
  state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','delivered','missed','resent','lost','unverifiable','unchecked','withdrawn','abandoned')),
  shown INTEGER NOT NULL DEFAULT 0,
  memory_id INTEGER,
  PRIMARY KEY(host, session_id, nonce));
INSERT INTO delivery_6(rowid, host, session_id, nonce, kind, source, attempt, served_ms, due_ms, transcript_path, from_offset,
  from_seq, upto_seq, state, shown, memory_id)
  SELECT rowid, host, session_id, nonce, kind, source, attempt, served_ms, due_ms, transcript_path, from_offset,
  from_seq, upto_seq, state, shown, memory_id FROM delivery;
DROP TABLE delivery;
ALTER TABLE delivery_6 RENAME TO delivery;
UPDATE meta SET v='6' WHERE k='schema_version';
";

/// Schema 4 to 5 (0012), first phase: the reverse lookups of what descends from a row and the topic reach.
const MIGRATE_5_INDEXES: &str = "
CREATE INDEX memory_source_by_source ON memory_source(source_id);
CREATE INDEX memory_source_by_topic ON memory_source(source_topic) WHERE source_topic IS NOT NULL;
";

/// Schema 4 to 5, last phase, after the reduction and the missing-source cleanup. `next_seq` is raised above every
/// ledger rowid (receipt numbers come from it), never lowered; existing ledger rows keep their rowid.
const MIGRATE_5: &str = "
ALTER TABLE memory ADD COLUMN retired_ms INTEGER;
ALTER TABLE session ADD COLUMN recv_rowid INTEGER;
UPDATE meta SET v = max(CAST(v AS INTEGER), (SELECT ifnull(max(rowid), 0) + 1 FROM delivery)) WHERE k='next_seq';
UPDATE meta SET v='5' WHERE k='schema_version';
";

/// The ancestors of row `:id` (0012 spec 3), as a CTE `up(id)`: a missing id ends its path.
pub const ANCESTORS: &str = "WITH RECURSIVE up(id) AS (SELECT source_id FROM memory_source WHERE memory_id = :id
  UNION SELECT s.source_id FROM memory_source s JOIN up ON s.memory_id = up.id)";

/// Schema 3 to 4 (0011): the id of the checkpoint a served block carried whole; NULL for every row before and for any block that did not.
/// A fresh database runs it right after `DELIVERY`, so the column sits last in both.
const MIGRATE_4: &str = "
ALTER TABLE delivery ADD COLUMN memory_id INTEGER;
UPDATE meta SET v='4' WHERE k='schema_version';
";

/// Schema 2 to 3 (0004): every existing session has had its start injection, so none gets a second one.
const MIGRATE_3: &str = "
ALTER TABLE session ADD COLUMN start_served INTEGER NOT NULL DEFAULT 0;
UPDATE session SET start_served = 1;
UPDATE meta SET v='3' WHERE k='schema_version';
";

/// Schema 1 to 2 (the revision 12 migration): the columns keep the schema's order. Rows that existed
/// before get `summary_offset` NULL; rows inserted later get the default 0.
const MIGRATE_2: &str = "
ALTER TABLE session DROP COLUMN start_head;
ALTER TABLE session DROP COLUMN start_status_hash;
ALTER TABLE session DROP COLUMN nudged;
ALTER TABLE session ADD COLUMN transcript_path TEXT;
ALTER TABLE session ADD COLUMN summary_offset INTEGER DEFAULT 0;
UPDATE session SET summary_offset = NULL;
ALTER TABLE session ADD COLUMN pending_ms INTEGER;
ALTER TABLE session ADD COLUMN retry_ms INTEGER;
ALTER TABLE session ADD COLUMN fails INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN stop_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN turn_open INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN stop_worktree TEXT;
ALTER TABLE session ADD COLUMN stop_branch TEXT;
ALTER TABLE session ADD COLUMN stop_head TEXT;
ALTER TABLE session ADD COLUMN handoff INTEGER NOT NULL DEFAULT 0;
UPDATE meta SET v='2' WHERE k='schema_version';
";

/// Opens (creating if needed) the database at `path` with the section 5 pragmas; `open_with` without the daemon token.
/// The clock-rule meta keys (high_water_ms and the like) are created by the clock code, not here.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    open_with(path, None)
}

/// Opens the database in the order of 0014 spec 3.2: identify without writing (an unknown schema is refused untouched),
/// create a fresh database, scrub `event_id` values (`token`: the daemon token, which the check looks for), finish the
/// scrub's file cleanup while `meta.scrub_cleanup` is set, then migrate, so the migration backup holds no scrubbed value.
pub fn open_with(path: &Path, token: Option<&str>) -> rusqlite::Result<Connection> {
    open_to(path, token, SCHEMA_VERSION)
}

/// `open_with` as it was before schema 21 (tests): a database is created at schema 20 or migrated to it, so the tests of the older steps still
/// see what step 21 deletes (0089, spec 1.3).
#[doc(hidden)]
pub fn open_at_20(path: &Path, token: Option<&str>) -> rusqlite::Result<Connection> {
    open_to(path, token, "20")
}

/// `to` is the schema to end at: the current one, or 20 for [`open_at_20`].
fn open_to(path: &Path, token: Option<&str>, to: &str) -> rusqlite::Result<Connection> {
    let mut conn = until_scrub(path, token, to)?;
    if meta_get(&conn, "scrub_cleanup")?.is_some() {
        // incomplete: the key stays and the next open or `membaton prune` retries; the file cleanup is not run for a version this build refuses
        version_of(&conn)?;
        crate::policy::finish_delete(&conn)?;
    }
    let at = version_of(&conn)?;
    if at != to && at != SCHEMA_VERSION {
        migrate(&mut conn, path, to)?;
    }
    Ok(conn)
}

/// The first steps of `open_with`: identification, the pragmas, a fresh database's creation and the scrub. Tests call it
/// alone for a process that ends right after the scrub's commit.
#[doc(hidden)]
pub fn open_until_scrub(path: &Path, token: Option<&str>) -> rusqlite::Result<Connection> {
    until_scrub(path, token, SCHEMA_VERSION)
}

fn until_scrub(path: &Path, token: Option<&str>, to: &str) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    if has_meta(&conn)? {
        version_of(&conn)?;
    } else if conn.query_row("PRAGMA page_count", [], |row| row.get::<_, i64>(0))? == 0 {
        // Each table and index needs a root page. Choose smaller pages before WAL fixes the new file's layout.
        conn.pragma_update(None, "page_size", 2048)?;
    }
    // Simultaneous creators can both hold read locks when WAL needs an exclusive lock.
    // SQLite may return BUSY immediately on that lock upgrade despite the busy timeout.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while let Err(e) = conn.execute_batch(PRAGMAS) {
        if e.sqlite_error_code() != Some(rusqlite::ErrorCode::DatabaseBusy) || std::time::Instant::now() >= deadline {
            return Err(e);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    without_foreign_keys(&mut conn, |conn| create(conn, to))?;
    scrub(&mut conn, token)?;
    Ok(conn)
}

/// Creates a fresh database; an existing one is only checked for a version this build knows.
fn create(conn: &mut Connection, to: &str) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !has_meta(&tx)? {
        steps_to_15(&tx)?;
        migrate_16(&tx, usize::MAX)?;
        migrate_17(&tx, usize::MAX)?;
        migrate_18(&tx, usize::MAX)?;
        migrate_19(&tx, usize::MAX)?;
        migrate_20(&tx, usize::MAX)?;
        if to == SCHEMA_VERSION {
            migrate_21(&tx, usize::MAX)?;
        }
        for (k, v) in [
            ("schema_version", to),
            ("tokenizer_version", TOKENIZER_VERSION),
            ("next_seq", "1"),
        ] {
            tx.execute("INSERT INTO meta(k, v) VALUES (?1, ?2)", params![k, v])?;
        }
    } else {
        // another opener may have created or changed it since the first read
        version_of(&tx)?;
    }
    tx.commit()
}

/// Every step of a new database up to schema 15, inside the caller's transaction, which runs with foreign keys off (tests: a schema 15
/// database made by the product's own steps).
#[doc(hidden)]
pub fn steps_to_15(tx: &Connection) -> rusqlite::Result<()> {
    tx.execute_batch(SCHEMA)?;
    tx.execute_batch(SUMMARY_LOG)?;
    tx.execute_batch(DELIVERY)?;
    tx.execute_batch(MIGRATE_4)?;
    migrate_5(tx)?;
    tx.execute_batch(MIGRATE_7)?;
    tx.execute_batch(MIGRATE_8)?;
    tx.execute_batch(MIGRATE_9)?;
    tx.execute_batch(MIGRATE_10)?;
    tx.execute_batch(MIGRATE_11)?;
    tx.execute_batch(MIGRATE_12)?;
    tx.execute_batch(MIGRATE_13)?;
    finish_13(tx, 0)?;
    migrate_14(tx, 0, 0)?;
    tx.execute_batch(MIGRATE_15)
}

/// The version of a database that has `meta`, when this build supports it. A newer, malformed or missing version is refused with
/// one error, wherever a read or write that depends on the schema is about to happen (storage spec: unknown versions are refused
/// untouched). Only a version this returns may be put in a file name.
fn version_of(conn: &Connection) -> rusqlite::Result<String> {
    match meta_get(conn, "schema_version")? {
        Some(v) if matches!(v.as_str(), "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "10" | "11" | "12" | "13" | "14" | "15" | "16" | "17" | "18" | "19" | "20" | SCHEMA_VERSION) => Ok(v),
        _ => Err(rusqlite::Error::InvalidParameterName("unsupported schema_version".into())),
    }
}

fn has_meta(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')", [], |r| r.get(0))
}

/// The scrub (0014 spec 3.2 step 2), idempotent, in one immediate transaction: every `event` tombstone whose key is not a
/// digest gets the digest of its whole key (an existing digest row of the same project keeps the larger `until_ms`), and
/// every `memory.event_id` the write check rejects becomes NULL. A change sets `meta.scrub_cleanup`.
fn scrub(conn: &mut Connection, token: Option<&str>) -> rusqlite::Result<()> {
    use crate::policy::{event_id_problem, event_key, is_event_key};
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // the version is read again under the write lock, before any row of a schema this build may not know is touched
    version_of(&tx)?;
    let raw: Vec<(String, String, i64, i64)> = tx
        .prepare("SELECT project_id, key, at_ms, until_ms FROM tombstone WHERE key_type='event'")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get(3)?)))?
        .filter(|r| r.as_ref().map_or(true, |r| !is_event_key(&r.1)))
        .collect::<Result<_, _>>()?;
    for (project, key, at, until) in &raw {
        tx.execute(
            "INSERT INTO tombstone(project_id, key_type, key, at_ms, until_ms) VALUES (?1, 'event', ?2, ?3, ?4)
             ON CONFLICT(project_id, key_type, key) DO UPDATE SET until_ms = max(until_ms, excluded.until_ms)",
            params![project, event_key(key), at, until],
        )?;
        tx.execute("DELETE FROM tombstone WHERE project_id=?1 AND key_type='event' AND key=?2", params![project, key])?;
    }
    let bad: Vec<i64> = tx
        .prepare("SELECT id, event_id FROM memory WHERE event_id IS NOT NULL")?
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .filter_map(|r| r.map(|(id, e)| event_id_problem(&e, token).map(|_| id)).transpose())
        .collect::<Result<_, _>>()?;
    for id in &bad {
        tx.execute("UPDATE memory SET event_id=NULL WHERE id=?1", [id])?;
    }
    if !raw.is_empty() || !bad.is_empty() {
        tx.execute("INSERT INTO meta(k, v) VALUES ('scrub_cleanup', '1') ON CONFLICT(k) DO UPDATE SET v=excluded.v", [])?;
    }
    tx.commit()
}

/// The forward-only migration from schema 1 to `to`, after one `VACUUM INTO` backup next to the database (spec sections 1
/// and 5). The version is checked again inside the write transaction, so a process that opened the old schema at the same
/// time migrates nothing twice and removes the backup it made.
fn migrate(conn: &mut Connection, path: &Path, to: &str) -> rusqlite::Result<()> {
    let backup = make_backup(conn, path)?;
    if write_migration(conn, &backup, to)? {
        // the new indexes have no statistics yet; the planner's choice does not wait for the tick. A failure here is not the
        // migration's: the data is migrated, and the tick refreshes again.
        let _ = refresh_stats(conn);
    }
    Ok(())
}

/// The backup `VACUUM INTO` next to the database; its name, which this attempt created and owns.
fn make_backup(conn: &Connection, path: &Path) -> rusqlite::Result<String> {
    // validated before it names a file: an unsupported version never reaches a path or a backup
    let from = version_of(conn)?;
    // the later of the two: the age rule reads this time, so a clock that is behind must not make a new copy look old (0041 spec 1.2)
    let high = meta_get(conn, "high_water_ms")?.and_then(|v| v.parse().ok()).unwrap_or(0);
    let stem = format!("{}.v{from}-{}", path.display(), crate::policy::wall_ms().max(high));
    let backup = reserve(&stem).map_err(|e| {
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN), Some(format!("cannot reserve the backup file: {e}")))
    })?;
    if let Err(e) = conn.execute("VACUUM INTO ?1", [&backup]) {
        let _ = std::fs::remove_file(&backup);
        return Err(e);
    }
    Ok(backup)
}

/// Reserves the first free `{stem}.bak`, `{stem}-1.bak`, ... with an empty file, so two openers in one millisecond never collide
/// (`VACUUM INTO` fills it). A taken name is skipped and left as it is; the file returned is this attempt's own. Any other
/// failure is returned with nothing owned, so nothing is ever removed for it.
fn reserve(stem: &str) -> std::io::Result<String> {
    let mut i = 0;
    loop {
        let b = if i == 0 { format!("{stem}.bak") } else { format!("{stem}-{i}.bak") };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&b) {
            Ok(_) => return Ok(b),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => i += 1,
            Err(e) => return Err(e),
        }
    }
}

/// The migration steps in one immediate transaction; true when it added indexes. `backup` is this attempt's own file.
fn write_migration(conn: &mut Connection, backup: &str, to: &str) -> rusqlite::Result<bool> {
    without_foreign_keys(conn, |conn| migration_steps(conn, backup, to))
}

fn migration_steps(conn: &mut Connection, backup: &str, to: &str) -> rusqlite::Result<bool> {
    // the settings file beside the database (the default when it cannot be read)
    let settings = || Path::new(backup).parent().map(|home| crate::settings::load_from_env(home).settings).unwrap_or_default();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // under the write lock, before any step: another opener may have migrated (the backup this attempt made is not needed) or an
    // unsupported version may have been written (refused; the backup is this attempt's own, and the transaction rolls back)
    match version_of(&tx) {
        Ok(v) if v == to || v == SCHEMA_VERSION => {
            let _ = std::fs::remove_file(backup);
        }
        Ok(_) => {}
        Err(e) => {
            let _ = std::fs::remove_file(backup);
            return Err(e);
        }
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("1") {
        tx.execute_batch(MIGRATE_2)?;
        tx.execute_batch(SUMMARY_LOG)?;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("2") {
        tx.execute_batch(MIGRATE_3)?;
        tx.execute_batch(DELIVERY)?;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("3") {
        tx.execute_batch(MIGRATE_4)?;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("4") {
        migrate_5(&tx)?;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("5") {
        tx.execute_batch(MIGRATE_6)?;
    }
    let mut indexed = false;
    if meta_get(&tx, "schema_version")?.as_deref() == Some("6") {
        tx.execute_batch(MIGRATE_7)?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("7") {
        tx.execute_batch(MIGRATE_8)?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("8") {
        tx.execute_batch(MIGRATE_9)?;
        // each unfinished, active and unexpired checkpoint of the store holds its own protected position (never regrouped)
        protect_legacy(&tx, policy::wall_ms())?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("9") {
        tx.execute_batch(MIGRATE_10)?;
        // the guarded clock when it is known (read only: the migration records no clock state), else the wall clock
        let wall = crate::policy::wall_ms();
        let now = crate::policy::peek_now(&tx, wall)?.unwrap_or(wall);
        tx.execute(BACKFILL_10, [now - crate::delivery::KEEP])?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("10") {
        tx.execute_batch(MIGRATE_11)?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("11") {
        tx.execute_batch(MIGRATE_12)?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("12") {
        tx.execute_batch(MIGRATE_13)?;
        // the held expiries are released to the clock rule's `:now` for the wall clock (computed read only: the migration records no clock state) plus
        // `retention.checkpoint`: the setting beside the database (the default when the file cannot be read)
        let wall = crate::policy::wall_ms();
        let now = crate::policy::rule_now(&tx, wall)?;
        finish_13(&tx, now.saturating_add(crate::policy::ms(settings().retention_checkpoint)))?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("13") {
        let now = crate::policy::rule_now(&tx, crate::policy::wall_ms())?;
        let s = settings();
        migrate_14(&tx, crate::policy::ms(s.retention_checkpoint), now.saturating_add(crate::policy::ms(s.retention_grace)))?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("14") {
        tx.execute_batch(MIGRATE_15)?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("15") {
        migrate_16(&tx, usize::MAX)?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("16") {
        migrate_17(&tx, usize::MAX)?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("17") {
        migrate_18(&tx, usize::MAX)?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("18") {
        migrate_19(&tx, usize::MAX)?;
        indexed = true;
    }
    if meta_get(&tx, "schema_version")?.as_deref() == Some("19") {
        migrate_20(&tx, usize::MAX)?;
        indexed = true;
    }
    if to == SCHEMA_VERSION && meta_get(&tx, "schema_version")?.as_deref() == Some("20") {
        migrate_21(&tx, usize::MAX)?;
        indexed = true;
    }
    tx.commit()?;
    Ok(indexed)
}

/// Schema 4 to 5 (0012 spec 3) inside the caller's transaction: indexes, closure reduction, missing-source cleanup,
/// then the columns, `next_seq` and the version. A fresh database runs it too; its reduction finds nothing.
fn migrate_5(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(MIGRATE_5_INDEXES)?;
    reduce_closures(conn)?;
    trim_missing_sources(conn)?;
    conn.execute_batch(MIGRATE_5)
}

/// Turns each checkpoint's 0011 closure into direct provenance (0012 spec 3, migration phase 2). Checkpoints are taken
/// in descending id, so every source (always older) still holds its pre-reduction closure when read. Each checkpoint's
/// rows are walked by `source_id` descending: a row whose source is covered is deleted; otherwise it stays and, when its
/// source exists, that source's rows join the covered set. Rows naming missing sources stay for the cleanup.
pub fn reduce_closures(conn: &Connection) -> rusqlite::Result<()> {
    let xs: Vec<i64> = conn
        .prepare("SELECT id FROM memory WHERE kind='checkpoint' ORDER BY id DESC")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut rows_of = conn.prepare("SELECT source_id FROM memory_source WHERE memory_id=?1 ORDER BY source_id DESC")?;
    let mut exists = conn.prepare("SELECT EXISTS(SELECT 1 FROM memory WHERE id=?1)")?;
    let mut delete = conn.prepare("DELETE FROM memory_source WHERE memory_id=?1 AND source_id=?2")?;
    for x in xs {
        let mut covered = HashSet::new();
        let sources: Vec<i64> = rows_of.query_map([x], |r| r.get(0))?.collect::<Result<_, _>>()?;
        for s in sources {
            if covered.contains(&s) {
                delete.execute([x, s])?;
            } else if exists.query_row([s], |r| r.get::<_, bool>(0))? {
                covered.extend(rows_of.query_map([s], |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?);
            }
        }
    }
    Ok(())
}

/// The missing-source cleanup (0012 spec 3): of the rows naming a source that no longer exists, each checkpoint keeps
/// per topic only its anchor with the greatest `source_id`, and only its 10 ghosts (no topic) with the greatest
/// `source_id`. Rows naming existing sources are never removed. Returns the rows deleted.
pub fn trim_missing_sources(conn: &Connection) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM memory_source WHERE rowid IN (SELECT r FROM (SELECT s.rowid AS r, s.source_topic AS t,
           row_number() OVER (PARTITION BY s.memory_id, s.source_topic ORDER BY s.source_id DESC) AS n
           FROM memory_source s WHERE NOT EXISTS (SELECT 1 FROM memory m WHERE m.id = s.source_id))
         WHERE n > CASE WHEN t IS NULL THEN 10 ELSE 1 END)",
        [],
    )
}

// ---- the checkpoints of the migration steps 5, 9 and 13 ----
// No checkpoint is written or read after schema 21. What follows, with `reduce_closures`, `trim_missing_sources`, `ANCESTORS` and `RELEASE_13`, is
// called by those steps alone and is kept as they were tested.

/// Whether a row `:id` has a forgotten ancestor with a root: the very text of the source check, so a test reads its plan. CROSS JOIN fixes
/// the order: each ancestor id looks up its row by primary key, never the table scanned for forgotten rows first (P8d4).
pub fn forgotten_ancestor_sql() -> String {
    format!("{ANCESTORS} SELECT EXISTS(SELECT 1 FROM up CROSS JOIN memory a ON a.id = up.id WHERE a.state = 'forgotten' AND a.forget_root_id IS NOT NULL)")
}

/// An eligible source (0012 spec 3), of step 9: a row of the project that is `active` or `superseded` (expired or not) and has no
/// ancestor that still exists `forgotten` with a root. A limit eviction (no root) does not count, and a missing
/// ancestor ends its path.
pub fn eligible_source(conn: &Connection, project: &str, id: i64) -> rusqlite::Result<Option<Row>> {
    let Some(r) = policy::row_any(conn, project, id)? else { return Ok(None) };
    if !matches!(r.state.as_str(), "active" | "superseded") {
        return Ok(None);
    }
    // an existence query over the recursive reach: no ancestor is read as a row, and a missing one ends its path
    let blocked: bool = conn.prepare_cached(&forgotten_ancestor_sql())?.query_row(named_params! {":id": id}, |r| r.get(0))?;
    Ok((!blocked).then_some(r))
}

/// Unfinished work of a stored checkpoint body (0017 task-continuity), of step 9: an open item or a next action that is not empty once
/// sanitized and trimmed.
fn unfinished(body: &str) -> bool {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    ["open", "next"].iter().any(|k| v[*k].as_array().is_some_and(|a| a.iter().filter_map(serde_json::Value::as_str).any(|x| !x.trim().is_empty())))
}

/// The stored expiry of a checkpoint that holds the protected position of an open task: the sentinel a standing decision uses, so every
/// read that asks "live?" is right without a new condition. Never on a standing decision, and never a deadline: the head's own ordinary
/// deadline is `task.head_expires_ms`.
pub const HELD_EXPIRES: i64 = policy::STANDING_EXPIRES;

/// A new task whose head is the checkpoint `id`, which keeps its ordinary `deadline` in the task. Returns the task; the row is linked by the caller.
fn new_task(tx: &Connection, id: i64, deadline: i64, now: i64) -> rusqlite::Result<i64> {
    tx.execute("INSERT INTO task(created_ms, head_id, head_expires_ms) VALUES (?1, ?2, ?3)", params![now, id, deadline])?;
    Ok(tx.last_insert_rowid())
}

/// A task for an existing checkpoint `id` (the migration of earlier rows): its stored deadline moves into the task and the row is held.
fn hold(tx: &Connection, id: i64, now: i64) -> rusqlite::Result<i64> {
    let deadline: i64 = tx.query_row("SELECT expires_ms FROM memory WHERE id = ?1", [id], |r| r.get(0))?;
    let task = new_task(tx, id, deadline, now)?;
    tx.execute("UPDATE memory SET expires_ms = ?2, task_id = ?3 WHERE id = ?1", params![id, HELD_EXPIRES, task])?;
    Ok(task)
}

/// How many rows `protect_legacy` reads at once.
const LEGACY_PAGE: i64 = 200;

/// The migration to schema 9: each active, unexpired (by the guarded clock), eligible (no forgotten ancestor, like every source) and
/// unfinished checkpoint holds a position of its own, with its stored deadline kept as it is. Nothing is regrouped by name and no
/// expired, retired, superseded or forgotten row is touched. Read in pages by id, so a large store is never held in memory.
pub fn protect_legacy(tx: &Connection, w: i64) -> rusqlite::Result<usize> {
    if !tx.query_row("SELECT EXISTS (SELECT 1 FROM memory WHERE kind = 'checkpoint' AND state = 'active')", [], |r| r.get::<_, bool>(0))? {
        return Ok(0); // a fresh store: the clock is not even read
    }
    let now = policy::clock(tx, w)?.now;
    let (mut last, mut held) = (0_i64, 0);
    loop {
        let page: Vec<(i64, String, String)> = tx
            .prepare_cached(
                "SELECT id, project_id, body FROM memory
                 WHERE id > ?1 AND kind = 'checkpoint' AND state = 'active' AND expires_ms > ?2 ORDER BY id LIMIT ?3",
            )?
            .query_map(params![last, now, LEGACY_PAGE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        let Some(&(end, ..)) = page.last() else { return Ok(held) };
        for (id, project, body) in &page {
            if unfinished(body) && eligible_source(tx, project, *id)?.is_some() {
                hold(tx, *id, now)?;
                held += 1;
            }
        }
        last = end;
    }
}

/// Refreshes the planner statistics (0018 spec 6): `ANALYZE` over at most 10,000 rows of each index, so it stays bounded on a large
/// database. Run it after a migration that creates indexes and from the daemon's tick, never in a hook request.
pub fn refresh_stats(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch("PRAGMA analysis_limit=10000; ANALYZE; PRAGMA analysis_limit=0;")
}

pub fn meta_get(conn: &Connection, k: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT v FROM meta WHERE k=?1", [k], |r| r.get(0))
        .optional()
}

/// Rebuilds `norm_text` and `fts_text` exactly as a write does, and the index, when `meta.tokenizer_version` differs
/// from this build's. Returns whether a reindex ran. The update trigger keeps the FTS index in step.
pub fn reindex_if_stale(conn: &mut Connection) -> rusqlite::Result<bool> {
    if meta_get(conn, "tokenizer_version")?.as_deref() == Some(TOKENIZER_VERSION) {
        return Ok(false);
    }
    let tx = conn.transaction()?;
    let rows: Vec<(i64, String, String, Option<String>)> = {
        let mut st = tx.prepare("SELECT id, title, body, words FROM memory")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?
    };
    for (id, title, body, words) in rows {
        let (norm, fts) = crate::search::index_row(&title, &crate::policy::indexed_body(&body, words.as_deref()));
        tx.execute("UPDATE memory SET norm_text=?1, fts_text=?2 WHERE id=?3", params![norm, fts, id])?;
    }
    tx.execute(
        "INSERT INTO meta(k, v) VALUES ('tokenizer_version', ?1)
         ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        [TOKENIZER_VERSION],
    )?;
    tx.commit()?;
    Ok(true)
}

/// The version guard (0017 P3): an unsupported or missing version is refused wherever a read or write lock that depends on the
/// schema is taken, not only at the first read. The race is a version written between the earlier read and the lock; it is
/// tested at the deterministic boundary, by writing the version first and then calling the function that takes the lock.
#[cfg(test)]
mod guard_tests {
    use super::*;
    use std::path::PathBuf;

    /// A folder of its own. A pid is reused once its process ends, so a folder an ended run left with this name is skipped, never
    /// reused; the folder goes with the value, also when a test fails.
    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Dir {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            loop {
                let p = std::env::temp_dir().join(format!("membaton-test-{}-dbguard-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
                match std::fs::create_dir(&p) {
                    Ok(()) => return Dir(p),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("{}: {e}", p.display()),
                }
            }
        }
        fn db(&self) -> PathBuf {
            self.0.join("m.db")
        }
        /// Every name in the folder except the database's own live files (the exact names, so a \`m.db.v7-….bak\` backup shows).
        fn others(&self) -> Vec<String> {
            let mut v: Vec<String> =
                std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| !["m.db", "m.db-wal", "m.db-shm"].contains(&n.as_str())).collect();
            v.sort();
            v
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Ordinary malformed values; none is path-like.
    const BAD: [Option<&str>; 6] = [Some("99"), Some("08"), Some("7x"), Some(" 8"), Some(""), None];

    fn set_version(path: &Path, v: Option<&str>) {
        let c = Connection::open(path).unwrap();
        match v {
            // an upsert: after a `None` the row is gone, and a plain UPDATE would leave the version missing instead of the value a case names
            Some(v) => c.execute("INSERT INTO meta(k, v) VALUES ('schema_version', ?1) ON CONFLICT(k) DO UPDATE SET v=excluded.v", [v]).unwrap(),
            None => c.execute("DELETE FROM meta WHERE k='schema_version'", []).unwrap(),
        };
    }

    const RAW: &str = "raw-event-key";

    fn raw_tombstone(c: &Connection) {
        c.execute("INSERT INTO tombstone(project_id, key_type, key, at_ms, until_ms) VALUES ('p', 'event', ?1, 1, 2)", [RAW]).unwrap();
    }

    fn keys(c: &Connection) -> Vec<String> {
        c.prepare("SELECT key FROM tombstone ORDER BY key").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    fn unsupported(e: &rusqlite::Error) -> bool {
        e.to_string().contains("unsupported schema_version")
    }

    #[test]
    fn only_the_supported_versions_are_accepted_and_returned_as_they_are() {
        let d = Dir::new();
        let c = open(&d.db()).unwrap();
        for v in ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17", "18", "19", "20"] {
            set_version(&d.db(), Some(v));
            assert_eq!(version_of(&c).unwrap(), v);
        }
        for v in BAD.into_iter().chain([Some("0"), Some("22")]) {
            set_version(&d.db(), v);
            assert!(unsupported(&version_of(&c).unwrap_err()), "{v:?}");
        }
    }

    #[test]
    fn the_scrub_refuses_a_version_written_before_its_write_lock_and_changes_nothing() {
        for v in BAD {
            let d = Dir::new();
            let mut c = open(&d.db()).unwrap();
            raw_tombstone(&c);
            set_version(&d.db(), v);
            let e = scrub(&mut c, None).expect_err(&format!("{v:?}: the scrub must refuse"));
            assert!(unsupported(&e), "{v:?}: {e}");
            assert_eq!(keys(&c), [RAW], "{v:?}: the raw key was not rewritten");
            assert_eq!(meta_get(&c, "scrub_cleanup").unwrap(), None, "{v:?}: no cleanup is owed");
            assert_eq!(meta_get(&c, "schema_version").unwrap().as_deref(), v, "{v:?}: the version is as the other writer left it");
        }
    }

    #[test]
    fn a_supported_version_still_scrubs_under_every_label() {
        for v in ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17", "18", "19", "20", "21"] {
            let d = Dir::new();
            let mut c = open(&d.db()).unwrap();
            raw_tombstone(&c);
            set_version(&d.db(), Some(v));
            scrub(&mut c, None).unwrap();
            assert_eq!(meta_get(&c, "scrub_cleanup").unwrap().as_deref(), Some("1"), "{v}: the scrub ran");
            assert!(!keys(&c).contains(&RAW.to_string()), "{v}");
        }
    }

    #[test]
    fn the_migration_refuses_an_unsupported_version_before_it_names_or_makes_a_backup_and_keeps_an_existing_one() {
        for v in BAD {
            let d = Dir::new();
            let mut c = open(&d.db()).unwrap();
            // an earlier backup of its own name pattern: seen by the listing, never touched
            let old = d.0.join("m.db.v6-1.bak");
            std::fs::write(&old, b"an earlier backup").unwrap();
            assert_eq!(d.others(), ["m.db.v6-1.bak"], "{v:?}: the listing sees a backup-named file");
            set_version(&d.db(), v);
            let e = migrate(&mut c, &d.db(), SCHEMA_VERSION).expect_err(&format!("{v:?}: the migration must refuse"));
            assert!(unsupported(&e), "{v:?}: {e}");
            assert_eq!(d.others(), ["m.db.v6-1.bak"], "{v:?}: no backup was named or made");
            assert_eq!(std::fs::read(&old).unwrap(), b"an earlier backup", "{v:?}: the earlier backup is as it was");
            assert_eq!(meta_get(&c, "schema_version").unwrap().as_deref(), v);
        }
    }

    #[test]
    fn the_writer_refuses_a_version_written_after_the_backup_and_removes_only_its_own_backup() {
        for v in BAD {
            let d = Dir::new();
            let mut c = open(&d.db()).unwrap();
            set_version(&d.db(), Some("6"));
            let old = d.0.join("m.db.v6-1.bak");
            std::fs::write(&old, b"an earlier backup").unwrap();
            let mine = make_backup(&c, &d.db()).unwrap();
            let mine_name = Path::new(&mine).file_name().unwrap().to_string_lossy().into_owned();
            let mut both = vec!["m.db.v6-1.bak".to_string(), mine_name];
            both.sort();
            assert_eq!(d.others(), both, "{v:?}: the listing sees both backups");
            set_version(&d.db(), v);
            let e = write_migration(&mut c, &mine, SCHEMA_VERSION).expect_err(&format!("{v:?}: the writer must refuse"));
            assert!(unsupported(&e), "{v:?}: {e}");
            assert_eq!(d.others(), ["m.db.v6-1.bak"], "{v:?}: the backup of this attempt is gone, the earlier one is not");
            assert_eq!(std::fs::read(&old).unwrap(), b"an earlier backup");
            assert_eq!(meta_get(&c, "schema_version").unwrap().as_deref(), v, "{v:?}: nothing was migrated");
        }
    }

    #[test]
    fn a_reservation_skips_a_taken_name_untouched_and_a_failed_one_owns_nothing() {
        let d = Dir::new();
        let stem = d.0.join("m.db.v6-5").to_string_lossy().into_owned();
        std::fs::write(format!("{stem}.bak"), b"taken").unwrap();
        std::fs::write(format!("{stem}-1.bak"), b"taken too").unwrap();
        let mine = reserve(&stem).unwrap();
        assert!(mine.ends_with("m.db.v6-5-2.bak"), "{mine}");
        assert_eq!(std::fs::read(&mine).unwrap(), b"", "the reserved file is empty, this attempt's own");
        assert_eq!(std::fs::read(format!("{stem}.bak")).unwrap(), b"taken");
        assert_eq!(std::fs::read(format!("{stem}-1.bak")).unwrap(), b"taken too");
        // any other failure (here: no such folder) is an error that owns and removes nothing
        let before = d.others();
        let missing = d.0.join("no-such-folder").join("m.db.v6-5").to_string_lossy().into_owned();
        assert!(reserve(&missing).is_err());
        assert_eq!(d.others(), before);
        assert_eq!(std::fs::read(format!("{stem}.bak")).unwrap(), b"taken");
    }

    #[test]
    fn a_winning_opener_ends_the_migration_and_this_attempts_backup_goes() {
        let d = Dir::new();
        let mut c = open(&d.db()).unwrap();
        set_version(&d.db(), Some("6"));
        let mine = make_backup(&c, &d.db()).unwrap();
        assert_eq!(d.others().len(), 1, "the backup is visible");
        set_version(&d.db(), Some(SCHEMA_VERSION));
        assert!(!write_migration(&mut c, &mine, SCHEMA_VERSION).unwrap(), "nothing to migrate");
        assert_eq!(d.others(), Vec::<String>::new(), "the winner's version is current: this attempt's backup is removed");
        assert_eq!(meta_get(&c, "schema_version").unwrap().as_deref(), Some(SCHEMA_VERSION));
    }
}
