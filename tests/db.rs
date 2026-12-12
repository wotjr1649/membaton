mod common;
use common::*;
use membaton::db;
use rusqlite::{Connection, named_params, params};
use std::collections::{BTreeSet, HashMap};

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
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_eq!(columns(&c, "memory").last().map(|c| c.0.as_str()), Some("retired_ms"));
    assert_eq!(columns(&c, "session").last().map(|c| c.0.as_str()), Some("wait_ack_day"), "schema 7's columns come last");
    for i in ["memory_source_by_source", "memory_source_by_topic"] {
        let n: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND name=?1", [i], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "index {i}");
    }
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
        to_schema_4(&c);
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
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"), "1 to 2 to 3 to 4 to 5 to 6 to 7 in one migration");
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
        to_schema_4(&c);
        c.execute_batch("ALTER TABLE delivery DROP COLUMN memory_id; UPDATE meta SET v='3' WHERE k='schema_version';").unwrap();
        c.execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms) VALUES ('codex', 's', 'n', 'start', 1, 5)", []).unwrap();
    }
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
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

// ---- 0012 P1: schema 5 ----

type SourceRow = (i64, i64, Option<String>, String);
type Sources = BTreeSet<SourceRow>;

fn source_rows(c: &Connection) -> Sources {
    let mut st = c.prepare("SELECT memory_id, source_id, source_topic, source_title FROM memory_source").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
}

fn pairs(s: &Sources) -> BTreeSet<(i64, i64)> {
    s.iter().map(|r| (r.0, r.1)).collect()
}

