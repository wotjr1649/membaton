//! 0088 spec 1 and 3: handoff entries that restate an item in other words go when it is corrected, retired or forgotten, and none that holds
//! a rule which the corrected item dropped; until when an item held. The cases of `eval/copies/` are judged through the write path.
use crate::common;

use common::*;
use membaton::evidence::{Bound, Proof, Verified};
use membaton::handoff::{self, Actor, Ctx, Edit, Section, Who};
use membaton::policy::{self, DecisionRetire, Guard, Intent, ItemInput, Target, Trust};
use membaton::scope::{GitState, Host};
use membaton::settings::Settings;
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::BTreeMap;

/// For each kind of entry the ids (case/number, with a k for Korean) of those that went and of those that stayed.
type Judged = BTreeMap<String, (Vec<String>, Vec<String>)>;

const AGENT: Who<'static> = Who { actor: Actor::Agent, host: "codex", session: Some("S1") };
const SUM: Who<'static> = Who { actor: Actor::Summarizer, host: "codex", session: Some("S1") };

/// An entry of the summary that wrote the items of `told`.
fn note(c: &mut Connection, worktree: &str, section: Section, text: &str) -> i64 {
    note_by(c, &SUM, worktree, section, text, T0)
}

fn note_by(c: &mut Connection, who: &Who, worktree: &str, section: Section, text: &str, at: i64) -> i64 {
    let e = Edit { add: vec![(section, text)], ..Edit::default() };
    handoff::edit(c, "p", worktree, who, &e, &Ctx { token: None, language: None, retention_ms: 30 * D }, at).unwrap();
    c.query_row("SELECT i.id FROM handoff_item i JOIN handoff h ON h.id = i.work_id WHERE h.worktree_id = ?1 AND i.text = ?2 AND i.section = ?3", [worktree, text, section.name()], |r| r.get(0)).unwrap()
}

fn there(c: &Connection, id: i64) -> bool {
    c.query_row("SELECT EXISTS(SELECT 1 FROM handoff_item WHERE id = ?1)", [id], |r| r.get(0)).unwrap()
}

fn item(c: &mut Connection, trust: Trust, id: Option<i64>, (title, body): (&str, &str), at: i64) -> i64 {
    let git = GitState::unknown();
    let d = ItemInput { kind: Some("decision"), id, title, body, ..ItemInput::default() };
    written(policy::write_item(c, &origin(trust, "S1", &git), &d, &Intent::default(), &Settings::default(), at).unwrap()).0
}

/// A new item of the summary that wrote the entries of `note`.
fn told(c: &mut Connection, text: (&str, &str)) -> i64 {
    let id = item(c, Trust::Agent, None, text, T0);
    c.execute("UPDATE memory SET by_summary = 1 WHERE id = ?1", [id]).unwrap();
    id
}

/// Retires an item on words of the user, as `memory_forget` with a quote does.
fn retire(c: &mut Connection, id: i64, revision: i64, at: i64) {
    c.execute(
        "INSERT OR IGNORE INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path)
         VALUES ('codex', 'S1', 'w', 'p', 'x', 0, 0, 0, 0, 'T')",
        [],
    )
    .unwrap();
    let bound = Bound { host: Host::Codex, session: "S1".into(), project: "p".into(), worktree: "w".into(), pid: None, ctime: None, path: "T".into(), cand: None };
    let proof = Proof::Verified(Verified { chosen: false, strong: true, attest: "a".repeat(64), bound });
    let g = Guard { host: "codex", session: Some("S1"), revision: Some(revision), state: Some("active"), proof: Some(&proof) };
    assert!(matches!(policy::retire_decision(c, "p", Target::Id(id), &g, &Settings::default(), at).unwrap(), DecisionRetire::Retired { .. }));
}

