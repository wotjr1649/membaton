//! Session memory exclusion (0017 P8c, U120): the marker, the first-line command, the worktree default, the daemon's
//! enforcement over hooks, MCP, queued and in-flight summaries, delivery rows and quote candidates, and the previous behavior
//! of normal sessions. Synthetic homes and ports only.
#![cfg(debug_assertions)]
use crate::common;

use common::harness::Fake as Proc;
use common::harness::*;
use common::m2c::*;
use common::*;
use membaton::core::Core;
use membaton::exclusion;
use membaton::hook::{HookRequest, HookResponse};
use membaton::policy;
use membaton::git;
use membaton::scope::{self, Git, Host};
use membaton::handoff;
use membaton::summarizer::backend::fake::{Fake as Stub, Step};
use membaton::summarizer::backend::{self, Backend, Reply, Request};
use membaton::summarizer;
use membaton::language::Language;
use membaton::settings;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MIN: i64 = 60_000;
const DTOKEN: &str = "5f1c0e9a7b3d2c4e6f8a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f708192a3b4";
const TITLE: &str = "Use Redis for the cache";
/// What the fake's default answer puts into a document: its goal and one item in each of the five sections.
const SUMMARY_ITEMS: i64 = 6;

/// The in-process fake still scripts its answers in the retired checkpoint shape (changed, why, verified, open, next); the summarizer now reads the edit of the
/// handoff document (skip, goal, goal_done, add{changed, agreed, tried, open, next}, remove, conflicts). This puts a scripted answer of the old shape into the new one
/// (why becomes one agreed item, verified the tried items) and leaves any other text as it is, so a malformed script stays malformed.
/// (Copied from digest.rs: the test modules share no helper of their own.)
fn reshape(text: &str) -> String {
    let Ok(Value::Object(mut o)) = serde_json::from_str::<Value>(text) else { return text.to_string() };
    if o.contains_key("add") || !o.contains_key("changed") {
        return text.to_string();
    }
    let why = o.remove("why").and_then(|w| w.as_str().map(str::to_string)).filter(|w| !w.is_empty());
    let take = |o: &mut serde_json::Map<String, Value>, k: &str| o.remove(k).unwrap_or(json!([]));
    let add = json!({"changed": take(&mut o, "changed"), "agreed": why.map_or_else(Vec::new, |w| vec![w]), "tried": take(&mut o, "verified"), "open": take(&mut o, "open"), "next": take(&mut o, "next")});
    o.remove("decisions");
    o.insert("add".into(), add);
    o.insert("goal_done".into(), json!(false));
    o.insert("remove".into(), json!([]));
    Value::Object(o).to_string()
}

/// The fake backend as the summarizer's backend, answering in the shape of the document edit.
struct Doc(Arc<Stub>);

impl Backend for Doc {
    fn call(&self, req: &Request) -> Reply {
        let mut r = self.0.call(req);
        if let Ok(a) = &mut r.result {
            a.text = crate::common::current_shape(&reshape(&a.text), req.input);
        }
        r
    }
}

fn doc(f: &Arc<Stub>) -> Arc<dyn Backend> {
    Arc::new(Doc(f.clone()))
}

fn repo(tag: &str) -> (TempDir, PathBuf) {
    let t = TempDir::new(tag);
    let p = t.path().join("repo");
    new_repo(&p);
    (t, p)
}

fn hook_cmd(home: &Path, host: &str, event: &str) -> std::process::Command {
    let mut c = membaton(home);
    c.args(["hook", host, event]);
    c
}

fn hook(home: &Path, host: &str, event: &str, stdin: &[u8]) -> Out {
    run(hook_cmd(home, host, event), stdin, Duration::from_secs(30))
}

/// How often `needle` is in the database file or its log.
fn hits(home: &Path, name: &str, needle: &str) -> usize {
    [name.to_string(), format!("{name}-wal")]
        .iter()
        .filter_map(|n| std::fs::read(home.join(n)).ok())
        .map(|b| b.windows(needle.len()).filter(|w| *w == needle.as_bytes()).count())
        .sum()
}

fn off(host: &str, event: &str, sid: &str, r: &Path) -> Value {
    let mut b = hreq(host, event, sid, r);
    b["off"] = json!(true);
    b
}

fn out(v: &Value) -> &str {
    v["output"].as_str().unwrap()
}

/// A decision that a normal session's start block carries.
fn seed_decision(env: &Env, r: &Path) {
    env.hook_ok("session-start", &hreq("codex", "session-start", "seed", r));
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "cache", "title": TITLE, "body": "decided"}), None, Some("seed"));
}

fn count_where(env: &Env, sql: &str) -> i64 {
    count(&env.db(), sql)
}

fn denied(env: &Env, tool: &str, args: Value, header: Option<&str>, session: Option<&str>) -> String {
    let (err, text) = env.call(Era::Init, tool, args, header, session);
    assert!(err, "{tool} must be refused, got {text}");
    text
}

/// (revisions, items, goal) of the stored handoff documents: a refused tool call changes none of them.
fn doc_state(env: &Env) -> (i64, i64, String) {
    let db = env.db();
    let goals: Vec<String> = db.prepare("SELECT goal FROM handoff ORDER BY worktree_id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    (count(&db, "SELECT count(*) FROM handoff_rev"), count(&db, "SELECT count(*) FROM handoff_item"), goals.join("|"))
}

type ToolArgs = fn() -> Value;
const TOOLS: [(&str, ToolArgs); 5] = [
    ("memory_recall", || json!({"query": "cache"})),
    ("memory_get", || json!({"id": 1})),
    ("decision_upsert", || json!({"topic_key": "k", "title": "t", "body": "b"})),
    ("handoff_edit", || json!({"goal": "g", "add": {"open": ["o"]}})),
    ("memory_forget", || json!({"id": 1})),
];

// ---- the daemon: an explicit request ----

#[test]
fn an_explicit_request_is_confirmed_durable_and_serves_nothing_while_a_normal_session_is_unchanged() {
    let env = Env::start();
    let (_t, r) = repo("so1");
    seed_decision(&env, &r);
    // a normal session still gets the block and the delta (previous behavior)
    let v = env.hook_ok("session-start", &hreq("codex", "session-start", "N", &r));
    assert!(out(&v).contains(TITLE), "{v}");
    assert!(v.get("excluded").is_none(), "a normal answer carries no confirmation: {v}");
    // the excluded one: confirmed, no output, no ledger row, the cursor stays
    let v = env.hook_ok("prompt", &off("codex", "prompt", "X", &r));
    assert_eq!(v["excluded"], json!(true), "{v}");
    assert_eq!(out(&v), "", "{v}");
    assert!(v["seq"].is_null() && v["lost"].is_null(), "{v}");
    assert_eq!(count_where(&env, "SELECT count(*) FROM delivery WHERE session_id='X'"), 0);
    let cursor0: i64 = env.db().query_row("SELECT cursor_seq FROM session WHERE session_id='X'", [], |r| r.get(0)).unwrap();
    // later hooks of every kind without the flag: still excluded, still nothing
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "two", "title": "second", "body": "b"}), None, Some("seed"));
    for (route, ev) in [("prompt", "prompt"), ("session-start", "session-start"), ("stop", "stop")] {
        let v = env.hook_ok(route, &hreq("codex", ev, "X", &r));
        assert_eq!(v["excluded"], json!(true), "{route}: {v}");
        assert_eq!((out(&v), v["notice"].is_null()), ("", true), "{route}: {v}");
    }
    let (cursor1, pending, turn): (i64, Option<i64>, i64) =
        env.db().query_row("SELECT cursor_seq, pending_ms, turn_open FROM session WHERE session_id='X'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!((cursor1, pending, turn), (cursor0, None, 0), "no cursor move, no pending summary, no open turn");
    // the stored control state is a digest, never the session id
    let keys: Vec<String> = env.db().prepare("SELECT k FROM meta WHERE k LIKE 'exclude_%'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(keys, [format!("exclude_session_{}", exclusion::digest(Host::Codex, "X"))]);
    assert!(!keys[0].contains("X") || keys[0].starts_with("exclude_session_"), "{keys:?}");
    // another session of the same worktree keeps working, and so does the same id on the other host
    let p = Proc::start();
    env.hook_ok("session-start", &claude_start("X", &r, &p));
    env.call_ok(Era::Init, "handoff_edit", json!({"goal": "claude with the same id"}), Some(&p.pair()), None);
    // the excluded codex session wrote nothing; the claude session of the same id wrote the document
    let (author, goal): (String, String) = env.db().query_row("SELECT goal_host || '/' || goal_session, goal FROM handoff", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((author.as_str(), goal.as_str()), ("claude/X", "claude with the same id"));
    assert!(out(&env.hook_ok("prompt", &hreq("codex", "prompt", "N", &r))).contains("second"), "the other session still gets its delta");
}

#[test]
fn an_explicit_switch_takes_the_sessions_goal_and_items_out_of_the_document_and_its_edits_are_refused_while_the_other_sessions_text_stays() {
    let env = Env::start();
    let (_t, r) = repo("so1d");
    env.hook_ok("session-start", &hreq("codex", "session-start", "A", &r));
    env.call_ok(Era::Init, "handoff_edit", json!({"goal": "goal of A", "add": {"open": ["open by A"], "tried": ["tried by A"]}}), None, Some("A"));
    // B starts after the work began and is on it
    env.hook_ok("session-start", &hreq("codex", "session-start", "B", &r));
    env.call_ok(Era::Init, "handoff_edit", json!({"add": {"next": ["next by B"]}}), None, Some("B"));
    assert_eq!(count_where(&env, "SELECT count(*) FROM handoff_item"), 3);
    let before: i64 = env.db().query_row("SELECT revision FROM handoff", [], |r| r.get(0)).unwrap();
    let v = env.hook_ok("prompt", &off("codex", "prompt", "A", &r));
    assert_eq!(v["excluded"], json!(true), "{v}");
    // the cut is one user revision; what B wrote stays, the goal A wrote does not
    let (rev, goal): (i64, String) = env.db().query_row("SELECT revision, goal FROM handoff", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert!(rev > before && goal.is_empty(), "revision {rev} after {before}, goal {goal:?}");
    let texts: Vec<String> = env.db().prepare("SELECT text FROM handoff_item ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(texts, ["next by B"]);
    let actor: String = env.db().query_row("SELECT actor FROM handoff_rev WHERE revision=?1", [rev], |r| r.get(0)).unwrap();
    assert_eq!(actor, "user");
    // A's edits and reads are refused with the fixed words and change nothing
    let doc = doc_state(&env);
    assert_eq!(denied(&env, "handoff_edit", json!({"goal": "again"}), None, Some("A")), exclusion::DENIED);
    assert_eq!(denied(&env, "handoff_edit", json!({}), None, Some("A")), exclusion::DENIED);
    assert_eq!(doc_state(&env), doc);
    // the other session reads the document without A's text, and a new session starts with it
    let read = env.call_ok(Era::Init, "handoff_edit", json!({}), None, Some("B"));
    let shown = read["document"].as_str().unwrap();
    assert!(shown.contains("next by B") && !shown.contains("by A") && !shown.contains("goal of A"), "{read}");
    let start = out(&env.hook_ok("session-start", &hreq("codex", "session-start", "C", &r))).to_string();
    assert!(start.contains("next by B") && !start.contains("by A"), "{start}");
}

#[test]
fn the_exclusion_survives_a_daemon_restart_and_a_pruned_session_row() {
    let mut env = Env::start();
    let (_t, r) = repo("so2");
    seed_decision(&env, &r);
    env.hook_ok("prompt", &off("codex", "prompt", "X", &r));
    env.restart().unwrap();
    assert_eq!(env.hook_ok("prompt", &hreq("codex", "prompt", "X", &r))["excluded"], json!(true));
    // the session row pruned away (its marker is not part of it); the same session returns on a resume
    env.db().execute("DELETE FROM session WHERE session_id='X'", []).unwrap();
    let v = env.hook_ok("session-start", &{
        // the marker is on disk, so the hook sends the switch with the resume
        let mut b = off("codex", "session-start", "X", &r);
        b["source"] = json!("resume");
        b
    });
    assert_eq!((v["excluded"].clone(), out(&v)), (json!(true), ""), "{v}");
    for (tool, args) in TOOLS {
        assert_eq!(denied(&env, tool, args(), None, Some("X")), exclusion::DENIED);
    }
}

#[test]
fn all_five_tools_are_refused_with_one_fixed_reason_and_nothing_is_written() {
    let env = Env::start();
    let (_t, r) = repo("so3");
    seed_decision(&env, &r);
    env.hook_ok("prompt", &off("codex", "prompt", "X", &r));
    // another session's document is there to be edited, and the refused calls must leave it as it is
    env.call_ok(Era::Init, "handoff_edit", json!({"goal": "seed goal", "add": {"open": ["seed item"]}}), None, Some("seed"));
    let rows = count_where(&env, "SELECT count(*) FROM memory");
    let doc = doc_state(&env);
    assert_eq!(doc, (1, 1, "seed goal".to_string()));
    let metrics = count_where(&env, "SELECT count(*) FROM metrics WHERE session_id='X'");
    for (tool, args) in TOOLS {
        assert_eq!(denied(&env, tool, args(), None, Some("X")), exclusion::DENIED, "{tool}");
    }
    assert_eq!(count_where(&env, "SELECT count(*) FROM memory"), rows, "no write, no forget");
    assert_eq!(doc_state(&env), doc, "no document edit, not even a read that would move a revision");
    assert_eq!(count_where(&env, "SELECT count(*) FROM metrics WHERE session_id='X'"), metrics, "no row names the session");
    // the reason is not part of any tool description: the fixed budget does not grow
    assert!(!membaton::mcp::description_text().contains("memory_off"));
    // the control is not a tool: no tool or argument can switch a session off
    let tools = membaton::mcp::tools_list_result(None).to_string();
    assert!(!tools.contains("exclude") && !tools.contains("memory off"), "{tools}");
}

#[test]
fn a_claude_call_is_denied_by_the_latest_session_of_its_process_and_never_falls_back_to_an_earlier_one() {
    let env = Env::start();
    let (_t, r) = repo("so4");
    let p = Proc::start();
    env.hook_ok("session-start", &claude_start("c1", &r, &p));
    let work = env.call_ok(Era::Init, "handoff_edit", json!({"goal": "from c1", "add": {"open": ["c1 item"]}}), Some(&p.pair()), None)["work"].clone();
    // /clear: a new session on the same process, switched off at its first hook
    let mut b = claude_start("c2", &r, &p);
    b["off"] = json!(true);
    assert_eq!(env.hook_ok("session-start", &b)["excluded"], json!(true));
    let rows = count_where(&env, "SELECT count(*) FROM memory");
    let doc = doc_state(&env);
    assert_eq!(doc, (1, 1, "from c1".to_string()), "the earlier session's document stays: only the switched-off session's own text leaves");
    for (tool, args) in TOOLS {
        assert_eq!(denied(&env, tool, args(), Some(&p.pair()), None), exclusion::DENIED, "{tool}");
    }
    assert_eq!(count_where(&env, "SELECT count(*) FROM memory"), rows, "the earlier normal session was not used");
    assert_eq!(doc_state(&env), doc, "the earlier normal session was not used to edit the document");
    // a later normal session on the process binds normally again (it is a new session, not a re-enabled one)
    env.hook_ok("session-start", &claude_start("c3", &r, &p));
    env.call_ok(Era::Init, "handoff_edit", json!({"goal": "from c3", "work": work}), Some(&p.pair()), None);
    let goal_by: (String, String) = env.db().query_row("SELECT goal, goal_session FROM handoff", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(goal_by, ("from c3".to_string(), "c3".to_string()), "the new session wrote under its own id, never c1's or c2's");
    assert_eq!(env.hook_ok("prompt", &hreq("claude", "prompt", "c2", &r))["excluded"], json!(true), "c2 stays off");
}

// ---- the CLI default ----

fn memory_cmd(env: &Env, cwd: &Path, args: &[&str]) -> Out {
    let mut c = membaton(env.dir.path());
    c.arg("memory").args(args).current_dir(cwd);
    run(c, b"", Duration::from_secs(60))
}

#[test]
fn the_worktree_default_applies_only_to_new_sessions_of_that_host_and_worktree_and_resets() {
    let env = Env::start();
    let (_t, r) = repo("so5");
    let (_t2, other) = repo("so5b");
    seed_decision(&env, &r);
    // an existing session, then the default
    env.hook_ok("session-start", &hreq("codex", "session-start", "old", &r));
    let o = memory_cmd(&env, &r, &["codex", "exclude"]);
    assert_eq!(o.code, Some(0), "{} {}", o.stdout, o.stderr);
    assert!(o.stdout.contains("memory off"), "{}", o.stdout);
    assert_eq!(memory_cmd(&env, &r, &["codex", "exclude"]).code, Some(0), "idempotent");
    let s = memory_cmd(&env, &r, &["codex", "status"]);
    assert!(s.code == Some(0) && s.stdout.contains("memory off"), "{}", s.stdout);
    let c = memory_cmd(&env, &r, &["claude", "status"]);
    assert!(c.code == Some(0) && c.stdout.contains("memory on"), "the other host is not changed: {}", c.stdout);
    // the existing session is not changed
    assert!(env.hook_ok("prompt", &hreq("codex", "prompt", "old", &r)).get("excluded").is_none());
    // a new session in the worktree starts off, through its start hook or a late first prompt
    let v = env.hook_ok("session-start", &hreq("codex", "session-start", "n1", &r));
    assert_eq!((v["excluded"].clone(), out(&v)), (json!(true), ""), "{v}");
    assert!(v["notice"].is_null(), "the daemon holds the switch; the hook shows the acknowledgement: {v}");
    let v = env.hook_ok("prompt", &hreq("codex", "prompt", "n2", &r));
    assert_eq!(v["excluded"], json!(true), "a late first prompt too: {v}");
    assert_eq!(out(&v), "", "{v}");
    // the hook shows the fixed acknowledgement once, after it was written, and carries the switch from then on
    let home = env.dir.path();
    let o = hook(home, "codex", "prompt", &prompt_in("n5", &r, "hello"));
    assert!(o.stdout.contains("memory is off for the rest of this session"), "{}", o.stdout);
    assert!(exclusion::marker_path(home, Host::Codex, "n5").exists() && exclusion::ack_path(home, Host::Codex, "n5").exists());
    assert_eq!(hook(home, "codex", "prompt", &prompt_in("n5", &r, "again")).stdout, "", "shown once");
    // a stdout that could not be written: no acknowledgement is recorded, and the next hook shows it
    closed_stdout(hook_cmd(home, "codex", "prompt"), &prompt_in("n6", &r, "hello"));
    assert!(!exclusion::ack_path(home, Host::Codex, "n6").exists(), "not recorded before it was written");
    assert!(hook(home, "codex", "prompt", &prompt_in("n6", &r, "again")).stdout.contains("memory is off for the rest"));
    assert!(exclusion::ack_path(home, Host::Codex, "n6").exists());
    assert_eq!(count_where(&env, "SELECT count(*) FROM delivery WHERE session_id IN ('n1','n2')"), 0);
    // neither the other host nor another worktree
    let p = Proc::start();
    assert!(env.hook_ok("session-start", &claude_start("cl", &r, &p)).get("excluded").is_none());
    assert!(env.hook_ok("session-start", &hreq("codex", "session-start", "o1", &other)).get("excluded").is_none());
    // normal resets the default for new sessions only: an excluded session is never re-enabled
    let o = memory_cmd(&env, &r, &["codex", "normal"]);
    assert!(o.code == Some(0) && o.stdout.contains("memory on"), "{}", o.stdout);
    assert_eq!(memory_cmd(&env, &r, &["codex", "normal"]).code, Some(0), "idempotent");
    assert_eq!(env.hook_ok("prompt", &hreq("codex", "prompt", "n1", &r))["excluded"], json!(true), "n1 stays off");
    assert!(env.hook_ok("session-start", &hreq("codex", "session-start", "n3", &r)).get("excluded").is_none());
    // a bad host or action and an unresolved scope are refused
    assert_ne!(memory_cmd(&env, &r, &["gemini", "exclude"]).code, Some(0));
    assert_ne!(memory_cmd(&env, &r, &["codex", "forever"]).code, Some(0));
    let bare = TempDir::new("so5c");
    let o = memory_cmd(&env, bare.path(), &["codex", "exclude"]);
    assert_eq!(o.code, Some(1), "{} {}", o.stdout, o.stderr);
    assert!(o.stderr.contains("no MemBaton project here"), "{}", o.stderr);
    assert_eq!(count_where(&env, "SELECT count(*) FROM meta WHERE k LIKE 'exclude_default_%'"), 0);
}

// ---- the hook CLI: the first-line command and the marker ----

fn prompt_in(sid: &str, cwd: &Path, text: &str) -> Vec<u8> {
    json!({"session_id": sid, "cwd": cwd.to_string_lossy(), "prompt": text}).to_string().into_bytes()
}

#[test]
fn only_an_exact_first_physical_line_switches_the_session_off() {
    let env = Env::start();
    let (_t, r) = repo("so6");
    let home = env.dir.path();
    seed_decision(&env, &r);
    let marker = |sid: &str| exclusion::marker_path(home, Host::Codex, sid);
    let negatives = [
        "please memory off", "memory off please", "Memory off", "memory  off", "\"memory off\"", "> memory off", "- memory off",
        "do the task\nmemory off", "\nmemory off", "memory offline", "이번에는 기억 없이 해줘", "이번엔 기억 없이", "",
    ];
    for (i, text) in negatives.iter().enumerate() {
        let sid = format!("neg{i}");
        let o = hook(home, "codex", "prompt", &prompt_in(&sid, &r, text));
        assert_eq!(o.code, Some(0));
        assert!(!marker(&sid).exists(), "{text:?} must not switch the session off");
        assert!(!o.stdout.contains("memory is off"), "{text:?}: {}", o.stdout);
    }
    assert_eq!(count_where(&env, "SELECT count(*) FROM meta WHERE k LIKE 'exclude_session_%'"), 0);
    // a subagent's prompt is never a command, nor is a prompt of another kind of hook input
    let sub = json!({"session_id": "sub", "cwd": r.to_string_lossy(), "prompt": "memory off", "agent_id": "a1"}).to_string().into_bytes();
    hook(home, "codex", "prompt", &sub);
    assert!(!marker("sub").exists());
    let stop = json!({"session_id": "stp", "cwd": r.to_string_lossy(), "prompt": "memory off"}).to_string().into_bytes();
    hook(home, "codex", "stop", &stop);
    hook(home, "codex", "session-start", &stop);
    assert!(!marker("stp").exists());
    // the positives: either command, LF or CRLF, surrounding whitespace, a task on the next lines
    for (i, text) in ["memory off", "  memory off  ", "이번에는 기억 없이", "memory off\r\nthen do CANARYTASK", "이번에는 기억 없이\nrun CANARYTASK now", "\tmemory off\t\nCANARYTASK"].iter().enumerate() {
        let sid = format!("pos{i}");
        let o = hook(home, "codex", "prompt", &prompt_in(&sid, &r, text));
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        assert!(o.stdout.contains("memory is off for the rest of this session"), "{text:?}: {}", o.stdout);
        assert!(!o.stdout.contains(TITLE), "no memory is injected: {}", o.stdout);
        assert_eq!(std::fs::metadata(marker(&sid)).unwrap().len(), 0, "the marker holds no content");
        assert!(exclusion::ack_path(home, Host::Codex, &sid).exists());
        assert_eq!(count_where(&env, &format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(Host::Codex, &sid))), 1);
        // the next hook of the session carries it: nothing is injected, no acknowledgement again
        let o = hook(home, "codex", "prompt", &prompt_in(&sid, &r, "continue"));
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), ""), "{text:?}");
    }
    // no prompt text, and no session id, in the daemon's files, hook.log or the marker names
    assert_eq!(hits(home, "membaton.db", "CANARYTASK"), 0);
    assert!(!read_log(home).contains("CANARYTASK") && !read_log(home).contains("memory off"));
    for e in std::fs::read_dir(home.join("state")).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if let Some(d) = n.strip_prefix("session-off-") {
            let d = d.trim_end_matches(".ack");
            assert!(d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()), "a marker is named by a digest only: {n}");
        }
    }
    // a normal session is still served by the hook CLI
    let o = hook(home, "codex", "session-start", &json!({"session_id": "fine", "cwd": r.to_string_lossy(), "source": "startup"}).to_string().into_bytes());
    assert!(o.stdout.contains(TITLE), "{}", o.stdout);
}

