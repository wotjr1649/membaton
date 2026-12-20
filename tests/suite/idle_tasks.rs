//! 0020 P7 (spec 8, plan P7): the idle closing of open tasks nobody touched. `task.touched_ms` is set by a served selection, a rename and a
//! grouping, and the tick closes an untouched open task whose head has had no successor for `retention.task_idle`. Synthetic data only.
#![cfg(debug_assertions)]
use crate::common;
use common::*;
use membaton::control;
use membaton::core::Core;
use membaton::inject::{self, Ask};
use membaton::policy::{self, PruneOutcome, Trust};
use membaton::scope::{self, Host, Session};
use membaton::settings::{self, Settings};
use rusqlite::{Connection, params};
use serde_json::json;

// ---- touches (library level, as tests/suite/tasks.rs) ----

fn session(c: &Connection, sid: &str, wt: &str) -> Session {
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq)
         VALUES ('claude', ?1, ?2, 'p', 'x', 0, 0, 0, 0)",
        params![sid, wt],
    )
    .unwrap();
    scope::load_session(c, Host::Claude, sid).unwrap().unwrap()
}

/// An open task of `wt`: an unfinished checkpoint holding the protected position (work time `occurred`) and its task, with `touched` as given.
fn task_at(c: &Connection, wt: &str, goal: &str, occurred: i64, head_expires: i64, touched: Option<i64>) -> (i64, i64) {
    let seq = policy::next_seq(c).unwrap();
    let body = r#"{"changed":[],"why":"","verified":[],"open":["o"],"next":["n"]}"#;
    let (norm, fts) = membaton::search::index_row(goal, "");
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id,
           branch, head_sha, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, 'p', ?2, 'checkpoint', ?3, ?4, ?5, ?6, 'agent', 1, ?7, 'claude', 'writer', 'main', ?8, ?7, ?7, ?7, ?9)",
        params![seq, wt, goal, body, norm, fts, occurred, sha('a'), policy::HELD_EXPIRES],
    )
    .unwrap();
    let head = c.last_insert_rowid();
    c.execute("INSERT INTO task(created_ms, head_id, head_expires_ms, touched_ms) VALUES (?1, ?2, ?3, ?4)", params![occurred, head, head_expires, touched]).unwrap();
    let t = c.last_insert_rowid();
    c.execute("UPDATE memory SET task_id = ?2 WHERE id = ?1", params![head, t]).unwrap();
    (t, head)
}

fn task(c: &Connection, wt: &str, goal: &str) -> (i64, i64) {
    task_at(c, wt, goal, T0, T0 + 30 * D, None)
}

fn say(c: &mut Connection, sid: &str, line: Option<&str>) -> String {
    let ses = scope::load_session(c, Host::Claude, sid).unwrap().unwrap();
    let s = Settings::default();
    let cx = inject::PromptCtx { session: &ses, settings: &s, git: None, record: Default::default() };
    let ctl = line.and_then(control::parse);
    inject::prompt_answer_with(c, &cx, T0 + D, None, &Ask { ctl: ctl.as_ref(), rid: None, sub: false, ..Default::default() }).unwrap().output
}

fn touched(c: &Connection, t: i64) -> Option<i64> {
    c.query_row("SELECT touched_ms FROM task WHERE id = ?1", [t], |r| r.get(0)).unwrap()
}

fn selected(c: &Connection, sid: &str) -> Option<i64> {
    c.query_row("SELECT task_id FROM session WHERE session_id = ?1", [sid], |r| r.get(0)).unwrap()
}

