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
    for t in ["meta", "scope", "session", "memory", "memory_source", "tombstone", "metrics", "memory_fts"] {
        let n: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE name=?1", [t], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "table {t}");
    }
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("1"));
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
