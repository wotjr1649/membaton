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
        ("finished", 1, "finished_only"),
        ("unfinished with no task, a late ordinary row", 2, "no_task"),
        ("unfinished whose task was closed", 3, "closed_only"),
        ("a finished one newer than an unfinished one", 4, "finished_only"),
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
            _ => {}
        }
        // another worktree's rows never count, and a worktree that has only them has no checkpoint of its own
        task(c, "elsewhere", "a", "other worktree");
        session(c, Host::Claude, "me", "w");
        let out = said(c, "me", Some(CONTINUE));
        assert!(out.contains("no open task in this worktree to continue"), "{name}: {out}");
        assert_eq!(codes(c, "me"), [want], "{name}");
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
    said(c, "me", Some(CONTINUE));
    assert_eq!(codes(c, "me"), ["finished_only"], "the excluded session's row is not eligible");
    c.execute("DELETE FROM meta WHERE k LIKE 'exclude_session_%'", []).unwrap();
    c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("seg_{newer}")]).unwrap();
    session(c, Host::Claude, "me2", "w");
    said(c, "me2", Some(CONTINUE));
    assert_eq!(codes(c, "me2"), ["finished_only"], "a result kept apart is not eligible");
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
fn replay_of_the_zero_injection_misses_a_finished_checkpoint_with_no_task_is_never_injected_by_the_contract() {
    for host in [Host::Claude, Host::Codex] {
        let mut d = db();
        let c = &mut d.conn;
        miss_scenario(c, false);
        session(c, host, "b", "w");
        // B's session start: nothing to say (no decision, no open task), so the hook prints nothing
        assert_eq!(start(c, host, "b"), "", "{host:?}");
        // B's first prompt is a clear previous-session request: the control continues, and there is no open task to continue
        let out = say(c, host, "b", Say { line: Some(B_PROMPT), rid: None, wait: None }, &Settings::default()).output;
        assert!(out.contains("no open task in this worktree to continue") && !out.contains("additionalContext\":\""), "{host:?}: {out}");
        assert!(!out.contains("Goal:") && !out.contains("membaton-data"), "{host:?}: no checkpoint and no data block: {out}");
        assert_eq!(codes(c, "b"), ["finished_only"], "{host:?}");
        // the receipt ledger holds nothing: nothing was served as a block
        let blocks: i64 = c.query_row("SELECT count(*) FROM delivery WHERE session_id = 'b' AND state <> 'withdrawn' AND from_seq IS NOT NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(blocks, 0, "{host:?}");
    }
}

#[test]
fn replay_of_the_start_that_still_got_characters_the_session_decision_is_injected_and_the_finished_checkpoint_is_not() {
    let mut d = db();
    let c = &mut d.conn;
    miss_scenario(c, true);
    session(c, Host::Claude, "b", "w");
    let text = start(c, Host::Claude, "b");
    assert!(text.contains("the order decision") && !text.contains("Goal:") && !text.contains("the work"), "{text}");
    let out = say(c, Host::Claude, "b", Say { line: Some(B_PROMPT), rid: None, wait: None }, &Settings::default()).output;
    assert!(!out.contains("Goal:"), "{out}");
    assert_eq!(codes(c, "b"), ["finished_only"]);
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
    for (excluded, tail, want) in [(4usize, "finished", "finished_only"), (5, "closed", "closed_only"), (20, "finished", "finished_only"), (20, "unfinished", "no_task")] {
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
        said(c, "me", Some(CONTINUE));
        assert_eq!(codes(c, "me"), [want], "{excluded} excluded before a {tail} one");
    }
}

#[test]
fn the_two_groups_are_merged_by_work_order_when_reading_past_ineligible_rows() {
    // a row of the protected group (a head no task names) beside ordinary rows: the newest of both groups decides
    for (held_at, ordinary_at, want) in [(T0 + 10 * H, T0 + 5 * H, "no_task"), (T0 + 5 * H, T0 + 10 * H, "finished_only")] {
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
        said(c, "me", Some(CONTINUE));
        assert_eq!(codes(c, "me"), [want]);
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
    for (older, want) in [("finished", "finished_only"), ("unfinished", "no_task"), ("none", "no_task")] {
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
        said(c, "me", Some(CONTINUE));
        assert_eq!(codes(c, "me"), [want], "{older}");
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