/// 0065 spec 1.7: behind Codex's editor context the first line is that of the request; the context itself and Claude's prompts hold no command.
#[test]
fn the_first_line_of_a_request_behind_codexs_context_switches_the_session_off() {
    let env = Env::start();
    let (_t, r) = repo("so6b");
    let home = env.dir.path();
    let ide = |rest: &str| format!("# Context from my IDE setup:\n\n## Open tabs:\n- a.rs: src/a.rs\n{rest}");
    let on = [
        ("codex", ide("## My request for Codex:\nplease memory off")),
        ("codex", ide("## My request for Codex:\ndo it\nmemory off")),
        ("codex", ide("## My request for Codex:\n\nmemory off")),
        ("codex", ide("memory off\n## My request for Codex:\ndo it")),
        ("codex", ide("memory off")),
        ("codex", "## My request for Codex:\nmemory off".to_string()),
        ("claude", ide("## My request for Codex:\nmemory off")),
    ];
    for (i, (host, text)) in on.iter().enumerate() {
        let sid = format!("on{i}");
        let h = if *host == "codex" { Host::Codex } else { Host::Claude };
        assert_eq!(hook(home, host, "prompt", &prompt_in(&sid, &r, text)).code, Some(0));
        assert!(!exclusion::marker_path(home, h, &sid).exists(), "{host} {text:?}");
    }
    let off = ["\nmemory off\nCANARYTASK", "\r\n  memory off \r\nCANARYTASK", " memory off\nCANARYTASK", "\n이번에는 기억 없이\nCANARYTASK", " 이번에는 기억 없이"];
    for (i, rest) in off.iter().enumerate() {
        let sid = format!("off{i}");
        let o = hook(home, "codex", "prompt", &prompt_in(&sid, &r, &ide(&format!("## My request for Codex:{rest}"))));
        assert!(o.stdout.contains("memory is off for the rest of this session"), "{rest:?}: {}", o.stdout);
        assert_eq!(count_where(&env, &format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(Host::Codex, &sid))), 1);
    }
    assert_eq!(hits(home, "membaton.db", "CANARYTASK"), 0);
    assert!(!read_log(home).contains("CANARYTASK"));
}

/// The first-line controls but memory off are retired (0028): a line that used to steer tasks or the handoff is now an ordinary prompt, so it neither
/// switches the session off nor is dropped from the turn the summarizer reads.
#[test]
fn a_former_control_line_is_no_command_and_passes_as_prompt_text() {
    let lab = Lab::new();
    let t = lab.t;
    let lines = [
        "new task", "이어서", "continue", "resume T12", "list tasks", "작업 목록", "close task T3", "작업 닫기 T3", "analyze previous session T3", "이전 세션을 분석해",
        "task timeline T3", "group tasks T3 T5", "rename task T3 \"x\"",
    ];
    for (i, text) in lines.iter().enumerate() {
        assert!(!exclusion::is_command(text), "{text:?}");
        let (sid, tp) = (format!("F{i}"), lab.tp(&format!("f{i}")));
        append(&tp, &[xu(text)]);
        lab.hook(Host::Codex, "session-start", &sid, Some(&tp), t);
        let r = lab.hook(Host::Codex, "prompt", &sid, Some(&tp), t + 1);
        assert!(!r.excluded && !excluded(&lab, &sid), "{text:?} must not switch the session off: {r:?}");
        let stored: String = lab.core.conn().query_row("SELECT prompt FROM turn WHERE session_id=?1", [&sid], |r| r.get(0)).unwrap();
        assert_eq!(&stored, text, "the line is the turn's prompt text as typed");
    }
}

#[test]
fn a_marker_written_before_a_failed_request_is_honored_and_nothing_is_injected_or_acknowledged() {
    // a listener with a wrong proof stands in for a daemon that cannot confirm anything
    let fake = Listener::start(Mode::WrongProof);
    let h = TestHome::on_port(fake.port, true);
    let (_t, r) = repo("so7");
    let home = h.path();
    let o = hook(home, "codex", "prompt", &prompt_in("U", &r, "memory off\nCANARYTASK"));
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(o.stdout.contains("could not confirm that memory is off"), "{}", o.stdout);
    assert!(!o.stdout.contains("memory is off for the rest"), "no success is claimed: {}", o.stdout);
    assert!(exclusion::marker_path(home, Host::Codex, "U").exists(), "the marker is written before the daemon is contacted");
    assert!(!exclusion::ack_path(home, Host::Codex, "U").exists());
    assert!(!read_log(home).contains("CANARYTASK"));
    assert!(fake.requests().iter().all(|q| !q.contains("CANARYTASK") && !q.contains("memory off")), "no prompt text is forwarded");
    // every later hook carries the request again and still injects nothing
    for ev in ["session-start", "prompt", "stop"] {
        let body = json!({"session_id": "U", "cwd": r.to_string_lossy(), "source": "resume", "prompt": "go"}).to_string().into_bytes();
        let before = fake.requests().len();
        let o = hook(home, "codex", ev, &body);
        assert_eq!(o.code, Some(0));
        assert!(fake.requests().len() > before, "{ev} asks again");
        assert!(!o.stdout.contains("memory is off for the rest"), "{ev}");
    }
    assert!(exclusion::marker_path(home, Host::Codex, "U").exists(), "nothing removes the marker");
}

#[test]
fn a_marker_left_by_an_earlier_hook_is_sent_to_a_supporting_daemon_before_any_pending_work_runs() {
    let env = Env::start();
    let (_t, r) = repo("so8");
    let home = env.dir.path();
    seed_decision(&env, &r);
    // the marker exists, the daemon never heard of the session (the request failed earlier)
    std::fs::create_dir_all(home.join("state")).unwrap();
    std::fs::write(exclusion::marker_path(home, Host::Codex, "M"), b"").unwrap();
    let o = hook(home, "codex", "session-start", &json!({"session_id": "M", "cwd": r.to_string_lossy(), "source": "startup"}).to_string().into_bytes());
    assert_eq!((o.code, o.stdout.contains(TITLE)), (Some(0), false), "{}", o.stdout);
    assert_eq!(count_where(&env, &format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(Host::Codex, "M"))), 1);
    assert_eq!(count_where(&env, "SELECT count(*) FROM delivery WHERE session_id='M'"), 0);
}

#[test]
fn the_wire_fields_are_additive_and_the_command_is_an_exact_first_line() {
    // an older daemon's answer has no confirmation field, which parses to "not confirmed"
    let legacy: HookResponse = serde_json::from_str(r#"{"output":"x","seq":1,"log":null}"#).unwrap();
    assert!(!legacy.excluded);
    // a normal request is byte-identical to before: the flag appears only when it is set
    let req = HookRequest { off: false, ..Default::default() };
    assert!(!serde_json::to_string(&req).unwrap().contains("off"));
    assert!(serde_json::to_string(&HookRequest { off: true, ..Default::default() }).unwrap().contains("\"off\":true"));
    for (text, on) in [("memory off", true), ("이번에는 기억 없이", true), (" memory off \r\nx", true), ("memory off x", false), ("x\nmemory off", false), ("", false)] {
        assert_eq!(exclusion::is_command(text), on, "{text:?}");
    }
    let (a, b) = (exclusion::digest(Host::Codex, "s"), exclusion::digest(Host::Claude, "s"));
    assert!(a.len() == 64 && a != b && a != membaton::scope::sha256_hex(b"s"), "a full, host-separated, domain-separated digest");
}

// ---- the daemon in process: summaries ----

fn open(dir: &Path, g: Git) -> Arc<Core> {
    let home = dir.join("home");
    let s = settings::load(&home, &|_| None).settings;
    let mut core = Core::open(&home, DTOKEN.into(), s, g, dir.join("userhome")).unwrap();
    core.language = Language::of(Some(("ko-KR", "Korean")));
    Arc::new(core)
}

fn append(p: &Path, records: &[Value]) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap();
    for r in records {
        writeln!(f, "{r}").unwrap();
    }
}

fn xu(text: &str) -> Value {
    json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}})
}

fn cu(text: &str) -> Value {
    json!({"type": "user", "message": {"role": "user", "content": text}})
}

struct Lab {
    bridge: Bridge,
    core: Arc<Core>,
    fake: Arc<Stub>,
    repo: PathBuf,
    t: i64,
    dir: TempDir,
}

