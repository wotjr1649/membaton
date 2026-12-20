//! 0020 P2 (spec 2): the readers that decide what is newest work answer in work order, a drain of late rows (more rows than any
//! read window, written after the newest work for older work) never outranks it, and the readers that stay in write order
//! (list, delta and its cursor, the task timeline, receipt numbers) do not change. Synthetic rows only, with inert marker goals.
use crate::common;
use common::*;
use membaton::control;
use membaton::inject::{self, Ask, PromptCtx, StartCtx};
use membaton::policy::{self, CheckpointInput, Trust};
use membaton::scope::{self, Host, Session};
use membaton::settings::Settings;
use rusqlite::{Connection, params};

/// More late rows than any read window: the start index names 3 tasks and an analysis reads 8 rows.
const LATE: i64 = 12;
const M: i64 = 60_000;

fn session(c: &Connection, host: Host, sid: &str, wt: &str) -> Session {
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq)
         VALUES (?1, ?2, ?3, 'p', 'x', 0, 0, 0, 0)",
        params![host.as_str(), sid, wt],
    )
    .unwrap();
    scope::load_session(c, host, sid).unwrap().unwrap()
}

/// The summarizer's write of finished (or, with `open`, unfinished) work whose work time is `work`, written at `w`: its id.
fn write(c: &mut Connection, sess: &str, goal: &str, open: bool, work: i64, w: i64) -> i64 {
    let g = gs("main", Some('a'));
    let eid = format!("sum-{goal}");
    let input = CheckpointInput { event_id: Some(&eid), open: if open { &["more"] } else { &[] }, work_ms: Some(work), ..cp(goal, &[]) };
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let out = policy::write_summary_in(&tx, &origin(Trust::Agent, sess, &g), &input, &Settings::default(), w, &[], &[], None).unwrap();
    tx.commit().unwrap();
    written(out).0
}

/// The late rows of a drain: written after the newest work, each for older work than the one before it.
fn drain(c: &mut Connection, open: bool) -> Vec<i64> {
    (0..LATE).map(|i| write(c, &format!("late{i}"), &format!("late-{i}"), open, T0 + 3 * H - i * 10 * M, T0 + 7 * H + i * M)).collect()
}

fn start(c: &mut Connection, ses: &Session) -> String {
    inject::session_start(c, &StartCtx { session: ses, git: &gs("main", Some('a')), settings: &Settings::default() }, Default::default(), None, None, false, T0 + 8 * H).unwrap()
}

fn said(c: &mut Connection, ses: &Session, line: &str) -> String {
    let s = Settings::default();
    let cx = PromptCtx { session: ses, settings: &s, git: None, record: Default::default() };
    let ctl = control::parse(line);
    inject::prompt_answer_with(c, &cx, T0 + 12 * H, None, &Ask { ctl: ctl.as_ref(), rid: None, sub: false, ..Default::default() }).unwrap().output
}

// ---- the readers in work order ----

#[test]
fn work_order_the_start_index_names_the_newest_open_work_not_the_rows_written_last() {
    let mut d = db();
    let c = &mut d.conn;
    for (i, goal) in ["new-a", "new-b", "new-c"].into_iter().enumerate() {
        write(c, &format!("w{i}"), goal, true, T0 + (6 - i as i64) * H, T0 + 6 * H);
    }
    drain(c, true);
    let me = session(c, Host::Claude, "me", "w");
    let text = start(c, &me);
    let at = |g: &str| text.find(g).unwrap_or_else(|| panic!("{g} missing: {text}"));
    assert!(at("new-a") < at("new-b") && at("new-b") < at("new-c"), "newest work first: {text}");
    assert!(!text.contains("late-"), "no late row of the drain is named: {text}");
    assert!(text.contains(&format!("{} more open tasks", LATE)), "{text}");
}

#[test]
fn work_order_a_previous_session_analysis_reads_the_newest_work_not_the_row_written_last() {
    let mut d = db();
    let c = &mut d.conn;
    write(c, "writer", "newest-work", false, T0 + 6 * H, T0 + 6 * H);
    drain(c, false);
    let me = session(c, Host::Claude, "me", "w");
    let out = said(c, &me, "analyze previous session");
    assert!(out.contains("Goal: newest-work") && !out.contains("late-"), "{out}");
}

// ---- unchanged: write order where the change feed and the record order are meant ----

