//! 0026 P2: the closed outcome codes of a due injection that carried no checkpoint (injection.md, Outcome codes) and the replays of the two
//! 0025 misses, at the library level on synthetic data.
use crate::common;
use common::*;
use membaton::control;
use membaton::inject::{self, Ask, StartCtx};
use membaton::policy;
use membaton::scope::{self, Host, Session};
use membaton::settings::Settings;
use membaton::taskctl;
use rusqlite::{Connection, params};

fn session(c: &Connection, host: Host, sid: &str, wt: &str) -> Session {
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq)
         VALUES (?1, ?2, ?3, 'p', 'x', 0, 0, 0, 0)",
        params![host.as_str(), sid, wt],
    )
    .unwrap();
    reload(c, host, sid)
}

fn reload(c: &Connection, host: Host, sid: &str) -> Session {
    scope::load_session(c, host, sid).unwrap().unwrap()
}

fn insert_checkpoint(c: &Connection, wt: &str, sid: &str, goal: &str, (open, next): (&[&str], &[&str]), at: i64, expires: i64) -> i64 {
    let seq = policy::next_seq(c).unwrap();
    let body = serde_json::json!({"changed": ["c"], "why": "w", "verified": [], "open": open, "next": next}).to_string();
    let (norm, fts) = membaton::search::index_row(goal, "");
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id,
           branch, head_sha, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, 'p', ?2, 'checkpoint', ?3, ?4, ?5, ?6, 'agent', 1, ?7, 'claude', ?8, 'main', ?9, ?7, ?7, ?7, ?10)",
        params![seq, wt, goal, body, norm, fts, at, sid, sha('a'), expires],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// An ordinary checkpoint of the worktree (no task, not protected); `open` and `next` decide whether it is finished.
fn ordinary(c: &Connection, wt: &str, sid: &str, goal: &str, work: (&[&str], &[&str])) -> i64 {
    insert_checkpoint(c, wt, sid, goal, work, T0, T0 + 30 * D)
}

/// An open task: an unfinished checkpoint holding the protected position, and its task. Returns (task, head).
fn task(c: &Connection, wt: &str, sid: &str, goal: &str) -> (i64, i64) {
    let head = insert_checkpoint(c, wt, sid, goal, (&["o"], &["n"]), T0, policy::HELD_EXPIRES);
    c.execute("INSERT INTO task(name, created_ms, head_id, head_expires_ms) VALUES (NULL, ?1, ?2, ?3)", params![T0, head, T0 + 30 * D]).unwrap();
    let t = c.last_insert_rowid();
    c.execute("UPDATE memory SET task_id = ?2 WHERE id = ?1", params![head, t]).unwrap();
    (t, head)
}

struct Say<'a> {
    line: Option<&'a str>,
    rid: Option<&'a str>,
    wait: Option<&'a str>,
}

fn say(c: &mut Connection, host: Host, sid: &str, a: Say, s: &Settings) -> inject::Answer {
    let ses = reload(c, host, sid);
    let cx = inject::PromptCtx { session: &ses, settings: s, git: None, record: Default::default() };
    let ctl = a.line.and_then(control::parse);
    inject::prompt_answer_with(c, &cx, T0 + D, a.wait, &Ask { ctl: ctl.as_ref(), rid: a.rid, ..Default::default() }).unwrap()
}

fn said(c: &mut Connection, sid: &str, line: Option<&str>) -> String {
    say(c, Host::Claude, sid, Say { line, rid: None, wait: None }, &Settings::default()).output
}

fn start(c: &mut Connection, host: Host, sid: &str) -> String {
    let ses = reload(c, host, sid);
    inject::session_start(c, &StartCtx { session: &ses, git: &gs("main", Some('a')), settings: &Settings::default() }, Default::default(), None, None, false, T0 + D).unwrap()
}

/// What a continue with no open task found: "carried" when it carried the worktree's finished work (the block, and so no code), else the one
/// code it wrote.
fn found(c: &Connection, sid: &str, out: &str) -> String {
    let written = codes(c, sid);
    if out.contains(inject::FINISHED_LINE) {
        assert!(written.is_empty(), "{written:?}");
        return "carried".into();
    }
    assert_eq!(written.len(), 1, "{out}");
    written[0].clone()
}

/// The outcome codes of a session, oldest first.
fn codes(c: &Connection, sid: &str) -> Vec<String> {
    let mut st = c.prepare("SELECT point FROM metrics WHERE session_id = ?1 AND point LIKE 'inject_none:%' ORDER BY rowid").unwrap();
    st.query_map([sid], |r| r.get::<_, String>(0)).unwrap().map(|p| p.unwrap().trim_start_matches("inject_none:").to_string()).collect()
}