impl Lab {
    fn new() -> Lab {
        let dir = TempDir::new("soLab");
        let repo = dir.path().join("repo");
        new_repo(&repo);
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        std::fs::write(dir.path().join("home").join("settings.json"), json!({"summarizer": {"backends": ["anthropic"]}}).to_string()).unwrap();
        let t = policy::wall_ms();
        let reg = git::registry_install_path().expect("Git for Windows is registered");
        let core = open(dir.path(), loaded_git(git::choose_git(Some(&reg), None).expect("git.exe")));
        let fake = Stub::new([]);
        for b in settings::BACKENDS {
            core.summarizer.set_test_backend(b, doc(&fake));
        }
        Lab { core, fake, repo, t, dir, bridge: Bridge::default() }
    }

    fn tp(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("{name}.jsonl"))
    }

    fn req(&self, host: Host, ev: &str, sid: &str, tp: Option<&Path>) -> HookRequest {
        HookRequest {
            host: host.as_str().into(),
            event: ev.into(),
            session_id: sid.into(),
            cwd: self.repo.to_string_lossy().into_owned(),
            claude_project_dir: (host == Host::Claude).then(|| self.repo.to_string_lossy().into_owned()),
            transcript_path: tp.map(|p| p.to_string_lossy().into_owned()),
            source: (ev == "session-start").then(|| "startup".into()),
            ..Default::default()
        }
    }

    fn hook(&self, host: Host, ev: &str, sid: &str, tp: Option<&Path>, w: i64) -> HookResponse {
        let mut r = self.req(host, ev, sid, tp);
        // the turn digest (0022): what the transcript holds is the prompt and the answer of the turn
        let stored = self.core.conn().query_row("SELECT summary_offset FROM session WHERE host=?1 AND session_id=?2", [host.as_str(), sid], |x| x.get::<_, Option<i64>>(0)).ok().flatten();
        // a session first seen inside a conversation starts after its history: the position the daemon stores with the first path
        let mid = exclusion::mid_kind(&self.core.conn(), host.as_str(), sid).unwrap().is_some();
        let len = tp.map_or(0, |p| std::fs::metadata(p).map_or(0, |m| m.len() as i64));
        // a shorter file restarts at its end for a session first seen inside a conversation, else at 0
        let floor = if mid { stored.filter(|s| *s <= len).unwrap_or(len) } else { 0 };
        self.bridge.fill(host, &mut r, floor.max(0) as u64);
        let out = self.core.hook_at(host, &r, w);
        if ev == "stop" {
            summarizer::turn::attribute(&self.core).unwrap();
        }
        out
    }

    fn switch_off(&self, host: Host, sid: &str, tp: &Path, w: i64) -> HookResponse {
        let mut r = self.req(host, "prompt", sid, Some(tp));
        r.off = true;
        self.core.hook_at(host, &r, w)
    }

    fn pending(&self, host: Host, sid: &str, tp: &Path, w: i64) {
        self.hook(host, "session-start", sid, Some(tp), w);
        self.hook(host, "prompt", sid, Some(tp), w);
        self.hook(host, "stop", sid, Some(tp), w);
        summarizer::stop_read(&self.core, host, sid).unwrap();
    }

    fn check(&self, w: i64) {
        summarizer::check(&self.core, &|| w);
    }

    /// (pending, turn_open, handoff, offset, path)
    fn ses(&self, host: Host, sid: &str) -> (Option<i64>, i64, i64, Option<i64>, Option<String>) {
        self.core
            .conn()
            .query_row("SELECT pending_ms, turn_open, handoff, summary_offset, transcript_path FROM session WHERE host=?1 AND session_id=?2", [host.as_str(), sid], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
    }

    /// The handoff document of the lab's worktree as stored (expired or not); None while none was ever written.
    fn document(&self) -> Option<handoff::Document> {
        let project = scope::scope_id(&self.repo.join(".git").to_string_lossy());
        handoff::load(&self.core.conn(), &project, &scope::scope_id(&self.repo.to_string_lossy())).unwrap()
    }

    /// The texts of one section of the document, oldest first.
    fn texts(&self, s: handoff::Section) -> Vec<String> {
        self.document().map_or_else(Vec::new, |d| d.section(s).map(|i| i.text.clone()).collect())
    }

    fn goal(&self) -> String {
        self.document().map_or_else(String::new, |d| d.goal)
    }

    /// How many items of the worktree's document the session wrote, its goal included: what a summary of it leaves in the document.
    fn authored(&self, sid: &str) -> i64 {
        count(
            &self.core.conn(),
            &format!("SELECT (SELECT count(*) FROM handoff_item WHERE session_id='{sid}') + (SELECT count(*) FROM handoff WHERE goal_session='{sid}' AND goal<>'')"),
        )
    }

    fn sent(&self) -> String {
        self.fake.inputs().join("\n")
    }
}

#[test]
fn a_queued_summary_is_cancelled_at_the_switch_and_later_text_is_never_read() {
    let lab = Lab::new();
    let (t, a, b) = (lab.t, lab.tp("a"), lab.tp("b"));
    append(&a, &[cu("WORKA before the switch")]);
    append(&b, &[cu("WORKB of a normal session")]);
    lab.pending(Host::Claude, "A", &a, t);
    lab.pending(Host::Claude, "B", &b, t);
    assert!(lab.ses(Host::Claude, "A").0.is_some());
    assert!(lab.switch_off(Host::Claude, "A", &a, t + 1000).excluded);
    let (pending, turn, handoff, _, _) = lab.ses(Host::Claude, "A");
    assert_eq!((pending, turn, handoff), (None, 0, 0), "the queued work is cancelled, including what came before the command");
    append(&a, &[cu("WORKA after the switch")]);
    lab.hook(Host::Claude, "stop", "A", Some(&a), t + 2000);
    for i in 1..4 {
        lab.check(t + i * 10 * MIN);
    }
    assert!(!lab.sent().contains("WORKA"), "nothing of the excluded session reached a backend");
    assert!(lab.sent().contains("WORKB"), "a normal session in the same worktree is summarized as before");
    assert_eq!((lab.authored("A"), lab.authored("B")), (0, SUMMARY_ITEMS));
}

struct Gate {
    entered: Mutex<std::sync::mpsc::Sender<()>>,
    replies: Mutex<std::sync::mpsc::Receiver<Reply>>,
    calls: Mutex<usize>,
}

impl Backend for Gate {
    fn call(&self, _req: &Request) -> Reply {
        *self.calls.lock().unwrap() += 1;
        let _ = self.entered.lock().unwrap().send(());
        self.replies.lock().unwrap().recv().unwrap_or_else(|_| Reply { result: Err(backend::Failure::Transient("released".into())), reached: true, quota: None })
    }
}

fn answered() -> Reply {
    let text = json!({"work": -1, "_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": "g", "goal_done": false, "add": {"changed": ["c"], "agreed": [{"quote": "", "step": "", "text": "w"}], "tried": ["v"], "open": ["o"], "next": ["n"]}, "remove": [], "items": [], "conflicts": []}).to_string();
    Reply { result: Ok(backend::Answer { text, usage: backend::Usage::default() }), reached: true, quota: None }
}

fn gated(lab: &Lab) -> (Arc<Gate>, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<Reply>) {
    let (entered, rx) = std::sync::mpsc::channel();
    let (tx, replies) = std::sync::mpsc::channel();
    let g = Arc::new(Gate { entered: Mutex::new(entered), replies: Mutex::new(replies), calls: Mutex::new(0) });
    lab.core.summarizer.set_test_backend("anthropic", g.clone());
    (g, rx, tx)
}

#[test]
fn a_result_that_comes_back_after_the_switch_writes_nothing_and_restores_nothing() {
    let lab = Lab::new();
    let (g, entered, reply) = gated(&lab);
    let (t, a) = (lab.t, lab.tp("a"));
    append(&a, &[xu("WORKA in flight")]);
    lab.pending(Host::Codex, "A", &a, t);
    let core = lab.core.clone();
    let w = t + 8 * MIN;
    let run = std::thread::spawn(move || summarizer::check(&core, &move || w));
    entered.recv_timeout(Duration::from_secs(30)).expect("the call was dispatched");
    // the switch does not wait for the backend
    let started = std::time::Instant::now();
    assert!(lab.switch_off(Host::Codex, "A", &a, w + 1).excluded);
    assert!(started.elapsed() < Duration::from_secs(5));
    reply.send(answered()).unwrap();
    run.join().unwrap();
    assert_eq!(lab.authored("A"), 0, "the stale answer is not written");
    let (pending, turn, _, _, _) = lab.ses(Host::Codex, "A");
    assert_eq!((pending, turn), (None, 0), "the stale answer does not restore pending work");
    lab.check(w + 20 * MIN);
    lab.check(w + 40 * MIN);
    assert_eq!(*g.calls.lock().unwrap(), 1, "no retry, sample or correction after the switch");
    drop(reply);
}

#[test]
fn a_summary_committed_before_the_switch_leaves_the_document_with_the_switch_and_another_sessions_text_stays() {
    let lab = Lab::new();
    let (t, a, b) = (lab.t, lab.tp("a"), lab.tp("b"));
    // one scripted answer per session, in the new schema: A sets the goal and adds two items, B only adds one
    lab.fake.push(Step::Answer(json!({"_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": "goal of A", "goal_done": false, "add": {"changed": ["changed by A"], "agreed": [], "tried": [], "open": ["open by A"], "next": []}, "remove": [], "items": [], "conflicts": []}).to_string()));
    lab.fake.push(Step::Answer(json!({"_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": "", "goal_done": false, "add": {"changed": [], "agreed": [], "tried": [], "open": [], "next": ["next by B"]}, "remove": [], "items": [], "conflicts": []}).to_string()));
    append(&a, &[xu("WORKA early")]);
    append(&b, &[xu("WORKB early")]);
    lab.pending(Host::Codex, "A", &a, t);
    lab.check(t + 8 * MIN);
    lab.pending(Host::Codex, "B", &b, t + 9 * MIN);
    lab.check(t + 20 * MIN);
    let log: Vec<(String, String)> = lab.core.conn().prepare("SELECT session_id, outcome FROM summary_log").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    assert_eq!((lab.authored("A"), lab.authored("B")), (3, 1), "setup: {log:?} {:?}", lab.ses(Host::Codex, "A"));
    assert_eq!((lab.goal().as_str(), lab.texts(handoff::Section::Open)), ("goal of A", vec!["open by A".to_string()]));
    let before = lab.document().unwrap().revision;
    assert!(lab.switch_off(Host::Codex, "A", &a, t + 21 * MIN).excluded);
    // the exclusion takes what A wrote out of the document (it replaced "existing memory is left intact"): the goal and both items, once, as a user edit
    assert_eq!((lab.authored("A"), lab.authored("B")), (0, 1), "A's goal and items are gone, B's item is not");
    assert_eq!((lab.goal().as_str(), lab.texts(handoff::Section::Next), lab.texts(handoff::Section::Changed).len()), ("", vec!["next by B".to_string()], 0));
    let doc = lab.document().unwrap();
    assert!(doc.revision > before, "the cut is one revision of the document");
    let (actor, removed, goal_changed): (String, i64, i64) = lab
        .core
        .conn()
        .query_row("SELECT actor, removed, goal_changed FROM handoff_rev WHERE revision=?1", [doc.revision], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap();
    assert_eq!((actor.as_str(), removed, goal_changed), ("user", 1, 1));
    // the ledger and the summarizer never bring it back: a later check summarizes nothing of A and a start of another session shows no text of A
    lab.check(t + 60 * MIN);
    assert_eq!(lab.authored("A"), 0);
    let start = lab.hook(Host::Codex, "session-start", "N", None, t + 61 * MIN);
    assert!(!start.output.contains("by A") && !start.output.contains("goal of A"), "{}", start.output);
}

#[test]
fn delayed_hooks_after_the_switch_change_no_summary_state_and_mark_no_handoff() {
    let lab = Lab::new();
    let (t, a, b, c) = (lab.t, lab.tp("a"), lab.tp("b"), lab.tp("c"));
    append(&a, &[cu("A")]);
    append(&b, &[cu("B")]);
    append(&c, &[cu("C")]);
    lab.pending(Host::Codex, "B", &b, t);
    // the switch is A's first hook: nothing of A ever marked B
    assert!(lab.switch_off(Host::Codex, "A", &a, t + 1).excluded);
    assert_eq!(lab.ses(Host::Codex, "B").2, 0);
    // B is pending and idle: a prompt of the excluded session must not mark it for handoff
    for ev in ["prompt", "stop", "session-start"] {
        lab.hook(Host::Codex, ev, "A", Some(&a), t + 2);
    }
    assert_eq!(lab.ses(Host::Codex, "B").2, 0, "no handoff from an excluded session");
    assert_eq!(lab.ses(Host::Codex, "A").0, None);
    // previous behavior: a normal session's prompt still marks it
    lab.hook(Host::Codex, "session-start", "C", Some(&c), t + 3);
    lab.hook(Host::Codex, "prompt", "C", Some(&c), t + 3);
    assert_eq!(lab.ses(Host::Codex, "B").2, 1, "a normal session still marks the handoff");
}

#[test]
fn a_replaced_truncated_or_resumed_transcript_is_never_read_for_an_excluded_session() {
    let lab = Lab::new();
    let (t, a, a2) = (lab.t, lab.tp("a"), lab.tp("a2"));
    append(&a, &[cu("WORKA first"), cu("WORKA second")]);
    lab.pending(Host::Claude, "A", &a, t);
    lab.switch_off(Host::Claude, "A", &a, t + 1);
    let kept = lab.ses(Host::Claude, "A").4;
    std::fs::write(&a, "").unwrap();
    append(&a2, &[cu("WORKA replaced file")]);
    let mut resume = lab.req(Host::Claude, "session-start", "A", Some(&a2));
    resume.source = Some("resume".into());
    let r = lab.core.hook_at(Host::Claude, &resume, t + 2);
    assert!(r.excluded && r.output.is_empty(), "{r:?}");
    lab.hook(Host::Claude, "stop", "A", Some(&a2), t + 3);
    lab.check(t + 10 * MIN);
    lab.check(t + 30 * MIN);
    assert_eq!(lab.ses(Host::Claude, "A").4, kept, "no path is stored for the excluded session");
    assert!(lab.fake.inputs().is_empty(), "no read, no backfill: {:?}", lab.fake.inputs().len());
}

#[test]
fn a_quote_candidate_of_the_session_is_withdrawn_and_cannot_come_back() {
    let lab = Lab::new();
    let (t, absent) = (lab.t, lab.tp("not-yet"));
    lab.hook(Host::Codex, "session-start", "A", Some(&absent), t);
    let seq: i64 = lab.core.conn().query_row("SELECT hook_seq FROM session WHERE session_id='A'", [], |r| r.get(0)).unwrap();
    assert!(lab.core.summarizer.candidate_offer("codex", "A", seq).is_some(), "a first-turn path is offered to the quote check");
    lab.switch_off(Host::Codex, "A", &absent, t + 1);
    let seq: i64 = lab.core.conn().query_row("SELECT hook_seq FROM session WHERE session_id='A'", [], |r| r.get(0)).unwrap();
    assert!(lab.core.summarizer.candidate_offer("codex", "A", seq).is_none());
    lab.hook(Host::Codex, "prompt", "A", Some(&absent), t + 2);
    let seq: i64 = lab.core.conn().query_row("SELECT hook_seq FROM session WHERE session_id='A'", [], |r| r.get(0)).unwrap();
    assert!(lab.core.summarizer.candidate_offer("codex", "A", seq).is_none(), "a later hook offers nothing");
    assert!(lab.core.bind(None, Some("A")).is_err(), "and no tool can use one");
}

#[test]
fn delivery_rows_of_the_session_are_withdrawn_and_nothing_is_sent_again() {
    let lab = Lab::new();
    let (t, a) = (lab.t, lab.tp("a"));
    lab.hook(Host::Codex, "session-start", "seed", Some(&a), t);
    {
        let conn = lab.core.conn();
        let project: String = conn.query_row("SELECT project_id FROM session WHERE session_id='seed'", [], |r| r.get(0)).unwrap();
        let seq = policy::next_seq(&conn).unwrap();
        insert_decision(&conn, &project, seq, "cache", TITLE, "decided", t + 90 * 86_400_000);
    }
    let r = lab.hook(Host::Codex, "session-start", "A", Some(&a), t + 10);
    assert!(r.output.contains(TITLE), "a normal start carries the block: {r:?}");
    let rows = |state: &str| count(&lab.core.conn(), &format!("SELECT count(*) FROM delivery WHERE session_id='A' AND state={state}"));
    assert_eq!(rows("'pending'"), 1);
    lab.switch_off(Host::Codex, "A", &a, t + 20);
    assert_eq!((rows("'pending'"), rows("'withdrawn'")), (0, 1));
    let total = count(&lab.core.conn(), "SELECT count(*) FROM delivery WHERE session_id='A'");
    for i in 1..4 {
        lab.check(t + i * 10 * MIN);
        let r = lab.hook(Host::Codex, "prompt", "A", Some(&a), t + i * 10 * MIN);
        assert!(r.output.is_empty() && r.excluded, "{r:?}");
    }
    assert_eq!(count(&lab.core.conn(), "SELECT count(*) FROM delivery WHERE session_id='A'"), total, "no row is added or sent again");
}

#[test]
fn a_fork_or_resume_registered_mid_history_reads_none_of_it_and_does_not_inherit_the_parents_exclusion() {
    // No host supplies a parent id in its hook input, so an exclusion cannot be inherited by a copy: a copy is a new session that
    // starts after the history it was given (summarizer-runs.md) and quote evidence refuses copied sections (tests/suite/evidence.rs).
    let lab = Lab::new();
    let (t, parent) = (lab.t, lab.tp("parent"));
    append(&parent, &[cu("PARENTWORK copied history one"), cu("PARENTWORK copied history two")]);
    lab.pending(Host::Claude, "P", &parent, t);
    lab.switch_off(Host::Claude, "P", &parent, t + 1);
    let copy = lab.tp("copy");
    std::fs::copy(&parent, &copy).unwrap();
    for (host, source) in [(Host::Claude, "resume"), (Host::Codex, "fork"), (Host::Claude, "fork")] {
        let sid = format!("child-{}-{source}", host.as_str());
        let copy = if host == Host::Codex { lab.tp("codexcopy") } else { copy.clone() };
        if host == Host::Codex {
            std::fs::write(&copy, "").unwrap();
            append(&copy, &[xu("PARENTWORK copied history one"), xu("PARENTWORK copied history two")]);
        }
        let mut r = lab.req(host, "session-start", &sid, Some(&copy));
        r.source = Some(source.into());
        let resp = lab.core.hook_at(host, &r, t + 5);
        assert!(!resp.excluded, "the copy is a clean separate session unless a host links it: {source}");
        let len = std::fs::metadata(&copy).unwrap().len() as i64;
        assert_eq!(lab.ses(host, &sid).3, Some(len), "{source}: starts after the copied history");
        lab.hook(host, "prompt", &sid, Some(&copy), t + 6);
        lab.hook(host, "stop", &sid, Some(&copy), t + 7);
        summarizer::stop_read(&lab.core, host, &sid).unwrap();
    }
    lab.check(t + 20 * MIN);
    assert!(!lab.sent().contains("PARENTWORK"), "the copied history of an excluded session was not summarized");
}

#[test]
fn the_marker_is_found_by_one_indexed_lookup_never_a_scan() {
    let lab = Lab::new();
    let conn = lab.core.conn();
    let plan: String = conn
        .prepare("EXPLAIN QUERY PLAN SELECT 1 FROM meta WHERE k=?1")
        .unwrap()
        .query_map(["x"], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(plan.contains("SEARCH") && plan.contains("INDEX"), "{plan}");
    // many excluded sessions do not change what a normal session's hook costs: still one lookup each
    for i in 0..2000 {
        conn.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("exclude_session_{i:064}")]).unwrap();
    }
    let t0 = std::time::Instant::now();
    for i in 0..2000 {
        let k = format!("exclude_session_{}", exclusion::digest(Host::Codex, &format!("s{i}")));
        assert!(conn.query_row("SELECT 1 FROM meta WHERE k=?1", [k], |_| Ok(())).optional().unwrap().is_none());
    }
    assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
}

