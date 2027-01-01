//! 0086 spec 8: the checks of an answer and the one more question, through the daemon with the in-process fake backend. The checks themselves are
//! tested beside `src/summarizer/settle.rs`; here is what a run does with them.
#![cfg(debug_assertions)]
use crate::common::*;
use crate::digest::{Lab, MIN};
use crate::works::{call, entry, outcomes, reply, ses, state_of, texts, turn, when, work_of, works_ab};
use membaton::exclusion;
use membaton::mcp::handoff_edit_call;
use membaton::policy;
use membaton::scope::Host;
use membaton::summarizer::{self, backend::fake::Step};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

const NO_RULES: &str = "Your last answer listed nothing in _rules although the turns hold words that the user typed. Read every User: entry once more, from the first to the last, \
and list each thing that the user laid down there for how the work or its result must be, also one inside a request, with its state. Every one that holds gets its \
entry in agreed, with its conditions. When there is truly none, give the same answer again.";

/// Three Katakana letters: a violation for Korean.
const JP: &str = "\u{30C6}\u{30B9}\u{30C8}";

/// An answer that lists no rule, so it is asked about, with one `next` entry.
fn unruled(next: &str) -> Step {
    reply(json!({"_rules": [], "add": {"next": [next]}}))
}

/// An answer that nothing is asked about, with one `next` entry.
fn ruled(next: &str) -> Step {
    reply(json!({"add": {"next": [next]}}))
}

fn entries(lab: &Lab, work: i64) -> Vec<String> {
    texts(lab, work).split_off(1)
}

fn checked_lines(lab: &Lab) -> Vec<String> {
    let log = std::fs::read_to_string(lab.home().join("logs").join("hook.log")).unwrap_or_default();
    log.lines().filter_map(|l| l.find("answer checked").map(|at| l[at..].to_string())).collect()
}

fn rows(want: &[&str]) -> Vec<String> {
    want.iter().map(|r| r.to_string()).collect()
}

/// Session A's turn on work A, summarized by `steps`.
fn run(steps: impl IntoIterator<Item = Step>) -> (Lab, i64, i64) {
    let (lab, t, a, b) = works_ab();
    turn(&lab, Host::Claude, "A", "p1", t + 1000);
    steps.into_iter().for_each(|s| lab.fake.push(s));
    lab.check(t + 20 * MIN);
    (lab, a, b)
}

#[test]
fn an_answer_that_lists_no_rule_is_asked_about_once_and_the_second_takes_its_place() {
    let (lab, a, _) = run([unruled("of the first"), ruled("of the second")]);
    let inputs = lab.fake.inputs();
    assert_eq!((outcomes(&lab), inputs.len(), entries(&lab, a)), (rows(&["asked_again", "written"]), 2, vec!["of the second".to_string()]));
    assert_eq!((part(&inputs[0], "correction"), part(&inputs[1], "correction")), ("", NO_RULES));
    assert_eq!(checked_lines(&lab), ["answer checked: 0 mended, asked again for no rules listed: taken"]);
    // the event is that of the input without the note
    let key: String = lab.core.conn().query_row("SELECT key FROM handoff_event", [], |r| r.get(0)).unwrap();
    assert_eq!(key, policy::event_key(&summarizer::event_id(Host::Claude, "A", &inputs[0])));
}

#[test]
fn a_second_answer_that_cannot_take_the_place_leaves_the_first_mended() {
    for (how, second) in
        [("unusable", Some(Step::Unusable)), ("cut", Some(Step::Cut)), ("skips", Some(Step::Skip)), ("keeps a reason", Some(unruled("of the second"))), ("names a listed work", None)]
    {
        let (lab, t, a, b) = works_ab();
        std::fs::write(lab.repo.join("zebra.rs"), "x").unwrap();
        turn(&lab, Host::Claude, "A", "p1", t + 1000);
        lab.fake.push(unruled("of the first"));
        lab.fake.push(second.unwrap_or_else(|| reply(json!({"work": b, "add": {"next": ["of the second"]}}))));
        lab.check(t + 20 * MIN);
        assert_eq!((outcomes(&lab), lab.fake.limits()), (rows(&["written", "asked_again"]), vec![8000, 8000]), "{how}: no third question and no second send");
        assert_eq!(entries(&lab, a), ["Uncommitted changes: zebra.rs", "of the first"], "{how}");
        assert_eq!((texts(&lab, b).len(), work_of(&lab, "A"), lab.rows("A")), (1, Some(a), 0), "{how}");
        assert_eq!(checked_lines(&lab), ["answer checked: 1 mended (uncommitted), asked again for no rules listed: kept the first"], "{how}");
    }
}

