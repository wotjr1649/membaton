//! The `/hook/*` routes over real HTTP (M2b): status codes, empty-output causes, session rules,
//! injection, the delta and ack, and the Stop nudge. Real Git repositories in temporary folders.
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
mod common;

use common::harness::*;
use common::*;
use membaton::scope;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn repo(tag: &str) -> (TempDir, PathBuf) {
    let t = TempDir::new(tag);
    let p = t.path().join("repo");
    new_repo(&p);
    (t, p)
}

fn session_row(db: &rusqlite::Connection, host: &str, sid: &str) -> (String, String, Option<i64>, Option<i64>, i64, i64, i64, i64) {
    db.query_row(
        "SELECT worktree_id, project_id, host_pid, host_ctime, hook_seq, cursor_seq, served_seq, nudged FROM session WHERE host=?1 AND session_id=?2",
        [host, sid],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
    )
    .unwrap()
}

fn wt_id(p: &Path) -> String {
    scope::scope_id(&p.to_string_lossy())
}

fn pr_id(p: &Path) -> String {
    scope::scope_id(&p.join(".git").to_string_lossy())
}

fn out(v: &Value) -> &str {
    v["output"].as_str().unwrap()
}

fn log(v: &Value) -> String {
    v["log"].as_str().unwrap_or("").to_string()
}