/// What became of the entries of a file's cases: for each kind the ids of those that went and of those that stayed. Those that record an item
/// already are a kind of their own.
fn judge(path: &std::path::Path) -> Judged {
    let mut out: Judged = BTreeMap::new();
    for case in std::fs::read_to_string(path).unwrap().lines().map(|l| serde_json::from_str::<Value>(l).unwrap()) {
        let mut d = db();
        let text = |v: &Value, k: &str| v[k].as_str().unwrap().to_string();
        let old = (text(&case["old"], "title"), text(&case["old"], "body"));
        let id = told(&mut d.conn, (&old.0, &old.1));
        for o in case["others"].as_array().into_iter().flatten() {
            told(&mut d.conn, (&text(o, "title"), &text(o, "body")));
        }
        let entries: Vec<(i64, &Value)> =
            case["entries"].as_array().unwrap().iter().enumerate().map(|(i, e)| {
                    let section = if e["section"] == "tried" { Section::Tried } else { Section::Agreed };
                    (note(&mut d.conn, &format!("w{i}"), section, e["text"].as_str().unwrap()), e)
                })
                .collect();
        // one that says an item in its very words records it already, whatever the rule says
        let records = |id: i64| d.conn.query_row("SELECT source_memory_id IS NOT NULL FROM handoff_item WHERE id = ?1", [id], |r| r.get::<_, bool>(0)).unwrap();
        let recorded: Vec<i64> = entries.iter().map(|e| e.0).filter(|id| records(*id)).collect();
        match case["event"].as_str().unwrap() {
            "correct" => {
                let new = (text(&case["new"], "title"), text(&case["new"], "body"));
                item(&mut d.conn, Trust::Agent, Some(id), (&new.0, &new.1), T0 + 2000);
            }
            "retire" => retire(&mut d.conn, id, 1, T0 + 2000),
            _ => {
                forget_confirmed(&mut d.conn, "p", Target::Id(id), Trust::User, &Settings::default(), T0 + 2000).unwrap();
            }
        }
        for (n, (id, e)) in entries.iter().enumerate() {
            let kind = e["kind"].as_str().unwrap();
            let kind = out.entry(if recorded.contains(id) { format!("recorded {kind}") } else { kind.into() }).or_default();
            let place = format!("{}/{}{}", case["id"].as_str().unwrap(), n + 1, if case["lang"] == "ko" { "k" } else { "" });
            if there(&d.conn, *id) { kind.1.push(place) } else { kind.0.push(place) }
        }
    }
    out
}

/// The entries that had to stay and went, and (gone, all) of the copies.
fn told_by(name: &str, judged: &Judged) -> (Vec<String>, (usize, usize)) {
    for (kind, (gone, left)) in judged {
        let korean = |v: &[String]| v.iter().filter(|p| p.ends_with('k')).count();
        println!("{name}: {kind}: went {} of {}, of them in Korean {} of {} {gone:?}", gone.len(), gone.len() + left.len(), korean(gone), korean(gone) + korean(left));
    }
    let wrong = judged.iter().filter(|(k, _)| !["copy", "beside"].contains(&k.as_str()) && !k.starts_with("recorded")).flat_map(|(_, v)| v.0.clone()).collect();
    let (gone, left) = &judged["copy"];
    (wrong, (gone.len(), gone.len() + left.len()))
}

#[test]
fn copies_go_and_what_still_holds_stays() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("eval/copies");
    // every shape that the audits of the spec found
    let (wrong, (gone, all)) = told_by("build", &judge(&dir.join("build.jsonl")));
    assert!(wrong.is_empty(), "{wrong:?} went");
    assert!(gone * 4 >= all * 3, "{gone} of {all} copies went");
    // free wording by an author who did not know the rule: few copies are found, and one entry about another suite shares three words of four
    let (wrong, _) = told_by("free", &judge(&dir.join("free.jsonl")));
    assert_eq!(wrong, ["d31/5"]);
}

/// 0088 spec 4. `MEMBATON_COPIES` names the folder with `real.jsonl` and `free.jsonl`, the cases that nobody who made the rule has seen.
#[test]
#[ignore = "judges the sealed cases, once"]
fn the_sealed_cases_meet_the_marks() {
    let dir = std::path::PathBuf::from(std::env::var_os("MEMBATON_COPIES").expect("MEMBATON_COPIES names the folder"));
    let real = judge(&dir.join("real.jsonl"));
    let (wrong, (gone, all)) = told_by("real", &real);
    let stay: usize = real.iter().filter(|(k, _)| !["copy", "beside"].contains(&k.as_str()) && !k.starts_with("recorded")).map(|(_, v)| v.0.len() + v.1.len()).sum();
    let (wrong_free, _) = told_by("free", &judge(&dir.join("free.jsonl")));
    assert!(all >= 80 && stay >= 60, "too few cases to judge by: {all} must go, {stay} stay");
    assert!(wrong.len() <= 1 && wrong_free.len() <= 1, "went: {wrong:?}, {wrong_free:?}");
    assert!(gone * 2 >= all, "{gone} of {all} copies went");
}

