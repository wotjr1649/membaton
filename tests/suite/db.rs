use crate::common;
use common::*;
use membaton::db;
use rusqlite::{Connection, named_params, params};
use std::collections::{BTreeSet, HashMap};

/// The columns schema 13 drops again (the task objects of schema 9 and the receipt cursor of schema 5): a snapshot taken before the migration leaves them out.
const GONE_13: [&str; 8] = ["task_id", "task_epoch", "recheck_host", "recheck_session", "recheck_epoch", "recv_rowid", "touched_ms", "head_expires_ms"];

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
fn fresh_pages_are_compact_and_survive_reopen() {
    let dir = TempDir::new("compact");
    let p = dir.path().join("m.db");
    for _ in 0..2 {
        let c = db::open(&p).unwrap();
        assert_eq!(pragma(&c, "page_size"), "2048");
        assert_eq!(pragma(&c, "integrity_check"), "ok");
    }
}

#[test]
fn two_creators_share_the_compact_layout() {
    let dir = TempDir::new("compact-race");
    let p = dir.path().join("m.db");
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|s| {
        let open = || {
            gate.wait();
            let c = db::open(&p).unwrap();
            assert_eq!(pragma(&c, "page_size"), "2048");
        };
        s.spawn(open);
        s.spawn(open);
    });
    assert_eq!(pragma(&db::open(&p).unwrap(), "integrity_check"), "ok");
}

/// 0070: SQLite counts its memory under one lock for the whole process, on which connections wait for each other, and nothing here reads the counts.
#[test]
fn sqlite_is_built_without_its_memory_statistics() {
    let dir = TempDir::new("memstatus");
    let c = db::open(&dir.path().join("m.db")).unwrap();
    let off: bool = c.query_row("SELECT sqlite_compileoption_used('DEFAULT_MEMSTATUS=0')", [], |r| r.get(0)).unwrap();
    assert!(off, "LIBSQLITE3_FLAGS of .cargo/config.toml did not reach the build of SQLite; is the variable set in this environment?");
}

#[test]
fn open_sets_pragmas_schema_and_meta() {
    let dir = TempDir::new("db");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    assert_eq!(pragma(&c, "journal_mode"), "wal");
    assert_eq!(pragma(&c, "synchronous"), "1"); // NORMAL
    assert_eq!(pragma(&c, "secure_delete"), "1");
    assert_eq!(pragma(&c, "busy_timeout"), "5000");
    assert_eq!(pragma(&c, "foreign_keys"), "1");
    assert_eq!(pragma(&c, "cache_size"), "-32768"); // 32 MB
    for t in ["meta", "scope", "session", "memory", "memory_source", "tombstone", "metrics", "summary_log", "delivery", "memory_fts"] {
        let n: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE name=?1", [t], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "table {t}");
    }
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(columns(&c, "memory").last().map(|c| c.0.as_str()), Some("source_ms"), "schema 15's columns come last: schema 9's task_id went with the task objects");
    assert_eq!(columns(&c, "session").last().map(|c| c.0.as_str()), Some("chose_seq"), "schema 19's columns come last");
    assert_eq!(columns(&c, "session").iter().rev().nth(2).map(|c| c.0.as_str()), Some("work_id"), "schema 16's column comes before them");
    assert_eq!(columns(&c, "session").iter().rev().nth(6).map(|c| c.0.as_str()), Some("legacy"), "schema 11's column comes before schema 13's three");
    for i in ["memory_source_by_source", "memory_source_by_topic"] {
        let n: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND name=?1", [i], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "index {i}");
    }
    assert_eq!(columns(&c, "delivery").last().map(|c| c.0.as_str()), Some("doc_rev"), "schema 13's ledger column is last");
    assert_eq!(columns(&c, "delivery").iter().rev().nth(1).map(|c| c.0.as_str()), Some("memory_id"), "schema 9's task_id is dropped again: memory_id is before doc_rev");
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
        let c = db::open_at_20(&p, None).unwrap();
        insert_decision(&c, "p", 1, "t", "title", "body", 100);
    }
    let c = db::open_at_20(&p, None).unwrap();
    let n: i64 = c.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    assert_eq!(pragma(&c, "foreign_keys"), "1");
}