#[test]
fn a_served_selection_touches_exactly_the_task_it_selected_whoever_selects_it() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, _) = task(c, "w", "alpha work");
    let (b, _) = task(c, "w", "beta work");
    let (e, _) = task(c, "w", "epsilon work");
    session(c, "me", "w");
    session(c, "you", "w");
    assert!(say(c, "me", Some(&format!("continue T{b}"))).contains(&format!("task T{b} is selected")));
    assert_eq!((touched(c, a), touched(c, b), touched(c, e)), (None, Some(T0 + D), None));
    // a selection by another session counts for the task all the same
    assert!(say(c, "you", Some(&format!("continue T{a}"))).contains(&format!("task T{a} is selected")));
    assert_eq!((touched(c, a), touched(c, b), touched(c, e)), (Some(T0 + D), Some(T0 + D), None));
}

#[test]
fn a_single_open_task_chosen_on_continue_is_touched() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, _) = task(c, "w", "the only work");
    session(c, "me", "w");
    assert_eq!(touched(c, t), None);
    assert!(say(c, "me", Some("이어서")).contains(&format!("task T{t} is selected")));
    assert_eq!(touched(c, t), Some(T0 + D));
}

#[test]
fn the_handoff_recheck_touches_the_task_it_selects() {
    let mut d = db();
    let c = &mut d.conn;
    session(c, "src", "w");
    c.execute("UPDATE session SET pending_ms = 1, turn_open = 0, stop_seq = 7 WHERE session_id = 'src'", []).unwrap();
    session(c, "me", "w");
    assert!(say(c, "me", Some("이어서")).contains("still being written"));
    let (t, head) = task(c, "w", "the late handoff");
    c.execute("UPDATE memory SET session_id = 'src' WHERE id = ?1", [head]).unwrap();
    membaton::taskctl::resolve_intents(c, "claude", "src", 7, head).unwrap();
    assert_eq!(touched(c, t), None, "the arrival of a handoff touches nothing");
    let out = say(c, "me", None);
    assert!(out.contains(&format!("task T{t} is selected")), "{out}");
    assert_eq!(touched(c, t), Some(T0 + D));
}

#[test]
fn a_rename_and_a_grouping_touch_the_tasks_they_change_and_a_refused_one_touches_nothing() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, _) = task(c, "w", "alpha");
    let (b, _) = task(c, "w", "beta");
    let (e, _) = task(c, "w", "epsilon");
    let (f, _) = task(c, "w", "phi");
    session(c, "me", "w");
    // refused: an empty name, the same task twice
    say(c, "me", Some(&format!("rename task T{a} \"\"")));
    say(c, "me", Some(&format!("group tasks T{a} T{a}")));
    assert_eq!([a, b, e, f].map(|t| touched(c, t)), [None; 4]);
    assert!(say(c, "me", Some(&format!("rename task T{a} \"new name\""))).contains("renamed"));
    assert_eq!([a, b, e, f].map(|t| touched(c, t)), [Some(T0 + D), None, None, None]);
    assert!(say(c, "me", Some(&format!("group tasks T{b} T{e}"))).contains("grouped"));
    assert_eq!([a, b, e, f].map(|t| touched(c, t)), [Some(T0 + D), Some(T0 + D), Some(T0 + D), None]);
    // a task joining an existing group is touched too
    assert!(say(c, "me", Some(&format!("group tasks T{f} T{b}"))).contains("grouped"));
    assert_eq!(touched(c, f), Some(T0 + D));
}

#[test]
fn ungroup_split_analyze_list_timeline_detail_and_close_touch_nothing() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, ha) = task(c, "w", "alpha work");
    let (b, _) = task(c, "w", "beta work");
    let (e, _) = task(c, "w", "epsilon work");
    c.execute("UPDATE task SET group_id = 99 WHERE id IN (?1, ?2)", [a, b]).unwrap();
    session(c, "me", "w");
    for line in [
        format!("ungroup task T{b}"),
        format!("split task T{a}"),
        format!("split task T{e}"),
        "analyze previous session".to_string(),
        "list open tasks".to_string(),
        format!("task timeline T{a}"),
        format!("task timeline T{a} #{ha}"),
        format!("close task T{e}"),
    ] {
        say(c, "me", Some(&line));
        assert_eq!([a, b, e].map(|t| touched(c, t)), [None; 3], "{line}");
    }
    assert!(say(c, "me", None).len() < 4000);
    assert_eq!([a, b, e].map(|t| touched(c, t)), [None; 3], "an ordinary prompt");
}