#[test]
fn a_question_that_meets_a_stop_a_limit_or_a_failure_keeps_the_first_answer_and_only_its_own_backend_effect() {
    for (step, outcome) in [(Step::Setup("x"), "setup_error"), (Step::Limit(None), "limited"), (Step::Other, "failed")] {
        // the first answer also violates the language rule: after a stop or a limit no correction follows
        let first = reply(json!({"_rules": [], "add": {"next": ["of the first", format!("{JP} item")]}}));
        let (lab, t, a, _) = works_ab();
        turn(&lab, Host::Claude, "A", "p1", t + 1000);
        lab.fake.push(first);
        lab.fake.push(step);
        if outcome == "failed" {
            lab.fake.push(Step::Unusable);
        }
        lab.check(t + 20 * MIN);
        let (want, calls) = if outcome == "failed" { (rows(&["written", "failed", "language"]), 3) } else { (rows(&["written", outcome]), 2) };
        assert_eq!((outcomes(&lab), lab.fake.inputs().len()), (want, calls), "{outcome}");
        assert_eq!((entries(&lab, a), lab.rows("A")), (vec!["of the first".to_string()], 0), "{outcome}");
        let held = |k: &str| lab.n(&format!("SELECT count(*) FROM meta WHERE k='{k}_anthropic'"));
        assert_eq!((held("summary_stop_cause"), held("summary_limit_until")), (i64::from(outcome == "setup_error"), i64::from(outcome == "limited")), "{outcome}");
        assert_eq!(lab.n("SELECT fails FROM session WHERE session_id='A'"), 0, "{outcome}");
    }
}

#[test]
fn a_document_that_changed_or_a_session_turned_off_before_the_question_ends_the_run_as_before_a_correction() {
    for (how, want, calls) in [("removal", &["stale"][..], 1), ("addition", &["asked_again", "written"], 2), ("off", &["stale"], 1)] {
        let (lab, t, a, _) = works_ab();
        turn(&lab, Host::Claude, "A", "p1", t + 1000);
        let other = ses(&lab, Host::Codex, "B");
        let edit = match how {
            "removal" => json!({"work": a, "remove": [entry(&lab, "open of goal A")]}),
            _ => json!({"work": a, "add": {"tried": ["meanwhile"]}}),
        };
        when(&lab, "replied", 0, move |core| match how {
            "off" => {
                exclusion::turn_off(core, "claude", "A").unwrap();
            }
            _ => {
                handoff_edit_call(core, &other, serde_json::from_value(edit.clone()).unwrap(), &policy::wall_ms).unwrap();
            }
        });
        lab.fake.push(unruled("of the first"));
        lab.fake.push(ruled("of the second"));
        lab.check(t + 20 * MIN);
        assert_eq!((outcomes(&lab), lab.fake.inputs().len()), (rows(want), calls), "{how}");
        assert_eq!(texts(&lab, a).contains(&"of the second".to_string()), how == "addition", "{how}");
        assert!(!texts(&lab, a).contains(&"of the first".to_string()), "{how}");
    }
}

