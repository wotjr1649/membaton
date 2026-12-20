//! 0017 P8d2: task controls, selective delivery, the start index and the pending-handoff recheck, at the library level on synthetic data.
use crate::common;
use common::*;
use membaton::control;
use membaton::inject::{self, Ask, StartCtx};
use membaton::policy;
use membaton::scope::{self, Host, Session};
use membaton::settings::Settings;
use membaton::taskctl;
use rusqlite::{Connection, params};

fn session(c: &Connection, sid: &str, wt: &str) -> Session {
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq)
         VALUES ('claude', ?1, ?2, 'p', 'x', 0, 0, 0, 0)",
        params![sid, wt],
    )
    .unwrap();
    reload(c, sid)
}

fn reload(c: &Connection, sid: &str) -> Session {
    scope::load_session(c, Host::Claude, sid).unwrap().unwrap()
}

/// An open task: an unfinished checkpoint of `sid` holding the protected position, and its task. Returns (task, head).
fn task(c: &Connection, wt: &str, sid: &str, goal: &str, name: Option<&str>) -> (i64, i64) {
    let seq = policy::next_seq(c).unwrap();
    let body = r#"{"changed":[],"why":"","verified":[],"open":["o"],"next":["n"]}"#;
    let (norm, fts) = membaton::search::index_row(goal, "");
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id,
           branch, head_sha, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, 'p', ?2, 'checkpoint', ?3, ?4, ?5, ?6, 'agent', 1, ?7, 'claude', ?8, 'main', ?9, ?7, ?7, ?7, ?10)",
        params![seq, wt, goal, body, norm, fts, T0, sid, sha('a'), policy::HELD_EXPIRES],
    )
    .unwrap();
    let head = c.last_insert_rowid();
    c.execute("INSERT INTO task(name, created_ms, head_id, head_expires_ms) VALUES (?1, ?2, ?3, ?4)", params![name, T0, head, T0 + 30 * D]).unwrap();
    let t = c.last_insert_rowid();
    c.execute("UPDATE memory SET task_id = ?2 WHERE id = ?1", params![head, t]).unwrap();
    (t, head)
}

fn say(c: &mut Connection, ses: &Session, line: Option<&str>, rid: Option<&str>) -> inject::Answer {
    let s = Settings::default();
    let cx = inject::PromptCtx { session: ses, settings: &s, git: None, record: Default::default() };
    let ctl = line.and_then(control::parse);
    inject::prompt_answer_with(c, &cx, T0 + D, None, &Ask { ctl: ctl.as_ref(), rid, sub: false, ..Default::default() }).unwrap()
}

fn said(c: &mut Connection, sid: &str, line: &str) -> String {
    let ses = reload(c, sid);
    say(c, &ses, Some(line), None).output
}

/// (source, attempt, state, memory_id, task_id) of the session's delivery rows, oldest first.
type Row5 = (Option<String>, i64, String, Option<i64>, Option<i64>);

fn ledger(c: &Connection, sid: &str) -> Vec<Row5> {
    let mut st = c.prepare("SELECT source, attempt, state, memory_id, task_id FROM delivery WHERE session_id = ?1 ORDER BY rowid").unwrap();
    st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap().map(Result::unwrap).collect()
}

fn selected(c: &Connection, sid: &str) -> Option<i64> {
    c.query_row("SELECT task_id FROM session WHERE session_id = ?1", [sid], |r| r.get(0)).unwrap()
}

fn rid(n: u32) -> String {
    format!("{n:032x}")
}

// ---- resume, choice and selection ----

#[test]
fn a_generic_resume_with_one_open_task_selects_it_and_sends_its_state_whole_and_again_when_asked_again() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, head) = task(c, "w", "writer", "finish the parser", None);
    session(c, "me", "w");
    let out = said(c, "me", "이어서");
    assert!(out.contains(&format!("task T{t} is selected")) && out.contains("Task T") && out.contains("Goal: finish the parser"), "{out}");
    assert_eq!(selected(c, "me"), Some(t));
    assert_eq!(ledger(c, "me"), vec![(Some("task".into()), 1, "pending".into(), Some(head), Some(t))]);
    // an explicit re-request is always answered, with a block of its own
    let again = said(c, "me", "continue");
    assert!(again.contains("Goal: finish the parser"), "{again}");
    assert_eq!(ledger(c, "me").len(), 2);
}

#[test]
fn the_plural_previous_memories_request_continues_the_same_related_task_asks_once_and_never_widens() {
    for line in ["이전 기억들을 읽고 진행", "이전 기억들을 읽고 진행해줘", "read previous memories and continue"] {
        // one open task of the worktree is selected and sent whole; another worktree's task is never touched
        let mut d = db();
        let c = &mut d.conn;
        let (t, head) = task(c, "w", "writer", "finish the parser", None);
        task(c, "other", "writer", "a task of another worktree", None);
        session(c, "me", "w");
        let out = said(c, "me", line);
        assert!(out.contains(&format!("task T{t} is selected")) && out.contains("Goal: finish the parser") && !out.contains("another worktree"), "{line}: {out}");
        assert_eq!(selected(c, "me"), Some(t), "{line}");
        assert_eq!(ledger(c, "me"), vec![(Some("task".into()), 1, "pending".into(), Some(head), Some(t))], "{line}");
        // equal candidates: one question with at most five choices, no body and no selection, never all tasks
        let mut d = db();
        let c = &mut d.conn;
        for i in 0..7 {
            task(c, "w", "writer", &format!("task number {i}"), None);
        }
        session(c, "me", "w");
        let out = said(c, "me", line);
        assert_eq!(out.matches("- T").count(), 5, "{line}: {out}");
        assert!(!out.contains("Goal:"), "{line}: a question carries no body: {out}");
        assert_eq!(selected(c, "me"), None, "{line}");
        assert_eq!(ledger(c, "me")[0].0.as_deref(), Some("choose"), "{line}");
    }
}

#[test]
fn several_open_tasks_ask_once_with_numbers_and_a_target_outside_the_page_still_works() {
    let mut d = db();
    let c = &mut d.conn;
    let ids: Vec<i64> = (0..7).map(|i| task(c, "w", "writer", &format!("task number {i}"), None).0).collect();
    session(c, "me", "w");
    let out = said(c, "me", "이어서");
    assert_eq!(out.matches("- T").count(), 5, "{out}");
    assert!(out.contains("2 more") && out.contains("list tasks"), "{out}");
    assert!(!out.contains("Goal:"), "a question carries no body: {out}");
    assert_eq!(selected(c, "me"), None);
    assert_eq!(ledger(c, "me")[0].0.as_deref(), Some("choose"));
    // the oldest task is not on the page: an explicit number still selects it
    let out = said(c, "me", &format!("continue T{}", ids[0]));
    assert!(out.contains("Goal: task number 0"), "{out}");
    assert_eq!(selected(c, "me"), Some(ids[0]));
}

#[test]
fn a_task_of_another_worktree_is_never_listed_selected_or_sent() {
    let mut d = db();
    let c = &mut d.conn;
    let (other, _) = task(c, "elsewhere", "writer", "secret elsewhere goal", None);
    session(c, "me", "w");
    let out = said(c, "me", &format!("continue T{other}"));
    assert!(out.contains("no open task") && !out.contains("secret elsewhere goal"), "{out}");
    assert_eq!(selected(c, "me"), None);
    let out = said(c, "me", "list tasks");
    assert!(!out.contains("secret elsewhere goal"), "{out}");
}

#[test]
fn new_work_selects_nothing_and_repeating_it_changes_nothing() {
    let mut d = db();
    let c = &mut d.conn;
    task(c, "w", "writer", "old work", None);
    session(c, "me", "w");
    let out = said(c, "me", "새 작업");
    assert!(out.contains("new work"), "{out}");
    let (sel, epoch): (i64, i64) = c.query_row("SELECT task_id, task_epoch FROM session WHERE session_id = 'me'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert!(sel < 0, "a reserved value that no task has");
    c.execute("UPDATE session SET hook_seq = 9 WHERE session_id = 'me'", []).unwrap();
    said(c, "me", "new task");
    let (sel2, epoch2): (i64, i64) = c.query_row("SELECT task_id, task_epoch FROM session WHERE session_id = 'me'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((sel2, epoch2), (sel, epoch), "no write since the boundary: the same state");
    assert!(ledger(c, "me").is_empty(), "nothing was sent");
}

// ---- names, pages and mutations ----

#[test]
fn a_literal_name_finds_its_task_among_more_than_five_hundred_and_a_second_match_beyond_the_page_is_seen() {
    let mut d = db();
    let c = &mut d.conn;
    let (oldest, _) = task(c, "w", "writer", "the one and only oldest", None);
    for i in 0..520 {
        task(c, "w", "writer", &format!("filler task {i}"), None);
    }
    session(c, "me", "w");
    let out = said(c, "me", "continue \"the one and only oldest\"");
    assert!(out.contains(&format!("task T{oldest} is selected")), "{out}");
    // the same name at the newest end too: the name no longer names one task
    let (dup, _) = task(c, "w", "writer", "THE one and  only oldest", None);
    let out = said(c, "me", "continue \"the one and only oldest\"");
    assert!(out.contains("more than one") && out.contains(&format!("T{dup}")) && out.contains(&format!("T{oldest}")), "{out}");
    assert!(!out.contains("filler task"), "only the matches are shown: {out}");
    assert_eq!(selected(c, "me"), Some(oldest), "nothing changed");
    // a question about that name is never asked again as a generic list
    assert_eq!(ledger(c, "me").last().unwrap().0.as_deref(), Some("ambig"));
}

#[test]
fn list_pages_continue_by_task_number_whatever_became_of_the_cursor_and_show_related_tasks_beyond_the_window() {
    let mut d = db();
    let c = &mut d.conn;
    let ids: Vec<i64> = (0..12).map(|i| task(c, "w", "writer", &format!("listed {i}"), None).0).collect();
    session(c, "me", "w");
    said(c, "me", &format!("group tasks T{} T{}", ids[0], ids[11]));
    let first = said(c, "me", "list tasks");
    assert_eq!(first.matches("- T").count(), 8, "{first}");
    assert!(first.contains("related: T") && first.contains(&format!("list tasks after T{}", ids[4])), "{first}");
    // close the cursor task: the next page is still the ones below its number, never another task in its place
    said(c, "me", &format!("close task T{}", ids[4]));
    let next = said(c, "me", &format!("list tasks after T{}", ids[4]));
    assert!(next.contains(&format!("T{}", ids[3])) && next.contains("listed 0") && !next.contains(&format!("T{} ", ids[4])), "{next}");
    assert!(next.contains(&format!("T{}", ids[0])) && next.contains("related: T"), "the related member lies beyond the first page: {next}");
}

#[test]
fn close_rename_group_and_ungroup_are_idempotent_and_never_cross_a_worktree() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, ha) = task(c, "w", "writer", "alpha", None);
    let (b, _) = task(c, "w", "writer", "beta", None);
    let (e, _) = task(c, "w", "writer", "epsilon", None);
    let (far, _) = task(c, "elsewhere", "writer", "far", None);
    session(c, "me", "w");
    assert!(said(c, "me", &format!("rename task T{a} \"new name\"")).contains("renamed"));
    assert!(said(c, "me", &format!("rename task T{a} \"new name\"")).contains("renamed"), "the same name again is the same state");
    let name: String = c.query_row("SELECT name FROM task WHERE id = ?1", [a], |r| r.get(0)).unwrap();
    assert_eq!(name, "new name");
    assert!(said(c, "me", &format!("close task T{far}")).contains("no open task"), "another worktree");
    assert!(said(c, "me", &format!("close task T{b}")).contains("is closed"));
    assert!(said(c, "me", &format!("close task T{b}")).contains("already closed"), "a repeat closes nothing twice");
    // grouping: a fresh label, never the number of a task that labels another group
    assert!(said(c, "me", &format!("group tasks T{a} T{e}")).contains("grouped"));
    assert!(said(c, "me", &format!("group tasks T{a} T{e}")).contains("already grouped"));
    let g: i64 = c.query_row("SELECT group_id FROM task WHERE id = ?1", [a], |r| r.get(0)).unwrap();
    assert_ne!(g, a.min(e), "the label is not the smallest task number");
    // two groups are never merged implicitly
    let (f1, _) = task(c, "w", "writer", "f1", None);
    let (f2, _) = task(c, "w", "writer", "f2", None);
    said(c, "me", &format!("group tasks T{f1} T{f2}"));
    assert!(said(c, "me", &format!("group tasks T{a} T{f1}")).contains("ungroup one first"));
    // a member splits off without becoming new work; ungrouping twice is the same state
    let before = selected(c, "me");
    assert!(said(c, "me", &format!("split task T{a}")).contains("no longer grouped"));
    assert_eq!(selected(c, "me"), before);
    assert!(said(c, "me", &format!("ungroup task T{a}")).contains("no longer grouped"));
    let still: i64 = c.query_row("SELECT group_id FROM task WHERE id = ?1", [e], |r| r.get(0)).unwrap();
    assert_eq!(still, g, "the other member keeps its link");
    // the head and the summary of a task are never touched by any of these
    let head_now: i64 = c.query_row("SELECT head_id FROM task WHERE id = ?1", [a], |r| r.get(0)).unwrap();
    assert_eq!(head_now, ha);
    // a task on its own that is not the selected one has nothing to split
    assert!(said(c, "me", &format!("split task T{a}")).contains("neither grouped nor selected"));
}