#[test]
fn constraints_follow_the_spec() {
    let dir = TempDir::new("db");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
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
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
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
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    let id = insert_decision(&c, "p", 1, "t", "a", "b", 100);
    c.execute("INSERT INTO memory_source(memory_id, source_id, source_title) VALUES (?1, 999, 'gone')", [id]).unwrap();
    c.execute("DELETE FROM memory WHERE id=?1", [id]).unwrap();
    let n: i64 = c.query_row("SELECT count(*) FROM memory_source", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn reindex_runs_when_tokenizer_version_changes() {
    let dir = TempDir::new("db");
    let mut c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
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
    let fresh = columns(&db::open_at_20(&dir.path().join("fresh.db"), None).unwrap(), "session");
    let p = dir.path().join("m.db");
    {
        // a schema 1 database: schema 4 differs only in the session table, summary_log and delivery
        Connection::open(&p).unwrap().execute_batch("PRAGMA page_size=4096; VACUUM;").unwrap();
        let c = db::open_at_20(&p, None).unwrap();
        assert_eq!(pragma(&c, "page_size"), "4096");
        add_task_objects(&c);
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
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"), "1 to 2 to 3 to 4 to 5 to 6 to 7 to 8 in one migration");
    assert_eq!(columns(&c, "delivery"), columns(&db::open_at_20(&dir.path().join("fresh.db"), None).unwrap(), "delivery"), "the chain ends with the schema's ledger");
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
    assert!(columns(&c, "summary_log").iter().map(|c| c.0.as_str()).eq(["at_ms", "host", "session_id", "backend", "model", "outcome", "in_chars", "in_tokens", "out_tokens", "latency_ms", "prompt_sha", "dropped_turns", "items_stored", "items_corrected", "items_unchanged", "items_refused", "reasoning_tokens", "cached_tokens", "written_tokens"]));
    // a row inserted after the migration gets summary_offset 0
    c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex','new','w','p','x',0,0,0,0)", []).unwrap();
    let off: Option<i64> = c.query_row("SELECT summary_offset FROM session WHERE session_id='new'", [], |r| r.get(0)).unwrap();
    assert_eq!(off, Some(0));
    assert_eq!(pragma(&c, "page_size"), "4096");
    drop(c);
    // one backup, holding the schema 1 database as it was
    let b = backups(dir.path());
    assert_eq!(b.len(), 1, "{b:?}");
    let old = Connection::open(&b[0]).unwrap();
    assert_eq!(pragma(&old, "page_size"), "4096");
    assert_eq!(db::meta_get(&old, "schema_version").unwrap().as_deref(), Some("1"));
    let nudged: i64 = old.query_row("SELECT nudged FROM session WHERE session_id='a'", [], |r| r.get(0)).unwrap();
    assert_eq!(nudged, 1);
    drop(old);
    // reopening migrates nothing and backs up nothing again; an unknown version is refused
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(backups(dir.path()).len(), 1);
    c.execute("UPDATE meta SET v='22' WHERE k='schema_version'", []).unwrap();
    drop(c);
    assert!(db::open(&p).is_err());
}

#[test]
fn schema_3_migrates_to_4_after_one_backup_and_old_ledger_rows_keep_null() {
    let dir = TempDir::new("db");
    let fresh = columns(&db::open_at_20(&dir.path().join("fresh.db"), None).unwrap(), "delivery");
    let p = dir.path().join("m.db");
    {
        let c = db::open_at_20(&p, None).unwrap();
        add_task_objects(&c);
        to_schema_4(&c);
        c.execute_batch("ALTER TABLE delivery DROP COLUMN memory_id; UPDATE meta SET v='3' WHERE k='schema_version';").unwrap();
        c.execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms) VALUES ('codex', 's', 'n', 'start', 1, 5)", []).unwrap();
    }
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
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
    drop(db::open_at_20(&p, None).unwrap());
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
    let c = db::open_at_20(p, None).unwrap();
    add_task_objects(&c);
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
    let mut st = c.prepare(&format!("{} SELECT id FROM down", DESCENDANTS)).unwrap();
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
    db::trim_missing_sources(&c).unwrap();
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
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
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
    assert!(db::open_at_20(&p, None).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("4"));
        assert_eq!(source_rows(&c), old, "every source row back");
        assert!(columns(&c, "memory").iter().all(|c| c.0 != "retired_ms"));
        let idx: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE name LIKE 'memory_source_by_%'", [], |r| r.get(0)).unwrap();
        assert_eq!(idx, 0);
        c.execute_batch("ALTER TABLE session DROP COLUMN recv_rowid;").unwrap();
    }
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(held(&c, id["D"]), [id["C"]]);
}

#[test]
fn schema_5_raises_next_seq_above_every_ledger_rowid_and_never_lowers_it() {
    for (top, next, want) in [(50, 10, "51"), (5, 10, "10")] {
        let dir = TempDir::new("db");
        let p = dir.path().join("m.db");
        {
            let c = db::open_at_20(&p, None).unwrap();
            add_task_objects(&c);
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
        let c = db::open_at_20(&p, None).unwrap();
        assert_eq!(db::meta_get(&c, "next_seq").unwrap().as_deref(), Some(want), "ledger top {top}, next_seq {next}");
        assert_eq!(strings(&c, "SELECT rowid || nonce FROM delivery ORDER BY rowid"), ["3a".to_string(), format!("{top}b")], "rowids kept");
        assert_eq!(membaton::policy::next_seq(&c).unwrap(), want.parse::<i64>().unwrap());
    }
}

#[test]
fn the_descendant_query_searches_the_reverse_index() {
    let dir = TempDir::new("db");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {} SELECT id FROM down", DESCENDANTS)).unwrap();
    let plan: Vec<String> = st.query_map(named_params! {":ids": "[1,2]", ":topic": "auth"}, |r| r.get(3)).unwrap().map(Result::unwrap).collect();
    let plan = plan.join("\n");
    assert!(plan.contains("memory_source_by_source"), "{plan}");
    assert!(!plan.contains("SCAN memory_source"), "{plan}");
    println!("{plan}");
}

fn down_raw(c: &Connection, ids: &str, topic: Option<&str>) -> Vec<i64> {
    let mut st = c.prepare(&format!("{} SELECT id FROM down ORDER BY id", DESCENDANTS)).unwrap();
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
    let c = db::open_at_20(&p, None).unwrap();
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
    let c = db::open_at_20(&dir.path().join("g.db"), None).unwrap();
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

#[test]
fn the_standing_index_holds_only_standing_decisions_and_ordinary_decisions_keep_their_order() {
    let dir = TempDir::new("stand");
    let c = db::open_at_20(&dir.path().join("s.db"), None).unwrap();
    let now = 100;
    // standing and ordinary decisions in mixed trust, verification time and state, in two projects, some expired or retired
    for i in 0..60i64 {
        let project = if i % 5 == 0 { "q" } else { "p" };
        let id = insert_decision(&c, project, i + 1, &format!("t{i}"), "title", "body", if i % 11 == 0 { 50 } else { 1_000 });
        c.execute(
            "UPDATE memory SET standing = ?2, verified_ms = ?3, trust = ?4, state = ?5 WHERE id = ?1",
            params![id, i % 3 == 0, (i * 7) % 13, if i % 2 == 0 { "agent" } else { "user" }, if i % 17 == 0 { "superseded" } else { "active" }],
        )
        .unwrap();
    }
    for refreshed in [false, true] {
        if refreshed {
            db::refresh_stats(&c).unwrap();
        }
        let ids = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> Vec<i64> { c.prepare(sql).unwrap().query_map(args, |r| r.get(0)).unwrap().map(Result::unwrap).collect() };
        let want = ids("SELECT id FROM memory NOT INDEXED WHERE project_id = 'p' AND standing = 1 AND kind = 'decision' AND state = 'active' AND expires_ms > ?1 ORDER BY verified_ms DESC, seq DESC", &[&now]);
        assert!(want.len() > 5);
        assert_eq!(ids(policy::STANDING_IDS_SQL.replace("m.seq", "m.id").as_str(), &[&"p", &now]), want, "refreshed {refreshed}: the standing order");
        // the admission's live count: the same predicate as a plain scan counts, and its plan is a search of the partial index, before and after ANALYZE
        let counted: i64 = c.query_row(policy::STANDING_LIVE_SQL, ["p"], |r| r.get(0)).unwrap();
        let reference: i64 = c.query_row("SELECT count(*) FROM memory NOT INDEXED WHERE project_id = 'p' AND kind = 'decision' AND state = 'active' AND standing = 1", [], |r| r.get(0)).unwrap();
        assert!(reference > 5 && counted == reference, "refreshed {refreshed}: the live standing count {counted} against {reference}");
        let live_plan = plan(&c, &policy::STANDING_LIVE_SQL.replace("?1", "'p'"));
        assert!(live_plan.contains("standing_order (project_id=?)") && !live_plan.contains("memory_live") && !live_plan.contains("SCAN"), "refreshed {refreshed}: {live_plan}");
        let plan = plan(&c, &policy::STANDING_IDS_SQL.replace("?1", "'p'").replace("?2", "100"));
        assert!(plan.contains("standing_order") && !plan.contains("TEMP B-TREE"), "{plan}");
        // the ordinary decisions of a trust, newest verification first: their own index and order, untouched by the standing one
        let sql = "SELECT id FROM memory INDEXED BY memory_dec_trust WHERE project_id = 'p' AND kind = 'decision' AND state = 'active' AND trust = 'agent' AND expires_ms > 100 ORDER BY verified_ms DESC, seq DESC";
        let want = ids("SELECT id FROM memory NOT INDEXED WHERE project_id = 'p' AND kind = 'decision' AND state = 'active' AND trust = 'agent' AND expires_ms > 100 ORDER BY verified_ms DESC, seq DESC", &[]);
        assert_eq!(ids(sql, &[]), want, "refreshed {refreshed}: the ordinary decisions");
        assert!(!self::plan(&c, sql).contains("TEMP B-TREE"));
    }
}

/// The source check as it was before P8d4 (the join in the table-first order), kept here to compare verdicts.
const OLD_FORGOTTEN_ANCESTOR: &str = " SELECT EXISTS(SELECT 1 FROM up JOIN memory a ON a.id = up.id WHERE a.state = 'forgotten' AND a.forget_root_id IS NOT NULL)";

#[test]
fn the_source_check_judges_every_row_as_before_and_looks_each_ancestor_up_by_key() {
    let dir = TempDir::new("elig");
    let c = db::open_at_20(&dir.path().join("e.db"), None).unwrap();
    // S0 <- F (forgotten, root) <- U (superseded) <- V (evicted, no root) <- Z; the diamond W <- L1, L2 <- Y <- Y2; N has no ancestor at all;
    // M stands on an ancestor that no longer exists; R <- Q where R was restored (active again) after its forget
    let mut n = 100;
    let mut node = |title: &str| {
        n += 1;
        cp4(&c, n, title, &[])
    };
    let [s0, f, u, v, z, w, l1, l2, y, y2, none, m, r, q] = ["S0", "F", "U", "V", "Z", "W", "L1", "L2", "Y", "Y2", "N", "M", "R", "Q"].map(&mut node);
    for (x, s) in [(f, s0), (u, f), (v, u), (z, v), (l1, w), (l2, w), (y, l1), (y, l2), (y2, y), (q, r)] {
        c.execute("INSERT INTO memory_source SELECT ?1, id, topic_key, title FROM memory WHERE id=?2", [x, s]).unwrap();
    }
    c.execute("INSERT INTO memory_source(memory_id, source_id, source_topic, source_title) VALUES (?1, 987654, NULL, 'gone')", [m]).unwrap();
    c.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=id WHERE id=?1", [f]).unwrap();
    c.execute("UPDATE memory SET state='superseded' WHERE id=?1", [u]).unwrap();
    c.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=NULL WHERE id=?1", [v]).unwrap();
    let old = |id: i64| -> bool {
        c.query_row(&format!("{}{OLD_FORGOTTEN_ANCESTOR}", db::ANCESTORS), rusqlite::named_params! {":id": id}, |r| r.get::<_, bool>(0)).unwrap()
    };
    for id in [s0, f, u, v, z, w, l1, l2, y, y2, none, m, r, q] {
        let state: String = c.query_row("SELECT state FROM memory WHERE id = ?1", [id], |r| r.get(0)).unwrap();
        let expected = matches!(state.as_str(), "active" | "superseded") && !old(id);
        assert_eq!(db::eligible_source(&c, "p", id).unwrap().is_some(), expected, "row {id} ({state})");
    }
    // the rows that matter: behind a forgotten root nothing stands (even after a limit eviction below it); no ancestor, a missing one,
    // a limit eviction alone and an unrelated chain are sources
    let ok = |id: i64| db::eligible_source(&c, "p", id).unwrap().is_some();
    assert!(!ok(u) && !ok(z), "behind the forgotten root");
    assert!(ok(s0) && ok(none) && ok(m) && ok(w) && ok(y2) && ok(q), "no ancestor, a missing one, the diamond, an unrelated chain");
    // the plan: the recursive ancestors first, each looked up by the primary key; the memory table is never scanned for forgotten rows
    let plan = plan(&c, &db::forgotten_ancestor_sql().replace(":id", "5"));
    assert!(plan.contains("SEARCH a USING INTEGER PRIMARY KEY") && !plan.contains("SCAN a"), "{plan}");
}

// ---- 0014 P2: the event_id scrub at open and schema 6 ----

use membaton::policy::{self, event_key, is_event_key};

const DTOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// A synthetic secret of a known prefix that the key redaction finds without the token.
const SYNTH: &str = "ghp_0123456789abcdefghijklmnopqrstuvwxyzAB";
/// A valid event id that starts like a digest.
const LOOKALIKE: &str = "sha256:abababababababababababababababababababab";
const RAW: &str = "evt-raw-1";

/// A database at `p` turned back into schema `n` (1 to 11) from a fresh one (0023: schema 12 drops columns, which `to_schema_11` adds again).
fn at_schema(p: &std::path::Path, n: u8) -> Connection {
    let c = db::open_at_20(p, None).unwrap();
    // the objects schema 13 dropped come back first: the chain below drops what an older schema added from them, and the migration drops them again
    add_task_objects(&c);
    match n {
        11 => to_schema_11(&c),
        10 => to_schema_10(&c),
        9 => to_schema_9(&c),
        8 => to_schema_8(&c),
        7 => to_schema_7(&c),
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
    for n in 1..=7u8 {
        let dir = TempDir::new("scrub");
        let p = dir.path().join("m.db");
        let rows = {
            let c = at_schema(&p, n);
            seed_raw(&c)
        };
        let mut c = db::open_at_20(&p, Some(DTOKEN)).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"), "schema {n}");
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
        let c = db::open_at_20(&p, Some(DTOKEN)).unwrap();
        assert_scrubbed(&c, rows);
        assert_eq!(backups(dir.path()).len(), 1);
    }
}

#[test]
fn a_fresh_database_is_schema_12_and_accepts_abandoned() {
    let dir = TempDir::new("fresh6");
    let c = db::open_at_20(&dir.path().join("m.db"), Some(DTOKEN)).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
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
        c.execute("UPDATE meta SET v='22' WHERE k='schema_version'", []).unwrap();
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
            let c = db::open_at_20(&p, None).unwrap();
            seed_raw(&c)
        };
        let reader = Connection::open(&p).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
        let mut c = db::open_at_20(&p, Some(DTOKEN)).unwrap();
        assert_eq!(db::meta_get(&c, "scrub_cleanup").unwrap().as_deref(), Some("1"), "the cleanup could not finish");
        drop(reader);
        if by_prune {
            let loaded = membaton::settings::Loaded { settings: Default::default(), errors: vec![], warnings: vec![] };
            policy::prune(&mut c, &loaded, T0, true).unwrap();
        } else {
            drop(c);
            c = db::open_at_20(&p, Some(DTOKEN)).unwrap();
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
    let name = common::libtest_name(module_path!(), "crash_child_ends_after_the_scrub_commit");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name.as_str(), "--ignored", "--test-threads=1"])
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
    let c = db::open_at_20(&p, Some(DTOKEN)).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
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
            db::open_at_20(&p, Some(DTOKEN)).map(drop)
        };
        let (a, b) = (s.spawn(open), s.spawn(open));
        a.join().unwrap().unwrap();
        b.join().unwrap().unwrap();
    });
    let c = db::open_at_20(&p, Some(DTOKEN)).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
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
    let fresh = columns(&db::open_at_20(&dir.path().join("fresh.db"), None).unwrap(), "delivery");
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
        (strings(&c, LEDGER), strings(&c, "SELECT json_array(cursor_seq, served_seq, hook_seq) FROM session"))
    };
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!((strings(&c, LEDGER), strings(&c, "SELECT json_array(cursor_seq, served_seq, hook_seq) FROM session")), before);
    assert!(columns(&c, "session").iter().all(|c| c.0 != "recv_rowid"), "the receipt cursor of the retired task control is dropped by schema 13");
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
    assert!(db::open_at_20(&p, Some(DTOKEN)).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("5"), "rolled back");
        assert_eq!(strings(&c, "SELECT rowid || nonce FROM delivery"), ["9n"]);
        assert!(c.execute("UPDATE delivery SET state='abandoned'", []).is_err(), "the schema 5 ledger");
        assert_scrubbed(&c, rows);
        c.execute_batch("DROP TABLE delivery_6;").unwrap();
    }
    let c = db::open_at_20(&p, Some(DTOKEN)).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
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
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    let cols = columns(&c, "session");
    let cols = &cols[..cols.len() - 3 - 3 - 1 - 2]; // schema 8's standing_promotions, schema 11's turn_gen and legacy, schema 13's three, schema 16's work_id and schema 19's two come after (schema 9's columns and recv_rowid are dropped again)
    // schema 12 dropped thirteen of them (0023): the others keep their order
    let kept: Vec<_> = SESSION_7_SHAPE.iter().filter(|c| !DROPPED_12.iter().any(|d| d.0 == c.0)).cloned().collect();
    let tail: Vec<_> = cols[cols.len() - kept.len()..].iter().map(|c| (c.0.as_str(), c.1.as_str(), c.2, c.3.as_deref())).collect();
    assert_eq!(tail, kept, "the kept columns, after start_served (recv_rowid is dropped), in order");
    assert_eq!(SESSION_7.to_vec(), SESSION_7_SHAPE.iter().map(|c| c.0).collect::<Vec<_>>());
    assert_eq!(cols[cols.len() - kept.len() - 1].0, "start_served");
    assert!(cols.iter().all(|c| c.0 != "recv_rowid"), "schema 13 drops the receipt cursor of the retired task control");
    // the other tables are untouched by schema 7 (then come schema 10's `prompt_sha`, schema 11's `dropped_turns`, schema 15's four counts and schema 20's three)
    assert_eq!(columns(&c, "summary_log").len(), 19);
    assert_eq!(columns(&c, "delivery").iter().rev().nth(1).map(|c| c.0.as_str()), Some("memory_id"), "memory_id is followed by schema 13's doc_rev alone");
    let idx: BTreeSet<String> = index_sql(&c).into_iter().map(|i| i.0).collect();
    for i in INDEXES_7.into_iter().filter(|i| !["summary_log_session", "memory_ckpt_worktree", "memory_ckpt_branch"].contains(i)) {
        assert!(idx.contains(i), "index {i}");
    }
    assert!(!idx.contains("summary_log_session"), "schema 12 drops the per-session call index");
    // a new session row starts with nothing in progress
    c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex','s','w','p','x',0,0,0,0)", []).unwrap();
    let row: Vec<Option<rusqlite::types::Value>> = {
        let list = kept.iter().map(|c| c.0).collect::<Vec<_>>().join(", ");
        let mut st = c.prepare(&format!("SELECT {list} FROM session")).unwrap();
        st.query_row([], |r| (0..kept.len()).map(|i| r.get(i)).collect()).unwrap()
    };
    let want: Vec<_> = kept.iter().map(|c| c.3.map(|_| rusqlite::types::Value::Integer(0))).collect();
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
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let p = dir.path().join("m.db");
    let before = {
        let c = at_schema(&p, 6);
        seed_6(&c);
        let sel = "SELECT json_array(host, session_id, worktree_id, project_id, cwd, host_pid, host_ctime, started_ms, last_seen_ms, cursor_seq, served_seq, hook_seq,
            transcript_path, summary_offset, pending_ms, retry_ms, fails, stop_seq, turn_open, stop_worktree, stop_branch, stop_head, handoff, start_served)
            FROM session ORDER BY session_id";
        (strings(&c, sel), strings(&c, LEDGER), strings(&c, "SELECT json_array(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms) FROM summary_log"), sel)
    };
    assert!(backups(dir.path()).is_empty());
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(strings(&c, before.3), before.0, "sessions: pending, retry and the summary offsets are untouched");
    assert_eq!(strings(&c, LEDGER), before.1, "receipt numbers and states");
    assert_eq!(strings(&c, "SELECT json_array(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms) FROM summary_log"), before.2);
    assert_eq!(db::meta_get(&c, "next_seq").unwrap().as_deref(), Some("60"), "next_seq is not touched");
    assert_eq!(columns(&c, "session"), columns(&fresh, "session"), "the migrated table is the schema's, column for column");
    assert_eq!(index_sql(&c), index_sql(&fresh), "the same indexes, definition for definition");
    // existing sessions have nothing in progress: item 0, no digest, no flag, no fault, no hold, no episode
    let kept: Vec<_> = SESSION_7_SHAPE.iter().filter(|c| !DROPPED_12.iter().any(|d| d.0 == c.0)).collect();
    let now: Vec<String> = strings(&c, &format!("SELECT json_array({}) FROM session ORDER BY session_id", kept.iter().map(|c| c.0).collect::<Vec<_>>().join(", ")));
    let none = format!("[{}]", kept.iter().map(|c| if c.3.is_some() { "0" } else { "null" }).collect::<Vec<_>>().join(","));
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
    assert_eq!(columns(&old, "session").len(), columns(&fresh, "session").len() - (SESSION_7.len() - DROPPED_12.len()) - 3 - 3 - 1 - 2 + 1, "schema 6 has none of the columns of schemas 7 to 11 that schema 12 keeps, nor schema 13's three, schema 16's one or schema 19's two, and still the receipt cursor schema 13 drops");
    assert_eq!(strings(&old, before.3), before.0);
    drop(old);
    // idempotent: reopening migrates and backs up nothing, and keeps working values
    let c = db::open_at_20(&p, None).unwrap();
    c.execute("UPDATE session SET summary_item=3, retry_reason='transient', wait_id=9 WHERE session_id='a'", []).unwrap();
    drop(c);
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(strings(&c, "SELECT json_array(summary_item, retry_reason, wait_id) FROM session WHERE session_id='a'"), [r#"[3,"transient",9]"#]);
    assert_eq!(backups(dir.path()).len(), 1, "no second backup");
}

#[test]
fn schema_7_indexes_serve_the_live_reads_they_are_for() {
    let dir = TempDir::new("idx7");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    let live = "kind='checkpoint' AND state='active' AND expires_ms > 5";
    for (index, sql) in [
        ("memory_ckpt_session", format!("SELECT id FROM memory INDEXED BY memory_ckpt_session WHERE project_id='p' AND worktree_id='w' AND host='claude' AND session_id='s' AND {live} ORDER BY seq DESC LIMIT 5")),
        ("memory_dec_trust", "SELECT id FROM memory INDEXED BY memory_dec_trust WHERE project_id='p' AND kind='decision' AND state='active' AND trust='agent' AND expires_ms > 5 ORDER BY verified_ms DESC, seq DESC LIMIT 5".into()),
    ] {
        // INDEXED BY refuses to prepare when the partial predicate does not cover the query
        let p = plan(&c, &sql);
        assert!(p.contains(index), "{index}: {p}");
        assert!(!p.contains("TEMP B-TREE"), "{index} serves the order without a sort: {p}");
    }
    // the prompt delta's production page and count (U133): the page walks the decisions in seq order (the selected head went with the tasks), and
    // the count of a long range reads index entries only (a covering index)
    let (now, zero, top) = (5i64, 1i64, 9i64);
    let dargs: [&dyn rusqlite::ToSql; 6] = [&now, &"p", &zero, &"h", &"s", &top];
    let delta_plan = |sql: &str| -> String {
        let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        st.query_map(dargs.as_slice(), |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join(" | ")
    };
    let page = delta_plan(&membaton::inject::delta_page_sql(3));
    assert!(page.contains("memory_delta") && !page.contains("TEMP B-TREE") && !page.contains("SCAN memory"), "{page}");
    let cnt = delta_plan(&membaton::inject::delta_count_sql());
    assert!(cnt.contains("COVERING INDEX memory_delta") && !cnt.contains("SCAN memory"), "{cnt}");
    // the daily and hourly counts of the summarizer
    let day = plan(&c, "SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL AND at_ms >= 1 AND at_ms < 2");
    assert!(day.contains("summary_log_at"), "{day}");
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
        (strings(&c, "SELECT json_array(session_id, summary_offset, pending_ms, retry_ms, fails) FROM session ORDER BY session_id"), strings(&c, LEDGER))
    };
    assert!(db::open_at_20(&p, None).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("6"), "rolled back");
        let names: Vec<String> = columns(&c, "session").into_iter().map(|c| c.0).collect();
        assert!(SESSION_7.iter().all(|n| !names.iter().any(|x| x == n)), "no column of the failed migration remains: {names:?}");
        assert!(index_sql(&c).iter().all(|i| !INDEXES_7.contains(&i.0.as_str())), "no index remains");
        assert_eq!(strings(&c, "SELECT json_array(session_id, summary_offset, pending_ms, retry_ms, fails) FROM session ORDER BY session_id"), rows);
        assert_eq!(strings(&c, LEDGER), ledger);
        c.execute_batch("DROP TABLE memory_dec_trust;").unwrap();
    }
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(strings(&c, "SELECT json_array(session_id, summary_offset, pending_ms, retry_ms, fails) FROM session ORDER BY session_id"), rows);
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
                    db::open_at_20(&p, None).map(drop)
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
    });
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(strings(&c, "SELECT json_array(session_id, summary_offset, summary_item) FROM session ORDER BY session_id"), [r#"["a",123456,0]"#, r#"["b",null,0]"#]);
    assert_eq!(strings(&c, "SELECT rowid || nonce FROM delivery"), ["50n1"]);
    assert_eq!(backups(dir.path()).len(), 1, "one migration, one backup: a loser removes the backup it made");
}

#[test]
fn a_schema_newer_than_13_is_refused_untouched_and_the_backup_is_the_way_back() {
    let dir = TempDir::new("newer7");
    let p = dir.path().join("m.db");
    {
        let c = db::open_at_20(&p, None).unwrap();
        c.execute("UPDATE meta SET v='22' WHERE k='schema_version'", []).unwrap();
    }
    let before = file_bytes(dir.path());
    assert!(db::open(&p).is_err());
    assert!(file_bytes(dir.path()) == before, "no write, no backup");
    assert!(backups(dir.path()).is_empty());
}

// ---- 0017 P3: schema 8 ----

/// A schema 7 database with what a busy install holds: a split position, a pending sample, provider state, held input, wait receipts,
/// historical ledger numbers and one decision.
fn seed_7(c: &Connection) {
    seed_6(c);
    c.execute_batch(
        "UPDATE session SET summary_item=4, summary_record_sha='sha-a', summary_more=1, retry_reason='transient', block_len=99, block_parser=3,
           fault_end_offset=500, fault_end_item=2, fault_prefix=1, fault_backend='codex', fault_phase='sample', hold_reason='input',
           hold_record_sha='h1', hold_settings_sha='h2', open_call_ms=7, wait_id=55, wait_reason='transient', wait_day=20000,
           wait_issued_day=20000, wait_ack_id=55, wait_ack_day=20000 WHERE session_id='a';
         INSERT INTO meta(k, v) VALUES ('summary_stop_cause_codex', 'x'), ('summary_limit_until_claude', '123'), ('summary_open_claude_a', '1')
           ON CONFLICT(k) DO UPDATE SET v=excluded.v;
         INSERT INTO tombstone VALUES ('p', 'topic', 'gone', 5, 6);",
    )
    .unwrap();
}

/// Every row of the tables that exist before schema 8, column by column (the names of the schema 7 tables), except the schema
/// version itself; the queries come back so the same ones read the migrated file.
fn snapshot7(c: &Connection) -> (Vec<String>, Vec<Vec<String>>) {
    let queries: Vec<String> = ["scope", "session", "memory", "memory_source", "tombstone", "metrics", "summary_log", "delivery", "meta"]
        .iter()
        .map(|t| {
            // the columns schema 12 drops are not in the migrated table (0023), nor is the receipt cursor schema 13 drops
            let cols = columns(c, t).into_iter().map(|c| c.0).filter(|n| !DROPPED_12.iter().any(|d| d.0 == n) && n != "recv_rowid").collect::<Vec<_>>().join(", ");
            let filter = if *t == "meta" { " WHERE k <> 'schema_version'" } else { "" };
            format!("SELECT json_array(rowid, {cols}) FROM {t}{filter} ORDER BY rowid")
        })
        .collect();
    let rows = queries.iter().map(|q| strings(c, q)).collect();
    (queries, rows)
}

#[test]
fn schema_7_migrates_to_8_once_keeping_every_row_position_and_receipt() {
    let dir = TempDir::new("m8");
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let p = dir.path().join("m.db");
    let (queries, before) = {
        let c = at_schema(&p, 7);
        seed_7(&c);
        snapshot7(&c)
    };
    assert!(backups(dir.path()).is_empty());
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    let after: Vec<Vec<String>> = queries.iter().map(|q| strings(&c, q)).collect();
    assert_eq!(after, before, "every row of every earlier table is as it was: positions, holds, deadlines, receipts, ids, next_seq");
    for t in ["session", "memory"] {
        assert_eq!(columns(&c, t), columns(&fresh, t), "{t}: the migrated table is the schema's, column for column");
    }
    assert_eq!(index_sql(&c), index_sql(&fresh), "the same indexes, definition for definition");
    for t in TABLES_8 {
        assert_eq!(columns(&c, t), columns(&fresh, t), "{t}");
        let n: i64 = c.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "{t} starts empty");
    }
    // every existing row starts ordinary with no attestation and no promotion
    assert_eq!(strings(&c, "SELECT json_array(standing, attest_sha, standing_note, decision_retired) FROM memory"), ["[0,null,null,0]"]);
    assert_eq!(strings(&c, "SELECT json_array(session_id, standing_promotions) FROM session ORDER BY session_id"), [r#"["a",0]"#, r#"["b",0]"#]);
    // the new indexes have statistics at once; the empty table has no rows to count
    let stat = |idx: &str| -> i64 { c.query_row("SELECT count(*) FROM sqlite_stat1 WHERE idx=?1", [idx], |r| r.get(0)).unwrap() };
    assert_eq!(stat("standing_order"), 1, "ANALYZE ran after the migration");
    assert!(index_sql(&c).contains(&("decision_history".to_string(), DECISION_HISTORY_SQL.to_string())), "the migrated database has the accepted history index, as written");
    drop(c);
    // one backup, holding the schema 7 database as it was
    let b = backups(dir.path());
    assert_eq!(b.len(), 1, "{b:?}");
    assert!(b[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v7-"), "{b:?}");
    let old = Connection::open(&b[0]).unwrap();
    assert_eq!(db::meta_get(&old, "schema_version").unwrap().as_deref(), Some("7"));
    for t in TABLES_8 {
        assert!(columns(&old, t).is_empty(), "{t} is not in the backup");
    }
    assert_eq!(queries.iter().map(|q| strings(&old, q)).collect::<Vec<_>>(), before);
    drop(old);
    // reopening migrates and backs up nothing
    drop(db::open_at_20(&p, None).unwrap());
    assert_eq!(backups(dir.path()).len(), 1, "no second backup");
}

#[test]
fn a_fresh_database_has_the_schema_8_tables_columns_and_indexes() {
    let dir = TempDir::new("fresh8");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    let names = |t: &str| columns(&c, t).into_iter().map(|c| c.0).collect::<Vec<_>>();
    let tail = |t: &str, n: usize| -> Vec<String> { let v = names(t); v[v.len() - n..].to_vec() };
    assert_eq!(tail("memory", 12)[..4], *MEMORY_8.as_slice(), "schema 9's task_id after them is dropped again, then come schema 14's and 15's columns");
    assert_eq!(tail("session", 9), ["standing_promotions", "turn_gen", "legacy", "doc_seen", "doc_served", "doc_owed", "work_id", "came_seq", "chose_seq"], "schema 9's task columns between them are dropped again");
    let shape = |t: &str, col: &str| columns(&c, t).into_iter().find(|c| c.0 == col).map(|c| (c.1, c.2, c.3)).unwrap();
    assert_eq!(shape("memory", "standing"), ("INTEGER".into(), 1, Some("0".into())));
    assert_eq!(shape("memory", "attest_sha"), ("TEXT".into(), 0, None));
    assert_eq!(shape("memory", "decision_retired"), ("INTEGER".into(), 1, Some("0".into())));
    assert_eq!(shape("session", "standing_promotions"), ("INTEGER".into(), 1, Some("0".into())));
    assert_eq!(names("decision_attest"), ["memory_id", "session_sha", "first_ms", "attest_sha"]);
    assert_eq!(names("decision_flag"), ["memory_id", "kind", "worktree_id", "at_ms", "detail"]);
    assert_eq!(names("standing_event"), ["seq", "project_id", "memory_id", "kind", "at_ms"]);
    assert_eq!(names("notice_seen"), ["host", "scope_id", "kind", "mark", "held", "held_upto"]);
    assert_eq!(names("notice_issued"), ["id", "host", "session_id", "kind", "scope_id", "mark", "issued_ms"]);
    // by their exact names, which `columns` does not tell apart from another case
    for t in ["decision_attest", "decision_flag", "standing_event", "notice_seen", "notice_issued"] {
        let n: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1", [t], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "table {t}");
    }
    let idx: BTreeSet<String> = index_sql(&c).into_iter().map(|i| i.0).collect();
    for i in INDEXES_8 {
        assert!(idx.contains(i), "index {i}");
    }
    // the constraints of the spec: kinds are closed, an attestation or a flag follows its row
    assert!(c.execute("INSERT INTO notice_seen(host, scope_id, kind, mark) VALUES ('codex', 'p', 'other', 0)", []).is_err());
    assert!(c.execute("INSERT INTO decision_flag(memory_id, kind, at_ms) VALUES (1, 'other', 0)", []).is_err());
    let id = insert_decision(&c, "p", 1, "t", "a", "b", 100);
    c.execute("INSERT INTO decision_attest(memory_id, session_sha, first_ms, attest_sha) VALUES (?1, 's', 1, 'a')", [id]).unwrap();
    c.execute("INSERT INTO decision_flag(memory_id, kind, at_ms) VALUES (?1, 'drift', 1)", [id]).unwrap();
    c.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (5, 'p', ?1, 'added', 1)", [id]).unwrap();
    c.execute("DELETE FROM memory WHERE id=?1", [id]).unwrap();
    let left = |t: &str| -> i64 { c.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)).unwrap() };
    assert_eq!((left("decision_attest"), left("decision_flag")), (0, 0), "they cascade with the row");
    assert_eq!(left("standing_event"), 1, "the history has no foreign key");
    assert!(plan(&c, "SELECT count(*) FROM standing_event WHERE project_id='p' AND seq > 3").contains("standing_notice"));
    assert!(plan(&c, "SELECT count(*) FROM standing_event WHERE project_id='p' AND kind='added' AND at_ms > 3").contains("standing_rate"));
}

#[test]
fn a_failed_schema_8_migration_rolls_back_whole_and_a_retry_succeeds() {
    let dir = TempDir::new("fail8");
    let p = dir.path().join("m.db");
    let (queries, before) = {
        let c = at_schema(&p, 7);
        seed_7(&c);
        // the last statement but one fails, after the columns, tables and indexes were made
        c.execute_batch("CREATE TABLE notice_issued(x);").unwrap();
        snapshot7(&c)
    };
    assert!(db::open_at_20(&p, None).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("7"), "rolled back");
        let names: Vec<String> = columns(&c, "memory").into_iter().map(|c| c.0).collect();
        assert!(MEMORY_8.iter().all(|n| !names.contains(&n.to_string())), "no column of the failed migration remains");
        assert!(columns(&c, "session").iter().all(|c| c.0 != "standing_promotions"));
        for t in ["decision_attest", "decision_flag", "standing_event", "notice_seen"] {
            assert!(columns(&c, t).is_empty(), "{t} was not left behind");
        }
        assert!(index_sql(&c).iter().all(|i| !INDEXES_8.contains(&i.0.as_str())), "no index remains");
        let after: Vec<Vec<String>> = queries.iter().map(|q| strings(&c, q)).collect();
        assert_eq!(after, before, "every row back as it was");
        c.execute_batch("DROP TABLE notice_issued;").unwrap();
    }
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    let after: Vec<Vec<String>> = queries.iter().map(|q| strings(&c, q)).collect();
    assert_eq!(after, before);
    assert!(backups(dir.path()).len() <= 2, "one backup per attempt at most");
}

#[test]
fn many_openers_of_a_schema_7_database_migrate_to_8_once() {
    let dir = TempDir::new("race8");
    let p = dir.path().join("m.db");
    let (queries, before) = {
        let c = at_schema(&p, 7);
        seed_7(&c);
        snapshot7(&c)
    };
    let gate = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    gate.wait();
                    db::open_at_20(&p, None).map(drop)
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
    });
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(queries.iter().map(|q| strings(&c, q)).collect::<Vec<_>>(), before, "the rows are those of the one migration");
    assert_eq!(backups(dir.path()).len(), 1, "one migration, one backup: a loser removes the backup it made");
}