/// 8.4.1: what happens while the question is out does what it does while a language correction is.
#[test]
fn a_change_or_an_exclusion_while_the_question_is_out_does_what_it_does_beside_a_correction() {
    for (how, want) in [("removal", "stale"), ("addition", "written"), ("off", "stale")] {
        let ran = |first: Step, second: Step| {
            let (lab, t, a, _) = works_ab();
            turn(&lab, Host::Claude, "A", "p1", t + 1000);
            let other = ses(&lab, Host::Codex, "B");
            let edit = match how {
                "removal" => json!({"work": a, "remove": [entry(&lab, "open of goal A")]}),
                _ => json!({"work": a, "add": {"tried": ["meanwhile"]}}),
            };
            when(&lab, "replied", 1, move |core| match how {
                "off" => {
                    exclusion::turn_off(core, "claude", "A").unwrap();
                }
                _ => {
                    handoff_edit_call(core, &other, serde_json::from_value(edit.clone()).unwrap(), &policy::wall_ms).unwrap();
                }
            });
            lab.fake.push(first);
            lab.fake.push(second);
            lab.check(t + 20 * MIN);
            (outcomes(&lab), texts(&lab, a), lab.fake.inputs().len(), lab.rows("A"))
        };
        let (question, correction) = (ran(unruled("of the first"), ruled("of the second")), ran(ruled(&format!("{JP} item")), ruled("of the second")));
        assert_eq!((question.0.last().map(String::as_str), question.1.contains(&"of the second".to_string()), question.2), (Some(want), want == "written", 2), "{how}: {:?}", question.0);
        let as_question: Vec<String> = correction.0.iter().map(|o| o.replace("language", "asked_again")).collect();
        assert_eq!(question, (as_question, correction.1, correction.2, correction.3), "{how}");
    }
}

#[test]
fn a_question_is_not_sent_for_a_group_that_expired_during_the_first_call() {
    const KEEP: i64 = 120 * MIN;
    for expires in [false, true] {
        let mut lab = Lab::new(json!({}));
        Arc::get_mut(&mut lab.core).unwrap().settings.retention_checkpoint = std::time::Duration::from_millis(KEEP as u64);
        let t = lab.t;
        lab.turn(Host::Claude, "A", &lab.transcript("A"), "p1", "go", "done", t);
        // a deletion hold, so that the look itself does not drop the group once it is old
        lab.sql(&format!("INSERT INTO meta(k, v) VALUES ('prune_hold_until_ms', '{}')", t + 2 * KEEP));
        let clock = Arc::new(AtomicI64::new(t + KEEP - MIN));
        let moved = clock.clone();
        when(&lab, "replied", 0, move |_| moved.store(t + KEEP + if expires { 5 * MIN } else { -MIN }, Ordering::SeqCst));
        lab.fake.push(unruled("of the first"));
        lab.fake.push(ruled("of the second"));
        let seen = clock.clone();
        membaton::summarizer::check(&lab.core, &move || seen.load(Ordering::SeqCst));
        let want = if expires { (rows(&["stale"]), 1, 0, 1) } else { (rows(&["asked_again", "written"]), 2, 1, 0) };
        assert_eq!((outcomes(&lab), lab.fake.inputs().len(), lab.n("SELECT count(*) FROM handoff_item"), lab.rows("A")), want, "expires: {expires}");
    }
}

#[test]
fn a_stop_of_the_daemon_at_a_question_applies_the_first_answer_without_it() {
    for (second, nth, want, calls) in [
        (None, 0, &["written"][..], 1),
        (Some(Step::TimeLimit), 1, &["written"], 2),
        (Some(Step::Unreached), 1, &["written"], 1),
        (Some(ruled("of the second")), 1, &["asked_again", "written"], 2),
    ] {
        let how = format!("{second:?}");
        let (lab, t, a, _) = works_ab();
        turn(&lab, Host::Claude, "A", "p1", t + 1000);
        when(&lab, "replied", nth, |core| core.summarizer.stop());
        lab.fake.push(unruled("of the first"));
        second.into_iter().for_each(|s| lab.fake.push(s));
        lab.check(t + 20 * MIN);
        let applied = if want.len() == 2 { "of the second" } else { "of the first" };
        assert_eq!((outcomes(&lab), lab.fake.inputs().len(), entries(&lab, a), lab.rows("A")), (rows(want), calls, vec![applied.to_string()], 0), "{how}");
    }
}