#[test]
fn work_order_list_and_its_pages_stay_in_write_order_with_work_dates_shown() {
    let mut d = db();
    let c = &mut d.conn;
    let first = write(c, "writer", "newest-work", false, T0 + 6 * H, T0 + 6 * H);
    let late = drain(c, false);
    let want: Vec<i64> = late.iter().rev().copied().chain([first]).collect();
    let (_, rows) = policy::list(c, "p", false, T0 + 9 * H).unwrap();
    assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), want, "newest write first");
    let s = Settings::default();
    let (mut seen, mut before) = (Vec::new(), None);
    loop {
        let (_, page, more) = policy::list_page(c, "p", false, T0 + 9 * H, before, 5, &s).unwrap();
        seen.extend(page.iter().map(|r| r.id));
        match (more, page.last()) {
            (true, Some(last)) => before = Some(last.seq),
            _ => break,
        }
    }
    assert_eq!(seen, want, "the pages walk the same order, each row once");
}

#[test]
fn work_order_the_delta_and_its_cursor_follow_the_write_order() {
    let mut d = db();
    let me = session(&d.conn, Host::Codex, "me", "w");
    let newest = write(&mut d.conn, "writer", "newest-work", false, T0 + 6 * H, T0 + 6 * H);
    let late_head = write(&mut d.conn, "writer2", "late-head", false, T0 + H, T0 + 7 * H);
    select_head(&d.conn, "codex", "me", late_head);
    // the reader has seen everything up to the newest work's row: a row written after it is news, whatever its work time
    let cursor = row(&d.conn, newest).seq;
    d.conn.execute("UPDATE session SET cursor_seq = ?1 WHERE session_id = 'me'", [cursor]).unwrap();
    let s = Settings::default();
    let a = inject::prompt_answer(&mut d.conn, &PromptCtx { session: &me, settings: &s, git: None, record: Default::default() }, T0 + 8 * H).unwrap();
    assert!(a.output.contains("Goal: late-head"), "{}", a.output);
    assert_eq!(a.seq, Some(row(&d.conn, late_head).seq), "served up to its write position");
    inject::ack(&d.conn, Host::Codex, "me", a.seq.unwrap()).unwrap();
    let again = inject::prompt_answer(&mut d.conn, &PromptCtx { session: &me, settings: &s, git: None, record: Default::default() }, T0 + 8 * H).unwrap();
    assert_eq!(again.seq, None, "nothing is news after the ack");
}

#[test]
fn work_order_a_task_timeline_stays_in_write_order_when_the_work_times_run_the_other_way() {
    let mut d = db();
    let c = &mut d.conn;
    let g = gs("main", Some('a'));
    let (mut ids, mut task) = (Vec::new(), 0);
    for i in 0..5 {
        let (eid, goal, sources): (String, String, Vec<i64>) = (format!("sum-step-{i}"), format!("step-{i}"), ids.last().map(|x| vec![*x]).unwrap_or_default());
        let input = CheckpointInput { event_id: Some(&eid), open: &["more"], work_ms: Some(T0 + (i + 1) * H), ..cp(&goal, &sources) };
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        let cont = ids.last().map(|h| policy::Cont { task, head: *h });
        let out = policy::write_summary_in(&tx, &origin(Trust::Agent, "writer", &g), &input, &Settings::default(), T0 + 6 * H + i * M, &[], &[], cont).unwrap();
        tx.commit().unwrap();
        let id = written(out).0;
        if i == 0 {
            task = c.query_row("SELECT id FROM task WHERE head_id = ?1", [id], |r| r.get(0)).unwrap();
        }
        ids.push(id);
    }
    // a history that predates the change has work times that do not follow the write order: they must not reorder it
    c.execute("UPDATE memory SET occurred_ms = ?1 - seq WHERE kind = 'checkpoint'", [T0 + 5 * H]).unwrap();
    let me = session(c, Host::Claude, "me", "w");
    let out = said(c, &me, &format!("task timeline T{task}"));
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let text = v["hookSpecificOutput"]["additionalContext"].as_str().unwrap_or_default().to_string();
    let shown: Vec<i64> = text.lines().filter(|l| l.starts_with("- #")).map(|l| l[3..].split(' ').next().unwrap().parse().unwrap()).collect();
    assert_eq!(shown, ids, "oldest first in the order the versions were written: {text}");
}