#[test]
fn authentication_status_codes_and_validation() {
    let env = Env::start();
    let (_t, r) = repo("h1");
    let good = hreq("codex", "session-start", "s1", &r);
    let body = good.to_string();
    let derived = format!("Bearer {}", membaton::auth::derive(TOKEN, membaton::auth::now_ms() + 600_000));
    let master = format!("Bearer {TOKEN}");
    let wrong = format!("Bearer {}", TOKEN.replace('a', "b"));
    for route in ["session-start", "prompt", "stop", "ack"] {
        let p = format!("/hook/{route}");
        for (name, auth) in [("derived", Some(&derived)), ("wrong", Some(&wrong)), ("none", None)] {
            let hs: Vec<(&str, &str)> = auth.map(|a| ("Authorization", a.as_str())).into_iter().collect();
            assert_eq!(env.raw("POST", &p, &hs, body.as_bytes()).status, 401, "{route} {name}");
        }
    }
    // 413: over 1 MB (the cwd carries the excess); under the limit it is parsed (and answered 200)
    let mut big = good.clone();
    big["cwd"] = json!("x".repeat(1024 * 1024));
    let s = env.raw("POST", "/hook/session-start", &[("Authorization", &master)], big.to_string().as_bytes()).status;
    assert_eq!(s, 413);
    let mut near = good.clone();
    near["cwd"] = json!("x".repeat(1024 * 1024 - 1024));
    assert_eq!(env.raw("POST", "/hook/session-start", &[("Authorization", &master)], near.to_string().as_bytes()).status, 200);
    // 400: malformed JSON, a missing required field, an unknown host or event, a foreign event
    let post = |route: &str, b: &str| env.raw("POST", &format!("/hook/{route}"), &[("Authorization", &master)], b.as_bytes()).status;
    assert_eq!(post("session-start", "{not json"), 400);
    for field in ["host", "event", "session_id", "cwd"] {
        let mut b = good.clone();
        b.as_object_mut().unwrap().remove(field);
        assert_eq!(post("session-start", &b.to_string()), 400, "missing {field}");
    }
    let mut b = good.clone();
    b["host"] = json!("gemini");
    assert_eq!(post("session-start", &b.to_string()), 400, "unknown host");
    let mut b = good.clone();
    b["event"] = json!("post-tool");
    assert_eq!(post("session-start", &b.to_string()), 400, "unknown event");
    assert_eq!(post("prompt", &good.to_string()), 400, "event differs from the route's");
    assert_eq!(post("ack", &hreq("codex", "ack", "s1", &r).to_string()), 400, "ack needs seq");
    assert_eq!(post("session-start", r#"{"host":"codex","event":"session-start","session_id":5,"cwd":"x"}"#), 400, "wrong type");
    // optional fields may be absent or null
    let mut ok = good.clone();
    ok["source"] = Value::Null;
    assert_eq!(post("session-start", &ok.to_string()), 200);
}

#[test]
fn hooks_that_cannot_register_answer_200_with_empty_output_and_a_cause() {
    let env = Env::start();
    let (t, r) = repo("h2");
    // Claude without CLAUDE_PROJECT_DIR: not registered
    for ev in ["session-start", "prompt"] {
        let v = env.hook_ok(ev, &hreq("claude", ev, "c1", &r));
        assert_eq!(out(&v), "");
        assert!(log(&v).contains("CLAUDE_PROJECT_DIR"), "{v}");
    }
    // a new session whose anchor has no scope (no Git, no marker)
    let plain = t.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let v = env.hook_ok("session-start", &hreq("codex", "session-start", "c2", &plain));
    assert_eq!(out(&v), "");
    assert!(log(&v).contains("no scope"), "{v}");
    // unknown session on stop and ack
    let v = env.hook_ok("stop", &hreq("codex", "stop", "nope", &r));
    assert_eq!((out(&v), log(&v).contains("unknown session")), ("", true), "{v}");
    let mut a = hreq("codex", "ack", "nope", &r);
    a["seq"] = json!(5);
    let v = env.hook_ok("ack", &a);
    assert_eq!((out(&v), log(&v).contains("unknown session")), ("", true), "{v}");
    assert_eq!(count(&env.db(), "SELECT count(*) FROM session"), 0, "nothing was registered");
}

#[test]
fn session_id_is_1_to_256_bytes_without_control_characters() {
    let env = Env::start();
    let (_t, r) = repo("h3");
    let tries = [("", false), ("a", true), (&"b".repeat(256), true), (&"c".repeat(257), false), ("d\u{1}e", false), ("f\ng", false)];
    for (sid, ok) in tries {
        let v = env.hook_ok("session-start", &hreq("codex", "session-start", sid, &r));
        let n = count(&env.db(), &format!("SELECT count(*) FROM session WHERE session_id='{}'", sid.replace('\'', "''")));
        assert_eq!(n, i64::from(ok), "{sid:?} {v}");
        assert_eq!(log(&v).contains("bad session_id"), !ok, "{sid:?} {v}");
    }
    // stop and ack name the same cause for a bad id
    assert!(log(&env.hook_ok("stop", &hreq("codex", "stop", &"c".repeat(257), &r))).contains("bad session_id"));
}

#[test]
fn session_start_injects_and_writes_a_metrics_row() {
    let env = Env::start();
    let (_t, r) = repo("h4");
    let v = env.hook_ok("session-start", &hreq("codex", "session-start", "A", &r));
    assert_eq!(out(&v), "", "nothing stored yet");
    assert_eq!(count(&env.db(), "SELECT count(*) FROM metrics WHERE point='session_start'"), 1, "an empty injection writes a row too");
    // A stores a decision and a checkpoint through MCP (Codex rule)
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "cache", "title": "Use Redis for the cache", "body": "decided"}), None, Some("A"));
    env.call_ok(Era::Init, "work_checkpoint", json!({"goal": "Wire the cache", "next": ["add tests"]}), None, Some("A"));
    let v = env.hook_ok("session-start", &hreq("codex", "session-start", "B", &r));
    let text = out(&v);
    assert!(text.starts_with("<membaton-data nonce="), "{text}");
    assert!(text.contains("Use Redis for the cache") && text.contains("Wire the cache") && text.contains("add tests"), "{text}");
    assert!(text.contains("Decisions written by agents:"), "{text}");
    assert_eq!(v["seq"], Value::Null);
    let db = env.db();
    let (items, chars): (i64, i64) = db
        .query_row("SELECT items, chars FROM metrics WHERE session_id='B' AND point='session_start'", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!((items, chars), (2, text.chars().count() as i64));
    // seq is shared by memory rows and hook_seq (M1: max_seq = next_seq - 1)
    let max: i64 = db.query_row("SELECT CAST(v AS INTEGER) - 1 FROM meta WHERE k='next_seq'", [], |r| r.get(0)).unwrap();
    assert_eq!(session_row(&db, "codex", "B").5, max, "the cursor sits at the current maximum seq");
    let newest: i64 = db.query_row("SELECT max(seq) FROM memory", [], |r| r.get(0)).unwrap();
    assert!(session_row(&db, "codex", "B").5 >= newest, "no memory row is newer than the cursor");
}