fn held(c: &Connection, x: i64) -> Vec<i64> {
    let mut st = c.prepare("SELECT source_id FROM memory_source WHERE memory_id=?1 ORDER BY source_id").unwrap();
    st.query_map([x], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

fn strings(c: &Connection, sql: &str) -> Vec<String> {
    let mut st = c.prepare(sql).unwrap();
    st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

fn checkpoints(c: &Connection) -> Vec<i64> {
    let mut st = c.prepare("SELECT id FROM memory WHERE kind='checkpoint' ORDER BY id").unwrap();
    st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// A schema 4 checkpoint as 0011 wrote it: its direct sources, then each source's own rows (the closure).
fn cp4(c: &Connection, seq: i64, title: &str, sources: &[i64]) -> i64 {
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms,
           host, session_id, event_id, payload_sha, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, 'p', 'w', 'checkpoint', ?2, '{}', '', '', 'agent', 1, 0, 'claude', 's', ?3, ?4, 0, 0, 0, ?5)",
        params![seq, title, format!("sum-{seq}"), format!("sha{seq}"), i64::MAX],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    for s in sources {
        c.execute("INSERT INTO memory_source SELECT ?1, id, topic_key, title FROM memory WHERE id=?2 ON CONFLICT DO NOTHING", [id, *s]).unwrap();
    }
    for s in sources {
        c.execute(
            "INSERT INTO memory_source SELECT ?1, source_id, source_topic, source_title FROM memory_source WHERE memory_id=?2 ON CONFLICT DO NOTHING",
            [id, *s],
        )
        .unwrap();
    }
    id
}

/// A schema 4 database at `p` holding 0011 closures: a four-row chain, a pruned middle source, decision sources, a
/// missing decision held only by a descendant, missing revisions of a topic beside an existing forgotten one,
/// overlapping sources, more than 10 pruned ancestors and a forgotten ancestor of active rows. Returns ids by name.
fn lineage4(p: &std::path::Path) -> HashMap<String, i64> {
    let c = db::open(p).unwrap();
    to_schema_4(&c);
    let mut n = 0;
    let mut seq = || {
        n += 1;
        n
    };
    let mut id = HashMap::new();
    let mut put = |k: &str, v: i64| {
        id.insert(k.to_string(), v);
        v
    };
    let a = put("A", cp4(&c, seq(), "A", &[]));
    let b = put("B", cp4(&c, seq(), "B", &[a]));
    let cc = put("C", cp4(&c, seq(), "C", &[b]));
    put("D", cp4(&c, seq(), "D", &[cc]));
    let e1 = put("E1", cp4(&c, seq(), "E1", &[]));
    let e2 = put("E2", cp4(&c, seq(), "E2", &[e1]));
    put("E3", cp4(&c, seq(), "E3", &[e2]));
    let k = put("K", insert_decision(&c, "p", seq(), "auth", "K", "b", i64::MAX));
    let f = put("F", cp4(&c, seq(), "F", &[k]));
    put("G", cp4(&c, seq(), "G", &[f]));
    let l = put("L", insert_decision(&c, "p", seq(), "db", "L", "b", i64::MAX));
    let h = put("H", cp4(&c, seq(), "H", &[l]));
    put("I", cp4(&c, seq(), "I", &[h]));
    let h2 = put("H2", cp4(&c, seq(), "H2", &[l]));
    put("I2", cp4(&c, seq(), "I2", &[h2]));
    let mut r = vec![];
    for i in 1..=4 {
        let v = put(&format!("R{i}"), insert_decision(&c, "p", seq(), "api", &format!("R{i}"), "b", i64::MAX));
        let (state, root) = if i < 4 { ("superseded", None) } else { ("forgotten", Some(v)) };
        c.execute("UPDATE memory SET state=?1, forgotten_from=?2, forget_root_id=?3 WHERE id=?4", params![state, root.map(|_| "active"), root, v]).unwrap();
        r.push(v);
    }
    put("M", cp4(&c, seq(), "M", &r));
    put("N", cp4(&c, seq(), "N", &[cc, b]));
    let mut prev = vec![];
    for i in 1..=13 {
        let v = put(&format!("P{i}"), cp4(&c, seq(), &format!("P{i}"), &prev));
        prev = vec![v];
    }
    put("Q", cp4(&c, seq(), "Q", &prev));
    // B forgotten under its own root while its descendants stay active (a restore order of storage.md item 5)
    c.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=?1 WHERE id=?1", [b]).unwrap();
    c.execute("INSERT INTO tombstone VALUES ('p', 'event', 'sum-2', 1, 2)", []).unwrap();
    let mut pruned = vec![e2, l, h2, r[0], r[1], r[2]];
    pruned.extend((1..=13).map(|i| id[&format!("P{i}")]));
    for x in pruned {
        c.execute("DELETE FROM memory WHERE id=?1", [x]).unwrap();
    }
    id
}

/// Rows of x's 0011 closure that another existing source of x holds: the reduction drops exactly these.
const ORACLE_KEPT: &str = "SELECT r.memory_id, r.source_id FROM memory_source r WHERE NOT EXISTS (
  SELECT 1 FROM memory_source o JOIN memory e ON e.id = o.source_id
    JOIN memory_source h ON h.memory_id = o.source_id AND h.source_id = r.source_id
  WHERE o.memory_id = r.memory_id AND o.source_id <> r.source_id)";

const CORE: &str = "SELECT json_array(id, kind, state, forgotten_from, forget_root_id, payload_sha, event_id, seq, title, state_changed_ms)
  FROM memory ORDER BY id";

fn eligible(c: &Connection, x: i64, closure: bool) -> bool {
    let blocked = "a.state='forgotten' AND a.forget_root_id IS NOT NULL";
    if closure {
        let q = format!("SELECT state IN ('active','superseded') AND NOT EXISTS(SELECT 1 FROM memory_source s JOIN memory a ON a.id = s.source_id
          WHERE s.memory_id = m.id AND {blocked}) FROM memory m WHERE id=?1");
        c.query_row(&q, [x], |r| r.get(0)).unwrap()
    } else {
        let q = format!("{} SELECT state IN ('active','superseded') AND NOT EXISTS(SELECT 1 FROM up JOIN memory a ON a.id = up.id
          WHERE {blocked}) FROM memory WHERE id=:id", db::ANCESTORS);
        c.query_row(&q, named_params! {":id": x}, |r| r.get(0)).unwrap()
    }
}

fn ancestors(c: &Connection, x: i64) -> BTreeSet<i64> {
    let mut st = c.prepare(&format!("{} SELECT up.id FROM up JOIN memory m ON m.id = up.id", db::ANCESTORS)).unwrap();
    st.query_map(named_params! {":id": x}, |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

fn topic_reach(c: &Connection, topic: &str) -> BTreeSet<i64> {
    let mut st = c.prepare(&format!("{} SELECT id FROM down", db::DESCENDANTS)).unwrap();
    st.query_map(named_params! {":ids": "[]", ":topic": topic}, |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn schema_4_closures_reduce_to_direct_provenance_phase_by_phase() {
    let dir = TempDir::new("db");
    let p = dir.path().join("m.db");
    let id = lineage4(&p);
    let (old, kept, core, tombs, existing, old_elig, old_topics) = {
        let c = Connection::open(&p).unwrap();
        let old = source_rows(&c);
        let mut st = c.prepare(ORACLE_KEPT).unwrap();
        let kept: BTreeSet<(i64, i64)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
        drop(st);
        let existing: BTreeSet<i64> = strings(&c, "SELECT CAST(id AS TEXT) FROM memory").iter().map(|s| s.parse().unwrap()).collect();
        let elig: Vec<bool> = checkpoints(&c).iter().map(|x| eligible(&c, *x, true)).collect();
        let topics: BTreeSet<(i64, String)> = old.iter().filter_map(|r| r.2.clone().map(|t| (r.0, t))).collect();
        (old, kept, strings(&c, CORE), strings(&c, "SELECT json_array(project_id, key_type, key, at_ms, until_ms) FROM tombstone"), existing, elig, topics)
    };
    let i = |k: &str| id[k];

    // phase 2 alone, on a copy: exactly the oracle's rows stay
    let copy = dir.path().join("phases.db");
    std::fs::copy(&p, &copy).unwrap();
    let c = Connection::open(&copy).unwrap();
    db::reduce_closures(&c).unwrap();
    let reduced = source_rows(&c);
    assert_eq!(pairs(&reduced), kept, "the reduction keeps what the old-data oracle keeps");
    assert_eq!(held(&c, i("D")), [i("C")], "D keeps only C");
    assert_eq!(held(&c, i("N")), [i("C")], "overlapping sources: N keeps C");
    assert_eq!(held(&c, i("E3")), [i("E1"), i("E2")], "a pruned middle source covers nothing");
    assert_eq!(held(&c, i("G")), [i("F")]);
    assert_eq!(held(&c, i("I")), [i("H")]);
    assert_eq!(held(&c, i("I2")), [i("L"), i("H2")], "a missing decision held only by a descendant stays");
    assert_eq!(held(&c, i("Q")).len(), 13);

    // phase 3: per checkpoint one missing-source anchor per topic, every row naming an existing source, at most 10 ghosts
    db::trim_missing_sources(&c, None).unwrap();
    let trimmed = source_rows(&c);
    let naming_existing = |s: &Sources| -> Sources { s.iter().filter(|r| existing.contains(&r.1)).cloned().collect() };
    assert_eq!(naming_existing(&trimmed), naming_existing(&reduced), "rows naming existing sources are never removed");
    for x in checkpoints(&c) {
        let missing: Vec<_> = trimmed.iter().filter(|r| r.0 == x && !existing.contains(&r.1)).collect();
        assert!(missing.iter().filter(|r| r.2.is_none()).count() <= 10, "at most 10 ghosts on {x}");
        let topics: BTreeSet<_> = missing.iter().filter_map(|r| r.2.clone()).collect();
        assert_eq!(topics.len(), missing.iter().filter(|r| r.2.is_some()).count(), "one anchor per topic on {x}");
    }
    assert_eq!(held(&c, i("M")), [i("R3"), i("R4")], "the newest missing revision anchors api beside the existing forgotten one");
    assert_eq!(held(&c, i("I2")), [i("L"), i("H2")]);
    let q_titles = strings(&c, &format!("SELECT source_title FROM memory_source WHERE memory_id={} ORDER BY source_id", i("Q")));
    assert_eq!(q_titles, (4..=13).map(|k| format!("P{k}")).collect::<Vec<_>>(), "the 10 newest ghosts, titles kept");
    drop(c);

    // the migration on open: one backup, then the same rows as the phases
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_eq!(source_rows(&c), trimmed, "the migration runs exactly the phases, deterministically");
    assert_eq!(strings(&c, CORE), core, "states, roots, payload_sha and event_id unchanged");
    // 0014: the open scrubs the raw event key into its digest
    let digest = membaton::policy::event_key("sum-2");
    let tombs: Vec<String> = tombs.iter().map(|t| t.replace("\"sum-2\"", &format!("\"{digest}\""))).collect();
    assert_eq!(strings(&c, "SELECT json_array(project_id, key_type, key, at_ms, until_ms) FROM tombstone"), tombs);
    let retired: i64 = c.query_row("SELECT count(*) FROM memory WHERE retired_ms IS NOT NULL", [], |r| r.get(0)).unwrap();
    assert_eq!(retired, 0);
    for x in checkpoints(&c) {
        let old_existing: BTreeSet<i64> = old.iter().filter(|r| r.0 == x && existing.contains(&r.1)).map(|r| r.1).collect();
        assert_eq!(ancestors(&c, x), old_existing, "existing ancestors of {x} equal its old closure's existing rows");
    }
    for (x, t) in &old_topics {
        assert!(topic_reach(&c, t).contains(x), "topic {t} still reaches {x}");
    }
    let new_elig: Vec<bool> = checkpoints(&c).iter().map(|x| eligible(&c, *x, false)).collect();
    assert_eq!(new_elig, old_elig, "eligibility unchanged");
    assert!(!eligible(&c, i("D"), false) && !eligible(&c, i("M"), false) && eligible(&c, i("G"), false));
    drop(c);
    let b = backups(dir.path());
    assert_eq!(b.len(), 1, "{b:?}");
    assert!(b[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v4-"), "{b:?}");
    let bak = Connection::open(&b[0]).unwrap();
    assert_eq!(db::meta_get(&bak, "schema_version").unwrap().as_deref(), Some("4"));
    assert_eq!(source_rows(&bak), old, "the backup holds the closures");
}

#[test]
fn a_failed_schema_5_migration_leaves_schema_4_whole_and_the_next_open_migrates() {
    let dir = TempDir::new("db");
    let p = dir.path().join("m.db");
    let id = lineage4(&p);
    let old = {
        let c = Connection::open(&p).unwrap();
        // the last phase's second ALTER fails: after the indexes, the reduction, the cleanup and the memory column
        c.execute_batch("ALTER TABLE session ADD COLUMN recv_rowid INTEGER;").unwrap();
        source_rows(&c)
    };
    assert!(db::open(&p).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("4"));
        assert_eq!(source_rows(&c), old, "every source row back");
        assert!(columns(&c, "memory").iter().all(|c| c.0 != "retired_ms"));
        let idx: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE name LIKE 'memory_source_by_%'", [], |r| r.get(0)).unwrap();
        assert_eq!(idx, 0);
        c.execute_batch("ALTER TABLE session DROP COLUMN recv_rowid;").unwrap();
    }
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_eq!(held(&c, id["D"]), [id["C"]]);
}

#[test]
fn schema_5_raises_next_seq_above_every_ledger_rowid_and_never_lowers_it() {
    for (top, next, want) in [(50, 10, "51"), (5, 10, "10")] {
        let dir = TempDir::new("db");
        let p = dir.path().join("m.db");
        {
            let c = db::open(&p).unwrap();
            to_schema_4(&c);
            for (rowid, nonce) in [(3, "a"), (top, "b")] {
                c.execute(
                    "INSERT INTO delivery(rowid, host, session_id, nonce, kind, attempt, served_ms) VALUES (?1, 'codex', 's', ?2, 'start', 1, 5)",
                    params![rowid, nonce],
                )
                .unwrap();
            }
            c.execute("UPDATE meta SET v=?1 WHERE k='next_seq'", [next]).unwrap();
        }
        let c = db::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "next_seq").unwrap().as_deref(), Some(want), "ledger top {top}, next_seq {next}");
        assert_eq!(strings(&c, "SELECT rowid || nonce FROM delivery ORDER BY rowid"), ["3a".to_string(), format!("{top}b")], "rowids kept");
        assert_eq!(membaton::policy::next_seq(&c).unwrap(), want.parse::<i64>().unwrap());
    }
}

#[test]
fn the_descendant_query_searches_the_reverse_index() {
    let dir = TempDir::new("db");
    let c = db::open(&dir.path().join("m.db")).unwrap();
    let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {} SELECT id FROM down", db::DESCENDANTS)).unwrap();
    let plan: Vec<String> = st.query_map(named_params! {":ids": "[1,2]", ":topic": "auth"}, |r| r.get(3)).unwrap().map(Result::unwrap).collect();
    let plan = plan.join("\n");
    assert!(plan.contains("memory_source_by_source"), "{plan}");
    assert!(!plan.contains("SCAN memory_source"), "{plan}");
    println!("{plan}");
}

fn down_raw(c: &Connection, ids: &str, topic: Option<&str>) -> Vec<i64> {
    let mut st = c.prepare(&format!("{} SELECT id FROM down ORDER BY id", db::DESCENDANTS)).unwrap();
    st.query_map(named_params! {":ids": ids, ":topic": topic}, |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

fn up_raw(c: &Connection, x: i64) -> Vec<i64> {
    let mut st = c.prepare(&format!("{} SELECT id FROM up ORDER BY id", db::ANCESTORS)).unwrap();
    st.query_map(named_params! {":id": x}, |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// Exact raw rows of both recursive queries (review F1): id seeds, topic seeds and both at once, through forgotten,
/// superseded and rootless-evicted intermediates, and a diamond whose rows come back once each.
#[test]
fn the_recursive_queries_return_exact_rows_once() {
    let dir = TempDir::new("db");
    // the migrated lineage: reach equals the pre-migration closure, exactly
    let p = dir.path().join("m.db");
    let id = lineage4(&p);
    let old = source_rows(&Connection::open(&p).unwrap());
    let c = db::open(&p).unwrap();
    let existing: Vec<i64> = strings(&c, "SELECT CAST(id AS TEXT) FROM memory ORDER BY id").iter().map(|s| s.parse().unwrap()).collect();
    let holders = |keep: &dyn Fn(&SourceRow) -> bool| -> Vec<i64> {
        let mut v: Vec<i64> = old.iter().filter(|r| keep(r)).map(|r| r.0).collect();
        v.sort();
        v.dedup();
        v
    };
    let topics: BTreeSet<String> = old.iter().filter_map(|r| r.2.clone()).collect();
    assert_eq!(topics.iter().map(String::as_str).collect::<Vec<_>>(), ["api", "auth", "db"]);
    for t in &topics {
        assert_eq!(down_raw(&c, "[]", Some(t)), holders(&|r| r.2.as_deref() == Some(t.as_str())), "topic {t}");
    }
    for s in existing.iter().filter(|s| old.iter().any(|r| r.1 == **s)) {
        assert_eq!(down_raw(&c, &format!("[{s}]"), None), holders(&|r| r.1 == *s), "id {s}");
    }
    let (a, i) = (id["A"], |k: &str| id[k]);
    assert_eq!(down_raw(&c, &format!("[{a}]"), None), [i("B"), i("C"), i("D"), i("N")], "through the forgotten B");
    assert_eq!(down_raw(&c, &format!("[{a}]"), Some("auth")), [i("B"), i("C"), i("D"), i("F"), i("G"), i("N")], "ids and topic, disjoint");
    assert_eq!(down_raw(&c, "[]", Some("api")), [i("M")], "M holds two api rows, returned once");
    for x in checkpoints(&c) {
        let up: Vec<i64> = up_raw(&c, x).into_iter().filter(|a| existing.contains(a)).collect();
        assert_eq!(up, old.iter().filter(|r| r.0 == x && existing.contains(&r.1)).map(|r| r.1).collect::<Vec<_>>(), "ancestors of {x}");
    }
    drop(c);

    // a direct-provenance graph: S0 <- F (forgotten, root) <- U (superseded) <- V (evicted, no root) <- Z (active),
    // the diamond W <- L1, L2 <- Y <- Y2, and the topic auth: T <- X1 <- X2
    let c = db::open(&dir.path().join("g.db")).unwrap();
    let mut n = 100;
    let mut node = |title: &str| {
        n += 1;
        cp4(&c, n, title, &[])
    };
    let [s0, f, u, v, z, w, l1, l2, y, y2, x1, x2] = ["S0", "F", "U", "V", "Z", "W", "L1", "L2", "Y", "Y2", "X1", "X2"].map(&mut node);
    let t = insert_decision(&c, "p", 1, "auth", "T", "b", i64::MAX);
    for (x, s) in [(f, s0), (u, f), (v, u), (z, v), (l1, w), (l2, w), (y, l1), (y, l2), (y2, y), (x1, t), (x2, x1)] {
        c.execute("INSERT INTO memory_source SELECT ?1, id, topic_key, title FROM memory WHERE id=?2", [x, s]).unwrap();
    }
    c.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=id WHERE id=?1", [f]).unwrap();
    c.execute("UPDATE memory SET state='superseded' WHERE id=?1", [u]).unwrap();
    c.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=NULL WHERE id=?1", [v]).unwrap();
    assert_eq!(down_raw(&c, &format!("[{s0}]"), None), [f, u, v, z], "id seed through every state");
    assert_eq!(up_raw(&c, z), [s0, f, u, v]);
    assert_eq!(down_raw(&c, "[]", Some("auth")), [x1, x2], "topic seed");
    assert_eq!(down_raw(&c, &format!("[{s0}]"), Some("auth")), [f, u, v, z, x1, x2], "ids and topic, disjoint");
    assert_eq!(down_raw(&c, &format!("[{w}]"), None), [l1, l2, y, y2], "the diamond's rows once each");
    assert_eq!(up_raw(&c, y2), [w, l1, l2, y], "the diamond's rows once each");
    assert_eq!(down_raw(&c, &format!("[{w},{l1}]"), None), [l1, l2, y, y2], "a seed that is also a descendant comes back once");
    assert_eq!(up_raw(&c, x2), [x1, t]);
    assert_eq!(down_raw(&c, "[]", None), Vec::<i64>::new(), "no seed, no rows");
}

// ---- 0014 P2: the event_id scrub at open and schema 6 ----

use membaton::policy::{self, event_key, is_event_key};

const DTOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// A synthetic secret of a known prefix that the key redaction finds without the token.
const SYNTH: &str = "ghp_0123456789abcdefghijklmnopqrstuvwxyzAB";
/// A valid event id that starts like a digest.
const LOOKALIKE: &str = "sha256:abababababababababababababababababababab";
const RAW: &str = "evt-raw-1";

/// A database at `p` turned back into schema `n` (1 to 6) from a fresh one.
fn at_schema(p: &std::path::Path, n: u8) -> Connection {
    let c = db::open(p).unwrap();
    match n {
        6 => to_schema_6(&c),
        5 => to_schema_5(&c),
        _ => to_schema_4(&c),
    }
    match n {
        3 => c.execute_batch("ALTER TABLE delivery DROP COLUMN memory_id; UPDATE meta SET v='3' WHERE k='schema_version';").unwrap(),
        2 => c.execute_batch("ALTER TABLE session DROP COLUMN start_served; DROP TABLE delivery; UPDATE meta SET v='2' WHERE k='schema_version';").unwrap(),
        1 => c.execute_batch(&format!("DROP TABLE session; DROP TABLE summary_log; DROP TABLE delivery; {V1_SESSION} UPDATE meta SET v='1' WHERE k='schema_version';")).unwrap(),
        _ => {}
    }
    c
}

fn tomb(c: &Connection, project: &str, key: &str, until: i64) {
    c.execute("INSERT INTO tombstone VALUES (?1, 'event', ?2, 10, ?3)", params![project, key, until]).unwrap();
}

/// A memory row with this event id (the columns of every schema).
fn memory_with(c: &Connection, seq: i64, event_id: &str) -> i64 {
    let id = insert_decision(c, "p", seq, &format!("topic-{seq}"), "title", "body", i64::MAX);
    c.execute("UPDATE memory SET event_id=?1 WHERE id=?2", params![event_id, id]).unwrap();
    id
}

/// The raw rows the scrub works on: a raw tombstone of RAW beside an existing digest of it, the same raw id in another
/// project, a raw tombstone of an id that starts like a digest, and secret-shaped ids in memory. Returns (token row,
/// synthetic row, kept row).
fn seed_raw(c: &Connection) -> (i64, i64, i64) {
    tomb(c, "p", RAW, T0 + 5 * D);
    tomb(c, "p", &event_key(RAW), T0 + 9 * D);
    tomb(c, "q", RAW, T0 + 7 * D);
    tomb(c, "p", LOOKALIKE, T0 + 9 * D);
    (memory_with(c, 1, DTOKEN), memory_with(c, 2, SYNTH), memory_with(c, 3, "keep-1"))
}

fn event_tombs(c: &Connection) -> Vec<(String, String, i64)> {
    let mut st = c.prepare("SELECT project_id, key, until_ms FROM tombstone WHERE key_type='event' ORDER BY project_id, key").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

fn event_id_of(c: &Connection, id: i64) -> Option<String> {
    c.query_row("SELECT event_id FROM memory WHERE id=?1", [id], |r| r.get(0)).unwrap()
}

/// No raw value in the database, its `-wal` or a backup (hit counts only).
fn no_raw_values(dir: &std::path::Path) {
    for (name, v) in [("the daemon token", DTOKEN), ("the synthetic secret", SYNTH), ("the raw id", RAW), ("the look-alike id", LOOKALIKE)] {
        assert_eq!(hits(dir, "m.db", v), 0, "{name} remains in a database file");
    }
}

/// Failure messages are fixed: they never print a key or an event id.
fn assert_scrubbed(c: &Connection, rows: (i64, i64, i64)) {
    let mut want = vec![("p".to_string(), event_key(RAW), T0 + 9 * D), ("p".into(), event_key(LOOKALIKE), T0 + 9 * D), ("q".into(), event_key(RAW), T0 + 7 * D)];
    want.sort();
    assert!(event_tombs(c) == want, "one digest per project, the larger until_ms, projects never merged");
    assert!(event_tombs(c).iter().all(|t| is_event_key(&t.1)), "only digest keys");
    assert!(event_id_of(c, rows.0).is_none(), "the token-shaped event_id is NULL");
    assert!(event_id_of(c, rows.1).is_none(), "the synthetic-secret event_id is NULL");
    assert!(event_id_of(c, rows.2).as_deref() == Some("keep-1"), "a plain event_id is kept");
    assert!(db::meta_get(c, "scrub_cleanup").unwrap().is_none(), "the cleanup completed");
}

#[test]
fn the_scrub_runs_on_every_supported_schema_before_the_backup() {
    for n in 1..=6u8 {
        let dir = TempDir::new("scrub");
        let p = dir.path().join("m.db");
        let rows = {
            let c = at_schema(&p, n);
            seed_raw(&c)
        };
        let mut c = db::open_with(&p, Some(DTOKEN)).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"), "schema {n}");
        assert_scrubbed(&c, rows);
        assert_eq!(backups(dir.path()).len(), 1, "schema {n}: one migration backup");
        no_raw_values(dir.path());
        // the look-alike id was converted whole: within its grace its replay answers forgotten
        policy::clock(&c, T0).unwrap();
        let g = gs("main", None);
        let mut d = dec("other", "x");
        d.event_id = Some(LOOKALIKE);
        assert_eq!(policy::write_decision(&mut c, &origin(policy::Trust::Agent, "s", &g), &d, &Default::default(), T0).unwrap(), policy::Outcome::Forgotten, "schema {n}");
        // a second open changes nothing
        drop(c);
        let c = db::open_with(&p, Some(DTOKEN)).unwrap();
        assert_scrubbed(&c, rows);
        assert_eq!(backups(dir.path()).len(), 1);
    }
}

#[test]
fn a_fresh_database_is_schema_7_and_accepts_abandoned() {
    let dir = TempDir::new("fresh6");
    let c = db::open_with(&dir.path().join("m.db"), Some(DTOKEN)).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_eq!(db::meta_get(&c, "scrub_cleanup").unwrap(), None, "nothing scrubbed");
    c.execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms, state) VALUES ('codex', 's', 'n', 'start', 1, 5, 'abandoned')", []).unwrap();
    assert!(c.execute("UPDATE delivery SET state='nonsense'", []).is_err(), "the CHECK still holds");
    assert!(backups(dir.path()).is_empty());
}

fn file_bytes(dir: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap())).collect()
}

#[test]
fn a_future_schema_is_refused_with_its_files_unchanged() {
    let dir = TempDir::new("future");
    let p = dir.path().join("m.db");
    {
        let c = db::open(&p).unwrap();
        seed_raw(&c);
        c.execute("UPDATE meta SET v='8' WHERE k='schema_version'", []).unwrap();
    }
    let before = file_bytes(dir.path());
    assert!(hits(dir.path(), "m.db", RAW) > 0 && hits(dir.path(), "m.db", DTOKEN) > 0, "the byte search finds what is there");
    assert!(db::open_with(&p, Some(DTOKEN)).is_err());
    assert!(file_bytes(dir.path()) == before, "no scrub, backup or write");
    assert!(backups(dir.path()).is_empty());
}

#[test]
fn a_reader_blocking_the_cleanup_leaves_the_key_for_the_next_open_or_prune() {
    for by_prune in [false, true] {
        let dir = TempDir::new("blocked");
        let p = dir.path().join("m.db");
        let rows = {
            let c = db::open(&p).unwrap();
            seed_raw(&c)
        };
        let reader = Connection::open(&p).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
        let mut c = db::open_with(&p, Some(DTOKEN)).unwrap();
        assert_eq!(db::meta_get(&c, "scrub_cleanup").unwrap().as_deref(), Some("1"), "the cleanup could not finish");
        drop(reader);
        if by_prune {
            let loaded = membaton::settings::Loaded { settings: Default::default(), errors: vec![], warnings: vec![] };
            policy::prune(&mut c, &loaded, T0, true).unwrap();
        } else {
            drop(c);
            c = db::open_with(&p, Some(DTOKEN)).unwrap();
        }
        assert_scrubbed(&c, rows);
        no_raw_values(dir.path());
    }
}

/// The crash test's child: run only by `a_crash_after_the_scrub_commit_is_finished_by_the_next_open`, which names the
/// database in `CRASH_DB`. It scrubs, then ends the process with no destructor, so the connection is never closed.
#[test]
#[ignore = "the child process of a_crash_after_the_scrub_commit_is_finished_by_the_next_open"]
fn crash_child_ends_after_the_scrub_commit() {
    let Some(p) = std::env::var_os("CRASH_DB") else { return };
    let c = db::open_until_scrub(std::path::Path::new(&p), Some(DTOKEN)).unwrap();
    let ok = db::meta_get(&c, "scrub_cleanup").unwrap().as_deref() == Some("1") && db::meta_get(&c, "schema_version").unwrap().as_deref() == Some("5");
    std::process::exit(if ok { 42 } else { 1 });
}

#[test]
fn a_crash_after_the_scrub_commit_is_finished_by_the_next_open() {
    let dir = TempDir::new("crash");
    let p = dir.path().join("m.db");
    let rows = {
        let c = at_schema(&p, 5);
        seed_raw(&c)
    };
    // a child process commits the scrub and ends at once: no cleanup, no migration, no close
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child_ends_after_the_scrub_commit", "--ignored", "--test-threads=1"])
        .env("CRASH_DB", &p)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(42), "the child committed the scrub and ended without destructors");
    let wal = dir.path().join("m.db-wal");
    assert!(std::fs::metadata(&wal).is_ok_and(|m| m.len() > 0), "the WAL outlived the process");
    assert!(backups(dir.path()).is_empty());
    assert!(hits(dir.path(), "m.db", RAW) > 0, "the raw values wait in the files");
    let c = db::open_with(&p, Some(DTOKEN)).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_scrubbed(&c, rows);
    assert_eq!(backups(dir.path()).len(), 1);
    no_raw_values(dir.path());
}

#[test]
fn two_openers_at_once_scrub_and_migrate_once() {
    let dir = TempDir::new("twice");
    let p = dir.path().join("m.db");
    let rows = {
        let c = at_schema(&p, 5);
        c.execute("INSERT INTO delivery(rowid, host, session_id, nonce, kind, attempt, served_ms) VALUES (40, 'codex', 's', 'n', 'start', 1, 5)", []).unwrap();
        seed_raw(&c)
    };
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|s| {
        let open = || {
            gate.wait();
            db::open_with(&p, Some(DTOKEN)).map(drop)
        };
        let (a, b) = (s.spawn(open), s.spawn(open));
        a.join().unwrap().unwrap();
        b.join().unwrap().unwrap();
    });
    let c = db::open_with(&p, Some(DTOKEN)).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_scrubbed(&c, rows);
    assert_eq!(strings(&c, "SELECT rowid || nonce FROM delivery"), ["40n"]);
    assert_eq!(backups(dir.path()).len(), 1, "one migration, one backup");
    no_raw_values(dir.path());
}

/// Every ledger column with its rowid, as text.
const LEDGER: &str = "SELECT json_array(rowid, host, session_id, nonce, kind, source, attempt, served_ms, due_ms, transcript_path, from_offset,
  from_seq, upto_seq, state, shown, memory_id) FROM delivery ORDER BY rowid";

#[test]
fn schema_6_rebuilds_the_ledger_keeping_rowids_receipts_and_next_seq() {
    let dir = TempDir::new("ledger6");
    let fresh = columns(&db::open(&dir.path().join("fresh.db")).unwrap(), "delivery");
    let p = dir.path().join("m.db");
    let before = {
        let c = at_schema(&p, 5);
        for (rowid, nonce, state) in [(3, "a", "missed"), (50, "b", "delivered")] {
            c.execute(
                "INSERT INTO delivery(rowid, host, session_id, nonce, kind, source, attempt, served_ms, due_ms, transcript_path, from_offset,
                   from_seq, upto_seq, state, shown, memory_id) VALUES (?1, 'claude', 's', ?2, 'start', 'resume', 2, 5, 6, 'C:/t.jsonl', 7, 8, 9, ?3, 1, 11)",
                params![rowid, nonce, state],
            )
            .unwrap();
        }
        c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, served_seq, hook_seq, recv_rowid)
                   VALUES ('claude', 's', 'w', 'p', 'C:/r', 1, 2, 30, 31, 32, 50)", []).unwrap();
        c.execute("UPDATE meta SET v='60' WHERE k='next_seq'", []).unwrap();
        (strings(&c, LEDGER), strings(&c, "SELECT json_array(cursor_seq, served_seq, hook_seq, recv_rowid) FROM session"))
    };
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_eq!((strings(&c, LEDGER), strings(&c, "SELECT json_array(cursor_seq, served_seq, hook_seq, recv_rowid) FROM session")), before);
    assert_eq!(db::meta_get(&c, "next_seq").unwrap().as_deref(), Some("60"), "next_seq never lowered");
    assert_eq!(columns(&c, "delivery"), fresh, "the rebuilt table is the schema's, column for column");
    c.execute("UPDATE delivery SET state='abandoned' WHERE rowid=3", []).unwrap();
    c.execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms) VALUES ('claude', 's', 'c', 'prompt', 1, 5)", []).unwrap();
    let next: i64 = c.query_row("SELECT max(rowid) FROM delivery", [], |r| r.get(0)).unwrap();
    assert_eq!(next, 51, "new rows continue after the kept rowids");
    let b = backups(dir.path());
    assert_eq!(b.len(), 1);
    assert!(b[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v5-"), "{b:?}");
}

#[test]
fn a_failed_migration_rolls_back_and_keeps_the_committed_scrub() {
    let dir = TempDir::new("failed6");
    let p = dir.path().join("m.db");
    let rows = {
        let c = at_schema(&p, 5);
        c.execute("INSERT INTO delivery(rowid, host, session_id, nonce, kind, attempt, served_ms) VALUES (9, 'codex', 's', 'n', 'start', 1, 5)", []).unwrap();
        // the rebuild's first statement fails
        c.execute_batch("CREATE TABLE delivery_6(x);").unwrap();
        seed_raw(&c)
    };
    assert!(db::open_with(&p, Some(DTOKEN)).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("5"), "rolled back");
        assert_eq!(strings(&c, "SELECT rowid || nonce FROM delivery"), ["9n"]);
        assert!(c.execute("UPDATE delivery SET state='abandoned'", []).is_err(), "the schema 5 ledger");
        assert_scrubbed(&c, rows);
        c.execute_batch("DROP TABLE delivery_6;").unwrap();
    }
    let c = db::open_with(&p, Some(DTOKEN)).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_eq!(strings(&c, "SELECT rowid || nonce FROM delivery"), ["9n"]);
}

// ---- 0018 P1: schema 7 ----

/// What each \`session\` column of schema 7 is, in order: name, declared type, NOT NULL, default.
const SESSION_7_SHAPE: [(&str, &str, i64, Option<&str>); 21] = [
    ("summary_item", "INTEGER", 1, Some("0")),
    ("summary_record_sha", "TEXT", 0, None),
    ("summary_more", "INTEGER", 1, Some("0")),
    ("retry_reason", "TEXT", 0, None),
    ("block_len", "INTEGER", 0, None),
    ("block_parser", "INTEGER", 0, None),
    ("fault_end_offset", "INTEGER", 0, None),
    ("fault_end_item", "INTEGER", 0, None),
    ("fault_prefix", "INTEGER", 0, None),
    ("fault_backend", "TEXT", 0, None),
    ("fault_phase", "TEXT", 0, None),
    ("hold_reason", "TEXT", 0, None),
    ("hold_record_sha", "TEXT", 0, None),
    ("hold_settings_sha", "TEXT", 0, None),
    ("open_call_ms", "INTEGER", 0, None),
    ("wait_id", "INTEGER", 0, None),
    ("wait_reason", "TEXT", 0, None),
    ("wait_day", "INTEGER", 0, None),
    ("wait_issued_day", "INTEGER", 0, None),
    ("wait_ack_id", "INTEGER", 0, None),
    ("wait_ack_day", "INTEGER", 0, None),
];

fn index_sql(c: &Connection) -> Vec<(String, String)> {
    let mut st = c.prepare("SELECT name, sql FROM sqlite_master WHERE type='index' AND sql IS NOT NULL ORDER BY name").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

fn plan(c: &Connection, sql: &str) -> String {
    let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    st.query_map([], |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join(" | ")
}

#[test]
fn a_fresh_database_has_the_schema_7_columns_and_indexes() {
    let dir = TempDir::new("fresh7");
    let c = db::open(&dir.path().join("m.db")).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    let cols = columns(&c, "session");
    let tail: Vec<_> = cols[cols.len() - SESSION_7.len()..].iter().map(|c| (c.0.as_str(), c.1.as_str(), c.2, c.3.as_deref())).collect();
    assert_eq!(tail, SESSION_7_SHAPE, "the new columns, after recv_rowid, in order");
    assert_eq!(SESSION_7.to_vec(), SESSION_7_SHAPE.iter().map(|c| c.0).collect::<Vec<_>>());
    assert_eq!(cols[cols.len() - SESSION_7.len() - 1].0, "recv_rowid");
    // the other tables are untouched by schema 7
    assert_eq!(columns(&c, "summary_log").len(), 10);
    assert_eq!(columns(&c, "delivery").last().map(|c| c.0.as_str()), Some("memory_id"));
    let idx: BTreeSet<String> = index_sql(&c).into_iter().map(|i| i.0).collect();
    for i in INDEXES_7 {
        assert!(idx.contains(i), "index {i}");
    }
    // a new session row starts with nothing in progress
    c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex','s','w','p','x',0,0,0,0)", []).unwrap();
    let row: Vec<Option<rusqlite::types::Value>> = {
        let list = SESSION_7.join(", ");
        let mut st = c.prepare(&format!("SELECT {list} FROM session")).unwrap();
        st.query_row([], |r| (0..SESSION_7.len()).map(|i| r.get(i)).collect()).unwrap()
    };
    let want: Vec<_> = SESSION_7_SHAPE.iter().map(|c| c.3.map(|_| rusqlite::types::Value::Integer(0))).collect();
    assert_eq!(row, want);
    assert!(backups(dir.path()).is_empty());
}

/// A schema 6 database with the rows a busy install holds: sessions in every state of progress, receipts, memory.
fn seed_6(c: &Connection) {
    c.execute_batch(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, served_seq, hook_seq, transcript_path,
           summary_offset, pending_ms, retry_ms, fails, stop_seq, turn_open, stop_worktree, stop_branch, stop_head, handoff, start_served, recv_rowid)
         VALUES ('claude','a','w','p','C:/r',1,2,3,4,5,'C:/t/a.jsonl',123456,77,88,4,9,1,'w','main','abc',1,1,50),
                ('codex','b','w','p','C:/r',6,7,8,9,10,NULL,NULL,NULL,NULL,0,0,0,NULL,NULL,NULL,0,0,NULL);
         INSERT INTO delivery(rowid, host, session_id, nonce, kind, attempt, served_ms, state, shown, memory_id) VALUES (50,'claude','a','n1','start',1,5,'delivered',1,1);
         INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms) VALUES (10,'claude','a','codex','m','written',5,6,7,8);
         UPDATE meta SET v='60' WHERE k='next_seq';",
    )
    .unwrap();
    insert_decision(c, "p", 1, "t", "kept title", "kept body", i64::MAX);
}

#[test]
fn schema_6_migrates_to_7_once_keeping_every_row_offset_and_receipt() {
    let dir = TempDir::new("m7");
    let fresh = db::open(&dir.path().join("fresh.db")).unwrap();
    let p = dir.path().join("m.db");
    let before = {
        let c = at_schema(&p, 6);
        seed_6(&c);
        let sel = "SELECT json_array(host, session_id, worktree_id, project_id, cwd, host_pid, host_ctime, started_ms, last_seen_ms, cursor_seq, served_seq, hook_seq,
            transcript_path, summary_offset, pending_ms, retry_ms, fails, stop_seq, turn_open, stop_worktree, stop_branch, stop_head, handoff, start_served, recv_rowid)
            FROM session ORDER BY session_id";
        (strings(&c, sel), strings(&c, LEDGER), strings(&c, "SELECT json_array(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms) FROM summary_log"), sel)
    };
    assert!(backups(dir.path()).is_empty());
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_eq!(strings(&c, before.3), before.0, "sessions: pending, retry and the summary offsets are untouched");
    assert_eq!(strings(&c, LEDGER), before.1, "receipt numbers and states");
    assert_eq!(strings(&c, "SELECT json_array(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms) FROM summary_log"), before.2);
    assert_eq!(db::meta_get(&c, "next_seq").unwrap().as_deref(), Some("60"), "next_seq is not touched");
    assert_eq!(columns(&c, "session"), columns(&fresh, "session"), "the migrated table is the schema's, column for column");
    assert_eq!(index_sql(&c), index_sql(&fresh), "the same indexes, definition for definition");
    // existing sessions have nothing in progress: item 0, no digest, no flag, no fault, no hold, no episode
    let now: Vec<String> = strings(&c, &format!("SELECT json_array({}) FROM session ORDER BY session_id", SESSION_7.join(", ")));
    let none = format!("[{}]", SESSION_7_SHAPE.iter().map(|c| if c.3.is_some() { "0" } else { "null" }).collect::<Vec<_>>().join(","));
    assert_eq!(now, [none.clone(), none]);
    let title: String = c.query_row("SELECT title FROM memory", [], |r| r.get(0)).unwrap();
    assert_eq!(title, "kept title");
    drop(c);
    // one backup, holding the schema 6 database as it was
    let b = backups(dir.path());
    assert_eq!(b.len(), 1, "{b:?}");
    assert!(b[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v6-"), "{b:?}");
    let old = Connection::open(&b[0]).unwrap();
    assert_eq!(db::meta_get(&old, "schema_version").unwrap().as_deref(), Some("6"));
    assert_eq!(columns(&old, "session").len(), columns(&fresh, "session").len() - SESSION_7.len());
    assert_eq!(strings(&old, before.3), before.0);
    drop(old);
    // idempotent: reopening migrates and backs up nothing, and keeps working values
    let c = db::open(&p).unwrap();
    c.execute("UPDATE session SET summary_item=3, summary_more=1, wait_id=9 WHERE session_id='a'", []).unwrap();
    drop(c);
    let c = db::open(&p).unwrap();
    assert_eq!(strings(&c, "SELECT json_array(summary_item, summary_more, wait_id) FROM session WHERE session_id='a'"), ["[3,1,9]"]);
    assert_eq!(backups(dir.path()).len(), 1, "no second backup");
}

#[test]
fn schema_7_indexes_serve_the_live_reads_they_are_for() {
    let dir = TempDir::new("idx7");
    let c = db::open(&dir.path().join("m.db")).unwrap();
    let live = "kind='checkpoint' AND state='active' AND expires_ms > 5";
    for (index, sql) in [
        ("memory_ckpt_worktree", format!("SELECT id FROM memory INDEXED BY memory_ckpt_worktree WHERE project_id='p' AND worktree_id='w' AND {live} ORDER BY seq DESC LIMIT 5")),
        ("memory_ckpt_branch", format!("SELECT id FROM memory INDEXED BY memory_ckpt_branch WHERE project_id='p' AND worktree_id='w' AND branch='main' AND {live} ORDER BY seq DESC LIMIT 5")),
        ("memory_ckpt_session", format!("SELECT id FROM memory INDEXED BY memory_ckpt_session WHERE project_id='p' AND worktree_id='w' AND host='claude' AND session_id='s' AND {live} ORDER BY seq DESC LIMIT 5")),
        ("memory_dec_trust", "SELECT id FROM memory INDEXED BY memory_dec_trust WHERE project_id='p' AND kind='decision' AND state='active' AND trust='agent' AND expires_ms > 5 ORDER BY verified_ms DESC, seq DESC LIMIT 5".into()),
        ("memory_delta", "SELECT id FROM memory INDEXED BY memory_delta WHERE project_id='p' AND state='active' AND expires_ms > 5 AND seq > 1 AND seq <= 9 AND NOT (host='h' AND session_id IS 's') AND (kind='decision' OR worktree_id='w') ORDER BY seq LIMIT 3".into()),
    ] {
        // INDEXED BY refuses to prepare when the partial predicate does not cover the query
        let p = plan(&c, &sql);
        assert!(p.contains(index), "{index}: {p}");
        assert!(!p.contains("TEMP B-TREE"), "{index} serves the order without a sort: {p}");
    }
    // the prompt delta's count of a long range reads index entries only (a covering index), never the rows and their bodies
    let cnt = plan(&c, "SELECT count(*) FROM memory INDEXED BY memory_delta WHERE project_id='p' AND state='active' AND expires_ms > 5 AND (seq > 1 AND seq <= 9 AND NOT (host='h' AND session_id IS 's') AND (kind='decision' OR worktree_id='w'))");
    assert!(cnt.contains("COVERING INDEX memory_delta"), "{cnt}");
    // the daily and hourly counts of the summarizer
    let day = plan(&c, "SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL AND at_ms >= 1 AND at_ms < 2");
    assert!(day.contains("summary_log_at"), "{day}");
    let hour = plan(&c, "SELECT count(*) FROM summary_log WHERE host='claude' AND session_id='s' AND latency_ms IS NOT NULL AND at_ms >= 3");
    assert!(hour.contains("summary_log_session"), "{hour}");
    // the receipt queries ride the ledger's primary key: no schema 7 index is needed
    let rcpt = plan(&c, "SELECT nonce FROM delivery WHERE host='claude' AND session_id='s' AND state='lost' AND shown=0 ORDER BY served_ms, rowid");
    assert!(rcpt.contains("PRIMARY KEY") || rcpt.contains("autoindex"), "{rcpt}");
}

#[test]
fn a_failed_schema_7_migration_rolls_back_whole_and_a_retry_succeeds() {
    let dir = TempDir::new("fail7");
    let p = dir.path().join("m.db");
    let (rows, ledger) = {
        let c = at_schema(&p, 6);
        seed_6(&c);
        // the last index statement fails after every column was added
        c.execute_batch("CREATE TABLE memory_dec_trust(x);").unwrap();
        (strings(&c, "SELECT json_array(session_id, summary_offset, pending_ms, retry_ms, fails, recv_rowid) FROM session ORDER BY session_id"), strings(&c, LEDGER))
    };
    assert!(db::open(&p).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("6"), "rolled back");
        let names: Vec<String> = columns(&c, "session").into_iter().map(|c| c.0).collect();
        assert!(SESSION_7.iter().all(|n| !names.iter().any(|x| x == n)), "no column of the failed migration remains: {names:?}");
        assert!(index_sql(&c).iter().all(|i| !INDEXES_7.contains(&i.0.as_str())), "no index remains");
        assert_eq!(strings(&c, "SELECT json_array(session_id, summary_offset, pending_ms, retry_ms, fails, recv_rowid) FROM session ORDER BY session_id"), rows);
        assert_eq!(strings(&c, LEDGER), ledger);
        c.execute_batch("DROP TABLE memory_dec_trust;").unwrap();
    }
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_eq!(strings(&c, "SELECT json_array(session_id, summary_offset, pending_ms, retry_ms, fails, recv_rowid) FROM session ORDER BY session_id"), rows);
    assert_eq!(strings(&c, LEDGER), ledger);
    assert!(backups(dir.path()).len() <= 2, "one backup per attempt at most");
}

#[test]
fn many_openers_of_a_schema_6_database_migrate_to_7_once() {
    let dir = TempDir::new("race7");
    let p = dir.path().join("m.db");
    {
        let c = at_schema(&p, 6);
        seed_6(&c);
    }
    let gate = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    gate.wait();
                    db::open(&p).map(drop)
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
    });
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"));
    assert_eq!(strings(&c, "SELECT json_array(session_id, summary_offset, recv_rowid, summary_item) FROM session ORDER BY session_id"), [r#"["a",123456,50,0]"#, r#"["b",null,null,0]"#]);
    assert_eq!(strings(&c, "SELECT rowid || nonce FROM delivery"), ["50n1"]);
    assert_eq!(backups(dir.path()).len(), 1, "one migration, one backup: a loser removes the backup it made");
}

#[test]
fn a_schema_newer_than_7_is_refused_untouched_and_the_backup_is_the_way_back() {
    let dir = TempDir::new("newer7");
    let p = dir.path().join("m.db");
    {
        let c = db::open(&p).unwrap();
        c.execute("UPDATE meta SET v='8' WHERE k='schema_version'", []).unwrap();
    }
    let before = file_bytes(dir.path());
    assert!(db::open(&p).is_err());
    assert!(file_bytes(dir.path()) == before, "no write, no backup");
    assert!(backups(dir.path()).is_empty());
}