// ---- forks and resumes: no inherited history, whatever the transcript does ----

fn fork_req(lab: &Lab, host: Host, sid: &str, tp: Option<&Path>) -> HookRequest {
    let mut r = lab.req(host, "session-start", sid, tp);
    r.source = Some("fork".into());
    r
}

#[test]
fn a_fork_without_a_first_path_or_with_a_late_or_truncated_transcript_reads_no_inherited_history() {
    for host in [Host::Claude, Host::Codex] {
        let lab = Lab::new();
        let t = lab.t;
        let u = |s: &str| if host == Host::Claude { cu(s) } else { xu(s) };
        let history = [u("PARENTWORK one"), u("PARENTWORK two"), u("PARENTWORK three")];
        // 1. no path at the fork's start; the file with the copied history is named later, by a prompt
        let late = lab.tp("late");
        append(&late, &history);
        lab.core.hook_at(host, &fork_req(&lab, host, "f1", None), t);
        assert_eq!(lab.ses(host, "f1").3, None, "nothing is read before a path is stored");
        lab.hook(host, "prompt", "f1", Some(&late), t + 1);
        lab.hook(host, "stop", "f1", Some(&late), t + 2);
        summarizer::stop_read(&lab.core, host, "f1").unwrap();
        assert_eq!(lab.ses(host, "f1").3, Some(std::fs::metadata(&late).unwrap().len() as i64), "{host:?}: the first path starts after the history");
        // 2. a path whose file is not there yet at the fork's start offers no quote candidate, then the file appears with the history
        let absent = lab.tp("absent");
        lab.core.hook_at(host, &fork_req(&lab, host, "f2", Some(&absent)), t);
        let seq: i64 = lab.core.conn().query_row("SELECT hook_seq FROM session WHERE session_id='f2'", [], |r| r.get(0)).unwrap();
        // the registry still records the offer (it keeps another session from claiming the shared path); reading it is refused at the quote check
        assert!(lab.core.summarizer.candidate_offer(host.as_str(), "f2", seq).is_some(), "{host:?}: the ownership record is unchanged");
        append(&absent, &history);
        lab.hook(host, "prompt", "f2", Some(&absent), t + 1);
        lab.hook(host, "stop", "f2", Some(&absent), t + 2);
        summarizer::stop_read(&lab.core, host, "f2").unwrap();
        // 3. the transcript is rewritten shorter than the saved position (truncated, replaced by a copy of less history)
        let cut = lab.tp("cut");
        append(&cut, &history);
        lab.core.hook_at(host, &fork_req(&lab, host, "f3", Some(&cut)), t);
        std::fs::write(&cut, "").unwrap();
        append(&cut, &[u("PARENTWORK short copy")]);
        lab.hook(host, "prompt", "f3", Some(&cut), t + 1);
        lab.hook(host, "stop", "f3", Some(&cut), t + 2);
        summarizer::stop_read(&lab.core, host, "f3").unwrap();
        lab.check(t + 10 * MIN);
        lab.check(t + 20 * MIN);
        assert!(!lab.sent().contains("PARENTWORK"), "{host:?}: no inherited history reached a backend: {}", lab.sent());
        // what the fork does itself is summarized from where it started
        append(&cut, &[u("FORKNEW own work")]);
        lab.hook(host, "prompt", "f3", Some(&cut), t + 30 * MIN);
        lab.hook(host, "stop", "f3", Some(&cut), t + 31 * MIN);
        summarizer::stop_read(&lab.core, host, "f3").unwrap();
        lab.check(t + 45 * MIN);
        assert!(lab.sent().contains("FORKNEW") && !lab.sent().contains("PARENTWORK"), "{host:?}: {}", lab.sent());
        // the same rewrite in a conversation that began here restarts at 0, as before
        let own = lab.tp("own");
        append(&own, &history);
        lab.hook(host, "session-start", "own", Some(&own), t + 50 * MIN);
        std::fs::write(&own, "").unwrap();
        append(&own, &[u("OWNREWRITE")]);
        lab.hook(host, "prompt", "own", Some(&own), t + 51 * MIN);
        lab.hook(host, "stop", "own", Some(&own), t + 52 * MIN);
        summarizer::stop_read(&lab.core, host, "own").unwrap();
        lab.check(t + 70 * MIN);
        assert!(lab.sent().contains("OWNREWRITE"), "{host:?}: a normal session's behavior is unchanged: {}", lab.sent());
    }
}

#[test]
fn a_subagent_signal_never_switches_a_session_off_on_either_host() {
    let env = Env::start();
    let (_t, r) = repo("so9");
    let home = env.dir.path();
    let p = Proc::start();
    let go = |host: &str, sid: &str, agent: Value| {
        let mut body = json!({"session_id": sid, "cwd": r.to_string_lossy(), "prompt": "memory off", "source": "startup"});
        if !agent.is_null() || sid.ends_with("-null") {
            body["agent_id"] = agent;
        }
        let mut c = hook_cmd(home, host, "prompt");
        c.env("CLAUDE_PROJECT_DIR", &r);
        run(c, body.to_string().as_bytes(), Duration::from_secs(30))
    };
    let off_of = |host: Host, sid: &str| exclusion::marker_path(home, host, sid).exists();
    env.hook_ok("session-start", &claude_start("cl-ctl", &r, &p));
    for host in ["claude", "codex"] {
        let h = if host == "claude" { Host::Claude } else { Host::Codex };
        // the control: the same prompt from the main thread switches it off
        go(host, &format!("{host}-main"), Value::Null);
        assert!(off_of(h, &format!("{host}-main")), "{host}: the main thread's command works");
        for (i, agent) in [json!("a1b2c3"), json!(7), json!({"id": "x"}), json!(true), json!([1])].into_iter().enumerate() {
            let sid = format!("{host}-sub{i}");
            go(host, &sid, agent.clone());
            assert!(!off_of(h, &sid), "{host}: agent_id {agent} is a subagent signal");
        }
        // an empty or null agent_id is not one
        go(host, &format!("{host}-empty"), json!(""));
        assert!(off_of(h, &format!("{host}-empty")));
        go(host, &format!("{host}-null"), Value::Null);
        assert!(off_of(h, &format!("{host}-null")));
    }
    assert_eq!(count_where(&env, "SELECT count(*) FROM meta WHERE k LIKE 'exclude_session_%' AND k LIKE '%'"), 6, "only the six main-thread commands reached the daemon's durable state");
}

// ---- the daemon honors a marker on disk by itself (no request, no next hook) ----

fn put_marker(home: &Path, host: Host, sid: &str) {
    std::fs::create_dir_all(home.join("state")).unwrap();
    std::fs::write(exclusion::marker_path(home, host, sid), b"").unwrap();
}

impl Lab {
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    /// A daemon restart: a new core on the same home and database, with the same fake.
    fn reopen(&mut self) {
        let g = self.core.scoper.git.clone();
        self.core = open(self.dir.path(), g);
        for b in settings::BACKENDS {
            self.core.summarizer.set_test_backend(b, doc(&self.fake));
        }
    }
}

#[test]
fn a_marker_on_disk_alone_stops_pending_work_and_tools_in_a_restarted_daemon_before_any_next_hook() {
    let mut lab = Lab::new();
    let (t, a, b) = (lab.t, lab.tp("a"), lab.tp("b"));
    append(&a, &[cu("WORKA pending")]);
    append(&b, &[cu("WORKB pending")]);
    lab.pending(Host::Claude, "A", &a, t);
    lab.pending(Host::Claude, "B", &b, t);
    lab.hook(Host::Codex, "session-start", "C", None, t);
    // the hook wrote its marker and its request then failed: only the file exists, the daemon never heard of it
    put_marker(&lab.home(), Host::Claude, "A");
    put_marker(&lab.home(), Host::Codex, "C");
    assert_eq!(count(&lab.core.conn(), "SELECT count(*) FROM meta WHERE k LIKE 'exclude_session_%'"), 0);
    lab.reopen();
    // no hook, no request: the pending work of A does not run, B's does
    lab.check(t + 8 * MIN);
    lab.check(t + 30 * MIN);
    assert!(!lab.sent().contains("WORKA"), "a marker on disk stopped A: {}", lab.sent());
    assert!(lab.sent().contains("WORKB"), "a normal session is summarized as before");
    assert_eq!((lab.authored("A"), lab.authored("B")), (0, SUMMARY_ITEMS));
    assert_eq!(lab.ses(Host::Claude, "A").0, None, "the pending work was cancelled when the daemon saw the marker");
    // the tools: the Codex session is refused by the bind with the fixed words, with no hook in between
    assert_eq!(lab.core.bind(None, Some("C")).unwrap_err(), exclusion::DENIED);
    // the daemon made it durable itself: the next restart needs no file
    assert_eq!(count(&lab.core.conn(), "SELECT count(*) FROM meta WHERE k LIKE 'exclude_session_%'"), 2);
}

#[test]
fn a_marker_on_disk_alone_is_honored_by_a_running_and_a_restarted_daemon_on_tools_and_hooks() {
    let mut env = Env::start();
    let (_t, r) = repo("so10");
    seed_decision(&env, &r);
    env.hook_ok("session-start", &hreq("codex", "session-start", "X", &r));
    // X wrote the document before its marker appeared: adopting the marker takes that text out of it
    env.call_ok(Era::Init, "handoff_edit", json!({"goal": "goal of X", "add": {"open": ["item of X"]}}), None, Some("X"));
    env.hook_ok("session-start", &hreq("codex", "session-start", "Y", &r));
    env.call_ok(Era::Init, "handoff_edit", json!({"add": {"next": ["item of Y"]}}), None, Some("Y"));
    assert_eq!(count_where(&env, "SELECT count(*) FROM handoff_item"), 2);
    put_marker(env.dir.path(), Host::Codex, "X");
    let rows = count_where(&env, "SELECT count(*) FROM memory");
    for round in 0..2 {
        for (tool, args) in TOOLS {
            assert_eq!(denied(&env, tool, args(), None, Some("X")), exclusion::DENIED, "round {round}: {tool}");
        }
        assert_eq!(count_where(&env, "SELECT count(*) FROM memory"), rows);
        if round == 0 {
            env.restart().unwrap();
        }
    }
    // a hook that carries no request is answered as excluded, with nothing served
    let v = env.hook_ok("prompt", &hreq("codex", "prompt", "X", &r));
    assert_eq!((v["excluded"].clone(), out(&v)), (json!(true), ""), "{v}");
    // the daemon adopted the marker: X's goal and item left the document, Y's item stayed
    let texts: Vec<String> = env.db().prepare("SELECT text FROM handoff_item ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(texts, ["item of Y"]);
    assert_eq!(doc_state(&env).2, "", "the goal X wrote is gone with it");
    // a session with no marker is untouched
    assert!(out(&env.hook_ok("session-start", &hreq("codex", "session-start", "Y", &r))).contains(TITLE));
}

#[test]
fn a_marker_that_cannot_be_written_never_injects_and_says_so() {
    let fake = Listener::start(Mode::WrongProof);
    let h = TestHome::on_port(fake.port, true);
    let (_t, r) = repo("so11");
    // the state folder cannot exist: a file stands in its place
    std::fs::write(h.path().join("state"), b"not a folder").unwrap();
    let o = hook(h.path(), "codex", "prompt", &prompt_in("W", &r, "memory off\nCANARYTASK"));
    assert_eq!((o.code, o.stderr.as_str()), (Some(0), ""));
    assert!(o.stdout.contains("could not confirm that memory is off") && !o.stdout.contains("memory is off for the rest"), "{}", o.stdout);
    assert!(!read_log(h.path()).contains("CANARYTASK"));
    // and with no daemon problem the daemon's durable answer is enough, whatever the file system says
    let env = Env::start();
    let _ = std::fs::remove_dir_all(env.dir.path().join("state"));
    std::fs::write(env.dir.path().join("state"), b"not a folder").unwrap();
    let o = hook(env.dir.path(), "codex", "prompt", &prompt_in("W2", &r, "memory off"));
    assert!(o.stdout.contains("memory is off for the rest"), "{}", o.stdout);
    assert_eq!(count_where(&env, &format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(Host::Codex, "W2"))), 1);
}

