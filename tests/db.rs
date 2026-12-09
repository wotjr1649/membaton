mod common;
use common::*;
use membaton::db;
use rusqlite::Connection;

fn pragma(c: &Connection, name: &str) -> String {
    c.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, rusqlite::types::Value>(0))
        .map(|v| match v {
            rusqlite::types::Value::Integer(i) => i.to_string(),
            rusqlite::types::Value::Text(t) => t,
            other => format!("{other:?}"),
        })
        .unwrap()
}

#[test]
fn bundled_sqlite_has_the_wal_fix() {
    let c = Connection::open_in_memory().unwrap();
    let v: String = c.query_row("SELECT sqlite_version()", [], |r| r.get(0)).unwrap();
    let n: Vec<u32> = v.split('.').map(|x| x.parse().unwrap()).collect();
    assert!(n >= vec![3, 51, 3], "SQLite {v} is older than 3.51.3");
    println!("bundled SQLite {v}");
}

#[test]
fn open_sets_pragmas_schema_and_meta() {
    let dir = TempDir::new("db");
    let c = db::open(&dir.path().join("m.db")).unwrap();
    assert_eq!(pragma(&c, "journal_mode"), "wal");
    assert_eq!(pragma(&c, "synchronous"), "1"); // NORMAL
    assert_eq!(pragma(&c, "secure_delete"), "1");
    assert_eq!(pragma(&c, "busy_timeout"), "5000");
    assert_eq!(pragma(&c, "foreign_keys"), "1");
    for t in ["meta", "scope", "session", "memory", "memory_source", "tombstone", "metrics", "summary_log", "delivery", "memory_fts"] {
        let n: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE name=?1", [t], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "table {t}");
    }
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("4"));
    assert_eq!(columns(&c, "delivery").last().map(|c| c.0.as_str()), Some("memory_id"), "the ledger column is last");
    assert_eq!(db::meta_get(&c, "tokenizer_version").unwrap().as_deref(), Some("1"));
    assert_eq!(db::meta_get(&c, "next_seq").unwrap().as_deref(), Some("1"));
    // the FTS5 secure-delete option is persisted in the database
    let sd: i64 = c.query_row("SELECT v FROM memory_fts_config WHERE k='secure-delete'", [], |r| r.get(0)).unwrap();
    assert_eq!(sd, 1);
}

#[test]
fn reopen_keeps_data_and_pragmas() {
    let dir = TempDir::new("db");
    let p = dir.path().join("m.db");
    {
        let c = db::open(&p).unwrap();
        insert_decision(&c, "p", 1, "t", "title", "body", 100);
    }
    let c = db::open(&p).unwrap();
    let n: i64 = c.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    assert_eq!(pragma(&c, "foreign_keys"), "1");
}

#[test]
fn constraints_follow_the_spec() {
    let dir = TempDir::new("db");
    let c = db::open(&dir.path().join("m.db")).unwrap();
    insert_decision(&c, "p", 1, "t", "a", "b", 100);
    // one active decision per topic; same seq refused
    let dup = |seq, topic: &str| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| insert_decision(&c, "p", seq, topic, "a", "b", 100)));
    assert!(dup(2, "t").is_err());
    assert!(dup(1, "u").is_err());
    assert!(dup(3, "u").is_ok());
    // a checkpoint needs a worktree and no topic
    let bad = c.execute(
        "INSERT INTO memory(seq, project_id, kind, topic_key, title, body, norm_text, fts_text, trust, revision, chain_created_ms,
           host, occurred_ms, verified_ms, created_ms, expires_ms) VALUES (9,'p','checkpoint','t','a','b','','','agent',1,0,'c',0,0,0,1)",
        [],
    );
    assert!(bad.is_err());
}

#[test]
fn fts_triggers_keep_the_index_in_step() {
    let dir = TempDir::new("db");
    let c = db::open(&dir.path().join("m.db")).unwrap();
    let hits = |q: &str| -> i64 { c.query_row("SELECT count(*) FROM memory_fts WHERE memory_fts MATCH ?1", [q], |r| r.get(0)).unwrap() };
    let id = insert_decision(&c, "p", 1, "t", "alpha", "beta", 100);
    assert_eq!(hits("alpha"), 1);
    c.execute("UPDATE memory SET fts_text='gamma' WHERE id=?1", [id]).unwrap();
    assert_eq!((hits("alpha"), hits("gamma")), (0, 1));
    c.execute("UPDATE memory SET state='forgotten' WHERE id=?1", [id]).unwrap(); // does not touch the index
    assert_eq!(hits("gamma"), 1);
    c.execute("DELETE FROM memory WHERE id=?1", [id]).unwrap();
    assert_eq!(hits("gamma"), 0);
}