const OLD: (&str, &str) = ("Follow-up", "Overdue invoices are followed up after 14 days by email.");
const NEW: (&str, &str) = ("Follow-up", "Overdue invoices are followed up after 7 days by email.");
const COPY: &str = "Overdue invoices: follow up by email after 14 days";

#[test]
fn copies_are_looked_for_in_agreed_and_tried_of_every_live_document_and_cost_one_revision() {
    let mut d = db();
    let c = &mut d.conn;
    let id = told(c, OLD);
    let agreed = note(c, "w1", Section::Agreed, COPY);
    let tried = note(c, "w1", Section::Tried, "Overdue invoices followed up after 14 days");
    let recorded = note(c, "w1", Section::Agreed, OLD.1);
    let kept: Vec<i64> = [Section::Changed, Section::Open, Section::Next].map(|s| note(c, "w1", s, COPY)).to_vec();
    let ended = note(c, "w2", Section::Agreed, COPY);
    c.execute("UPDATE handoff SET ended_ms = ?1, ended_by = 'user' WHERE worktree_id = 'w2'", [T0 + 1500]).unwrap();
    let expired = note(c, "w3", Section::Agreed, COPY);
    c.execute("UPDATE handoff SET expires_ms = ?1 WHERE worktree_id = 'w3'", [T0 + 1500]).unwrap();
    let of_itself = note(c, "w4", Section::Agreed, COPY);
    note(c, "w4", Section::Next, "write the invoice text");
    c.execute("UPDATE handoff_item SET expires_ms = ?1 WHERE id = ?2", [T0 + 1500, of_itself]).unwrap();
    let revisions = |c: &Connection| c.query_row("SELECT count(*) FROM handoff_rev r JOIN handoff h ON h.id = r.work_id WHERE h.worktree_id = 'w1'", [], |r| r.get::<_, i64>(0)).unwrap();
    let before = revisions(c);
    item(c, Trust::Agent, Some(id), NEW, T0 + 2000);
    assert_eq!([agreed, tried, recorded, ended].map(|i| there(c, i)), [false; 4]);
    assert!(kept.iter().chain([&expired, &of_itself]).all(|i| there(c, *i)), "tasks, and what has expired, are left alone");
    assert_eq!(revisions(c), before + 1);
}

#[test]
fn only_what_a_summary_wrote_together_with_a_row_of_the_chain_is_looked_at() {
    let mut d = db();
    let c = &mut d.conn;
    let id = told(c, OLD);
    let together = note(c, "w1", Section::Agreed, COPY);
    // said again later, and moved to another work: still of that summary
    let again = note(c, "w2", Section::Agreed, COPY);
    c.execute("UPDATE handoff_item SET pos_ms = ?1 WHERE id = ?2", [T0 + 900, again]).unwrap();
    // an agent's of the same session, at the very time too, as while the clock stands still
    let agents = note_by(c, &AGENT, "w3", Section::Agreed, COPY, T0);
    let later = note_by(c, &SUM, "w4", Section::Agreed, COPY, T0 + 500);
    let of_another = note_by(c, &Who { session: Some("S2"), ..SUM }, "w5", Section::Agreed, COPY, T0);
    // a row of the chain that an agent wrote ties nothing; one that a later summary wrote does
    let second = item(c, Trust::Agent, Some(id), ("Follow-up", "Overdue invoices are followed up after 14 days by email, never by phone."), T0 + 600);
    let of_agents_row = note_by(c, &SUM, "w6", Section::Agreed, COPY, T0 + 600);
    let third = item(c, Trust::Agent, Some(second), ("Follow-up", "Overdue invoices are followed up after 14 days by email, never by phone or fax."), T0 + 700);
    c.execute("UPDATE memory SET by_summary = 1 WHERE id = ?1", [third]).unwrap();
    let of_third = note_by(c, &SUM, "w7", Section::Agreed, COPY, T0 + 700);
    let all = [together, again, agents, later, of_another, of_agents_row, of_third];
    assert!(all.iter().all(|i| there(c, *i)), "what still holds stays");
    item(c, Trust::Agent, Some(third), ("Follow-up", "Overdue invoices are followed up after 7 days by email, never by phone or fax."), T0 + 2000);
    assert_eq!(all.map(|i| there(c, i)), [false, false, true, true, true, true, false]);
}