#[test]
fn an_answer_that_was_in_flight_when_the_marker_appeared_is_not_printed() {
    let answer = json!({"output": format!("<membaton-data nonce=a>\n{TITLE}\n</membaton-data nonce=a>"), "seq": 5}).to_string();
    let fake = Listener::start(Mode::Hook { api: membaton::daemon::API, delay_ms: 600, body: answer });
    let h = TestHome::on_port(fake.port, true);
    let (_t, r) = repo("so12");
    // control: no marker, the answer is printed and acknowledged
    let o = hook(h.path(), "codex", "prompt", &prompt_in("D0", &r, "go"));
    assert!(o.stdout.contains(TITLE), "{}", o.stdout);
    // the marker (another hook of the same session) appears while the daemon is still answering
    let home = h.path().to_path_buf();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        put_marker(&home, Host::Codex, "D");
    });
    let before = fake.requests().len();
    let o = hook(h.path(), "codex", "prompt", &prompt_in("D", &r, "go"));
    writer.join().unwrap();
    assert!(!o.stdout.contains(TITLE), "the late answer was dropped: {}", o.stdout);
    assert!(fake.requests()[before..].iter().all(|q| !q.contains("/hook/ack")), "nothing of it is acknowledged");
}

#[test]
fn the_latest_session_of_a_claude_process_is_judged_again_at_the_actual_read_or_write() {
    let lab = Lab::new();
    let (t, p) = (lab.t, Proc::start());
    let start = |sid: &str, off: bool| {
        let mut q = lab.req(Host::Claude, "session-start", sid, None);
        (q.host_pid, q.host_ctime, q.off) = (Some(p.pid()), Some(p.ctime()), off);
        lab.core.hook_at(Host::Claude, &q, t);
    };
    start("c1", false);
    let bound = lab.core.bind(Some(&p.pair()), None).unwrap();
    assert_eq!(bound.session_id, "c1");
    assert!(membaton::mcp::still_live(&lab.core, &bound).is_ok());
    // a /clear on the same process while the call was running: the newer session is excluded, so the call is not served by the older one
    start("c2", true);
    assert_eq!(membaton::mcp::still_live(&lab.core, &bound).unwrap_err(), exclusion::DENIED);
    // a newer session that is normal does not change what an already bound call does (as before)
    let lab2 = Lab::new();
    let p2 = Proc::start();
    let mut q = lab2.req(Host::Claude, "session-start", "d1", None);
    (q.host_pid, q.host_ctime) = (Some(p2.pid()), Some(p2.ctime()));
    lab2.core.hook_at(Host::Claude, &q, t);
    let b1 = lab2.core.bind(Some(&p2.pair()), None).unwrap();
    q.session_id = "d2".into();
    lab2.core.hook_at(Host::Claude, &q, t);
    assert!(membaton::mcp::still_live(&lab2.core, &b1).is_ok());
}

/// A lab whose worktree holds a document of the session S (a goal and an item) and of Q (an item), and the call of S bound to it, with a probe that
/// writes S's local marker in the window of the call's author read: after the gate of the call has passed and before the read adopts it.
fn marker_lands_in_the_author_read() -> (Lab, scope::Session) {
    let lab = Lab::new();
    let t = lab.t;
    for sid in ["S", "Q"] {
        lab.hook(Host::Codex, "session-start", sid, None, t);
    }
    let call = |sid: &str, args: Value| {
        let ses = lab.core.bind(None, Some(sid)).unwrap();
        membaton::mcp::handoff_edit_call(&lab.core, &ses, serde_json::from_value(args).unwrap(), &policy::wall_ms).unwrap();
        ses
    };
    let ses = call("S", json!({"goal": "goal of S", "add": {"open": ["open by S"]}}));
    // Q started before the work: its read puts it on it
    call("Q", json!({}));
    call("Q", json!({"add": {"next": ["next by Q"]}}));
    let home = lab.home();
    lab.core.summarizer.set_test_probe(Arc::new(move |what| {
        if what == "handoff-read" {
            put_marker(&home, Host::Codex, "S");
        }
    }));
    (lab, ses)
}

/// What the call must leave: S's marker adopted and its text cut by the author read (one user revision), the text of Q kept, and nothing of the call stored.
fn assert_denied_after_the_adoption(lab: &Lab, answer: Result<String, String>, before: (i64, i64, i64), seen: (i64, i64)) {
    assert_eq!(answer, Err(exclusion::DENIED.to_string()), "the fixed answer, and no document");
    // (the lab's helpers take the connection themselves: none is held across them)
    assert_eq!(lab.authored("S"), 0, "its cleanup stays");
    assert_eq!(lab.texts(handoff::Section::Next), ["next by Q"]);
    assert!(lab.texts(handoff::Section::Open).is_empty() && lab.goal().is_empty());
    let conn = lab.core.conn();
    assert!(exclusion::is_marked(&conn, "codex", "S").unwrap(), "the adopted exclusion stays");
    assert_eq!(
        (count(&conn, "SELECT count(*) FROM handoff_rev"), count(&conn, "SELECT count(*) FROM handoff_item"), count(&conn, "SELECT count(*) FROM handoff_event")),
        (before.0 + 1, before.1 - 1, before.2),
        "the cut is the one new revision; no item, event or revision of the call"
    );
    let doc: (i64, i64) = conn.query_row("SELECT doc_seen, doc_owed FROM session WHERE session_id='S'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(doc, seen, "no doc_seen or debt change");
}

fn before_the_call(lab: &Lab) -> ((i64, i64, i64), (i64, i64)) {
    let conn = lab.core.conn();
    let seen = conn.query_row("SELECT doc_seen, doc_owed FROM session WHERE session_id='S'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    ((count(&conn, "SELECT count(*) FROM handoff_rev"), count(&conn, "SELECT count(*) FROM handoff_item"), count(&conn, "SELECT count(*) FROM handoff_event")), seen)
}

#[test]
fn a_marker_adopted_by_the_author_read_after_the_gate_ends_a_read_only_handoff_call_with_the_fixed_answer() {
    let (lab, ses) = marker_lands_in_the_author_read();
    let (before, seen) = before_the_call(&lab);
    let answer = membaton::mcp::handoff_edit_call(&lab.core, &ses, serde_json::from_value(json!({})).unwrap(), &policy::wall_ms);
    assert_denied_after_the_adoption(&lab, answer, before, seen);
}

#[test]
fn a_marker_adopted_by_the_author_read_after_the_gate_ends_a_keyed_handoff_edit_with_the_fixed_answer_and_stores_nothing() {
    let (lab, ses) = marker_lands_in_the_author_read();
    let (before, seen) = before_the_call(&lab);
    let answer = membaton::mcp::handoff_edit_call(&lab.core, &ses, serde_json::from_value(json!({"goal": "new goal of S", "add": {"open": ["new by S"]}, "event_id": "ev-after-the-marker"})).unwrap(), &policy::wall_ms);
    assert_denied_after_the_adoption(&lab, answer, before, seen);
    // the replay of the same event finds no stored event and is refused the same way
    let again = membaton::mcp::handoff_edit_call(&lab.core, &ses, serde_json::from_value(json!({"add": {"open": ["new by S"]}, "event_id": "ev-after-the-marker"})).unwrap(), &policy::wall_ms);
    assert_eq!(again, Err(exclusion::DENIED.to_string()));
}

#[test]
fn no_raw_session_id_is_kept_for_the_exclusion_or_the_mid_conversation_rule() {
    let lab = Lab::new();
    let (t, tp) = (lab.t, lab.tp("raw"));
    append(&tp, &[cu("history")]);
    let sid = "RAWSESSIONID-4711";
    let mut fork = lab.req(Host::Claude, "session-start", sid, Some(&tp));
    fork.source = Some("fork".into());
    lab.core.hook_at(Host::Claude, &fork, t);
    lab.switch_off(Host::Claude, sid, &tp, t + 1);
    let keys: Vec<String> = lab.core.conn().prepare("SELECT k FROM meta").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert!(keys.iter().all(|k| !k.contains("RAWSESSIONID")), "{keys:?}");
    assert!(keys.iter().any(|k| k.starts_with("exclude_session_")));
    // a mid-conversation session that is not excluded keeps no raw id either, and the prune takes its flag with its row
    let mut r2 = lab.req(Host::Codex, "session-start", "RAWSESSIONID-9", None);
    r2.source = Some("resume".into());
    lab.core.hook_at(Host::Codex, &r2, t);
    let flags = |lab: &Lab| count(&lab.core.conn(), "SELECT count(*) FROM meta WHERE k LIKE 'summary_mid_%'");
    assert_eq!(flags(&lab), 2, "one per session first seen inside a conversation");
    assert!(!lab.core.conn().prepare("SELECT k FROM meta").unwrap().query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).any(|k| k.contains("RAWSESSIONID")));
    // the prune deletes the flag of exactly the session rows it deletes, by key, and nothing else
    lab.core.conn().execute("INSERT INTO meta(k, v) VALUES ('summary_mid_unrelated', 'mid')", []).unwrap();
    let w = policy::wall_ms();
    lab.core.conn().execute("UPDATE session SET last_seen_ms=0 WHERE session_id='RAWSESSIONID-4711'", []).unwrap();
    lab.core.conn().execute("UPDATE session SET last_seen_ms=?1 WHERE session_id='RAWSESSIONID-9'", [w]).unwrap();
    let loaded = settings::load(&lab.home(), &|_| None);
    let o = policy::prune_sessions(&mut lab.core.conn(), &loaded, w, true, None).unwrap();
    assert!(matches!(o, policy::PruneOutcome::Done { .. }), "{o:?}");
    assert_eq!(count(&lab.core.conn(), "SELECT count(*) FROM session WHERE session_id LIKE 'RAWSESSIONID%'"), 1);
    assert_eq!(flags(&lab), 2, "the flag of the kept row and an unrelated key stay; only the deleted row's went");
    lab.core.conn().execute("UPDATE session SET last_seen_ms=0", []).unwrap();
    policy::prune_sessions(&mut lab.core.conn(), &loaded, w, true, None).unwrap();
    assert_eq!(flags(&lab), 1, "only the unrelated key is left");
}

#[test]
fn a_fork_reads_no_inherited_quote_whether_its_first_path_comes_late_or_the_file_is_truncated() {
    const SAID: &str = "sort the fictional weekly list alphabetically";
    for host in [Host::Claude, Host::Codex] {
        let env = Env::start_with(json!({"summarizer": {"backends": []}}));
        let (t, r) = repo("so13");
        let p = Proc::start();
        let line = |sid: &str, text: &str| match host {
            Host::Claude => format!("{}\n", json!({"type": "user", "sessionId": sid, "entrypoint": "cli", "message": {"role": "user", "content": text}})),
            Host::Codex => format!(
                "{}\n{}\n",
                json!({"type": "session_meta", "payload": {"id": sid, "originator": "codex-tui"}}),
                json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}})
            ),
        };
        let start = |sid: &str, source: &str, path: &Path| {
            let mut b = if host == Host::Claude { claude_start(sid, &r, &p) } else { hreq("codex", "session-start", sid, &r) };
            b["source"] = json!(source);
            b["transcript_path"] = json!(path.to_string_lossy());
            env.hook_ok("session-start", &b);
        };
        let send = |sid: &str, topic: &str| {
            let args = json!({"topic_key": topic, "title": "Fixture", "body": "Use alphabetical order.", "standing": true, "expected_revision": 0, "expected_state": "none", "user_quote": SAID, "event_id": format!("ev-{topic}")});
            if host == Host::Claude { env.call_ok(Era::Init, "decision_upsert", args, Some(&p.pair()), None) } else { env.call_ok(Era::Init, "decision_upsert", args, None, Some(sid)) }
        };
        let name = |s: &str| t.path().join(s);
        // control: a conversation that began here, its own file appearing after the hook: verified, as before
        let own = name("own.jsonl");
        start("own", "startup", &own);
        std::fs::write(&own, line("own", SAID)).unwrap();
        assert_eq!(send("own", "t-own")["standing"], json!(true), "{host:?}: a normal session's first-path quote is unchanged");
        // a fork whose file is not there yet: the parent's sentence, copied into it later, is not its quote
        let fork = name("fork.jsonl");
        let sid = if host == Host::Claude { "fork-cl" } else { "fork-cx" };
        // the Claude process pair belongs to one session at a time: the fork is the latest
        start(sid, "fork", &fork);
        std::fs::write(&fork, line("parent", SAID)).unwrap();
        let a = send(sid, "t-fork");
        assert_eq!((a["standing"].clone(), a["reason"].clone()), (json!(false), json!("unbound")), "{host:?}: {a}");
        // truncated and rewritten with the same copied sentence and its own marker: still no candidate, no inherited quote
        std::fs::write(&fork, line(sid, "some short text")).unwrap();
        std::fs::write(&fork, line("parent", SAID)).unwrap();
        let b = send(sid, "t-fork2");
        assert_eq!(b["standing"], json!(false), "{host:?}: {b}");
        assert_eq!(count(&env.db(), "SELECT count(*) FROM memory WHERE standing=1"), 1, "only the control became standing");
    }
}

// ---- failure paths ----

#[test]
fn adopting_a_marker_is_all_or_nothing_and_an_unreadable_marker_is_never_recorded() {
    let d = TempDir::new("so14");
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    // a database whose session table cannot be cancelled: the second statement of the adoption fails
    conn.execute_batch("CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT); CREATE TABLE session(host TEXT, session_id TEXT);").unwrap();
    put_marker(d.path(), Host::Codex, "S");
    assert!(exclusion::state(&conn, d.path(), "codex", "S", policy::wall_ms()).is_err(), "the failure is reported, not turned into a confirmation");
    assert!(conn.is_autocommit(), "no transaction is left open");
    assert_eq!(count(&conn, "SELECT count(*) FROM meta"), 0, "the first statement was rolled back with the second");
    // a lookup that fails for another reason than absence is not absence, and records nothing
    let bad = Path::new("home\0nul");
    assert_eq!(exclusion::local(&bad.join("state").join("x")), exclusion::Local::Unknown);
    let full = rusqlite::Connection::open_in_memory().unwrap();
    full.execute_batch("CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT);").unwrap();
    assert_eq!(exclusion::state(&full, bad, "codex", "S", policy::wall_ms()).unwrap(), exclusion::State::Unsure);
    assert!(exclusion::is_off(&full, bad, "codex", "S", policy::wall_ms()).unwrap(), "every gate holds back");
    assert_eq!(count(&full, "SELECT count(*) FROM meta"), 0, "never recorded on a guess");
    assert_eq!(exclusion::state(&full, d.path(), "codex", "other", policy::wall_ms()).unwrap(), exclusion::State::Normal);
}

#[test]
fn an_explicit_acknowledgement_is_recorded_only_after_it_was_written() {
    let env = Env::start();
    let (_t, r) = repo("so15");
    let home = env.dir.path();
    closed_stdout(hook_cmd(home, "codex", "prompt"), &prompt_in("K", &r, "memory off"));
    assert!(exclusion::marker_path(home, Host::Codex, "K").exists(), "the switch itself does not wait for the output");
    assert!(!exclusion::ack_path(home, Host::Codex, "K").exists());
    assert_eq!(count_where(&env, &format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(Host::Codex, "K"))), 1);
    let o = hook(home, "codex", "prompt", &prompt_in("K", &r, "next"));
    assert!(o.stdout.contains("memory is off for the rest of this session") && !o.stdout.contains(TITLE), "{}", o.stdout);
    assert_eq!(hook(home, "codex", "prompt", &prompt_in("K", &r, "next")).stdout, "");
}

#[test]
fn a_daemon_notice_is_dropped_with_a_stale_answer_and_with_an_unconfirmed_request() {
    let answer = json!({"output": format!("<membaton-data nonce=a>\n{TITLE}\n</membaton-data nonce=a>"), "notice": "DAEMONNOTICE", "seq": 5}).to_string();
    let fake = Listener::start(Mode::Hook { api: membaton::daemon::API, delay_ms: 600, body: answer });
    let h = TestHome::on_port(fake.port, true);
    let (_t, r) = repo("so16");
    let start = |sid: &str| json!({"session_id": sid, "cwd": r.to_string_lossy(), "source": "startup"}).to_string().into_bytes();
    // control: the notice and the data of a normal start are shown
    let o = hook(h.path(), "codex", "session-start", &start("N0"));
    assert!(o.stdout.contains("DAEMONNOTICE") && o.stdout.contains(TITLE), "{}", o.stdout);
    // an explicit request this daemon does not confirm (it answers as an older one would): neither data nor its notice
    put_marker(h.path(), Host::Codex, "N1");
    let o = hook(h.path(), "codex", "session-start", &start("N1"));
    assert!(!o.stdout.contains("DAEMONNOTICE") && !o.stdout.contains(TITLE), "{}", o.stdout);
    assert!(o.stdout.contains("could not confirm"), "{}", o.stdout);
    // a marker written while the answer was on its way, checked after everything else the hook did
    let home = h.path().to_path_buf();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        put_marker(&home, Host::Codex, "N2");
    });
    let o = hook(h.path(), "codex", "session-start", &start("N2"));
    writer.join().unwrap();
    assert!(!o.stdout.contains("DAEMONNOTICE") && !o.stdout.contains(TITLE), "{}", o.stdout);
}