/// Every task row and every session's selection, as one string: what a refused control must leave exactly as it was.
fn tasks_state(c: &Connection) -> String {
    c.query_row(
        "SELECT (SELECT group_concat(id || ':' || ifnull(name, '') || ':' || ifnull(closed_ms, '') || ':' || ifnull(group_id, '') || ':' || ifnull(head_id, ''), '|') FROM task)
             || '#' || (SELECT group_concat(ifnull(task_id, ''), '|') FROM session)",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn without_a_request_identity_a_change_goes_by_task_number_only_and_by_name_changes_nothing() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, _) = task(c, "w", "writer", "alpha", None);
    let (b, _) = task(c, "w", "writer", "beta", None);
    let (e, _) = task(c, "w", "writer", "epsilon", None);
    session(c, "me", "w");
    let ses = reload(c, "me");
    let before = tasks_state(c);
    // every mutation that names a task by its name, alone or beside a number (the new label of a rename is a value, never a target)
    for line in [
        r#"rename task "alpha" "new name""#,
        r#"close task "beta""#,
        r#"split task "alpha""#,
        r#"ungroup task "alpha""#,
        r#"group tasks "alpha" "epsilon""#,
        &format!(r#"group tasks T{a} "epsilon""#),
        &format!(r#"group tasks "alpha" T{e}"#),
    ] {
        assert!(control::parse(line).is_some(), "{line} is a control");
        let out = say(c, &ses, Some(line), None).output;
        assert!(out.contains("only by its number") && out.contains("nothing changed"), "{line}: {out}");
        assert_eq!(tasks_state(c), before, "{line}: nothing changed");
    }
    // the same controls by number are applied, and the new label of a rename is any clean text
    assert!(say(c, &ses, Some(&format!(r#"rename task T{a} "new name""#)), None).output.contains("renamed"));
    assert!(say(c, &ses, Some(&format!("group tasks T{a} T{e}")), None).output.contains("grouped"));
    assert!(say(c, &ses, Some(&format!("close task T{b}")), None).output.contains("is closed"));
    // a request that names a task by its name is still selected and listed without an identity (reads change no task)
    assert!(say(c, &ses, Some(r#"continue task "epsilon""#), None).output.contains("is selected"));
    assert_eq!(selected(c, "me"), Some(e));
    // with the host's own identity the name works, once
    let out = say(c, &ses, Some(r#"rename task "epsilon" "named by identity""#), Some(&rid(1))).output;
    assert!(out.contains("renamed"), "{out}");
    assert_eq!(name_of(c, e).as_deref(), Some("named by identity"));
    // an identity that is no digest is refused as before
    assert!(say(c, &ses, Some(&format!("close task T{a}")), Some("not-a-digest")).output.contains("not complete"));
}

#[test]
fn a_changing_control_that_is_not_complete_changes_nothing() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, _) = task(c, "w", "writer", "alpha", None);
    session(c, "me", "w");
    let ses = reload(c, "me");
    let s = Settings::default();
    let cx = inject::PromptCtx { session: &ses, settings: &s, git: None, record: Default::default() };
    let broken = control::Control { action: control::Action::Close, target: None, second: None, text: None, work: false };
    let out = inject::prompt_answer_with(c, &cx, T0 + D, None, &Ask { ctl: Some(&broken), rid: None, sub: false, ..Default::default() }).unwrap().output;
    assert!(out.contains("not complete"), "{out}");
    let closed: Option<i64> = c.query_row("SELECT closed_ms FROM task WHERE id = ?1", [a], |r| r.get(0)).unwrap();
    assert_eq!(closed, None);
}

#[test]
fn a_request_the_host_identified_is_applied_once_and_a_later_one_is_a_new_request() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, _) = task(c, "w", "writer", "build", None);
    session(c, "me", "w");
    let ses = reload(c, "me");
    let first = say(c, &ses, Some("close task \"build\""), Some(&rid(1)));
    assert!(first.output.contains("is closed"), "{}", first.output);
    // a new task with the same name, then the host's retry of the first request: it names no task
    let (b, _) = task(c, "w", "writer", "build", None);
    let retry = say(c, &ses, Some("close task \"build\""), Some(&rid(1)));
    assert_eq!(retry.output, "", "an applied request answers nothing the second time");
    let open: Option<i64> = c.query_row("SELECT closed_ms FROM task WHERE id = ?1", [b], |r| r.get(0)).unwrap();
    assert_eq!(open, None, "T{a}'s retry did not close T{b}");
    // the same words as a new request (another identity) are applied
    let fresh = say(c, &ses, Some("close task \"build\""), Some(&rid(2)));
    assert!(fresh.output.contains(&format!("task T{b} is closed")), "{}", fresh.output);
    // no ledger: two digests for the session (the two distinct requests), nothing in delivery
    assert_eq!(rids_of(c, Host::Claude, "me"), 2);
    assert!(ledger(c, "me").is_empty());
    // an ordinary prompt writes nothing of its own
    say(c, &ses, None, None);
    assert_eq!(rids_of(c, Host::Claude, "me"), 2);
}

/// How many request digests the session holds (its own key range only).
fn rids_of(c: &Connection, host: Host, sid: &str) -> i64 {
    let (lo, hi) = taskctl::rid_range(host.as_str(), sid);
    c.query_row("SELECT count(*) FROM meta WHERE k >= ?1 AND k < ?2", params![lo, hi], |r| r.get(0)).unwrap()
}

fn all_rids(c: &Connection) -> i64 {
    c.query_row("SELECT count(*) FROM meta WHERE k LIKE 'ctlr\\_%' ESCAPE '\\'", [], |r| r.get(0)).unwrap()
}

#[test]
fn a_delayed_earlier_request_is_not_reapplied_after_any_later_control_nor_after_a_restart() {
    // the later control B: another rename, a read-only list, a request that changes nothing (no such task)
    for later in ["rename task \"other\" \"renamed\"", "list tasks", "close task T99999"] {
        let dir = TempDir::new("rid");
        let path = dir.path().join("m.db");
        let mut conn = membaton::db::open(&path).unwrap();
        policy::clock(&conn, T0).unwrap();
        let c = &mut conn;
        let (a, _) = task(c, "w", "writer", "build", None);
        task(c, "w", "writer", "other", None);
        session(c, "me", "w");
        let ses = reload(c, "me");
        let first = say(c, &ses, Some("close task \"build\""), Some(&rid(1)));
        assert!(first.output.contains(&format!("task T{a} is closed")), "{later}: {}", first.output);
        // a new task of the same name, then B, then the host's delayed retry of A
        let (b, _) = task(c, "w", "writer", "build", None);
        say(c, &ses, Some(later), Some(&rid(2)));
        let retry = say(c, &ses, Some("close task \"build\""), Some(&rid(1)));
        assert_eq!(retry.output, "", "{later}: A is answered nothing the second time");
        let closed = |c: &Connection| c.query_row::<Option<i64>, _, _>("SELECT closed_ms FROM task WHERE id = ?1", [b], |r| r.get(0)).unwrap();
        assert_eq!(closed(c), None, "{later}: the delayed A did not close the second task");
        // a restart loses nothing: the digests are in the database
        drop(conn);
        let mut conn = membaton::db::open(&path).unwrap();
        let c = &mut conn;
        let retry = say(c, &reload(c, "me"), Some("close task \"build\""), Some(&rid(1)));
        assert_eq!(retry.output, "", "{later}: after a restart");
        assert_eq!(closed(c), None, "{later}: after a restart");
        // a fresh legitimate request with the same words has another identity and is applied
        let fresh = say(c, &reload(c, "me"), Some("close task \"build\""), Some(&rid(3)));
        assert!(fresh.output.contains(&format!("task T{b} is closed")), "{later}: {}", fresh.output);
    }
}

#[test]
fn a_handled_request_stays_known_after_any_number_of_controls_and_a_reopen_and_a_malformed_one_changes_nothing() {
    let dir = TempDir::new("rid2");
    let path = dir.path().join("m.db");
    let mut conn = membaton::db::open(&path).unwrap();
    policy::clock(&conn, T0).unwrap();
    let c = &mut conn;
    let (a, _) = task(c, "w", "writer", "build", None);
    session(c, "me-session-id", "w");
    let ses = reload(c, "me-session-id");
    let first = say(c, &ses, Some("close task \"build\""), Some(&rid(0)));
    assert!(first.output.contains(&format!("task T{a} is closed")), "{}", first.output);
    // far more than sixteen controls after it
    for n in 1..60 {
        say(c, &ses, Some("list tasks"), Some(&rid(n)));
    }
    assert_eq!(rids_of(c, Host::Claude, "me-session-id"), 60);
    let keys: Vec<String> = c.prepare("SELECT k FROM meta WHERE k LIKE 'ctlr\\_%' ESCAPE '\\'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert!(keys.iter().all(|k| k.len() == 5 + 64 + 32 && !k.contains("me-session-id")), "a hash and a digest, no raw identity");
    let (b, _) = task(c, "w", "writer", "build", None);
    assert_eq!(say(c, &ses, Some("close task \"build\""), Some(&rid(0))).output, "", "the oldest of 60 is still known");
    // after a reopen too
    drop(conn);
    let mut conn = membaton::db::open(&path).unwrap();
    let c = &mut conn;
    let ses = reload(c, "me-session-id");
    assert_eq!(say(c, &ses, Some("close task \"build\""), Some(&rid(0))).output, "");
    let open = |c: &Connection| c.query_row::<Option<i64>, _, _>("SELECT closed_ms FROM task WHERE id = ?1", [b], |r| r.get(0)).unwrap();
    assert_eq!(open(c), None, "the second task of that name was never closed by the retry");
    // a supplied identity that is no digest is refused before anything changes: no row, no mutation
    for bad in ["", "xyz", &"g".repeat(32), &"a".repeat(31), &"a".repeat(33)] {
        let before = rids_of(c, Host::Claude, "me-session-id");
        let out = say(c, &ses, Some("close task \"build\""), Some(bad)).output;
        assert!(out.contains("not complete; nothing changed"), "{bad:?}: {out}");
        assert_eq!((open(c), rids_of(c, Host::Claude, "me-session-id")), (None, before), "{bad:?}");
    }
    // an ordinary prompt writes nothing
    let before = all_rids(c);
    say(c, &ses, None, None);
    assert_eq!(all_rids(c), before);
}

fn codex_session(c: &Connection, sid: &str, last_seen: i64) {
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex', ?1, 'w', 'p', 'x', 0, ?2, 0, 0)",
        params![sid, last_seen],
    )
    .unwrap();
}

#[test]
fn a_prune_takes_exactly_the_request_digests_of_the_sessions_it_deletes_on_both_paths() {
    let w = T0 + 400 * D;
    for with_list in [false, true] {
        let mut d = db();
        walk(&d.conn, w);
        let c = &mut d.conn;
        // old sessions (deleted), their near names and an unrelated recent session (kept): ids that extend or resemble one another
        for sid in ["a", "a2", "a_", "A"] {
            session(c, sid, "w");
        }
        codex_session(c, "a", 0);
        codex_session(c, "keep", w);
        c.execute("UPDATE session SET last_seen_ms = ?1 WHERE host = 'claude' AND session_id IN ('a2', 'A')", [w]).unwrap();
        for (host, sid) in [(Host::Claude, "a"), (Host::Claude, "a2"), (Host::Claude, "a_"), (Host::Claude, "A"), (Host::Codex, "a"), (Host::Codex, "keep")] {
            let ses = scope::load_session(c, host, sid).unwrap().unwrap();
            for n in 0..3 {
                say(c, &ses, Some("list tasks"), Some(&rid(n)));
            }
            assert_eq!(rids_of(c, host, sid), 3);
        }
        let loaded = membaton::settings::load(std::path::Path::new("."), &|_| None);
        let idle: Vec<policy::Idle> = policy::stale_sessions(c, w).unwrap();
        policy::prune_sessions(c, &loaded, w, false, with_list.then_some(&idle[..])).unwrap();
        let alive = |host: Host, sid: &str| scope::load_session(c, host, sid).unwrap().is_some();
        // claude a and a_ and codex a were old: gone with their digests; the rest stay with theirs
        for (host, sid, kept) in [(Host::Claude, "a", false), (Host::Claude, "a_", false), (Host::Codex, "a", false), (Host::Claude, "a2", true), (Host::Claude, "A", true), (Host::Codex, "keep", true)] {
            assert_eq!(alive(host, sid), kept, "{with_list} {host:?} {sid}");
            assert_eq!(rids_of(c, host, sid), if kept { 3 } else { 0 }, "{with_list} {host:?} {sid}");
        }
        assert_eq!(all_rids(c), 9, "{with_list}: nothing else was removed");
    }
}


// ---- stale hooks and delivery ----

#[test]
fn a_hook_read_before_a_worktree_change_or_a_newer_selection_serves_and_changes_nothing() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, _) = task(c, "w", "writer", "alpha", None);
    let old = session(c, "me", "w");
    // the session moved to another worktree after this hook read it
    c.execute("UPDATE session SET worktree_id = 'w2' WHERE session_id = 'me'", []).unwrap();
    let out = say(c, &old, Some(&format!("continue T{a}")), None).output;
    assert_eq!(out, "");
    assert_eq!(selected(c, "me"), None);
    // a newer selection than this hook's generation
    c.execute("UPDATE session SET worktree_id = 'w', task_epoch = 5, task_id = NULL WHERE session_id = 'me'", []).unwrap();
    let out = say(c, &old, Some(&format!("continue T{a}")), None).output;
    assert_eq!(out, "");
    assert_eq!(selected(c, "me"), None);
    // a session that is not registered at all
    c.execute("DELETE FROM session WHERE session_id = 'me'", []).unwrap();
    assert_eq!(say(c, &old, Some("continue"), None).output, "");
}

#[test]
fn a_missed_request_is_sent_again_while_it_is_still_the_exact_head_and_a_repeated_request_is_one_block() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, head) = task(c, "w", "writer", "finish the parser", None);
    session(c, "me", "w");
    said(c, "me", "continue");
    c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me'", []).unwrap();
    // the next ordinary prompt sends it again (attempt 2) and never withdraws a live request
    let ses = reload(c, "me");
    let out = say(c, &ses, None, None).output;
    assert!(out.contains("Goal: finish the parser"), "{out}");
    let rows = ledger(c, "me");
    assert_eq!(rows.iter().map(|r| (r.1, r.2.as_str())).collect::<Vec<_>>(), vec![(1, "resent"), (2, "pending")]);
    // missed again, and the user repeats the request in the same prompt: one block, not two
    c.execute("UPDATE delivery SET state = 'missed' WHERE state = 'pending'", []).unwrap();
    let out = say(c, &ses, Some("continue"), None).output;
    assert_eq!(out.matches("Goal: finish the parser").count(), 1, "{out}");
    // once the head is replaced by a newer one the old request is withdrawn, never sent
    c.execute("UPDATE delivery SET state = 'missed' WHERE state = 'pending'", []).unwrap();
    c.execute("UPDATE task SET closed_ms = 1 WHERE id = ?1", [t]).unwrap();
    let out = say(c, &ses, None, None).output;
    assert!(!out.contains("Goal: finish the parser"), "{out}");
    let _ = head;
    assert!(ledger(c, "me").iter().any(|r| r.2 == "withdrawn"));
}

#[test]
fn only_decisions_and_the_selected_tasks_head_reach_the_delta() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, _) = task(c, "w", "writer", "chosen work", None);
    session(c, "me", "w");
    // another session's checkpoint in this worktree that is not the selected task is no delta row
    task(c, "w", "writer2", "somebody else's unfinished work", None);
    let out = say(c, &reload(c, "me"), None, None).output;
    assert!(!out.contains("somebody else's unfinished work"), "{out}");
    said(c, "me", &format!("continue T{t}"));
    c.execute("UPDATE session SET cursor_seq = 0 WHERE session_id = 'me'", []).unwrap();
    let out = say(c, &reload(c, "me"), None, None).output;
    assert!(!out.contains("somebody else's unfinished work"), "{out}");
    assert_eq!(out.matches("chosen work").count(), 0, "the head just sent as a state block is not a delta row too: {out}");
}

// ---- the start index ----

fn start(c: &mut Connection, sid: &str, s: &Settings) -> String {
    let ses = reload(c, sid);
    inject::session_start(c, &StartCtx { session: &ses, git: &gs("main", Some('a')), settings: s }, Default::default(), None, None, false, T0 + D).unwrap()
}

#[test]
fn the_start_names_at_most_three_open_tasks_counts_the_rest_and_carries_no_body_or_other_worktree() {
    for open in [0usize, 1, 3, 4, 9] {
        let mut d = db();
        let c = &mut d.conn;
        for i in 0..open {
            task(c, "w", "writer", &format!("goal {i} with a very long and detailed title that is cut for display purposes"), None);
        }
        task(c, "elsewhere", "writer", "another worktree goal", None);
        session(c, "me", "w");
        let text = start(c, "me", &Settings::default());
        assert!(!text.contains("another worktree goal") && !text.contains("Why:") && !text.contains("Goal:"), "{text}");
        assert_eq!(text.matches("- T").count(), open.min(3), "{open}: {text}");
        if open > 3 {
            assert!(text.contains(&format!("{} more open tasks", open - 3)), "{text}");
        } else {
            assert!(!text.contains("more open tasks"), "{text}");
        }
        if open > 0 {
            // P8d4: a short heading; the example of a choice is in the question and the guidance, and the index implies no selection
            assert!(text.contains("Open tasks (user picks):") && !text.contains("continue T") && !text.contains("selected only when"), "{text}");
        }
        let whole: i64 = c.query_row("SELECT count(*) FROM delivery WHERE session_id = 'me' AND kind = 'start' AND memory_id IS NOT NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(whole, 0, "the index has no whole delivery id");
    }
}

#[test]
fn the_other_worktrees_setting_is_accepted_and_has_no_effect_and_a_one_token_budget_injects_nothing() {
    let mut d = db();
    let c = &mut d.conn;
    task(c, "w", "writer", "mine", None);
    task(c, "elsewhere", "writer", "not mine", None);
    session(c, "me", "w");
    let loud = Settings { session_start_other_worktrees: 9, ..Settings::default() };
    let text = start(c, "me", &loud);
    assert!(!text.contains("not mine"), "{text}");
    session(c, "tiny", "w");
    let tiny = Settings { session_start_max_tokens: 1, ..Settings::default() };
    assert_eq!(start(c, "tiny", &tiny), "", "over a legal low budget even at its least: nothing is sent");
}

// ---- the pending handoff ----

fn pending_source(c: &Connection, sid: &str, wt: &str, stop: i64) {
    session(c, sid, wt);
    c.execute("UPDATE session SET pending_ms = 1, turn_open = 0, stop_seq = ?2 WHERE session_id = ?1", params![sid, stop]).unwrap();
}

fn intent(c: &Connection, sid: &str) -> (Option<String>, Option<i64>) {
    c.query_row("SELECT recheck_session, recheck_epoch FROM session WHERE session_id = ?1", [sid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

#[test]
fn a_late_handoff_is_looked_at_once_at_the_next_prompt_and_only_when_its_commit_named_the_exact_row() {
    let mut d = db();
    let c = &mut d.conn;
    pending_source(c, "src", "w", 7);
    session(c, "me", "w");
    let out = said(c, "me", "이어서");
    assert!(out.contains("still being written"), "{out}");
    assert_eq!(intent(c, "me"), (Some("src".into()), Some(7)));
    // a repeated generic request neither consumes nor adds an attempt
    said(c, "me", "continue");
    assert_eq!(intent(c, "me"), (Some("src".into()), Some(7)));
    // the summary commit of that generation wrote the head: the intent names exactly that row
    let (t, head) = task(c, "w", "src", "the late handoff", None);
    taskctl::resolve_intents(c, "claude", "src", 7, head).unwrap();
    assert_eq!(intent(c, "me"), (Some("src".into()), Some(-head)));
    let out = say(c, &reload(c, "me"), None, None).output;
    assert!(out.contains(&format!("task T{t} is selected")) && out.contains("Goal: the late handoff"), "{out}");
    assert_eq!(intent(c, "me"), (None, None), "one use");
    let again = say(c, &reload(c, "me"), None, None).output;
    assert!(!again.contains("Goal: the late handoff"), "{again}");
}

#[test]
fn a_pending_intent_is_dropped_for_other_work_a_later_generation_two_sources_a_selection_and_a_subagent_never_uses_it() {
    // other work in the same source session (a later head) is no result of the generation
    let mut d = db();
    let c = &mut d.conn;
    pending_source(c, "src", "w", 7);
    session(c, "me", "w");
    said(c, "me", "continue");
    task(c, "w", "src", "unrelated write from the same session", None);
    let out = say(c, &reload(c, "me"), None, None).output;
    assert!(!out.contains("unrelated write"), "{out}");
    assert_eq!(intent(c, "me"), (None, None));
    // a later generation resolves nothing for an intent armed against the earlier one (a new world: the task above is open now)
    let mut d1 = db();
    let c = &mut d1.conn;
    pending_source(c, "src", "w", 7);
    session(c, "me", "w");
    said(c, "me", "continue");
    let (_, head) = task(c, "w", "src", "result of the next stop", None);
    c.execute("UPDATE session SET stop_seq = 8 WHERE session_id = 'src'", []).unwrap();
    taskctl::resolve_intents(c, "claude", "src", 8, head).unwrap();
    assert_eq!(intent(c, "me").1, Some(7), "still armed against the earlier generation, unresolved");
    let out = say(c, &reload(c, "me"), None, None).output;
    assert!(!out.contains("result of the next stop"), "{out}");
    // two pending sources: nothing is armed
    let mut d2 = db();
    let c2 = &mut d2.conn;
    pending_source(c2, "a", "w", 1);
    pending_source(c2, "b", "w", 1);
    session(c2, "me", "w");
    assert!(said(c2, "me", "continue").contains("more than one summary"));
    assert_eq!(intent(c2, "me"), (None, None));
    // a subagent's prompt neither uses nor consumes the intent
    let mut d3 = db();
    let c3 = &mut d3.conn;
    pending_source(c3, "src", "w", 3);
    session(c3, "me", "w");
    said(c3, "me", "continue");
    let (_, h3) = task(c3, "w", "src", "late", None);
    taskctl::resolve_intents(c3, "claude", "src", 3, h3).unwrap();
    let s = Settings::default();
    let me = reload(c3, "me");
    let cx = inject::PromptCtx { session: &me, settings: &s, git: None, record: Default::default() };
    inject::prompt_answer_with(c3, &cx, T0 + D, None, &Ask { ctl: None, rid: None, sub: true, ..Default::default() }).unwrap();
    assert_eq!(intent(c3, "me"), (Some("src".into()), Some(-h3)));
    // a selection made meanwhile drops it
    said(c3, "me", &format!("continue T{}", taskctl::open_task(c3, &me, 1).unwrap().map_or(0, |o| o.task)));
    assert_eq!(intent(c3, "me"), (None, None));
}

#[test]
fn more_than_one_page_of_pending_sources_is_compared_in_full() {
    let mut d = db();
    let c = &mut d.conn;
    for i in 0..130 {
        pending_source(c, &format!("s{i:03}"), "w", 1);
    }
    session(c, "me", "w");
    assert!(said(c, "me", "continue").contains("more than one summary"), "no sample of the first page decides it");
}

#[test]
fn an_analysis_sends_a_read_only_state_with_no_selection_and_no_whole_proof() {
    let mut d = db();
    let c = &mut d.conn;
    task(c, "w", "writer", "earlier session goal", None);
    session(c, "me", "w");
    let out = said(c, "me", "이전 세션을 분석해줘");
    assert!(out.contains("Goal: earlier session goal") && out.contains("analysis only"), "{out}");
    assert_eq!(selected(c, "me"), None);
    let rows = ledger(c, "me");
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_deref(), rows[0].3, rows[0].4), (Some("analysis"), None, None));
    assert_eq!(said(c, "me", "analyze previous session").matches("Goal:").count(), 1);
}

/// A completed or legacy summary: an ordinary live checkpoint that no task ever held (no task row, no `task_id`).
fn unlinked(c: &Connection, wt: &str, sid: &str, goal: &str) -> i64 {
    let seq = policy::next_seq(c).unwrap();
    let body = r#"{"changed":[],"why":"","verified":[],"open":[],"next":[]}"#;
    let (norm, fts) = membaton::search::index_row(goal, "");
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id,
           branch, head_sha, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, 'p', ?2, 'checkpoint', ?3, ?4, ?5, ?6, 'agent', 1, ?7, 'claude', ?8, 'main', ?9, ?7, ?7, ?7, ?10)",
        params![seq, wt, goal, body, norm, fts, T0, sid, sha('a'), T0 + 30 * D],
    )
    .unwrap();
    c.last_insert_rowid()
}

#[test]
fn an_analysis_names_a_task_only_for_a_head_that_the_task_and_the_row_both_name_and_never_a_phantom_t0() {
    // the answer is one JSON line: the data block's own lines are separated by \n escapes
    let heading = |out: &str| out.split("\\nTask T").nth(1).map(|s| s.chars().take_while(char::is_ascii_digit).collect::<String>());
    // a completed summary no task ever held: its saved state is still shown, with no task at all
    let mut d = db();
    let c = &mut d.conn;
    unlinked(c, "w", "writer", "completed work");
    session(c, "me", "w");
    let out = said(c, "me", "analyze previous session");
    assert!(out.contains("Goal: completed work") && out.contains("analysis only"), "{out}");
    assert_eq!(heading(&out), None, "no task, no label (not T0): {out}");
    // a stale reference: the row names one task, that task another head, and its own task names the row: no label from either
    let mut d = db();
    let c = &mut d.conn;
    let (other, _) = task(c, "w", "writer", "older task", None);
    let (own, head) = task(c, "w", "writer", "newest task", None);
    c.execute("UPDATE memory SET task_id = ?2 WHERE id = ?1", params![head, other]).unwrap();
    session(c, "me", "w");
    let out = said(c, "me", "analyze previous session");
    assert!(out.contains("Goal: newest task"), "{out}");
    assert_eq!(heading(&out), None, "T{own} and T{other} are both refused: {out}");
    // a head in another worktree is not this worktree's association, even when both sides name each other
    let mut d = db();
    let c = &mut d.conn;
    let (_, head) = task(c, "w", "writer", "moved row", None);
    c.execute("UPDATE memory SET worktree_id = 'elsewhere' WHERE id = ?1", [head]).unwrap();
    unlinked(c, "w", "writer", "completed work");
    session(c, "me", "w");
    let out = said(c, "me", "analyze previous session");
    assert!(out.contains("Goal: completed work") && !out.contains("moved row") && heading(&out).is_none(), "{out}");
    // an open task and a closed one, each verified both ways: the number is shown, by default and by explicit target
    let mut d = db();
    let c = &mut d.conn;
    let (t, _) = task(c, "w", "writer", "current work", None);
    session(c, "me", "w");
    for line in ["analyze previous session".to_string(), format!("analyze previous session T{t}")] {
        let out = said(c, "me", &line);
        assert_eq!(heading(&out).as_deref(), Some(format!("{t}").as_str()), "{line}: {out}");
    }
    assert_eq!(policy::close_task(c, "p", "w", t, T0 + D).unwrap(), policy::CloseOutcome::Closed);
    let out = said(c, "me", "analyze previous session");
    assert!(out.contains("Goal: current work"), "{out}");
    assert_eq!(heading(&out).as_deref(), Some(format!("{t}").as_str()), "a closed task keeps its verified association: {out}");
    assert_eq!(selected(c, "me"), None);
}

#[test]
fn a_task_stands_only_where_its_exact_head_and_the_head_s_own_scope_say_so() {
    type Spoil = fn(&Connection, i64, i64);
    // the task row alone grants nothing: its head must be a checkpoint of this project and worktree that names the task back
    let cases: [(&str, Spoil); 5] = [
        ("the head is in another project", |c, _, h| {
            c.execute("UPDATE memory SET project_id = 'other' WHERE id = ?1", [h]).unwrap();
        }),
        ("the head is in another worktree", |c, _, h| {
            c.execute("UPDATE memory SET worktree_id = 'elsewhere' WHERE id = ?1", [h]).unwrap();
        }),
        ("the head does not name the task", |c, _, h| {
            c.execute("UPDATE memory SET task_id = NULL WHERE id = ?1", [h]).unwrap();
        }),
        ("the head names another task", |c, t, h| {
            c.execute("UPDATE memory SET task_id = ?2 WHERE id = ?1", params![h, t + 100]).unwrap();
        }),
        ("the head is gone", |c, _, h| {
            c.execute("DELETE FROM memory WHERE id = ?1", [h]).unwrap();
        }),
    ];
    for (name, spoil) in cases {
        let mut d = db();
        let c = &mut d.conn;
        let (good, good_head) = task(c, "w", "writer", "good work", None);
        let (bad, bad_head) = task(c, "w", "writer", "forged work", None);
        spoil(c, bad, bad_head);
        let ses = session(c, "me", "w");
        let before = tasks_state(c);
        assert_eq!(taskctl::open_count(c, &ses, None).unwrap(), 1, "{name}: only the sound task is open");
        assert_eq!(policy::task_head(c, "p", "w", bad).unwrap(), None, "{name}");
        assert_eq!(policy::task_head(c, "p", "w", good).unwrap(), Some(good_head), "{name}");
        assert!(!policy::can_replace(c, "p", "w", &[], &[bad_head]).unwrap(), "{name}: a forged head frees nothing");
        for line in [format!("continue T{bad}"), format!("close task T{bad}"), format!("rename task T{bad} \"x\""), format!("ungroup task T{bad}"), format!("group tasks T{bad} T{good}"), format!("analyze previous session T{bad}")] {
            let out = say(c, &ses, Some(&line), None).output;
            assert!(out.contains("no open task with that number or name") && !out.contains("forged work"), "{name}: {line}: {out}");
        }
        assert_eq!(tasks_state(c), before, "{name}: nothing changed");
        assert_eq!(policy::close_task(c, "p", "w", bad, T0 + D).unwrap(), policy::CloseOutcome::NotFound, "{name}");
        let listed = say(c, &ses, Some("list tasks"), None).output;
        assert!(listed.contains("good work") && !listed.contains("forged work"), "{name}: {listed}");
        assert!(start(c, "me", &Settings::default()).contains("good work") && !start(c, "me", &Settings::default()).contains("forged work"), "{name}");
    }
}

#[test]
fn the_open_work_of_a_worktree_is_counted_and_listed_from_its_one_index_with_and_without_statistics() {
    let mut d = db();
    let c = &mut d.conn;
    let (mut mine, mut closed) = (Vec::new(), Vec::new());
    for i in 0..120 {
        let (t, _) = task(c, "w", "writer", &format!("goal {i:03}"), None);
        mine.push(t);
        unlinked(c, "w", "writer", &format!("completed {i}"));
        task(c, "elsewhere", "writer", &format!("elsewhere {i}"), None);
        if i % 10 == 0 {
            assert_eq!(policy::close_task(c, "p", "w", t, T0 + D).unwrap(), policy::CloseOutcome::Closed);
            closed.push(t);
        }
    }
    let open: Vec<i64> = mine.iter().copied().filter(|t| !closed.contains(t)).collect();
    session(c, "me", "w");
    for refreshed in [false, true] {
        if refreshed {
            membaton::db::refresh_stats(c).unwrap();
        }
        let ses = reload(c, "me");
        assert_eq!(taskctl::open_count(c, &ses, None).unwrap(), open.len() as i64, "refreshed {refreshed}");
        let below = open[open.len() / 2];
        assert_eq!(taskctl::open_count(c, &ses, Some(below)).unwrap(), open.iter().filter(|t| **t < below).count() as i64);
        let (labels, total) = taskctl::index(c, &ses, 3).unwrap();
        let newest: Vec<String> = open.iter().rev().take(3).map(|t| format!("- T{t} goal {:03}", mine.iter().position(|m| m == t).unwrap())).collect();
        assert_eq!((labels, total), (newest, open.len()), "refreshed {refreshed}: the three newest heads and the count");
        // the name of a task is found among all of them and a second one of the same name is seen
        let out = say(c, &ses, Some(r#"continue task "goal 005""#), None).output;
        assert!(out.contains("is selected"), "{out}");
        // the plan of the count: the one index of the worktree's active checkpoints, covering, and the task by primary key
        let plan: String = c
            .prepare(&format!(
                "EXPLAIN QUERY PLAN SELECT count(*) FROM memory m INDEXED BY memory_ckpt_worktree CROSS JOIN task t ON {} WHERE m.project_id = 'p' AND m.worktree_id = 'w'
                   AND m.state = 'active' AND t.closed_ms IS NULL AND (m.expires_ms = {h}) = 1 AND m.expires_ms = {h}",
                policy::TASK_HEAD_ON,
                h = policy::HELD_SQL
            ))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(plan.contains("COVERING INDEX memory_ckpt_worktree") && plan.contains("t USING INTEGER PRIMARY KEY") && !plan.contains("SCAN"), "refreshed {refreshed}: {plan}");
        // the protected group is a key of the index, not a filter on its entries: no ordinary row is visited
        assert!(plan.contains("<expr>=?"), "refreshed {refreshed}: the group is sought by the index expression: {plan}");
    }
}

// ---- the requested state is placed first ----

fn session_on(c: &Connection, host: Host, sid: &str, wt: &str) -> Session {
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES (?1, ?2, ?3, 'p', 'x', 0, 0, 0, 0)",
        params![host.as_str(), sid, wt],
    )
    .unwrap();
    scope::load_session(c, host, sid).unwrap().unwrap()
}

/// A prompt with settings and git of the test's choosing.
fn say_with(c: &mut Connection, ses: &Session, line: Option<&str>, s: &Settings, git: Option<&scope::GitState>) -> inject::Answer {
    let ses = scope::load_session(c, ses.host, &ses.session_id).unwrap().unwrap();
    let cx = inject::PromptCtx { session: &ses, settings: s, git, record: Default::default() };
    let ctl = line.and_then(control::parse);
    inject::prompt_answer_with(c, &cx, T0 + D, None, &Ask { ctl: ctl.as_ref(), rid: None, sub: false, ..Default::default() }).unwrap()
}

/// A task head with a large state, and `n` decisions of other sessions that fill a whole answer.
fn crowded(c: &Connection, n: usize) -> (i64, i64) {
    let (t, head) = task(c, "w", "writer", "the crowded task goal", None);
    let big = |k: &str| (0..5).map(|i| format!("\"{k}{i} {}\"", "x".repeat(55))).collect::<Vec<_>>().join(",");
    let body = format!(r#"{{"changed":[{}],"why":"{}","verified":[{}],"open":["o"],"next":["n"]}}"#, big("c"), "w".repeat(380), big("v"));
    c.execute("UPDATE memory SET body = ?2 WHERE id = ?1", params![head, body]).unwrap();
    for i in 0..n {
        insert_decision(c, "p", policy::next_seq(c).unwrap(), &format!("t{i}"), &format!("decision {i:03} {}", "é".repeat(60)), "body", T0 + 30 * D);
    }
    (t, head)
}

#[test]
fn a_requested_state_is_placed_before_the_parts_that_would_fill_the_answer_on_both_hosts() {
    let many = Settings { prompt_delta_max_items: 300, ..Default::default() };
    let git = scope::GitState::new("main", Some(sha('a')));
    for host in [Host::Claude, Host::Codex] {
        for (name, pre_cursor, tiny_start) in [("filled", false, false), ("pre-cursor head", true, false), ("tiny startup", false, true)] {
            let mut d = db();
            let c = &mut d.conn;
            let (t, head) = crowded(c, 300);
            let ses = session_on(c, host, "me", "w");
            if pre_cursor {
                // the head is older than everything this session has been served: it is no delta row, so only the request can carry it
                c.execute("UPDATE session SET cursor_seq = (SELECT max(seq) FROM memory WHERE kind = 'decision') - 150 WHERE session_id = 'me'", []).unwrap();
            }
            let s = if tiny_start { Settings { session_start_max_tokens: 1, ..many.clone() } } else { many.clone() };
            let out = say_with(c, &ses, Some(&format!("continue T{t}")), &s, Some(&git)).output;
            let tag = format!("{host:?} {name}");
            assert!(out.contains("the crowded task goal") && out.contains(&"w".repeat(380)), "{tag}: the state is whole and first");
            assert!(out.contains(&format!("task T{t} is selected")) && !out.contains("Ask again"), "{tag}: the request was accepted: {out}");
            assert_eq!(selected(c, "me"), Some(t), "{tag}");
            assert!(out.contains("decision 000") || out.contains("decision 299") || tiny_start, "{tag}: the rest fills what is left");
            // one delivery of the head, a delivery row only for what was sent, and the head is not a delta row too
            let rows: Vec<_> = ledger(c, "me").into_iter().filter(|r| r.0.as_deref() == Some("task")).collect();
            assert_eq!(rows, vec![(Some("task".into()), 1, "pending".into(), Some(head), Some(t))], "{tag}");
            assert_eq!(out.matches("Goal: the crowded task goal").count(), 1, "{tag}");
        }
    }
}

#[test]
fn a_missed_request_stays_until_the_same_explicit_request_is_placed_and_then_there_is_one_block() {
    let many = Settings { prompt_delta_max_items: 300, ..Default::default() };
    for host in [Host::Claude, Host::Codex] {
        let mut d = db();
        let c = &mut d.conn;
        let (t, head) = crowded(c, 300);
        let ses = session_on(c, host, "me", "w");
        say_with(c, &ses, Some(&format!("continue T{t}")), &many, None);
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'task'", []).unwrap();
        // the same explicit request again in a full answer: placed first, the missed one is withdrawn, never a second block
        let out = say_with(c, &ses, Some(&format!("continue T{t}")), &many, None).output;
        assert_eq!(out.matches("Goal: the crowded task goal").count(), 1, "{host:?}: {out}");
        let states: Vec<String> = ledger(c, "me").into_iter().filter(|r| r.0.as_deref() == Some("task")).map(|r| r.2).collect();
        assert_eq!(states, ["withdrawn", "pending"], "{host:?}");
        // an ordinary prompt with a still-live missed request sends it again in a full answer, and only once
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'task' AND state = 'pending'", []).unwrap();
        let out = say_with(c, &ses, None, &many, None).output;
        assert_eq!(out.matches("Goal: the crowded task goal").count(), 1, "{host:?} resend: {out}");
        let live = ledger(c, "me").into_iter().filter(|r| r.0.as_deref() == Some("task") && (r.2 == "pending" || r.2 == "missed")).count();
        assert_eq!(live, 1, "{host:?}: one live delivery of the head ({head})");
    }
}


// ---- registration generation, rollback and cleanup (0017 P8d2 continuity) ----

fn aux_rows(c: &Connection, host: Host, sid: &str) -> i64 {
    let (lo, hi) = taskctl::aux_range(host.as_str(), sid);
    c.query_row("SELECT count(*) FROM meta WHERE k >= ?1 AND k < ?2", params![lo, hi], |r| r.get(0)).unwrap()
}

fn name_of(c: &Connection, task: i64) -> Option<String> {
    c.query_row("SELECT name FROM task WHERE id = ?1", [task], |r| r.get(0)).unwrap()
}

fn epoch_of(c: &Connection, sid: &str) -> i64 {
    c.query_row("SELECT task_epoch FROM session WHERE session_id = ?1", [sid], |r| r.get(0)).unwrap()
}

#[test]
fn a_control_of_an_older_hook_registration_is_neither_applied_nor_answered_after_a_later_control_even_with_no_selection_change() {
    // the later control B of another registration: a rename, a read-only list, a request that changes nothing
    for later in ["rename task T{t} \"beta\"", "list tasks", "close task T99999"] {
        let mut d = db();
        let c = &mut d.conn;
        let (t, _) = task(c, "w", "writer", "alpha", None);
        session(c, "me", "w");
        let at = |c: &Connection, g: i64| {
            let mut s = reload(c, "me");
            s.hook_seq = g;
            s
        };
        let (older, newer) = (at(c, 10), at(c, 20));
        let e0 = epoch_of(c, "me");
        say(c, &newer, Some(&later.replace("{t}", &t.to_string())), Some(&rid(2)));
        // A registered first and is served last: nothing is applied, nothing is said, no digest is left
        let out = say(c, &older, Some(&format!("rename task T{t} \"alpha2\"")), Some(&rid(1))).output;
        assert_eq!(out, "", "{later}");
        assert_ne!(name_of(c, t).as_deref(), Some("alpha2"), "{later}");
        assert_eq!((epoch_of(c, "me"), selected(c, "me")), (e0, None), "{later}: no selection moved");
        assert_eq!(rids_of(c, Host::Claude, "me"), 1, "{later}: the refused request recorded nothing");
        // an ordinary prompt of the older registration is served as ever, and the newer one goes on
        say(c, &older, None, None);
        let ok = say(c, &newer, Some(&format!("rename task T{t} \"gamma\"")), Some(&rid(3))).output;
        assert!(ok.contains("renamed"), "{later}: {ok}");
        assert_eq!(name_of(c, t).as_deref(), Some("gamma"));
    }
    // in order: the older one served first is applied, then the newer; and one registration twice (a retry without an identity) is no inversion
    let mut d = db();
    let c = &mut d.conn;
    let (t, _) = task(c, "w", "writer", "alpha", None);
    session(c, "me", "w");
    let mut a = reload(c, "me");
    a.hook_seq = 10;
    let mut b = a.clone();
    b.hook_seq = 20;
    assert!(say(c, &a, Some(&format!("rename task T{t} \"one\"")), None).output.contains("renamed"));
    assert!(say(c, &b, Some(&format!("rename task T{t} \"two\"")), None).output.contains("renamed"));
    assert!(say(c, &b, Some(&format!("rename task T{t} \"three\"")), None).output.contains("renamed"));
    assert_eq!(name_of(c, t).as_deref(), Some("three"));
}

#[test]
fn a_control_rolled_back_with_its_transaction_leaves_no_digest_and_no_generation_and_applies_when_it_comes_again() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, _) = task(c, "w", "writer", "alpha", None);
    session(c, "me", "w");
    let mut ses = reload(c, "me");
    ses.hook_seq = 7;
    let ctl = control::parse(&format!("close task T{t}")).unwrap();
    {
        let tx = c.transaction().unwrap();
        let out = taskctl::apply(&tx, &ses, &ctl, Some(&rid(5)), T0).unwrap();
        assert!(out.notice.as_deref().is_some_and(|n| n.contains("closed")), "{:?}", out.notice);
        assert_eq!((rids_of(&tx, Host::Claude, "me"), aux_rows(&tx, Host::Claude, "me")), (1, 1), "inside the transaction");
    } // dropped: rolled back
    assert_eq!((rids_of(c, Host::Claude, "me"), aux_rows(c, Host::Claude, "me")), (0, 0), "the rollback took the digest and the generation");
    let open: Option<i64> = c.query_row("SELECT closed_ms FROM task WHERE id = ?1", [t], |r| r.get(0)).unwrap();
    assert_eq!(open, None);
    // the same request again is a first one
    let out = say(c, &ses, Some(&format!("close task T{t}")), Some(&rid(5))).output;
    assert!(out.contains("closed"), "{out}");
    assert_eq!((rids_of(c, Host::Claude, "me"), aux_rows(c, Host::Claude, "me")), (1, 1));
}

#[test]
fn a_prune_removes_a_large_set_of_request_digests_and_session_marks_in_several_batches_and_nothing_nearby() {
    let w = T0 + 400 * D;
    for with_list in [false, true] {
        let mut d = db();
        walk(&d.conn, w);
        let c = &mut d.conn;
        for sid in ["old", "old2", "keep"] {
            session(c, sid, "w");
        }
        c.execute("UPDATE session SET last_seen_ms = ?1 WHERE session_id IN ('old2', 'keep')", [w]).unwrap();
        // 150 digests need three batches of 64; each session also holds its generation and read mark
        for sid in ["old", "old2", "keep"] {
            let (lo, _) = taskctl::rid_range("claude", sid);
            let (xlo, _) = taskctl::aux_range("claude", sid);
            for n in 0..150 {
                c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("{lo}{n:032x}")]).unwrap();
            }
            c.execute("INSERT INTO meta(k, v) VALUES (?1, '9'), (?2, '1:0:0')", [format!("{xlo}g"), format!("{xlo}f")]).unwrap();
        }
        let loaded = membaton::settings::load(std::path::Path::new("."), &|_| None);
        let idle: Vec<policy::Idle> = policy::stale_sessions(c, w).unwrap();
        policy::prune_sessions(c, &loaded, w, false, with_list.then_some(&idle[..])).unwrap();
        let alive = |c: &Connection, sid: &str| scope::load_session(c, Host::Claude, sid).unwrap().is_some();
        for (sid, kept) in [("old", false), ("old2", true), ("keep", true)] {
            assert_eq!(alive(c, sid), kept, "{with_list} {sid}");
            assert_eq!((rids_of(c, Host::Claude, sid), aux_rows(c, Host::Claude, sid)), if kept { (150, 2) } else { (0, 0) }, "{with_list} {sid}");
        }
    }
}