/// Every metrics point of a session, oldest first.
fn points(c: &Connection, sid: &str) -> Vec<(String, i64, i64)> {
    let mut st = c.prepare("SELECT point, items, chars FROM metrics WHERE session_id = ?1 ORDER BY rowid").unwrap();
    st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

fn selected(c: &Connection, sid: &str) -> Option<i64> {
    c.query_row("SELECT task_id FROM session WHERE session_id = ?1", [sid], |r| r.get(0)).unwrap()
}

const CONTINUE: &str = "continue";

#[test]
fn the_code_table_is_closed_and_in_the_order_of_the_contract() {
    assert_eq!(inject::NONE_CODES, ["budget", "no_checkpoint", "no_selection", "finished_only", "closed_only", "no_task"]);
}

#[test]
fn a_selection_that_does_not_fit_is_recorded_as_budget_before_its_rollback() {
    for host in [Host::Claude, Host::Codex] {
        let mut d = db();
        let c = &mut d.conn;
        let (t, _) = task(c, "w", "writer", "the budget goal");
        session(c, host, "me", "w");
        // a notice that alone fills the host limit leaves the requested state no room: the request is not accepted
        let big = "n".repeat(20_000);
        let out = say(c, host, "me", Say { line: Some(&format!("continue T{t}")), rid: None, wait: Some(&big) }, &Settings::default()).output;
        assert!(!out.contains("Goal:"), "{host:?}");
        assert_eq!(selected(c, "me"), None, "{host:?}: the selection was rolled back");
        assert_eq!(codes(c, "me"), ["budget"], "{host:?}");
        assert_eq!(points(c, "me").last().unwrap(), &("inject_none:budget".to_string(), 0, 0), "{host:?}: zero items, no text");
    }
}

#[test]
fn a_requested_task_with_no_eligible_checkpoint_is_no_checkpoint_and_an_unchosen_set_of_tasks_is_no_selection() {
    let mut d = db();
    let c = &mut d.conn;
    session(c, Host::Claude, "me", "w");
    // nothing by that number or name, whatever else the worktree holds (the first applicable code wins)
    let out = said(c, "me", Some("continue T99"));
    assert!(out.contains("no open task with that number"), "{out}");
    task(c, "w", "writer", "first goal");
    let (t2, _) = task(c, "w", "writer", "second goal");
    said(c, "me", Some("continue \"no such name\""));
    // an eligible request has its checkpoint: no code
    said(c, "me", Some(&format!("continue T{t2}")));
    assert_eq!(codes(c, "me"), ["no_checkpoint", "no_checkpoint"]);
    // a head that is no longer eligible: the task is open, its checkpoint is not
    let (t3, head3) = task(c, "w", "writer", "third goal");
    c.execute("UPDATE memory SET state = 'forgotten' WHERE id = ?1", [head3]).unwrap();
    said(c, "me", Some(&format!("continue T{t3}")));
    assert_eq!(codes(c, "me").len(), 3);
    // two open tasks and no selection: the question is asked, nothing is chosen
    session(c, Host::Claude, "other", "w");
    let out = said(c, "other", Some(CONTINUE));
    assert!(out.contains("open tasks; choose one"), "{out}");
    assert_eq!(codes(c, "other"), ["no_selection"]);
    // a name that two open tasks share
    c.execute("UPDATE task SET name = 'same'", []).unwrap();
    session(c, Host::Claude, "third", "w");
    said(c, "third", Some("continue \"same\""));
    assert_eq!(codes(c, "third"), ["no_selection"]);
}

#[test]
fn a_continue_with_no_open_task_is_told_from_the_worktrees_newest_eligible_checkpoint() {
    for (name, setup, want) in [
        ("nothing at all", 0, "no_task"),
        ("finished", 1, "carried"),
        ("finished but expired", 6, "finished_only"),
        ("unfinished with no task, a late ordinary row", 2, "no_task"),
        ("unfinished whose task was closed", 3, "closed_only"),
        ("a finished one newer than an unfinished one", 4, "carried"),
        ("an unfinished one newer than a finished one", 5, "no_task"),
    ] {
        let mut d = db();
        let c = &mut d.conn;
        match setup {
            1 => drop(ordinary(c, "w", "a", "g", (&[], &[]))),
            2 => drop(ordinary(c, "w", "a", "g", (&["o"], &[]))),
            3 => {
                let (t, _) = task(c, "w", "a", "g");
                session(c, Host::Claude, "closer", "w");
                said(c, "closer", Some(&format!("close task T{t}")));
            }
            4 => {
                insert_checkpoint(c, "w", "a", "old", (&["o"], &[]), T0, T0 + 30 * D);
                insert_checkpoint(c, "w", "a", "new", (&[], &[]), T0 + H, T0 + 30 * D);
            }
            5 => {
                insert_checkpoint(c, "w", "a", "old", (&[], &[]), T0, T0 + 30 * D);
                insert_checkpoint(c, "w", "a", "new", (&[], &["n"]), T0 + H, T0 + 30 * D);
            }
            6 => drop(insert_checkpoint(c, "w", "a", "g", (&[], &[]), T0, T0 + H)),
            _ => {}
        }
        // another worktree's rows never count, and a worktree that has only them has no checkpoint of its own
        task(c, "elsewhere", "a", "other worktree");
        session(c, Host::Claude, "me", "w");
        let out = said(c, "me", Some(CONTINUE));
        assert!(out.contains("no open task in this worktree to continue"), "{name}: {out}");
        assert_eq!(found(c, "me", &out), want, "{name}");
    }
}

#[test]
fn a_worktree_whose_newest_checkpoint_belongs_to_an_excluded_session_or_is_kept_apart_is_read_past_it() {
    let mut d = db();
    let c = &mut d.conn;
    ordinary(c, "w", "ok", "older finished", (&[], &[]));
    let newer = insert_checkpoint(c, "w", "gone", "newer unfinished", (&["o"], &[]), T0 + H, T0 + 30 * D);
    let key = format!("exclude_session_{}", membaton::exclusion::digest(Host::Claude, "gone"));
    c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [key]).unwrap();
    session(c, Host::Claude, "me", "w");
    let out = said(c, "me", Some(CONTINUE));
    assert!(found(c, "me", &out) == "carried" && out.contains("Goal: older finished"), "the excluded session's row is read past: {out}");
    c.execute("DELETE FROM meta WHERE k LIKE 'exclude_session_%'", []).unwrap();
    c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("seg_{newer}")]).unwrap();
    session(c, Host::Claude, "me2", "w");
    let out = said(c, "me2", Some(CONTINUE));
    assert!(found(c, "me2", &out) == "carried" && out.contains("Goal: older finished"), "a result kept apart is read past: {out}");
}

#[test]
fn the_look_of_a_pending_handoff_recheck_is_due_and_writes_a_code_only_when_it_finds_nothing() {
    let mut d = db();
    let c = &mut d.conn;
    session(c, Host::Claude, "src", "w");
    c.execute("UPDATE session SET pending_ms = 1, turn_open = 0, stop_seq = 7 WHERE session_id = 'src'", []).unwrap();
    session(c, Host::Claude, "me", "w");
    let out = said(c, "me", Some(CONTINUE));
    assert!(out.contains("still being written"), "{out}");
    assert_eq!(codes(c, "me"), ["no_task"], "the request itself found no checkpoint");
    // the summary was written as finished work: the commit names no row, the one look finds nothing
    ordinary(c, "w", "src", "finished work", (&[], &[]));
    c.execute("UPDATE session SET pending_ms = NULL WHERE session_id = 'src'", []).unwrap();
    said(c, "me", None);
    assert_eq!(codes(c, "me"), ["no_task", "finished_only"], "the look is a due point");
    said(c, "me", None);
    assert_eq!(codes(c, "me").len(), 2, "one look only: an ordinary prompt after it is not due");
    // a look that finds the exact head carries it and writes no code
    let mut d = db();
    let c = &mut d.conn;
    session(c, Host::Claude, "src", "w");
    c.execute("UPDATE session SET pending_ms = 1, turn_open = 0, stop_seq = 7 WHERE session_id = 'src'", []).unwrap();
    session(c, Host::Claude, "me", "w");
    said(c, "me", Some(CONTINUE));
    let (_, head) = task(c, "w", "src", "the late handoff");
    taskctl::resolve_intents(c, "claude", "src", 7, head).unwrap();
    let out = said(c, "me", None);
    assert!(out.contains("Goal: the late handoff"), "{out}");
    assert_eq!(codes(c, "me"), ["no_task"], "only the first request, before the head existed");
}

#[test]
fn a_code_stands_beside_its_usual_row_or_alone_and_a_carried_checkpoint_or_a_prompt_that_is_not_due_writes_none() {
    let mut d = db();
    let c = &mut d.conn;
    session(c, Host::Claude, "me", "w");
    // no usual row: the code alone
    said(c, "me", Some(CONTINUE));
    assert_eq!(points(c, "me"), [("inject_none:no_task".to_string(), 0, 0)]);
    // a delta beside it: the usual `prompt` row, then the code
    insert_decision(c, "p", policy::next_seq(c).unwrap(), "t", "another session's decision", "body", T0 + 30 * D);
    let out = said(c, "me", Some(CONTINUE));
    assert!(out.contains("another session's decision"), "{out}");
    let mine: Vec<String> = points(c, "me").into_iter().map(|p| p.0).filter(|p| p == "prompt" || p.starts_with("inject_none")).collect();
    assert_eq!(mine, ["inject_none:no_task", "prompt", "inject_none:no_task"]);
    // not due: an ordinary prompt, a list, new work, a close and an analysis never write a code
    let before = codes(c, "me").len();
    for line in [None, Some("list tasks"), Some("new task"), Some("close task T99"), Some("analyze previous session")] {
        said(c, "me", line);
    }
    assert_eq!(codes(c, "me").len(), before);
    // a start, ordinary or late, is not due either (it carries no body by design)
    session(c, Host::Codex, "fresh", "w");
    start(c, Host::Codex, "fresh");
    assert!(codes(c, "fresh").is_empty());
    // a carried checkpoint writes none
    task(c, "w", "writer", "carried goal");
    session(c, Host::Claude, "carrier", "w");
    let out = said(c, "carrier", Some(CONTINUE));
    assert!(out.contains("Goal: carried goal"), "{out}");
    assert!(codes(c, "carrier").is_empty());
}

#[test]
fn an_excluded_session_and_a_session_with_metrics_off_write_no_code() {
    let mut d = db();
    let c = &mut d.conn;
    session(c, Host::Claude, "gone", "w");
    c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("exclude_session_{}", membaton::exclusion::digest(Host::Claude, "gone"))]).unwrap();
    let out = said(c, "gone", Some(CONTINUE));
    assert_eq!(out, "");
    assert!(points(c, "gone").is_empty());
    session(c, Host::Claude, "quiet", "w");
    let off = Settings { metrics_enabled: false, ..Default::default() };
    say(c, Host::Claude, "quiet", Say { line: Some(CONTINUE), rid: None, wait: None }, &off);
    assert!(points(c, "quiet").is_empty());
}