#[test]
fn a_selection_that_could_not_be_sent_is_reverted_and_never_touched_and_a_placed_one_stays_touched() {
    let mut d = db();
    let c = &mut d.conn;
    let (t, head) = task(c, "w", "the heavy work");
    session(c, "me", "w");
    // a state no answer can hold: the request is not accepted, the selection is put back, and nothing was touched
    c.execute("UPDATE memory SET title = ?2 WHERE id = ?1", params![head, "x".repeat(40_000)]).unwrap();
    let out = say(c, "me", Some(&format!("continue T{t}")));
    assert!(!out.contains(&format!("task T{t} is selected")), "{}", &out[..out.len().min(300)]);
    assert_eq!(selected(c, "me"), None);
    assert_eq!(touched(c, t), None);
    // the same request when it fits: served, selected and touched for good
    c.execute("UPDATE memory SET title = 'the heavy work' WHERE id = ?1", [head]).unwrap();
    assert!(say(c, "me", Some(&format!("continue T{t}"))).contains(&format!("task T{t} is selected")));
    assert_eq!((selected(c, "me"), touched(c, t)), (Some(t), Some(T0 + D)));
    // no later look clears it: a split of new work, an ungroup, an ordinary prompt
    say(c, "me", Some("new work"));
    say(c, "me", None);
    assert_eq!(touched(c, t), Some(T0 + D));
}

#[test]
fn a_continuation_by_the_summarizer_touches_nothing_and_keeps_an_existing_touch() {
    let mut d = db();
    let c = &mut d.conn;
    let s = Settings::default();
    let (t, head) = task_at(c, "w", "the task", T0, T0 + 30 * D, None);
    let (u, uhead) = task_at(c, "w", "the touched task", T0, T0 + 30 * D, Some(T0 + H));
    for (task, head, eid) in [(t, head, "sum-a"), (u, uhead, "sum-b")] {
        let g = gs("main", Some('a'));
        let sources = [head];
        let input = policy::CheckpointInput { event_id: Some(eid), open: &["more"], ..cp("the task goal", &sources) };
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        let out = policy::write_summary_in(&tx, &origin(Trust::Agent, "s2", &g), &input, &s, T0 + 2 * H, &[], &[], Some(policy::Cont { task, head })).unwrap();
        tx.commit().unwrap();
        let (new, _) = written(out);
        let now_head: i64 = c.query_row("SELECT head_id FROM task WHERE id = ?1", [task], |r| r.get(0)).unwrap();
        assert_eq!(now_head, new, "the position moved");
    }
    assert_eq!((touched(c, t), touched(c, u)), (None, Some(T0 + H)));
}

// ---- the closing, by the tick ----

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const NOW: i64 = T0 + 38 * D;
const IDLE: i64 = 7 * D;

struct Lab {
    core: Core,
    dir: TempDir,
}

fn lab_with(file: &str) -> Lab {
    let dir = TempDir::new("idle");
    std::fs::write(dir.path().join("token"), TOKEN).unwrap();
    std::fs::write(dir.path().join("settings.json"), file).unwrap();
    let core = Core::open(dir.path(), TOKEN.into(), settings::load_from_env(dir.path()).settings, common::loaded_git("git"), dir.path().join("user")).unwrap();
    policy::clock(&core.conn(), NOW).unwrap();
    Lab { dir, core }
}

fn lab() -> Lab {
    lab_with("{}")
}