#[test]
fn a_decision_whose_head_is_not_an_ancestor_is_labelled_reverify_over_http() {
    let env = Env::start();
    let (_t, r) = repo("h5");
    env.hook_ok("session-start", &hreq("codex", "session-start", "A", &r));
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "t1", "title": "Written at the first commit", "body": "b"}), None, Some("A"));
    // a decision whose head_sha is not an ancestor of HEAD: switch to an unrelated branch
    git(&r, &["checkout", "-q", "--orphan", "other"]);
    commit(&r, "unrelated");
    let v = env.hook_ok("session-start", &hreq("codex", "session-start", "B", &r));
    assert!(out(&v).contains("Written at the first commit [reverify]"), "{}", out(&v));
}

#[test]
fn prompt_delta_and_ack_move_the_cursor_only_up_to_the_served_seq_and_never_back() {
    let env = Env::start();
    let (_t, r) = repo("h6");
    env.hook_ok("session-start", &hreq("codex", "session-start", "A", &r));
    env.hook_ok("session-start", &hreq("codex", "session-start", "B", &r));
    let d1 = env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "one", "title": "first delta", "body": "b"}), None, Some("A"));
    let db = env.db();
    let seq1: i64 = db.query_row("SELECT seq FROM memory WHERE id=?1", [d1["id"].as_i64().unwrap()], |r| r.get(0)).unwrap();
    let cursor = || session_row(&env.db(), "codex", "B").5;
    let c0 = cursor();
    assert!(c0 < seq1);
    // the writer does not see its own write
    assert_eq!(out(&env.hook_ok("prompt", &hreq("codex", "prompt", "A", &r))), "");
    let v = env.hook_ok("prompt", &hreq("codex", "prompt", "B", &r));
    assert!(out(&v).contains("first delta") && out(&v).contains("Changes from other sessions"), "{v}");
    assert_eq!(v["seq"], seq1);
    assert_eq!(session_row(&env.db(), "codex", "B").6, seq1, "served_seq is recorded");
    assert_eq!(cursor(), c0, "the prompt alone does not move the cursor");
    // no ack: the item appears again
    let again = env.hook_ok("prompt", &hreq("codex", "prompt", "B", &r));
    assert!(out(&again).contains("first delta"));
    assert_eq!(count(&env.db(), "SELECT count(*) FROM metrics WHERE session_id='B' AND point='prompt'"), 2);
    // an ack beyond the served seq stops at the served seq
    let ack = |s: i64| {
        let mut a = hreq("codex", "ack", "B", &r);
        a["seq"] = json!(s);
        let v = env.hook_ok("ack", &a);
        assert_eq!((out(&v), &v["seq"]), ("", &Value::Null), "{v}");
    };
    ack(seq1 + 100);
    assert_eq!(cursor(), seq1);
    ack(c0); // a smaller ack never moves it back
    assert_eq!(cursor(), seq1);
    let v = env.hook_ok("prompt", &hreq("codex", "prompt", "B", &r));
    assert_eq!((out(&v), &v["seq"]), ("", &Value::Null), "nothing new after the ack");
}