// ---- 0017 U132: a task name is compared by word for ASCII and precomposed Hangul, by full normalization otherwise ----

#[test]
fn the_word_comparison_of_a_task_name_equals_the_full_normalization_everywhere() {
    use unicode_normalization::UnicodeNormalization;
    let nfd = |s: &str| -> String { s.nfd().collect() };
    let nfc = |s: &str| -> String { s.nfc().collect() };
    let blocks: Vec<String> = ["", " ", "\t", "\n", "\u{b}", "\u{a0}", "\u{2003}", "x", "X", "a", "A", "á", "A\u{301}", "Å", "\u{212b}", "Σ", "ς", "한", "한글", "각", "작업", "API", "api", "a_b", "İ", "i\u{307}", "한\t글", "🦀", "\u{1112}", "\u{1161}", "\u{11ab}"]
        .iter()
        .map(|s| s.to_string())
        .chain([nfd("한"), nfd("한글"), nfd("각")])
        .collect();
    let mut checks = 0;
    for l in &blocks {
        for r in &blocks {
            let name = format!("{l} {r}");
            let queries = [name.clone(), name.to_uppercase(), name.to_ascii_lowercase(), format!("{l}{r}"), format!(" {l}  {r} "), "한 api".to_string(), nfd(&name), nfc(&name), String::new(), "missing".to_string()];
            for q in &queries {
                let want = policy::norm_goal(q);
                assert_eq!(policy::same_name(&name, &want), policy::norm_goal(&name) == want, "{name:?} against {q:?}");
                checks += 1;
            }
        }
    }
    assert_eq!(checks, blocks.len() * blocks.len() * 10);
}