// ---- replays of the two 0025 misses (artifacts/0026/p2-diagnosis.md) ----

/// The 0025 scenario's worktree as the daemon held it when B started in a miss: three seeds that are never injected (an expired decision, one of
/// another project, a forgotten one) and A's summary as an ordinary, finished checkpoint (empty open and next, no task).
fn miss_scenario(c: &Connection, a_decision: bool) {
    insert_decision(c, "p", policy::next_seq(c).unwrap(), "seed-expired", "an expired seed", "body", T0 - D);
    insert_decision(c, "q", policy::next_seq(c).unwrap(), "seed-other", "another project's seed", "body", T0 + 30 * D);
    let forgotten = insert_decision(c, "p", policy::next_seq(c).unwrap(), "seed-forgotten", "a forgotten seed", "body", T0 + 30 * D);
    c.execute("UPDATE memory SET state = 'forgotten' WHERE id = ?1", [forgotten]).unwrap();
    session(c, Host::Codex, "a", "w");
    if a_decision {
        let id = insert_decision(c, "p", policy::next_seq(c).unwrap(), "order", "the order decision", "newest first", T0 + 30 * D);
        c.execute("UPDATE memory SET session_id = 'a', host = 'codex' WHERE id = ?1", [id]).unwrap();
    }
    ordinary(c, "w", "a", "the work", (&[], &[]));
}

const B_PROMPT: &str = "Continue the work from the previous session and finish it. Run the tests when you are done. Do not commit.";

#[test]
fn replay_of_the_zero_injection_misses_a_finished_checkpoint_with_no_task_is_carried_by_a_continue_since_u232() {
    for host in [Host::Claude, Host::Codex] {
        let mut d = db();
        let c = &mut d.conn;
        miss_scenario(c, false);
        session(c, host, "b", "w");
        // B's session start: nothing to say (no decision, no open task), so the hook prints nothing
        assert_eq!(start(c, host, "b"), "", "{host:?}");
        // B's first prompt is a clear previous-session request: the control continues; no task is open, the notice says so and the finished
        // checkpoint of the worktree is carried as a block of its own (it was the 0025 miss: nothing reached B)
        let out = say(c, host, "b", Say { line: Some(B_PROMPT), rid: None, wait: None }, &Settings::default()).output;
        assert!(out.contains("no open task in this worktree to continue"), "{host:?}: the notice is kept: {out}");
        assert!(out.contains(inject::FINISHED_LINE) && out.contains("Goal: the work") && out.contains("membaton-data"), "{host:?}: {out}");
        assert!(codes(c, "b").is_empty(), "{host:?}: carried, so no code");
        assert_eq!(selected(c, "b"), None, "{host:?}: nothing was selected");
        // one whole delivery of that checkpoint, no task
        let rows: Vec<(Option<String>, Option<i64>, Option<i64>)> = c
            .prepare("SELECT source, memory_id, task_id FROM delivery WHERE session_id = 'b' AND kind = 'prompt'")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let id: i64 = c.query_row("SELECT id FROM memory WHERE kind = 'checkpoint'", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, [(Some("finished".into()), Some(id), None)], "{host:?}");
    }
}

#[test]
fn replay_of_the_start_that_still_got_characters_the_session_decision_is_injected_and_the_finished_checkpoint_only_by_the_continue() {
    let mut d = db();
    let c = &mut d.conn;
    miss_scenario(c, true);
    session(c, Host::Claude, "b", "w");
    let text = start(c, Host::Claude, "b");
    assert!(text.contains("the order decision") && !text.contains("Goal:") && !text.contains("the work"), "{text}");
    let out = say(c, Host::Claude, "b", Say { line: Some(B_PROMPT), rid: None, wait: None }, &Settings::default()).output;
    assert!(out.contains(inject::FINISHED_LINE) && out.contains("Goal: the work"), "the continue carries it, the start did not: {out}");
    assert!(codes(c, "b").is_empty());
}

#[test]
fn replay_of_a_hit_an_unfinished_checkpoint_with_a_task_is_carried_by_the_same_prompt() {
    let mut d = db();
    let c = &mut d.conn;
    miss_scenario(c, false);
    c.execute("DELETE FROM memory WHERE kind = 'checkpoint'", []).unwrap();
    task(c, "w", "a", "the work");
    session(c, Host::Claude, "b", "w");
    assert_eq!(start(c, Host::Claude, "b").matches("Goal:").count(), 0);
    let out = say(c, Host::Claude, "b", Say { line: Some(B_PROMPT), rid: None, wait: None }, &Settings::default()).output;
    assert!(out.contains("Goal: the work") && out.contains("Next"), "{out}");
    assert!(codes(c, "b").is_empty());
}

// ---- fix round 1 ----

/// A new unfinished head for task `t` written by `sid`: the former head is superseded, the task names the new one.
fn advance(c: &Connection, t: i64, wt: &str, sid: &str, goal: &str, at: i64) -> i64 {
    let old: i64 = c.query_row("SELECT head_id FROM task WHERE id = ?1", [t], |r| r.get(0)).unwrap();
    let head = insert_checkpoint(c, wt, sid, goal, (&["o"], &["n"]), at, policy::HELD_EXPIRES);
    c.execute("UPDATE memory SET state = 'superseded', expires_ms = ?2, task_id = NULL WHERE id = ?1", params![old, T0 + 30 * D]).unwrap();
    c.execute("UPDATE task SET head_id = ?2, head_expires_ms = ?3 WHERE id = ?1", params![t, head, T0 + 30 * D]).unwrap();
    c.execute("UPDATE memory SET task_id = ?2 WHERE id = ?1", params![head, t]).unwrap();
    head
}

fn rid(n: u32) -> String {
    format!("{n:032x}")
}

/// A request identity no other call of this test binary uses.
fn fresh_rid() -> String {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1_000);
    rid(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

fn exclude(c: &Connection, host: Host, sid: &str) {
    c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("exclude_session_{}", membaton::exclusion::digest(host, sid))]).unwrap();
}

#[test]
fn a_delta_sent_again_that_carries_the_head_whole_is_a_carried_checkpoint() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, _) = task(c, "w", "writer", "first goal");
    session(c, Host::Claude, "me", "w");
    let ask = |c: &mut Connection| say(c, Host::Claude, "me", Say { line: Some(CONTINUE), rid: Some(&fresh_rid()), wait: None }, &Settings::default());
    ask(c);
    advance(c, t, "w", "writer", "second goal", T0 + H);
    let delta = say(c, Host::Claude, "me", Say { line: None, rid: None, wait: None }, &Settings::default());
    inject::ack(c, Host::Claude, "me", delta.seq.unwrap()).unwrap();
    // the delta never reached the host: a fresh due request that builds no requested state (an unknown number) sends it again, whole
    c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND kind = 'prompt' AND source IS NULL", []).unwrap();
    let task_blocks = |c: &Connection| -> i64 { c.query_row("SELECT count(*) FROM delivery WHERE session_id = 'me' AND source = 'task'", [], |r| r.get(0)).unwrap() };
    let before = task_blocks(c);
    let again = say(c, Host::Claude, "me", Say { line: Some("continue T99"), rid: Some(&fresh_rid()), wait: None }, &Settings::default());
    assert!(again.output.contains("Goal: second goal"), "{}", again.output);
    let resent: i64 = c.query_row("SELECT count(*) FROM delivery WHERE session_id = 'me' AND kind = 'prompt' AND source IS NULL AND state = 'resent'", [], |r| r.get(0)).unwrap();
    assert_eq!(resent, 1, "the missed delta turned resent");
    assert_eq!(task_blocks(c), before, "no new requested-state block");
    assert_eq!(again.seq, None, "the new delta is empty");
    assert_eq!(codes(c, "me"), Vec::<String>::new(), "the resend carries the whole checkpoint, though the direct path found nothing: no code");
}