#[test]
fn every_earlier_schema_reaches_12_in_one_open_with_one_backup() {
    let new = TempDir::new("chain8-new");
    let fresh = db::open_at_20(&new.path().join("fresh.db"), None).unwrap();
    assert_delta_index(&fresh, "fresh");
    assert!(backups(new.path()).is_empty(), "a new database has no backup");
    for n in 1..=11u8 {
        let dir = TempDir::new("chain8");
        let p = dir.path().join("m.db");
        {
            let c = at_schema(&p, n);
            insert_decision(&c, "p", 1, "t", "kept title", "kept body", 100);
        }
        let c = db::open_at_20(&p, None).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"), "schema {n}");
        for t in ["session", "memory", "delivery", "task", "memory_range"].into_iter().chain(TABLES_8) {
            assert_eq!(columns(&c, t), columns(&fresh, t), "schema {n}: {t}");
        }
        assert_eq!(index_sql(&c), index_sql(&fresh), "schema {n}");
        assert!(index_sql(&c).contains(&("decision_history".to_string(), DECISION_HISTORY_SQL.to_string())), "schema {n}: the history index, as written");
        let title: String = c.query_row("SELECT title FROM memory", [], |r| r.get(0)).unwrap();
        assert_eq!(title, "kept title", "schema {n}");
        assert_eq!(backups(dir.path()).len(), 1, "schema {n}: one backup");
    }
}

#[test]
fn a_newer_malformed_or_missing_version_is_refused_untouched_by_every_open_before_scrub_or_backup() {
    for v in [Some("22"), Some("08"), Some("09"), Some("7x"), Some(" 9"), Some("9 "), Some(""), None] {
        let dir = TempDir::new("badver");
        let p = dir.path().join("m.db");
        {
            let c = db::open(&p).unwrap();
            seed_raw(&c);
            match v {
                Some(v) => c.execute("UPDATE meta SET v=?1 WHERE k='schema_version'", [v]).unwrap(),
                None => c.execute("DELETE FROM meta WHERE k='schema_version'", []).unwrap(),
            };
        }
        let before = file_bytes(dir.path());
        for scrub_only in [false, true] {
            let e = if scrub_only { db::open_until_scrub(&p, Some(DTOKEN)) } else { db::open_with(&p, Some(DTOKEN)) }.expect_err(&format!("{v:?}: refused"));
            assert!(e.to_string().contains("unsupported schema_version"), "{v:?}: {e}");
            assert!(file_bytes(dir.path()) == before, "{v:?}: no scrub, backup or write");
        }
        assert!(backups(dir.path()).is_empty(), "{v:?}");
    }
}

/// 0017 spec 5.3, the amendment audited for P4: exactly this statement, unique nowhere, partial on the rows with a topic.
const DECISION_HISTORY_SQL: &str = "CREATE INDEX decision_history ON memory(project_id, topic_key, revision) WHERE topic_key IS NOT NULL";

#[test]
fn the_decision_history_index_is_the_accepted_non_unique_partial_index_and_serves_the_topic_lookup() {
    let dir = TempDir::new("hist8");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    assert!(index_sql(&c).contains(&("decision_history".to_string(), DECISION_HISTORY_SQL.to_string())), "{:?}", index_sql(&c));
    // not unique, partial
    let (unique, partial): (i64, i64) = c.query_row("SELECT \"unique\", partial FROM pragma_index_list('memory') WHERE name='decision_history'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((unique, partial), (0, 1));
    let cols: Vec<String> = c.prepare("SELECT name FROM pragma_index_info('decision_history') ORDER BY seqno").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(cols, ["project_id", "topic_key", "revision"]);
    // the one-active-decision guarantee is untouched, and a second row of a topic is no violation
    let sql_of = |n: &str| -> String { c.query_row("SELECT sql FROM sqlite_master WHERE name=?1", [n], |r| r.get(0)).unwrap() };
    assert_eq!(sql_of("one_active_decision"), "CREATE UNIQUE INDEX one_active_decision ON memory(project_id, topic_key) WHERE topic_key IS NOT NULL AND state='active' AND aside=0");
    let a = insert_decision(&c, "p", 1, "t", "a", "b", 100);
    c.execute("UPDATE memory SET state='superseded' WHERE id=?1", [a]).unwrap();
    insert_decision(&c, "p", 2, "t", "a", "b", 100);
    assert!(c.execute("INSERT INTO memory(seq, project_id, kind, topic_key, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, occurred_ms, verified_ms, created_ms, expires_ms)
                       VALUES (99, 'p', 'decision', 't', 'x', 'y', '', '', 'agent', 3, 0, 'codex', 0, 0, 0, 100)", []).is_err(), "still one active decision per topic");
    // the topic lookups the write path makes search the project's topic, in revision order, with no sort
    for sql in [
        "SELECT id, revision, decision_retired FROM memory INDEXED BY decision_history WHERE project_id = 'p' AND topic_key = 't' AND kind = 'decision' AND state = 'superseded' ORDER BY revision DESC LIMIT 1",
        "SELECT id, revision, decision_retired FROM memory INDEXED BY decision_history WHERE project_id = 'p' AND topic_key = 'absent' AND kind = 'decision' AND state = 'superseded' ORDER BY revision DESC LIMIT 1",
    ] {
        let p = plan(&c, sql);
        assert!(p.contains("USING INDEX decision_history (project_id=? AND topic_key=?)") && !p.contains("TEMP B-TREE") && !p.contains("SCAN"), "{p}");
    }
    // the planner reaches it without a hint too, once there is data and statistics
    let p = plan(&c, "SELECT id FROM memory WHERE project_id = 'p' AND topic_key = 't' AND kind = 'decision' ORDER BY revision DESC LIMIT 1");
    assert!(p.contains("decision_history") || p.contains("one_active_decision"), "{p}");
}

// ---- 0017 P8d1: schema 9 and the protection of unfinished checkpoints ----

/// A checkpoint row as schema 8 holds it, built with the existing columns only; active.
#[allow(clippy::too_many_arguments)]
fn legacy_cp(c: &Connection, seq: i64, worktree: &str, session: &str, goal: &str, open: &[&str], next: &[&str], occurred: i64, expires: i64) -> i64 {
    let body = serde_json::json!({"changed": [], "why": "", "verified": [], "open": open, "next": next}).to_string();
    let (norm, fts) = membaton::search::index_row(goal, &format!("{}\n{}", open.join("\n"), next.join("\n")));
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms,
           host, session_id, branch, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, 'p', ?2, 'checkpoint', ?3, ?4, ?5, ?6, 'agent', 1, ?7, 'codex', ?8, 'main', ?7, ?7, ?7, ?9)",
        params![seq, worktree, goal, body, norm, fts, occurred, session, expires],
    )
    .unwrap();
    c.last_insert_rowid()
}

struct Legacy {
    /// The guarded clock when the rows were written.
    hw: i64,
    /// Active, unexpired and unfinished: each is protected after the migration, on its own.
    protect: Vec<i64>,
    /// Finished, expired, superseded, retired and forgotten rows: untouched.
    other: Vec<i64>,
}

/// The legacy store: unfinished rows (open work, next action, two sessions with one goal, another worktree, a stored deadline that
/// differs from the current retention) and rows that must be neither revived nor protected. Times are relative to the real clock,
/// so the migration's guarded clock agrees with them.
fn seed_legacy_cps(c: &Connection) -> Legacy {
    let hw = policy::wall_ms();
    policy::clock(c, hw).unwrap();
    c.execute_batch("UPDATE meta SET v='100' WHERE k='next_seq'").unwrap();
    let a = legacy_cp(c, 1, "w", "sa", "unfinished open", &["fix"], &[], hw - 20 * D, hw + 10 * D);
    let b = legacy_cp(c, 2, "w", "sb", "unfinished next", &[], &["run"], hw - 20 * D, hw + 10 * D);
    let h1 = legacy_cp(c, 3, "w", "sc", "same goal", &["x"], &[], hw - 5 * D, hw + 25 * D);
    let h2 = legacy_cp(c, 4, "w", "sd", "same goal", &["x"], &[], hw - 4 * D, hw + 26 * D);
    let h3 = legacy_cp(c, 5, "w2", "se", "other worktree", &["y"], &[], hw - 3 * D, hw + 27 * D);
    let odd = legacy_cp(c, 6, "w", "sk", "stored deadline of 45 days", &["y"], &[], hw - 40 * D, hw + 5 * D);
    let fin = legacy_cp(c, 7, "w", "sf", "finished", &[], &[], hw - 20 * D, hw + 10 * D);
    let exp = legacy_cp(c, 8, "w", "sg", "expired with open work", &["z"], &[], hw - 31 * D, hw - D);
    let sup = legacy_cp(c, 9, "w", "sh", "superseded with open work", &["z"], &[], hw - 20 * D, hw + 10 * D);
    let ret = legacy_cp(c, 10, "w", "si", "retired with open work", &["z"], &[], hw - 20 * D, hw + 10 * D);
    let fgt = legacy_cp(c, 11, "w", "sj", "forgotten with open work", &["z"], &[], hw - 20 * D, hw + 10 * D);
    let blank = legacy_cp(c, 12, "w", "sl", "whitespace only", &[" "], &["  "], hw - 20 * D, hw + 10 * D);
    c.execute("UPDATE memory SET state='superseded', state_changed_ms=?2 WHERE id=?1", [sup, hw - D]).unwrap();
    c.execute("UPDATE memory SET state='superseded', state_changed_ms=?2, retired_ms=?2 WHERE id=?1", [ret, hw - D]).unwrap();
    c.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=?1, state_changed_ms=?2 WHERE id=?1", [fgt, hw - D]).unwrap();
    Legacy { hw, protect: vec![a, b, h1, h2, h3, odd], other: vec![fin, exp, sup, ret, fgt, blank] }
}

/// Every existing column of every memory row except expires_ms (what the migration may change, and only for protected rows).
const LEGACY_ROWS: &str = "SELECT json_array(id, seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, state, forgotten_from,
  forget_root_id, revision, chain_created_ms, host, session_id, event_id, payload_sha, branch, head_sha, evidence, occurred_ms, verified_ms,
  created_ms, state_changed_ms, retired_ms, standing) FROM memory ORDER BY id";

fn expiries(c: &Connection, ids: &[i64]) -> Vec<String> {
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    strings(c, &format!("SELECT json_array(id, expires_ms) FROM memory WHERE id IN ({list}) ORDER BY id"))
}

/// The ids of the checkpoints of project p readable at wall clock w, ascending; the clock walks there without a jump.
fn live_ids(c: &Connection, w: i64) -> Vec<i64> {
    walk(c, w);
    let now = policy::clock(c, w).unwrap().now;
    let mut v: Vec<i64> = policy::live(c, "p", now, "m.kind = 'checkpoint'", &[]).unwrap().iter().map(|r| r.id).collect();
    v.sort();
    v
}

/// What the held checkpoints are released to by the end of schema 13: the later of the deadline the retired task kept for the head and `:now +
/// retention.checkpoint` (the migration's clock, read here as the wall clock before and after the open, which bound it).
fn released(c: &Connection, ids: &[i64], was: &[(i64, i64)], lo_now: i64, hi_now: i64) {
    let keep = policy::ms(membaton::settings::Settings::default().retention_checkpoint);
    for (id, orig) in was {
        let at: i64 = c.query_row("SELECT expires_ms FROM memory WHERE id=?1", [id], |r| r.get(0)).unwrap();
        assert!(ids.contains(id) && at >= (*orig).max(lo_now + keep) && at <= (*orig).max(hi_now + keep), "row {id}: {at} is not max({orig}, now + retention)");
    }
}

fn original_expiries(c: &Connection, ids: &[i64]) -> Vec<(i64, i64)> {
    ids.iter().map(|id| (*id, c.query_row("SELECT expires_ms FROM memory WHERE id=?1", [id], |r| r.get(0)).unwrap())).collect()
}

#[test]
fn schema_8_migrates_to_13_releasing_each_held_checkpoint_to_the_later_of_its_deadline_and_the_retention_and_reviving_nothing() {
    let dir = TempDir::new("m9");
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let p = dir.path().join("m.db");
    let (l, rows, others, was) = {
        let c = at_schema(&p, 8);
        let l = seed_legacy_cps(&c);
        let (rows, others) = (strings(&c, LEGACY_ROWS), expiries(&c, &l.other));
        let was = original_expiries(&c, &l.protect);
        (l, rows, others, was)
    };
    assert!(backups(dir.path()).is_empty());
    let (lo, c, hi) = (policy::wall_ms(), db::open_at_20(&p, None).unwrap(), policy::wall_ms());
    // the schema 9 step still holds each unfinished one (the release at the end of schema 13 reads the tasks), and the end of schema 13 gives the holds back as ordinary expiries:
    // past the retention every one of them has expired like any other checkpoint
    assert_eq!(live_ids(&c, l.hw + 25 * D), l.protect, "within the retention every one that was held is readable");
    assert_eq!(live_ids(&c, l.hw + 120 * D), Vec::<i64>::new(), "and none is held for ever");
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(strings(&c, LEGACY_ROWS), rows, "bodies, provenance, order, states and times are as they were");
    assert_eq!(expiries(&c, &l.other), others, "no row that was not held has another expiry");
    released(&c, &l.protect, &was, lo, hi);
    assert_eq!(c.query_row::<i64, _, _>("SELECT count(*) FROM memory WHERE kind = 'checkpoint' AND expires_ms >= 253402300799999", [], |r| r.get(0)).unwrap(), 0, "no row holds the sentinel");
    for t in ["session", "memory", "delivery", "turn"] {
        assert_eq!(columns(&c, t), columns(&fresh, t), "{t}: the migrated table is the schema's");
    }
    assert_eq!(index_sql(&c), index_sql(&fresh));
    for gone in ["task", "memory_range"] {
        assert!(columns(&c, gone).is_empty(), "{gone} is dropped");
    }
    drop(c);
    let b = backups(dir.path());
    assert_eq!(b.len(), 1, "{b:?}");
    assert!(b[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v8-"), "{b:?}");
    drop(db::open_at_20(&p, None).unwrap());
    assert_eq!(backups(dir.path()).len(), 1, "a current store opens without a new backup");
}

#[test]
fn many_openers_of_a_schema_8_database_with_unfinished_checkpoints_migrate_and_release_once() {
    let dir = TempDir::new("race9");
    let p = dir.path().join("m.db");
    let (l, rows, others) = {
        let c = at_schema(&p, 8);
        let l = seed_legacy_cps(&c);
        let (rows, others) = (strings(&c, LEGACY_ROWS), expiries(&c, &l.other));
        (l, rows, others)
    };
    let gate = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    gate.wait();
                    db::open_at_20(&p, None).map(drop)
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
    });
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(live_ids(&c, l.hw + 25 * D), l.protect);
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(strings(&c, LEGACY_ROWS), rows);
    assert_eq!(expiries(&c, &l.other), others);
    assert_eq!(c.query_row::<i64, _, _>("SELECT count(*) FROM handoff", [], |r| r.get(0)).unwrap(), 0, "no document, whatever the live unfinished checkpoints");
    assert_eq!(backups(dir.path()).len(), 1, "one migration, one backup: a loser removes the backup it made");
}

#[test]
fn the_migration_judges_eligibility_by_the_guarded_clock_not_the_wall_clock() {
    let dir = TempDir::new("m9clock");
    let p = dir.path().join("m.db");
    let wall = policy::wall_ms();
    let (stale, open) = {
        let c = at_schema(&p, 8);
        c.execute_batch("UPDATE meta SET v='100' WHERE k='next_seq'").unwrap();
        c.execute("INSERT INTO meta(k, v) VALUES ('high_water_ms', ?1) ON CONFLICT(k) DO UPDATE SET v=excluded.v", [(wall + 5 * D).to_string()]).unwrap();
        let stale = legacy_cp(&c, 1, "w", "s1", "expired by the guarded clock", &["x"], &[], wall - 28 * D, wall + 2 * D);
        let open = legacy_cp(&c, 2, "w", "s2", "open by the guarded clock", &["y"], &[], wall - 20 * D, wall + 10 * D);
        (stale, open)
    };
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(live_ids(&c, wall + 6 * D), [open], "the guarded clock already calls the first row expired");
    assert_eq!(expiries(&c, &[stale]), [format!("[{stale},{}]", wall + 2 * D)], "it was never held, so the release leaves its deadline alone");
    // the held one is released from the guarded clock (the high-water mark), not from the wall clock
    let at: i64 = c.query_row("SELECT expires_ms FROM memory WHERE id = ?1", [open], |r| r.get(0)).unwrap();
    assert!(at >= wall + 5 * D + policy::ms(membaton::settings::Settings::default().retention_checkpoint), "{at}");
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
}

#[test]
fn the_migration_reads_legacy_checkpoints_in_pages_and_releases_each_held_one_once() {
    let dir = TempDir::new("m9pages");
    let p = dir.path().join("m.db");
    let (hw, n) = {
        let c = at_schema(&p, 8);
        let hw = policy::wall_ms();
        policy::clock(&c, hw).unwrap();
        c.execute_batch("UPDATE meta SET v='1000' WHERE k='next_seq'").unwrap();
        // more than two pages (200 rows each), every third one finished
        let mut n = 0;
        for i in 0..450 {
            let open: &[&str] = if i % 3 == 0 { &[] } else { &["x"] };
            legacy_cp(&c, i + 1, "w", &format!("s{i}"), &format!("task {i}"), open, &[], hw - D, hw + 10 * D);
            n += i64::from(!open.is_empty());
        }
        (hw, n)
    };
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(live_ids(&c, hw + 25 * D).len() as i64, n, "the unfinished ones outlive their old deadline; a finished one does not");
    assert_eq!(live_ids(&c, hw + 120 * D).len(), 0);
    let released: i64 = c.query_row("SELECT count(*) FROM memory WHERE kind = 'checkpoint' AND expires_ms > ?1", [hw + 11 * D], |r| r.get(0)).unwrap();
    assert_eq!(released, n, "each unfinished row was released once, none for a finished one");
    let fk: Vec<String> = strings(&c, "SELECT json_array(\"table\", rowid) FROM pragma_foreign_key_check");
    assert!(fk.is_empty(), "{fk:?}");
    let ok: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(ok, "ok");
}

#[test]
fn a_legacy_checkpoint_with_a_forgotten_ancestor_is_not_held_and_a_held_one_with_a_short_stored_deadline_gets_the_retention() {
    let dir = TempDir::new("m9elig");
    let p = dir.path().join("m.db");
    let (l, blocked) = {
        let c = at_schema(&p, 8);
        let l = seed_legacy_cps(&c);
        let fgt = l.other[4];
        let blocked = legacy_cp(&c, 13, "w", "sm", "blocked by a forgotten ancestor", &["z"], &[], l.hw - 20 * D, l.hw + 10 * D);
        c.execute("INSERT INTO memory_source(memory_id, source_id, source_topic, source_title) VALUES (?1, ?2, NULL, 'x')", [blocked, fgt]).unwrap();
        (l, blocked)
    };
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(expiries(&c, &[blocked]), [format!("[{blocked},{}]", l.hw + 10 * D)], "the ordinary deadline stands");
    // the held row whose stored deadline (5 days) is shorter than the retention is given the retention, not the 5 days the closed task used to give back
    let odd = l.protect[5];
    let at: i64 = c.query_row("SELECT expires_ms FROM memory WHERE id = ?1", [odd], |r| r.get(0)).unwrap();
    assert!(at >= l.hw + 30 * D, "{at}");
    assert_eq!(live_ids(&c, l.hw + 25 * D), l.protect, "every held one stays readable through the retention");
}

