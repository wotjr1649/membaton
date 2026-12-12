//! SQLite storage: pragmas, schema and meta keys (spec section 5).

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::HashSet;
use std::path::Path;

pub const SCHEMA_VERSION: &str = "7";
/// Bump when the token decomposition in `search::bigram` changes; `reindex_if_stale` then rebuilds.
pub const TOKENIZER_VERSION: &str = "1";

const PRAGMAS: &str = "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON;
PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;";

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

/// Schema 4 to 5 (0012), first phase: the reverse lookups of `DESCENDANTS` and the topic reach.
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

/// The descendants of the rows `:ids` (a JSON array) and, unless `:topic` is NULL, of that topic (0012 spec 3),
/// as a CTE `down(id)`; callers limit it to the project's checkpoints.
pub const DESCENDANTS: &str = "WITH RECURSIVE down(id) AS (SELECT memory_id FROM memory_source
  WHERE source_id IN (SELECT value FROM json_each(:ids)) OR (:topic IS NOT NULL AND source_topic = :topic)
  UNION SELECT s.memory_id FROM memory_source s JOIN down ON s.source_id = down.id)";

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
    let mut conn = open_until_scrub(path, token)?;
    if meta_get(&conn, "scrub_cleanup")?.is_some() {
        // incomplete: the key stays and the next open or `membaton prune` retries
        crate::policy::finish_delete(&conn)?;
    }
    if meta_get(&conn, "schema_version")?.as_deref() != Some(SCHEMA_VERSION) {
        migrate(&mut conn, path)?;
    }
    Ok(conn)
}

/// The first steps of `open_with`: identification, the pragmas, a fresh database's creation and the scrub. Tests call it
/// alone for a process that ends right after the scrub's commit.
#[doc(hidden)]
pub fn open_until_scrub(path: &Path, token: Option<&str>) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    if has_meta(&conn)? && !matches!(meta_get(&conn, "schema_version")?.as_deref(), Some("1" | "2" | "3" | "4" | "5" | "6" | SCHEMA_VERSION)) {
        return Err(rusqlite::Error::InvalidParameterName("unsupported schema_version".into()));
    }
    conn.execute_batch(PRAGMAS)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !has_meta(&tx)? {
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(SUMMARY_LOG)?;
        tx.execute_batch(DELIVERY)?;
        tx.execute_batch(MIGRATE_4)?;
        migrate_5(&tx)?;
        tx.execute_batch(MIGRATE_7)?;
        for (k, v) in [
            ("schema_version", SCHEMA_VERSION),
            ("tokenizer_version", TOKENIZER_VERSION),
            ("next_seq", "1"),
        ] {
            tx.execute("INSERT INTO meta(k, v) VALUES (?1, ?2)", params![k, v])?;
        }
    }
    tx.commit()?;
    scrub(&mut conn, token)?;
    Ok(conn)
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

/// The forward-only migration from schema 1 to 7, after one `VACUUM INTO` backup next to the database (spec sections 1
/// and 5). The version is checked again inside the write transaction, so a process that opened the old schema at the same
/// time migrates nothing twice and removes the backup it made.
fn migrate(conn: &mut Connection, path: &Path) -> rusqlite::Result<()> {
    let from = meta_get(conn, "schema_version")?.unwrap_or_default();
    let stem = format!("{}.v{from}-{}", path.display(), crate::policy::wall_ms());
    // an empty file reserves the name, so two openers in one millisecond never collide; VACUUM INTO fills it
    let taken = |b: &String| matches!(std::fs::OpenOptions::new().write(true).create_new(true).open(b), Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists);
    // another failure to create it leaves VACUUM INTO to report the error
    let backup = (0..).map(|i| if i == 0 { format!("{stem}.bak") } else { format!("{stem}-{i}.bak") }).find(|b| !taken(b)).expect("a free backup name");
    if let Err(e) = conn.execute("VACUUM INTO ?1", [&backup]) {
        let _ = std::fs::remove_file(&backup);
        return Err(e);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if meta_get(&tx, "schema_version")?.as_deref() == Some(SCHEMA_VERSION) {
        let _ = std::fs::remove_file(&backup);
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
    let indexed = meta_get(&tx, "schema_version")?.as_deref() == Some("6");
    if indexed {
        tx.execute_batch(MIGRATE_7)?;
    }
    tx.commit()?;
    // the new indexes have no statistics yet; the planner's choice does not wait for the tick. A failure here is not the
    // migration's: the data is migrated, and the tick refreshes again.
    if indexed {
        let _ = refresh_stats(conn);
    }
    Ok(())
}

/// Schema 4 to 5 (0012 spec 3) inside the caller's transaction: indexes, closure reduction, missing-source cleanup,
/// then the columns, `next_seq` and the version. A fresh database runs it too; its reduction finds nothing.
fn migrate_5(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(MIGRATE_5_INDEXES)?;
    reduce_closures(conn)?;
    trim_missing_sources(conn, None)?;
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
/// `source_id`. Rows naming existing sources are never removed. `only`: the checkpoints to trim, None for all.
/// Returns the rows deleted.
pub fn trim_missing_sources(conn: &Connection, only: Option<&[i64]>) -> rusqlite::Result<usize> {
    let only = only.map_or(String::new(), |ids| {
        format!(" AND s.memory_id IN ({})", ids.iter().map(i64::to_string).collect::<Vec<_>>().join(","))
    });
    conn.execute(
        &format!(
            "DELETE FROM memory_source WHERE rowid IN (SELECT r FROM (SELECT s.rowid AS r, s.source_topic AS t,
               row_number() OVER (PARTITION BY s.memory_id, s.source_topic ORDER BY s.source_id DESC) AS n
               FROM memory_source s WHERE NOT EXISTS (SELECT 1 FROM memory m WHERE m.id = s.source_id){only})
             WHERE n > CASE WHEN t IS NULL THEN 10 ELSE 1 END)"
        ),
        [],
    )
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

/// Rebuilds `norm_text` and `fts_text` exactly as a write does (a checkpoint indexes its goal and the
/// plain text of its fields, not the JSON body), and the index, when `meta.tokenizer_version` differs
/// from this build's. Returns whether a reindex ran. The update trigger keeps the FTS index in step.
pub fn reindex_if_stale(conn: &mut Connection) -> rusqlite::Result<bool> {
    if meta_get(conn, "tokenizer_version")?.as_deref() == Some(TOKENIZER_VERSION) {
        return Ok(false);
    }
    let tx = conn.transaction()?;
    let rows: Vec<(i64, String, String, String)> = {
        let mut st = tx.prepare("SELECT id, kind, title, body FROM memory")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?
    };
    for (id, kind, title, body) in rows {
        let indexed = if kind == "checkpoint" { crate::policy::Checkpoint::from_parts(&title, &body).text() } else { body };
        let (norm, fts) = crate::search::index_row(&title, &indexed);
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
