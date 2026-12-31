//! 0061: which live works count for a session that is new to a worktree, and what says that one was left or opened again.
//! Synthetic hook inputs and the in-process fake backend; a test home per test.
#![cfg(debug_assertions)]
use crate::common::*;
use crate::digest::{Lab, MIN};
use crate::works::*;
use membaton::core::Core;
use membaton::hook::HookRequest;
use membaton::scope::Host;
use membaton::{exclusion, handoff};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};

const C: Host = Host::Claude;
const X: Host = Host::Codex;

/// When a work was left and when it was opened by its number or restored.
fn marks(lab: &Lab, work: i64) -> (Option<i64>, Option<i64>) {
    lab.core.conn().query_row("SELECT left_ms, opened_ms FROM handoff WHERE id=?1", [work], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

/// The work that a session which starts at `w` is put on, as a letter; `-`: none, and it got the list.
fn new_session_gets(lab: &Lab, sid: &str, w: i64, (a, b): (i64, i64)) -> char {
    let out = start(lab, X, sid, w);
    let on = work_of(lab, sid);
    assert_eq!((out.contains(LIST), out.contains("Handoff document")), (on.is_none(), on.is_some()), "{out}");
    match on {
        None => '-',
        Some(id) if id == a => 'A',
        Some(id) if id == b => 'B',
        Some(_) => '?',
    }
}

/// The works A and B and the ended work Z with nothing on record but turns that closed so many minutes after `t`.
fn worked(moments: &[(char, i64)]) -> (Lab, i64, i64, i64) {
    let (lab, t, a, b) = works_ab();
    start(&lab, X, "Z", t);
    let z = begin(&lab, X, "Z", "goal Z");
    lab.sql(&format!("DELETE FROM handoff_rev; UPDATE handoff SET left_ms=NULL, opened_ms=NULL; UPDATE handoff SET ended_ms=1, ended_by='user', goal_ms=1 WHERE id={z}; UPDATE handoff_item SET written_ms=1 WHERE work_id={z}"));
    for (i, (work, at)) in moments.iter().enumerate() {
        let id = [a, b, z]["ABZ".find(*work).unwrap()];
        lab.sql(&format!("INSERT INTO work_turn(work_id, host, session_id, turn, came_ms, closed_ms) VALUES ({id}, 'claude', 'past', {i}, {0}, {0})", t + at * MIN));
    }
    (lab, t, a, b)
}

// ---- 7.2: behind ----

#[test]
fn a_work_is_behind_after_two_hours_worked_on_others_and_no_pause_counts() {
    let mut bad = Vec::new();
    let half_hours = |from: i64, n: i64| (0..n).map(move |i| from + 30 * i);
    let b = |at: Vec<i64>| [('A', 0)].into_iter().chain(at.into_iter().map(|m| ('B', m))).collect::<Vec<_>>();
    for (case, moments, now, want) in [
        ("1 h 59 min", b(vec![30, 60, 90, 119]), 120, '-'),
        ("2 h", b(vec![30, 60, 90, 120]), 121, 'B'),
        ("2 h, long ago", b(vec![30, 60, 90, 120]), 5 * 24 * 60, 'B'),
        ("a night, then 1 h", b(vec![600, 630, 660]), 661, '-'),
        ("a night, then 1 h 30 min", b(half_hours(600, 4).collect()), 691, 'B'),
        ("ten days, then a turn", b(vec![14_400]), 14_401, '-'),
        ("ten days with nothing after both", b(vec![10]), 14_410, '-'),
        ("one long turn", b(vec![300]), 301, '-'),
        ("work on an ended one", vec![('A', 0), ('Z', 30), ('Z', 60), ('Z', 90), ('B', 120)], 121, 'B'),
        ("none counts", vec![('A', 0), ('B', 5), ('Z', 35), ('Z', 65), ('Z', 95), ('Z', 125)], 126, '-'),
        ("several count", vec![('Z', 0), ('A', 100), ('B', 110)], 111, '-'),
        ("moments later than now", vec![('B', 0), ('Z', 30), ('Z', 60), ('A', 600), ('A', 640), ('A', 680)], 100, '-'),
    ] {
        let (lab, t, a, b) = worked(&moments);
        let got = new_session_gets(&lab, "N", t + now * MIN, (a, b));
        if got != want {
            bad.push(format!("{case}: {got}, not {want}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn a_work_older_than_the_moments_that_are_read_is_behind() {
    for (n, want) in [(1_999, '-'), (2_000, 'B')] {
        let (lab, t, a, b) = worked(&[('A', 0)]);
        lab.sql(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {n})
             INSERT INTO work_turn(work_id, host, session_id, turn, came_ms, closed_ms) SELECT {b}, 'codex', 'many', i, {t} + i * 1000, {t} + i * 1000 FROM n"
        ));
        assert_eq!(new_session_gets(&lab, "N", t + 60 * MIN, (a, b)), want, "{n} moments in 34 minutes");
    }
}

/// The summarizer's pause of 0023: no backend is configured, and no turn is captured.
fn no_backend(lab: &Lab) {
    let path = lab.home().join("settings.json");
    std::fs::write(&path, json!({"summarizer": {"backends": []}}).to_string()).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(later).unwrap();
}

/// Runs `f` once, when the daemon comes to `step`.
fn once_at(lab: &Lab, step: &'static str, f: impl Fn(&Arc<Core>) + Send + Sync + 'static) {
    let (core, done) = (Arc::downgrade(&lab.core), AtomicBool::new(false));
    lab.core.summarizer.set_test_probe(Arc::new(move |what| {
        if what == step && !done.swap(true, Ordering::SeqCst) {
            f(&core.upgrade().unwrap());
        }
    }));
}

/// 1.4: a session that only its marker on disk says is off, or whose state cannot be read, holds no work, though it wrote nothing in it.
#[test]
fn a_session_whose_memory_is_off_holds_no_work() {
    for (off, want) in [(None, '-'), (Some(false), 'B'), (Some(true), 'B')] {
        let (lab, t, a, b) = worked(&[('A', 0), ('B', 30), ('B', 60), ('B', 90), ('B', 120)]);
        start(&lab, C, "T", t);
        call(&lab, C, "T", json!({"work": a})).unwrap();
        lab.sql(&format!("UPDATE handoff SET opened_ms=NULL WHERE id={a}"));
        prompt(&lab, C, "T", "t1", t + 110 * MIN);
        lab.sql("DELETE FROM turn");
        if let Some(unreadable) = off {
            mark_off(&lab, C, "T", unreadable);
        }
        assert_eq!(new_session_gets(&lab, "N", t + 121 * MIN, (a, b)), want, "{off:?}");
    }
}

/// The author of a work whose memory only its marker on disk says is off: what it wrote goes before the choice, which then falls on what is left.
#[test]
fn a_work_that_its_author_leaves_empty_is_not_chosen() {
    // B counts alone, both count, and B is the only live one but for A, which is said to be done
    for (case, want) in [("alone", 'A'), ("both", 'A'), ("later", '-')] {
        let (lab, t, a, b) = worked(&[('A', 0), ('B', 30), ('B', 60), ('B', 90), ('B', if case == "both" { 91 } else { 120 })]);
        let w = t + 121 * MIN;
        if case == "later" {
            start(&lab, C, "N", w);
            lab.sql(&format!("UPDATE session SET work_id=NULL WHERE session_id='N'; UPDATE handoff SET done_ms=1, done_pos=1, done_host='claude', done_session='A' WHERE id={a}"));
        }
        mark_off(&lab, X, "B", false);
        let on = if case == "later" {
            prompt(&lab, C, "N", "n1", w + 1);
            work_of(&lab, "N").map_or('-', |id| if id == b { 'B' } else { 'A' })
        } else {
            new_session_gets(&lab, "N", w, (a, b))
        };
        assert_eq!((on, texts(&lab, b).len()), (want, 0), "{case}");
    }
}

/// 1.4: a session that was found gone and of which a hook comes before the choice is there.
#[test]
fn a_session_that_comes_back_before_the_choice_holds_its_work() {
    for back in [false, true] {
        let (lab, t, a, b) = worked(&[('A', 0), ('B', 30), ('B', 60), ('B', 90), ('B', 120)]);
        // not captured, so that the next prompt closes no turn, which would be a moment
        prompt(&lab, C, "A", "a1", t + 60 * MIN);
        lab.sql("DELETE FROM turn");
        gone(&lab, "A");
        let mut again = lab.req(C, "prompt", "A", &lab.transcript("A"));
        (again.rid, again.prompt) = (Some("r2".into()), Some("on".into()));
        if back {
            once_at(&lab, "gone", move |core| drop(core.hook_at(C, &again, t + 121 * MIN)));
        }
        assert_eq!(new_session_gets(&lab, "N", t + 121 * MIN, (a, b)), if back { '-' } else { 'B' });
    }
}

#[test]
fn a_work_with_an_open_turn_counts_also_when_it_was_left_or_is_behind() {
    let mut bad = Vec::new();
    for mark in ["behind", "left"] {
        for (case, want) in [("no turn", 'B'), ("an open turn", '-'), ("one that is not captured yet", '-'), ("one under a pause", '-'), ("one of a session that is gone", 'B'), ("a closed turn, not on it", 'B')] {
            let (lab, t, a, b) = worked(&[('A', 0), ('B', 30), ('B', 60), ('B', 90), ('B', if mark == "behind" { 120 } else { 91 })]);
            if mark == "left" {
                lab.sql(&format!("UPDATE handoff SET left_ms={} WHERE id={a}", t + 85 * MIN));
            }
            if case == "one under a pause" {
                no_backend(&lab);
            }
            if case != "no turn" {
                prompt(&lab, C, "A", "a1", t + 121 * MIN);
            }
            match case {
                "one under a pause" => assert_eq!((turns_of(&lab, "A").len(), lab.n("SELECT turn_open FROM session WHERE session_id='A'")), (0, 1), "not captured"),
                "one that is not captured yet" => lab.sql("DELETE FROM turn"),
                "one of a session that is gone" => gone(&lab, "A"),
                "a closed turn, not on it" => {
                    lab.sql("UPDATE turn SET work_id=NULL");
                    stop(&lab, C, "A", "a1", t + 122 * MIN);
                }
                _ => {}
            }
            let got = new_session_gets(&lab, "N", t + 123 * MIN, (a, b));
            if got != want {
                bad.push(format!("{mark}, {case}: {got}, not {want}"));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn a_work_said_to_be_done_does_not_count_and_the_only_other_one_does_though_it_was_left() {
    let (lab, t, a, b) = worked(&[('A', 0), ('B', 30), ('B', 60), ('B', 90), ('B', 120)]);
    lab.sql(&format!("UPDATE handoff SET done_ms=1, done_pos=1, done_host='codex', done_session='B' WHERE id={b}; UPDATE handoff SET left_ms={} WHERE id={a}", t + MIN));
    assert_eq!(new_session_gets(&lab, "N", t + 121 * MIN, (a, b)), 'A');
}

/// 1.1: without a moment on record the latest goal or entry stands for it, and a deletion does not make the work count again.
#[test]
fn a_work_without_a_moment_counts_by_what_was_written_in_it() {
    for (written, forgets, want) in [(0, false, 'B'), (0, true, 'B'), (60, false, '-')] {
        let (lab, t, a, b) = worked(&[('B', 30), ('B', 60), ('B', 90), ('B', 120)]);
        start(&lab, X, "E", t + 121 * MIN);
        call(&lab, X, "E", json!({"work": a, "add": {"tried": ["of E"]}})).unwrap();
        lab.sql(&format!(
            "DELETE FROM handoff_rev; UPDATE handoff SET left_ms=NULL, opened_ms=NULL; UPDATE handoff SET goal_ms={t} WHERE id={a}; UPDATE handoff_item SET written_ms={} WHERE work_id={a}",
            t + written * MIN
        ));
        if forgets {
            exclusion::turn_off(&lab.core, "codex", "E").unwrap();
            assert_eq!(texts(&lab, a), ["open of goal A"], "cut");
            assert!(lab.n(&format!("SELECT updated_ms FROM handoff WHERE id={a}")) >= t + 120 * MIN, "at a later time");
        }
        assert_eq!(new_session_gets(&lab, "N", t + 122 * MIN, (a, b)), want, "written at {written}, {forgets}");
    }
}

/// 1.1 and 1.7: of the edits of an agent those are moments that write something, the latest by its time, which counts as now when it is later.
#[test]
fn a_work_that_was_left_counts_again_by_an_edit_that_writes_and_by_no_deletion() {
    let mut bad = Vec::new();
    for (case, want) in [("nothing", 'B'), ("removes", 'B'), ("removes and adds", '-'), ("an item is retired", 'B'), ("a clock that was ahead", '-')] {
        let (lab, t, a, b) = worked(&[('A', 0), ('B', 20)]);
        lab.sql(&format!("UPDATE handoff SET left_ms={} WHERE id={a}", t + 30 * MIN));
        start(&lab, X, "E", t + 40 * MIN);
        let entry = lab.n(&format!("SELECT id FROM handoff_item WHERE work_id={a}"));
        match case {
            "nothing" => {}
            "removes" => drop(call(&lab, C, "A", json!({"remove": [entry]})).unwrap()),
            "removes and adds" => drop(call(&lab, C, "A", json!({"remove": [entry], "add": {"tried": ["of A"]}})).unwrap()),
            "an item is retired" => {
                lab.sql(&format!("UPDATE handoff_item SET source_memory_id=77 WHERE id={entry}"));
                let c = lab.core.conn();
                let who = handoff::Who { actor: handoff::Actor::Agent, host: "codex", session: Some("E") };
                assert_eq!(handoff::cut(&c, &handoff::Within::Work(a), &handoff::Cut::Sources(&[77], &[]), &who, 1_000_000_000, t + 40 * MIN).unwrap().len(), 1);
            }
            // two edits: at 100 minutes, and at 10 minutes once the clock was right
            _ => lab.sql(&format!(
                "INSERT INTO handoff_rev(work_id, revision, actor, host, session_id, at_ms) VALUES ({a}, 900001, 'agent', 'claude', 'A', {}), ({a}, 900002, 'agent', 'claude', 'A', {})",
                t + 100 * MIN,
                t + 10 * MIN
            )),
        }
        assert_eq!(texts(&lab, a).is_empty(), matches!(case, "removes" | "an item is retired"), "{case}");
        let got = new_session_gets(&lab, "N", t + 41 * MIN, (a, b));
        if got != want {
            bad.push(format!("{case}: {got}, not {want}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// The entries of an ended work without a moment of its own stand between those of others.
#[test]
fn what_stands_for_a_moment_counts_among_those_of_the_worktree() {
    for (between, want) in [(true, 'B'), (false, '-')] {
        let (lab, t, a, b) = worked(&[('A', 0), ('B', 30), ('B', 60), ('B', 120), ('B', 121)]);
        lab.sql(&format!("UPDATE handoff_item SET written_ms={0} WHERE text='open of goal Z'; UPDATE handoff SET goal_ms={0} WHERE goal='goal Z'", if between { t + 90 * MIN } else { t }));
        assert_eq!(new_session_gets(&lab, "N", t + 122 * MIN, (a, b)), want);
    }
}

// ---- 7.1: left, and opened again ----

/// A and B as in [`works_ab`], and the Codex session C put on A, as at a start: nothing says that it was opened.
fn c_on_a() -> (Lab, i64, i64, i64) {
    let (lab, t, a, b) = two_on_a();
    lab.sql("UPDATE handoff SET opened_ms=NULL");
    assert_eq!((marks(&lab, a), marks(&lab, b)), ((None, None), (None, None)));
    (lab, t, a, b)
}

#[test]
fn an_outcome_that_moves_the_session_says_when_its_work_was_left_but_not_for_a_guest() {
    let mut bad = Vec::new();
    for (case, moves) in [("another work", true), ("a listed work", true), ("the goal of a live work", true), ("the same work", false), ("nothing to say", false)] {
        for guest in ["no", "yes", "gone"] {
            let (lab, t, a, b) = c_on_a();
            if guest != "no" {
                prompt(&lab, C, "A", "a1", t + MIN);
            }
            if guest == "gone" {
                gone(&lab, "A");
            }
            // two turns in one group: it is left at the close of the last
            turn(&lab, X, "C", "c1", t + 2 * MIN);
            turn(&lab, X, "C", "c2", t + 3 * MIN);
            let steps = match case {
                "another work" => vec![json!({"work": 0, "goal": "goal N", "add": {"next": ["n"]}})],
                "a listed work" => vec![json!({"work": b}), json!({"work": b, "add": {"next": ["n"]}})],
                "the goal of a live work" => vec![json!({"work": 0, "goal": "goal B"})],
                "the same work" => vec![json!({"add": {"next": ["n"]}})],
                _ => vec![json!({"skip": true})],
            };
            steps.into_iter().for_each(|s| lab.fake.push(reply(s)));
            lab.check(t + 20 * MIN);
            let want = (moves && guest != "yes").then_some(t + 3 * MIN + 1000);
            if marks(&lab, a) != (want, None) || (work_of(&lab, "C") != Some(a)) != moves || marks(&lab, b) != (None, None) {
                bad.push(format!("{case}, guest {guest}: {:?}, not {want:?}; C on {:?}", marks(&lab, a), work_of(&lab, "C")));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn a_call_that_takes_the_session_to_another_work_says_so_but_not_for_a_guest() {
    let mut bad = Vec::new();
    for (case, moves) in [("another work", true), ("a live work", true), ("the same work", false), ("an entry", false), ("a refused one", false)] {
        for guest in ["no", "yes", "gone"] {
            let (lab, t, a, b) = c_on_a();
            if guest != "no" {
                prompt(&lab, C, "A", "a1", t + MIN);
            }
            prompt(&lab, X, "C", "c1", t + 2 * MIN);
            if guest == "gone" {
                gone(&lab, "A");
            }
            let args = match case {
                "another work" => json!({"work": 0, "goal": "goal N"}),
                "a live work" => json!({"work": b}),
                "the same work" => json!({"work": a}),
                "an entry" => json!({"add": {"tried": ["x"]}}),
                _ => json!({"goal": "goal N"}),
            };
            assert_eq!(call(&lab, X, "C", args).is_err(), case == "a refused one");
            let now = t + 2 * MIN;
            let left = (moves && guest != "yes").then_some(now);
            let to = work_of(&lab, "C").unwrap();
            let opened = moves.then_some(now);
            if marks(&lab, a) != (left, None) || (to != a) != moves || moves && marks(&lab, to) != (None, opened) {
                bad.push(format!("{case}, guest {guest}: A {:?}, not {left:?}; C on {to} {:?}", marks(&lab, a), marks(&lab, to)));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// The latest leaving stays, whichever comes last.
#[test]
fn an_earlier_leaving_that_is_told_later_takes_nothing_back() {
    let (lab, t, a, _) = c_on_a();
    turn(&lab, X, "C", "c1", t + 2 * MIN);
    lab.sql(&format!("UPDATE handoff SET left_ms={} WHERE id={a}", t + 9 * MIN));
    lab.fake.push(reply(json!({"work": 0, "goal": "goal N", "add": {"next": ["n"]}})));
    lab.check(t + 20 * MIN);
    assert_eq!((marks(&lab, a).0, work_of(&lab, "C") != Some(a)), (Some(t + 9 * MIN), true));
}

#[test]
fn a_work_that_was_left_counts_again_from_the_next_turn_or_opening_on() {
    let mut bad = Vec::new();
    for (case, want) in [
        ("nothing after", 'B'),
        ("a turn on it that closes after", '-'),
        ("a turn on it that closed at that time", 'B'),
        ("one that closed before and is summarized after", 'B'),
        ("the agent's edit in it", '-'),
        ("opened by its number", '-'),
        ("opened by its number with an edit", '-'),
        ("opened from the other work", 'A'),
        ("ended and restored", '-'),
    ] {
        let (lab, t, a, b) = c_on_a();
        let left = t + 5 * MIN;
        if case == "one that closed before and is summarized after" {
            turn(&lab, C, "A", "a1", t + 2 * MIN);
        }
        prompt(&lab, X, "C", "c1", left);
        call(&lab, X, "C", json!({"work": b})).unwrap();
        assert_eq!(marks(&lab, a), (Some(left), None), "setup");
        // what C did last on B counts there, whatever comes for A
        stop(&lab, X, "C", "c1", t + 6 * MIN);
        lab.sql("UPDATE session SET retry_ms=9000000000000, retry_reason='transient' WHERE session_id='C'");
        match case {
            "a turn on it that closes after" => turn(&lab, C, "A", "a1", t + 7 * MIN),
            "a turn on it that closed at that time" => lab.sql(&format!("INSERT INTO work_turn(work_id, host, session_id, turn, came_ms, closed_ms) VALUES ({a}, 'claude', 'A', 1, {left}, {left})")),
            "one that closed before and is summarized after" => {
                lab.fake.push(reply(json!({"add": {"tried": ["late"]}})));
                lab.check(t + 25 * MIN);
                assert!(texts(&lab, a).contains(&"late".into()), "setup");
            }
            "the agent's edit in it" => drop(call(&lab, C, "A", json!({"add": {"tried": ["x"]}})).unwrap()),
            "opened by its number" | "opened by its number with an edit" => {
                start(&lab, C, "F", t + 7 * MIN);
                assert_eq!(work_of(&lab, "F"), Some(b), "setup");
                lab.sql("UPDATE session SET work_id=NULL WHERE session_id='F'");
                call(&lab, C, "F", if case.ends_with("edit") { json!({"work": a, "add": {"tried": ["x"]}}) } else { json!({"work": a}) }).unwrap();
                assert_eq!(marks(&lab, a), (None, Some(t + 7 * MIN)));
            }
            "opened from the other work" => drop(call(&lab, X, "C", json!({"work": a})).unwrap()),
            "ended and restored" => {
                cli(&lab, "end", Some(a), t + 7 * MIN).unwrap();
                cli(&lab, "restore", Some(a), t + 8 * MIN).unwrap();
                assert_eq!(marks(&lab, a), (None, Some(t + 8 * MIN)));
            }
            _ => {}
        }
        let got = new_session_gets(&lab, "N", t + 30 * MIN, (a, b));
        if got != want {
            bad.push(format!("{case}: {got}, not {want}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// A turn that waits on the work its session leaves by the tool is summarized into that work and does not bring it back.
#[test]
fn the_sessions_own_late_group_leaves_its_former_work_left() {
    let (lab, t, a, b) = c_on_a();
    turn(&lab, X, "C", "c1", t + 2 * MIN);
    prompt(&lab, X, "C", "c2", t + 5 * MIN);
    call(&lab, X, "C", json!({"work": b})).unwrap();
    stop(&lab, X, "C", "c2", t + 6 * MIN);
    assert_eq!(turns_of(&lab, "C"), [Some(a), Some(b)], "setup");
    lab.fake.push(reply(json!({"add": {"tried": ["late"]}})));
    lab.fake.push(reply(json!({"add": {"tried": ["of B"]}})));
    lab.check(t + 25 * MIN);
    lab.check(t + 45 * MIN);
    assert!(texts(&lab, a).contains(&"late".into()) && texts(&lab, b).contains(&"of B".into()), "{:?}", outcomes(&lab));
    assert_eq!((marks(&lab, a).0, work_of(&lab, "C")), (Some(t + 5 * MIN), Some(b)));
    assert_eq!(new_session_gets(&lab, "N", t + 46 * MIN, (a, b)), 'B');
}

/// The repository's second worktree.
fn second(lab: &Lab) -> PathBuf {
    let wt = lab.repo.parent().unwrap().join("wt");
    std::fs::write(lab.repo.join("f.txt"), "f").unwrap();
    git(&lab.repo, &["add", "f.txt"]);
    git(&lab.repo, &["commit", "-qm", "f"]);
    git(&lab.repo, &["worktree", "add", "-q", &wt.to_string_lossy(), "-b", "feature"]);
    wt
}

#[test]
fn a_session_that_moves_away_or_whose_work_the_user_ends_leaves_nothing() {
    let (lab, t, a, _) = c_on_a();
    let wt = second(&lab);
    send(&lab, X, "session-start", "C", t + MIN, |r| in_dir(r, &wt));
    assert_eq!((work_of(&lab, "C"), marks(&lab, a)), (None, (None, None)));
    call(&lab, X, "C", json!({"goal": "goal there"})).unwrap();
    assert_eq!(marks(&lab, a), (None, None));

    let (lab, t, a, _) = c_on_a();
    cli(&lab, "end", Some(a), t + MIN).unwrap();
    begin(&lab, X, "C", "goal N");
    assert_eq!(marks(&lab, a), (None, None));

    // the same with a turn from before the end, which its summary puts on another work
    let (lab, t, a, _) = c_on_a();
    turn(&lab, X, "C", "c1", t + MIN);
    cli(&lab, "end", Some(a), t + 2 * MIN).unwrap();
    lab.fake.push(reply(json!({"work": 0, "goal": "goal N", "add": {"next": ["n"]}})));
    lab.check(t + 20 * MIN);
    assert_eq!((outcomes(&lab), work_of(&lab, "C") != Some(a), marks(&lab, a)), (vec!["written".to_string()], true, (None, None)));
}

/// 2.1: the work that a prompt gives the session during the run is the one that its outcome leaves, judged by who is there then.
#[test]
fn an_outcome_leaves_the_work_that_the_session_got_during_the_run() {
    for (other, left) in [("gone", true), ("there", false)] {
        let lab = Lab::new(json!({}));
        let t = lab.t;
        start(&lab, C, "S", t);
        prompt(&lab, C, "S", "s1", t + MIN);
        start(&lab, X, "B", t);
        let b = begin(&lab, X, "B", "goal B");
        prompt(&lab, X, "B", "b1", t + 2 * MIN);
        if other == "gone" {
            gone(&lab, "B");
        }
        stop(&lab, C, "S", "s1", t + 3 * MIN);
        lab.fake.push(reply(json!({"work": 0, "goal": "goal N", "add": {"open": ["of N"]}})));
        let (core, mut on) = (lab.core.clone(), lab.req(C, "prompt", "S", &lab.transcript("S")));
        (on.rid, on.prompt) = (Some("r2".into()), Some("on".into()));
        lab.tap(move || drop(core.hook_at(C, &on, t + 4 * MIN)));
        lab.check(t + 20 * MIN);
        assert!(work_of(&lab, "S").is_some_and(|w| w != b), "moved");
        assert_eq!(marks(&lab, b).0, left.then_some(t + 3 * MIN), "{other}");
    }
}

// ---- 7.3: who is asked ----

/// A was left while B counts, in a repository with a second worktree.
fn a_left() -> (Lab, i64, i64, i64, PathBuf) {
    let (lab, t, a, b) = c_on_a();
    let wt = second(&lab);
    lab.sql(&format!("UPDATE handoff SET left_ms={} WHERE id={a}", t + 5 * MIN));
    (lab, t, a, b, wt)
}

#[test]
fn the_choice_is_made_at_the_first_hook_of_a_session_and_at_a_move() {
    let (lab, t, a, b, wt) = a_left();
    let w = t + 10 * MIN;
    // by a start, also under the new id of a fork or a resume; by a prompt, whose answer chooses and brings the document
    start(&lab, C, "s", w);
    for source in ["fork", "resume"] {
        send(&lab, C, "session-start", source, w, |r| r.source = Some(source.into()));
        assert_eq!(work_of(&lab, source), Some(b), "{source}");
    }
    once_at(&lab, "serve", |core| assert_eq!(core.conn().query_row("SELECT work_id FROM session WHERE session_id='p'", [], |r| r.get::<_, Option<i64>>(0)).unwrap(), None));
    let out = prompt(&lab, X, "p", "p1", w);
    assert!(out.contains("Goal: goal B") && !out.contains(LIST), "{out}");
    assert!(!prompt(&lab, X, "p", "p2", w + 1000).contains("Goal: goal B"), "once");
    assert_eq!((work_of(&lab, "s"), work_of(&lab, "p"), turns_of(&lab, "p")), (Some(b), Some(b), vec![Some(b); 2]));
    // a move by a start, a prompt and a stop
    let there = |r: &mut HookRequest| in_dir(r, &wt);
    for ev in ["session-start", "prompt", "stop"] {
        let sid = format!("m-{ev}");
        send(&lab, C, "session-start", &sid, w, there);
        assert_eq!(work_of(&lab, &sid), None, "{ev}: elsewhere");
        match ev {
            "session-start" => drop(start(&lab, C, &sid, w + 1000)),
            "prompt" => {
                let out = prompt(&lab, C, &sid, "m1", w + 1000);
                assert!(out.contains("Goal: goal B"), "{out}");
            }
            _ => stop(&lab, C, &sid, "m1", w + 1000),
        }
        assert_eq!(work_of(&lab, &sid), Some(b), "{ev}");
    }
    let _ = a;
}

/// A hook that took the session to a worktree and waits puts it on nothing there once a later one took it elsewhere.
#[test]
fn a_hook_that_was_overtaken_by_a_move_chooses_nothing() {
    let (lab, t, _, b, wt) = a_left();
    for (overtaken, want) in [(false, Some(b)), (true, None)] {
        send(&lab, C, "session-start", "M", t + 10 * MIN, |r| in_dir(r, &wt));
        let mut away = lab.req(C, "stop", "M", &lab.transcript("M"));
        in_dir(&mut away, &wt);
        if overtaken {
            once_at(&lab, "gone", move |core| drop(core.hook_at(C, &away, t + 11 * MIN)));
        }
        start(&lab, C, "M", t + 11 * MIN);
        assert_eq!(work_of(&lab, "M"), want);
    }
}

/// The first answer of a visit makes its choice, whichever hook gives it, and no hook of that visit or of an earlier one makes another.
#[test]
fn a_visit_has_one_choice() {
    let request = |lab: &Lab, event: &str, wt: Option<&PathBuf>| {
        let mut r = lab.req(C, event, "S", &lab.transcript("S"));
        (r.host_pid, r.host_ctime) = (Some(100), Some(7));
        if event == "prompt" {
            (r.rid, r.prompt) = (Some("s1".into()), Some("on".into()));
        }
        wt.iter().for_each(|wt| in_dir(&mut r, wt));
        r
    };
    let leave = |core: &Arc<Core>, work: i64, at: i64| assert_eq!(core.conn().execute("UPDATE handoff SET left_ms=?2 WHERE id=?1", [work, at]).unwrap(), 1);

    // both works count for the start; a prompt gets the list, and A is left before the start answers
    let (lab, t, a, _) = works_ab();
    let on = request(&lab, "prompt", None);
    once_at(&lab, "serve", move |core| {
        core.hook_at(C, &on, t + 2 * MIN);
        leave(core, a, t + 3 * MIN);
    });
    lab.core.hook_at(C, &request(&lab, "session-start", None), t + MIN);
    assert_eq!((work_of(&lab, "S"), turns_of(&lab, "S")), (None, vec![None]), "chosen by the start");

    // the prompt answers while the start waits before its choice: with the one that counts, or with the list although A is left then
    for early in [true, false] {
        let (lab, t, a, b) = works_ab();
        let on = request(&lab, "prompt", None);
        if early {
            leave(&lab.core, a, t + MIN);
        }
        once_at(&lab, "gone", move |core| {
            core.hook_at(C, &on, t + 2 * MIN);
            leave(core, a, t + 3 * MIN);
        });
        lab.core.hook_at(C, &request(&lab, "session-start", None), t + MIN);
        let want = early.then_some(b);
        assert_eq!((work_of(&lab, "S"), turns_of(&lab, "S")), (want, vec![want]), "chosen by the prompt, {early}");
    }

    // a start after /clear, which follows its process to A, waits while the session goes to another worktree and comes back to the list
    for overtaken in [false, true] {
        let (lab, t, a, _) = works_ab();
        let wt = second(&lab);
        send(&lab, C, "session-start", "P", t, |r| (r.host_pid, r.host_ctime) = (Some(100), Some(7)));
        call(&lab, C, "P", json!({"work": a})).unwrap();
        let (away, back) = (request(&lab, "session-start", Some(&wt)), request(&lab, "session-start", None));
        if overtaken {
            once_at(&lab, "gone", move |core| {
                core.hook_at(C, &away, t + 2 * MIN);
                core.hook_at(C, &back, t + 3 * MIN);
            });
        }
        let mut cleared = request(&lab, "session-start", None);
        cleared.source = Some("clear".into());
        lab.core.hook_at(C, &cleared, t + MIN);
        assert_eq!(work_of(&lab, "S"), (!overtaken).then_some(a), "{overtaken}");
    }
}

/// A hook of a visit that is over, which comes to its answer while the next one waits for its choice, leaves it that; nor does the hook that made a
/// choice add another one.
#[test]
fn a_hook_chooses_in_its_own_visit_only_and_once() {
    // the session of A, which was left, has a turn open and is gone: a hook that chooses without having looked finds two works that count
    let (lab, t, _, b, wt) = a_left();
    prompt(&lab, C, "A", "a1", t + 6 * MIN);
    lab.sql("DELETE FROM turn");
    gone(&lab, "A");
    start(&lab, C, "S", t + 10 * MIN);
    assert_eq!(work_of(&lab, "S"), Some(b), "the first visit");
    let mut old = lab.req(C, "prompt", "S", &lab.transcript("S"));
    (old.rid, old.prompt) = (Some("s1".into()), Some("on".into()));
    let (mut away, back) = (lab.req(C, "session-start", "S", &lab.transcript("S")), lab.req(C, "session-start", "S", &lab.transcript("S")));
    in_dir(&mut away, &wt);
    let (came, go) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
    let waits: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::default();
    let (core, looks) = (Arc::downgrade(&lab.core), AtomicUsize::new(0));
    let (came_in, go_in, waits_in) = (came.clone(), go.clone(), waits.clone());
    lab.core.summarizer.set_test_probe(Arc::new(move |what| {
        // the old prompt, the start elsewhere, the start back here
        match (what == "gone").then(|| looks.fetch_add(1, Ordering::SeqCst)) {
            Some(0) => {
                let core = core.upgrade().unwrap();
                core.hook_at(C, &away, t + 12 * MIN);
                let back = back.clone();
                *waits_in.lock().unwrap() = Some(std::thread::spawn(move || drop(core.hook_at(C, &back, t + 13 * MIN))));
                came_in.wait();
            }
            Some(2) => {
                came_in.wait();
                go_in.wait();
            }
            _ => {}
        }
    }));
    lab.core.hook_at(C, &old, t + 11 * MIN);
    go.wait();
    waits.lock().unwrap().take().unwrap().join().unwrap();
    assert_eq!(work_of(&lab, "S"), Some(b), "chosen by the start that came back");

    // the second start of a visit chooses for the first, which waits, and one of the two works ends before its answer
    let (lab, t, a, b) = works_ab();
    let (first, second) = (lab.req(C, "session-start", "S", &lab.transcript("S")), lab.req(C, "session-start", "S", &lab.transcript("S")));
    let (core, steps) = (Arc::downgrade(&lab.core), [const { AtomicBool::new(false) }; 2]);
    lab.core.summarizer.set_test_probe(Arc::new(move |what| {
        let core = core.upgrade().unwrap();
        if what == "gone" && !steps[0].swap(true, Ordering::SeqCst) {
            core.hook_at(C, &second, t + 2 * MIN);
        } else if what == "serve" && !steps[1].swap(true, Ordering::SeqCst) {
            assert_eq!(core.conn().execute("UPDATE handoff SET ended_ms=?2, ended_by='user' WHERE id=?1", [a, t + 2 * MIN]).unwrap(), 1);
        }
    }));
    lab.core.hook_at(C, &first, t + MIN);
    assert_eq!(work_of(&lab, "S"), None, "neither start chooses again");
    prompt(&lab, C, "S", "s1", t + 3 * MIN);
    assert_eq!(work_of(&lab, "S"), Some(b), "the only live one, at the next prompt");
}

/// A choice that could not be written is still to be made, also after a tick that finds the session gone, a restart and a start under the same id.
#[test]
fn a_choice_that_was_not_written_is_made_by_the_next_answer() {
    for by_prompt in [false, true] {
        let (mut lab, t, _, b, _) = a_left();
        let to_choose = |lab: &Lab| lab.n("SELECT count(*) FROM session WHERE session_id='S' AND came_seq IS NOT NULL AND chose_seq IS NULL AND work_id IS NULL");
        lab.sql("CREATE TRIGGER full BEFORE UPDATE OF doc_owed ON session WHEN NEW.work_id IS NOT NULL BEGIN SELECT RAISE(ABORT, 'full'); END");
        let mut first = lab.req(C, if by_prompt { "prompt" } else { "session-start" }, "S", &lab.transcript("S"));
        if by_prompt {
            (first.rid, first.prompt) = (Some("s0".into()), Some("on".into()));
        }
        assert!(!lab.core.hook_at(C, &first, t + 10 * MIN).output.contains("goal B"), "{by_prompt}");
        assert_eq!(to_choose(&lab), 1, "{by_prompt}");
        lab.sql("DROP TRIGGER full");
        gone(&lab, "S");
        lab.core.tick(&membaton::daemon::Home { dir: lab.home(), test: true }, t + 11 * MIN);
        lab.reopen();
        assert_eq!(to_choose(&lab), 1, "{by_prompt}");
        start(&lab, C, "S", t + 12 * MIN);
        assert_eq!(work_of(&lab, "S"), Some(b), "{by_prompt}");
    }
}

/// 1.6: turns without a work from before a session went to another worktree get none when it comes back to the work that counts.
#[test]
fn a_session_that_comes_back_brings_no_earlier_turn_to_the_work_that_counts() {
    let (lab, t, a, b, wt) = a_left();
    lab.sql("UPDATE handoff SET left_ms=NULL");
    let w = t + 10 * MIN;
    start(&lab, C, "M", w);
    turn(&lab, C, "M", "m1", w + 1000);
    send(&lab, C, "session-start", "M", w + 3000, |r| in_dir(r, &wt));
    lab.sql(&format!("UPDATE handoff SET left_ms={w} WHERE id={a}"));
    turn(&lab, C, "M", "m2", w + 4000);
    assert_eq!((work_of(&lab, "M"), turns_of(&lab, "M")), (Some(b), vec![None, Some(b)]));
    // to the only live work it brings them, as ever
    send(&lab, C, "session-start", "M", w + 6000, |r| in_dir(r, &wt));
    cli(&lab, "end", Some(a), w + 7000).unwrap();
    start(&lab, C, "M", w + 8000);
    assert_eq!(turns_of(&lab, "M"), [Some(b), Some(b)]);
}

/// 1.6: who got the list stays without a work, and so do its turns, when another work is left or falls behind later.
#[test]
fn a_session_that_got_the_list_is_put_on_nothing_later() {
    for behind in [false, true] {
        let (lab, t, a, b) = if behind { worked(&[('A', 0), ('B', 30), ('B', 60), ('B', 90)]) } else { c_on_a() };
        let w = t + 91 * MIN;
        assert_eq!(new_session_gets(&lab, "L", w, (a, b)), '-');
        turn(&lab, X, "L", "l1", w + 1000);
        if behind {
            lab.sql(&format!("INSERT INTO work_turn(work_id, host, session_id, turn, came_ms, closed_ms) VALUES ({b}, 'codex', 'B', 99, {0}, {0})", t + 120 * MIN));
        } else {
            lab.sql(&format!("UPDATE handoff SET left_ms={w} WHERE id={a}"));
        }
        let w = t + 125 * MIN;
        prompt(&lab, X, "L", "l2", w);
        for source in ["compact", "resume"] {
            send(&lab, X, "session-start", "L", w + 1000, |r| r.source = Some(source.into()));
        }
        let read = call(&lab, X, "L", json!({})).unwrap();
        assert!(read.get("works").is_some_and(|w| !w.is_null()) || read.to_string().contains("goal A"), "{read}");
        stop(&lab, X, "L", "l2", w + 2000);
        assert_eq!((work_of(&lab, "L"), turns_of(&lab, "L")), (None, vec![None, None]), "behind {behind}");
        assert_eq!(new_session_gets(&lab, "N", w + 3000, (a, b)), 'B', "another session is");
    }
}

// ---- 7.5: the owner's case ----

/// One session goes through four works by its summaries, and each session that starts then gets the document of the last.
#[test]
fn a_new_session_gets_the_document_of_the_last_work_of_a_chain() {
    for host in [C, X] {
        let lab = Lab::new(json!({}));
        let t = lab.t;
        start(&lab, host, "M", t);
        call(&lab, host, "M", json!({"goal": "goal 1", "add": {"open": ["step of 1"]}})).unwrap();
        for i in 1..5i64 {
            let at = t + i * 30 * MIN;
            turn(&lab, host, "M", &format!("m{i}"), at);
            let step: Value = if i == 1 { json!({"add": {"next": ["more of 1"]}}) } else { json!({"work": 0, "goal": format!("goal {i}"), "add": {"next": [format!("step of {i}")]}}) };
            lab.fake.push(reply(step));
            lab.check(at + 20 * MIN);
            let next = start(&lab, if i % 2 == 0 { C } else { X }, &format!("n{i}"), at + 21 * MIN);
            assert!(next.contains(&format!("Goal: goal {i}")) && !next.contains(LIST), "{i}: {next}");
        }
        assert_eq!(lab.n("SELECT count(*) FROM handoff WHERE ended_ms IS NULL"), 4, "nothing ended");
    }
}

#[test]
fn the_reads_of_the_choice_go_by_their_indexes() {
    let (lab, ..) = works_ab();
    let c = lab.core.conn();
    for (sql, n) in [(handoff::LAST_MOMENT, 1), (handoff::MOMENTS_OF, 4)] {
        let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let args: Vec<i64> = (0..n).collect();
        let plan: Vec<String> = st.query_map(rusqlite::params_from_iter(args), |r| r.get(3)).unwrap().map(Result::unwrap).collect();
        let plan = plan.join("\n");
        assert!(["work_turn_work", "turn_closed", "handoff_rev_edit"].iter().all(|i| plan.contains(i)), "{plan}");
        assert!(!["SCAN h", "SCAN t", "SCAN r", "SCAN work_turn", "SCAN turn", "SCAN handoff"].iter().any(|s| plan.contains(s)), "{plan}");
    }
}

// ---- 7.4: the other works beside a document ----

/// What a start says of the other works: the sentence and its lines.
fn beside(out: &str) -> Vec<&str> {
    let mut lines = out.lines().skip_while(|l| !l.starts_with("Other live works here"));
    let head = lines.next();
    head.into_iter().chain(lines.take_while(|l| l.starts_with("- ") || l.contains(" more: "))).collect()
}

const COUNTED: &str = "handoff_edit without arguments lists them.";

#[test]
fn a_start_with_a_document_names_the_other_live_works_under_it() {
    let head = "Other live works here. If the user means one of these, call handoff_edit with its id as `work`.";
    let (lab, t, a, b) = worked(&[('A', 0), ('B', 30), ('B', 60), ('B', 90), ('B', 120)]);
    let w = t + 121 * MIN;
    let behind = format!("- {a}: goal A (claude, 2h ago)");
    // at a start, and at the prompt of a session whose start never came
    let out = start(&lab, X, "N", w);
    assert!(out.contains("Goal: goal B\n") && beside(&out) == [head, &behind], "{out}");
    let late = prompt(&lab, C, "P", "p1", w);
    assert!(late.contains("Goal: goal B\n") && beside(&late) == [head, &behind], "{late}");

    // six others: the greatest revision first, and the one that is behind is the sixth
    let more: Vec<i64> = (0..5).map(|i| call(&lab, X, "B", json!({"work": 0, "goal": format!("goal {i}")})).unwrap()["work"].as_i64().unwrap()).collect();
    lab.sql(&format!("UPDATE handoff SET updated_ms={w} WHERE id > {b}"));
    let out = start(&lab, X, "N", w);
    let mut want = vec![head.to_string()];
    want.extend((0..5).rev().map(|i| format!("- {}: goal {i} (codex, 0m ago)", more[i])));
    want.push("1 more: `membaton handoff list` shows all.".into());
    assert!(work_of(&lab, "N") == Some(b) && beside(&out) == want, "{out}");

    // after compaction the count, also in the copy that a prompt sends again; the copy of another start has the lines
    let counted = "Other live works here: 6. `membaton handoff list` shows all.".to_string();
    let compact = send(&lab, X, "session-start", "N", w, |r| r.source = Some("compact".into())).output;
    assert!(compact.contains("Goal: goal B\n") && beside(&compact) == [&counted], "{compact}");
    for (i, (source, want)) in [("compact", vec![counted.clone()]), ("resume", want.clone())].into_iter().enumerate() {
        lab.sql(&format!("DELETE FROM delivery WHERE session_id='N' AND source IS NOT 'compact'; UPDATE delivery SET state='missed', source='{source}' WHERE session_id='N'"));
        let again = prompt(&lab, X, "N", &format!("n{i}"), w + i as i64);
        assert!(again.contains("Goal: goal B\n") && beside(&again) == want, "{source}: {again}");
        lab.sql("UPDATE delivery SET source='compact' WHERE session_id='N' AND kind='start'");
    }

    // both copies in one answer: the one after compaction comes first and has the document alone
    for source in ["compact", "resume"] {
        send(&lab, X, "session-start", "N", w + 5, |r| r.source = Some(source.into()));
    }
    lab.sql("UPDATE delivery SET state='missed' WHERE session_id='N' AND rowid IN (SELECT rowid FROM delivery WHERE session_id='N' AND kind='start' ORDER BY rowid DESC LIMIT 2)");
    let both = prompt(&lab, X, "N", "n5", w + 6);
    assert!(both.matches("Goal: goal B\n").count() == 1 && beside(&both) == [&counted], "{both}");

    // the document that a prompt carries because another session changed it has neither
    call(&lab, C, "P", json!({"add": {"next": ["of P"]}})).unwrap();
    let changed = prompt(&lab, X, "N", "n9", w + 9);
    assert!(changed.contains("of P") && beside(&changed).is_empty(), "{changed}");
}

/// The line's text passes the looks of the list, its item is recorded as shown, and none of it without the line.
#[test]
fn a_line_beside_a_document_is_of_no_author_that_is_off_and_its_item_is_recorded() {
    for unreadable in [false, true] {
        let (lab, t, _, _) = works_ab();
        mark_off(&lab, C, "A", unreadable);
        let out = start(&lab, X, "B", t + 1000);
        assert!(out.contains("Goal: goal B\n") && !out.contains("goal A"), "{out}");
        // what the switch leaves empty is no live work any more; one whose author cannot be read is, and is counted
        let counted = format!("Other live works here: 1. {COUNTED}");
        assert_eq!(beside(&out), if unreadable { vec![counted.as_str()] } else { vec![] }, "{out}");
    }
    // one author's switch empties a work beyond the five lines too, and cuts the first of another's, whose line then is of another author
    let (lab, t, _, b) = works_ab();
    let of = |sid: &str, args: Value| call(&lab, C, sid, args).unwrap()["work"].as_i64().unwrap();
    start(&lab, C, "O", t);
    let sixth = of("O", json!({"work": 0, "goal": "goal O"}));
    for i in 0..4 {
        of("A", json!({"work": 0, "goal": format!("goal {i}")}));
    }
    let first = of("O", json!({"work": 0, "goal": "goal first"}));
    of("A", json!({"work": first, "add": {"next": ["entry of A"]}}));
    lab.sql(&format!("UPDATE handoff SET revision = revision - 1000 WHERE id={sixth}"));
    mark_off(&lab, C, "O", false);
    let out = start(&lab, X, "B", t + 1000);
    assert_eq!((work_of(&lab, "B"), lab.n("SELECT count(*) FROM handoff WHERE goal <> ''")), (Some(b), 6), "{out}");
    assert!(beside(&out).len() == 7 && beside(&out)[1].contains("entry of A") && beside(&out)[6].starts_with("1 more: "), "{out}");
    let (mut lab, t, a, _) = works_ab();
    let item = item_on_the_line_of(&lab, a);
    for (source, tokens, shown) in [("compact", 1200, 0), ("startup", 100, 0), ("startup", 1200, 1)] {
        std::fs::write(lab.home().join("settings.json"), json!({"summarizer": {"backends": ["anthropic"]}, "inject": {"session_start": {"max_tokens": tokens}}}).to_string()).unwrap();
        lab.reopen();
        let out = send(&lab, X, "session-start", "B", t + 1000, |r| r.source = Some(source.into())).output;
        assert_eq!((out.contains("open of goal A"), lab.n(&format!("SELECT count(*) FROM item_shown WHERE session_id='B' AND memory_id={item}"))), (shown == 1, shown), "{source}, {tokens}: {out}");
        assert_eq!(beside(&out)[0].ends_with(COUNTED), shown == 0, "{source}, {tokens}: {out}");
    }
}