#[test]
fn registration_refreshes_pid_and_ctime_on_every_hook_and_the_cursor_never_moves_back() {
    let env = Env::start();
    let (_t, r) = repo("h7");
    let mut b = hreq("claude", "session-start", "S", &r);
    b["claude_project_dir"] = json!(r.to_string_lossy());
    b["host_pid"] = json!(111);
    b["host_ctime"] = json!(222);
    env.hook_ok("session-start", &b);
    let db = env.db();
    let row = session_row(&db, "claude", "S");
    assert_eq!((row.2, row.3), (Some(111), Some(222)));
    assert_eq!((row.0, row.1), (wt_id(&r), pr_id(&r)));
    let mut last_seq = row.4;
    for (ev, pid, ct) in [("prompt", 333, 444), ("stop", 555, 666), ("session-start", 777, 888)] {
        let mut b = hreq("claude", ev, "S", &r);
        b["claude_project_dir"] = json!(r.to_string_lossy());
        b["host_pid"] = json!(pid);
        b["host_ctime"] = json!(ct);
        env.hook_ok(ev, &b);
        let row = session_row(&env.db(), "claude", "S");
        assert_eq!((row.2, row.3), (Some(pid), Some(ct)), "{ev}");
        assert!(row.4 > last_seq, "hook_seq grows on every hook ({ev})");
        last_seq = row.4;
    }
    // a Codex session has no host process columns, even if the body carries them
    let mut c = hreq("codex", "session-start", "X", &r);
    c["host_pid"] = json!(1);
    c["host_ctime"] = json!(2);
    env.hook_ok("session-start", &c);
    assert_eq!(session_row(&env.db(), "codex", "X").2, None);
    // the cursor is never lowered, also by a session-start of a known session
    db.execute("UPDATE session SET cursor_seq = 100000 WHERE session_id='S'", []).unwrap();
    env.hook_ok("session-start", &hreq("claude", "session-start", "S", &r));
    assert_eq!(session_row(&env.db(), "claude", "S").5, 100000);
}

#[test]
fn worktree_follows_cwd_only_within_the_project() {
    let env = Env::start();
    let (t, r) = repo("h8");
    let linked = t.path().join("linked");
    git(&r, &["worktree", "add", "-q", linked.to_str().unwrap(), "-b", "wt2"]);
    let (_t2, other) = repo("h8b");
    // Codex: anchor is cwd. A later cwd in another worktree of the project moves only the worktree.
    env.hook_ok("session-start", &hreq("codex", "session-start", "K", &r));
    let row = session_row(&env.db(), "codex", "K");
    assert_eq!((row.0.clone(), row.1.clone()), (wt_id(&r), pr_id(&r)));
    let v = env.hook_ok("prompt", &hreq("codex", "prompt", "K", &linked));
    assert_eq!(log(&v), "");
    let row = session_row(&env.db(), "codex", "K");
    assert_eq!((row.0.clone(), row.1.clone()), (wt_id(&linked), pr_id(&r)), "same project, another worktree");
    // cwd in another repository: ignored and logged, the session scope stays, the answer is the usual one
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "keep", "title": "stays in the first project", "body": "b"}), None, Some("K"));
    env.hook_ok("session-start", &hreq("codex", "session-start", "L", &r));
    let v = env.hook_ok("prompt", &hreq("codex", "prompt", "K", &other));
    assert!(log(&v).contains("cwd ignored"), "{v}");
    let row = session_row(&env.db(), "codex", "K");
    assert_eq!((row.0.clone(), row.1.clone()), (wt_id(&linked), pr_id(&r)), "the session scope stays");
    let v = env.hook_ok("session-start", &hreq("codex", "session-start", "K", &other));
    assert!(log(&v).contains("cwd ignored") && out(&v).contains("stays in the first project"), "{v}");
    // Claude: the project comes from CLAUDE_PROJECT_DIR; cwd in the project's other worktree at
    // registration picks that worktree, a cwd in another repository falls back to the anchor's
    let mut b = hreq("claude", "session-start", "M", &linked);
    b["claude_project_dir"] = json!(r.to_string_lossy());
    env.hook_ok("session-start", &b);
    let row = session_row(&env.db(), "claude", "M");
    assert_eq!((row.0, row.1), (wt_id(&linked), pr_id(&r)));
    let mut b = hreq("claude", "session-start", "N", &other);
    b["claude_project_dir"] = json!(r.to_string_lossy());
    let v = env.hook_ok("session-start", &b);
    assert!(log(&v).contains("cwd ignored"), "{v}");
    let row = session_row(&env.db(), "claude", "N");
    assert_eq!((row.0, row.1), (wt_id(&r), pr_id(&r)));
}

