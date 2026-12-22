//! 0005 plan step L6: the evaluations of spec section 7, each against a daemon started directly with
//! `membaton daemon run` (debug build, test home, free port), the admin routes called over HTTP with the test token
//! and MCP where the spec says MCP. Hidden and deleted are read with read-only SQL.
#![cfg(debug_assertions)]
use crate::common;

use common::{Legacy, TempDir};
use common::harness::{Env, Era, TOKEN, hreq};
use membaton::{auth, policy};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const D: i64 = policy::DAY;
const H: i64 = policy::HOUR;

/// A folder with a `.membaton` marker file: a non-Git project.
fn project() -> TempDir {
    let d = TempDir::new("evalproj");
    std::fs::write(d.path().join(".membaton"), "").unwrap();
    d
}

fn cwd(p: &TempDir) -> String {
    p.path().to_string_lossy().into_owned()
}

/// A Codex session registered in the project, so MCP calls bind to it.
fn session(env: &Env, p: &TempDir, sid: &str) {
    env.hook_ok("session-start", &hreq("codex", "session-start", sid, p.path()));
}

/// A checkpoint row of the retired writer in the worktree of a registered session, written straight into the database at the real clock (0028 left the old
/// rows in place and no tool writes one any more; these tests are about what stays with them: forget, purge, restore and expiry).
fn legacy_checkpoint(env: &Env, session: &str, goal: &str, sources: &[i64]) -> i64 {
    let c = Connection::open(env.db_path()).unwrap();
    c.busy_timeout(Duration::from_secs(10)).unwrap();
    let (project, worktree): (String, String) = c.query_row("SELECT project_id, worktree_id FROM session WHERE session_id = ?1", [session], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let w = auth::now_ms();
    Legacy { project: &project, worktree: &worktree, expires_ms: Some(w + 30 * D), ..Legacy::new(session, goal, sources) }.seed(&c, w)
}

fn admin(env: &Env, op: &str, body: Value) -> (u16, Value) {
    let a = format!("Bearer {TOKEN}");
    let r = env.raw("POST", &format!("/admin/memory/{op}"), &[("Authorization", &a), ("Content-Type", "application/json")], body.to_string().as_bytes());
    (r.status, r.json())
}

fn ok(env: &Env, op: &str, body: Value) -> Value {
    let (s, v) = admin(env, op, body);
    assert_eq!(s, 200, "{op}: {v}");
    v
}

fn ro(env: &Env) -> Connection {
    Connection::open_with_flags(env.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn q(env: &Env, sql: &str) -> i64 {
    ro(env).query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Whether the bytes of the .db or -wal file contain `frag`.
fn in_files(env: &Env, frag: &str) -> bool {
    let p = env.db_path();
    [p.clone(), p.with_file_name("membaton.db-wal")]
        .iter()
        .filter_map(|f| std::fs::read(f).ok())
        .any(|b| b.windows(frag.len()).any(|w| w == frag.as_bytes()))
}

/// Random lowercase letters (8 random bytes mapped to a-z), unique enough to be one fragment.
fn rand_letters(n: usize) -> String {
    auth::random_bytes(n).iter().map(|b| (b'a' + b % 26) as char).collect()
}

fn rand_from(set: &[u8], n: usize) -> String {
    auth::random_bytes(n).iter().map(|b| set[*b as usize % set.len()] as char).collect()
}

// ---- 1. Lifetime ----

#[test]
fn lifetime_add_forget_cascade_list_restore_and_agent_rejected() {
    let env = Env::start();
    let p = project();
    session(&env, &p, "s1");
    let d = ok(&env, "decision-add", json!({"cwd": cwd(&p), "topic": "auth", "title": "use tokens", "body": "rule"}))["id"].as_i64().unwrap();
    let c = legacy_checkpoint(&env, "s1", "built on the rule", &[d]);
    // 0012 spec 5: a plan naming the checkpoint it would also hide, then the forget confirmed with its token
    let plan = ok(&env, "forget", json!({"cwd": cwd(&p), "id": d}));
    assert_eq!((plan["would_hide"].clone(), plan["ids"].clone()), (json!(1), json!([c])), "{plan}");
    let f = ok(&env, "forget", json!({"cwd": cwd(&p), "id": d, "confirm": plan["confirm"]}));
    assert_eq!((f["root_id"].as_i64(), f["forgotten"].clone()), (Some(d), json!([d])));
    assert_eq!(f["cascade"], json!([{"id": c, "title": "built on the rule"}]), "storage.md 5: the cascade");
    let all = ok(&env, "list", json!({"cwd": cwd(&p), "all": true}))["rows"].clone();
    for id in [d, c] {
        let r = all.as_array().unwrap().iter().find(|r| r["id"] == id).unwrap();
        assert!(r["state"] == "forgotten" && r["forget_root_id"] == d && r["restorable_until"].is_i64(), "{r}");
    }
    assert_eq!(ok(&env, "list", json!({"cwd": cwd(&p)}))["rows"], json!([]), "forgotten rows leave recall");
    let (err, text) = env.call(Era::Init, "decision_upsert", json!({"topic_key": "auth", "title": "agent rewrite", "body": "x"}), None, Some("s1"));
    assert!(err && text.contains(policy::FORGOTTEN_TOPIC), "storage.md 3.3: {text}");
    assert_eq!(ok(&env, "restore", json!({"cwd": cwd(&p), "root_id": d}))["restored"], json!([d, c]));
    assert_eq!(q(&env, &format!("SELECT count(*) FROM memory WHERE id IN ({d},{c}) AND state='active'")), 2);
    assert_eq!(q(&env, "SELECT count(*) FROM tombstone"), 0, "restore removes the tombstone");
    let (err, text) = env.call(Era::Init, "decision_upsert", json!({"topic_key": "auth", "title": "agent rewrite", "body": "x"}), None, Some("s1"));
    assert!(err && text.contains(policy::USER_DECISION), "a restored CLI decision still refuses agents: {text}");
}

// ---- 2. Expiry canary ----

/// Restarts the daemon at this clock offset and waits until its start tick has run.
fn at(env: &mut Env, offset: i64, skipped: bool) -> i64 {
    let log = env.dir.path().join("logs").join("hook.log");
    let skips = || std::fs::read_to_string(&log).unwrap_or_default().matches("prune: skipped").count();
    let before = skips();
    env.set_vars(&[("MEMBATON_TEST_CLOCK_OFFSET_MS", &offset.to_string())]);
    env.restart().unwrap();
    let now = auth::now_ms() + offset;
    let until = Instant::now() + Duration::from_secs(15);
    // the start tick: a skip is logged; otherwise its clock call moves high_water_ms to the wall clock
    let done = || {
        if skipped {
            skips() > before
        } else {
            ro(env).query_row("SELECT CAST(v AS INTEGER) FROM meta WHERE k='high_water_ms'", [], |r| r.get::<_, i64>(0)).is_ok_and(|hw| hw >= now - 60_000)
        }
    };
    while !done() {
        assert!(Instant::now() < until, "start tick at offset {offset}");
        std::thread::sleep(Duration::from_millis(100));
    }
    now
}

fn present(env: &Env, id: i64) -> bool {
    q(env, &format!("SELECT count(*) FROM memory WHERE id={id}")) == 1
}

fn hidden(env: &Env, id: i64, now: i64) -> bool {
    q(env, &format!("SELECT count(*) FROM memory WHERE id={id} AND state='active' AND expires_ms > {now}")) == 0
}

fn seeded(env: &Env) -> i64 {
    q(env, "SELECT (SELECT count(*) FROM metrics WHERE host='canary') + (SELECT count(*) FROM tombstone WHERE key='canary')")
}

/// A jump to `offset` days: the start tick skips prune without recording a jump; `membaton prune` accepts it.
fn jump(env: &mut Env, days: i64) -> i64 {
    let now = at(env, days * D, true);
    assert!(q(env, "SELECT count(*) FROM meta WHERE k='jump_since_ms'") == 0, "the tick records no jump");
    let v = ok(env, "prune", json!({}));
    assert!(v["accepted_ms"].is_i64() && v["held_until"].is_i64() && v["complete"] == true, "{v}");
    now
}

/// Steps of at most 12 hours past the 24-hour hold, restarting each time.
fn past_hold(env: &mut Env, days: i64) -> i64 {
    let mut now = 0;
    for o in [days * D + 12 * H, days * D + 24 * H, days * D + 25 * H] {
        now = at(env, o, false);
    }
    now
}

#[test]
#[ignore = "about a minute: 16 daemon restarts"]
fn expiry_canary() {
    let mut env = Env::start();
    let p = project();
    session(&env, &p, "s1");
    let c = legacy_checkpoint(&env, "s1", "canary checkpoint", &[]);
    let d = env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "canary", "title": "canary decision", "body": "x"}), None, Some("s1"))["id"].as_i64().unwrap();
    env.stop();
    let real = auth::now_ms();
    let w = Connection::open(env.db_path()).unwrap();
    w.execute("INSERT INTO metrics(at_ms, host, point) VALUES (?1, 'canary', 'seed')", [real - 31 * D]).unwrap();
    w.execute("INSERT INTO tombstone(project_id, key_type, key, at_ms, until_ms) VALUES ('x', 'topic', 'canary', ?1, ?2)", [real - 2 * D, real - H]).unwrap();
    drop(w);
    let now = jump(&mut env, 31);
    assert_eq!(seeded(&env), 2, "day 31: the start tick skipped prune and the accepted jump holds deletion");
    assert!(hidden(&env, c, now) && present(&env, c), "day 31: the checkpoint is hidden and still present");
    past_hold(&mut env, 31);
    assert_eq!(seeded(&env), 0, "past the hold: the seeded metrics and tombstone rows go");
    assert!(present(&env, c), "its expiry plus grace is day 37");
    let now = jump(&mut env, 38);
    assert!(hidden(&env, c, now) && present(&env, c));
    past_hold(&mut env, 38);
    assert!(!present(&env, c) && present(&env, d), "past day 38: the checkpoint is deleted, the decision present");
    let now = jump(&mut env, 91);
    assert!(hidden(&env, d, now) && present(&env, d), "day 91: the decision is hidden and present");
    past_hold(&mut env, 91);
    assert!(present(&env, d), "its expiry plus grace is day 97");
    jump(&mut env, 98);
    past_hold(&mut env, 98);
    assert!(!present(&env, d), "past day 98: the decision is deleted");
}

// ---- 3. Purge with redaction off ----

fn purge_by_plan(env: &Env, p: &TempDir, id: i64) -> Value {
    let plan = ok(env, "purge-plan", json!({"cwd": cwd(p), "id": id}));
    let planned: Vec<Value> = plan["rows"].as_array().unwrap().iter().map(|r| r["id"].clone()).collect();
    ok(env, "purge", json!({"cwd": cwd(p), "id": id, "planned": planned}))
}

#[test]
fn purge_with_redaction_off_leaves_no_fragment() {
    let no_redact = std::ffi::OsStr::new("1");
    let mut env = Env::start_env(json!({"retention": {"grace": "1h"}}), &[("MEMBATON_TEST_NO_REDACT", no_redact)]);
    let p = project();
    session(&env, &p, "s1");
    let secrets: Vec<String> = (0..20).map(|_| rand_letters(8)).collect();
    let mut ids = Vec::new();
    for (i, s) in secrets.iter().enumerate() {
        let d = ok(&env, "decision-add", json!({"cwd": cwd(&p), "topic": format!("purge-{i}"), "title": format!("title {s}"), "body": format!("body {s} end")}))["id"].as_i64().unwrap();
        legacy_checkpoint(&env, "s1", &format!("cites {i}"), &[d]);
        ids.push(d);
    }
    let topic = rand_letters(8);
    let key = format!("key-{topic}");
    let t = ok(&env, "decision-add", json!({"cwd": cwd(&p), "topic": key, "title": "topic holder", "body": "x"}))["id"].as_i64().unwrap();
    for s in secrets.iter().chain([&topic]) {
        assert!(in_files(&env, s), "positive control: {s} is in the .db or -wal bytes");
    }
    for id in ids.iter().chain([&t]) {
        let v = purge_by_plan(&env, &p, *id);
        assert!(v["complete"] == true && v["deleted"].as_array().unwrap().len() == if *id == t { 1 } else { 2 }, "{v}");
    }
    for s in &secrets {
        assert!(!in_files(&env, s), "after its purge: {s}");
    }
    assert_eq!(q(&env, &format!("SELECT count(*) FROM tombstone WHERE key_type='topic' AND key='{key}'")), 1);
    assert_eq!(q(&env, &format!("SELECT count(*) FROM memory WHERE instr(coalesce(topic_key,'') || norm_text, '{topic}') > 0")), 0);
    assert_eq!(q(&env, &format!("SELECT count(*) FROM memory_source WHERE instr(coalesce(source_topic,'') || source_title, '{topic}') > 0")), 0);
    assert!(in_files(&env, &topic), "the tombstone holds the topic key until its until_ms");
    // reading: retention.grace is 1h in this test, so the tombstone's until_ms passes inside the 1-day normal clock band
    env.set_vars(&[("MEMBATON_TEST_NO_REDACT", "1"), ("MEMBATON_TEST_CLOCK_OFFSET_MS", &(2 * H).to_string())]);
    env.restart().unwrap();
    let v = ok(&env, "prune", json!({}));
    assert!(v["complete"] == true && v["deleted"].is_u64(), "{v}");
    assert_eq!(q(&env, "SELECT count(*) FROM tombstone"), 0);
    assert!(!in_files(&env, &topic), "after until_ms and membaton prune");
}

#[test]
fn a_blocked_purge_is_incomplete_and_prune_completes_it_also_during_a_hold() {
    let mut env = Env::start();
    let p = project();
    let add = |env: &Env, t: &str| ok(env, "decision-add", json!({"cwd": cwd(&p), "topic": t, "title": "t", "body": "b"}))["id"].as_i64().unwrap();
    let blocked = |env: &Env, id: i64| {
        let reader = Connection::open(env.db_path()).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
        assert_eq!(purge_by_plan(env, &p, id)["complete"], false, "an open read transaction blocks the cleanup");
        drop(reader);
    };
    let a = add(&env, "a");
    blocked(&env, a);
    let v = ok(&env, "prune", json!({}));
    assert!(v["complete"] == true && v["deleted"].is_u64(), "{v}");
    let b = add(&env, "b");
    env.set_vars(&[("MEMBATON_TEST_CLOCK_OFFSET_MS", &(3 * D).to_string())]);
    env.restart().unwrap();
    assert!(ok(&env, "prune", json!({}))["held_until"].is_i64(), "a jump accepted: a hold");
    blocked(&env, b);
    let v = ok(&env, "prune", json!({}));
    assert!(v["held_until"].is_i64() && v["complete"] == true, "{v}");
}

// ---- 4. Redaction on ----

#[test]
fn redaction_on_stores_no_fragment() {
    let env = Env::start();
    let p = project();
    session(&env, &p, "s1");
    let an: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let up: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let lo: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut secrets: Vec<(String, String)> = Vec::new(); // (secret, its unique fragment)
    for (prefix, set, n) in [("sk-", an, 30), ("ghp_", an, 36), ("AKIA", up, 16), ("AIza", an, 35), ("xoxb-", an, 24), ("sk_live_", an, 24), ("glpat-", an, 24), ("hf_", an, 34), ("gsk_", an, 40), ("npm_", an, 36)] {
        let tail = format!("{}7", rand_from(set, n - 1)); // a digit, which sk- and glpat- need
        secrets.push((format!("{prefix}{tail}"), tail[..12].to_string()));
    }
    for key in ["password: ", "passwd=", "secret: ", "token=", "api_key=", "api-key: ", "apikey=", "비밀번호: ", "암호=", "토큰: "] {
        let v = rand_from(lo, 14);
        secrets.push((format!("{key}{v}"), v));
    }
    for (i, (s, frag)) in secrets.iter().enumerate() {
        let body = format!("note {s} end");
        let a = ok(&env, "decision-add", json!({"cwd": cwd(&p), "topic": format!("ra-{i}"), "title": "cli", "body": body}))["id"].as_i64().unwrap();
        let m = env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": format!("rm-{i}"), "title": "mcp", "body": body}), None, Some("s1"))["id"].as_i64().unwrap();
        for id in [a, m] {
            let stored: String = ro(&env).query_row("SELECT body FROM memory WHERE id=?1", [id], |r| r.get(0)).unwrap();
            assert!(stored.contains("[REDACTED]") && !stored.contains(frag.as_str()), "{s}: {stored}");
        }
    }
    for (s, frag) in &secrets {
        assert!(!in_files(&env, frag), "{s}: no fragment in the files");
    }
}

// ---- 5. Knowledge items: E8 and E14 (docs/specs/evaluation.md) ----

use crate::knowledge::{self as k, Bed};

/// Restarts the daemon at this offset in days; reads judge expiry by the moved clock at once (only deletion waits after a jump).
fn moved(b: &mut Bed, days: i64) {
    b.env.set_vars(&[("MEMBATON_TEST_CLOCK_OFFSET_MS", &(days * D).to_string())]);
    b.env.restart().unwrap();
}

#[test]
fn e8_items_expire_on_their_day_nothing_else_extends_them_and_anchors_drift_in_their_worktree_only() {
    let mut b = Bed::new("e8");
    let cx = b.codex("cx");
    b.tracked("a.txt", b"alpha\nbeta\ngamma\n");
    b.git(&["-c", "user.email=t@example.invalid", "-c", "user.name=t", "commit", "-qm", "a"]);
    let plain = k::id(&b.write(&cx, k::item("fact", "plain", "said once")));
    let sure = k::id(&b.write(&cx, k::quoted(k::item("lesson", "sure", "said by the user"))));
    let anchored = k::id(&b.write(&cx, k::with(k::item("reference", "where", "the letters"), json!({"anchors": [{"path": "a.txt", "line": 2, "lines": 1}]}))));
    let day = |b: &Bed, id: i64| {
        let (made, expires): (i64, i64) = b.env.db().query_row("SELECT created_ms, expires_ms FROM memory WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        (expires - made + H) / D
    };
    assert_eq!([day(&b, plain), day(&b, sure), day(&b, anchored)], [90, 90, 90]);
    moved(&mut b, 80);
    // many reads, an assurance, an edit of another item and a new commit
    for _ in 0..5 {
        b.get(&cx, plain);
        b.call(&cx, "memory_recall", json!({"query": "said"}));
    }
    assert_eq!(b.write(&cx, k::with(k::item("fact", "plain", "said once"), json!({"id": plain})))["unchanged"], json!(true));
    b.write(&cx, k::item("fact", "another", "item"));
    b.git(&["-c", "user.email=t@example.invalid", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "b"]);
    assert_eq!([day(&b, plain), day(&b, sure), day(&b, anchored)], [90, 90, 90]);
    // another worktree of the same project, where the cited line changes
    let other = b.repo.parent().unwrap().join("other");
    b.git(&["worktree", "add", "-q", &other.to_string_lossy()]);
    b.env.hook_ok("session-start", &hreq("codex", "session-start", "wt", &other));
    std::fs::write(other.join("a.txt"), "alpha\nBETA\ngamma\n").unwrap();
    std::fs::write(b.repo.join("a.txt"), "delta\nalpha\nbeta\ngamma\n").unwrap();
    let get = |b: &Bed, sid: &str| b.env.call_ok(Era::Init, "memory_get", json!({"id": anchored}), None, Some(sid));
    assert_eq!((get(&b, "cx")["verification"].as_str(), get(&b, "wt")["verification"].as_str()), (Some("anchored"), Some("drifted")), "moved lines hold, changed ones drift there only");
    moved(&mut b, 91);
    for id in [plain, sure, anchored] {
        assert_eq!(get_state(&b, id), "expired", "day 91: {id}");
    }
    assert_eq!(b.call(&cx, "memory_recall", json!({"query": "said"})), json!([]));
}

fn get_state(b: &Bed, id: i64) -> String {
    b.env.call_ok(Era::Init, "memory_get", json!({"id": id}), None, Some("cx"))["state"].as_str().unwrap_or("").to_string()
}

#[test]
fn e14_live_decisions_of_the_old_schema_are_carried_over() {
    let mut b = Bed::new("e14");
    let cx = b.codex("cx");
    let ordinary = k::id(&b.write(&cx, json!({"topic_key": "ordinary", "title": "kestrel ordinary", "body": "one"})));
    let standing = k::id(&b.write(&cx, k::quoted(json!({"topic_key": "standing", "title": "kestrel standing", "body": "two", "standing": true, "expected_revision": 0, "expected_state": "none"}))));
    let user = k::id(&b.cli("decision-add", json!({"topic": "user", "title": "kestrel user", "body": "three"})));
    b.env.stop();
    let old = "SELECT json_array(id, topic_key, title, body, revision, host, session_id, created_ms, verified_ms, expires_ms, standing) FROM memory ORDER BY id";
    let rows = |c: &Connection| -> Vec<String> { c.prepare(old).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect() };
    let before = {
        let c = b.env.db();
        common::to_schema_13(&c);
        rows(&c)
    };
    b.env.restart().unwrap();
    assert_eq!(rows(&b.env.db()), before, "same ids, text, writer, times, expiry and standing mark");
    for (id, verification, standing) in [(ordinary, "unverified", false), (standing, "confirmed", true), (user, "confirmed", false)] {
        let g = b.get(&cx, id);
        assert_eq!((g["verification"].as_str(), g["standing"].as_bool(), g["state"].as_str()), (Some(verification), Some(standing), Some("live")), "{g}");
    }
    let found = b.call(&cx, "memory_recall", json!({"query": "kestrel"}));
    assert_eq!(k::ids(&found).len(), 3, "recalled as before: {found}");
}