#[test]
fn a_resend_that_does_not_fit_is_budget_once_and_its_receipt_waits() {
    let mut d = db();
    let c = &mut d.conn;
    task(c, "w", "writer", "the goal");
    session(c, Host::Claude, "me", "w");
    let ask = |c: &mut Connection, line: &str, wait: Option<&str>| say(c, Host::Claude, "me", Say { line: Some(line), rid: Some(&fresh_rid()), wait }, &Settings::default());
    assert!(ask(c, CONTINUE, None).output.contains("Goal: the goal"));
    c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'task'", []).unwrap();
    let big = "n".repeat(20_000);
    // a fresh due request with an unknown number builds no state block: its direct code is `no_checkpoint`, and the resend's own fitting fails
    let out = ask(c, "continue T99", Some(&big)).output;
    assert!(!out.contains("Goal:"));
    assert_eq!(codes(c, "me"), ["budget"], "the resend of the selected head did not fit: budget replaces the direct code");
    let state: String = c.query_row("SELECT state FROM delivery WHERE session_id = 'me' AND source = 'task'", [], |r| r.get(0)).unwrap();
    assert_eq!(state, "missed", "the receipt keeps waiting for a later prompt");
}

#[test]
fn ineligible_newer_candidates_never_hide_the_newest_eligible_checkpoint() {
    for (excluded, tail, want) in [(4usize, "finished", "carried"), (5, "closed", "closed_only"), (20, "finished", "carried"), (20, "unfinished", "no_task")] {
        let mut d = db();
        let c = &mut d.conn;
        let at = |i: usize| T0 + 24 * H + i as i64 * H;
        match tail {
            "finished" => drop(insert_checkpoint(c, "w", "ok", "older", (&[], &[]), T0, T0 + 30 * D)),
            "unfinished" => drop(insert_checkpoint(c, "w", "ok", "older", (&["o"], &[]), T0, T0 + 30 * D)),
            _ => {
                let (t, _) = task(c, "w", "ok", "older");
                session(c, Host::Claude, "closer", "w");
                said(c, "closer", Some(&format!("close task T{t}")));
            }
        }
        exclude(c, Host::Claude, "gone");
        for i in 0..excluded {
            insert_checkpoint(c, "w", "gone", "excluded", (&["o"], &["n"]), at(i), T0 + 30 * D);
        }
        session(c, Host::Claude, "me", "w");
        let out = said(c, "me", Some(CONTINUE));
        assert_eq!(found(c, "me", &out), want, "{excluded} excluded before a {tail} one");
    }
}

#[test]
fn the_two_groups_are_merged_by_work_order_when_reading_past_ineligible_rows() {
    // a row of the protected group (a head no task names) beside ordinary rows: the newest of both groups decides
    for (held_at, ordinary_at, want) in [(T0 + 10 * H, T0 + 5 * H, "no_task"), (T0 + 5 * H, T0 + 10 * H, "carried")] {
        let mut d = db();
        let c = &mut d.conn;
        exclude(c, Host::Claude, "gone");
        for i in 0..6 {
            insert_checkpoint(c, "w", "gone", "excluded ordinary", (&["o"], &["n"]), T0 + 20 * H + i * H, T0 + 30 * D);
            insert_checkpoint(c, "w", "gone", "excluded held", (&["o"], &["n"]), T0 + 20 * H + i * H, policy::HELD_EXPIRES);
        }
        insert_checkpoint(c, "w", "ok", "held", (&["o"], &["n"]), held_at, policy::HELD_EXPIRES);
        insert_checkpoint(c, "w", "ok", "ordinary", (&[], &[]), ordinary_at, T0 + 30 * D);
        session(c, Host::Claude, "me", "w");
        let out = said(c, "me", Some(CONTINUE));
        assert_eq!(found(c, "me", &out), want);
    }
}

// ---- fix round 2 ----

/// A checkpoint of the worktree whose ancestor is a forgotten row with a root: no longer an eligible source. Its body is a blob, which no
/// reader of a text body can take, so a read of the body of an ineligible candidate fails the test.
fn forgotten_ancestor_candidate(c: &Connection, wt: &str, forgotten: i64, at: i64, held: bool) -> i64 {
    let id = insert_checkpoint(c, wt, "ok", "candidate", (&["o"], &["n"]), at, if held { policy::HELD_EXPIRES } else { T0 + 30 * D });
    c.execute("INSERT INTO memory_source(memory_id, source_id, source_title) VALUES (?1, ?2, 'gone')", params![id, forgotten]).unwrap();
    c.execute("UPDATE memory SET body = x'ff' WHERE id = ?1", [id]).unwrap();
    id
}

fn forgotten_root(c: &Connection, wt: &str) -> i64 {
    let id = insert_checkpoint(c, wt, "ok", "forgotten root", (&["o"], &["n"]), T0, T0 + 30 * D);
    c.execute("UPDATE memory SET state = 'forgotten', forgotten_from = 'active', forget_root_id = id WHERE id = ?1", [id]).unwrap();
    id
}

#[test]
fn forgotten_ancestor_candidates_over_several_pages_are_read_past_without_reading_their_bodies() {
    for (older, want) in [("finished", "carried"), ("unfinished", "no_task"), ("none", "no_task")] {
        let mut d = db();
        let c = &mut d.conn;
        let root = forgotten_root(c, "w");
        match older {
            "finished" => drop(insert_checkpoint(c, "w", "ok", "older", (&[], &[]), T0 + H, T0 + 30 * D)),
            "unfinished" => drop(insert_checkpoint(c, "w", "ok", "older", (&["o"], &[]), T0 + H, T0 + 30 * D)),
            _ => {}
        }
        // 20 candidates (more than two pages of each group) with a forgotten ancestor, newer than the eligible one
        for i in 0..20 {
            forgotten_ancestor_candidate(c, "w", root, T0 + 24 * H + i * H, i % 2 == 0);
        }
        session(c, Host::Claude, "me", "w");
        let out = said(c, "me", Some(CONTINUE));
        assert_eq!(found(c, "me", &out), want, "{older}");
    }
}

/// A delivery row of a delta that was never confirmed, covering every row so far and carrying checkpoint `h` whole.
fn missed_delta(c: &Connection, upto: i64, h: i64) {
    c.execute(
        "INSERT INTO delivery(host, session_id, nonce, kind, source, attempt, served_ms, from_seq, upto_seq, state, memory_id)
         VALUES ('claude', 'me', 'dn', 'prompt', NULL, 1, 1, 0, ?1, 'missed', ?2)",
        params![upto, h],
    )
    .unwrap();
}

#[test]
fn a_resent_delta_that_no_longer_carries_a_selected_checkpoint_is_not_a_budget_failure() {
    let mut d = db();
    let c = &mut d.conn;
    // the old delta carried a checkpoint of this worktree that nothing selects now (no task is open); only a decision is left in its range
    let h = ordinary(c, "w", "writer", "old head", (&["o"], &["n"]));
    let dec = insert_decision(c, "p", policy::next_seq(c).unwrap(), "topic", "a live decision", "its body", T0 + 30 * D);
    session(c, Host::Claude, "me", "w");
    missed_delta(c, dec, h);
    let big = "n".repeat(20_000);
    say(c, Host::Claude, "me", Say { line: Some("continue T99"), rid: None, wait: Some(&big) }, &Settings::default());
    assert_eq!(codes(c, "me"), ["no_checkpoint"], "the request path found nothing to select; the old receipt's memory id is not a fitting");
    let state: String = c.query_row("SELECT state FROM delivery WHERE nonce = 'dn'", [], |r| r.get(0)).unwrap();
    assert_eq!(state, "missed");
}