#[test]
fn a_question_follows_a_call_for_another_work_and_a_language_correction_follows_a_question() {
    for (another, japanese, want) in [
        (true, false, &["other_work", "asked_again", "written"][..]),
        (false, true, &["asked_again", "language", "written"]),
        (true, true, &["other_work", "asked_again", "language", "written"]),
    ] {
        let how = format!("another {another}, japanese {japanese}");
        let (lab, t, a, b) = works_ab();
        turn(&lab, Host::Claude, "A", "p1", t + 1000);
        if another {
            // a first answer that names a listed work is not asked about, though it lists no rule
            lab.fake.push(reply(json!({"work": b, "_rules": []})));
        }
        lab.fake.push(unruled("of the asked one"));
        lab.fake.push(ruled(&if japanese { format!("{JP} item") } else { "of the second".into() }));
        if japanese {
            lab.fake.push(ruled("of the corrected"));
        }
        lab.check(t + 20 * MIN);
        let inputs = lab.fake.inputs();
        assert_eq!((outcomes(&lab), inputs.len()), (rows(want), want.len()), "{how}");
        let asked: Vec<bool> = inputs.iter().map(|i| part(i, "correction") == NO_RULES).collect();
        assert_eq!(asked, (0..want.len()).map(|i| i == 1 + usize::from(another)).collect::<Vec<_>>(), "{how}");
        let last = if japanese { "of the corrected" } else { "of the second" };
        assert!(texts(&lab, if another { b } else { a }).contains(&last.to_string()), "{how}");
    }
}

#[test]
fn an_end_of_the_goal_that_names_no_work_is_asked_about_and_the_second_answer_can_end_the_shown_work() {
    for step in [false, true] {
        let (lab, t, a, _) = works_ab();
        turn(&lab, Host::Claude, "A", "p1", t + 1000);
        let open = entry(&lab, "open of goal A");
        lab.fake.push(reply(json!({"work": 0, "goal_done": true})));
        lab.fake.push(reply(json!({"goal_done": true, "remove": [open], "add": {"next": if step { vec!["one more"] } else { vec![] }}})));
        lab.check(t + 20 * MIN);
        assert_eq!(outcomes(&lab), rows(&["asked_again", "written"]), "step {step}");
        assert!(part(&lab.fake.inputs()[1], "correction").starts_with("Your last answer set goal_done to true and work to 0"));
        // done beside an added step ends nothing
        let want = if step { (None, "goal A".to_string()) } else { (Some("summarizer".to_string()), "goal A".to_string()) };
        assert_eq!(state_of(&lab, a), want, "step {step}");
    }
}

#[test]
fn an_empty_end_without_a_document_is_asked_about_only_while_files_are_uncommitted() {
    for dirty in [false, true] {
        let lab = Lab::new(json!({}));
        let t = lab.t;
        if dirty {
            std::fs::write(lab.repo.join("zebra.rs"), "x").unwrap();
        }
        lab.turn(Host::Claude, "A", &lab.transcript("A"), "p1", "go", "done", t + 1000);
        lab.fake.push(reply(json!({"goal_done": true})));
        lab.fake.push(reply(json!({"goal": "goal N", "add": {"next": ["left"]}})));
        lab.check(t + 20 * MIN);
        let want = if dirty { rows(&["asked_again", "written"]) } else { rows(&["written"]) };
        assert_eq!((outcomes(&lab), lab.fake.inputs().len()), (want, 1 + usize::from(dirty)), "dirty {dirty}");
    }
}