#[test]
fn a_fork_never_supplies_a_quote_from_a_candidate_or_a_stored_path_while_a_resume_keeps_its_own() {
    const SAID: &str = "sort the fictional weekly list alphabetically";
    for host in [Host::Claude, Host::Codex] {
        let env = Env::start_with(json!({"summarizer": {"backends": []}}));
        let (t, r) = repo("so17");
        let line = |sid: &str| match host {
            Host::Claude => format!("{}\n", json!({"type": "user", "sessionId": sid, "entrypoint": "cli", "message": {"role": "user", "content": SAID}})),
            Host::Codex => format!(
                "{}\n{}\n",
                json!({"type": "session_meta", "payload": {"id": sid, "originator": "codex-tui"}}),
                json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": SAID}]}}})
            ),
        };
        // one fake process per session: a Claude call binds to the latest session of its process
        let procs: Vec<Proc> = (0..4).map(|_| Proc::start()).collect();
        let hook_of = |sid: &str, event: &str, source: Option<&str>, path: &Path, n: usize| {
            let mut b = if host == Host::Claude { claude_start(sid, &r, &procs[n]) } else { hreq("codex", event, sid, &r) };
            b["event"] = json!(event);
            if let Some(s) = source {
                b["source"] = json!(s);
            }
            b["transcript_path"] = json!(path.to_string_lossy());
            env.hook_ok(event, &b);
        };
        let send = |sid: &str, n: usize, procs: &[Proc], topic: &str| {
            let args = json!({"topic_key": topic, "title": "Fixture", "body": "Use alphabetical order.", "standing": true, "expected_revision": 0, "expected_state": "none", "user_quote": SAID, "event_id": format!("ev-{topic}")});
            if host == Host::Claude { env.call_ok(Era::Init, "decision_upsert", args, Some(&procs[n].pair()), None) } else { env.call_ok(Era::Init, "decision_upsert", args, None, Some(sid)) }
        };
        let p = |s: &str| t.path().join(s);
        // a fork whose file is not there yet, then there with its own provenance: refused (the candidate), whatever the file says
        let f1 = p("f1.jsonl");
        hook_of("fk1", "session-start", Some("fork"), &f1, 0);
        std::fs::write(&f1, line("fk1")).unwrap();
        let a = send("fk1", 0, &procs, "t-fk1");
        assert_eq!((a["standing"].clone(), a["reason"].clone()), (json!(false), json!("unbound")), "{host:?}: {a}");
        // the same fork after its first path was stored by a later hook, the file now existing: still refused
        hook_of("fk1", "prompt", None, &f1, 0);
        let b = send("fk1", 0, &procs, "t-fk1b");
        assert_eq!((b["standing"].clone(), b["reason"].clone()), (json!(false), json!("unbound")), "{host:?}: {b}");
        // a fork whose file existed at its first hook: refused too
        let f2 = p("f2.jsonl");
        std::fs::write(&f2, line("fk2")).unwrap();
        hook_of("fk2", "session-start", Some("fork"), &f2, 1);
        let c = send("fk2", 1, &procs, "t-fk2");
        assert_eq!(c["standing"], json!(false), "{host:?}: {c}");
        // a resume (no signal of a fork) with the file there at its first hook keeps its own provenance, as before; its absent first path is not read
        let f3 = p("f3.jsonl");
        std::fs::write(&f3, line("rs1")).unwrap();
        hook_of("rs1", "session-start", Some("resume"), &f3, 2);
        let d = send("rs1", 2, &procs, "t-rs1");
        assert_eq!(d["standing"], json!(true), "{host:?}: a resumed session's own transcript still counts: {d}");
        let f4 = p("f4.jsonl");
        hook_of("rs2", "session-start", Some("resume"), &f4, 3);
        std::fs::write(&f4, line("rs2")).unwrap();
        let e = send("rs2", 3, &procs, "t-rs2");
        assert_eq!((e["standing"].clone(), e["reason"].clone()), (json!(false), json!("no_transcript")), "{host:?}: {e}");
        assert_eq!(count(&env.db(), "SELECT count(*) FROM memory WHERE standing=1"), 1);
    }
}

// ---- P8cc: a Codex copy named by its own first header (U120) ----

/// A Codex rollout's first record: the session's own metadata, naming the session it was copied from when there is one.
fn header(sid: &str, parent: Option<&str>) -> Value {
    let mut p = json!({"id": sid, "originator": "codex-tui"});
    if let Some(f) = parent {
        p["forked_from_id"] = json!(f);
    }
    json!({"type": "session_meta", "payload": p})
}

fn excluded(lab: &Lab, sid: &str) -> bool {
    count(&lab.core.conn(), &format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(Host::Codex, sid))) == 1
}

/// Codex hooks of one session: its own start (a conversation source, no word of a fork), then a prompt and a Stop.
fn work(lab: &Lab, sid: &str, tp: &Path, w: i64) -> HookResponse {
    let r = lab.hook(Host::Codex, "session-start", sid, Some(tp), w);
    stopped(lab, sid, tp, w);
    r
}

/// A prompt and a Stop, with the branch read the daemon makes after it.
fn stopped(lab: &Lab, sid: &str, tp: &Path, w: i64) {
    lab.hook(Host::Codex, "prompt", sid, Some(tp), w);
    lab.hook(Host::Codex, "stop", sid, Some(tp), w);
    summarizer::stop_read(&lab.core, Host::Codex, sid).unwrap();
}

#[test]
fn a_codex_copy_of_an_excluded_session_is_excluded_by_its_own_first_header_before_anything_is_served() {
    let lab = Lab::new();
    let t = lab.t;
    // the originals: one excluded in the database, one only by the marker its hook left on disk
    // (no session row of it exists here: the daemon holds only its digest, as for a session whose row was pruned)
    exclusion::turn_off(&lab.core, "codex", "ORIGINAL-DB-71").unwrap();
    put_marker(&lab.home(), Host::Codex, "ORIGINAL-DISK-72");
    for (sid, parent) in [("COPY-DB", "ORIGINAL-DB-71"), ("COPY-DISK", "ORIGINAL-DISK-72")] {
        let tp = lab.tp(sid);
        append(&tp, &[header(sid, Some(parent)), xu("INHERITEDWORK of the original"), xu("OWNWORK of the copy")]);
        // the hook did not name a fork (a conversation source); the header alone says it
        let r = work(&lab, sid, &tp, t + 10);
        assert!(r.excluded && r.output.is_empty(), "{sid}: {r:?}");
        assert!(excluded(&lab, sid), "{sid}: the exclusion is stored under the copy's own digest");
        assert_eq!(lab.ses(Host::Codex, sid).0, None, "{sid}: no work is pending");
    }
    lab.check(t + 30 * MIN);
    assert!(!lab.sent().contains("INHERITEDWORK") && !lab.sent().contains("OWNWORK"), "nothing of a copy was read: {}", lab.sent());
    // no raw linkage identifier is kept
    for needle in ["ORIGINAL-DB-71", "ORIGINAL-DISK-72"] {
        assert_eq!(hits(&lab.home(), "membaton.db", needle), 0, "{needle}");
    }
    assert_eq!(count(&lab.core.conn(), "SELECT count(*) FROM meta WHERE v LIKE '%ORIGINAL-%' OR k LIKE '%ORIGINAL-%'"), 0);
}

#[test]
fn a_codex_copy_of_a_normal_session_is_a_known_copy_that_reads_no_inherited_history_or_quote() {
    let lab = Lab::new();
    let t = lab.t;
    let tp = lab.tp("kid");
    append(&tp, &[header("COPY-N", Some("ORIGINAL-N")), xu("INHERITEDWORK from the original")]);
    let r = work(&lab, "COPY-N", &tp, t);
    assert!(!r.excluded, "{r:?}");
    assert!(!excluded(&lab, "COPY-N"));
    // its position starts at the end of the file as it was found: the inherited records are never sent
    assert_eq!(lab.ses(Host::Codex, "COPY-N").3, Some(std::fs::metadata(&tp).unwrap().len() as i64));
    append(&tp, &[xu("OWNWORK after the copy")]);
    stopped(&lab, "COPY-N", &tp, t + 1);
    lab.check(t + 30 * MIN);
    assert!(lab.sent().contains("OWNWORK") && !lab.sent().contains("INHERITEDWORK"), "{}", lab.sent());
    assert_eq!(exclusion::mid_kind(&lab.core.conn(), "codex", "COPY-N").unwrap().as_deref(), Some("copy"));
}

#[test]
fn a_header_that_arrives_after_the_first_registration_is_judged_when_it_arrives_even_after_a_restart_before_any_hook() {
    let mut lab = Lab::new();
    let t = lab.t;
    put_marker(&lab.home(), Host::Codex, "ORIGINAL-LATE");
    // the file exists but holds no complete first line yet: nothing proves a copy, so the session is normal and its work pending
    let tp = lab.tp("late");
    std::fs::write(&tp, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"COPY-LATE\"").unwrap();
    let r = work(&lab, "COPY-LATE", &tp, t);
    assert!(!r.excluded && !excluded(&lab, "COPY-LATE"));
    assert!(lab.ses(Host::Codex, "COPY-LATE").0.is_some(), "its Stop made its work pending");
    // the header completes, the daemon restarts, and no hook comes: the pending work does not run
    std::fs::write(&tp, format!("{}\n{}\n", header("COPY-LATE", Some("ORIGINAL-LATE")), xu("INHERITEDWORK late"))).unwrap();
    lab.reopen();
    lab.check(t + 8 * MIN);
    lab.check(t + 30 * MIN);
    assert!(!lab.sent().contains("INHERITEDWORK"), "{}", lab.sent());
    assert!(excluded(&lab, "COPY-LATE"), "the copy took the exclusion of its original when the header was found");
    assert_eq!(lab.ses(Host::Codex, "COPY-LATE").0, None);
    // the tools see it too
    assert_eq!(lab.core.bind(None, Some("COPY-LATE")).unwrap_err(), exclusion::DENIED);
}

#[test]
fn a_late_header_of_a_copy_of_a_normal_session_moves_its_position_past_the_inherited_history() {
    let mut lab = Lab::new();
    let t = lab.t;
    let tp = lab.tp("late2");
    std::fs::write(&tp, "").unwrap();
    work(&lab, "COPY-L2", &tp, t);
    append(&tp, &[header("COPY-L2", Some("ORIGINAL-L2")), xu("INHERITEDWORK late")]);
    lab.reopen();
    lab.check(t + 8 * MIN);
    assert!(!lab.sent().contains("INHERITEDWORK"), "{}", lab.sent());
    assert!(!excluded(&lab, "COPY-L2"));
    // the copy's own work after that is summarized, and what it inherited never is
    append(&tp, &[xu("OWNWORK after the header")]);
    stopped(&lab, "COPY-L2", &tp, t + 9 * MIN);
    lab.check(t + 40 * MIN);
    assert!(lab.sent().contains("OWNWORK") && !lab.sent().contains("INHERITEDWORK"), "{}", lab.sent());
}

#[test]
fn only_a_complete_first_header_of_the_session_itself_proves_a_copy() {
    let lab = Lab::new();
    let t = lab.t;
    put_marker(&lab.home(), Host::Codex, "ORIGINAL-NEG");
    let good = header("S", Some("ORIGINAL-NEG")).to_string();
    let cases: Vec<(&str, String)> = vec![
        ("another session's header", format!("{}\n", header("OTHER", Some("ORIGINAL-NEG")))),
        ("a duplicated key", good.replacen("\"originator\"", "\"forked_from_id\":\"X\",\"originator\"", 1) + "\n"),
        ("not the first record", format!("{}\n{}\n", xu("x"), good)),
        ("its own id as the parent", format!("{}\n", header("S", Some("S")))),
        ("an empty parent", format!("{}\n", header("S", Some("")))),
        ("no newline yet", good.clone()),
        ("a quoted line in a prompt", format!("{}\n{}\n", header("S", None), xu(&good))),
        ("a control character in the parent", format!("{}\n", header("S", Some("ORIGINAL-NEG\u{1}")))),
    ];
    for (i, (what, body)) in cases.iter().enumerate() {
        let sid = "S";
        let tp = lab.tp(&format!("neg{i}"));
        std::fs::write(&tp, body).unwrap();
        // a distinct session id per case, the header naming S
        let sid = format!("{sid}-{i}");
        let body = body.replace("\"S\"", &format!("\"{sid}\""));
        std::fs::write(&tp, body).unwrap();
        let r = work(&lab, &sid, &tp, t);
        assert!(!r.excluded && !excluded(&lab, &sid), "{what}: nothing proves a copy of an excluded session");
    }
    // Claude has no such header: the same line in a Claude transcript proves nothing
    let c = lab.tp("claude");
    append(&c, &[header("CL", Some("ORIGINAL-NEG")), cu("hello")]);
    put_marker(&lab.home(), Host::Claude, "ORIGINAL-NEG");
    lab.hook(Host::Claude, "session-start", "CL", Some(&c), t);
    assert!(!count_excluded(&lab, "claude", "CL"));
}

fn count_excluded(lab: &Lab, host: &str, sid: &str) -> bool {
    let d = exclusion::digest(if host == "claude" { Host::Claude } else { Host::Codex }, sid);
    count(&lab.core.conn(), &format!("SELECT count(*) FROM meta WHERE k='exclude_session_{d}'")) == 1
}

#[test]
fn a_normal_first_header_verdict_is_kept_in_the_running_process_only() {
    let mut lab = Lab::new();
    let t = lab.t;
    put_marker(&lab.home(), Host::Codex, "ORIGINAL-ONCE");
    let tp = lab.tp("once");
    append(&tp, &[header("ONCE", None), xu("OWNWORK")]);
    let log = probe_log(&lab);
    assert!(!work(&lab, "ONCE", &tp, t).excluded);
    let headers = |log: &Arc<Mutex<Vec<String>>>| log.lock().unwrap().iter().filter(|w| **w == "header ONCE").count();
    assert_eq!(headers(&log), 1, "one bounded read of the head");
    // no permanent row of the verdict, here or anywhere
    assert_eq!(count(&lab.core.conn(), "SELECT count(*) FROM meta WHERE k LIKE '%head%'"), 0);
    let before = count(&lab.core.conn(), "SELECT count(*) FROM meta");
    // the same file, later hooks: not read again, although the first line now says something else (in place, same file)
    std::fs::write(&tp, format!("{}\n{}\n", header("ONCE", Some("ORIGINAL-ONCE")), xu("OWNWORK"))).unwrap();
    lab.hook(Host::Codex, "prompt", "ONCE", Some(&tp), t + 1);
    assert_eq!(headers(&log), 1);
    assert!(!excluded(&lab, "ONCE"));
    assert_eq!(count(&lab.core.conn(), "SELECT count(*) FROM meta"), before, "a normal session leaves nothing behind");
    // a restart: judged afresh, and the header now says it is a copy of an excluded session
    lab.reopen();
    lab.hook(Host::Codex, "prompt", "ONCE", Some(&tp), t + 2);
    assert!(excluded(&lab, "ONCE"), "re-evaluated after the restart");
    // another file at the same path is judged afresh too
    let tq = lab.tp("replaced");
    append(&tq, &[header("REPL", None), xu("OWNWORK")]);
    assert!(!work(&lab, "REPL", &tq, t).excluded);
    std::fs::remove_file(&tq).unwrap();
    append(&tq, &[header("REPL", Some("ORIGINAL-ONCE")), xu("INHERITEDWORK")]);
    lab.hook(Host::Codex, "prompt", "REPL", Some(&tq), t + 3);
    assert!(excluded(&lab, "REPL"), "a replaced file is read again");
}