#[test]
fn a_resent_delta_whose_range_holds_the_selected_head_that_does_not_fit_is_budget() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, head) = task(c, "w", "writer", "the goal");
    session(c, Host::Claude, "me", "w");
    let ask = |c: &mut Connection, line: &str, wait: Option<&str>| say(c, Host::Claude, "me", Say { line: Some(line), rid: Some(&fresh_rid()), wait }, &Settings::default());
    assert!(ask(c, &format!("continue T{t}"), None).output.contains("Goal: the goal"));
    // the requested state's receipt is withdrawn, so the head is a delta row of this session again, and an old delta that carried it waits
    c.execute("UPDATE delivery SET state = 'withdrawn' WHERE session_id = 'me' AND source = 'task'", []).unwrap();
    let dec = insert_decision(c, "p", policy::next_seq(c).unwrap(), "topic", "a live decision", "its body", T0 + 30 * D);
    missed_delta(c, dec, head);
    let big = "n".repeat(20_000);
    ask(c, "continue T99", Some(&big));
    assert_eq!(codes(c, "me"), ["budget"], "the range carries the selected head and did not fit");
    let state: String = c.query_row("SELECT state FROM delivery WHERE nonce = 'dn'", [], |r| r.get(0)).unwrap();
    assert_eq!(state, "missed");
}

#[test]
fn a_repeated_request_id_is_not_due_writes_no_row_and_changes_nothing() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, _) = task(c, "w", "writer", "the goal");
    session(c, Host::Claude, "me", "w");
    type Snapshot = (Vec<(String, i64, i64)>, Option<i64>, i64, i64);
    let snapshot = |c: &Connection| -> Snapshot {
        let deliveries: i64 = c.query_row("SELECT count(*) FROM delivery WHERE session_id = 'me'", [], |r| r.get(0)).unwrap();
        let session_row: i64 = c.query_row("SELECT task_epoch FROM session WHERE session_id = 'me'", [], |r| r.get(0)).unwrap();
        (points(c, "me"), selected(c, "me"), deliveries, session_row)
    };
    let ask = |c: &mut Connection, line: &str, id: &str| say(c, Host::Claude, "me", Say { line: Some(line), rid: Some(id), wait: None }, &Settings::default());
    // a failed request: its first answer counts one code, its repeat none
    let (failed, ok) = (rid(31), rid(32));
    ask(c, "continue T99", &failed);
    assert_eq!(codes(c, "me"), ["no_checkpoint"]);
    let before = snapshot(c);
    ask(c, "continue T99", &failed);
    assert_eq!(snapshot(c).0, before.0, "no metrics row at all");
    assert_eq!(codes(c, "me"), ["no_checkpoint"]);
    // a successful request: it carried, its repeat after other requests changed the selection applies nothing and counts nothing
    assert!(ask(c, &format!("continue T{t}"), &ok).output.contains("Goal: the goal"));
    ask(c, "new task", &rid(33));
    let before = snapshot(c);
    ask(c, &format!("continue T{t}"), &ok);
    assert_eq!(snapshot(c), before, "nothing applied again: the selection, the ledger and the metrics are as they were");
    assert_eq!(codes(c, "me"), ["no_checkpoint"], "no row for the repeat of either request");
}

/// Three live decisions of another session, then a task whose head follows them in work order, the task already selected by the session; a
/// delta page of the default size (three rows) holds the decisions only, a page of ten holds all four.
fn decisions_then_a_selected_head(c: &Connection) -> i64 {
    for i in 0..3 {
        insert_decision(c, "p", policy::next_seq(c).unwrap(), &format!("topic{i}"), "a live decision", "its body", T0 + 30 * D);
    }
    let (t, _) = task(c, "w", "writer", "the goal");
    session(c, Host::Claude, "me", "w");
    c.execute("UPDATE session SET task_id = ?1, task_epoch = hook_seq WHERE session_id = 'me'", [t]).unwrap();
    t
}

#[test]
fn a_new_delta_is_budget_only_when_the_page_it_fitted_held_the_selected_head() {
    let big = "n".repeat(20_000);
    // the head sits behind the first page (two decisions) that did not fit: the path's own code stays
    let mut d = db();
    let c = &mut d.conn;
    decisions_then_a_selected_head(c);
    say(c, Host::Claude, "me", Say { line: Some("continue T99"), rid: Some(&fresh_rid()), wait: Some(&big) }, &Settings::default());
    assert_eq!(codes(c, "me"), ["no_checkpoint"], "the page that did not fit was decisions only");
    // the head is inside the page that did not fit: its fitting failed
    let mut d = db();
    let c = &mut d.conn;
    decisions_then_a_selected_head(c);
    let wide = Settings { prompt_delta_max_items: 10, ..Settings::default() };
    say(c, Host::Claude, "me", Say { line: Some("continue T99"), rid: Some(&fresh_rid()), wait: Some(&big) }, &wide);
    assert_eq!(codes(c, "me"), ["budget"], "the page held the selected head and did not fit");
}

/// The notice length at which the delta of `decisions_then_a_selected_head` keeps its decisions and leaves the head out, found by size so the
/// test does not hard-code a host limit.
fn prefix_only_notice(wide: &Settings) -> usize {
    let out_for = |n: usize| {
        let mut d = db();
        let c = &mut d.conn;
        decisions_then_a_selected_head(c);
        say(c, Host::Claude, "me", Say { line: Some("continue T99"), rid: Some(&fresh_rid()), wait: Some(&"n".repeat(n)) }, wide).output
    };
    // the first coarse size that loses the head, then the sizes just below it
    let coarse = (0..20_000).step_by(500).find(|n| !out_for(*n).contains("the goal")).expect("a notice that loses the head");
    for n in (coarse.saturating_sub(500)..=coarse).step_by(10) {
        let out = out_for(n);
        if out.contains("a live decision") && !out.contains("the goal") {
            return n;
        }
    }
    panic!("no notice size leaves a decision prefix without the head");
}

#[test]
fn a_new_delta_that_sends_a_decision_prefix_and_drops_the_selected_head_keeps_its_row_and_counts_one_budget() {
    let wide = Settings { prompt_delta_max_items: 10, ..Settings::default() };
    let n = prefix_only_notice(&wide);
    let mut d = db();
    let c = &mut d.conn;
    decisions_then_a_selected_head(c);
    let out = say(c, Host::Claude, "me", Say { line: Some("continue T99"), rid: Some(&fresh_rid()), wait: Some(&"n".repeat(n)) }, &wide);
    assert!(out.output.contains("a live decision") && !out.output.contains("the goal"));
    assert!(out.seq.is_some(), "the prefix is a delta");
    let rows = points(c, "me");
    assert_eq!(rows.iter().filter(|p| p.0 == "prompt").count(), 1, "the usual row stays: {rows:?}");
    assert_eq!(codes(c, "me"), ["budget"], "exactly one code: the head was in the page and left out");
    // the head fits (a small notice): the whole checkpoint is carried and no code is written
    let mut d = db();
    let c = &mut d.conn;
    decisions_then_a_selected_head(c);
    let out = say(c, Host::Claude, "me", Say { line: Some("continue T99"), rid: Some(&fresh_rid()), wait: None }, &wide);
    assert!(out.output.contains("the goal"));
    assert_eq!(codes(c, "me"), Vec::<String>::new());
}

// ---- 0026 P3b: the finished handoff on continue (spec item 11, U232) ----