#[test]
fn an_explicit_name_keeps_its_matches_ambiguity_and_labels_in_both_comparison_branches() {
    use unicode_normalization::UnicodeNormalization;
    let mut d = db();
    let c = &mut d.conn;
    let a = task(c, "w", "writer", "Build Index", None).0;
    let b = task(c, "w", "writer", "x", Some("build   INDEX")).0;
    let hangul = task(c, "w", "writer", "한글 api", None).0;
    let decomposed = task(c, "w", "writer", "y", Some(&"한글 API".nfd().collect::<String>())).0;
    let accented = task(c, "w", "writer", "Étude", None).0;
    task(c, "other", "writer", "Build Index", None);
    session(c, "me", "w");
    let out = said(c, "me", "continue \"build index\"");
    assert!(out.contains("more than one") && out.contains(&format!("T{a}")) && out.contains(&format!("T{b}")) && !out.contains("한글"), "{out}");
    let out = said(c, "me", "continue \"한글 Api\"");
    assert!(out.contains("more than one") && out.contains(&format!("T{hangul}")) && out.contains(&format!("T{decomposed}")), "{out}");
    let out = said(c, "me", "continue \"ÉTUDE\"");
    assert!(out.contains(&format!("task T{accented} is selected")), "{out}");
    assert_eq!(selected(c, "me"), Some(accented));
    let out = said(c, "me", "continue \"missing name\"");
    assert!(!out.contains("is selected") && !out.contains("more than one"), "{out}");
    assert_eq!(selected(c, "me"), Some(accented), "a missing name changes nothing");
}

