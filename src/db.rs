//! SQLite storage: pragmas, schema and meta keys (spec section 5).

use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

pub const SCHEMA_VERSION: &str = "1";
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
  start_head TEXT, start_status_hash TEXT, host_pid INTEGER, host_ctime INTEGER,
  started_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL,
  cursor_seq INTEGER NOT NULL, served_seq INTEGER NOT NULL DEFAULT 0,
  hook_seq INTEGER NOT NULL, nudged INTEGER NOT NULL DEFAULT 0,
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
        for (k, v) in [
            ("schema_version", SCHEMA_VERSION),
            ("tokenizer_version", TOKENIZER_VERSION),
            ("next_seq", "1"),
        ] {
            tx.execute("INSERT INTO meta(k, v) VALUES (?1, ?2)", params![k, v])?;
        }
        tx.commit()?;
    } else if meta_get(&conn, "schema_version")?.as_deref() != Some(SCHEMA_VERSION) {
        return Err(rusqlite::Error::InvalidParameterName(
            "unsupported schema_version".into(),
        ));
    }
    Ok(conn)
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
