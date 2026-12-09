//! SQLite storage: pragmas, schema and meta keys (spec section 5).

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::Path;

pub const SCHEMA_VERSION: &str = "4";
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
  state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','delivered','missed','resent','lost','unverifiable','unchecked','withdrawn')),
  shown INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(host, session_id, nonce));
";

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

/// Opens (creating if needed) the database at `path` with the section 5 pragmas.
/// The clock-rule meta keys (high_water_ms and the like) are created by the clock code, not here.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.execute_batch(PRAGMAS)?;
    let has_meta: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
        [],
        |r| r.get(0),
    )?;
    if !has_meta {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(SUMMARY_LOG)?;
        tx.execute_batch(DELIVERY)?;
        tx.execute_batch(MIGRATE_4)?;
        for (k, v) in [
            ("schema_version", SCHEMA_VERSION),
            ("tokenizer_version", TOKENIZER_VERSION),
            ("next_seq", "1"),
        ] {
            tx.execute("INSERT INTO meta(k, v) VALUES (?1, ?2)", params![k, v])?;
        }
        tx.commit()?;
    } else {
        match meta_get(&conn, "schema_version")?.as_deref() {
            Some(SCHEMA_VERSION) => {}
            Some("1" | "2" | "3") => migrate(&mut conn, path)?,
            _ => return Err(rusqlite::Error::InvalidParameterName("unsupported schema_version".into())),
        }
    }
    Ok(conn)
}

/// The forward-only migration from schema 1, 2 or 3, after one `VACUUM INTO` backup next to the database
/// (spec sections 1 and 5). The version is checked again inside the write transaction, so a process
/// that opened the old schema at the same time migrates nothing twice.
fn migrate(conn: &mut Connection, path: &Path) -> rusqlite::Result<()> {
    let from = meta_get(conn, "schema_version")?.unwrap_or_default();
    let backup = format!("{}.v{from}-{}.bak", path.display(), crate::policy::wall_ms());
    conn.execute("VACUUM INTO ?1", [backup])?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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
    tx.commit()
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