#[test]
fn the_marker_is_judged_before_any_first_header_is_read_even_after_a_restart() {
    let mut lab = Lab::new();
    let t = lab.t;
    let (a, b) = (lab.tp("ma"), lab.tp("mb"));
    append(&a, &[header("MA", None), xu("x")]);
    append(&b, &[header("MB", None), xu("x")]);
    work(&lab, "MA", &a, t);
    work(&lab, "MB", &b, t);
    put_marker(&lab.home(), Host::Codex, "MA");
    lab.reopen();
    let log = probe_log(&lab);
    lab.check(t + 30 * MIN);
    lab.hook(Host::Codex, "prompt", "MA", Some(&a), t + 31 * MIN);
    lab.hook(Host::Codex, "prompt", "MB", Some(&b), t + 31 * MIN);
    let seen = log.lock().unwrap().clone();
    assert!(!seen.iter().any(|w| w == "header MA"), "the file of a session asked to be off was opened for its header: {seen:?}");
    assert!(seen.iter().any(|w| w == "header MB"), "{seen:?}");
    assert!(excluded(&lab, "MA"));
}

#[test]
fn a_binding_that_moved_while_the_header_was_read_decides_nothing() {
    let lab = Lab::new();
    let t = lab.t;
    put_marker(&lab.home(), Host::Codex, "ORIGINAL-MOVE");
    let tp = lab.tp("move");
    append(&tp, &[header("MV", Some("ORIGINAL-MOVE")), xu("INHERITEDWORK")]);
    lab.hook(Host::Codex, "stop", "MV", None, t);
    // the hook that stores the path is judged with a probe that moves the binding while the file is read
    let core = lab.core.clone();
    let other = lab.tp("elsewhere");
    let moved = other.to_string_lossy().into_owned();
    lab.core.summarizer.set_test_probe(Arc::new(move |what| {
        if what == "header MV" {
            core.conn().execute("UPDATE session SET transcript_path=?1 WHERE session_id='MV'", [&moved]).unwrap();
        }
    }));
    let r = lab.hook(Host::Codex, "prompt", "MV", Some(&tp), t + 1);
    assert!(!r.excluded && !excluded(&lab, "MV"), "the read belonged to a path that is no longer the session's: {r:?}");
    // the session stands where the probe left it; nothing was recorded for the moved binding and the next look is a fresh one
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    lab.core.conn().execute("UPDATE session SET transcript_path=?1 WHERE session_id='MV'", [tp.to_string_lossy().into_owned()]).unwrap();
    lab.hook(Host::Codex, "prompt", "MV", Some(&tp), t + 2);
    assert!(excluded(&lab, "MV"));
}

#[test]
fn a_marker_path_that_already_holds_something_else_is_never_overwritten_or_trusted() {
    let env = Env::start();
    let (_t, r) = repo("so18");
    let home = env.dir.path();
    // a file with content at the marker's path, and a folder at the acknowledgement's: neither is a marker, neither is touched
    let (m, a) = (exclusion::marker_path(home, Host::Codex, "SEN"), exclusion::ack_path(home, Host::Codex, "SEN"));
    std::fs::create_dir_all(m.parent().unwrap()).unwrap();
    std::fs::write(&m, b"SENTINEL-CONTENT").unwrap();
    std::fs::create_dir_all(&a).unwrap();
    std::fs::write(a.join("keep"), b"x").unwrap();
    let o = hook(home, "codex", "prompt", &prompt_in("SEN", &r, "memory off"));
    assert_eq!(std::fs::read(&m).unwrap(), b"SENTINEL-CONTENT", "not truncated");
    assert!(a.is_dir() && a.join("keep").exists(), "not replaced");
    // the daemon was asked all the same and holds the durable record; the user is told it is off
    assert_eq!(count_where(&env, &format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(Host::Codex, "SEN"))), 1);
    assert!(o.stdout.contains("memory is off for the rest"), "{}", o.stdout);
    // a valid empty marker that exists is recognized, not rewritten
    let m2 = exclusion::marker_path(home, Host::Codex, "SEN2");
    std::fs::write(&m2, b"").unwrap();
    let o = hook(home, "codex", "prompt", &prompt_in("SEN2", &r, "memory off"));
    assert!(o.stdout.contains("memory is off for the rest"), "{}", o.stdout);
    assert_eq!(std::fs::metadata(&m2).unwrap().len(), 0);
}

// ---- P8c review: reads, serving and defer around a marker that only the disk knows ----

fn probe_log(lab: &Lab) -> Arc<Mutex<Vec<String>>> {
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = log.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |what| l.lock().unwrap().push(what.to_string())));
    log
}

fn reads_of(log: &Arc<Mutex<Vec<String>>>, sid: &str) -> usize {
    log.lock().unwrap().iter().filter(|w| **w == format!("transcript {sid}")).count()
}

#[test]
fn the_idle_turn_stand_in_reads_no_transcript_of_a_session_whose_marker_is_only_on_disk() {
    let lab = Lab::new();
    let (t, a, b) = (lab.t, lab.tp("a"), lab.tp("b"));
    append(&a, &[cu("WORKA before")]);
    append(&b, &[cu("WORKB before")]);
    for (sid, tp) in [("A", &a), ("B", &b)] {
        lab.hook(Host::Claude, "session-start", sid, Some(tp), t);
        lab.hook(Host::Claude, "prompt", sid, Some(tp), t);
    }
    append(&a, &[cu("WORKA later")]);
    append(&b, &[cu("WORKB later")]);
    // A's hook wrote its marker and its request failed: the daemon was never told
    put_marker(&lab.home(), Host::Claude, "A");
    let log = probe_log(&lab);
    let idle = i64::from(lab.core.summarizer.settings().idle_minutes) * MIN;
    lab.check(t + idle + MIN);
    assert_eq!(reads_of(&log, "A"), 0, "the turn's file was read although its session was asked to be off: {:?}", log.lock().unwrap());
    assert!(reads_of(&log, "B") >= 1, "the control is looked at: {:?}", log.lock().unwrap());
    assert!(count_excluded(&lab, "claude", "A"), "the daemon made the exclusion durable at once");
    assert_eq!(lab.ses(Host::Claude, "A").1, 0, "its open turn was cancelled");
}

#[test]
fn a_pause_reads_no_transcript_and_the_exclusion_of_a_session_whose_marker_is_only_on_disk_still_clears() {
    let mut lab = Lab::new();
    let (t, a, b) = (lab.t, lab.tp("a"), lab.tp("b"));
    append(&a, &[cu("WORKA pending")]);
    append(&b, &[cu("WORKB pending")]);
    lab.pending(Host::Claude, "A", &a, t);
    lab.pending(Host::Claude, "B", &b, t);
    put_marker(&lab.home(), Host::Claude, "A");
    // a pause from now on: the held rows stay as they are, but a session asked to be off is still cleared
    std::fs::write(lab.home().join("settings.json"), json!({"summarizer": {"backends": []}}).to_string()).unwrap();
    lab.reopen();
    let log = probe_log(&lab);
    lab.check(t + 30 * MIN);
    assert_eq!(reads_of(&log, "A"), 0, "{:?}", log.lock().unwrap());
    assert_eq!(reads_of(&log, "B"), 0, "a pause reads no transcript: {:?}", log.lock().unwrap());
    assert!(lab.ses(Host::Claude, "B").0.is_some(), "the held work of the control stays");
    assert!(count_excluded(&lab, "claude", "A"));
    assert_eq!(lab.ses(Host::Claude, "A").0, None);
}

#[test]
fn a_marker_that_appears_while_a_start_waits_serves_nothing_and_leaves_no_trace() {
    for event in ["session-start", "prompt"] {
        let lab = Lab::new();
        let (t, tp) = (lab.t, lab.tp("serve"));
        append(&tp, &[xu("hello")]);
        let home = lab.home();
        // the session is registered by an earlier hook; the serving hook passes its first check, then another hook of the session
        // writes the marker and its own request fails
        lab.hook(Host::Codex, "stop", "SV", Some(&tp), t);
        let log = probe_log(&lab);
        let fired = Arc::new(Mutex::new(0));
        let f = fired.clone();
        lab.core.summarizer.set_test_probe(Arc::new(move |what| {
            if what == "serve" {
                *f.lock().unwrap() += 1;
                put_marker(&home, Host::Codex, "SV");
            }
        }));
        let r = lab.hook(Host::Codex, event, "SV", Some(&tp), t + 1);
        assert_eq!(*fired.lock().unwrap(), 1, "{event}: the window is where the probe says");
        drop(log);
        assert!(r.output.is_empty() && r.notice.is_none() && r.lost.is_empty() && r.seq.is_none(), "{event}: {r:?}");
        assert!(count_excluded(&lab, "codex", "SV"), "adopted durably, not only refused");
        let c = lab.core.conn();
        assert_eq!(count(&c, "SELECT start_served FROM session WHERE session_id='SV'"), 0, "no start was served");
        assert_eq!(count(&c, "SELECT count(*) FROM delivery WHERE session_id='SV'"), 0);
        assert_eq!(count(&c, "SELECT count(*) FROM metrics WHERE session_id='SV'"), 0, "no metrics row of a served start");
        assert_eq!(count(&c, "SELECT count(*) FROM meta WHERE k LIKE 'notice%' OR k LIKE 'summary_notice%'"), 0, "no notice was issued");
    }
}

#[test]
fn a_deferral_never_restores_a_retry_to_a_session_switched_off_while_it_waited() {
    let lab = Lab::new();
    let (t, a) = (lab.t, lab.tp("a"));
    append(&a, &[cu("WORKA pending")]);
    lab.pending(Host::Claude, "A", &a, t);
    // an open circuit makes the run wait right before its call
    let until = t + 20 * MIN;
    lab.core.conn().execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('summary_breaker_anthropic', ?1)", [json!({"streak": 1, "stage": 1, "until": until, "reason": "transient"}).to_string()]).unwrap();
    // weak: the probe is stored in the core, and a strong handle would keep the core (and its database) alive after the lab is dropped
    let core = Arc::downgrade(&lab.core);
    let fired = Arc::new(Mutex::new(0));
    let f = fired.clone();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let s2 = seen.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |what| {
        s2.lock().unwrap().push(what.to_string());
        if what == "defer" {
            *f.lock().unwrap() += 1;
            // the switch lands between the gate's decision and its record
            exclusion::turn_off(&core.upgrade().unwrap(), "claude", "A").unwrap();
        }
    }));
    lab.check(t + 8 * MIN);
    assert!(*fired.lock().unwrap() >= 1, "the run reached the wait before its call: {:?}", seen.lock().unwrap());
    let retry: Option<i64> = lab.core.conn().query_row("SELECT retry_ms FROM session WHERE session_id='A'", [], |r| r.get(0)).unwrap();
    assert_eq!(retry, None, "no retry was restored for a session that is off");
    lab.check(t + 30 * MIN);
    assert_eq!(lab.ses(Host::Claude, "A").0, None);
    assert!(!lab.sent().contains("WORKA"), "{}", lab.sent());
}

// ---- P8c: a mid-conversation session with an empty file, valid ids, the process cache ----

#[test]
fn a_resumed_session_with_an_empty_file_moves_past_the_copied_history_once_and_keeps_its_own_work_across_restarts() {
    let mut lab = Lab::new();
    let t = lab.t;
    let tp = lab.tp("em");
    std::fs::write(&tp, "").unwrap();
    // registered inside a conversation (resume) while its file is still empty: the mid flag, and the position 0
    let mut r = lab.req(Host::Codex, "session-start", "EM", Some(&tp));
    r.source = Some("resume".into());
    lab.core.hook_at(Host::Codex, &r, t);
    assert_eq!(exclusion::mid_kind(&lab.core.conn(), "codex", "EM").unwrap().as_deref(), Some("mid"));
    assert_eq!(lab.ses(Host::Codex, "EM").3, Some(0));
    // its copied header and the inherited history arrive
    append(&tp, &[header("EM", Some("ORIGINAL-EM")), xu("INHERITEDWORK a"), xu("INHERITEDWORK b")]);
    let inherited_end = std::fs::metadata(&tp).unwrap().len() as i64;
    lab.bridge.start_at(Host::Codex, "EM", inherited_end as u64);
    lab.hook(Host::Codex, "prompt", "EM", Some(&tp), t + 1);
    assert_eq!(lab.ses(Host::Codex, "EM").3, Some(inherited_end), "the position moved past what it inherited although the flag was already set");
    assert_eq!(exclusion::mid_kind(&lab.core.conn(), "codex", "EM").unwrap().as_deref(), Some("copy"));
    // its own work, then a restart before it was summarized, and a restart again: never skipped, never moved a second time
    append(&tp, &[xu("OWNWORK one")]);
    stopped(&lab, "EM", &tp, t + 2);
    lab.reopen();
    // after the restart a hook is a prompt and its Stop: a prompt alone opens a turn, and summarizing waits for that turn to close
    stopped(&lab, "EM", &tp, t + 3);
    lab.reopen();
    // (pending, turn_open, handoff, offset, path): a closed turn, work waiting, the position still at the end of what it inherited
    let st = lab.ses(Host::Codex, "EM");
    assert!(st.0.is_some() && st.1 == 0 && st.3 == Some(inherited_end), "state before the check: {st:?}");
    lab.check(t + 30 * MIN);
    assert!(lab.sent().contains("OWNWORK one") && !lab.sent().contains("INHERITEDWORK"), "{} / {:?}", lab.sent(), lab.ses(Host::Codex, "EM"));
    append(&tp, &[xu("OWNWORK two")]);
    stopped(&lab, "EM", &tp, t + 31 * MIN);
    lab.reopen();
    lab.check(t + 60 * MIN);
    assert!(lab.sent().contains("OWNWORK two") && !lab.sent().contains("INHERITEDWORK"), "{} / {:?}", lab.sent(), lab.ses(Host::Codex, "EM"));
}

#[test]
fn a_parent_id_is_valid_when_a_session_id_is_and_never_when_it_is_not() {
    let lab = Lab::new();
    let t = lab.t;
    let long = "p".repeat(200);
    put_marker(&lab.home(), Host::Codex, &long);
    let tp = lab.tp("long");
    append(&tp, &[header("LONG", Some(&long)), xu("x")]);
    assert!(work(&lab, "LONG", &tp, t).excluded, "a 200-byte id of a copied session names its original");
    let too_long = "q".repeat(257);
    put_marker(&lab.home(), Host::Codex, &too_long);
    let tq = lab.tp("toolong");
    append(&tq, &[header("TOOLONG", Some(&too_long)), xu("x")]);
    assert!(!work(&lab, "TOOLONG", &tq, t).excluded, "an id no session can have proves nothing about an original");
    assert_eq!(exclusion::mid_kind(&lab.core.conn(), "codex", "TOOLONG").unwrap().as_deref(), Some("copy"), "but it is a copy with unverified lineage");
}

#[test]
fn the_process_cache_of_first_headers_goes_with_the_sessions_the_tick_no_longer_keeps() {
    let lab = Lab::new();
    let t = lab.t;
    let tp = lab.tp("cache");
    append(&tp, &[header("CACHED", None), xu("x")]);
    work(&lab, "CACHED", &tp, t);
    assert_eq!(lab.core.summarizer.header_sessions(), ["CACHED"]);
    let home = membaton::daemon::Home { dir: lab.home(), test: true };
    lab.core.tick(&home, t + 61 * MIN);
    assert!(lab.core.summarizer.header_sessions().is_empty(), "no live session left, no header kept");
}

// ---- P8c: the first header at the actual use of a binding ----