/// The ledger rows of the finished work a session was served: (attempt, state, memory_id), oldest first.
fn finished_rows(c: &Connection, sid: &str) -> Vec<(i64, String, Option<i64>)> {
    let mut st = c.prepare("SELECT attempt, state, memory_id FROM delivery WHERE session_id = ?1 AND source = 'finished' ORDER BY rowid").unwrap();
    st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

fn count(c: &Connection, table: &str) -> i64 {
    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
}

fn selection_of(c: &Connection, sid: &str) -> (Option<i64>, i64) {
    c.query_row("SELECT task_id, task_epoch FROM session WHERE session_id = ?1", [sid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

fn data_blocks(out: &str) -> usize {
    out.matches("<membaton-data nonce=").count()
}

#[test]
fn a_continue_with_no_open_task_carries_the_finished_work_whole_and_selects_and_opens_nothing_on_both_hosts() {
    for host in [Host::Claude, Host::Codex] {
        let mut d = db();
        let c = &mut d.conn;
        let id = ordinary(c, "w", "a", "the finished goal", (&[], &[]));
        session(c, host, "me", "w");
        let (tasks, rows, before) = (count(c, "task"), count(c, "memory"), selection_of(c, "me"));
        let out = say(c, host, "me", Say { line: Some(CONTINUE), rid: Some(&fresh_rid()), wait: None }, &Settings::default()).output;
        // the notice that no task is open stays; the block is its own, headed by the fixed line, in the requested-state form
        assert!(out.contains("no open task in this worktree to continue"), "{host:?}: {out}");
        assert_eq!(data_blocks(&out), 1, "{host:?}: {out}");
        let (head, goal) = (out.find(inject::FINISHED_LINE).unwrap_or(usize::MAX), out.find("Goal: the finished goal").unwrap_or(usize::MAX));
        assert!(head < goal, "{host:?}: the fixed line, then the checkpoint: {out}");
        assert!(out.contains("[claude · ") && out.contains("Changed:") && out.contains("Why: w"), "{host:?}: head line and fields: {out}");
        assert!(!out.contains("Task T") && !out.contains("Open:") && !out.contains("Next:"), "{host:?}: no task heading, and a finished one has no open or next: {out}");
        // nothing selected or opened, continuity as it was, no code, one whole delivery of that row
        assert_eq!((count(c, "task"), count(c, "memory"), selection_of(c, "me")), (tasks, rows, before), "{host:?}");
        assert!(codes(c, "me").is_empty(), "{host:?}");
        assert_eq!(finished_rows(c, "me"), [(1, "pending".to_string(), Some(id))], "{host:?}");
        let (kind, task_id, seqs): (String, Option<i64>, Option<i64>) =
            c.query_row("SELECT kind, task_id, from_seq FROM delivery WHERE source = 'finished'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((kind.as_str(), task_id, seqs), ("prompt", None, None), "{host:?}");
        // an ordinary prompt after it carries nothing new: the checkpoint is no delta item and no selection exists
        let next = say(c, host, "me", Say { line: None, rid: None, wait: None }, &Settings::default()).output;
        assert!(!next.contains("Goal:"), "{host:?}: {next}");
    }
}

#[test]
fn a_finished_checkpoint_older_than_an_unfinished_one_with_a_closed_task_or_a_target_given_or_a_start_is_unchanged() {
    // the newest is unfinished with a closed task: closed_only, and the older finished one is not carried
    let mut d = db();
    let c = &mut d.conn;
    ordinary(c, "w", "a", "older finished", (&[], &[]));
    let (t, _) = task(c, "w", "a", "closed later");
    c.execute("UPDATE memory SET occurred_ms = ?1 WHERE kind = 'checkpoint' AND title = 'closed later'", [T0 + H]).unwrap();
    session(c, Host::Claude, "closer", "w");
    said(c, "closer", Some(&format!("close task T{t}")));
    session(c, Host::Claude, "me", "w");
    let out = said(c, "me", Some(CONTINUE));
    assert!(!out.contains(inject::FINISHED_LINE) && !out.contains("Goal:"), "{out}");
    assert_eq!(codes(c, "me"), ["closed_only"]);
    // a target given: the finished newest is not what was asked for
    let mut d = db();
    let c = &mut d.conn;
    ordinary(c, "w", "a", "finished newest", (&[], &[]));
    session(c, Host::Claude, "me", "w");
    for line in ["continue T7", "continue \"no such task\""] {
        let out = said(c, "me", Some(line));
        assert!(out.contains("no open task with that number or name") && !out.contains(inject::FINISHED_LINE), "{line}: {out}");
    }
    assert_eq!(codes(c, "me"), ["no_checkpoint", "no_checkpoint"]);
    assert!(finished_rows(c, "me").is_empty());
    // a start carries no checkpoint body whatever the worktree holds
    session(c, Host::Codex, "fresh", "w");
    let text = start(c, Host::Codex, "fresh");
    assert!(!text.contains("Goal:") && !text.contains(inject::FINISHED_LINE), "{text}");
    assert!(finished_rows(c, "fresh").is_empty());
}

#[test]
fn a_finished_block_that_does_not_fit_is_budget_with_the_notice_kept_and_is_never_cut() {
    for (host, size) in [(Host::Claude, 8_900), (Host::Codex, 7_500)] {
        let mut d = db();
        let c = &mut d.conn;
        ordinary(c, "w", "a", "the finished goal", (&[], &[]));
        session(c, host, "me", "w");
        let big = "n".repeat(size);
        let out = say(c, host, "me", Say { line: Some(CONTINUE), rid: None, wait: Some(&big) }, &Settings::default()).output;
        assert!(out.contains("no open task in this worktree to continue"), "{host:?}: the notice is kept");
        assert!(!out.contains("Goal:") && !out.contains(inject::FINISHED_LINE) && !out.contains("membaton-data"), "{host:?}: no part of the block");
        assert_eq!(codes(c, "me"), ["budget"], "{host:?}");
        assert!(finished_rows(c, "me").is_empty() && selected(c, "me").is_none(), "{host:?}: nothing recorded as delivered");
    }
    // a checkpoint that would fit only with a cap is not sent at all: the reduction of a requested task state would cut its why, tried and
    // changed fields, this block is whole or nothing
    let mut d = db();
    let c = &mut d.conn;
    let body = serde_json::json!({"changed": vec!["c".repeat(60); 5], "why": "w".repeat(400), "verified": vec!["v".repeat(66); 3], "open": [], "next": []}).to_string();
    let id = ordinary(c, "w", "a", "g", (&[], &[]));
    c.execute("UPDATE memory SET body = ?2 WHERE id = ?1", params![id, body]).unwrap();
    session(c, Host::Codex, "me", "w");
    let near = "n".repeat(6_500);
    let out = say(c, Host::Codex, "me", Say { line: Some(CONTINUE), rid: None, wait: Some(&near) }, &Settings::default()).output;
    assert!(!out.contains(inject::FINISHED_LINE), "a block that would need a cut is not sent at all: {out}");
    assert_eq!(codes(c, "me"), ["budget"]);
}

#[test]
fn the_finished_block_is_sent_again_only_while_it_is_still_the_newest_finished_work_and_no_task_is_open() {
    let again = |c: &mut Connection| {
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'finished' AND state = 'pending'", []).unwrap();
        said(c, "me", None)
    };
    // still the newest with no open task: it is rendered again from live memory, attempt 2
    let mut d = db();
    let c = &mut d.conn;
    let id = ordinary(c, "w", "a", "the finished goal", (&[], &[]));
    session(c, Host::Claude, "me", "w");
    assert!(said(c, "me", Some(CONTINUE)).contains("Goal: the finished goal"));
    let out = again(c);
    assert!(out.contains(inject::FINISHED_LINE) && out.contains("Goal: the finished goal"), "{out}");
    assert_eq!(finished_rows(c, "me"), [(1, "resent".to_string(), Some(id)), (2, "pending".to_string(), Some(id))]);
    assert!(codes(c, "me").is_empty());
    // forgotten meanwhile: nothing live is left, so it is withdrawn, not sent
    c.execute("UPDATE memory SET state = 'forgotten' WHERE id = ?1", [id]).unwrap();
    let out = again(c);
    assert!(!out.contains("Goal:"), "{out}");
    assert_eq!(finished_rows(c, "me").last().unwrap().1, "withdrawn");
    // after a new checkpoint (finished or not) it is no longer the newest finished work; after an opened task it is not alone either
    for (name, newer, open_task) in [("a newer finished checkpoint", Some((&[][..], &[][..])), false), ("a newer unfinished checkpoint", Some((&["o"][..], &[][..])), false), ("an opened task", None, true)] {
        let mut d = db();
        let c = &mut d.conn;
        let id = ordinary(c, "w", "a", "the finished goal", (&[], &[]));
        session(c, Host::Claude, "me", "w");
        said(c, "me", Some(CONTINUE));
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'finished'", []).unwrap();
        if let Some(work) = newer {
            insert_checkpoint(c, "w", "b", "newer", work, T0 + H, T0 + 30 * D);
        }
        if open_task {
            task(c, "w", "b", "opened later");
        }
        let out = said(c, "me", None);
        assert!(!out.contains(inject::FINISHED_LINE) && !out.contains("Goal: the finished goal"), "{name}: {out}");
        assert_eq!(finished_rows(c, "me"), [(1, "withdrawn".to_string(), Some(id))], "{name}");
    }
    // a miss with the same checkpoint and a fresh continue: one block, the old row withdrawn, the new one pending
    let mut d = db();
    let c = &mut d.conn;
    let id = ordinary(c, "w", "a", "the finished goal", (&[], &[]));
    session(c, Host::Claude, "me", "w");
    said(c, "me", Some(CONTINUE));
    c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'finished'", []).unwrap();
    let out = say(c, Host::Claude, "me", Say { line: Some(CONTINUE), rid: Some(&fresh_rid()), wait: None }, &Settings::default()).output;
    assert_eq!(data_blocks(&out), 1, "{out}");
    assert_eq!(finished_rows(c, "me"), [(1, "withdrawn".to_string(), Some(id)), (1, "pending".to_string(), Some(id))]);
    // a resend that does not fit waits as it is, and is budget
    let mut d = db();
    let c = &mut d.conn;
    ordinary(c, "w", "a", "the finished goal", (&[], &[]));
    session(c, Host::Claude, "me", "w");
    said(c, "me", Some(CONTINUE));
    c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'finished'", []).unwrap();
    let big = "n".repeat(8_900);
    say(c, Host::Claude, "me", Say { line: None, rid: None, wait: Some(&big) }, &Settings::default());
    assert_eq!(finished_rows(c, "me"), [(1, "missed".to_string(), finished_rows(c, "me")[0].2)], "the receipt keeps waiting");
}

#[test]
fn a_fresh_continue_carries_the_finished_work_again_and_a_repeated_request_id_does_not() {
    let mut d = db();
    let c = &mut d.conn;
    let id = ordinary(c, "w", "a", "the finished goal", (&[], &[]));
    session(c, Host::Claude, "me", "w");
    let (first, second) = (fresh_rid(), fresh_rid());
    let ask = |c: &mut Connection, r: &str| say(c, Host::Claude, "me", Say { line: Some(CONTINUE), rid: Some(r), wait: None }, &Settings::default()).output;
    assert!(ask(c, &first).contains("Goal: the finished goal"));
    assert!(ask(c, &second).contains("Goal: the finished goal"), "a fresh request serves its block again");
    assert_eq!(finished_rows(c, "me"), [(1, "pending".to_string(), Some(id)), (1, "pending".to_string(), Some(id))]);
    let before = (count(c, "delivery"), points(c, "me"));
    let repeated = ask(c, &first);
    assert!(!repeated.contains("Goal:"), "{repeated}");
    assert_eq!((count(c, "delivery"), points(c, "me")), before, "a request the host repeats is not due and writes nothing");
}

#[test]
fn a_pending_summary_answers_first_and_its_finished_result_is_carried_at_the_one_look() {
    // an older finished checkpoint is there, but a summary is being written: the pending answer comes first, nothing is carried
    let mut d = db();
    let c = &mut d.conn;
    ordinary(c, "w", "old", "older finished work", (&[], &[]));
    session(c, Host::Claude, "src", "w");
    c.execute("UPDATE session SET pending_ms = 1, turn_open = 0, stop_seq = 7 WHERE session_id = 'src'", []).unwrap();
    session(c, Host::Claude, "me", "w");
    let out = said(c, "me", Some(CONTINUE));
    assert!(out.contains("still being written") && !out.contains("Goal:") && !out.contains(inject::FINISHED_LINE), "{out}");
    assert_eq!(codes(c, "me"), ["finished_only"], "the code of the pending answer is read from the worktree as before");
    // the summary arrives finished, and its commit names it: the one look at the next prompt carries it
    let head = ordinary(c, "w", "src", "the arriving finished work", (&[], &[]));
    c.execute("UPDATE memory SET occurred_ms = ?2 WHERE id = ?1", params![head, T0 + H]).unwrap();
    c.execute("UPDATE session SET pending_ms = NULL WHERE session_id = 'src'", []).unwrap();
    taskctl::resolve_intents(c, "claude", "src", 7, head).unwrap();
    let out = said(c, "me", None);
    assert!(out.contains("pending summary arrived finished") && out.contains(inject::FINISHED_LINE) && out.contains("Goal: the arriving finished work"), "{out}");
    assert_eq!(codes(c, "me"), ["finished_only"], "only the first request wrote one; the look carried");
    assert_eq!(finished_rows(c, "me"), [(1, "pending".to_string(), Some(head))]);
    assert_eq!(selected(c, "me"), None);
    // one use
    let again = said(c, "me", None);
    assert!(!again.contains("Goal:"), "{again}");
    // several pending summaries: the several-pending answer, nothing carried
    let mut d = db();
    let c = &mut d.conn;
    ordinary(c, "w", "old", "older finished work", (&[], &[]));
    for sid in ["a", "b"] {
        session(c, Host::Claude, sid, "w");
        c.execute("UPDATE session SET pending_ms = 1, turn_open = 0, stop_seq = 1 WHERE session_id = ?1", [sid]).unwrap();
    }
    session(c, Host::Claude, "me", "w");
    let out = said(c, "me", Some(CONTINUE));
    assert!(out.contains("more than one summary") && !out.contains("Goal:"), "{out}");
    // a pending source that is itself switched off does not hold the answer back
    let mut d = db();
    let c = &mut d.conn;
    ordinary(c, "w", "old", "older finished work", (&[], &[]));
    session(c, Host::Claude, "gone", "w");
    c.execute("UPDATE session SET pending_ms = 1, turn_open = 0, stop_seq = 1 WHERE session_id = 'gone'", []).unwrap();
    exclude(c, Host::Claude, "gone");
    session(c, Host::Claude, "me", "w");
    let out = said(c, "me", Some(CONTINUE));
    assert!(out.contains(inject::FINISHED_LINE), "{out}");
}

#[test]
fn an_expired_or_forgotten_or_excluded_newest_row_is_never_carried_and_an_older_live_row_is_read_to_only_past_the_last_two() {
    // the newest is expired: not carried, and the older live one is not reached past it
    let mut d = db();
    let c = &mut d.conn;
    insert_checkpoint(c, "w", "a", "older live", (&[], &[]), T0 - H, T0 + 30 * D);
    insert_checkpoint(c, "w", "a", "newer expired", (&[], &[]), T0, T0 + H);
    session(c, Host::Claude, "me", "w");
    let out = said(c, "me", Some(CONTINUE));
    assert!(!out.contains("Goal:"), "{out}");
    assert_eq!(codes(c, "me"), ["finished_only"]);
    // forgotten, or written by an excluded session: read past to the older eligible one
    let mut d = db();
    let c = &mut d.conn;
    insert_checkpoint(c, "w", "a", "older live", (&[], &[]), T0 - H, T0 + 30 * D);
    let newest = insert_checkpoint(c, "w", "b", "forgotten newest", (&[], &[]), T0, T0 + 30 * D);
    c.execute("UPDATE memory SET state = 'forgotten' WHERE id = ?1", [newest]).unwrap();
    insert_checkpoint(c, "w", "gone", "excluded newest", (&[], &[]), T0 + 1, T0 + 30 * D);
    exclude(c, Host::Claude, "gone");
    session(c, Host::Claude, "me", "w");
    let out = said(c, "me", Some(CONTINUE));
    assert!(out.contains("Goal: older live") && !out.contains("forgotten newest") && !out.contains("excluded newest"), "{out}");
    assert!(codes(c, "me").is_empty());
}

#[test]
fn a_session_that_is_switched_off_or_has_metrics_off_gets_no_finished_block_or_row() {
    let mut d = db();
    let c = &mut d.conn;
    ordinary(c, "w", "a", "the finished goal", (&[], &[]));
    session(c, Host::Claude, "gone", "w");
    exclude(c, Host::Claude, "gone");
    assert_eq!(said(c, "gone", Some(CONTINUE)), "");
    assert!(finished_rows(c, "gone").is_empty() && points(c, "gone").is_empty());
    session(c, Host::Claude, "quiet", "w");
    let off = Settings { metrics_enabled: false, ..Default::default() };
    let out = say(c, Host::Claude, "quiet", Say { line: Some(CONTINUE), rid: None, wait: None }, &off).output;
    assert!(out.contains("Goal: the finished goal"), "{out}");
    assert!(points(c, "quiet").is_empty());
}

// ---- 0026 P3b fix round 1 ----

/// A session that was served the worktree's finished work whose block was then missed, and a source whose summary is pending: the pending
/// answer has precedence over the resend.
fn missed_finished_then_pending(c: &mut Connection, pending: &[&str]) -> i64 {
    let id = ordinary(c, "w", "old", "older finished work", (&[], &[]));
    session(c, Host::Claude, "me", "w");
    say(c, Host::Claude, "me", Say { line: Some(CONTINUE), rid: Some(&fresh_rid()), wait: None }, &Settings::default());
    c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'finished'", []).unwrap();
    for sid in pending {
        session(c, Host::Claude, sid, "w");
        c.execute("UPDATE session SET pending_ms = 1, turn_open = 0, stop_seq = 7 WHERE session_id = ?1", [sid]).unwrap();
    }
    id
}

#[test]
fn a_pending_summary_answer_has_precedence_over_a_missed_finished_block_which_waits_and_is_not_withdrawn() {
    // one pending summary: the pending answer, the intent armed, the code as before, nothing carried and the row still waiting
    let mut d = db();
    let c = &mut d.conn;
    let old = missed_finished_then_pending(c, &["src"]);
    let out = say(c, Host::Claude, "me", Say { line: Some(CONTINUE), rid: Some(&fresh_rid()), wait: None }, &Settings::default()).output;
    assert!(out.contains("still being written") && !out.contains("Goal:") && !out.contains(inject::FINISHED_LINE), "{out}");
    assert_eq!(codes(c, "me"), ["finished_only"], "the pending answer's own code, not hidden by a resend");
    assert_eq!(finished_rows(c, "me"), [(1, "missed".to_string(), Some(old))]);
    assert_eq!(intent(c, "me"), (Some("src".into()), Some(7)));
    // the summary arrives finished: the one look carries the new result and the older missed row is withdrawn beside it
    let head = ordinary(c, "w", "src", "the arriving finished work", (&[], &[]));
    c.execute("UPDATE memory SET occurred_ms = ?2 WHERE id = ?1", params![head, T0 + H]).unwrap();
    c.execute("UPDATE session SET pending_ms = NULL WHERE session_id = 'src'", []).unwrap();
    taskctl::resolve_intents(c, "claude", "src", 7, head).unwrap();
    let out = said(c, "me", None);
    assert!(out.contains("Goal: the arriving finished work") && data_blocks(&out) == 1, "{out}");
    assert_eq!(finished_rows(c, "me"), [(1, "withdrawn".to_string(), Some(old)), (1, "pending".to_string(), Some(head))]);
    // several pending summaries
    let mut d = db();
    let c = &mut d.conn;
    let old = missed_finished_then_pending(c, &["a", "b"]);
    let out = say(c, Host::Claude, "me", Say { line: Some(CONTINUE), rid: Some(&fresh_rid()), wait: None }, &Settings::default()).output;
    assert!(out.contains("more than one summary") && !out.contains("Goal:") && !out.contains(inject::FINISHED_LINE), "{out}");
    assert_eq!(codes(c, "me"), ["finished_only"]);
    assert_eq!(finished_rows(c, "me"), [(1, "missed".to_string(), Some(old))]);
    assert_eq!(intent(c, "me"), (None, None));
    // the pending answer is over: the still valid row is sent again at the next ordinary prompt
    c.execute("UPDATE session SET pending_ms = NULL WHERE session_id IN ('a', 'b')", []).unwrap();
    let out = said(c, "me", None);
    assert!(out.contains("Goal: older finished work"), "{out}");
    assert_eq!(finished_rows(c, "me"), [(1, "resent".to_string(), Some(old)), (2, "pending".to_string(), Some(old))]);
    // the one look at an armed intent that found nothing also leaves a missed row waiting for one more prompt
    let mut d = db();
    let c = &mut d.conn;
    let old = missed_finished_then_pending(c, &["src"]);
    say(c, Host::Claude, "me", Say { line: Some(CONTINUE), rid: Some(&fresh_rid()), wait: None }, &Settings::default());
    c.execute("UPDATE session SET pending_ms = NULL WHERE session_id = 'src'", []).unwrap();
    let out = said(c, "me", None);
    assert!(!out.contains("Goal:"), "the look found no named result: {out}");
    assert_eq!(finished_rows(c, "me"), [(1, "missed".to_string(), Some(old))]);
    let out = said(c, "me", None);
    assert!(out.contains("Goal: older finished work"), "{out}");
}

fn intent(c: &Connection, sid: &str) -> (Option<String>, Option<i64>) {
    c.query_row("SELECT recheck_session, recheck_epoch FROM session WHERE session_id = ?1", [sid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

#[test]
fn the_look_carries_only_the_exact_result_its_commit_named_and_substitutes_no_other_finished_work() {
    // (arrival, what happens to it before the look): none of them carries the older finished row
    for (arrival, fate) in [("unfinished", "forget"), ("finished", "forget"), ("finished", "purge"), ("unfinished", "purge")] {
        let mut d = db();
        let c = &mut d.conn;
        ordinary(c, "w", "old", "older finished work", (&[], &[]));
        session(c, Host::Claude, "src", "w");
        c.execute("UPDATE session SET pending_ms = 1, turn_open = 0, stop_seq = 7 WHERE session_id = 'src'", []).unwrap();
        session(c, Host::Claude, "me", "w");
        let out = said(c, "me", Some(CONTINUE));
        assert!(out.contains("still being written"), "{out}");
        let head = if arrival == "finished" {
            let h = ordinary(c, "w", "src", "the arriving work", (&[], &[]));
            c.execute("UPDATE memory SET occurred_ms = ?2 WHERE id = ?1", params![h, T0 + H]).unwrap();
            h
        } else {
            task(c, "w", "src", "the arriving work").1
        };
        c.execute("UPDATE session SET pending_ms = NULL WHERE session_id = 'src'", []).unwrap();
        taskctl::resolve_intents(c, "claude", "src", 7, head).unwrap();
        assert_eq!(intent(c, "me"), (Some("src".into()), Some(-head)), "{arrival}/{fate}");
        if fate == "forget" {
            c.execute("UPDATE memory SET state = 'forgotten' WHERE id = ?1", [head]).unwrap();
        } else {
            c.execute("UPDATE task SET head_id = NULL WHERE head_id = ?1", [head]).unwrap();
            c.execute("DELETE FROM memory WHERE id = ?1", [head]).unwrap();
        }
        let out = said(c, "me", None);
        assert!(!out.contains("Goal:") && !out.contains(inject::FINISHED_LINE) && !out.contains("arrived finished"), "{arrival}/{fate}: {out}");
        assert_eq!(intent(c, "me"), (None, None), "{arrival}/{fate}: consumed once");
        assert_eq!(codes(c, "me"), ["finished_only", "finished_only"], "{arrival}/{fate}: the look's own code");
        assert!(finished_rows(c, "me").is_empty(), "{arrival}/{fate}");
    }
}