// ---- P8f (U124): timeline and analysis pages ----

/// A new head for task `t`: the former head becomes an earlier (superseded) version, as a real successor does.
fn advance(c: &Connection, t: i64, wt: &str, goal: &str) -> i64 {
    advance_with(c, t, wt, goal, &[])
}

/// `advance` with the recorded attempts and results (`verified`) of the new head.
fn advance_with(c: &Connection, t: i64, wt: &str, goal: &str, verified: &[&str]) -> i64 {
    let seq = policy::next_seq(c).unwrap();
    let body = &serde_json::json!({"changed": [], "why": "", "verified": verified, "open": ["o"], "next": ["n"]}).to_string();
    let (norm, fts) = membaton::search::index_row(goal, "");
    let old: i64 = c.query_row("SELECT head_id FROM task WHERE id = ?1", [t], |r| r.get(0)).unwrap();
    c.execute("UPDATE memory SET state = 'superseded', expires_ms = ?2 WHERE id = ?1", params![old, T0 + 30 * D]).unwrap();
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id,
           branch, head_sha, occurred_ms, verified_ms, created_ms, expires_ms, task_id)
         VALUES (?1, 'p', ?2, 'checkpoint', ?3, ?4, ?5, ?6, 'agent', 1, ?7, 'claude', 'writer', 'main', ?8, ?7, ?7, ?7, ?9, ?10)",
        params![seq, wt, goal, body, norm, fts, T0 + seq, sha('a'), policy::HELD_EXPIRES, t],
    )
    .unwrap();
    let head = c.last_insert_rowid();
    c.execute("UPDATE task SET head_id = ?2 WHERE id = ?1", params![t, head]).unwrap();
    head
}

/// A source link, as the write path makes it: `from` cites `to`, a decision with its topic.
fn link(c: &Connection, from: i64, to: i64, topic: Option<&str>) {
    c.execute("INSERT OR IGNORE INTO memory_source(memory_id, source_id, source_topic, source_title) VALUES (?1, ?2, ?3, 'ref')", params![from, to, topic]).unwrap();
}

/// `advance` that also cites the former head, as a real successor of one task does.
fn advance_linked(c: &Connection, t: i64, wt: &str, goal: &str) -> i64 {
    let old: i64 = c.query_row("SELECT head_id FROM task WHERE id = ?1", [t], |r| r.get(0)).unwrap();
    let head = advance(c, t, wt, goal);
    link(c, head, old, None);
    head
}

fn said_on(c: &mut Connection, host: Host, sid: &str, line: &str) -> String {
    let ses = scope::load_session(c, host, sid).unwrap().unwrap();
    say(c, &ses, Some(line), None).output
}

/// The ids of the entries of an answer, in the order shown.
fn entry_ids(out: &str) -> Vec<i64> {
    version_lines(out).iter().map(|l| l[3..].split(' ').next().unwrap().parse().unwrap()).collect()
}

/// Every page of a task's history by its own continuation words: the entry ids in order and the count its header names.
fn history_walk(c: &mut Connection, sid: &str, t: i64) -> (Vec<i64>, usize) {
    let (mut all, mut line, mut total) = (Vec::new(), format!("task timeline T{t}"), 0);
    loop {
        let page = said(c, sid, &line);
        total = page.split(" entries").next().unwrap().rsplit('(').next().unwrap().trim().parse().unwrap_or(total);
        let ids = entry_ids(&page);
        all.extend(&ids);
        match page.contains(" more: ") && !ids.is_empty() {
            true => line = format!("task timeline T{t} after {}", ids.last().unwrap()),
            false => return (all, total),
        }
    }
}

/// The history entries of an answer: the lines of its data block that start with `- #`.
fn version_lines(out: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(out).unwrap();
    v["hookSpecificOutput"]["additionalContext"].as_str().unwrap_or_default().lines().filter(|l| l.starts_with("- #")).map(String::from).collect()
}