#[test]
fn a_failed_schema_9_migration_rolls_back_whole_and_a_retry_releases_once() {
    let dir = TempDir::new("fail9");
    let p = dir.path().join("m.db");
    let (l, rows) = {
        let c = at_schema(&p, 8);
        let l = seed_legacy_cps(&c);
        // the last table of the migration already exists: it fails after the columns, tables and indexes were made
        c.execute_batch("CREATE TABLE memory_range(x);").unwrap();
        let rows = strings(&c, LEGACY_ROWS);
        (l, rows)
    };
    assert!(db::open_at_20(&p, None).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("8"), "rolled back");
        assert!(columns(&c, "task").is_empty());
        assert!(columns(&c, "memory").iter().all(|c| c.0 != "task_id"));
        assert!(columns(&c, "session").iter().all(|c| !SESSION_9.contains(&c.0.as_str())));
        assert!(index_sql(&c).iter().all(|i| !["memory_held", "memory_task", "task_head", "task_scope"].contains(&i.0.as_str())));
        assert!(index_sql(&c).contains(&("memory_ckpt_worktree".to_string(), "CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, seq) WHERE kind='checkpoint' AND state='active'".to_string())), "rolled back to the schema 8 index");
        assert_eq!(strings(&c, LEGACY_ROWS), rows);
        c.execute_batch("DROP TABLE memory_range;").unwrap();
    }
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(live_ids(&c, l.hw + 25 * D), l.protect);
    assert!(columns(&c, "task").is_empty(), "the task table of the schema 9 step is gone again at the end of schema 13");
    assert_eq!(c.query_row::<i64, _, _>("SELECT count(*) FROM memory WHERE expires_ms >= 253402300799999", [], |r| r.get(0)).unwrap(), 0);
}

#[test]
fn a_fresh_database_has_no_task_objects_and_neither_checkpoint_index_that_no_read_uses() {
    // schema 9 added the task objects (the `task` table, `memory.task_id`, `memory_range`, the session, turn and ledger task columns); schema 13 drops them
    // (0028 spec 6 "Removed"), and a fresh database never has them
    let dir = TempDir::new("fresh9");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    for gone in ["task", "memory_range"] {
        assert!(columns(&c, gone).is_empty(), "{gone} does not exist");
    }
    for (table, column) in [("memory", "task_id"), ("session", "task_id"), ("session", "task_epoch"), ("session", "recheck_host"), ("session", "recheck_session"), ("session", "recheck_epoch"), ("session", "recv_rowid"), ("turn", "task_id"), ("turn", "task_epoch"), ("delivery", "task_id")] {
        assert!(columns(&c, table).iter().all(|c| c.0 != column), "{table}.{column} does not exist");
    }
    let idx = index_sql(&c);
    assert!(idx.iter().all(|i| !["memory_held", "task_scope", "memory_task", "task_head"].contains(&i.0.as_str())), "no index of a task object");
    assert!(idx.iter().all(|i| !["memory_ckpt_worktree", "memory_ckpt_branch"].contains(&i.0.as_str())), "schema 16 drops the two checkpoint indexes no read uses");
    let standing = idx.iter().find(|i| i.0 == "standing_order").expect("standing_order");
    assert!(standing.1.contains("(project_id, verified_ms, seq)") && standing.1.contains("standing=1"), "{}", standing.1);
    // the document tables of schema 13 are there instead
    for t in ["handoff", "handoff_item", "handoff_rev", "handoff_event"] {
        assert!(!columns(&c, t).is_empty(), "{t}");
    }
}

/// U133: the prompt delta index holds only the active decisions, and no other index serves it.
fn assert_delta_index(c: &Connection, how: &str) {
    let cols: Vec<String> = c.prepare("SELECT name FROM pragma_index_info('memory_delta') ORDER BY seqno").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(cols, ["project_id", "seq", "host", "session_id", "expires_ms"], "{how}");
    let defs: Vec<String> = c.prepare("SELECT sql FROM sqlite_master WHERE type='index' AND name='memory_delta'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let flat = defs.iter().map(|d| d.replace(' ', "")).collect::<Vec<_>>();
    assert!(flat.len() == 1 && flat[0].contains("kindIN('decision','preference')") && flat[0].contains("state='active'"), "{how}: {defs:?}");
    let on_delta: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='memory' AND sql LIKE '%host%session_id%expires_ms%'", [], |r| r.get(0)).unwrap();
    assert_eq!(on_delta, 1, "{how}: no second index of the same columns");
    assert_eq!(strings(c, "PRAGMA quick_check"), ["ok"], "{how}");
}

/// After every upgrade and a reopening; a new database is looked at in `every_earlier_schema_reaches_12_in_one_open_with_one_backup`.
#[test]
fn memory_delta_is_one_partial_index_of_active_decisions_after_every_upgrade() {
    let dir = TempDir::new("delta-index");
    for n in 1..=10u8 {
        let p = dir.path().join(format!("from{n}.db"));
        {
            let c = at_schema(&p, n);
            if n == 8 {
                let old: String = c.query_row("SELECT sql FROM sqlite_master WHERE name='memory_delta'", [], |r| r.get(0)).unwrap();
                assert!(old.contains("worktree_id"), "the schema 8 fixture carries the old definition: {old}");
            }
        }
        let c = db::open_at_20(&p, None).unwrap();
        assert_delta_index(&c, &format!("from schema {n}"));
        drop(c);
        // reopening changes nothing
        assert_delta_index(&db::open_at_20(&p, None).unwrap(), &format!("from schema {n}, reopened"));
    }
}

// ---- 0020 P1: schema 10 ----

/// Tasks of every kind a user touch can leave, in a schema 9 database: 1 named, 2 grouped, 3 selected by a served task block, 4 the
/// current selection of a session, 5 a delivery that is not a task block (not a touch), 6 nothing, 7 an older selection by a session
/// that no longer names it (not counted, as the owner ruled), 8 a served task block older than the 7-day retention that prune has not
/// deleted yet (not counted; task 3's block is recent and counts).
fn seed_9_tasks(c: &Connection) {
    let now = policy::wall_ms();
    for i in 1..=8i64 {
        c.execute("INSERT INTO task(created_ms, head_id) VALUES (?1, ?2)", params![1000 + i, 500 + i]).unwrap();
    }
    c.execute("UPDATE task SET name = 'a name' WHERE id = 1", []).unwrap();
    c.execute("UPDATE task SET group_id = 6 WHERE id = 2", []).unwrap();
    for (nonce, kind, source, task, served) in [
        ("n3", "prompt", "task", 3, now - D),
        ("n5", "start", "index", 5, now - D),
        ("n7", "prompt", "analysis", 7, now - D),
        ("n8", "prompt", "task", 8, now - 8 * D),
    ] {
        c.execute(
            "INSERT INTO delivery(host, session_id, nonce, kind, source, attempt, served_ms, task_id) VALUES ('codex', 's4', ?1, ?2, ?3, 1, ?5, ?4)",
            params![nonce, kind, source, task, served],
        )
        .unwrap();
    }
    c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, task_id) VALUES ('codex','s4','w','p','x',0,0,0,0,4)", []).unwrap();
    c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex','s0','w','p','x',0,0,0,0)", []).unwrap();
}

#[test]
fn schema_9_migrates_to_10_once_keeping_every_row_and_backfilling_the_user_touches() {
    let dir = TempDir::new("m10");
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let p = dir.path().join("m.db");
    let (queries, before) = {
        let c = at_schema(&p, 9);
        seed_9_tasks(&c);
        insert_decision(&c, "p", 1, "t", "kept title", "kept body", 100);
        c.execute("INSERT INTO summary_log(at_ms, host, session_id, backend, outcome, latency_ms) VALUES (5, 'codex', 's4', 'fake', 'written', 3)", []).unwrap();
        let queries: Vec<String> = ["session", "memory", "delivery", "summary_log", "meta"]
            .iter()
            .map(|t| {
                let cols: Vec<String> = columns(&c, t).into_iter().map(|c| c.0).filter(|n| (*t != "meta" || n != "v") && !(*t == "session" && DROPPED_12.iter().any(|d| d.0 == n)) && !GONE_13.contains(&n.as_str())).collect();
                let filter = if *t == "meta" { " WHERE k <> 'schema_version'" } else { "" };
                format!("SELECT {} FROM {t}{filter} ORDER BY rowid", if cols.is_empty() { "k, v".to_string() } else { cols.iter().map(|c| format!("quote({c})")).collect::<Vec<_>>().join(" || '|' || ") })
            })
            .collect();
        let before: Vec<Vec<String>> = queries.iter().map(|q| strings(&c, q)).collect();
        (queries, before)
    };
    assert!(backups(dir.path()).is_empty());
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    // the task table, and with it the backfilled touches, is dropped at the end of schema 13: nothing is left to read them from
    assert!(columns(&c, "task").is_empty());
    assert_eq!(c.query_row::<Option<String>, _, _>("SELECT prompt_sha FROM summary_log", [], |r| r.get(0)).unwrap(), None, "rows of no digest hold NULL");
    for (i, (q, b)) in queries.iter().zip(&before).enumerate() {
        // the columns that existed are as they were (the new ones are not in the queries); the one change is the end of schema 13: a pending ledger row of a
        // task block (source 'task') is withdrawn, and a row of any other source is not
        let want: Vec<String> = if i == 2 { b.iter().map(|r| if r.contains("|'task'|") { r.replace("'pending'", "'withdrawn'") } else { r.clone() }).collect() } else { b.clone() };
        assert_eq!(&strings(&c, q), &want, "{q}");
    }
    for t in ["session", "memory", "delivery", "task", "summary_log"] {
        assert_eq!(columns(&c, t), columns(&fresh, t), "{t}: the migrated table is the schema's");
    }
    assert_eq!(index_sql(&c), index_sql(&fresh));
    drop(c);
    let b = backups(dir.path());
    assert_eq!(b.len(), 1, "{b:?}");
    assert!(b[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v9-"), "{b:?}");
    drop(db::open_at_20(&p, None).unwrap());
    assert_eq!(backups(dir.path()).len(), 1, "a current store opens without a new backup");
    let old = Connection::open(&b[0]).unwrap();
    assert_eq!(db::meta_get(&old, "schema_version").unwrap().as_deref(), Some("9"), "the backup is the way back");
    assert!(columns(&old, "task").iter().all(|c| c.0 != "touched_ms"));
}

#[test]
fn many_openers_of_a_schema_9_database_migrate_to_10_once() {
    let dir = TempDir::new("race10");
    let p = dir.path().join("m.db");
    {
        let c = at_schema(&p, 9);
        seed_9_tasks(&c);
    }
    let gate = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    gate.wait();
                    db::open_at_20(&p, None).map(drop)
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
    });
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert!(columns(&c, "task").is_empty(), "the task table is gone once, whichever opener ran the migration");
    assert_eq!(backups(dir.path()).len(), 1, "one migration, one backup: a loser removes the backup it made");
}

#[test]
fn a_failed_schema_10_migration_rolls_back_whole_and_a_retry_succeeds() {
    let dir = TempDir::new("fail10");
    let p = dir.path().join("m.db");
    {
        let c = at_schema(&p, 9);
        seed_9_tasks(&c);
        // the first statement of the migration succeeds (the index is rebuilt), the next fails: it must all roll back
        c.execute_batch("ALTER TABLE task ADD COLUMN touched_ms INTEGER;").unwrap();
    }
    assert!(db::open_at_20(&p, None).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("9"), "rolled back");
        assert!(columns(&c, "summary_log").iter().all(|c| c.0 != "prompt_sha"));
        assert!(index_sql(&c).contains(&("memory_ckpt_worktree".to_string(), "CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, (expires_ms = 253402300799999), seq, expires_ms, task_id) WHERE kind='checkpoint' AND state='active'".to_string())), "the schema 9 index again");
        c.execute_batch("ALTER TABLE task DROP COLUMN touched_ms;").unwrap();
    }
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert!(columns(&c, "task").is_empty());
}

#[test]
fn schema_10_reads_the_checkpoints_of_a_migrated_store_in_their_old_order() {
    // rows written before the change have equal write and work time: the new index orders them exactly as seq did
    let dir = TempDir::new("order10");
    let p = dir.path().join("m.db");
    let ids = {
        let c = at_schema(&p, 9);
        (1..=5i64).map(|i| legacy_cp(&c, i, "w", "s", &format!("g{i}"), &[], &[], 1_000 + i, 9_000_000_000_000)).collect::<Vec<_>>()
    };
    let c = db::open_at_20(&p, None).unwrap();
    let by_work: Vec<i64> = c
        .prepare("SELECT id FROM memory WHERE project_id = 'p' AND worktree_id = 'w' AND kind = 'checkpoint' AND state = 'active' AND (expires_ms = 253402300799999) = 0 ORDER BY occurred_ms DESC, seq DESC")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(by_work, ids.iter().rev().copied().collect::<Vec<_>>());
}

// ---- 0022 P1: schema 11 ----

fn names(c: &Connection, table: &str) -> Vec<String> {
    columns(c, table).into_iter().map(|c| c.0).collect()
}