#[test]
fn memory_source_cascades_but_keeps_source_id_free() {
    let dir = TempDir::new("db");
    let c = db::open(&dir.path().join("m.db")).unwrap();
    let id = insert_decision(&c, "p", 1, "t", "a", "b", 100);
    c.execute("INSERT INTO memory_source(memory_id, source_id, source_title) VALUES (?1, 999, 'gone')", [id]).unwrap();
    c.execute("DELETE FROM memory WHERE id=?1", [id]).unwrap();
    let n: i64 = c.query_row("SELECT count(*) FROM memory_source", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn reindex_runs_when_tokenizer_version_changes() {
    let dir = TempDir::new("db");
    let mut c = db::open(&dir.path().join("m.db")).unwrap();
    insert_decision(&c, "p", 1, "t", "인증 서버", "Redis 캐시", 100);
    assert!(!db::reindex_if_stale(&mut c).unwrap());
    c.execute("UPDATE meta SET v='0' WHERE k='tokenizer_version'", []).unwrap();
    c.execute("UPDATE memory SET fts_text='stale'", []).unwrap();
    assert!(db::reindex_if_stale(&mut c).unwrap());
    assert_eq!(db::meta_get(&c, "tokenizer_version").unwrap().as_deref(), Some("1"));
    let p = membaton::search::Params { project_id: "p", now_ms: 0, limit: 10 };
    assert_eq!(membaton::search::search(&c, "인증", &p).unwrap().len(), 1);
    assert!(membaton::search::search(&c, "stale", &p).unwrap().is_empty());
}

/// `PRAGMA table_info` rows: (name, type, notnull, default, pk).
fn columns(c: &Connection, table: &str) -> Vec<(String, String, i64, Option<String>, i64)> {
    let mut st = c.prepare(&format!("PRAGMA table_info({table})")).unwrap();
    st.query_map([], |r| Ok((r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).unwrap().map(Result::unwrap).collect()
}

fn backups(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.to_string_lossy().ends_with(".bak")).collect()
}

/// The schema 1 session table, as the revision 11 build created it.
const V1_SESSION: &str = "CREATE TABLE session(host TEXT NOT NULL, session_id TEXT NOT NULL,
  worktree_id TEXT NOT NULL, project_id TEXT NOT NULL, cwd TEXT NOT NULL,
  start_head TEXT, start_status_hash TEXT, host_pid INTEGER, host_ctime INTEGER,
  started_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL,
  cursor_seq INTEGER NOT NULL, served_seq INTEGER NOT NULL DEFAULT 0,
  hook_seq INTEGER NOT NULL, nudged INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(host, session_id));";

#[test]
fn schema_1_migrates_after_one_backup_keeping_sessions_and_memory() {
    let dir = TempDir::new("db");
    let fresh = columns(&db::open(&dir.path().join("fresh.db")).unwrap(), "session");
    let p = dir.path().join("m.db");
    {
        // a schema 1 database: schema 4 differs only in the session table, summary_log and delivery
        let c = db::open(&p).unwrap();
        c.execute_batch(&format!("DROP TABLE session; DROP TABLE summary_log; DROP TABLE delivery; {V1_SESSION}")).unwrap();
        c.execute("UPDATE meta SET v='1' WHERE k='schema_version'", []).unwrap();
        c.execute(
            "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, start_head, start_status_hash, host_pid, host_ctime,
               started_ms, last_seen_ms, cursor_seq, served_seq, hook_seq, nudged)
             VALUES ('claude','a','w','p','C:/r','h','s',10,20,1,2,3,4,5,1), ('codex','b','w','p','C:/r',NULL,NULL,NULL,NULL,6,7,8,0,9,0)",
            [],
        )
        .unwrap();
        insert_decision(&c, "p", 1, "t", "kept title", "kept body", 100);
    }
    assert!(backups(dir.path()).is_empty());
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("4"), "1 to 2 to 3 to 4 in one migration");
    assert_eq!(columns(&c, "delivery"), columns(&db::open(&dir.path().join("fresh.db")).unwrap(), "delivery"), "the chain ends with the schema's ledger");
    assert_eq!(columns(&c, "session"), fresh, "the migrated table is the schema's, column for column");
    let names: Vec<String> = fresh.iter().map(|c| c.0.clone()).collect();
    for gone in ["start_head", "start_status_hash", "nudged"] {
        assert!(!names.iter().any(|n| n == gone), "{gone} dropped");
    }
    type Row = (String, Option<i64>, Option<i64>, i64, i64, i64, i64, i64, i64);
    let rows: Vec<Row> = {
        let mut st = c.prepare("SELECT session_id, host_pid, summary_offset, cursor_seq, served_seq, hook_seq, fails, turn_open, start_served FROM session ORDER BY session_id").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(rows, [("a".into(), Some(10), None, 3, 4, 5, 0, 0, 1), ("b".into(), None, None, 8, 0, 9, 0, 0, 1)], "rows kept, summary_offset NULL, start served");
    let title: String = c.query_row("SELECT title FROM memory", [], |r| r.get(0)).unwrap();
    assert_eq!(title, "kept title");
    assert!(columns(&c, "summary_log").iter().map(|c| c.0.as_str()).eq(["at_ms", "host", "session_id", "backend", "model", "outcome", "in_chars", "in_tokens", "out_tokens", "latency_ms"]));
    // a row inserted after the migration gets summary_offset 0
    c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex','new','w','p','x',0,0,0,0)", []).unwrap();
    let off: Option<i64> = c.query_row("SELECT summary_offset FROM session WHERE session_id='new'", [], |r| r.get(0)).unwrap();
    assert_eq!(off, Some(0));
    drop(c);
    // one backup, holding the schema 1 database as it was
    let b = backups(dir.path());
    assert_eq!(b.len(), 1, "{b:?}");
    let old = Connection::open(&b[0]).unwrap();
    assert_eq!(db::meta_get(&old, "schema_version").unwrap().as_deref(), Some("1"));
    let nudged: i64 = old.query_row("SELECT nudged FROM session WHERE session_id='a'", [], |r| r.get(0)).unwrap();
    assert_eq!(nudged, 1);
    drop(old);
    // reopening migrates nothing and backs up nothing again; an unknown version is refused
    let c = db::open(&p).unwrap();
    assert_eq!(backups(dir.path()).len(), 1);
    c.execute("UPDATE meta SET v='9' WHERE k='schema_version'", []).unwrap();
    drop(c);
    assert!(db::open(&p).is_err());
}

#[test]
fn schema_3_migrates_to_4_after_one_backup_and_old_ledger_rows_keep_null() {
    let dir = TempDir::new("db");
    let fresh = columns(&db::open(&dir.path().join("fresh.db")).unwrap(), "delivery");
    let p = dir.path().join("m.db");
    {
        let c = db::open(&p).unwrap();
        c.execute_batch("ALTER TABLE delivery DROP COLUMN memory_id; UPDATE meta SET v='3' WHERE k='schema_version';").unwrap();
        c.execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms) VALUES ('codex', 's', 'n', 'start', 1, 5)", []).unwrap();
    }
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("4"));
    assert_eq!(columns(&c, "delivery"), fresh, "the migrated table is the schema's, column for column");
    let id: Option<i64> = c.query_row("SELECT memory_id FROM delivery WHERE nonce='n'", [], |r| r.get(0)).unwrap();
    assert_eq!(id, None, "no backfill");
    drop(c);
    let b = backups(dir.path());
    assert_eq!(b.len(), 1, "{b:?}");
    assert!(b[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v3-"), "{b:?}");
    let old = Connection::open(&b[0]).unwrap();
    assert_eq!(db::meta_get(&old, "schema_version").unwrap().as_deref(), Some("3"));
    assert!(columns(&old, "delivery").iter().all(|c| c.0 != "memory_id"));
    drop(old);
    drop(db::open(&p).unwrap());
    assert_eq!(backups(dir.path()).len(), 1, "no second backup");
}