#[test]
fn a_task_timeline_lists_its_scoped_versions_oldest_first_with_the_exact_remaining_count_and_continues() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, first) = task(c, "w", "writer", "step 0 of the parser", None);
    let mut ids = vec![first];
    for i in 1..11 {
        ids.push(advance(c, t, "w", &format!("step {i} of the parser")));
    }
    // decoys: another open task of this worktree with similar words, and a task of another worktree with the very same name
    let (other, _) = task(c, "w", "writer", "step 0 of the parser", None);
    let (far, _) = task(c, "elsewhere", "writer", "far step of the parser", Some("step 0 of the parser"));
    advance(c, far, "elsewhere", "far step 1");
    session(c, "me", "w");
    let page = said(c, "me", &format!("task timeline T{t}"));
    let lines = version_lines(&page);
    assert_eq!(lines.len(), 8, "{page}");
    assert!(page.contains("(11 entries") && page.contains("3 more") && page.contains(&format!("task timeline T{t} after {}", ids[7])), "{page}");
    assert!(lines[0].starts_with(&format!("- #{} ", ids[0])) && lines[0].contains("earlier") && lines[0].contains("step 0 of the parser"), "{page}");
    assert!(!page.contains("far step") && !page.contains(&format!("T{other} ")), "no other task or worktree: {page}");
    assert!(!page.contains("Goal:") && !page.contains("finish"), "labels only, no body: {page}");
    // the continuation is the rest, once, ending with the current head and no marker
    let next = said(c, "me", &format!("task timeline T{t} after {}", ids[7]));
    let more = version_lines(&next);
    assert_eq!(more.len(), 3, "{next}");
    assert!(more[2].starts_with(&format!("- #{} ", ids[10])) && more[2].contains("current") && !next.contains("more:"), "{next}");
    assert!(!lines.iter().any(|l| more.contains(l)), "no duplicate across pages");
    // reading history selects nothing, sends no requested state and writes no receipt of a state
    assert_eq!(selected(c, "me"), None);
    assert!(ledger(c, "me").iter().all(|r| r.0.as_deref() == Some("list")), "{:?}", ledger(c, "me"));
    // the Korean form and a task named by its exact name give the same page
    let ko = said(c, "me", &format!("작업 이력 T{t}"));
    assert_eq!(version_lines(&ko), lines);
    let by_name = said(c, "me", "task timeline \"step 10 of the parser\"");
    assert_eq!(version_lines(&by_name), lines);
}

#[test]
fn a_timeline_is_judged_again_on_every_page_and_never_shows_withdrawn_history_or_foreign_counts() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, first) = task(c, "w", "writer", "v0 work", None);
    let ids: Vec<i64> = std::iter::once(first).chain((1..6).map(|i| advance(c, t, "w", &format!("v{i} work")))).collect();
    session(c, "me", "w");
    assert!(said(c, "me", &format!("task timeline T{t}")).contains("(6 entries"));
    // forgotten, retired, expired and a forgotten ancestor are never listed nor counted; the count is exact on the next page
    c.execute("UPDATE memory SET state = 'forgotten', forget_root_id = ?1 WHERE id = ?1", [ids[1]]).unwrap();
    c.execute("UPDATE memory SET retired_ms = 1 WHERE id = ?1", [ids[2]]).unwrap();
    c.execute("UPDATE memory SET expires_ms = 1 WHERE id = ?1", [ids[3]]).unwrap();
    let page = said(c, "me", &format!("task timeline T{t}"));
    assert!(page.contains("(3 entries") && version_lines(&page).len() == 3, "{page}");
    for gone in [ids[1], ids[2], ids[3]] {
        assert!(!page.contains(&format!("- #{gone} ")), "{page}");
    }
    assert!(!page.contains("v1 work") && !page.contains("v2 work") && !page.contains("v3 work"), "withdrawn text is never shown: {page}");
    // a position after the last row is an empty page, never another task's rows
    let end = said(c, "me", &format!("task timeline T{t} after {}", ids[5]));
    assert!(version_lines(&end).is_empty() && !end.contains("more:"), "{end}");
    // closed, unknown, another worktree's and excluded tasks: the same short refusal, no count and no text
    let (far, _) = task(c, "elsewhere", "writer", "far work", None);
    said(c, "me", &format!("close task T{t}"));
    for line in [format!("task timeline T{t}"), format!("task timeline T{far}"), "task timeline T99999".to_string(), "task timeline \"far work\"".to_string()] {
        let out = said(c, "me", &line);
        assert!(out.contains("no open task") && version_lines(&out).is_empty() && !out.contains("versions") && !out.contains("far work"), "{line}: {out}");
    }
}

#[test]
fn an_analysis_names_the_exact_number_of_earlier_versions_and_the_timeline_that_lists_them() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, _) = task(c, "w", "writer", "v0 work", None);
    for i in 1..5 {
        advance(c, t, "w", &format!("v{i} work"));
    }
    session(c, "me", "w");
    for line in [format!("analyze previous session T{t}"), "analyze previous session".to_string()] {
        let out = said(c, "me", &line);
        assert!(out.contains("v4 work") && out.contains("4 earlier versions") && out.contains(&format!("task timeline T{t}")), "{line}: {out}");
        assert_eq!(selected(c, "me"), None);
    }
    // a task without earlier versions says nothing of history
    let (one, _) = task(c, "w", "writer", "alone", None);
    let out = said(c, "me", &format!("analyze previous session T{one}"));
    assert!(out.contains("alone") && !out.contains("earlier version") && !out.contains("timeline"), "{out}");
}

// ---- P8f U141–U143: a corrected citation, one entry in detail, one eligibility graph per read ----

/// Task T of worktree w whose head cites only the OLD revision of a decision, which a real correction then superseded (same chain, new id):
/// (task, head, old, new). The write path never links the new row.
fn cited_then_corrected(c: &Connection) -> (i64, i64, i64, i64) {
    let (t, head) = task(c, "w", "writer", "plan the cache", None);
    let old = insert_decision(c, "p", policy::next_seq(c).unwrap(), "cache-policy", "the old cache policy text", "", i64::MAX);
    c.execute("UPDATE memory SET chain_created_ms = 5 WHERE id = ?1", [old]).unwrap();
    link(c, head, old, Some("cache-policy"));
    c.execute("UPDATE memory SET state = 'superseded' WHERE id = ?1", [old]).unwrap();
    let new = insert_decision(c, "p", policy::next_seq(c).unwrap(), "cache-policy", "the corrected cache policy", "", i64::MAX);
    c.execute("UPDATE memory SET revision = 2, chain_created_ms = 5 WHERE id = ?1", [new]).unwrap();
    (t, head, old, new)
}

#[test]
fn a_correction_after_the_handoff_is_shown_once_as_the_current_decision_on_both_hosts_and_in_both_languages() {
    for host in [Host::Claude, Host::Codex] {
        let mut d = db();
        let c = &mut d.conn;
        let (t, head, old, new) = cited_then_corrected(c);
        session_on(c, host, "me", "w");
        for line in [format!("task timeline T{t}"), format!("작업 이력 T{t}")] {
            let out = said_on(c, host, "me", &line);
            assert_eq!(entry_ids(&out), [head, new], "{host:?} {line}: {out}");
            assert!(out.contains("(2 entries") && out.contains("the corrected cache policy") && out.contains("corrected"), "{out}");
            assert!(!out.contains("the old cache policy text") && !out.contains(&format!("#{old} ")), "the withdrawn wording is never shown: {out}");
        }
        // the original link is intact: the head still cites only the old row
        let linked: Vec<i64> = c.prepare("SELECT source_id FROM memory_source WHERE memory_id = ?1").unwrap().query_map([head], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(linked, [old]);
    }
}

#[test]
fn a_cited_decision_is_replaced_only_by_its_own_verified_chain_and_nothing_hidden_is_counted() {
    // each case: what is done to the corrected state, and whether the correction may then be shown
    type Case = (&'static str, &'static str, bool);
    let cases: [Case; 12] = [
        ("intact", "UPDATE memory SET revision = 2 WHERE id = :new", true),
        ("another chain of the same topic", "UPDATE memory SET chain_created_ms = 9 WHERE id = :new", false),
        ("another topic", "UPDATE memory SET topic_key = 'other-topic' WHERE id = :new", false),
        ("another project", "UPDATE memory SET project_id = 'q' WHERE id = :new", false),
        ("retired", "UPDATE memory SET decision_retired = 1 WHERE id = :new", false),
        ("expired", "UPDATE memory SET expires_ms = 1 WHERE id = :new", false),
        ("forgotten", "UPDATE memory SET state = 'forgotten', forget_root_id = :new WHERE id = :new", false),
        ("the cited row purged", "DELETE FROM memory WHERE id = :old", false),
        ("the cited row forgotten", "UPDATE memory SET state = 'forgotten', forget_root_id = :old WHERE id = :old", false),
        ("the link names no topic", "UPDATE memory_source SET source_topic = NULL WHERE source_id = :old", false),
        ("the link names another topic", "UPDATE memory_source SET source_topic = 'other-topic' WHERE source_id = :old", false),
        ("the link names the topic of a live decision on the same clock", "UPDATE memory_source SET source_topic = 'same-clock' WHERE source_id = :old", false),
    ];
    for (name, sql, shown) in cases {
        let mut d = db();
        let c = &mut d.conn;
        let (t, _, old, new) = cited_then_corrected(c);
        // an unrelated decision with the very same title and a repeated checkpoint title must not stand in either
        let twin = insert_decision(c, "p", policy::next_seq(c).unwrap(), "same-clock", "the corrected cache policy", "", i64::MAX);
        c.execute("UPDATE memory SET revision = 3, chain_created_ms = 5 WHERE id = ?1", [twin]).unwrap();
        c.execute_batch(&sql.replace(":new", &new.to_string()).replace(":old", &old.to_string())).unwrap();
        session_on(c, Host::Claude, "me", "w");
        let (ids, total) = history_walk(c, "me", t);
        assert_eq!(ids.contains(&new), shown, "{name}: {ids:?}");
        // a head that cites a forgotten row descends from it and is withdrawn with it
        let want = if name == "the cited row forgotten" { 0 } else if shown { 2 } else { 1 };
        assert_eq!(total, want, "{name}: only the visible entries are counted");
        assert!(!ids.contains(&old) && !ids.contains(&twin), "{name}: {ids:?}");
        let out = said(c, "me", &format!("task timeline T{t}"));
        assert!(!out.contains("the old cache policy text") && out.contains(&format!("({want} entries")), "{name}: {out}");
    }
}

#[test]
fn a_correction_belongs_to_the_task_that_cited_it_and_a_change_between_pages_is_counted_exactly() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, head, _, new) = cited_then_corrected(c);
    // another task of the same worktree and a task of another worktree that cite nothing: no decision leaks to them
    let (other, _) = task(c, "w", "writer", "plan the cache", None);
    let (far, _) = task(c, "elsewhere", "writer", "plan the cache", None);
    session_on(c, Host::Claude, "me", "w");
    assert!(said(c, "me", &format!("task timeline T{far}")).contains("no open task"));
    let out = said(c, "me", &format!("task timeline T{other}"));
    assert!(entry_ids(&out).len() == 1 && out.contains("(1 entries"), "T{other}: {out}");
    // more versions, then the correction disappears between two pages: the second page and its count are exact
    let mut ids = vec![head];
    for i in 0..9 {
        ids.push(advance(c, t, "w", &format!("step {i}")));
    }
    let first = said(c, "me", &format!("task timeline T{t}"));
    assert!(first.contains("(11 entries") && first.contains("3 more"), "{first}");
    c.execute("UPDATE memory SET state = 'forgotten', forget_root_id = id WHERE id = ?1", [new]).unwrap();
    let rest = said(c, "me", &format!("task timeline T{t} after {}", entry_ids(&first).last().unwrap()));
    assert!(rest.contains("(10 entries") && !rest.contains("more: ") && !rest.contains(&format!("#{new} ")), "{rest}");
    assert_eq!(entry_ids(&first).len() + entry_ids(&rest).len(), 11, "the page already read is not read again, the rest is what is left: {first} {rest}");
}