#[test]
fn a_rule_in_short_words_keeps_an_entry() {
    for (old, new, entry, stays) in [
        (OLD, NEW, "Overdue invoices: chase by email after 14 days, no fax, not on Sun, cc the CFO", true),
        (OLD, NEW, COPY, false),
        (("택배 접수", "택배 접수는 오후 3시에 마감하고 영수증을 준다."), ("택배 접수", "택배 접수는 오후 2시에 마감하고 영수증을 준다."), "택배 접수 오후 3시에 마감, 퀵 안 됨, 토 일 쉼", true),
        (("택배 접수", "택배 접수는 오후 3시에 마감하고 영수증을 준다."), ("택배 접수", "택배 접수는 오후 2시에 마감하고 영수증을 준다."), "택배 접수 오후 3시에 마감", false),
    ] {
        let mut d = db();
        let id = told(&mut d.conn, old);
        let entry_id = note(&mut d.conn, "w1", Section::Agreed, entry);
        item(&mut d.conn, Trust::Agent, Some(id), new, T0 + 2000);
        assert_eq!(there(&d.conn, entry_id), stays, "{entry}");
    }
}

#[test]
fn an_entry_that_another_live_item_says_stays() {
    let mut d = db();
    let c = &mut d.conn;
    let id = told(c, OLD);
    let other = told(c, ("Second reminder", "Overdue invoices: after 14 days a follow up by email or phone."));
    let entry = note(c, "w1", Section::Agreed, COPY);
    item(c, Trust::Agent, Some(id), NEW, T0 + 2000);
    assert!(there(c, entry));
    forget_confirmed(c, "p", Target::Id(other), Trust::User, &Settings::default(), T0 + 3000).unwrap();
    assert!(!there(c, entry), "no live item says it any more");
}

#[test]
fn a_rule_of_the_user_goes_only_with_the_users_correction_or_forget() {
    let set = |basis: &str| {
        let mut d = db();
        let id = told(&mut d.conn, OLD);
        let entry = note(&mut d.conn, "w1", Section::Agreed, COPY);
        d.conn.execute("UPDATE handoff_item SET basis = ?1 WHERE id = ?2", params![basis, entry]).unwrap();
        (d, id, entry)
    };
    for (basis, trust, stays) in [("user", Trust::Agent, true), ("agent", Trust::Agent, false), ("user", Trust::User, false)] {
        let (mut d, id, entry) = set(basis);
        item(&mut d.conn, trust, Some(id), NEW, T0 + 2000);
        assert_eq!(there(&d.conn, entry), stays, "corrected: {basis} {trust:?}");
        let (mut d, id, entry) = set(basis);
        let (_, reach) = policy::forget_reaching(&mut d.conn, "p", Target::Id(id), trust, None, &Guard::default(), &Settings::default(), T0 + 2000).unwrap();
        assert_eq!((there(&d.conn, entry), reach.entries_removed), (stays, usize::from(!stays)), "forgotten: {basis} {trust:?}");
    }
    let (mut d, id, entry) = set("user");
    retire(&mut d.conn, id, 1, T0 + 2000);
    assert!(!there(&d.conn, entry), "a retirement has the user's words");
    // also when it says an earlier row, which an agent's correction left in the document
    let (mut d, id, entry) = set("user");
    let new = item(&mut d.conn, Trust::Agent, Some(id), NEW, T0 + 2000);
    assert!(there(&d.conn, entry));
    retire(&mut d.conn, new, 2, T0 + 3000);
    assert!(!there(&d.conn, entry), "a copy of an earlier row");
}