#[test]
fn a_fresh_database_has_the_schema_11_turn_tables_the_legacy_column_and_their_indexes() {
    let dir = TempDir::new("fresh11");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(columns(&c, "session").iter().rev().nth(6).map(|c| c.0.as_str()), Some("legacy"), "schema 11's column comes before schema 13's three");
    assert_eq!(columns(&c, "session").iter().rev().nth(3).map(|c| (c.2, c.3.clone())), Some((1, Some("0".to_string()))), "NOT NULL DEFAULT 0");
    let turn = names(&c, "turn");
    for want in [
        "host", "session_id", "turn", "rid", "prompt", "prompt_spans", "answer", "answer_spans", "quiet", "captured_ms", "closed_ms", "version",
        "worktree_id", "close_gen", "close_end", "stop_worktree", "stop_branch", "stop_head", "anchor", "anchor_path", "malformed", "retry_unit",
    ] {
        assert!(turn.iter().any(|n| n == want), "turn.{want}");
    }
    assert!(!turn.iter().any(|n| n == "task_id" || n == "task_epoch"), "the task columns of schema 9 are dropped again");
    assert_eq!(names(&c, "turn_mark"), ["host", "session_id", "rid", "expires_ms"]);
    // keyed (host, session, turn), each with the session foreign key and its cascade
    let key = |t: &str| -> Vec<String> { columns(&c, t).into_iter().filter(|c| c.4 > 0).map(|c| c.0).collect() };
    assert_eq!(key("turn"), ["host", "session_id", "turn"]);
    assert_eq!(key("turn_mark"), ["host", "session_id", "rid"]);
    for t in ["turn", "turn_mark"] {
        let mut st = c.prepare(&format!("PRAGMA foreign_key_list({t})")).unwrap();
        let fks: Vec<(String, String)> = st.query_map([], |r| Ok((r.get(2)?, r.get(6)?))).unwrap().map(Result::unwrap).collect();
        assert!(fks.len() == 2 && fks.iter().all(|f| f.0 == "session" && f.1 == "CASCADE"), "{t}: {fks:?}");
    }
    for i in ["turn_newest", "turn_unattributed"] {
        let n: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND name=?1", [i], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "index {i}");
    }
    assert_eq!(count(&c, "SELECT count(*) FROM turn") + count(&c, "SELECT count(*) FROM turn_mark"), 0);
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// A schema 10 session row with the given extra assignments.
fn session10(c: &Connection, sid: &str, set: &str) {
    c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex', ?1, 'w', 'p', 'c', 1, 1, 3, 7)", [sid]).unwrap();
    if !set.is_empty() {
        c.execute(&format!("UPDATE session SET {set} WHERE session_id=?1"), [sid]).unwrap();
    }
}

#[test]
fn schema_10_migrates_to_11_flagging_each_session_with_a_stored_path_or_active_legacy_state_and_keeping_every_row() {
    let dir = TempDir::new("legacy11");
    let p = dir.path().join("m.db");
    let flagged = [
        ("path", "transcript_path='C:/x/a.jsonl', summary_offset=100"),
        ("path_at_start", "transcript_path='C:/x/b.jsonl', summary_offset=0"),
        ("null_position", "summary_offset=NULL"),
        ("pending", "pending_ms=5"),
        ("split", "summary_more=1"),
        ("item", "summary_item=2"),
        ("record", "summary_record_sha='ab'"),
        ("retry", "retry_ms=9"),
        ("retry_reason", "retry_reason='x'"),
        ("fault", "fault_phase='sample'"),
        ("fault_end", "fault_end_offset=4"),
        ("hold", "hold_reason='input'"),
        ("block", "block_len=3"),
        ("offset_only", "summary_offset=50"),
    ];
    {
        let c = at_schema(&p, 10);
        for (sid, set) in flagged {
            session10(&c, sid, set);
        }
        // nothing legacy to read: no path, the start position, no state of any kind
        session10(&c, "clean", "");
        c.execute("INSERT INTO meta(k, v) VALUES ('next_seq', '99') ON CONFLICT(k) DO UPDATE SET v=excluded.v", []).unwrap();
    }
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    let flags: std::collections::BTreeMap<String, i64> = {
        let mut st = c.prepare("SELECT session_id, legacy FROM session").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    for (sid, _) in flagged {
        assert_eq!(flags[sid], 1, "{sid}");
    }
    assert_eq!(flags["clean"], 0);
    // ids, positions and sequence numbers are as they were
    assert_eq!(strings(&c, "SELECT json_array(session_id, hook_seq, cursor_seq, summary_offset, pending_ms) FROM session WHERE session_id IN ('path', 'null_position') ORDER BY session_id"), [r#"["null_position",7,3,null,null]"#, r#"["path",7,3,100,null]"#]);
    assert_eq!(db::meta_get(&c, "next_seq").unwrap().as_deref(), Some("99"));
    assert_eq!(count(&c, "SELECT count(*) FROM turn") + count(&c, "SELECT count(*) FROM turn_mark"), 0);
    assert_eq!(backups(dir.path()).len(), 1, "the pre-migration copy");
    // a reopen changes nothing
    drop(c);
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(count(&c, "SELECT sum(legacy) FROM session"), flagged.len() as i64);
    assert_eq!(backups(dir.path()).len(), 1);
}

#[test]
fn a_failed_schema_11_migration_rolls_back_whole_and_a_retry_succeeds() {
    let dir = TempDir::new("fail11");
    let p = dir.path().join("m.db");
    {
        let c = at_schema(&p, 10);
        session10(&c, "a", "transcript_path='C:/x/a.jsonl'");
        // the tables of the migration are made first, the column's statement then fails: it must all roll back
        c.execute_batch("ALTER TABLE session ADD COLUMN legacy INTEGER NOT NULL DEFAULT 0;").unwrap();
    }
    assert!(db::open_at_20(&p, None).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("10"), "rolled back");
        assert!(names(&c, "turn").is_empty() && names(&c, "turn_mark").is_empty(), "no table of schema 11 stays");
        c.execute_batch("ALTER TABLE session DROP COLUMN legacy;").unwrap();
    }
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(count(&c, "SELECT legacy FROM session WHERE session_id='a'"), 1);
}

#[test]
fn many_openers_of_a_schema_10_database_migrate_to_11_once() {
    let dir = TempDir::new("race11");
    let p = dir.path().join("m.db");
    {
        let c = at_schema(&p, 10);
        session10(&c, "a", "transcript_path='C:/x/a.jsonl', summary_offset=5");
    }
    let gate = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    gate.wait();
                    db::open_at_20(&p, None).map(drop)
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
    });
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(strings(&c, "SELECT json_array(session_id, summary_offset, legacy) FROM session"), [r#"["a",5,1]"#]);
    assert_eq!(backups(dir.path()).len(), 1, "one migration, one backup: a loser removes the backup it made");
}

// ---- 0022 P3: summary_log.dropped_turns (schema 11, unreleased) ----

#[test]
fn a_fresh_schema_11_summary_log_ends_with_the_nullable_dropped_turns_integer() {
    let dir = TempDir::new("fresh-dropped");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    let log = columns(&c, "summary_log");
    // schema 15's four counts and schema 20's three follow it
    let dropped = &log[log.len() - 8];
    assert_eq!((dropped.0.as_str(), dropped.1.as_str(), dropped.2, dropped.3.clone()), ("dropped_turns", "INTEGER", 0, None), "one nullable INTEGER without a default, after prompt_sha: {log:?}");
    assert_eq!((log[log.len() - 9].0.as_str(), log[log.len() - 9].1.as_str()), ("prompt_sha", "TEXT"), "schema 10's digest of a call's prompt");
    c.execute("INSERT INTO summary_log(at_ms, host, session_id, outcome) VALUES (1, 'codex', 's', 'skipped_legacy')", []).unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM summary_log WHERE dropped_turns IS NULL"), 1, "an unrelated row leaves it NULL");
}

#[test]
fn schema_10_migrates_to_11_adding_dropped_turns_with_every_existing_row_null_and_unchanged() {
    let dir = TempDir::new("migrate-dropped");
    let p = dir.path().join("m.db");
    {
        let c = at_schema(&p, 10);
        assert!(!names(&c, "summary_log").iter().any(|n| n == "dropped_turns"), "the fixture is schema 10");
        c.execute_batch(
            "INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms, prompt_sha) VALUES (10,'claude','a','codex','m','written',5,6,7,8,'abcd');
             INSERT INTO summary_log(at_ms, host, session_id, outcome) VALUES (11,'codex','b','skipped_stale');",
        )
        .unwrap();
    }
    let c = db::open_at_20(&p, None).unwrap();
    let log = names(&c, "summary_log");
    assert_eq!(log[log.len() - 8], "dropped_turns", "schema 15's four counts and schema 20's three follow it: {log:?}");
    assert_eq!(count(&c, "SELECT count(*) FROM summary_log WHERE dropped_turns IS NULL"), 2, "no existing row gets a value");
    assert_eq!(
        strings(&c, "SELECT json_array(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms, prompt_sha) FROM summary_log ORDER BY at_ms"),
        [r#"[10,"claude","a","codex","m","written",5,6,7,8,"abcd"]"#, r#"[11,"codex","b",null,null,"skipped_stale",null,null,null,null,null]"#]
    );
    // the same store migrated and written again keeps the column's meaning
    c.execute("INSERT INTO summary_log(at_ms, host, session_id, outcome, dropped_turns) VALUES (12, 'codex', 'b', 'dropped_old', 3)", []).unwrap();
    assert_eq!(count(&c, "SELECT sum(dropped_turns) FROM summary_log"), 3);
}

#[test]
fn a_schema_11_migration_that_fails_leaves_no_dropped_turns_column_behind() {
    let dir = TempDir::new("fail-dropped");
    let p = dir.path().join("m.db");
    {
        let c = at_schema(&p, 10);
        c.execute_batch("ALTER TABLE session ADD COLUMN legacy INTEGER NOT NULL DEFAULT 0;").unwrap();
    }
    assert!(db::open_at_20(&p, None).is_err());
    let c = Connection::open(&p).unwrap();
    assert!(!names(&c, "summary_log").iter().any(|n| n == "dropped_turns"), "rolled back with the rest of the migration");
}

// ---- 0023 P3: schema 12 ----

/// The `session` columns of the summarizer state that stay (legacy completion, live retry and hold, wait episode).
const KEPT_7: [&str; 8] = ["summary_item", "retry_reason", "hold_reason", "hold_record_sha", "hold_settings_sha", "wait_id", "wait_reason", "wait_ack_id"];

fn assert_schema_12_shape(c: &Connection, what: &str) {
    assert_eq!(db::meta_get(c, "schema_version").unwrap().as_deref(), Some("20"), "{what}");
    let session = names(c, "session");
    for (d, _) in DROPPED_12 {
        assert!(!session.iter().any(|n| n == d), "{what}: {d} is dropped");
    }
    for k in KEPT_7.into_iter().chain(["retry_ms", "fails", "pending_ms", "handoff", "turn_gen", "legacy", "hold_reason"]) {
        assert!(session.iter().any(|n| n == k), "{what}: {k} stays");
    }
    let idx: BTreeSet<String> = index_sql(c).into_iter().map(|i| i.0).collect();
    assert!(!idx.contains("summary_log_session"), "{what}: the per-session call index is dropped");
    assert!(idx.contains("summary_log_at"), "{what}: the time index stays");
}

#[test]
fn schema_10_migrates_to_12_dropping_the_columns_and_index_and_keeping_the_kept_state() {
    let dir = TempDir::new("migrate12");
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let p = dir.path().join("m.db");
    {
        let c = at_schema(&p, 10);
        c.execute_batch(
            "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, pending_ms, retry_ms, fails)
               VALUES ('claude','a','w','p','C:/r',1,2,3,5,77,88,4);
             UPDATE session SET summary_item=4, summary_record_sha='sha-a', summary_more=1, retry_reason='transient', block_len=99, block_parser=3,
               fault_end_offset=500, fault_end_item=2, fault_prefix=1, fault_backend='codex', fault_phase='sample', hold_reason='input',
               hold_record_sha='h1', hold_settings_sha='h2', open_call_ms=7, wait_id=55, wait_reason='transient', wait_day=20000,
               wait_issued_day=20000, wait_ack_id=55, wait_ack_day=20000;",
        )
        .unwrap();
        assert!(names(&c, "session").iter().any(|n| n == "wait_day"), "the fixture still has the columns");
    }
    let c = db::open_at_20(&p, None).unwrap();
    assert_schema_12_shape(&c, "migrated");
    assert_eq!(columns(&c, "session"), columns(&fresh, "session"), "the migrated table is the schema's, column for column");
    assert_eq!(index_sql(&c), index_sql(&fresh), "the same indexes, definition for definition");
    assert_eq!(
        strings(&c, "SELECT json_array(summary_item, retry_reason, hold_reason, hold_record_sha, hold_settings_sha, wait_id, wait_reason, wait_ack_id, retry_ms, fails, pending_ms, legacy) FROM session"),
        [r#"[4,"transient","input","h1","h2",55,"transient",55,88,4,77,1]"#],
        "the kept state is untouched and the session stays legacy"
    );
    drop(c);
    let b = backups(dir.path());
    assert_eq!(b.len(), 1, "{b:?}");
    let old = Connection::open(&b[0]).unwrap();
    assert_eq!(db::meta_get(&old, "schema_version").unwrap().as_deref(), Some("10"), "the backup is the way back");
    assert!(names(&old, "session").iter().any(|n| n == "wait_day"), "the backup still holds the dropped columns");
}

#[test]
fn a_failed_schema_12_migration_rolls_back_whole_and_a_retry_succeeds() {
    // an index on the last dropped column makes the last statement fail after the others were done; from 11 and from 10 (where schema 11's
    // own steps ran first in the same transaction) the whole migration must roll back
    for from in [11u8, 10] {
        let dir = TempDir::new("fail12");
        let p = dir.path().join("m.db");
        {
            let c = at_schema(&p, from);
            session10(&c, "a", "summary_offset=5, retry_ms=9, wait_id=3");
            c.execute_batch("CREATE INDEX blocks_the_drop ON session(wait_ack_day);").unwrap();
        }
        assert!(db::open_at_20(&p, None).is_err(), "from {from}");
        {
            let c = Connection::open(&p).unwrap();
            assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some(from.to_string().as_str()), "from {from}: rolled back");
            let session = names(&c, "session");
            for (d, _) in DROPPED_12 {
                assert!(session.iter().any(|n| n == d), "from {from}: {d} is back");
            }
            assert!(index_sql(&c).iter().any(|i| i.0 == "summary_log_session"), "from {from}: the dropped index is back");
            assert_eq!(names(&c, "turn").is_empty(), from == 10, "from {from}: schema 11's tables belong to the same transaction");
            c.execute_batch("DROP INDEX blocks_the_drop;").unwrap();
        }
        let c = db::open_at_20(&p, None).unwrap();
        assert_schema_12_shape(&c, "retried");
        assert_eq!(strings(&c, "SELECT json_array(session_id, summary_offset, retry_ms, wait_id) FROM session"), [r#"["a",5,9,3]"#], "from {from}");
    }
}

#[test]
fn many_openers_of_a_schema_11_database_migrate_to_12_once() {
    let dir = TempDir::new("race12");
    let p = dir.path().join("m.db");
    {
        let c = at_schema(&p, 11);
        session10(&c, "a", "summary_offset=5, retry_ms=9, wait_id=3");
    }
    let gate = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    gate.wait();
                    db::open_at_20(&p, None).map(drop)
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
    });
    let c = db::open_at_20(&p, None).unwrap();
    assert_schema_12_shape(&c, "raced");
    assert_eq!(strings(&c, "SELECT json_array(session_id, summary_offset, retry_ms, wait_id) FROM session"), [r#"["a",5,9,3]"#]);
    assert_eq!(backups(dir.path()).len(), 1, "one migration, one backup: a loser removes the backup it made");
}

// ---- 0028 P2: the end of schema 13 ----

/// Source rows of a schema 12 ledger: (source, state) pairs; each is its own session row-less ledger entry (the ledger has no foreign key).
const LEDGER_12: [(&str, &str); 8] = [
    ("task", "pending"),
    ("task", "missed"),
    ("task", "delivered"),
    ("finished", "pending"),
    ("finished", "missed"),
    ("finished", "lost"),
    ("resume", "pending"),
    ("resume", "missed"),
];

/// A schema 12 store as the retired writer left it, with the settings file beside it asking for ten days: two unfinished checkpoints of worktree `w`
/// (each heads its own open task, so each holds the protected sentinel), one finished checkpoint of `f`, ledger rows of every source and state of
/// `LEDGER_12`, one `notice_seen` row of each kind, and the `meta` keys of the retired segregation, restoration and task control (and neighbours that
/// must stay). Returns (the home folder, the wall clock the rows are relative to, the ids of the two held heads).
fn store_12(dir: &TempDir) -> (std::path::PathBuf, i64, [i64; 2]) {
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    membaton::settings::set(&home, "retention.checkpoint", "10d").unwrap();
    let at = policy::wall_ms();
    let c = db::open_at_20(&home.join("membaton.db"), None).unwrap();
    policy::clock(&c, at).unwrap();
    // the held heads: A (deadline in 30 days, later than the setting) and B (deadline in 3 days, earlier than it)
    let a = common::Legacy { open: &["A is still open"], expires_ms: Some(at + 30 * D), ..common::Legacy::new("s1", "Goal of A", &[]) }.seed(&c, at - D);
    let b = common::Legacy { open: &["B is still open"], expires_ms: Some(at + 3 * D), ..common::Legacy::new("s2", "Goal of B", &[]) }.seed(&c, at - 2 * D);
    common::Legacy { worktree: "f", expires_ms: Some(at + 20 * D), ..common::Legacy::new("s3", "Finished goal", &[]) }.seed(&c, at - D);
    add_task_objects(&c);
    hold_unfinished(&c);
    for (i, (source, state)) in LEDGER_12.iter().enumerate() {
        c.execute(
            "INSERT INTO delivery(host, session_id, nonce, kind, source, attempt, served_ms, state, task_id) VALUES ('codex', 's1', ?1, 'prompt', ?2, 1, ?3, ?4, 1)",
            params![format!("n{i}"), source, at - i as i64, state],
        )
        .unwrap();
    }
    for kind in ["expiry", "handoff", "standing"] {
        c.execute("INSERT INTO notice_seen(host, scope_id, kind, mark) VALUES ('codex', 'p', ?1, 5)", [kind]).unwrap();
    }
    for k in ["seg_9001", "seg_zz", "rst_9001", "ctlr_abc", "ctlx_def", "seg", "segment", "sega", "rst", "ctlz", "ctl_r", "summary_open_codex_zz"] {
        c.execute("INSERT INTO meta(k, v) VALUES (?1, 'x')", [k]).unwrap();
    }
    to_schema_12(&c);
    (home, at, [a, b])
}

const LEGACY_META_GONE: [&str; 5] = ["seg_9001", "seg_zz", "rst_9001", "ctlr_abc", "ctlx_def"];

/// What the end of schema 13 leaves, read on the migrated store.
fn assert_end_of_13(c: &Connection, at: i64, lo: i64, hi: i64, held: [i64; 2], rows: &[String], fresh: &Connection) {
    assert_eq!(db::meta_get(c, "schema_version").unwrap().as_deref(), Some("20"));
    // no document is made, whatever the live and held checkpoints: a worktree's document begins with its first edit (0029)
    assert_eq!(count(c, "SELECT (SELECT count(*) FROM handoff) + (SELECT count(*) FROM handoff_item) + (SELECT count(*) FROM handoff_rev) + (SELECT count(*) FROM handoff_event)"), 0);
    assert!(membaton::handoff::load(c, "p", "w").unwrap().is_none() && membaton::handoff::load(c, "p", "f").unwrap().is_none());
    // the held rows: max(their own deadline, now + retention.checkpoint from the settings file beside the database), no sentinel left
    let ten = 10 * D;
    let a: i64 = c.query_row("SELECT expires_ms FROM memory WHERE id=?1", [held[0]], |r| r.get(0)).unwrap();
    let b: i64 = c.query_row("SELECT expires_ms FROM memory WHERE id=?1", [held[1]], |r| r.get(0)).unwrap();
    assert_eq!(a, at + 30 * D, "a deadline later than now + retention stays");
    assert!(b >= lo + ten && b <= hi + ten, "a deadline earlier than now + retention becomes now + retention (10 days): {} days", (b - at) / D);
    assert_eq!(c.query_row::<i64, _, _>("SELECT count(*) FROM memory WHERE expires_ms >= 253402300799999", [], |r| r.get(0)).unwrap(), 0);
    // every other column of every memory row, and the finished row's expiry, are as they were
    assert_eq!(strings(c, LEGACY_ROWS), rows, "no memory row changes but the two expiries");
    assert_eq!(c.query_row::<i64, _, _>("SELECT expires_ms FROM memory WHERE worktree_id='f'", [], |r| r.get(0)).unwrap(), at + 20 * D);
    // pending and missed rows of a task or finished block are withdrawn; delivered, lost and every other source are untouched
    let ledger = strings(c, "SELECT source || ':' || state FROM delivery ORDER BY rowid");
    let want: Vec<String> = LEDGER_12.iter().map(|(s, st)| format!("{s}:{}", if matches!(*s, "task" | "finished") && matches!(*st, "pending" | "missed") { "withdrawn" } else { st })).collect();
    assert_eq!(ledger, want);
    assert_eq!(strings(c, "SELECT kind FROM notice_seen ORDER BY kind"), ["expiry", "standing"], "the handoff expiry notice rows go");
    let meta = strings(c, "SELECT k FROM meta WHERE k IN ('seg_9001','seg_zz','rst_9001','ctlr_abc','ctlx_def','seg','segment','sega','rst','ctlz','ctl_r','summary_open_codex_zz') ORDER BY k");
    assert_eq!(meta, ["ctl_r", "ctlz", "rst", "seg", "sega", "segment", "summary_open_codex_zz"], "only the retired keys go ({LEGACY_META_GONE:?}); a neighbour stays");
    // the task objects, columns and indexes are gone, and the tables are the fresh schema's
    for gone in ["task", "memory_range"] {
        assert!(columns(c, gone).is_empty(), "{gone}");
    }
    for t in ["session", "memory", "delivery", "turn", "notice_seen"] {
        assert_eq!(columns(c, t), columns(fresh, t), "{t}: the migrated table is the schema's");
    }
    assert_eq!(index_sql(c), index_sql(fresh));
    assert_eq!(strings(c, "SELECT json_array(\"table\", rowid) FROM pragma_foreign_key_check"), Vec::<String>::new());
    assert_eq!(strings(c, "PRAGMA integrity_check"), ["ok"]);
}

#[test]
fn schema_12_migrates_to_13_making_no_document_dropping_the_task_objects_and_releasing_the_held_heads_and_the_ledger_and_meta_rows_of_the_retired_features() {
    let dir = TempDir::new("m13");
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let (home, at, held) = store_12(&dir);
    let p = home.join("membaton.db");
    let rows = {
        let c = Connection::open(&p).unwrap();
        // the fixture is schema 12 with its task objects: each unfinished head holds the sentinel under its own task
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("12"));
        assert_eq!(count(&c, "SELECT count(*) FROM task"), 2);
        assert_eq!(count(&c, "SELECT count(*) FROM memory WHERE expires_ms = 253402300799999"), 2);
        strings(&c, LEGACY_ROWS)
    };
    let (lo, c, hi) = (policy::wall_ms(), db::open_at_20(&p, None).unwrap(), policy::wall_ms());
    assert_end_of_13(&c, at, lo, hi, held, &rows, &fresh);
    let log = std::fs::read_to_string(home.join("logs").join("hook.log")).unwrap_or_default();
    assert!(!log.contains("schema 13"), "the migration writes no log line: {log}");
    drop(c);
    let b = backups(&home);
    assert_eq!(b.len(), 1, "{b:?}");
    assert!(b[0].file_name().unwrap().to_string_lossy().starts_with("membaton.db.v12-"), "{b:?}");
    // a current store opens without a new backup and changes nothing
    let c = db::open_at_20(&p, None).unwrap();
    assert_end_of_13(&c, at, lo, hi, held, &rows, &fresh);
    assert_eq!(backups(&home).len(), 1);
}

#[test]
fn a_schema_13_migration_that_fails_at_the_drops_rolls_back_the_release_and_the_withdrawals_and_a_retry_does_them_once() {
    let dir = TempDir::new("fail13");
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let (home, at, held) = store_12(&dir);
    let p = home.join("membaton.db");
    let rows = {
        let c = Connection::open(&p).unwrap();
        // the last drop of the end of schema 13 but two fails, after the release, the withdrawals, the deletions and the earlier drops
        c.execute_batch("ALTER TABLE session DROP COLUMN recheck_epoch;").unwrap();
        strings(&c, LEGACY_ROWS)
    };
    assert!(db::open_at_20(&p, None).is_err());
    {
        let c = Connection::open(&p).unwrap();
        assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("12"), "rolled back");
        assert!(columns(&c, "handoff").is_empty() && columns(&c, "handoff_rev").is_empty(), "no handoff table is left");
        assert_eq!(count(&c, "SELECT count(*) FROM task"), 2);
        assert_eq!(count(&c, "SELECT count(*) FROM memory WHERE expires_ms = 253402300799999"), 2, "the holds are still held");
        assert_eq!(strings(&c, LEGACY_ROWS), rows);
        let ledger = strings(&c, "SELECT source || ':' || state FROM delivery ORDER BY rowid");
        assert_eq!(ledger, LEDGER_12.iter().map(|(s, st)| format!("{s}:{st}")).collect::<Vec<_>>(), "no row is withdrawn");
        assert_eq!(count(&c, "SELECT count(*) FROM notice_seen WHERE kind = 'handoff'"), 1);
        assert_eq!(count(&c, "SELECT count(*) FROM meta WHERE k IN ('seg_9001', 'rst_9001', 'ctlr_abc', 'ctlx_def')"), 4);
        assert!(columns(&c, "memory").iter().any(|c| c.0 == "task_id"));
        c.execute_batch("ALTER TABLE session ADD COLUMN recheck_epoch INTEGER;").unwrap();
    }
    let (lo, c, hi) = (policy::wall_ms(), db::open_at_20(&p, None).unwrap(), policy::wall_ms());
    assert_end_of_13(&c, at, lo, hi, held, &rows, &fresh);
}

// ---- 0034 P1: schema 14 ----

/// A schema 13 store with rows in every table the migration builds again or fills, values other than the default in the columns it copies, the id sequence ahead of the last row, and a settings
/// file beside it asking for ten days of handoff retention and two of grace. Returns (the home folder, the wall clock the rows are relative to).
fn store_13(dir: &TempDir) -> (std::path::PathBuf, i64) {
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    membaton::settings::set(&home, "retention.checkpoint", "10d").unwrap();
    membaton::settings::set(&home, "retention.grace", "2d").unwrap();
    let at = policy::wall_ms();
    let c = db::open_at_20(&home.join("membaton.db"), None).unwrap();
    policy::clock(&c, at).unwrap();
    let a1 = insert_decision(&c, "p", 101, "a", "first of a", "one", at + 90 * D);
    c.execute("UPDATE memory SET state='superseded', state_changed_ms=1 WHERE id=?1", [a1]).unwrap();
    let a2 = insert_decision(&c, "p", 102, "a", "head of a", "two", at + 90 * D);
    let s = insert_decision(&c, "p", 103, "s", "standing", "three", policy::STANDING_EXPIRES);
    c.execute("UPDATE memory SET standing=1, attest_sha='x' WHERE id=?1", [s]).unwrap();
    let u = insert_decision(&c, "p", 104, "u", "from the CLI", "four", at + 90 * D);
    c.execute("UPDATE memory SET trust='user', host='cli', session_id=NULL WHERE id=?1", [u]).unwrap();
    insert_decision(&c, "q", 105, "a", "other project", "five", at + 90 * D);
    let cp = common::Legacy::new("s1", "an old checkpoint", &[a2]).seed(&c, at - D);
    c.execute("INSERT INTO decision_attest(memory_id, session_sha, first_ms, attest_sha) VALUES (?1, 'h', 1, 'd')", [a2]).unwrap();
    c.execute("INSERT INTO decision_flag(memory_id, kind, at_ms) VALUES (?1, 'age', 1)", [s]).unwrap();
    c.execute("INSERT INTO tombstone(project_id, key_type, key, at_ms, until_ms) VALUES ('p', 'topic', 'gone', 5, ?1)", [at + D]).unwrap();
    // an event key in its stored form, which the scrub at open leaves as it is
    c.execute("INSERT INTO tombstone(project_id, key_type, key, at_ms, until_ms) VALUES ('p', 'event', ?1, 6, ?2)", params![format!("sha256:{}", "a".repeat(64)), at + 2 * D]).unwrap();
    let forgotten = insert_decision(&c, "p", 107, "f", "forgotten", "seven", at + 90 * D);
    c.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=id, state_changed_ms=2 WHERE id=?1", [forgotten]).unwrap();
    let retired = insert_decision(&c, "p", 108, "r", "retired", "eight", at + 90 * D);
    c.execute("UPDATE memory SET state='superseded', state_changed_ms=3, retired_ms=4, decision_retired=1 WHERE id=?1", [retired]).unwrap();
    c.execute("UPDATE memory SET event_id='event-of-a', payload_sha='payload', evidence='{\"file\":\"a.txt\"}' WHERE id=?1", [a2]).unwrap();
    c.execute("UPDATE memory SET head_sha='0123abc' WHERE id=?1", [cp]).unwrap();
    c.execute("UPDATE memory SET standing_note='weak_source' WHERE id=?1", [s]).unwrap();
    let gone = insert_decision(&c, "p", 106, "z", "deleted", "six", at + D);
    assert!(gone > cp);
    c.execute("DELETE FROM memory WHERE id=?1", [gone]).unwrap();
    // document w: a goal edited long ago, an entry edited long ago and one edited now, expiring as a whole in 9 days; v holds nothing
    for (w, goal, goal_ms, updated, expires) in [("w", "the goal", Some(at - 30 * D), at - D, at + 9 * D), ("v", "", None, at - 3 * D, at + 7 * D)] {
        c.execute(
            "INSERT INTO handoff(worktree_id, project_id, goal, goal_host, goal_ms, revision, base_rev, updated_ms, expires_ms, host) VALUES (?1, 'p', ?2, 'codex', ?3, 1, 1, ?4, ?5, 'codex')",
            params![w, goal, goal_ms, updated, expires],
        )
        .unwrap();
    }
    for (id, written) in [(100, at - 30 * D), (101, at - D)] {
        c.execute("INSERT INTO handoff_item(id, work_id, section, text, host, written_ms) VALUES (?1, (SELECT id FROM handoff WHERE worktree_id='w'), 'open', 'an item', 'codex', ?2)", params![id, written]).unwrap();
    }
    to_schema_13(&c);
    assert!(count(&c, "SELECT seq FROM sqlite_sequence WHERE name='memory'") > count(&c, "SELECT max(id) FROM memory"));
    (home, at)
}

/// Every column of schema 13's `memory`.
const ROWS_13: &str = "SELECT json_array(id, seq, project_id, worktree_id, kind, topic_key, title, body, norm_text, fts_text, trust, state, forgotten_from,
  forget_root_id, revision, chain_created_ms, host, session_id, event_id, payload_sha, branch, head_sha, evidence, occurred_ms, verified_ms,
  created_ms, expires_ms, state_changed_ms, retired_ms, standing, attest_sha, standing_note, decision_retired) FROM memory ORDER BY id";
const TOMBSTONES_13: &str = "SELECT json_array(project_id, key_type, key, at_ms, until_ms) FROM tombstone ORDER BY project_id, key_type, key";
const CHILDREN_13: &str = "SELECT json_array((SELECT count(*) FROM memory_source), (SELECT count(*) FROM decision_attest), (SELECT count(*) FROM decision_flag), (SELECT count(*) FROM tombstone))";

#[test]
fn schema_13_migrates_to_14_keeping_rows_ids_the_sequence_children_and_the_index() {
    let dir = TempDir::new("m14");
    let (home, at) = store_13(&dir);
    let p = home.join("membaton.db");
    let (rows, tombstones, children, sequence) = {
        let c = Connection::open(&p).unwrap();
        (strings(&c, ROWS_13), strings(&c, TOMBSTONES_13), strings(&c, CHILDREN_13), count(&c, "SELECT seq FROM sqlite_sequence WHERE name='memory'"))
    };
    assert_eq!(children, ["[1,1,1,2]"]);
    let lo = policy::wall_ms();
    let c = db::open_at_20(&p, None).unwrap();
    let hi = policy::wall_ms();
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(pragma(&c, "foreign_keys"), "1");
    assert_eq!(pragma(&fresh, "foreign_keys"), "1");
    assert_eq!(strings(&c, ROWS_13), rows);
    assert_eq!(strings(&c, TOMBSTONES_13), tombstones);
    assert_eq!(strings(&c, CHILDREN_13), children);
    assert_eq!(count(&c, "SELECT seq FROM sqlite_sequence WHERE name='memory'"), sequence, "no id is ever used again");
    assert_eq!(insert_decision(&c, "p", 200, "next", "after the migration", "seven", at + D), sequence + 1);
    assert_eq!(count(&c, "SELECT count(*) FROM pragma_foreign_key_check"), 0);
    c.execute("INSERT INTO memory_fts(memory_fts, rank) VALUES ('integrity-check', 1)", []).unwrap();
    for t in ["memory", "tombstone", "scope", "handoff", "handoff_item", "item_anchor", "item_shown"] {
        assert_eq!(columns(&c, t), columns(&fresh, t), "{t}");
    }
    assert_eq!(index_sql(&c), index_sql(&fresh));
    // the chain of a topic, and what each decision was verified by; a checkpoint changes in nothing
    let ids: Vec<i64> = c.prepare("SELECT id FROM memory ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let (a1, a2, s, u, other, cp) = (ids[0], ids[1], ids[2], ids[3], ids[4], ids[5]);
    let of = |id: i64| c.query_row("SELECT thread, verification, words, aside FROM memory WHERE id=?1", [id], |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, i64>(3)?))).unwrap();
    for (id, thread, verification) in [(a1, Some(a1), "unverified"), (a2, Some(a1), "unverified"), (s, Some(s), "confirmed"), (u, Some(u), "confirmed"), (other, Some(other), "unverified")] {
        assert_eq!(of(id), (thread, verification.to_string(), None, 0), "{id}");
    }
    assert_eq!(of(cp).0, None);
    // min(document, max(own edit + retention.checkpoint, now + retention.grace)), and the document holds the latest of them
    let one = |sql: &str| count(&c, sql);
    let old = one("SELECT expires_ms FROM handoff_item WHERE id=100");
    assert!(old >= lo + 2 * D && old <= hi + 2 * D, "an old entry keeps the grace: {}", old - at);
    assert_eq!(one("SELECT goal_expires_ms FROM handoff WHERE worktree_id='w'"), old, "so does an old goal");
    assert_eq!(one("SELECT expires_ms FROM handoff_item WHERE id=101"), at + 9 * D, "never past the document's own");
    assert_eq!(one("SELECT expires_ms FROM handoff WHERE worktree_id='w'"), at + 9 * D);
    assert_eq!(one("SELECT expires_ms FROM handoff WHERE worktree_id='v'"), at - 3 * D + 10 * D, "a document that holds nothing: its last edit");
    assert_eq!(one("SELECT sum(lapsed) FROM handoff"), 0);
    assert_eq!(one("SELECT count(*) FROM sqlite_master WHERE type='trigger' AND name='memory_thread'"), 1, "a new item still gets a chain of its own");
    drop(c);
    assert_eq!(backups(&home).len(), 1);
}

#[test]
fn a_failed_migration_to_14_rolls_back_and_the_older_schema_stays_usable() {
    let dir = TempDir::new("m14-fail");
    let (home, _) = store_13(&dir);
    let p = home.join("membaton.db");
    {
        // an orphan child row: the check before the commit refuses
        let c = Connection::open(&p).unwrap();
        c.execute_batch("PRAGMA foreign_keys=OFF; INSERT INTO decision_flag(memory_id, kind, at_ms) VALUES (999999, 'age', 1);").unwrap();
    }
    let (rows, tombstones) = {
        let c = Connection::open(&p).unwrap();
        (strings(&c, ROWS_13), strings(&c, TOMBSTONES_13))
    };
    assert!(db::open_at_20(&p, None).is_err());
    let c = Connection::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("13"));
    assert_eq!(strings(&c, ROWS_13), rows);
    assert_eq!(strings(&c, TOMBSTONES_13), tombstones);
    assert_eq!(count(&c, "SELECT count(*) FROM sqlite_master WHERE name IN ('item_anchor', 'item_shown', 'memory_14', 'tombstone_14')"), 0);
    c.execute("DELETE FROM decision_flag WHERE memory_id=999999", []).unwrap();
    drop(c);
    assert_eq!(db::meta_get(&db::open_at_20(&p, None).unwrap(), "schema_version").unwrap().as_deref(), Some("20"));
}

#[test]
fn many_openers_of_a_schema_13_database_migrate_to_14_once() {
    let dir = TempDir::new("race14");
    let (home, _) = store_13(&dir);
    let p = home.join("membaton.db");
    let (rows, tombstones) = {
        let c = Connection::open(&p).unwrap();
        (strings(&c, ROWS_13), strings(&c, TOMBSTONES_13))
    };
    let gate = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    gate.wait();
                    db::open_at_20(&p, None).map(drop)
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
    });
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(strings(&c, ROWS_13), rows);
    assert_eq!(strings(&c, TOMBSTONES_13), tombstones);
    assert_eq!(backups(&home).len(), 1, "one migration, one backup: a loser removes the backup it made");
}