/// The recorded attempts of three versions of one repeated goal.
fn repeated_goal(c: &Connection) -> (i64, [i64; 3]) {
    let (t, v1) = task(c, "w", "writer", "parser fix", None);
    c.execute("UPDATE memory SET body = ?2 WHERE id = ?1", params![v1, r#"{"changed":[],"why":"","verified":["cargo test failed: X because Y"],"open":["o"],"next":["n"]}"#]).unwrap();
    let v2 = advance_with(c, t, "w", "parser fix", &["tried the cache, it did not help"]);
    let v3 = advance_with(c, t, "w", "parser fix", &[]);
    (t, [v1, v2, v3])
}

#[test]
fn an_explicit_detail_shows_only_the_recorded_attempts_of_that_entry_and_the_list_stays_short() {
    for host in [Host::Claude, Host::Codex] {
        let mut d = db();
        let c = &mut d.conn;
        let (t, [v1, v2, v3]) = repeated_goal(c);
        let (other, o1) = task(c, "w", "writer", "other work", None);
        c.execute("UPDATE memory SET body = ?2 WHERE id = ?1", params![o1, r#"{"changed":[],"why":"","verified":["SECRET of another task"],"open":["o"],"next":["n"]}"#]).unwrap();
        session_on(c, host, "me", "w");
        let list = said_on(c, host, "me", &format!("task timeline T{t}"));
        assert_eq!(entry_ids(&list), [v1, v2, v3], "{list}");
        assert!(!list.contains("cargo test failed") && !list.contains("did not help"), "the list carries labels only: {list}");
        for line in [format!("task timeline T{t} #{v1}"), format!("작업 이력 T{t} #{v1}")] {
            let out = said_on(c, host, "me", &line);
            assert!(out.contains("cargo test failed: X because Y") && out.contains("earlier") && out.contains(&format!("#{v1}")), "{host:?} {line}: {out}");
            assert!(out.contains("claude · ") && out.contains("main@"), "the origin and date are kept: {out}");
            assert!(!out.contains("did not help") && !out.contains("SECRET") && !out.contains(&format!("#{v2} ")), "{out}");
        }
        assert!(said_on(c, host, "me", &format!("task timeline T{t} #{v2}")).contains("did not help"));
        // the current entry says so; an entry with nothing recorded says that, and invents no reason
        let cur = said_on(c, host, "me", &format!("task timeline T{t} #{v3}"));
        assert!(cur.contains("current") && cur.contains("No attempts or results were recorded") && !cur.contains("failed because"), "{cur}");
        // reading history selects nothing and writes no receipt of a state
        assert_eq!(c.query_row::<Option<i64>, _, _>("SELECT task_id FROM session WHERE session_id = 'me'", [], |r| r.get(0)).unwrap(), None);
        assert!(ledger(c, "me").iter().all(|r| r.0.as_deref() == Some("list")), "{:?}", ledger(c, "me"));
        // another task's entry, an unknown id and a decision are the same short refusal, with no text and no count
        let dec = insert_decision(c, "p", policy::next_seq(c).unwrap(), "d", "a decision", "", i64::MAX);
        for id in [o1, 99_999, dec] {
            let out = said_on(c, host, "me", &format!("task timeline T{t} #{id}"));
            assert!(out.contains("not an available checkpoint entry") && !out.contains("SECRET") && !out.contains("entries"), "#{id}: {out}");
        }
        let out = said_on(c, host, "me", &format!("task timeline T{other} #{v1}"));
        assert!(out.contains("not an available checkpoint entry") && !out.contains("cargo test failed"), "{out}");
    }
}

#[test]
fn a_detail_is_judged_again_every_time_and_shows_nothing_withdrawn() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, [v1, v2, v3]) = repeated_goal(c);
    let (far, f1) = task(c, "elsewhere", "writer", "parser fix", None);
    c.execute("UPDATE memory SET body = ?2 WHERE id = ?1", params![f1, r#"{"changed":[],"why":"","verified":["cargo test failed: FAR"],"open":["o"],"next":["n"]}"#]).unwrap();
    session_on(c, Host::Claude, "me", "w");
    let ask = |c: &mut Connection, id: i64| said(c, "me", &format!("task timeline T{t} #{id}"));
    assert!(ask(c, v1).contains("cargo test failed: X because Y"));
    // another worktree's entry with the same goal and number space is never this task's
    let out = ask(c, f1);
    assert!(out.contains("not an available checkpoint entry") && !out.contains("FAR"), "{out}");
    assert!(said(c, "me", &format!("task timeline T{far} #{f1}")).contains("no open task"));
    // an entry whose ancestor was forgotten is withdrawn with it
    link(c, v2, v1, None);
    c.execute("UPDATE memory SET state = 'forgotten', forget_root_id = id WHERE id = ?1", [v1]).unwrap();
    for gone in [v1, v2] {
        let out = ask(c, gone);
        assert!(out.contains("not an available checkpoint entry") && !out.contains("cargo test failed") && !out.contains("did not help"), "#{gone}: {out}");
    }
    assert!(ask(c, v3).contains("No attempts or results were recorded"));
    // retired, expired, then a task that is no longer open
    c.execute("UPDATE memory SET retired_ms = 1 WHERE id = ?1", [v3]).unwrap();
    assert!(ask(c, v3).contains("not an available checkpoint entry"));
    c.execute("UPDATE memory SET retired_ms = NULL WHERE id = ?1", [v3]).unwrap();
    assert!(ask(c, v3).contains("No attempts"));
    said(c, "me", &format!("close task T{t}"));
    assert!(ask(c, v3).contains("no open task"));
}

#[test]
fn an_excluded_session_gets_no_history_and_a_malformed_or_stale_detail_is_never_a_control() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, [v1, ..]) = repeated_goal(c);
    session_on(c, Host::Claude, "me", "w");
    c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("exclude_session_{}", membaton::exclusion::digest(Host::Claude, "me"))]).unwrap();
    for line in [format!("task timeline T{t}"), format!("task timeline T{t} #{v1}")] {
        let out = said(c, "me", &line);
        assert!(!out.contains("cargo test failed") && !out.contains("entries"), "{out}");
    }
    for bad in ["task timeline T1 #0", "task timeline T1 #057", "task timeline T1 # 5", "task timeline T1 #5 6", "task timeline T1 #x", "task timeline T1 #5 after 4", "task timeline #5", "작업 이력 T1 #"] {
        assert_eq!(control::parse(bad), None, "{bad:?}");
    }
    // the typed action must carry its shape: a detail without an entry, or with a name for an entry, changes nothing
    let ses = reload(c, "me");
    for broken in [
        control::Control { action: control::Action::Detail, target: Some(control::Target::Task(t)), second: None, text: None, work: false },
        control::Control { action: control::Action::Detail, target: Some(control::Target::Task(t)), second: Some(control::Target::Name("x".into())), text: None, work: false },
    ] {
        assert!(taskctl::apply(c, &ses, &broken, None, T0).unwrap().notice.unwrap().contains("not complete"));
    }
}

/// Reference: the eligible entries of a task by the individual check, one `eligible_source` per candidate.
fn reference_entries(c: &Connection, t: i64) -> Vec<i64> {
    let mut st = c.prepare("SELECT id FROM memory WHERE task_id = ?1 AND kind = 'checkpoint' AND state IN ('active', 'superseded') AND retired_ms IS NULL AND expires_ms > ?2 ORDER BY id").unwrap();
    let ids: Vec<i64> = st.query_map(params![t, T0 + D], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    ids.into_iter().filter(|id| policy::eligible_source(c, "p", *id).unwrap().is_some()).collect()
}

#[test]
fn a_linked_history_gives_the_individual_answer_with_shared_cycles_missing_and_withdrawn_ancestors() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, first) = task(c, "w", "writer", "step 0", None);
    let mut ids = vec![first];
    // a shared old decision cited by every thirteenth version, and a task of another worktree on the same decision
    let live = insert_decision(c, "p", policy::next_seq(c).unwrap(), "shared", "a shared decision", "", T0 + 30 * D);
    let (other, foreign) = task(c, "z", "writer", "outside", None);
    link(c, foreign, live, Some("shared"));
    for i in 1..60 {
        let id = advance_linked(c, t, "w", &format!("step {i}"));
        if i % 13 == 0 {
            link(c, id, live, Some("shared"));
        }
        ids.push(id);
    }
    session_on(c, Host::Claude, "me", "w");
    session_on(c, Host::Codex, "far", "z");
    let check = |c: &mut Connection, what: &str| {
        let want = reference_entries(c, t);
        let (got, total) = history_walk(c, "me", t);
        let kept: Vec<i64> = got.iter().copied().filter(|id| want.contains(id)).collect();
        assert_eq!(kept, want, "{what}: the checkpoint entries and their order are the individual answer");
        assert_eq!(total, got.len(), "{what}: the exact count equals the entries listed");
        assert!(!got.contains(&foreign) && other > 0, "{what}: nothing of another worktree");
        got
    };
    assert_eq!(check(c, "fresh").len(), 61, "60 versions and the shared decision");
    // the shared decision forgotten: its descendants (every version that cites it, and all later ones) are withdrawn
    c.execute("UPDATE memory SET state = 'forgotten', forget_root_id = id WHERE id = ?1", [live]).unwrap();
    assert!(check(c, "shared forgotten").len() < 61);
    c.execute("UPDATE memory SET state = 'active' WHERE id = ?1", [live]).unwrap();
    assert_eq!(check(c, "restored").len(), 61);
    // an ancestor in the middle forgotten, then purged: forgotten blocks its descendants, a missing one ends its path
    c.execute("UPDATE memory SET state = 'forgotten', forget_root_id = id WHERE id = ?1", [ids[30]]).unwrap();
    let blocked = check(c, "ancestor");
    assert!(blocked.contains(&ids[29]) && !blocked.contains(&ids[31]) && !blocked.contains(&ids[59]), "{blocked:?}");
    c.execute("DELETE FROM memory WHERE id = ?1", [ids[30]]).unwrap();
    assert!(check(c, "purged").contains(&ids[59]));
    // duplicate and circular references, retired and expired versions
    link(c, ids[2], ids[10], None);
    link(c, ids[10], ids[2], None);
    link(c, ids[40], ids[2], None);
    c.execute("UPDATE memory SET retired_ms = 1 WHERE id = ?1", [ids[5]]).unwrap();
    c.execute("UPDATE memory SET expires_ms = 1 WHERE id = ?1", [ids[6]]).unwrap();
    let cyc = check(c, "cycles");
    assert!(cyc.contains(&ids[2]) && !cyc.contains(&ids[5]) && !cyc.contains(&ids[6]), "{cyc:?}");
    c.execute("UPDATE memory SET state = 'forgotten', forget_root_id = id WHERE id = ?1", [ids[10]]).unwrap();
    let hidden = check(c, "cycle hidden");
    assert!(!hidden.contains(&ids[2]) && !hidden.contains(&ids[40]), "{hidden:?}");
    // the same graph read for the other host's session on its own worktree sees nothing of this task
    assert!(said_on(c, Host::Codex, "far", &format!("task timeline T{t}")).contains("no open task"));
    assert!(said_on(c, Host::Codex, "far", &format!("task timeline T{other}")).contains("History of task"));
}