fn nudged(db: &rusqlite::Connection, sid: &str) -> i64 {
    session_row(db, "codex", sid).7
}

fn is_block(v: &Value) -> bool {
    let o: Value = serde_json::from_str(out(v)).unwrap_or(Value::Null);
    o["decision"] == "block" && o["reason"].as_str().is_some_and(|r| r.contains("work_checkpoint"))
}

fn stop(env: &Env, sid: &str, r: &Path, active: bool) -> Value {
    let mut b = hreq("codex", "stop", sid, r);
    b["stop_hook_active"] = json!(active);
    env.hook_ok("stop", &b)
}

#[test]
fn stop_nudge_conditions() {
    let env = Env::start();
    let (_t, r) = repo("h9");
    for s in ["clean", "active", "dirty", "head", "wrote", "twice"] {
        env.hook_ok("session-start", &hreq("codex", "session-start", s, &r));
    }
    // nothing changed since the start: no nudge
    assert_eq!(out(&stop(&env, "clean", &r, false)), "");
    // the working tree changes from here on
    std::fs::write(r.join("dirty.txt"), "x").unwrap();
    // stop_hook_active true: no nudge, and nudged stays 0 so a later Stop may still nudge
    assert_eq!(out(&stop(&env, "active", &r, true)), "");
    assert_eq!(nudged(&env.db(), "active"), 0);
    assert!(is_block(&stop(&env, "active", &r, false)), "a later Stop still nudges");
    // the working-tree hash differs: nudge once, and set nudged
    let v = stop(&env, "dirty", &r, false);
    assert!(is_block(&v), "{v}");
    assert_eq!(nudged(&env.db(), "dirty"), 1);
    assert_eq!(out(&stop(&env, "dirty", &r, false)), "", "at most once per session");
    // a session that wrote a checkpoint is not nudged
    env.call_ok(Era::Init, "work_checkpoint", json!({"goal": "handoff written"}), None, Some("wrote"));
    assert_eq!(out(&stop(&env, "wrote", &r, false)), "");
    assert_eq!(nudged(&env.db(), "wrote"), 0);
    // a clean tree: HEAD moved by a commit
    git(&r, &["add", "-A"]);
    commit(&r, "second.txt");
    assert!(is_block(&stop(&env, "head", &r, false)), "HEAD changed");
    assert!(is_block(&stop(&env, "twice", &r, false)));
    assert_eq!(out(&stop(&env, "twice", &r, false)), "");
    // a stop never registers a session
    assert_eq!(count(&env.db(), "SELECT count(*) FROM session WHERE session_id='ghost'"), 0);
    assert!(log(&stop(&env, "ghost", &r, false)).contains("unknown session"));
    assert_eq!(count(&env.db(), "SELECT count(*) FROM session WHERE session_id='ghost'"), 0);
}

#[test]
fn stop_after_only_a_status_change_that_is_reverted_does_not_nudge() {
    let env = Env::start();
    let (_t, r) = repo("h10");
    env.hook_ok("session-start", &hreq("codex", "session-start", "r", &r));
    std::fs::write(r.join("tmp.txt"), "x").unwrap();
    std::fs::remove_file(r.join("tmp.txt")).unwrap();
    assert_eq!(out(&stop(&env, "r", &r, false)), "");
    assert_eq!(nudged(&env.db(), "r"), 0);
}