#[test]
fn one_side_of_a_conflict_takes_only_what_it_alone_says() {
    let s = Settings::default();
    let git = GitState::unknown();
    let write = |c: &mut Connection, session: &str, body: &str, at: i64| {
        let i = ItemInput { kind: Some("decision"), topic_key: Some("follow-up"), title: "Follow-up", body, ..ItemInput::default() };
        written(policy::write_item(c, &origin(Trust::Agent, session, &git), &i, &Intent::default(), &s, at).unwrap()).0
    };
    let mut d = db();
    let c = &mut d.conn;
    // the first row with a copy that also holds a rule which the second row dropped: it stays then
    let first = write(c, "S1", "Overdue invoices are followed up after 14 days by email, never by phone.", T0);
    let dropped = note(c, "w1", Section::Agreed, "Overdue invoices followed up after 14 days by email, never by phone");
    let second = write(c, "S1", "Overdue invoices are followed up after 7 days by email.", T0 + 1000);
    assert!(there(c, dropped));
    // another session, which began before and has not seen it, says something else
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path) VALUES ('codex', 'S2', 'w', 'p', 'x', 0, 0, 0, 0, 'T2')",
        [],
    )
    .unwrap();
    let aside = write(c, "S2", "Overdue invoices are followed up after 10 days by email or letter.", T0 + 2000);
    c.execute("UPDATE memory SET by_summary = 1", []).unwrap();
    let own = note_by(c, &Who { session: Some("S2"), ..SUM }, "w2", Section::Agreed, "Overdue invoices: follow up by email or letter after 10 days", T0 + 2000);
    let shared = note_by(c, &Who { session: Some("S2"), ..SUM }, "w3", Section::Agreed, "Overdue invoices are followed up by email", T0 + 2000);
    let states: Vec<(i64, bool)> =
        c.prepare("SELECT id, aside FROM memory WHERE state = 'active' ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    assert_eq!(states, [(second, false), (aside, true)], "two sides, after {first}");
    retire(c, aside, 3, T0 + 3000);
    assert_eq!([dropped, own, shared].map(|i| there(c, i)), [true, false, true]);
}

#[test]
fn an_item_held_until_the_write_that_replaced_it() {
    let s = Settings::default();
    let mut d = db();
    let c = &mut d.conn;
    let a = told(c, OLD);
    assert_eq!(policy::replaced_by(c, a).unwrap(), None, "it holds");
    let b = item(c, Trust::Agent, Some(a), NEW, T0 + 2000);
    let e = item(c, Trust::Agent, Some(b), ("Follow-up", "Overdue invoices are followed up after 5 days by email."), T0 + 9000);
    assert_eq!((policy::replaced_by(c, a).unwrap(), policy::replaced_by(c, b).unwrap()), (Some((b, T0 + 2000)), Some((e, T0 + 9000))));
    // a summary's source is the close of its turn
    c.execute("UPDATE memory SET source_ms = ?1 WHERE id = ?2", params![T0 + 1500, b]).unwrap();
    assert_eq!(policy::replaced_by(c, a).unwrap(), Some((b, T0 + 1500)));
    // its successor gone (memory off): the one after that did not replace it
    c.execute("DELETE FROM memory WHERE id = ?1", [b]).unwrap();
    assert_eq!(policy::replaced_by(c, a).unwrap(), None);
    // retired
    let r = item(c, Trust::Agent, None, ("Paper", "The printer takes A4 paper."), T0 + 9500);
    retire(c, r, 1, T0 + 9600);
    assert_eq!(policy::replaced_by(c, r).unwrap(), None);
    // expired, settled by the write that starts the chain again
    let git = GitState::unknown();
    let write = |c: &mut Connection, body: &str, at: i64| {
        let i = ItemInput { kind: Some("fact"), topic_key: Some("port"), title: "Port", body, ..ItemInput::default() };
        written(policy::write_item(c, &origin(Trust::Agent, "S1", &git), &i, &Intent::default(), &s, at).unwrap()).0
    };
    let x = write(c, "The server listens on 8080.", T0 + 10_000);
    let late = row(c, x).expires_ms + D;
    walk(c, late);
    let y = write(c, "The server listens on 9090.", late);
    assert_eq!((row(c, x).state.as_str(), row(c, y).revision), ("superseded", 2));
    assert_eq!(policy::replaced_by(c, x).unwrap(), None);
}