#[test]
fn an_offered_first_path_that_appears_before_the_first_tool_call_is_judged_by_its_header_and_a_plain_one_still_counts() {
    const SAID: &str = "sort the fictional weekly list alphabetically";
    let env = Env::start_with(json!({"summarizer": {"backends": []}}));
    let (t, r) = repo("so19");
    let file = |sid: &str, parent: Option<&str>| format!("{}\n{}\n", header(sid, parent), xu(SAID));
    let upsert = |topic: &str| json!({"topic_key": topic, "title": "Fixture", "body": "Use alphabetical order.", "standing": true, "expected_revision": 0, "expected_state": "none", "user_quote": SAID, "event_id": format!("ev-{topic}")});
    // hreq names no source: a conversation that began here says "startup", anything else is first seen inside one
    let start_from = |sid: &str, source: &str| {
        let f = t.path().join(format!("{sid}.jsonl"));
        let mut b = hreq("codex", "session-start", sid, &r);
        b["source"] = json!(source);
        b["transcript_path"] = json!(f.to_string_lossy());
        env.hook_ok("session-start", &b);
        f
    };
    let start = |sid: &str| start_from(sid, "startup");
    // the originals: one switched off in the daemon, one only by the marker its hook left on disk
    env.hook_ok("session-start", &off("codex", "session-start", "ORIG-P", &r));
    put_marker(env.dir.path(), Host::Codex, "ORIG-Q");
    for (sid, parent) in [("C-P", "ORIG-P"), ("C-Q", "ORIG-Q")] {
        // nothing is stored for the copy: its registration only offered the path, and the file appears after it, before any other hook
        let f = start(sid);
        std::fs::write(&f, file(sid, Some(parent))).unwrap();
        let text = denied(&env, "decision_upsert", upsert(&format!("t-{sid}")), None, Some(sid));
        assert!(text.contains(exclusion::DENIED), "{sid}: {text}");
        assert_eq!(count_where(&env, &format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(Host::Codex, sid))), 1, "{sid}: the copy is excluded for good");
    }
    // a copy of a normal session: usable, but its file is not its own quote
    let f = start("C-N");
    std::fs::write(&f, file("C-N", Some("ORIG-NORMAL"))).unwrap();
    let a = env.call_ok(Era::Init, "decision_upsert", upsert("t-cn"), None, Some("C-N"));
    assert_eq!(a["standing"], json!(false), "{a}");
    // the ordinary case, a file that names no original: the first-path quote of U116 still verifies
    let f = start("C-O");
    std::fs::write(&f, file("C-O", None)).unwrap();
    let b = env.call_ok(Era::Init, "decision_upsert", upsert("t-co"), None, Some("C-O"));
    assert_eq!(b["standing"], json!(true), "{b}");
    // the separate negative: the same plain file, but the session was first seen inside a conversation (a resume): never its first-path quote
    let f = start_from("C-M", "resume");
    std::fs::write(&f, file("C-M", None)).unwrap();
    let c = env.call_ok(Era::Init, "decision_upsert", upsert("t-cm"), None, Some("C-M"));
    assert_eq!((c["standing"].clone(), c["reason"].clone()), (json!(false), json!("no_transcript")), "{c}");
}

#[test]
fn a_path_two_sessions_offer_is_opened_for_neither_and_a_stored_claim_of_another_closes_it_too() {
    let lab = Lab::new();
    let t = lab.t;
    put_marker(&lab.home(), Host::Codex, "ORIG-X");
    let shared = lab.tp("shared");
    let log = probe_log(&lab);
    // two sessions name one absent path; it then appears with the first one's header naming the excluded original
    lab.hook(Host::Codex, "session-start", "X1", Some(&shared), t);
    lab.hook(Host::Codex, "session-start", "X2", Some(&shared), t);
    append(&shared, &[header("X1", Some("ORIG-X")), xu("x")]);
    assert!(lab.core.bind(None, Some("X1")).is_ok(), "not excluded by a file that two sessions claim");
    assert!(lab.core.bind(None, Some("X2")).is_ok());
    assert!(!log.lock().unwrap().iter().any(|w| w.starts_with("header ")), "a conflicting candidate was opened: {:?}", log.lock().unwrap());
    assert!(!excluded(&lab, "X1"));
    // a session that stores the path as its own is a claim too
    let own = lab.tp("claimed");
    lab.hook(Host::Codex, "session-start", "Y1", Some(&own), t);
    append(&own, &[header("Y1", Some("ORIG-X")), xu("x")]);
    lab.core.conn().execute("UPDATE session SET transcript_path=?1 WHERE session_id='X2'", [own.to_string_lossy().into_owned()]).unwrap();
    assert!(lab.core.bind(None, Some("Y1")).is_ok());
    assert!(!log.lock().unwrap().iter().any(|w| w == "header Y1"), "{:?}", log.lock().unwrap());
}

#[test]
fn a_file_replaced_while_a_call_is_out_stops_its_result_and_a_plain_replacement_does_not() {
    for copy in [true, false] {
        let lab = Lab::new();
        let (_g, entered, reply) = gated(&lab);
        let (t, tp) = (lab.t, lab.tp("rp"));
        put_marker(&lab.home(), Host::Codex, "ORIG-R");
        append(&tp, &[header("RP", None), xu("WORKRP in flight")]);
        lab.pending(Host::Codex, "RP", &tp, t);
        let core = lab.core.clone();
        let w = t + 8 * MIN;
        let run = std::thread::spawn(move || summarizer::check(&core, &move || w));
        entered.recv_timeout(Duration::from_secs(30)).expect("the call was dispatched");
        // another file at the same path, its first header naming the excluded original; no hook, no change of the row
        std::fs::remove_file(&tp).unwrap();
        append(&tp, &[header("RP", copy.then_some("ORIG-R")), xu("WORKRP in flight")]);
        reply.send(answered()).unwrap();
        run.join().unwrap();
        if copy {
            assert_eq!(lab.authored("RP"), 0, "a result for a session now known to be off is not written");
            assert!(excluded(&lab, "RP"));
            assert_eq!(lab.ses(Host::Codex, "RP").0, None);
        } else {
            assert_eq!(lab.authored("RP"), SUMMARY_ITEMS, "a replaced file that is still the session's own changes nothing");
            assert!(!excluded(&lab, "RP"));
        }
    }
}

#[test]
fn a_tool_call_bound_before_the_file_was_replaced_is_refused_where_it_reads_or_writes() {
    let lab = Lab::new();
    let (t, tp) = (lab.t, lab.tp("lv"));
    put_marker(&lab.home(), Host::Codex, "ORIG-L");
    append(&tp, &[header("LV", None), xu("x")]);
    work(&lab, "LV", &tp, t);
    let ses = lab.core.bind(None, Some("LV")).unwrap();
    assert!(membaton::mcp::still_live(&lab.core, &ses).is_ok());
    std::fs::remove_file(&tp).unwrap();
    append(&tp, &[header("LV", Some("ORIG-L")), xu("x")]);
    assert_eq!(membaton::mcp::still_live(&lab.core, &ses).unwrap_err(), exclusion::DENIED);
    assert!(excluded(&lab, "LV"));
}

#[test]
fn a_header_completed_after_a_delivery_row_was_served_is_judged_before_the_ledger_reads_the_file() {
    let lab = Lab::new();
    let (t, tp) = (lab.t, lab.tp("dl"));
    put_marker(&lab.home(), Host::Codex, "ORIG-D");
    std::fs::write(&tp, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"DL\"").unwrap();
    lab.hook(Host::Codex, "session-start", "seed", Some(&lab.tp("seed")), t);
    {
        let conn = lab.core.conn();
        let project: String = conn.query_row("SELECT project_id FROM session WHERE session_id='seed'", [], |r| r.get(0)).unwrap();
        let seq = policy::next_seq(&conn).unwrap();
        insert_decision(&conn, &project, seq, "cache", TITLE, "decided", t + 90 * 86_400_000);
    }
    let r = lab.hook(Host::Codex, "session-start", "DL", Some(&tp), t + 10);
    assert!(r.output.contains(TITLE), "{r:?}");
    lab.core.conn().execute("UPDATE delivery SET due_ms=served_ms WHERE session_id='DL'", []).unwrap();
    // the header completes, naming the excluded original, and no hook comes
    std::fs::write(&tp, format!("{}\n{}\n", header("DL", Some("ORIG-D")), xu("x"))).unwrap();
    membaton::delivery::check_session(&lab.core, Host::Codex, "DL", t + 20 * MIN, t + 20 * MIN).unwrap();
    let rows = |state: &str| count(&lab.core.conn(), &format!("SELECT count(*) FROM delivery WHERE session_id='DL' AND state='{state}'"));
    assert_eq!((rows("withdrawn"), rows("delivered") + rows("missed") + rows("lost") + rows("unverifiable")), (1, 0), "the row was settled by reading a file of an excluded copy");
    assert!(excluded(&lab, "DL"));
}


// ---- 0019 P1 (U218): a Claude continuation of an excluded session ----

#[test]
fn a_claude_continuation_of_an_excluded_session_gives_its_quote_no_evidence_and_is_switched_off() {
    const SAID: &str = "sort the fictional weekly list alphabetically";
    for unreadable in [false, true] {
        let env = Env::start_with(json!({"summarizer": {"backends": []}}));
        let (t, r) = repo("so0019");
        let p = Proc::start();
        let file = t.path().join("cont.jsonl");
        let mut b = claude_start("cont", &r, &p);
        b["source"] = json!("startup");
        b["transcript_path"] = json!(file.to_string_lossy());
        env.hook_ok("session-start", &b);
        let lineage = json!({"type": "derived-from", "sessionId": "cont", "v": 1, "sessions": [{"type": "claude_code_session", "id": "PAYLOAD-orig", "via": "clear"}]});
        let said = json!({"type": "user", "sessionId": "cont", "entrypoint": "cli", "message": {"role": "user", "content": SAID}});
        std::fs::write(&file, format!("{lineage}\n{said}\n")).unwrap();
        let marker = exclusion::marker_path(env.dir.path(), Host::Claude, "PAYLOAD-orig");
        if unreadable {
            std::fs::create_dir_all(&marker).unwrap();
        } else {
            put_marker(env.dir.path(), Host::Claude, "PAYLOAD-orig");
        }
        let args = |topic: &str| json!({"topic_key": topic, "title": "Fixture", "body": "Use alphabetical order.", "standing": true, "expected_revision": 0, "expected_state": "none", "user_quote": SAID, "event_id": format!("ev-{topic}")});
        if unreadable {
            let a = env.call_ok(Era::Init, "decision_upsert", args("t-1"), Some(&p.pair()), None);
            assert_eq!((a["standing"].clone(), a["reason"].clone()), (json!(false), json!("unreadable")), "{a}");
        } else {
            // no evidence, and the session is off: the call's own write is refused with the fixed words
            let text = denied(&env, "decision_upsert", args("t-1"), Some(&p.pair()), None);
            assert!(text.contains(exclusion::DENIED), "{text}");
        }
        let key = format!("exclude_session_{}", exclusion::digest(Host::Claude, "cont"));
        assert_eq!(count_where(&env, &format!("SELECT count(*) FROM meta WHERE k='{key}'")), i64::from(!unreadable), "unreadable {unreadable}: only a known exclusion is recorded");
        assert_eq!(count_where(&env, "SELECT count(*) FROM memory WHERE standing=1"), 0);
        if unreadable {
            // the marker can be looked at again: the record is judged again and the session is normal
            std::fs::remove_dir(&marker).unwrap();
            let b = env.call_ok(Era::Init, "decision_upsert", args("t-2"), Some(&p.pair()), None);
            assert_eq!(b["standing"], json!(true), "{b}");
        } else {
            let text = denied(&env, "decision_upsert", args("t-2"), Some(&p.pair()), None);
            assert!(text.contains(exclusion::DENIED), "{text}");
        }
        assert_eq!(hits(env.dir.path(), "membaton.db", "PAYLOAD-orig"), 0, "the listed id is never stored");
    }
}

// ---- 0046 spec 6: memory off where the session cannot be registered ----

#[test]
fn memory_off_is_recorded_and_confirmed_where_the_session_cannot_be_registered() {
    let env = Env::start();
    let home = env.dir.path();
    // no Git repository and no marker: no scope, so no session row
    let bare = TempDir::new("so-bare");
    let first = hook(home, "codex", "prompt", &prompt_in("B", bare.path(), "memory off"));
    assert!(first.stdout.contains("memory is off for the rest of this session"), "{}", first.stdout);
    for _ in 0..2 {
        let next = hook(home, "codex", "prompt", &prompt_in("B", bare.path(), "continue"));
        assert_eq!((next.code, next.stdout.as_str()), (Some(0), ""), "{}", next.stderr);
    }
    let recorded = |sid: &str| count_where(&env, &format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(Host::Codex, sid)));
    assert_eq!((recorded("B"), count_where(&env, "SELECT count(*) FROM session")), (1, 0));
    // every event that carries the switch
    for (i, event) in ["session-start", "prompt", "stop"].into_iter().enumerate() {
        let sid = format!("E{i}");
        let v = env.hook_ok(event, &off("codex", event, &sid, bare.path()));
        assert_eq!((v["excluded"].clone(), out(&v)), (json!(true), ""), "{event}: {v}");
        assert_eq!(recorded(&sid), 1, "{event}");
    }
    // a malformed session id confirms nothing
    let v = env.hook_ok("prompt", &off("codex", "prompt", "bad\u{1}id", bare.path()));
    assert!(v.get("excluded").is_none(), "{v}");
    // and a session without the switch is still only refused
    let v = env.hook_ok("prompt", &hreq("codex", "prompt", "N", bare.path()));
    assert!(v.get("excluded").is_none(), "{v}");
}

#[test]
fn with_memory_off_no_prompt_text_reaches_the_daemon_that_is_asked_to_record_it() {
    let fake = Listener::start(Mode::Hook { api: membaton::daemon::API, delay_ms: 0, body: json!({"output": "", "excluded": true}).to_string() });
    let h = TestHome::on_port(fake.port, true);
    let (_t, r) = repo("so-text");
    let text = ["memory off\nCANARYTASK", "CANARYTASK again"];
    for text in text {
        let o = hook(h.path(), "codex", "prompt", &prompt_in("T", &r, text));
        assert_eq!(o.code, Some(0), "{}", o.stderr);
    }
    let sent: Vec<String> = fake.requests().into_iter().filter(|q| q.starts_with("POST /hook/prompt ")).collect();
    assert_eq!(sent.len(), 2, "both prompts ask the daemon: {sent:?}");
    assert!(sent.iter().all(|q| q.contains("\"off\":true") && !q.contains("CANARYTASK")), "{sent:?}");
}

#[test]
fn with_a_git_that_does_not_answer_the_switch_is_recorded_before_the_lookup_and_the_next_prompt_needs_none() {
    let mut lab = Lab::new();
    Arc::get_mut(&mut lab.core).unwrap().scoper.git.timeout = Duration::ZERO;
    // the records of the switch at each scope lookup
    let at_lookup = Arc::new(Mutex::new(Vec::<i64>::new()));
    let (core, seen) = (Arc::downgrade(&lab.core), at_lookup.clone());
    lab.core.summarizer.set_test_probe(Arc::new(move |what| {
        if what == "lookup" {
            let core = core.upgrade().unwrap();
            let n = core.conn().query_row("SELECT count(*) FROM meta WHERE k LIKE 'exclude_session_%'", [], |r| r.get(0)).unwrap();
            seen.lock().unwrap().push(n);
        }
    }));
    let mut q = lab.req(Host::Codex, "prompt", "G", None);
    q.off = true;
    for prompt in ["the first", "the second"] {
        assert!(lab.core.hook_at(Host::Codex, &q, lab.t).excluded, "{prompt}");
    }
    assert_eq!(*at_lookup.lock().unwrap(), [1], "recorded before the one lookup; the second prompt needs none");
    // without a row, a tool call of the session is still told that memory is off
    assert_eq!(lab.core.bind(None, Some("G")).unwrap_err(), exclusion::DENIED);
}

#[test]
fn memory_off_takes_the_claude_process_from_the_sessions_before_it() {
    let lab = Lab::new();
    let (t, p) = (lab.t, Proc::start());
    let bare = TempDir::new("so-bare-claude");
    let hook = |sid: &str, event: &str, at: Option<&Path>, off: bool| {
        let mut q = lab.req(Host::Claude, event, sid, None);
        if let Some(dir) = at {
            q.cwd = dir.to_string_lossy().into_owned();
            q.claude_project_dir = Some(q.cwd.clone());
        }
        (q.host_pid, q.host_ctime, q.off) = (Some(p.pid()), Some(p.ctime()), off);
        lab.core.hook_at(Host::Claude, &q, t)
    };
    let refused = || assert!(lab.core.bind(Some(&p.pair()), None).unwrap_err().starts_with("session_not_registered"));
    hook("A", "session-start", None, false);
    let bound = lab.core.bind(Some(&p.pair()), None).unwrap();
    // a /clear into a session without a scope, so without a row, in which the user switches memory off
    hook("B", "session-start", Some(bare.path()), false);
    assert!(hook("B", "prompt", Some(bare.path()), true).excluded);
    refused();
    assert_eq!(membaton::mcp::still_live(&lab.core, &bound).unwrap_err(), exclusion::DENIED, "bound before the switch");
    // the earlier session resumed records its process again, and the excluded one resumed takes it again
    hook("A", "session-start", None, false);
    assert_eq!(lab.core.bind(Some(&p.pair()), None).unwrap().session_id, "A");
    hook("B", "session-start", Some(bare.path()), true);
    refused();
    // a registered session takes it as well
    hook("A", "session-start", None, false);
    hook("C", "session-start", None, true);
    let holders: Vec<String> = lab.core.conn().prepare("SELECT session_id FROM session WHERE host_pid IS NOT NULL").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(holders, ["C"]);
}