// ---- 0041 P1: schema 15 ----

const MEMORY_14: &str = "SELECT json_array(id, seq, project_id, worktree_id, kind, topic_key, title, body, norm_text, fts_text, trust, state, forgotten_from,
  forget_root_id, revision, chain_created_ms, host, session_id, event_id, payload_sha, branch, head_sha, evidence, occurred_ms, verified_ms,
  created_ms, expires_ms, state_changed_ms, retired_ms, standing, attest_sha, standing_note, decision_retired, words, verification, thread,
  aside, conflict_id) FROM memory ORDER BY id";
const SUMMARY_LOG_14: &str = "SELECT json_array(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms, prompt_sha, dropped_turns) FROM summary_log";
const COUNTS_14: &str = "SELECT json_array((SELECT count(*) FROM memory_source), (SELECT count(*) FROM decision_attest), (SELECT count(*) FROM decision_flag),
  (SELECT count(*) FROM tombstone), (SELECT count(*) FROM handoff), (SELECT count(*) FROM handoff_item))";

/// The rows of `store_13` at schema 14, with a row in `summary_log` and no backup beside it.
fn store_14(dir: &TempDir) -> std::path::PathBuf {
    let (home, at) = store_13(dir);
    let c = db::open_at_20(&home.join("membaton.db"), None).unwrap();
    c.execute("INSERT INTO summary_log(at_ms, host, session_id, backend, outcome, latency_ms) VALUES (?1, 'codex', 's1', 'codex', 'written', 5)", [at]).unwrap();
    to_schema_14(&c);
    drop(c);
    for b in backups(&home) {
        std::fs::remove_file(b).unwrap();
    }
    home
}

#[test]
fn schema_14_migrates_to_15_keeping_values_counts_keys_and_the_index() {
    let dir = TempDir::new("m15");
    let home = store_14(&dir);
    let p = home.join("membaton.db");
    let (rows, log, counts) = {
        let c = Connection::open(&p).unwrap();
        (strings(&c, MEMORY_14), strings(&c, SUMMARY_LOG_14), strings(&c, COUNTS_14))
    };
    let c = db::open_at_20(&p, None).unwrap();
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    for x in [&c, &fresh] {
        assert_eq!(db::meta_get(x, "schema_version").unwrap().as_deref(), Some("20"));
        assert_eq!(pragma(x, "foreign_keys"), "1");
    }
    assert_eq!(strings(&c, MEMORY_14), rows);
    assert_eq!(strings(&c, SUMMARY_LOG_14), log);
    assert_eq!(strings(&c, COUNTS_14), counts);
    assert_eq!(count(&c, "SELECT count(*) FROM memory WHERE by_summary<>0 OR source_turn IS NOT NULL OR source_ms IS NOT NULL"), 0);
    assert_eq!(count(&c, "SELECT count(*) FROM summary_log WHERE coalesce(items_stored, items_corrected, items_unchanged, items_refused) IS NOT NULL"), 0);
    assert!(c.execute("UPDATE memory SET by_summary=2", []).is_err(), "0 or 1");
    assert_eq!(count(&c, "SELECT count(*) FROM pragma_foreign_key_check"), 0);
    c.execute("INSERT INTO memory_fts(memory_fts, rank) VALUES ('integrity-check', 1)", []).unwrap();
    for t in ["memory", "summary_log"] {
        assert_eq!(columns(&c, t), columns(&fresh, t), "{t}");
    }
    assert_eq!(index_sql(&c), index_sql(&fresh));
    assert!(index_sql(&c).iter().any(|(n, sql)| n == "memory_summary" && sql.contains("(host, session_id) WHERE by_summary=1")));
    let copies = backups(&home);
    assert!(copies.len() == 1 && copies[0].file_name().unwrap().to_string_lossy().starts_with("membaton.db.v14-"), "{copies:?}");
}

#[test]
fn a_migration_to_15_that_fails_midway_keeps_schema_14_and_the_copy() {
    let dir = TempDir::new("m15-fail");
    let home = store_14(&dir);
    let p = home.join("membaton.db");
    // the last added column is there already: every statement before it has run when this one fails
    Connection::open(&p).unwrap().execute_batch("ALTER TABLE summary_log ADD COLUMN items_refused INTEGER;").unwrap();
    assert!(db::open_at_20(&p, None).is_err());
    let c = Connection::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("14"));
    assert!(columns(&c, "memory").iter().all(|x| x.0 != "by_summary"), "rolled back");
    assert!(columns(&c, "summary_log").iter().all(|x| x.0 != "items_stored"), "rolled back");
    assert_eq!(backups(&home).len(), 1, "the copy stays");
}

#[test]
fn many_openers_of_a_schema_14_database_migrate_to_15_once() {
    let dir = TempDir::new("race15");
    let home = store_14(&dir);
    let p = home.join("membaton.db");
    let gate = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    gate.wait();
                    db::open_at_20(&p, None).map(drop)
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
    });
    assert_eq!(db::meta_get(&db::open_at_20(&p, None).unwrap(), "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(backups(&home).len(), 1, "one migration, one backup");
}

/// 0041 spec 1.2: the age rule reads the name's time, so a copy made while the clock is behind is named with the high-water mark.
#[test]
fn a_copy_made_while_the_clock_is_behind_is_named_with_the_high_water_mark_and_survives_the_cleanup() {
    let dir = TempDir::new("m15-clock");
    let home = store_14(&dir);
    let p = home.join("membaton.db");
    let high = policy::wall_ms() + 30 * D;
    Connection::open(&p).unwrap().execute("INSERT INTO meta(k, v) VALUES ('high_water_ms', ?1) ON CONFLICT(k) DO UPDATE SET v=excluded.v", [high.to_string()]).unwrap();
    drop(db::open_at_20(&p, None).unwrap());
    let copy = backups(&home).remove(0);
    assert_eq!(copy.file_name().unwrap().to_string_lossy(), format!("membaton.db.v14-{high}.bak"));
    // cleaned once the clock is right again: the file's own time is old by then, so only the name's time keeps the copy
    std::fs::OpenOptions::new().write(true).open(&copy).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_000)).unwrap();
    membaton::backups::clean(&home, "membaton.db", high + D, std::time::Duration::from_millis(7 * D as u64), |n| panic!("deleted {n}")).unwrap();
    assert!(copy.exists());
}

// ---- 0050: a key for each work (schema 16) ----

/// The plan of a statement whose parameters are not bound.
fn plan_of(c: &Connection, sql: &str) -> String {
    let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let mut rows = st.raw_query();
    let mut out = Vec::new();
    while let Some(r) = rows.next().unwrap() {
        out.push(r.get::<_, String>(3).unwrap());
    }
    out.join(" | ")
}