#[test]
fn a_new_work_begun_beside_a_shown_one_takes_the_rule_unless_it_was_withdrawn_there() {
    const RULE: &str = "Name each log after its host";
    // the case, the goal of the answer and how many entries hold the rule then
    for (case, new_goal, held) in [
        ("listed alone", "goal N", 1),
        ("a live work has the goal", "goal B", 0),
        ("the shown work holds it", "goal N", 2),
        ("removed by the answer", "goal N", 1),
        ("removed during the group", "goal N", 0),
    ] {
        let (lab, t, a, b) = works_ab();
        if case != "listed alone" && case != "a live work has the goal" {
            call(&lab, Host::Claude, "A", json!({"add": {"agreed": [RULE]}})).unwrap();
        }
        lab.turn(Host::Claude, "A", &lab.transcript("A"), "p1", &format!("{RULE}."), "done", t + 1000);
        let mut fields = json!({"work": 0, "goal": new_goal, "_rules": [{"quote": RULE, "state": "holds"}], "add": {"next": ["of N"]}});
        if case == "removed by the answer" {
            fields["remove"] = json!([entry(&lab, RULE)]);
        }
        if case == "removed during the group" {
            call(&lab, Host::Claude, "A", json!({"work": a, "remove": [entry(&lab, RULE)]})).unwrap();
        }
        lab.fake.push(reply(fields));
        lab.check(t + 20 * MIN);
        let at = work_of(&lab, "A").unwrap();
        assert!(at != a && (at == b) == (new_goal == "goal B"), "{case}");
        assert_eq!((outcomes(&lab), lab.n(&format!("SELECT count(*) FROM handoff_item WHERE text='{RULE}'"))), (rows(&["written"]), held), "{case}");
        // a removal of the shown entry by the answer leaves the shown work as it is: the one entry is that one
        let in_new = i64::from(matches!(case, "listed alone" | "the shown work holds it"));
        assert_eq!(lab.n(&format!("SELECT count(*) FROM handoff_item WHERE text='{RULE}' AND work_id={at}")), in_new, "{case}");
    }
}

#[test]
fn uncommitted_files_that_nothing_names_get_one_entry_unless_there_are_more_than_five() {
    let many = ["f1.rs", "f2.rs", "f3.rs", "f4.rs", "f5.rs", "f6.rs"];
    for (how, files, changed, prompt, want) in [
        ("nothing names them", &["a.rs", "b.rs"][..], &[][..], "go on", Some("Uncommitted changes: a.rs, b.rs")),
        ("in Korean", &["a.rs"], &[], "이 작업을 계속해 주세요", Some("커밋하지 않은 변경: a.rs")),
        ("an entry names them", &["a.rs"], &["a.rs holds it"], "go on", None),
        ("five", &many[..5], &[], "go on", Some("Uncommitted changes: f1.rs, f2.rs, f3.rs, f4.rs, f5.rs")),
        ("six", &many, &[], "go on", None),
    ] {
        let (lab, t, a, _) = works_ab();
        files.iter().for_each(|f| std::fs::write(lab.repo.join(f), "x").unwrap());
        lab.turn(Host::Claude, "A", &lab.transcript("A"), "p1", prompt, "done", t + 1000);
        lab.fake.push(reply(json!({"add": {"changed": changed}})));
        lab.check(t + 20 * MIN);
        let added: Vec<String> = changed.iter().map(|c| c.to_string()).chain(want.map(String::from)).collect();
        assert_eq!((entries(&lab, a), outcomes(&lab)), (added, rows(&["written"])), "{how}");
    }
}

#[test]
fn the_items_of_the_first_answer_stay_when_the_second_has_none() {
    let item = |title: &str| json!({"kind": "fact", "title": title, "body": "the yard is north", "words": "", "replaces": 0, "quote": ""});
    for (second, want) in [(vec![], "of the first"), (vec![item("of the second")], "of the second")] {
        let (lab, ..) = run([reply(json!({"_rules": [], "items": [item("of the first")]})), reply(json!({"items": second}))]);
        let titles: String = lab.core.conn().query_row("SELECT coalesce(group_concat(title), '') FROM memory", [], |r| r.get(0)).unwrap();
        assert_eq!((titles.as_str(), outcomes(&lab)), (want, rows(&["asked_again", "written"])));
    }
}

#[test]
fn only_a_mended_or_asked_run_writes_a_line_and_it_holds_no_word_of_the_answer() {
    let (lab, ..) = run([ruled("of a marmot")]);
    assert_eq!(checked_lines(&lab), [""; 0]);
    let (lab, t, ..) = works_ab();
    std::fs::write(lab.repo.join("zebra.rs"), "x").unwrap();
    turn(&lab, Host::Claude, "A", "p1", t + 1000);
    lab.fake.push(ruled("of a marmot"));
    lab.check(t + 20 * MIN);
    assert_eq!(checked_lines(&lab), ["answer checked: 1 mended (uncommitted)"]);
}