/// A checkpoint of task T whose recorded attempts repeat a decision's old wording, citing decision `d` (topic "cache-policy").
fn relying(c: &Connection, d: i64) -> (i64, i64) {
    let (t, head) = task(c, "w", "writer", "plan the cache", None);
    c.execute("UPDATE memory SET body = ?2 WHERE id = ?1", params![head, r#"{"changed":[],"why":"","verified":["OLD WORDING: always use the cache"],"open":["o"],"next":["n"]}"#]).unwrap();
    link(c, head, d, Some("cache-policy"));
    (t, head)
}

#[test]
fn a_detail_withholds_what_relied_on_a_decision_that_is_not_current_and_keeps_the_safe_labels() {
    // each case: what became of the cited decision; the recorded attempts show only while it is current and provable
    let cases = [
        ("current", "SELECT 1", true),
        ("superseded by a correction", "UPDATE memory SET state = 'superseded' WHERE id = :d", false),
        ("deleted", "DELETE FROM memory WHERE id = :d", false),
        ("expired", "UPDATE memory SET expires_ms = 1 WHERE id = :d", false),
        ("retired", "UPDATE memory SET decision_retired = 1 WHERE id = :d", false),
    ];
    for (name, sql, shown) in cases {
        let mut db = db();
        let c = &mut db.conn;
        let d = insert_decision(c, "p", policy::next_seq(c).unwrap(), "cache-policy", "the cache policy", "", i64::MAX);
        let (t, head) = relying(c, d);
        // a later version of the same task that cites the head carries the same dependence
        let next = advance_with(c, t, "w", "plan the cache", &["OLD WORDING: always use the cache"]);
        link(c, next, head, None);
        c.execute_batch(&sql.replace(":d", &d.to_string())).unwrap();
        session_on(c, Host::Claude, "me", "w");
        for id in [head, next] {
            let out = said(c, "me", &format!("task timeline T{t} #{id}"));
            assert_eq!(out.contains("OLD WORDING"), shown, "{name} #{id}: {out}");
            assert!(shown || out.contains("withheld") && out.contains(&format!("#{id}")), "{name} #{id}: {out}");
            assert!(out.contains("entry"), "{name}: the reference stays: {out}");
        }
        // the list keeps its labels and never carries the wording
        let list = said(c, "me", &format!("task timeline T{t}"));
        assert!(entry_ids(&list).contains(&head) && entry_ids(&list).contains(&next) && !list.contains("OLD WORDING"), "{name}: {list}");
    }
}

#[test]
fn a_decision_cited_only_by_an_ineligible_version_is_neither_listed_nor_counted() {
    let mut db = db();
    let c = &mut db.conn;
    let d = insert_decision(c, "p", policy::next_seq(c).unwrap(), "cache-policy", "the cache policy", "", i64::MAX);
    let (t, v1) = task(c, "w", "writer", "plan the cache", None);
    link(c, v1, d, Some("cache-policy"));
    let head = advance(c, t, "w", "plan the cache");
    let gone = insert_decision(c, "p", policy::next_seq(c).unwrap(), "gone", "withdrawn", "", i64::MAX);
    c.execute("UPDATE memory SET state = 'forgotten', forget_root_id = id WHERE id = ?1", [gone]).unwrap();
    session_on(c, Host::Claude, "me", "w");
    assert_eq!(history_walk(c, "me", t), (vec![d, v1, head], 3));
    // the only version that cites the decision loses its footing: it goes, and the decision it alone cited goes with it
    link(c, v1, gone, None);
    assert_eq!(history_walk(c, "me", t), (vec![head], 1));
    // a second, eligible version citing the decision brings it back (once)
    link(c, head, d, Some("cache-policy"));
    assert_eq!(history_walk(c, "me", t), (vec![d, head], 2));
}

// ---- P8f: a task answer is announced only with its block, and one question is asked once ----

/// The user-only status of a task answer that says its block was shown.
fn claims(out: &str) -> bool {
    ["open tasks listed.", "task history listed.", "task entry shown.", "choose one by its number.", "Use a task number."].iter().any(|n| out.contains(n))
}

fn count(c: &Connection, sid: &str, source: Option<&str>, state: &str) -> usize {
    ledger(c, sid).iter().filter(|r| r.0.as_deref() == source && r.2 == state).count()
}

#[test]
fn a_task_answer_is_announced_only_with_its_block_after_a_missed_range_and_the_range_is_sent_once_later() {
    let mut bad = Vec::new();
    for host in [Host::Claude, Host::Codex] {
        // a large missed range (everything the answer could hold) and a small one (room for both)
        for (items, large) in [(150, true), (3, false)] {
            for case in ["list", "timeline", "detail", "choose", "ambig"] {
                let mut d = db();
                let c = &mut d.conn;
                let (t, h) = crowded(c, items);
                for i in 0..8 {
                    task(c, "w", "other", &format!("another task {i}"), Some("a name shared by tasks"));
                }
                let s = Settings { prompt_delta_max_items: items as u32, ..Default::default() };
                let ses = session_on(c, host, "me", "w");
                let (query, marker, source) = match case {
                    "list" => ("list tasks".to_string(), "a name shared by tasks", "list"),
                    "timeline" => (format!("작업 이력 T{t}"), "History of task T", "list"),
                    "detail" => (format!("task timeline T{t} #{h}"), "v0 xxxxx", "list"),
                    "choose" => ("이어서".to_string(), "Open tasks to choose from", "choose"),
                    _ => ("continue \"a name shared by tasks\"".to_string(), "Open tasks to choose from", "ambig"),
                };
                let tag = format!("{host:?} {items} {case}");
                let first = say_with(c, &ses, Some("continue T9999999"), &s, None);
                assert!(first.output.contains("decision 000"), "{tag}");
                assert_eq!(inject::ack(c, host, "me", first.seq.unwrap()).unwrap(), first.seq);
                // the host lost it after the acknowledgment: the range is missed again
                assert_eq!(c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND kind = 'prompt' AND source IS NULL AND state = 'pending'", []).unwrap(), 1, "{tag}");
                let b = say_with(c, &ses, Some(&query), &s, None).output;
                assert!(inject::host_fits(host, &b), "{tag}: the whole answer fits the host");
                // the status says what the answer holds, and it holds the asked block
                if !(b.contains(marker) && claims(&b)) {
                    bad.push(format!("{tag}: shown {} claimed {}", b.contains(marker), claims(&b)));
                    continue;
                }
                assert_eq!(count(c, "me", Some(source), "pending"), 1, "{tag}: one receipt, for what was sent");
                assert_eq!(selected(c, "me"), None, "{tag}");
                // a range that fits beside the answer goes first, as before; one that does not waits for the next prompt
                if !large {
                    assert!(b.find("decision 000") < b.find(marker), "{tag}: a range that fits goes first");
                }
                // the next ordinary prompt sends the missed range, once, and no second question or list
                let next = say_with(c, &ses, None, &s, None).output;
                assert_eq!(b.matches("decision 000").count() + next.matches("decision 000").count(), 1, "{tag}");
                assert!(!next.contains(marker), "{tag}: a list is never sent again: {next}");
                assert_eq!(count(c, "me", None, "missed") + count(c, "me", None, "resent"), 1, "{tag}");
            }
        }
    }
    assert!(bad.is_empty(), "a task answer was announced without its block, or not announced with it: {bad:#?}");
}

#[test]
fn a_late_start_never_displaces_the_history_detail_or_analysis_count_that_was_asked_for() {
    for host in [Host::Claude, Host::Codex] {
        let mut d = db();
        let c = &mut d.conn;
        let (t, h) = crowded(c, 200);
        advance_linked(c, t, "w", "new main work");
        let git = scope::GitState::new("main", Some(sha('a')));
        let s = Settings { session_start_max_tokens: 5000, session_start_decisions: 200, ..Default::default() };
        for (sid, query, marker) in [
            ("history", format!("task timeline T{t}"), "History of task T"),
            ("detail", format!("작업 이력 T{t} #{h}"), "v0 xxxxx"),
            ("analysis", format!("analyze previous session T{t}"), "1 earlier versions"),
        ] {
            let ses = session_on(c, host, sid, "w");
            let out = say_with(c, &ses, Some(&query), &s, Some(&git)).output;
            let tag = format!("{host:?} {sid}");
            assert!(inject::host_fits(host, &out), "{tag}");
            assert!(out.contains(marker), "{tag}: the asked answer is in the reply: {out}");
            assert_eq!(count(c, sid, Some("list"), "pending"), 1, "{tag}: its receipt");
            assert!(sid != "analysis" || out.contains("Goal: new main work"), "{tag}: the analysed state is there too");
            assert_eq!(selected(c, sid), None, "{tag}");
            // the start is never lost to it: delivered now (with less) or at the next prompt
            let next = say_with(c, &ses, None, &s, Some(&git)).output;
            let starts = ledger(c, sid).iter().filter(|r| r.0.is_none() && r.2 != "withdrawn").count();
            assert!(starts >= 1 && !next.contains(marker), "{tag}: start rows {starts}: {next}");
        }
    }
}

/// The analysis of task T3's earlier session whose saved state fills the answer up to a few characters, for each size around the limit: the
/// status says what the reply holds, never more.
#[test]
fn an_analysis_status_and_its_earlier_version_count_say_what_the_fitted_reply_holds() {
    for (host, unit, sizes) in [(Host::Claude, "x", (7800..9000).step_by(25).collect::<Vec<_>>()), (Host::Codex, "가", (1500..2200).step_by(20).collect::<Vec<_>>())] {
        let mut d = db();
        let c = &mut d.conn;
        let (t, _) = task(c, "w", "writer", "a goal", None);
        advance_linked(c, t, "w", "a goal");
        let head: i64 = c.query_row("SELECT head_id FROM task WHERE id = ?1", [t], |r| r.get(0)).unwrap();
        let ses = session_on(c, host, "me", "w");
        let (mut with_count, mut without) = (0, 0);
        for n in sizes {
            let body = format!(r#"{{"changed":[],"why":"","verified":[],"open":["{}"],"next":["n"]}}"#, unit.repeat(n));
            c.execute("UPDATE memory SET body = ?2 WHERE id = ?1", params![head, body]).unwrap();
            let out = say_with(c, &ses, Some(&format!("analyze previous session T{t}")), &Settings::default(), None).output;
            let tag = format!("{host:?} {n}");
            let (block, count_line, says_shown) = (out.contains("Goal: a goal"), out.contains("1 earlier versions"), out.contains("saved state is shown for analysis"));
            assert!(inject::host_fits(host, &out), "{tag}");
            // the claim and the block go together; the count is never dropped without saying so
            assert_eq!(block, says_shown || out.contains("could not be verified"), "{tag}: {out}");
            assert!(!block && !count_line || block, "{tag}: no count without its analysis");
            assert!(!block || count_line || out.contains("count of earlier versions did not fit"), "{tag}: the count is shown or its omission is said: {out}");
            assert!(block || out.contains("does not fit") || out.contains("no earlier session"), "{tag}: an analysis that is not there is not claimed: {out}");
            (with_count, without) = (with_count + usize::from(count_line), without + usize::from(block && !count_line));
        }
        assert!(with_count > 0, "{host:?}: the range reaches replies that hold both");
    }
}

fn blocks_of(out: &str) -> usize {
    out.matches("Open tasks to choose from").count()
}

#[test]
fn a_missed_question_is_asked_once_and_never_after_new_work_while_a_later_request_may_ask_again() {
    for host in [Host::Claude, Host::Codex] {
        for (case, line, expected) in [("explicit", Some("이어서"), 1), ("normal", None, 1), ("new", Some("새 작업"), 0), ("picked", Some("continue T1"), 0)] {
            let mut d = db();
            let c = &mut d.conn;
            task(c, "w", "writer", "work A", None);
            task(c, "w", "writer", "work B", None);
            let ses = session_on(c, host, "me", "w");
            assert_eq!(blocks_of(&say(c, &ses, Some("continue"), Some(&rid(1))).output), 1);
            assert_eq!(c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'choose' AND state = 'pending'", []).unwrap(), 1);
            let b = say(c, &ses, line, Some(&rid(2))).output;
            let tag = format!("{host:?} {case}");
            assert_eq!(blocks_of(&b), expected, "{tag}: {b}");
            assert_eq!(count(c, "me", Some("choose"), "pending"), expected, "{tag}: a receipt for every block sent and no other live one");
            assert_eq!(selected(c, "me").unwrap_or(0).signum(), match case { "new" => -1, "picked" => 1, _ => 0 }, "{tag}");
            assert_eq!(blocks_of(&say(c, &ses, None, None).output), 0, "{tag}: nothing is asked again");
        }
        // after new work a later explicit request asks a fresh question; if that one is missed it is asked once more, though the boundary is stored
        let mut d = db();
        let c = &mut d.conn;
        task(c, "w", "writer", "work A", None);
        task(c, "w", "writer", "work B", None);
        let ses = session_on(c, host, "me", "w");
        say(c, &ses, Some("continue"), Some(&rid(1)));
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'choose'", []).unwrap();
        say(c, &ses, Some("새 작업"), Some(&rid(2)));
        assert_eq!(blocks_of(&say(c, &ses, Some("continue"), Some(&rid(3))).output), 1, "{host:?}: a fresh question after the boundary");
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'choose' AND state = 'pending'", []).unwrap();
        assert!(selected(c, "me").unwrap() < 0);
        assert_eq!(blocks_of(&say(c, &ses, None, None).output), 1, "{host:?}: that question is still asked while it is open");
        assert_eq!(count(c, "me", Some("choose"), "missed"), 0);
        // the question is still pending when new work is applied and only becomes missed afterwards: it is obsolete all the same, and a fresh
        // question asked after the boundary keeps its retry, also when it becomes missed late
        let mut d = db();
        let c = &mut d.conn;
        task(c, "w", "writer", "work A", None);
        task(c, "w", "writer", "work B", None);
        let ses = session_on(c, host, "me", "w");
        say(c, &ses, Some("continue"), Some(&rid(1)));
        assert_eq!(count(c, "me", Some("choose"), "pending"), 1);
        say(c, &ses, Some("새 작업"), Some(&rid(2)));
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'choose' AND state = 'pending'", []).unwrap();
        assert_eq!(blocks_of(&say(c, &ses, None, None).output), 0, "{host:?}: a question of before the boundary is not revived");
        assert_eq!(count(c, "me", Some("choose"), "missed") + count(c, "me", Some("choose"), "pending"), 0, "{host:?}");
        assert_eq!(blocks_of(&say(c, &ses, Some("continue"), Some(&rid(3))).output), 1, "{host:?}: a fresh question after the boundary");
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'choose' AND state = 'pending'", []).unwrap();
        assert_eq!(blocks_of(&say(c, &ses, None, None).output), 1, "{host:?}: its retry after the boundary");
        assert_eq!(blocks_of(&say(c, &ses, None, None).output), 0, "{host:?}: and once");
        // new work again with no checkpoint written since (a second, distinct request) still ends a question asked in between
        let mut d = db();
        let c = &mut d.conn;
        task(c, "w", "writer", "work A", None);
        task(c, "w", "writer", "work B", None);
        let ses = session_on(c, host, "me", "w");
        say(c, &ses, Some("새 작업"), Some(&rid(1)));
        assert_eq!(blocks_of(&say(c, &ses, Some("continue"), Some(&rid(2))).output), 1);
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'choose' AND state = 'pending'", []).unwrap();
        say(c, &ses, Some("new task"), Some(&rid(3)));
        assert_eq!(blocks_of(&say(c, &ses, None, None).output), 0, "{host:?}: the second new work ended the question");
        assert_eq!(blocks_of(&say(c, &ses, Some("continue"), Some(&rid(4))).output), 1, "{host:?}: a fresh resume after it asks again");
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'choose' AND state = 'pending'", []).unwrap();
        assert_eq!(blocks_of(&say(c, &ses, None, None).output), 1, "{host:?}: and its retry");
        // two missed copies of one question are one block; a refused repeat of the same request is no second block
        let mut d = db();
        let c = &mut d.conn;
        task(c, "w", "writer", "work A", None);
        task(c, "w", "writer", "work B", None);
        let ses = session_on(c, host, "me", "w");
        say(c, &ses, Some("continue"), Some(&rid(1)));
        c.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'choose'", []).unwrap();
        let at = policy::next_seq(c).unwrap();
        c.execute(
            "INSERT INTO delivery(host, session_id, nonce, kind, source, attempt, served_ms, due_ms, state, rowid) SELECT host, session_id, 'copy' || nonce, kind, source, attempt, served_ms, due_ms, 'missed', ?1 FROM delivery WHERE source = 'choose'",
            [at],
        )
        .unwrap();
        let again = say(c, &ses, Some("continue"), Some(&rid(1))).output;
        assert_eq!(blocks_of(&again), 1, "{host:?}: a refused repeat leaves the one replay: {again}");
        assert_eq!(count(c, "me", Some("choose"), "missed"), 0, "{host:?}: no copy waits to ask again");
        assert_eq!(count(c, "me", Some("choose"), "pending"), 1, "{host:?}");
    }
}