#[test]
fn the_list_the_hand_off_mark_and_the_binding_of_a_tool_call_have_their_indexes() {
    let dir = TempDir::new("plan16");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    for i in 0..600i64 {
        c.execute(
            "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, host_pid, host_ctime, started_ms, last_seen_ms, cursor_seq, hook_seq, pending_ms)
             VALUES ('claude', 's' || ?1, 'w' || (?1 % 5), 'p', 'c', ?1 % 50, ?1, 1, 1, 0, ?1, CASE WHEN ?1 % 100 = 0 THEN 1 END)",
            [i],
        )
        .unwrap();
        insert_decision(&c, &format!("p{}", i % 3), i + 1, &format!("t{i}"), "title", "body", 10 * D);
    }
    let mut wrong = Vec::new();
    for analyzed in [false, true] {
        if analyzed {
            db::refresh_stats(&c).unwrap();
        }
        for kinds in [&[][..], &["fact", "lesson"][..]] {
            let p = plan_of(&c, &membaton::search::list_sql(&membaton::search::Filter { kinds, ..Default::default() }));
            if !p.contains("memory_newest") || p.contains("TEMP B-TREE") {
                wrong.push(format!("list, analyzed {analyzed}, {kinds:?}: {p}"));
            }
        }
        let p = plan_of(&c, membaton::summarizer::HANDOFF_MARK_SQL);
        if !p.contains("session_waiting") || p.contains("SCAN") {
            wrong.push(format!("mark, analyzed {analyzed}: {p}"));
        }
        for sql in [membaton::scope::bind_sql().as_str(), membaton::mcp::PROCESS_SESSION_SQL] {
            let p = plan_of(&c, sql);
            if !p.contains("session_process") {
                wrong.push(format!("binding, analyzed {analyzed}: {p}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn statistics_of_an_empty_table_hand_the_newest_index_to_no_other_statement() {
    let dir = TempDir::new("zerostats");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    db::refresh_stats(&c).unwrap(); // the daemon's first tick on a new database
    for i in 0..50i64 {
        insert_decision(&c, "p", i + 1, &format!("t{i}"), "title", "body", 10 * D);
    }
    // the planner believes a partial index analyzed while empty holds nothing: it then scanned both sides of this join through it
    let p = plan_of(&c, "SELECT o.id FROM memory m JOIN memory o ON o.id = m.conflict_id WHERE m.id = ?1 AND m.aside = 1 AND m.state = 'active' AND o.state = 'active'");
    assert!(!p.contains("memory_newest") && !p.contains("SCAN"), "{p}");
}

/// A schema 15 database made by the product's own steps and filled: documents of several kinds (one of them empty, one long expired, one of a
/// worktree with Korean text), their entries and revisions, events with and without a document, a session and its turn.
fn store_15(p: &std::path::Path) -> Connection {
    let c = Connection::open(p).unwrap();
    c.execute_batch("PRAGMA foreign_keys=OFF; PRAGMA journal_mode=WAL; BEGIN").unwrap();
    db::steps_to_15(&c).unwrap();
    for (k, v) in [("schema_version", "15"), ("tokenizer_version", db::TOKENIZER_VERSION), ("next_seq", "500")] {
        c.execute("INSERT INTO meta(k, v) VALUES (?1, ?2)", params![k, v]).unwrap();
    }
    c.execute_batch("COMMIT; PRAGMA foreign_keys=ON").unwrap();
    let docs = [("w-a", "the goal", 40, 9_000_000_000_000i64), ("w-empty", "", 45, 9_000_000_000_000), ("w-old", "old goal", 12, 1_000), ("w-작업 폴더", "목표", 30, 9_000_000_000_000)];
    for (w, goal, revision, expires) in docs {
        c.execute(
            "INSERT INTO handoff(worktree_id, project_id, goal, goal_host, goal_session, goal_ms, goal_source, revision, base_rev, updated_ms, expires_ms, host, goal_expires_ms, lapsed)
             VALUES (?1, 'p', ?2, 'codex', 's', 5, 7, ?3, 3, 6, ?4, 'claude', ?4, 1)",
            params![w, goal, revision, expires],
        )
        .unwrap();
    }
    for (id, w) in [(101, "w-a"), (102, "w-old"), (103, "w-a"), (104, "w-작업 폴더")] {
        c.execute(
            "INSERT INTO handoff_item(id, worktree_id, section, text, host, session_id, written_ms, source_memory_id, expires_ms) VALUES (?1, ?2, 'open', '항목 ' || ?1, 'codex', 's', 8, 9, 10)",
            params![id, w],
        )
        .unwrap();
    }
    for (w, revision) in [("w-a", 39), ("w-a", 40), ("w-old", 12), ("w-작업 폴더", 30)] {
        c.execute("INSERT INTO handoff_rev(worktree_id, revision, actor, host, session_id, removed, goal_changed, cleared, at_ms) VALUES (?1, ?2, 'agent', 'codex', 's', 1, 1, 0, 11)", params![w, revision]).unwrap();
    }
    for (w, key, revision) in [("w-a", "sha256:a", Some(40)), ("w-none", "sha256:b", None), ("w-작업 폴더", "sha256:c", Some(30))] {
        c.execute("INSERT INTO handoff_event(worktree_id, key, payload_sha, revision, at_ms) VALUES (?1, ?2, 'sha', ?3, 12)", params![w, key, revision]).unwrap();
    }
    c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex', 's', 'w-a', 'p', 'c', 1, 1, 0, 0)", []).unwrap();
    c.execute(
        "INSERT INTO turn(host, session_id, turn, rid, prompt, prompt_spans, answer, answer_spans, quiet, captured_ms, closed_ms, version, worktree_id, close_gen, close_end, stop_worktree, malformed)
         VALUES ('codex', 's', 1, 'r', 'p', '[[0,1]]', 'a', '[[0,1]]', 0, 1, 2, 1, 'w-a', 1, 500, 'w-a', 0)",
        [],
    )
    .unwrap();
    c
}

/// Every row of the handoff as schema 15 holds it, and as schema 16 does with the worktree read through the work.
fn handoff_rows(c: &Connection, sixteen: bool) -> Vec<String> {
    let (items, revs) = if sixteen {
        ("handoff_item i JOIN handoff h ON h.id = i.work_id", "handoff_rev r JOIN handoff h ON h.id = r.work_id")
    } else {
        ("handoff_item i JOIN handoff h ON h.worktree_id = i.worktree_id", "handoff_rev r JOIN handoff h ON h.worktree_id = r.worktree_id")
    };
    [
        "SELECT json_array(worktree_id, project_id, goal, goal_host, goal_session, goal_ms, goal_source, revision, base_rev, updated_ms, expires_ms, host, goal_expires_ms, lapsed)
         FROM handoff ORDER BY worktree_id"
            .to_string(),
        format!("SELECT json_array(i.id, h.worktree_id, i.section, i.text, i.host, i.session_id, i.written_ms, i.source_memory_id, i.expires_ms) FROM {items} ORDER BY i.id"),
        format!("SELECT json_array(h.worktree_id, r.revision, r.actor, r.host, r.session_id, r.removed, r.goal_changed, r.cleared, r.at_ms) FROM {revs} ORDER BY r.revision"),
        "SELECT json_array(worktree_id, key, payload_sha, revision, at_ms) FROM handoff_event ORDER BY key".to_string(),
    ]
    .iter()
    .flat_map(|sql| strings(c, sql))
    .collect()
}

/// The whole database as text: every object's statement, and every row of every table.
fn dump(c: &Connection) -> Vec<String> {
    let mut out = strings(c, "SELECT json_array(type, name, sql) FROM sqlite_master ORDER BY type, name");
    for t in strings(c, "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'memory_fts%' AND name NOT LIKE 'sqlite_%' ORDER BY name") {
        let cols = columns(c, &t).into_iter().map(|c| format!("quote({})", c.0)).collect::<Vec<_>>().join(" || ',' || ");
        out.extend(strings(c, &format!("SELECT '{t}:' || {cols} FROM {t} ORDER BY 1")));
    }
    out
}

fn works_by_id(c: &Connection) -> Vec<String> {
    strings(c, "SELECT id || ' ' || worktree_id FROM handoff ORDER BY id")
}

#[test]
fn schema_15_migrates_to_16_giving_each_document_a_work_and_keeping_every_value() {
    let dir = TempDir::new("m16");
    let p = dir.path().join("m.db");
    let c = store_15(&p);
    let before = handoff_rows(&c, false);
    assert_eq!(before.len(), 4 + 4 + 4 + 3, "the fixture");
    drop(c);
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(handoff_rows(&c, true), before);
    // each document, the empty and the expired one too, is one work that has not ended; ids above every number given, in revision order
    assert_eq!(works_by_id(&c), ["500 w-old", "501 w-작업 폴더", "502 w-a", "503 w-empty"]);
    assert_eq!(db::meta_get(&c, "next_seq").unwrap().as_deref(), Some("504"));
    assert_eq!(count(&c, "SELECT count(*) FROM handoff WHERE branch IS NULL AND ended_ms IS NULL AND ended_by IS NULL"), 4);
    assert_eq!(count(&c, "SELECT count(*) FROM handoff_item WHERE basis IS NULL"), 4);
    assert_eq!(strings(&c, "SELECT key || ' ' || coalesce(work_id, '-') FROM handoff_event ORDER BY key"), ["sha256:a 502", "sha256:b -", "sha256:c 501"]);
    assert_eq!(count(&c, "SELECT (SELECT count(*) FROM session WHERE work_id IS NOT NULL) + (SELECT count(*) FROM turn WHERE work_id IS NOT NULL)"), 0);
    assert_eq!(count(&c, "SELECT count(*) FROM pragma_foreign_key_check"), 0);
    let bak = backups(dir.path());
    assert_eq!(bak.len(), 1, "{bak:?}");
    assert!(bak[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v15-"), "{bak:?}");
    // a fresh database has the same tables and indexes, statement for statement
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    // the migrated one also has the planner statistics an indexed step leaves
    let objects = |c: &Connection| strings(c, "SELECT json_array(type, name, tbl_name, sql) FROM sqlite_master WHERE name NOT LIKE 'sqlite_stat%' ORDER BY type, name");
    assert_eq!(objects(&c), objects(&fresh));
}

#[test]
fn schema_16_stopped_before_any_statement_leaves_the_database_as_it_was() {
    let dir = TempDir::new("stop16");
    let c = store_15(&dir.path().join("m.db"));
    c.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    let before = dump(&c);
    for stop in 0..db::MIGRATE_16.len() {
        let tx = c.unchecked_transaction().unwrap();
        assert!(db::migrate_16(&tx, stop).is_err(), "statement {stop}");
        drop(tx);
        assert_eq!(dump(&c), before, "statement {stop}");
    }
}

#[test]
fn schema_16_rolls_back_when_a_row_would_be_lost_and_copies_no_revision_without_its_document() {
    let dir = TempDir::new("lose16");
    let p = dir.path().join("m.db");
    let c = store_15(&p);
    // an entry of no document: no path of the product leaves one, and the step must not drop it
    c.execute_batch("PRAGMA foreign_keys=OFF; INSERT INTO handoff_item(id, worktree_id, section, text, host, written_ms) VALUES (105, 'w-gone', 'open', 'x', 'codex', 1)").unwrap();
    let before = dump(&c);
    drop(c);
    let e = db::open_at_20(&p, None).unwrap_err().to_string();
    assert!(e.contains("schema 16 would lose or orphan rows"), "{e}");
    let c = Connection::open(&p).unwrap();
    assert_eq!(dump(&c), before);
    // a key left dangling while every number holds
    c.execute_batch("PRAGMA foreign_keys=OFF; DELETE FROM handoff_item WHERE id = 105; INSERT INTO memory_source(memory_id, source_id, source_title) VALUES (999999, 1, 'x')").unwrap();
    let before = dump(&c);
    drop(c);
    let e = db::open_at_20(&p, None).unwrap_err().to_string();
    assert!(e.contains("schema 16 would lose or orphan rows") && e.ends_with("1 dangling keys"), "{e}");
    let c = Connection::open(&p).unwrap();
    assert_eq!(dump(&c), before);
    // a revision of no document is the known limit: it is not copied, and does not stop the step
    c.execute_batch("PRAGMA foreign_keys=OFF; DELETE FROM memory_source; INSERT INTO handoff_rev(worktree_id, revision, actor, at_ms) VALUES ('w-gone', 2, 'user', 1)").unwrap();
    drop(c);
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM handoff_rev"), 4);
}

#[test]
fn the_reads_of_a_work_and_the_unbinding_of_its_sessions_use_the_indexes_of_schema_16() {
    let dir = TempDir::new("works16");
    let c = db::open_at_20(&dir.path().join("m.db"), None).unwrap();
    for (sql, index) in [
        (membaton::handoff::WORK_OF, "handoff_worktree"),
        (membaton::handoff::ITEMS_OF, "handoff_item_work"),
        // what `ON DELETE SET NULL` runs: the database has no statement of the product for it
        ("UPDATE session SET work_id = NULL WHERE work_id = ?1", "session_work"),
    ] {
        let p = plan_of(&c, sql);
        assert!(p.contains(index) && !p.contains("SCAN h ") && !p.contains("SCAN session"), "{index}: {p}");
    }
}

// ---- 0057: works in order (schema 17) ----

/// A schema 16 database made by the product's own steps and filled: a live work, one that a summary ended and one that the user ended, entries
/// with and without a session, revisions and an event; a session with an open turn, one with a blocked retry unit and a policy hold, one bound
/// that never edited, one with a waiting backlog, and the mark of a consumed turn.
fn store_16(p: &std::path::Path) -> Connection {
    let c = Connection::open(p).unwrap();
    c.execute_batch("PRAGMA foreign_keys=OFF; PRAGMA journal_mode=WAL; BEGIN").unwrap();
    db::steps_to_15(&c).unwrap();
    db::migrate_16(&c, usize::MAX).unwrap();
    for (k, v) in [("schema_version", "16"), ("tokenizer_version", db::TOKENIZER_VERSION), ("next_seq", "500")] {
        c.execute("INSERT INTO meta(k, v) VALUES (?1, ?2)", params![k, v]).unwrap();
    }
    c.execute_batch(
        "COMMIT; PRAGMA foreign_keys=ON;
         INSERT INTO handoff(id, worktree_id, project_id, goal, goal_host, goal_session, goal_ms, revision, base_rev, updated_ms, expires_ms, host, goal_expires_ms, branch, ended_ms, ended_by)
           VALUES (10, 'w', 'p', 'live goal', 'claude', 'open', 50, 41, 11, 60, 9000000000000, 'claude', 9000000000000, 'main', NULL, NULL),
                  (20, 'w', 'p', 'done goal', 'codex', 'unit', 51, 42, 21, 61, 9000000000000, 'codex', 9000000000000, NULL, 70, 'summarizer'),
                  (30, 'w', 'p', '', NULL, NULL, NULL, 43, 31, 62, 9000000000000, 'codex', NULL, NULL, 71, 'user');
         INSERT INTO handoff_item(id, work_id, section, text, host, session_id, written_ms, source_memory_id, expires_ms, basis)
           VALUES (12, 10, 'open', '할 일', 'claude', 'open', 50, NULL, 9000000000000, 'agent'), (22, 20, 'changed', 'committed', 'codex', NULL, 51, NULL, 9000000000000, NULL);
         INSERT INTO handoff_rev(work_id, revision, actor, host, session_id, at_ms) VALUES (10, 41, 'agent', 'claude', 'open', 60), (20, 42, 'summarizer', 'codex', 'unit', 61), (30, 43, 'user', NULL, NULL, 62);
         INSERT INTO handoff_event(worktree_id, key, payload_sha, revision, at_ms, work_id) VALUES ('w', 'sha256:a', 'sha', 41, 60, 10);
         INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, turn_open, pending_ms, retry_ms, retry_reason, hold_reason, hold_record_sha, work_id)
           VALUES ('claude', 'open', 'w', 'p', 'c', 1, 1, 0, 1, 1, NULL, NULL, NULL, NULL, NULL, 10),
                  ('codex', 'unit', 'w', 'p', 'c', 1, 1, 0, 2, 0, 5, 99, 'transient', 'policy', '[[101,80]]', 20),
                  ('claude', 'idle', 'w', 'p', 'c', 1, 1, 0, 3, 0, NULL, NULL, NULL, NULL, NULL, 10),
                  ('codex', 'back', 'w', 'p', 'c', 1, 1, 0, 4, 0, 6, NULL, NULL, NULL, NULL, 10);
         INSERT INTO turn(host, session_id, turn, rid, prompt, prompt_spans, answer, quiet, captured_ms, closed_ms, version, worktree_id, close_gen, stop_worktree, malformed, retry_unit, work_id)
           VALUES ('claude', 'open', 100, 'r0', 'p', '[[0,1]]', NULL, 0, 80, NULL, 1, 'w', NULL, NULL, 0, NULL, 10),
                  ('codex', 'unit', 101, 'r1', 'p', '[[0,1]]', 'a', 0, 80, 81, 2, 'w', 102, 'w', 1, 103, 20),
                  ('codex', 'back', 104, 'r2', 'p', '[[0,1]]', 'a', 0, 82, 83, 2, 'w', 105, 'w', 0, NULL, 10),
                  ('codex', 'back', 106, 'r3', 'p', '[[0,1]]', 'a', 0, 84, 85, 2, 'w', 107, 'w', 0, NULL, NULL);
         INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('claude', 'idle', 'r9', 9000000000000);",
    )
    .unwrap();
    c
}

/// Every row of the tables and columns that `of` lists: what a later schema must have kept.
fn kept(c: &Connection, of: &[(String, Vec<String>)]) -> Vec<String> {
    of.iter()
        .flat_map(|(t, cols)| {
            let cols = cols.iter().map(|c| format!("quote({c})")).collect::<Vec<_>>().join(" || ',' || ");
            strings(c, &format!("SELECT '{t}:' || {cols} FROM {t} ORDER BY 1"))
        })
        .filter(|r| !r.starts_with("meta:'schema_version'"))
        .collect()
}

fn tables_of(c: &Connection) -> Vec<(String, Vec<String>)> {
    strings(c, "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'memory_fts%' AND name NOT LIKE 'sqlite_%' ORDER BY name").into_iter().map(|t| (t.clone(), names(c, &t))).collect()
}

#[test]
fn schema_16_migrates_to_17_keeping_every_row_and_placing_only_the_end_that_a_summary_made() {
    let dir = TempDir::new("m17");
    let p = dir.path().join("m.db");
    let c = store_16(&p);
    let of = tables_of(&c);
    let before = kept(&c, &of);
    drop(c);
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(kept(&c, &of), before);
    assert_eq!(
        strings(&c, "SELECT json_array(id, goal_pos_ms, goal_pos, applied_ms, applied, done_ms, done_pos, done_host, done_session, end_pos_ms, end_pos) FROM handoff ORDER BY id"),
        ["[10,null,null,null,null,null,null,null,null,null,null]", "[20,null,null,null,null,null,null,null,null,70,42]", "[30,null,null,null,null,null,null,null,null,null,null]"]
    );
    assert_eq!(count(&c, "SELECT count(*) FROM handoff_item WHERE pos_ms IS NOT NULL OR pos IS NOT NULL"), 0);
    assert_eq!(count(&c, "SELECT count(*) FROM work_turn"), 0, "who was on a work before is not made up");
    assert_eq!(count(&c, "SELECT count(*) FROM pragma_foreign_key_check"), 0);
    let bak = backups(dir.path());
    assert!(bak.len() == 1 && bak[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v16-"), "{bak:?}");
    assert_eq!(kept(&Connection::open(&bak[0]).unwrap(), &of), before, "the recovery copy holds what was there");
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let objects = |c: &Connection| strings(c, "SELECT json_array(type, name, tbl_name, sql) FROM sqlite_master WHERE name NOT LIKE 'sqlite_stat%' ORDER BY type, name");
    assert_eq!(objects(&c), objects(&fresh));
    // the rows of a work go with it; a session's own row can go before them
    c.execute_batch("INSERT INTO work_turn VALUES (10, 'claude', 'gone', 90, 1, 2), (20, 'claude', 'gone', 91, 1, 2); DELETE FROM handoff WHERE id = 20").unwrap();
    assert_eq!(strings(&c, "SELECT work_id || ' ' || turn FROM work_turn"), ["10 90"]);
}

#[test]
fn schema_17_stopped_before_any_statement_leaves_the_database_as_it_was() {
    let dir = TempDir::new("stop17");
    let c = store_16(&dir.path().join("m.db"));
    c.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    let before = dump(&c);
    for stop in 0..db::MIGRATE_17.len() {
        let tx = c.unchecked_transaction().unwrap();
        assert!(db::migrate_17(&tx, stop).is_err(), "statement {stop}");
        drop(tx);
        assert_eq!(dump(&c), before, "statement {stop}");
    }
}

#[test]
fn a_step_to_schema_17_that_fails_at_open_leaves_16_and_its_recovery_copy() {
    let dir = TempDir::new("fail17");
    let p = dir.path().join("m.db");
    let c = store_16(&p);
    c.execute_batch("CREATE TABLE work_turn_closed(x)").unwrap();
    let before = dump(&c);
    drop(c);
    assert!(db::open_at_20(&p, None).is_err());
    let c = Connection::open(&p).unwrap();
    assert_eq!((dump(&c), backups(dir.path()).len()), (before, 1));
    c.execute_batch("DROP TABLE work_turn_closed").unwrap();
    drop(c);
    assert_eq!(db::meta_get(&db::open_at_20(&p, None).unwrap(), "schema_version").unwrap().as_deref(), Some("20"));
}

// ---- 0059: an item given by its title (schema 18) ----

/// A schema 17 database: that of schema 16 taken one step on by the product, with items and what a session was given of them.
fn store_17(p: &std::path::Path) -> Connection {
    let c = store_16(p);
    db::migrate_17(&c, usize::MAX).unwrap();
    let ruled = insert_decision(&c, "p", 200, "topic", "a decision", "body", 9_000_000_000_000);
    let fact = insert_item(&c, "p", "fact", "a fact", 9_000_000_000_000);
    c.execute("INSERT INTO item_shown(host, session_id, memory_id) VALUES ('claude', 'open', ?1), ('claude', 'open', ?2), ('codex', 'unit', ?2)", [ruled, fact]).unwrap();
    c
}

#[test]
fn schema_17_migrates_to_18_keeping_every_row_and_taking_what_was_given_as_given() {
    let dir = TempDir::new("m18");
    let p = dir.path().join("m.db");
    let c = store_17(&p);
    let of = tables_of(&c);
    let before = kept(&c, &of);
    drop(c);
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(kept(&c, &of), before);
    assert_eq!((count(&c, "SELECT count(*) FROM item_shown"), count(&c, "SELECT count(*) FROM item_shown WHERE title_only = 0")), (3, 3));
    let bak = backups(dir.path());
    assert!(bak.len() == 1 && bak[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v17-"), "{bak:?}");
    assert_eq!(kept(&Connection::open(&bak[0]).unwrap(), &of), before, "the recovery copy holds what was there");
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let objects = |c: &Connection| strings(c, "SELECT json_array(type, name, tbl_name, sql) FROM sqlite_master WHERE name NOT LIKE 'sqlite_stat%' ORDER BY type, name");
    assert_eq!(objects(&c), objects(&fresh));
}

// ---- 0061: when a work was left and opened (schema 19) ----

/// A schema 18 database: that of schema 17 taken one step on by the product.
fn store_18(p: &std::path::Path) -> Connection {
    let c = store_17(p);
    db::migrate_18(&c, usize::MAX).unwrap();
    c
}

#[test]
fn schema_18_migrates_to_19_keeping_every_row_and_making_nothing_up() {
    let dir = TempDir::new("m19");
    let p = dir.path().join("m.db");
    let c = store_18(&p);
    let of = tables_of(&c);
    let before = kept(&c, &of);
    drop(c);
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(kept(&c, &of), before);
    let works = count(&c, "SELECT count(*) FROM handoff");
    assert!(works > 0 && count(&c, "SELECT count(*) FROM handoff WHERE left_ms IS NULL AND opened_ms IS NULL") == works);
    assert_eq!((count(&c, "SELECT count(*) FROM handoff_rev"), count(&c, "SELECT count(*) FROM handoff_rev WHERE wrote = 1")), (3, 3), "each revision of before counts as one that wrote");
    let bak = backups(dir.path());
    assert!(bak.len() == 1 && bak[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v18-"), "{bak:?}");
    assert_eq!(kept(&Connection::open(&bak[0]).unwrap(), &of), before, "the recovery copy holds what was there");
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let objects = |c: &Connection| strings(c, "SELECT json_array(type, name, tbl_name, sql) FROM sqlite_master WHERE name NOT LIKE 'sqlite_stat%' ORDER BY type, name");
    assert_eq!(objects(&c), objects(&fresh));
}

#[test]
fn schema_19_stopped_before_any_statement_leaves_the_database_as_it_was() {
    let dir = TempDir::new("stop19");
    let c = store_18(&dir.path().join("m.db"));
    let before = dump(&c);
    for stop in 0..db::MIGRATE_19.len() {
        let tx = c.unchecked_transaction().unwrap();
        assert!(db::migrate_19(&tx, stop).is_err(), "statement {stop}");
        drop(tx);
        assert_eq!(dump(&c), before, "statement {stop}");
    }
}

// ---- 0065: the parts of a call's tokens (schema 20) ----

/// A schema 19 database: that of schema 18 taken one step on by the product, with a call in its ledger.
fn store_19(p: &std::path::Path) -> Connection {
    let c = store_18(p);
    db::migrate_19(&c, usize::MAX).unwrap();
    c.execute_batch("INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome, in_tokens, out_tokens, latency_ms) VALUES (5, 'claude', 'S', 'codex', 'm', 'written', 100, 20, 9)").unwrap();
    c
}

#[test]
fn schema_19_migrates_to_20_keeping_every_row_and_making_nothing_up() {
    let dir = TempDir::new("m20");
    let p = dir.path().join("m.db");
    let c = store_19(&p);
    let of = tables_of(&c);
    let before = kept(&c, &of);
    drop(c);
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    assert_eq!(kept(&c, &of), before);
    assert_eq!(strings(&c, "SELECT json_array(in_tokens, out_tokens, reasoning_tokens, cached_tokens, written_tokens) FROM summary_log WHERE at_ms=5"), ["[100,20,null,null,null]"]);
    let bak = backups(dir.path());
    assert!(bak.len() == 1 && bak[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v19-"), "{bak:?}");
    // the way back: the copy is a schema 19 database with every row
    let old = Connection::open(&bak[0]).unwrap();
    assert_eq!((db::meta_get(&old, "schema_version").unwrap().as_deref(), kept(&old, &of)), (Some("19"), before));
    let fresh = db::open_at_20(&dir.path().join("fresh.db"), None).unwrap();
    let objects = |c: &Connection| strings(c, "SELECT json_array(type, name, tbl_name, sql) FROM sqlite_master WHERE name NOT LIKE 'sqlite_stat%' ORDER BY type, name");
    assert_eq!(objects(&c), objects(&fresh));
}

#[test]
fn schema_20_stopped_before_any_statement_leaves_the_database_as_it_was() {
    let dir = TempDir::new("stop20");
    let c = store_19(&dir.path().join("m.db"));
    let before = dump(&c);
    for stop in 0..db::MIGRATE_20.len() {
        let tx = c.unchecked_transaction().unwrap();
        assert!(db::migrate_20(&tx, stop).is_err(), "statement {stop}");
        drop(tx);
        assert_eq!(dump(&c), before, "statement {stop}");
    }
}

#[test]
fn schema_18_stopped_before_any_statement_leaves_the_database_as_it_was() {
    let dir = TempDir::new("stop18");
    let c = store_17(&dir.path().join("m.db"));
    let before = dump(&c);
    for stop in 0..db::MIGRATE_18.len() {
        let tx = c.unchecked_transaction().unwrap();
        assert!(db::migrate_18(&tx, stop).is_err(), "statement {stop}");
        drop(tx);
        assert_eq!(dump(&c), before, "statement {stop}");
    }
}

// ---- 0073: the newest steps in a real open ----

/// The database of schema `n`, from 15 to 19, as the helper of that schema makes it.
fn store_of(n: u8, p: &std::path::Path) -> Connection {
    match n {
        15 => store_15(p),
        16 => store_16(p),
        17 => store_17(p),
        18 => store_18(p),
        19 => store_19(p),
        _ => unreachable!("schema {n}"),
    }
}

#[test]
fn a_step_to_schema_18_19_or_20_that_fails_at_open_leaves_16_and_its_recovery_copy() {
    // what stands in the way of the last object of a step, after a whole step before it has run, and how it goes away
    for (step, last, block, undo) in [
        (18, "memory_titles", "CREATE TABLE memory_titles(x)", "DROP TABLE memory_titles"),
        (19, "turn_closed", "CREATE TABLE turn_closed(x)", "DROP TABLE turn_closed"),
        (20, "written_tokens", "ALTER TABLE summary_log ADD COLUMN written_tokens INTEGER", "ALTER TABLE summary_log DROP COLUMN written_tokens"),
    ] {
        let dir = TempDir::new("fail-late");
        let p = dir.path().join("m.db");
        let c = store_16(&p);
        c.execute_batch(block).unwrap();
        let before = dump(&c);
        drop(c);
        let e = db::open_at_20(&p, None).unwrap_err().to_string();
        assert!(e.ends_with(last), "step to {step}: {e}");
        let c = Connection::open(&p).unwrap();
        assert_eq!(dump(&c), before, "step to {step}");
        let bak = backups(dir.path());
        assert!(bak.len() == 1 && bak[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v16-"), "{bak:?}");
        assert_eq!(dump(&Connection::open(&bak[0]).unwrap()), before, "the recovery copy, step to {step}");
        c.execute_batch(undo).unwrap();
        let of = tables_of(&c);
        let rows = kept(&c, &of);
        drop(c);
        let c = db::open_at_20(&p, None).unwrap();
        assert_eq!((db::meta_get(&c, "schema_version").unwrap().as_deref(), kept(&c, &of)), (Some("20"), rows), "step to {step}");
    }
}

#[test]
fn many_openers_of_a_database_of_schema_15_to_19_migrate_it_once() {
    for from in 15..=19 {
        let dir = TempDir::new("race-late");
        let p = dir.path().join("m.db");
        let c = store_of(from, &p);
        let of = tables_of(&c);
        // schema 16 keys the handoff anew, so from 15 its rows are read through the work
        let rows = |c: &Connection, migrated: bool| if from == 15 { handoff_rows(c, migrated) } else { kept(c, &of) };
        let before = rows(&c, false);
        drop(c);
        let gate = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            let hs: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(|| {
                        gate.wait();
                        db::open_at_20(&p, None).map(drop)
                    })
                })
                .collect();
            for h in hs {
                h.join().unwrap().unwrap();
            }
        });
        let bak = backups(dir.path());
        assert!(bak.len() == 1 && bak[0].file_name().unwrap().to_string_lossy().starts_with(&format!("m.db.v{from}-")), "one migration, one copy: {bak:?}");
        let c = db::open_at_20(&p, None).unwrap();
        assert_eq!((db::meta_get(&c, "schema_version").unwrap().as_deref(), rows(&c, true)), (Some("20"), before), "from {from}");
    }
}

// ---- 0089: the checkpoints go (schema 21) ----

const FAR_21: i64 = 9_000_000_000_000;
/// One word of each active item of `fill_20`, which no checkpoint holds.
const WORDS_21: [&str; 3] = ["quokka", "narwhal", "axolotl"];
const CKPT_21: &str = "(SELECT id FROM memory WHERE kind='checkpoint')";

/// What `fill_20` forgot: two roots that are items, with what each brings back, and one that is a checkpoint.
struct Filled {
    roots: [(i64, Vec<i64>); 2],
    cp_root: i64,
}

/// A schema 20 database at `p`: the works, entries, waiting turns and sessions of `store_19`, then items (a chain, a conflict, forgotten ones), tombstones,
/// and checkpoints in each state, alone and under a forget, with each table that can name one holding a row that does and a row that names an item.
fn fill_20(p: &std::path::Path) -> Filled {
    drop(store_19(p));
    let c = db::open_at_20(p, None).unwrap();
    // only the copy of the step under test stays
    for b in backups(p.parent().unwrap()) {
        std::fs::remove_file(b).unwrap();
    }
    let decision = |topic: &str, title: &str| insert_decision(&c, "p", policy::next_seq(&c).unwrap(), topic, title, "body", FAR_21);
    let set = |id: i64, state: &str, from: Option<&str>, root: Option<i64>| {
        c.execute("UPDATE memory SET state=?2, forgotten_from=?3, forget_root_id=?4, state_changed_ms=?5 WHERE id=?1", params![id, state, from, root, T0]).unwrap();
    };
    let old = decision("auth", "quokka first");
    set(old, "superseded", None, None);
    let head = decision("auth", "quokka second");
    let rival = decision("tabs", "narwhal rule");
    c.execute("UPDATE memory SET conflict_id=?2 WHERE id=?1", [rival, head]).unwrap();
    insert_item(&c, "p", "fact", "axolotl fact", FAR_21);
    let gone_old = decision("gone", "gone first");
    set(gone_old, "superseded", None, None);
    let gone = decision("gone", "gone second");
    set(gone_old, "forgotten", Some("superseded"), Some(gone));
    set(gone, "forgotten", Some("active"), Some(gone));
    let lone = insert_item(&c, "p", "lesson", "forgotten lesson", FAR_21);
    set(lone, "forgotten", Some("active"), Some(lone));
    for (kind, key) in [("topic", "gone".to_string()), ("event", event_key("gone"))] {
        c.execute("INSERT INTO tombstone VALUES ('p', ?1, ?2, ?3, ?4)", params![kind, key, T0, FAR_21]).unwrap();
    }
    let active = seed_cp(&c, "s1", "checkpoint active", &[head], T0);
    let superseded = seed_cp(&c, "s1", "checkpoint superseded", &[active], T0);
    set(superseded, "superseded", None, None);
    let cp_root = seed_cp(&c, "s1", "checkpoint forgotten", &[], T0);
    set(cp_root, "forgotten", Some("active"), Some(cp_root));
    let under_cp = seed_cp(&c, "s1", "checkpoint under it", &[cp_root], T0);
    set(under_cp, "forgotten", Some("superseded"), Some(cp_root));
    let under_item = seed_cp(&c, "s1", "checkpoint under a decision", &[gone], T0);
    set(under_item, "forgotten", Some("active"), Some(gone));
    // the source of an entry and of a goal, and of another the decision
    c.execute("UPDATE handoff_item SET source_memory_id=CASE id WHEN 12 THEN ?1 ELSE ?2 END WHERE id IN (12, 22)", [active, head]).unwrap();
    c.execute("UPDATE handoff SET goal_source=CASE id WHEN 10 THEN ?1 ELSE ?2 END WHERE id IN (10, 20)", [under_item, head]).unwrap();
    for id in [head, active] {
        c.execute("INSERT INTO item_shown(host, session_id, memory_id) VALUES ('claude', 'idle', ?1)", [id]).unwrap();
        c.execute("INSERT INTO item_anchor(memory_id, n, path, lines, sha, first_sha) VALUES (?1, 0, 'a.rs', 1, 's', 's')", [id]).unwrap();
        c.execute("INSERT INTO decision_attest(memory_id, session_sha, first_ms, attest_sha) VALUES (?1, 's', 1, 'a')", [id]).unwrap();
        c.execute("INSERT INTO decision_flag(memory_id, kind, at_ms) VALUES (?1, 'conflict', 1)", [id]).unwrap();
    }
    Filled { roots: [(gone, vec![gone_old, gone]), (lone, vec![lone])], cp_root }
}

/// Every row schema 21 must keep, as it must be afterwards: of any schema 20 or 21 database, so before and after are read alike.
fn survivors(c: &Connection, of: &[(String, Vec<String>)]) -> Vec<String> {
    of.iter()
        .filter(|(t, _)| t != "memory_source")
        .flat_map(|(t, cols)| {
            let cols = cols.iter().map(|col| match col.as_str() {
                "source_memory_id" | "goal_source" => format!("quote(CASE WHEN {col} IN {CKPT_21} THEN NULL ELSE {col} END)"),
                _ => format!("quote({col})"),
            });
            let only = match t.as_str() {
                "memory" => "WHERE kind<>'checkpoint'".to_string(),
                "item_shown" | "item_anchor" | "decision_attest" | "decision_flag" => format!("WHERE memory_id NOT IN {CKPT_21}"),
                _ => String::new(),
            };
            strings(c, &format!("SELECT '{t}:' || {} FROM {t} {only} ORDER BY 1", cols.collect::<Vec<_>>().join(" || ',' || ")))
        })
        .filter(|r| !r.starts_with("meta:'schema_version'"))
        .collect()
}

fn found_21(c: &Connection) -> Vec<Vec<i64>> {
    let p = membaton::search::Params { project_id: "p", now_ms: T0, limit: 10 };
    WORDS_21.iter().map(|w| membaton::search::search(c, w, &p).unwrap().iter().map(|h| h.id).collect()).collect()
}

/// Every table with its columns, and every index and trigger, by name.
fn shape(c: &Connection) -> Vec<String> {
    let mut out = strings(c, "SELECT type || ' ' || name || ' ' || tbl_name FROM sqlite_master WHERE name NOT LIKE 'sqlite_stat%' ORDER BY type, name");
    for (t, mut cols) in tables_of(c) {
        cols.sort();
        out.push(format!("{t}: {cols:?}"));
    }
    out
}

/// A database that reached schema 21: nothing of what 1.1 takes is left, it is sound, and its objects are those of a fresh one.
fn assert_21(c: &Connection, dir: &TempDir) {
    assert_eq!(db::meta_get(c, "schema_version").unwrap().as_deref(), Some("21"));
    assert_eq!(count(c, "SELECT count(*) FROM memory WHERE kind='checkpoint'"), 0);
    assert_eq!(count(c, "SELECT count(*) FROM sqlite_master WHERE name='memory_source' OR name LIKE 'memory_source_%' OR name LIKE 'memory_ckpt_%'"), 0);
    assert_eq!(pragma(c, "integrity_check"), "ok");
    assert_eq!(count(c, "SELECT count(*) FROM pragma_foreign_key_check"), 0);
    c.execute_batch("INSERT INTO memory_fts(memory_fts, rank) VALUES ('integrity-check', 1)").unwrap();
    let fresh = db::open(&dir.path().join("fresh.db")).unwrap();
    // an old fixture is a new database with what came later taken off, so the text of its statements is compared only by the test of 20
    assert_eq!(shape(c), shape(&fresh));
}

#[test]
fn schema_20_migrates_to_21_taking_the_checkpoints_and_keeping_everything_else() {
    let dir = TempDir::new("m21");
    let p = dir.path().join("m.db");
    let filled = fill_20(&p);
    let c = db::open_at_20(&p, None).unwrap();
    let of = tables_of(&c);
    let (before, found) = (survivors(&c, &of), found_21(&c));
    assert!(found.iter().all(|f| !f.is_empty()), "setup: the search finds each item: {found:?}");
    for t in ["item_shown", "item_anchor", "decision_attest", "decision_flag"] {
        assert_eq!(count(&c, &format!("SELECT count(*) FROM {t} WHERE memory_id IN {CKPT_21}")), 1, "setup: {t}");
    }
    assert_eq!(count(&c, &format!("SELECT (SELECT count(*) FROM handoff_item WHERE source_memory_id IN {CKPT_21}) + (SELECT count(*) FROM handoff WHERE goal_source IN {CKPT_21})")), 2);
    // the ids handed out so far: a deleted checkpoint's id is never used again
    const SEQUENCES: &str = "SELECT json_array(name, seq) FROM sqlite_sequence WHERE name<>'memory_source' ORDER BY name";
    let sequences = strings(&c, SEQUENCES);
    assert!(!sequences.is_empty(), "setup: sqlite_sequence");
    // no statistics before the step, so those after it are its own refresh
    c.execute_batch("DELETE FROM sqlite_stat1").unwrap();
    drop(c);
    let mut c = db::open(&p).unwrap();
    assert_21(&c, &dir);
    assert!(count(&c, "SELECT count(*) FROM sqlite_stat1 WHERE tbl='memory'") > 0, "step 21 refreshes the statistics");
    assert_eq!(strings(&c, SEQUENCES), sequences);
    let objects = |c: &Connection| strings(c, "SELECT json_array(type, name, tbl_name, sql) FROM sqlite_master WHERE name NOT LIKE 'sqlite_stat%' ORDER BY type, name");
    assert_eq!(objects(&c), objects(&db::open(&dir.path().join("fresh.db")).unwrap()));
    assert_eq!(survivors(&c, &of), before);
    assert_eq!(found_21(&c), found);
    let bak = backups(dir.path());
    assert!(bak.len() == 1 && bak[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v20-"), "{bak:?}");
    // the way back: the copy is a schema 20 database with its checkpoints
    let old = Connection::open(&bak[0]).unwrap();
    assert_eq!((db::meta_get(&old, "schema_version").unwrap().as_deref(), count(&old, "SELECT count(*) FROM memory WHERE kind='checkpoint'")), (Some("20"), 5));
    // a forget taken before the step brings its items back; a root that was a checkpoint is gone
    let s = membaton::settings::Settings::default();
    for (root, ids) in filled.roots {
        let policy::RestoreOutcome::Restored(mut back) = policy::restore(&mut c, "p", root, &s, T0 + 1).unwrap() else { panic!("root {root}") };
        back.sort_unstable();
        assert_eq!(back, ids);
    }
    assert_eq!(policy::restore(&mut c, "p", filled.cp_root, &s, T0 + 1).unwrap(), policy::RestoreOutcome::NotFound);
}

#[test]
fn the_oldest_schema_and_schema_14_reach_21_in_one_open() {
    const ITEMS: &str = "SELECT json_array(id, seq, project_id, kind, topic_key, title, body, state, created_ms) FROM memory WHERE kind<>'checkpoint' ORDER BY id";
    for from in [1, 14] {
        let dir = TempDir::new("m21-old");
        let p = if from == 1 {
            let p = dir.path().join("m.db");
            let c = at_schema(&p, 1);
            let ruled = memory_with(&c, 1, "keep-1");
            let first = cp4(&c, 2, "on the rule", &[ruled]);
            cp4(&c, 3, "on that", &[first]);
            p
        } else {
            store_14(&dir).join("membaton.db")
        };
        let (items, entries) = {
            let c = Connection::open(&p).unwrap();
            assert!(count(&c, "SELECT count(*) FROM memory WHERE kind='checkpoint'") > 0 && count(&c, "SELECT count(*) FROM memory_source") > 0, "setup {from}");
            let entries = if from == 14 { strings(&c, "SELECT json_array(id, section, text) FROM handoff_item ORDER BY id") } else { Vec::new() };
            (strings(&c, ITEMS), entries)
        };
        assert!(!items.is_empty(), "setup {from}");
        // a copy taken to schema 20 says what every row must be after step 21, and what a search of each item's title finds
        let apart = TempDir::new("m21-at20");
        let at_20 = apart.path().join("at20.db");
        std::fs::copy(&p, &at_20).unwrap();
        let c20 = db::open_at_20(&at_20, None).unwrap();
        let of = tables_of(&c20);
        let words: Vec<(String, String)> = c20.prepare("SELECT project_id, title FROM memory WHERE kind<>'checkpoint' ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
        let found = |c: &Connection| -> Vec<Vec<i64>> {
            words.iter().map(|(project_id, w)| membaton::search::search(c, w, &membaton::search::Params { project_id, now_ms: 0, limit: 10 }).unwrap().iter().map(|h| h.id).collect()).collect()
        };
        // the clock's mark is each open's own
        let kept_rows = |c: &Connection| -> Vec<String> { survivors(c, &of).into_iter().filter(|r| !r.starts_with("meta:'high_water_ms'")).collect() };
        let (before, hits) = (kept_rows(&c20), found(&c20));
        assert!(hits.iter().any(|f| !f.is_empty()), "setup {from}: {hits:?}");
        drop(c20);
        let c = db::open(&p).unwrap();
        assert_21(&c, &dir);
        assert_eq!((kept_rows(&c), found(&c)), (before, hits), "from {from}");
        assert_eq!(strings(&c, ITEMS), items, "from {from}");
        if from == 14 {
            assert_eq!(strings(&c, "SELECT json_array(id, section, text) FROM handoff_item ORDER BY id"), entries);
        }
        let bak = backups(p.parent().unwrap());
        assert!(bak.len() == 1 && bak[0].file_name().unwrap().to_string_lossy().contains(&format!(".v{from}-")), "{bak:?}");
    }
}

#[test]
fn schema_21_stopped_before_any_statement_or_losing_a_row_leaves_20_whole_and_the_next_open_completes_it() {
    let dir = TempDir::new("stop21");
    let p = dir.path().join("m.db");
    fill_20(&p);
    let c = db::open_at_20(&p, None).unwrap();
    c.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    let before = dump(&c);
    for stop in 0..db::MIGRATE_21.len() {
        let tx = c.unchecked_transaction().unwrap();
        assert!(db::migrate_21(&tx, stop).is_err(), "statement {stop}");
        drop(tx);
        assert_eq!(dump(&c), before, "statement {stop}");
    }
    // the count check: a statement that takes an entry with it rolls the step back
    c.execute_batch("CREATE TRIGGER lose AFTER DELETE ON memory BEGIN DELETE FROM handoff_item; END").unwrap();
    let before = dump(&c);
    drop(c);
    let e = db::open(&p).unwrap_err().to_string();
    assert!(e.contains("schema 21 would lose or orphan rows"), "{e}");
    let c = Connection::open(&p).unwrap();
    assert_eq!(dump(&c), before);
    c.execute_batch("DROP TRIGGER lose").unwrap();
    // the key check: a row that points at no memory rolls the step back too
    c.execute_batch("PRAGMA foreign_keys=OFF; INSERT INTO item_shown(host, session_id, memory_id) VALUES ('claude','idle',999999)").unwrap();
    let before = dump(&c);
    drop(c);
    let e = db::open(&p).unwrap_err().to_string();
    assert!(e.contains("schema 21 would lose or orphan rows") && e.ends_with("1 dangling keys"), "{e}");
    let c = Connection::open(&p).unwrap();
    assert_eq!(dump(&c), before);
    c.execute_batch("DELETE FROM item_shown WHERE memory_id=999999").unwrap();
    drop(c);
    assert_21(&db::open(&p).unwrap(), &dir);
}

#[test]
fn many_openers_of_a_schema_20_database_migrate_to_21_once() {
    let dir = TempDir::new("race21");
    let p = dir.path().join("m.db");
    fill_20(&p);
    let c = Connection::open(&p).unwrap();
    let of = tables_of(&c);
    let before = survivors(&c, &of);
    drop(c);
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
    assert_eq!(backups(dir.path()).len(), 1, "one migration, one copy");
    let c = db::open(&p).unwrap();
    assert_21(&c, &dir);
    assert_eq!(survivors(&c, &of), before);
}