impl Lab {
    fn tick_at(&self, w: i64) -> membaton::core::Tick {
        self.core.tick(&membaton::daemon::Home { dir: self.dir.path().to_path_buf(), test: true }, w)
    }
    fn tick(&self) -> membaton::core::Tick {
        self.tick_at(NOW)
    }
    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("logs").join("hook.log")).unwrap_or_default()
    }
    fn closed(&self, t: i64) -> Option<i64> {
        self.core.conn().query_row("SELECT closed_ms FROM task WHERE id = ?1", [t], |r| r.get(0)).unwrap()
    }
    fn open(&self, t: i64) -> bool {
        self.closed(t).is_none()
    }
    fn set(&self, v: serde_json::Value) {
        std::fs::write(self.dir.path().join("settings.json"), v.to_string()).unwrap();
    }
}

fn lines(log: &str, what: &str) -> usize {
    log.lines().filter(|l| l.contains(what)).count()
}

/// (state, expires_ms) of a row.
fn life(c: &Connection, id: i64) -> (String, i64) {
    c.query_row("SELECT state, expires_ms FROM memory WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

#[test]
fn an_untouched_open_task_with_an_idle_head_closes_as_an_explicit_closure_does_and_a_touched_or_young_one_never() {
    let l = lab();
    let c = l.core.conn();
    // the default is seven days; the boundary is inclusive
    let (old, h_old) = task_at(&c, "w", "idle work", NOW - IDLE - D, NOW - D, None);
    let (edge, h_edge) = task_at(&c, "w", "edge work", NOW - IDLE, NOW + 10 * D, None);
    let (young_edge, h_young_edge) = task_at(&c, "w", "just young", NOW - IDLE + 1, NOW + 10 * D, None);
    let (young, _) = task_at(&c, "w", "young work", NOW - 2 * D, NOW + 10 * D, None);
    let (touched_old, h_touched) = task_at(&c, "w", "touched work", NOW - 30 * D, NOW + 10 * D, Some(T0));
    // the same task closed by the user, in another worktree, as the reference of "as an explicit closure is"
    let (twin, h_twin) = task_at(&c, "w2", "idle work", NOW - IDLE - D, NOW - D, None);
    let (twin_future, h_twin_future) = task_at(&c, "w2", "edge work", NOW - IDLE, NOW + 10 * D, None);
    drop(c);
    let rows = |l: &Lab| l.core.conn().query_row("SELECT count(*), (SELECT count(*) FROM memory WHERE state <> 'active') FROM memory", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).unwrap();
    let before = rows(&l);
    for t in [twin, twin_future] {
        assert_eq!(policy::close_task(&mut l.core.conn(), "p", "w2", t, NOW).unwrap(), policy::CloseOutcome::Closed);
    }
    let t = l.tick();
    assert!(matches!(t.prune, Some(PruneOutcome::Done { .. })), "{t:?}");
    assert_eq!([old, edge, young_edge, young, touched_old].map(|t| l.open(t)), [false, false, true, true, true]);
    assert_eq!(l.closed(old), Some(NOW));
    let c = l.core.conn();
    assert_eq!(life(&c, h_old), life(&c, h_twin), "an expired own deadline is raised to now, as an explicit closure does");
    assert_eq!(life(&c, h_old), ("active".to_string(), NOW));
    assert_eq!(life(&c, h_edge), life(&c, h_twin_future), "a deadline still ahead is kept");
    assert_eq!(life(&c, h_edge), ("active".to_string(), NOW + 10 * D));
    assert_eq!([h_young_edge, h_touched].map(|h| life(&c, h).1), [policy::HELD_EXPIRES; 2], "the protection of the others stays");
    // nothing is deleted, forgotten or touched
    assert_eq!(c.query_row("SELECT count(*) FROM task WHERE id IN (?1, ?2) AND touched_ms IS NOT NULL", [old, edge], |r| r.get::<_, i64>(0)).unwrap(), 0, "closing is not a touch");
    drop(c);
    assert_eq!(rows(&l), before);
    // idempotent: the next tick closes nothing and logs nothing more
    let first = lines(&l.log(), "tick tasks");
    assert_eq!(first, 1, "{}", l.log());
    l.tick();
    assert_eq!(lines(&l.log(), "tick tasks"), 1);
}

#[test]
fn a_head_with_a_successor_is_judged_by_the_new_head() {
    let l = lab();
    let c = l.core.conn();
    let (t, old_head) = task_at(&c, "w", "moving work", NOW - 30 * D, NOW + 5 * D, None);
    // the position moves: a newer head holds it, the old one is superseded
    let (_, new_head) = task_at(&c, "w", "moving work again", NOW - D, NOW + 5 * D, None);
    c.execute("UPDATE memory SET state = 'superseded', expires_ms = ?2 WHERE id = ?1", [old_head, NOW + 5 * D]).unwrap();
    c.execute("DELETE FROM task WHERE head_id = ?1", [new_head]).unwrap();
    c.execute("UPDATE task SET head_id = ?2 WHERE id = ?1", [t, new_head]).unwrap();
    c.execute("UPDATE memory SET task_id = ?2 WHERE id = ?1", [new_head, t]).unwrap();
    drop(c);
    l.tick();
    assert!(l.open(t), "the new head had a day, not a week");
    walk(&l.core.conn(), NOW + 6 * D + 1);
    l.tick_at(NOW + 6 * D + 1);
    assert!(l.closed(t).is_some(), "six days and a millisecond later the new head is a week old");
}

#[test]
fn many_tasks_close_in_pages_in_one_tick_and_the_log_line_counts_them() {
    let l = lab();
    let c = l.core.conn();
    c.execute_batch("BEGIN").unwrap();
    let ids: Vec<i64> = (0..450).map(|i| task_at(&c, "w", &format!("work {i}"), NOW - 20 * D - i, NOW - D, None).0).collect();
    let (kept, _) = task_at(&c, "w", "touched", NOW - 20 * D, NOW - D, Some(NOW - 19 * D));
    c.execute_batch("COMMIT").unwrap();
    drop(c);
    l.tick();
    assert!(ids.iter().all(|t| !l.open(*t)));
    assert!(l.open(kept));
    let log = l.log();
    assert_eq!(lines(&log, "tick tasks: closed 450"), 1, "{log}");
    assert!(!log.contains("work 1") && !log.contains("touched"), "no name or title in the log: {log}");
    // no notice anywhere: nothing was delivered or queued
    assert_eq!(l.core.conn().query_row("SELECT count(*) FROM delivery", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn the_setting_is_the_one_the_daemon_started_with_and_a_stopped_prune_closes_nothing() {
    let l = lab_with(&json!({"retention": {"task_idle": "30d"}}).to_string());
    let c = l.core.conn();
    let (nine, _) = task_at(&c, "w", "nine", NOW - 9 * D, NOW + D, None);
    let (thirty_one, _) = task_at(&c, "w", "thirty-one", NOW - 31 * D, NOW + D, None);
    drop(c);
    // changed after the start, a broken file: the tick stops and nothing goes by the old or the new value
    l.set(json!({"retention": {"task_idle": "1d"}}));
    assert!(matches!(l.tick().prune, Some(PruneOutcome::Stopped { .. })));
    assert!(l.open(nine) && l.open(thirty_one), "stopped by a change");
    l.set(json!({"retention": {"task_idle": "0h"}}));
    assert!(matches!(l.tick().prune, Some(PruneOutcome::Stopped { .. })));
    assert!(l.open(nine) && l.open(thirty_one), "stopped by a wrong value");
    l.set(json!({"retention": {"task_idle": "30d"}}));
    assert!(matches!(l.tick().prune, Some(PruneOutcome::Done { .. })));
    assert!(l.open(nine) && !l.open(thirty_one), "back to the started value: 30 days");
}

#[test]
fn a_skipped_or_held_prune_closes_nothing() {
    let l = lab();
    let c = l.core.conn();
    let (t, _) = task_at(&c, "w", "idle work", NOW - 20 * D, NOW + D, None);
    drop(c);
    // a clock more than a day from the high-water mark skips the prune
    assert!(l.tick_at(NOW + 2 * D).prune.is_none());
    assert!(l.open(t), "clock skip");
    // an accepted jump holds it
    let off = NOW + 40 * D;
    policy::accept_jump(&l.core.conn(), off).unwrap();
    assert!(matches!(l.tick_at(off + H).prune, Some(PruneOutcome::Held { .. })));
    assert!(l.open(t), "held");
    assert_eq!(lines(&l.log(), "tick tasks"), 0);
}

/// 0020 P8 (owed from P7): the first tick after a restart (a second core on the same home) closes what is idle by the setting that daemon
/// started with, closes nothing twice and keeps every touch; the closing keeps no state in memory.
#[test]
fn the_first_tick_after_a_restart_closes_by_the_new_daemons_setting_and_what_is_already_closed_stays() {
    let Lab { core, dir } = lab_with(&json!({"retention": {"task_idle": "30d"}}).to_string());
    let ids = {
        let c = core.conn();
        let a = task_at(&c, "w", "forty days", NOW - 40 * D, NOW + D, None).0;
        let b = task_at(&c, "w", "nine days", NOW - 9 * D, NOW + D, None).0;
        let e = task_at(&c, "w", "two days", NOW - 2 * D, NOW + D, None).0;
        let f = task_at(&c, "w", "touched", NOW - 50 * D, NOW + D, Some(T0)).0;
        [a, b, e, f]
    };
    let home = membaton::daemon::Home { dir: dir.path().to_path_buf(), test: true };
    let state = |core: &Core| -> Vec<Option<i64>> {
        let c = core.conn();
        ids.iter().map(|t| c.query_row("SELECT closed_ms FROM task WHERE id = ?1", [t], |r| r.get(0)).unwrap()).collect()
    };
    // the first daemon: 30 days, so only the forty-day task closes
    assert!(matches!(core.tick(&home, NOW).prune, Some(PruneOutcome::Done { .. })));
    assert_eq!(state(&core), [Some(NOW), None, None, None]);
    drop(core);
    // the owner shortens the setting and the daemon restarts an hour later
    std::fs::write(dir.path().join("settings.json"), json!({"retention": {"task_idle": "7d"}}).to_string()).unwrap();
    let core = Core::open(dir.path(), TOKEN.into(), settings::load_from_env(dir.path()).settings, common::loaded_git("git"), dir.path().join("user")).unwrap();
    assert_eq!(state(&core), [Some(NOW), None, None, None], "opening closes nothing");
    assert!(matches!(core.tick(&home, NOW + H).prune, Some(PruneOutcome::Done { .. })));
    assert_eq!(state(&core), [Some(NOW), Some(NOW + H), None, None], "the nine-day task closes, the closed one keeps its time, the young and the touched stay");
    let log = std::fs::read_to_string(dir.path().join("logs").join("hook.log")).unwrap_or_default();
    assert_eq!(lines(&log, "tick tasks: closed 1"), 2, "one line per daemon, each counting its own closing: {log}");
    // a third start with nothing new closes nothing and logs nothing
    drop(core);
    let core = Core::open(dir.path(), TOKEN.into(), settings::load_from_env(dir.path()).settings, common::loaded_git("git"), dir.path().join("user")).unwrap();
    core.tick(&home, NOW + 2 * H);
    assert_eq!(state(&core), [Some(NOW), Some(NOW + H), None, None]);
    let log = std::fs::read_to_string(dir.path().join("logs").join("hook.log")).unwrap_or_default();
    assert_eq!(lines(&log, "tick tasks"), 2, "{log}");
}
