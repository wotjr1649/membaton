//! 0041 P2: the knowledge items of a summary (spec sections 3 to 7). Synthetic data; the backend is the in-process fake.
#![cfg(debug_assertions)]
use crate::common::*;
use crate::digest::{Doc, Lab, MIN, append};

use membaton::core::Core;
use membaton::exclusion;
use membaton::policy::{self, ItemInput, Origin, Trust};
use membaton::scope::{Host, GitState};
use membaton::search::bigram;
use membaton::summarizer::backend::fake::{Fake, Step};
use membaton::summarizer::backend::{Backend, Reply, Request};
use membaton::summarizer::{self, parse_answer, setup};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// ---- the answers ----

fn item(kind: &str, title: &str, body: &str) -> Value {
    json!({"kind": kind, "title": title, "body": body, "words": "", "replaces": 0, "quote": ""})
}

fn fact(title: &str, body: &str) -> Value {
    item("fact", title, body)
}

fn correct(id: i64, title: &str, body: &str) -> Value {
    json!({"kind": "decision", "title": title, "body": body, "words": "", "replaces": id, "quote": ""})
}

fn quoted(id: i64, title: &str, body: &str, quote: &str) -> Value {
    json!({"kind": "decision", "title": title, "body": body, "words": "", "replaces": id, "quote": quote})
}

/// An answer that adds `agreed` to the document and proposes `items`.
fn answer_with(agreed: &[&str], items: &[Value]) -> String {
    json!({"work":-1,"_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": "g", "goal_done": false, "add": {"changed": [], "agreed": agreed, "tried": [], "open": [], "next": []}, "remove": [], "conflicts": [], "items": items})
        .to_string()
}

fn answer(items: &[Value]) -> String {
    answer_with(&[], items)
}

// ---- the lab ----

/// One session "A" of Claude in a fresh repository; every `run` is one turn and one summary of it.
struct S {
    lab: Lab,
    tp: PathBuf,
    n: std::cell::Cell<i64>,
}

/// A user record as a person types it.
fn typed(sid: &str, text: &str) -> Value {
    json!({"type": "user", "sessionId": sid, "entrypoint": "cli", "message": {"role": "user", "content": text}})
}

impl S {
    fn new() -> S {
        let lab = Lab::new(json!({}));
        let tp = lab.transcript("a");
        lab.start(Host::Claude, "A", &tp, lab.t);
        S { lab, tp, n: std::cell::Cell::new(1) }
    }

    /// The time of the next step.
    fn now(&self) -> i64 {
        self.n.set(self.n.get() + 1);
        self.lab.t + self.n.get() * MIN
    }

    fn turn(&self, prompt: &str, reply: &str) {
        let w = self.now();
        let id = format!("p{}", self.n.get());
        // as the host does: the prompt hook runs before the transcript holds the prompt
        self.lab.prompt(Host::Claude, "A", &self.tp, &id, prompt, w);
        append(&self.tp, &[typed("A", prompt)]);
        self.lab.stop(Host::Claude, "A", &self.tp, &id, Some(reply), w + 1000);
    }

    fn check(&self) {
        self.lab.sql("UPDATE session SET handoff=1");
        self.lab.check(self.now());
    }

    /// One turn, summarized by `answer`.
    fn run(&self, prompt: &str, answer: String) {
        self.lab.fake.push(Step::Answer(answer));
        self.turn(prompt, "done");
        self.check();
    }

    fn input(&self) -> String {
        self.lab.fake.inputs().pop().expect("a call")
    }

    /// The items of the input's part for them, without the marker of a part that is cut.
    fn known(&self) -> Vec<String> {
        part(&self.input(), "known_items").lines().filter(|l| l.starts_with("- ")).map(String::from).collect()
    }

    fn project(&self) -> String {
        self.lab.core.conn().query_row("SELECT project_id FROM session WHERE session_id='A'", [], |r| r.get(0)).unwrap()
    }

    /// An item an agent of another session recorded before.
    fn agent(&self, kind: &str, title: &str, body: &str) -> i64 {
        self.agent_as("earlier", kind, None, title, body)
    }

    fn agent_as(&self, session: &str, kind: &str, id: Option<i64>, title: &str, body: &str) -> i64 {
        let git = GitState::unknown();
        let project = self.project();
        let o = Origin { project_id: &project, worktree_id: "w", host: "claude", session_id: Some(session), trust: Trust::Agent, git: &git, daemon_token: None, language: None };
        let d = ItemInput { kind: Some(kind), id, title, body, ..ItemInput::default() };
        let w = self.lab.t;
        written(policy::write_item(&mut self.lab.core.conn(), &o, &d, &policy::Intent::default(), &self.lab.core.settings, w).unwrap()).0
    }

    fn confirmed(&self, title: &str, body: &str) -> i64 {
        let id = self.agent("decision", title, body);
        self.lab.core.conn().execute("UPDATE memory SET verification='confirmed' WHERE id=?1", [id]).unwrap();
        id
    }

    /// The counts of the last run's final row: stored, corrected, unchanged, refused.
    fn counts(&self) -> [Option<i64>; 4] {
        self.lab
            .core
            .conn()
            .query_row("SELECT items_stored, items_corrected, items_unchanged, items_refused FROM summary_log WHERE outcome NOT IN ('language', 'items', 'items_failed') ORDER BY rowid DESC LIMIT 1", [], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]))
            .unwrap()
    }

    fn id_of(&self, title: &str) -> i64 {
        self.lab.core.conn().query_row("SELECT id FROM memory WHERE title=?1 ORDER BY id DESC LIMIT 1", [title], |r| r.get(0)).unwrap()
    }

    fn field(&self, id: i64, col: &str) -> Option<String> {
        self.lab.core.conn().query_row(&format!("SELECT CAST({col} AS TEXT) FROM memory WHERE id=?1"), [id], |r| r.get(0)).unwrap()
    }

    /// The bodies of the live items, oldest first.
    fn live(&self) -> Vec<String> {
        let c = self.lab.core.conn();
        let mut st = c.prepare("SELECT body FROM memory WHERE state='active' AND kind<>'checkpoint' ORDER BY id").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    fn cwd(&self) -> String {
        self.lab.repo.to_string_lossy().into_owned()
    }

    fn forget(&self, id: i64) {
        let w = self.now();
        self.lab.core.admin_memory("forget", &json!({"cwd": self.cwd(), "id": id}), w).unwrap();
    }
}

const fn counted(stored: i64, corrected: i64, unchanged: i64, refused: i64) -> [Option<i64>; 4] {
    [Some(stored), Some(corrected), Some(unchanged), Some(refused)]
}

const NONE: [Option<i64>; 4] = [None; 4];

// ---- 5.2: a word ----

#[test]
fn a_word_is_a_run_without_punctuation_at_its_ends_and_without_the_particle_search_strips() {
    for (text, words) in [
        ("Use DD-MM-YYYY, not YY.", &["use", "dd-mm-yyyy", "not", "yy"][..]),
        ("(retention.backup) is \"0.5\"!", &["retention.backup", "is", "0.5"]),
        ("'Name' [order] {key} <limit>: `x`; done?", &["name", "order", "key", "limit", "x", "done"]),
        ("  Two   spaces\nand a - dash — here…", &["two", "spaces", "and", "a", "dash", "here"]),
        ("보관 기간은 14일로, 값을 바꾼다.", &["보관", "기간", "14일", "값", "바꾼다"]),
        ("Redis를 「설정에서」 \"백업으로\"", &["redis", "설정", "백업"]),
        ("DB는 -5 유지", &["db", "-5", "유지"]),
        ("`8080`으로", &["8080"]),
        // after punctuation that closes nothing the run is a stem: it keeps the 2 syllables search keeps
        ("e2e-결과는", &["e2e-결과"]),
        ("속도·정확도", &["속도·정확"]),
        ("속도·정도", &["속도·정도"]),
        ("「설정」을", &["설정"]),
        // 은, 는, 이, 가, 을 and 를 also go from two syllables, so a noun of one is one word whatever follows it
        ("값을", &["값"]),
        ("키가", &["키"]),
        ("추가를 추가", &["추", "추"]),
    ] {
        assert_eq!(bigram::words(text), words, "{text}");
    }
}

// ---- 3: the input ----

#[test]
fn the_known_items_are_those_given_or_stored_by_the_session_then_those_search_finds_for_the_newest_prompts() {
    let s = S::new();
    s.run("nothing here yet", answer(&[]));
    assert!(!s.input().contains("known_items"), "no item gives no part");

    let given = s.agent("decision", "Cache size", "The cache\nholds 64 MB.");
    let found = s.confirmed("Pelican route", "The pelican flies north.");
    policy::record_shown(&s.lab.core.conn(), "claude", "A", &[given]).unwrap();
    // a title alone is not the item (0059): one is not listed for it, and the one that search finds is not marked as given
    let titled = s.agent("fact", "Teal title", "only its title was listed");
    let title_rows = || policy::record_listed(&s.lab.core.conn(), "claude", "A", &[titled, found]).unwrap();
    // never listed: standing, in conflict, expired, another project's
    let standing = s.agent("decision", "Pelican standing", "pelican standing body");
    s.lab.core.conn().execute("UPDATE memory SET standing=1, topic_key='standing' WHERE id=?1", [standing]).unwrap();
    let head = s.agent("decision", "Pelican head", "pelican head body");
    let aside = s.agent("decision", "Pelican aside", "pelican aside body");
    s.lab.core.conn().execute("UPDATE memory SET aside=1, conflict_id=?2, thread=(SELECT thread FROM memory WHERE id=?2) WHERE id=?1", params![aside, head]).unwrap();
    let expired = s.agent("decision", "Pelican expired", "pelican expired body");
    s.lab.core.conn().execute("UPDATE memory SET expires_ms=1 WHERE id=?1", [expired]).unwrap();
    insert_decision(&s.lab.core.conn(), "other", 999_999, "x", "Pelican elsewhere", "pelican of another project", s.lab.t + 30 * D);

    // the prompt hook itself gives a session what it finds; here it is taken back, so that search alone lists it
    let only_search = |prompt: &str, reply: String| {
        s.lab.fake.push(Step::Answer(reply));
        s.turn(prompt, "done");
        s.lab.core.conn().execute("DELETE FROM item_shown WHERE memory_id=?1", [found]).unwrap();
        title_rows();
        assert_eq!(s.lab.n(&format!("SELECT sum(title_only) FROM item_shown WHERE memory_id IN ({titled}, {found})")), 2);
        s.check();
    };
    only_search("where does the pelican fly", answer(&[fact("Own note", "stored by this session")]));
    assert_eq!(s.known(), [format!("- [{given}] decision, given: Cache size: The cache holds 64 MB."), format!("- [{found}] decision, confirmed: Pelican route: The pelican flies north.")]);
    // its own item is listed with the given ones, newest first, before what search finds
    let own = s.id_of("Own note");
    only_search("the pelican again", answer(&[]));
    assert_eq!(
        s.known(),
        [format!("- [{own}] fact: Own note: stored by this session"), format!("- [{given}] decision, given: Cache size: The cache holds 64 MB."), format!("- [{found}] decision, confirmed: Pelican route: The pelican flies north.")]
    );
    assert!(s.input().contains(&format!("</standing_decisions>\n<known_items>\n- [{own}] ")), "after the standing ones: {}", s.input());
}

#[test]
fn the_known_items_are_at_most_ten_of_the_session_twenty_in_all_and_six_thousand_characters_and_never_cut() {
    let s = S::new();
    let given: Vec<i64> = (0..15).map(|i| s.agent("fact", &format!("given {i}"), &format!("given body {i}"))).collect();
    let topics = ["avocet", "bittern", "curlew", "dunlin"];
    for t in topics {
        for i in 0..8 {
            s.agent("fact", &format!("{t} {i}"), &format!("{t} body {i}"));
        }
    }
    policy::record_shown(&s.lab.core.conn(), "claude", "A", &given).unwrap();
    s.lab.fake.push(Step::Answer(answer(&[])));
    for t in topics {
        s.turn(t, "ok");
    }
    s.check();
    let lines = s.known();
    assert_eq!(lines.len(), 20, "{lines:?}");
    assert!(lines[..10].iter().all(|l| l.contains(", given: given ")), "{lines:?}");
    assert!(lines[0].contains("given 14") && lines[9].contains("given 5"), "newest first: {lines:?}");

    // a long item that does not fit whole is left out, a shorter one after it still goes
    s.lab.sql("DELETE FROM item_shown; DELETE FROM memory");
    let long = |n: usize| format!("{} END{n}", "x".repeat(1900));
    let ids: Vec<i64> = [1, 2, 3, 4].iter().map(|&n| s.agent("fact", &format!("long {n}"), &long(n))).collect();
    let short = s.agent("fact", "short", "short body");
    let order: Vec<i64> = std::iter::once(short).chain(ids.iter().copied()).collect();
    for (seq, id) in order.iter().enumerate() {
        s.lab.core.conn().execute("UPDATE memory SET seq=?2 WHERE id=?1", params![id, 2_000_000 + seq as i64]).unwrap();
    }
    policy::record_shown(&s.lab.core.conn(), "claude", "A", &order).unwrap();
    s.run("nothing to search", answer(&[]));
    let lines = s.known();
    assert!(lines.join("\n").chars().count() <= 6000);
    assert_eq!(lines.len(), 4, "three long ones and the short one");
    assert!(part(&s.input(), "known_items").ends_with("\n[1 more left out]"), "a cut list says so");
    assert!(lines[..3].iter().zip([4, 3, 2]).all(|(l, n)| l.ends_with(&format!(" END{n}"))), "whole lines only");
    assert!(lines[3].ends_with("short body"));
}

// ---- 4 and 5: the answer ----

#[test]
fn a_new_item_is_stored_as_the_sessions_own_unverified_one_with_its_source() {
    let s = S::new();
    let mut new = item("lesson", "Flaky port", "The port test fails when another daemon holds it.");
    new["words"] = json!(format!("flaky port {}", "w".repeat(200)));
    new["quote"] = json!("a quote on a new item is ignored");
    s.run("a quote on a new item is ignored", answer_with(&["Flaky port"], &[new]));
    assert_eq!(s.counts(), counted(1, 0, 0, 0));
    let id = s.id_of("Flaky port");
    let got: Vec<Option<String>> = ["kind", "trust", "verification", "by_summary", "host", "session_id", "branch", "state", "topic_key"].iter().map(|c| s.field(id, c)).collect();
    let want = ["lesson", "agent", "unverified", "1", "claude", "A", "main", "active"].map(|v| Some(v.to_string()));
    assert_eq!(got[..8], want);
    assert_eq!(got[8], None, "no topic");
    assert!(s.field(id, "event_id").unwrap().starts_with("sum-") && s.field(id, "event_id").unwrap().ends_with("-1"));
    assert_eq!(s.field(id, "words").unwrap().chars().count(), 160, "words over the limit are cut");
    assert!(s.field(id, "source_turn").unwrap().parse::<i64>().unwrap() > 0);
    assert!(s.field(id, "source_ms").unwrap().parse::<i64>().unwrap() > s.lab.t);
    // the added entry that says its title records it
    assert_eq!(s.lab.n("SELECT source_memory_id FROM handoff_item WHERE text='Flaky port'"), id);
}

#[test]
fn every_judged_proposal_is_counted_once_and_a_refused_one_keeps_the_documents_edit() {
    let s = S::new();
    let live = s.agent("fact", "Build tool", "The build uses cargo only.");
    s.run("carry on", answer_with(&["MARK-AGREED"], &[
        fact("  ", "a blank title"),
        fact("Too long", &"b".repeat(2001)),
        fact("Kept", "the first stored item"),
        fact("Fourth", "a fourth proposal"),
    ]));
    assert_eq!(s.counts(), counted(1, 0, 0, 3));
    assert_eq!(s.lab.n("SELECT count(*) FROM handoff_item WHERE text='MARK-AGREED'"), 1, "the edit applied beside the refused items");
    assert_eq!(s.live(), ["The build uses cargo only.", "the first stored item"]);

    s.run("what does the build tool use", answer(&[
        fact("Build tool", "The build uses cargo only."),
        fact("uses cargo", "The build"),
        correct(live, "build tool:", "the build uses  cargo only"),
    ]));
    assert_eq!(s.counts(), counted(0, 0, 3, 0));

    let cli = s.lab.core.admin_memory("item-add", &json!({"cwd": s.cwd(), "kind": "fact", "title": "Entered by hand", "body": "through the CLI"}), s.now()).unwrap()["id"].as_i64().unwrap();
    let standing = s.agent("decision", "Standing rule", "Always squash.");
    s.lab.core.conn().execute("UPDATE memory SET standing=1, topic_key='standing' WHERE id=?1", [standing]).unwrap();
    s.run("entered by hand", answer(&[correct(999_999, "n", "not listed"), correct(cli, "Entered by hand", "changed through a summary"), correct(standing, "Standing rule", "Never squash.")]));
    assert_eq!(s.counts(), counted(0, 0, 0, 3));
    assert!(s.known().iter().any(|l| l.contains(&format!("[{cli}]"))), "{:?}", s.known());
    assert_eq!(s.live().len(), 4);

    s.run("nothing", answer(&[]));
    assert_eq!(s.counts(), NONE, "no proposal, no count");
    s.lab.fake.push(Step::Skip);
    s.turn("skip", "ok");
    s.check();
    assert_eq!(s.counts(), NONE);
}

#[test]
fn an_item_of_a_wrong_type_or_shape_makes_the_answer_malformed() {
    let mut missing = fact("a", "b");
    missing.as_object_mut().unwrap().remove("quote");
    let mut wrong = fact("a", "b");
    wrong["replaces"] = json!("1");
    let mut kind = fact("a", "b");
    kind["kind"] = json!(1);
    let mut extra = fact("a", "b");
    extra["more"] = json!(1);
    for bad in [missing, wrong, kind, extra, json!("text")] {
        assert!(parse_answer(&answer(std::slice::from_ref(&bad))).is_none(), "{bad}");
    }
    assert!(parse_answer(r#"{"work":-1,"_rules":[{"quote":"","state":"turn"}],"skip":true,"goal":"","goal_done":false,"add":{"changed":[],"agreed":[],"tried":[],"open":[],"next":[]},"remove":[],"conflicts":[]}"#).is_none(), "items is required");
    let s = S::new();
    s.run("carry on", answer(&[json!({"kind": "fact"})]));
    assert_eq!(s.lab.core.conn().query_row("SELECT outcome FROM summary_log", [], |r| r.get::<_, String>(0)).unwrap(), "malformed");
}

#[test]
fn another_kind_refuses_its_proposal_alone() {
    let s = S::new();
    let preference = item("preference", "Tabs", "The user likes tabs.");
    s.run("carry on", answer_with(&["MARK-AGREED"], &[preference, fact("Kept", "the stored item")]));
    assert_eq!(s.counts(), counted(1, 0, 0, 1));
    assert_eq!(s.live(), ["the stored item"]);
    assert_eq!(s.lab.n("SELECT count(*) FROM handoff_item WHERE text='MARK-AGREED'"), 1, "the edit applied");
    // the word of a kind is the model's text: the backend test does not show another one
    s.lab.fake.push(Step::Answer(answer(&[item("MARKKIND", "t", "b")])));
    let v = setup::admin_test(&s.lab.core, br#"{"backend": "anthropic", "wait_ms": 1830000}"#).unwrap();
    assert!(v["ok"] == json!(true) && !v.to_string().contains("MARKKIND"), "{v}");
}

#[test]
fn a_new_decision_of_a_summary_is_refused_at_the_joint_count_and_an_agents_write_counts_only_agents() {
    let mut s = S::new();
    let settings = json!({"summarizer": {"backends": ["anthropic"]}, "limits": {"decisions_per_project": 2}});
    std::fs::write(s.lab.home().join("settings.json"), settings.to_string()).unwrap();
    s.lab.reopen();
    s.agent("decision", "first", "one");
    s.run("carry on", answer(&[item("decision", "second", "two"), item("decision", "third", "three"), fact("a fact", "facts have no limit")]));
    assert_eq!(s.counts(), counted(2, 0, 0, 1));
    assert_eq!(s.live(), ["one", "two", "facts have no limit"]);
    // the agent's own write counts its one decision only
    s.agent("decision", "fourth", "four");
    let git = GitState::unknown();
    let project = s.project();
    let o = Origin { project_id: &project, worktree_id: "w", host: "claude", session_id: Some("earlier"), trust: Trust::Agent, git: &git, daemon_token: None, language: None };
    let d = ItemInput { kind: Some("decision"), title: "fifth", body: "five", ..ItemInput::default() };
    let out = policy::write_item(&mut s.lab.core.conn(), &o, &d, &policy::Intent::default(), &s.lab.core.settings, s.lab.t).unwrap();
    assert!(matches!(out, policy::Outcome::Rejected(_)), "{out:?}");
}

#[test]
fn an_item_in_another_script_asks_for_one_corrective_call_and_one_that_keeps_it_is_refused() {
    let s = S::new();
    let bad = fact("Журнал", "the log is rotated daily");
    s.lab.fake.push(Step::Answer(answer(std::slice::from_ref(&bad))));
    s.lab.fake.push(Step::Answer(answer_with(&["MARK-AGREED"], &[bad, fact("Log", "kept")])));
    s.turn("carry on", "done");
    s.check();
    let inputs = s.lab.fake.inputs();
    assert_eq!(inputs.len(), 2, "one corrective call");
    assert!(inputs[1].contains("Cyrillic"));
    assert_eq!(s.counts(), counted(1, 0, 0, 1));
    assert_eq!(s.live(), ["kept"]);
}

#[test]
fn an_item_with_a_made_up_path_is_refused() {
    let s = S::new();
    s.run("see docs/real-note.md", answer(&[fact("Where", "see docs/imagined/plan.md"), fact("Asked", "see docs/real-note.md")]));
    assert_eq!(s.counts(), counted(1, 0, 0, 1));
    assert_eq!(s.live(), ["see docs/real-note.md"]);
}

#[test]
fn a_correction_keeps_a_path_that_the_replaced_items_line_showed() {
    let s = S::new();
    let id = s.agent("fact", "Port", "Settings live in config/app.toml. The port is 8080.");
    s.agent("fact", "Cache", "The cache port is set in config/cache.toml.");
    s.run("the port is now another one", answer(&[
        correct(id, "Port", "Settings live in config/app.toml. The port is 9090."),
        // no other item's line: not a new item's, and not a correction's of another item
        fact("Elsewhere", "Also read config/app.toml for the timeout."),
    ]));
    assert_eq!(s.counts(), counted(0, 1, 0, 1));
    assert!(s.live().contains(&"Settings live in config/app.toml. The port is 9090.".to_string()), "{:?}", s.live());
    let now = s.lab.n("SELECT max(id) FROM memory WHERE state='active'");
    s.run("the port again", answer(&[correct(now, "Port", "Settings live in config/app.toml and config/cache.toml. The port is 9090.")]));
    assert_eq!(s.counts(), counted(0, 0, 0, 1));
}

// ---- E4: corrections ----

#[test]
fn a_new_value_replaces_the_old_one_in_every_place_a_session_reads() {
    for (old, new) in [
        ("The cache holds 64 MB.", "The cache holds 128 MB."),
        ("Sort by date, then by name.", "Sort by name, then by date."),
        ("Write dates as DD-MM-YYYY.", "Write dates as YYYY-MM-DD."),
        ("Keep the header and the footer.", "Keep the header."),
        ("The key is retention_backup.", "The key is retention.backup."),
    ] {
        let s = S::new();
        let id = s.agent("decision", "rule", old);
        let (verified, expires) = (s.field(id, "verified_ms"), s.field(id, "expires_ms"));
        // the document holds an entry that records the old value
        s.run("carry on", answer_with(&[old], &[]));
        s.lab.core.conn().execute("UPDATE handoff_item SET source_memory_id=?1 WHERE text=?2", params![id, old]).unwrap();
        s.lab.core.hook_at(Host::Claude, &start_req(&s, "C"), s.now());
        s.run("about the rule", answer(&[correct(id, "rule", new)]));
        assert_eq!(s.counts(), counted(0, 1, 0, 0), "{old}");
        assert_eq!(s.live(), [new], "{old}");
        let now = s.lab.core.conn().query_row("SELECT id FROM memory WHERE state='active'", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!((s.field(now, "verification"), s.field(now, "by_summary"), s.field(now, "verified_ms")), (Some("unverified".into()), Some("1".into()), verified));
        assert!(s.field(now, "expires_ms").unwrap() <= expires.unwrap());
        assert_eq!(s.lab.n("SELECT count(*) FROM handoff_item"), 0, "{old}: the entry that recorded it went");
        assert_eq!(s.lab.n("SELECT count(*) FROM handoff_rev WHERE actor='agent'"), 0, "{old}");
        let p = policy_search(&s, "rule cache dates header key sort");
        assert_eq!(p, [new], "{old}: recall");
        let start = s.lab.core.hook_at(Host::Claude, &start_req(&s, "B"), s.now());
        assert!(!start.output.contains(old) && start.output.contains("rule"), "{old}: {}", start.output);
        let mut prompt = start_req(&s, "C");
        (prompt.event, prompt.prompt) = ("prompt".into(), Some("what is the rule about cache, dates, header, key and sort".into()));
        let delta = s.lab.core.hook_at(Host::Claude, &prompt, s.now()).output;
        assert!(!delta.contains(old) && delta.contains(new), "{old}: {delta}");
    }
}

/// 0088 spec 1.2 and 1.5.5 on real runs: the entry that one summary wrote with the item goes with the next summary's correction, in one
/// transaction with what that one adds: its own words about the old value stay.
#[test]
fn a_correction_takes_the_earlier_summarys_copy_and_leaves_what_the_same_answer_says() {
    let s = S::new();
    let copy = "Overdue invoices: follow up by email after 14 days";
    s.run("chase overdue invoices after 14 days", answer_with(&[copy], &[item("decision", "Follow-up", "Overdue invoices are followed up after 14 days by email.")]));
    let entries = |s: &S| -> Vec<String> {
        let c = s.lab.core.conn();
        let mut st = c.prepare("SELECT text FROM handoff_item ORDER BY id").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(entries(&s), [copy]);
    let id = s.lab.n("SELECT id FROM memory WHERE state='active' AND kind='decision'");
    let failed = "Overdue invoices followed up after 14 days by email: too late";
    let mut a: Value = serde_json::from_str(&answer(&[correct(id, "Follow-up", "Overdue invoices are followed up after 7 days by email.")])).unwrap();
    a["add"]["tried"] = json!([failed]);
    s.run("14 days was too late, make it 7 days", a.to_string());
    assert_eq!((s.live(), entries(&s)), (vec!["Overdue invoices are followed up after 7 days by email.".to_string()], vec![failed.to_string()]));
}

/// 0088 spec 1.5: an entry of another work of the project, by its basis and its position (in minutes after the lab's start), as the summary that
/// wrote `item` added it.
fn elsewhere(s: &S, item: i64, text: &str, basis: &str, at: i64) -> i64 {
    let who = membaton::handoff::Who { actor: membaton::handoff::Actor::Summarizer, host: "claude", session: Some("earlier") };
    let e = membaton::handoff::Edit { add: vec![(membaton::handoff::Section::Agreed, text)], ..Default::default() };
    let project = s.project(); // it takes the connection too
    let mut c = s.lab.core.conn();
    membaton::handoff::edit(&mut c, &project, "elsewhere", &who, &e, &membaton::handoff::Ctx { token: None, language: None, retention_ms: 30 * policy::DAY }, s.lab.t).unwrap();
    let id = c.query_row("SELECT id FROM handoff_item WHERE text=?1", [text], |r| r.get(0)).unwrap();
    c.execute("UPDATE memory SET by_summary=1 WHERE id=?1", [item]).unwrap();
    c.execute("UPDATE handoff_item SET basis=?2, pos_ms=?3, written_ms=(SELECT created_ms FROM memory WHERE id=?4) WHERE id=?1", params![id, basis, s.lab.t + at * MIN, item]).unwrap();
    id
}

#[test]
fn a_summarys_correction_takes_the_copies_of_other_works_but_none_said_later_and_none_of_the_user_without_the_users_words() {
    let (old, new) = ("Overdue invoices are followed up after 14 days by email.", "Overdue invoices are followed up after 7 days by email.");
    let copy = "Overdue invoices: follow up by email after 14 days";
    for (prompt, basis, at, stays) in [
        ("look at the billing code", "agent", 0, false),
        ("look at the billing code", "agent", 600, true),
        ("look at the billing code", "user", 0, true),
        ("fix the 7 failing tests first", "user", 0, true),
        ("chase them after 7 days", "user", 0, false),
        ("chase them after 7 days", "user", 600, true),
    ] {
        let s = S::new();
        let id = s.agent("decision", "Follow-up", old);
        let entry = elsewhere(&s, id, copy, basis, at);
        s.lab.core.hook_at(Host::Claude, &start_req(&s, "C"), s.now());
        s.run(&format!("{prompt}, about overdue invoices and the follow-up"), answer(&[correct(id, "Follow-up", new)]));
        assert_eq!((s.counts(), s.live()), (counted(0, 1, 0, 0), vec![new.to_string()]), "{prompt}");
        assert_eq!(s.lab.n(&format!("SELECT count(*) FROM handoff_item WHERE id={entry}")) == 1, stays, "{prompt}, {basis}, {at}");
    }
}

fn policy_search(s: &S, q: &str) -> Vec<String> {
    let p = membaton::search::Params { project_id: &s.project(), now_ms: s.lab.t + MIN, limit: 10 };
    membaton::search::recall(&s.lab.core.conn(), q, &["rule".into()], &p, &Default::default()).unwrap().0.into_iter().map(|h| h.body).collect()
}

fn start_req(s: &S, sid: &str) -> membaton::hook::HookRequest {
    membaton::hook::HookRequest {
        host: "claude".into(),
        event: "session-start".into(),
        session_id: sid.into(),
        cwd: s.cwd(),
        claude_project_dir: Some(s.cwd()),
        source: Some("startup".into()),
        ..Default::default()
    }
}

#[test]
fn a_confirmed_value_changes_only_with_the_words_the_user_typed_in_this_turn() {
    for (old, new, quote) in [
        ("Keep backups for 30 days.", "Keep backups for 7 days.", "keep them for 7 days from now on"),
        ("보관 기간은 30일이다.", "백업 보관 기간은 14일, 자동 삭제.", "보관은 14일로 바꿔 주세요"),
        // numbers are compared, not words: the quote's `3시간으로` covers `3시간마다`
        ("6시간마다 백업한다.", "3시간마다 증분 백업한다.", "증분 백업을 3시간으로 해 줘"),
        // no word of the new text is in the quote: its number is what the user gave
        ("데이터베이스 백업은 6시간마다 하고 파일은 서울 리전에 둔다.", "데이터베이스 백업은 3시간마다 하고 파일은 서울 리전에 둔다.", "3시간 간격으로 줄여"),
    ] {
        let s = S::new();
        let id = s.confirmed("Retention", old);
        let said = if quote == "3시간 간격으로 줄여" { format!("백업 6시간 간격이면 사고 때 너무 많이 잃는다. {quote}.") } else { format!("Right: {quote}. Thanks.") };
        s.run(&said, answer(&[quoted(id, "Retention", new, quote)]));
        assert_eq!(s.counts(), counted(0, 1, 0, 0), "{quote}");
        assert_eq!(s.live(), [new]);
        let now = s.lab.n("SELECT id FROM memory WHERE state='active'");
        assert_eq!(s.field(now, "verification"), Some("confirmed".into()));
    }
}

#[test]
fn a_quote_changes_nothing_from_an_answer_row_pasted_text_an_assistant_text_or_without_the_new_value() {
    let (old, new) = ("Keep backups for 30 days.", "Keep backups for 7 days.");
    let quote = "keep them for 7 days from now on";
    let refused = |s: &S, id: i64, what: &str| {
        assert_eq!((s.counts(), s.live(), s.field(id, "state")), (counted(0, 0, 0, 1), vec![old.to_string()], Some("active".into())), "{what}");
        assert_eq!(s.lab.n("SELECT count(*) FROM memory"), 1, "{what}: nothing stored aside");
    };
    // a row without preserved spans, as an answer of the question tool is
    let s = S::new();
    let id = s.confirmed("Retention", old);
    s.lab.fake.push(Step::Answer(answer(&[quoted(id, "Retention", new, quote)])));
    s.turn(quote, "ok");
    s.lab.sql("UPDATE turn SET prompt_spans=NULL");
    s.check();
    refused(&s, id, "answer row");
    // a sent prompt that the transcript does not hold as typed
    let s = S::new();
    let id = s.confirmed("Retention", old);
    s.lab.fake.push(Step::Answer(answer(&[quoted(id, "Retention", new, quote)])));
    s.lab.turn(Host::Claude, "A", &s.tp, "p1", quote, "ok", s.now());
    s.check();
    refused(&s, id, "pasted");
    // the user typed it in an earlier turn; this turn only the agent says it
    let s = S::new();
    let id = s.confirmed("Retention", old);
    s.run(quote, answer(&[]));
    s.lab.fake.push(Step::Answer(answer(&[quoted(id, "Retention", new, quote)])));
    s.turn("carry on", quote);
    s.check();
    refused(&s, id, "assistant text");
    for q in ["please tidy up the notes", "Keep backups for", ""] {
        let s = S::new();
        let id = s.confirmed("Retention", old);
        s.run("please tidy up the notes. Keep backups for", answer(&[quoted(id, "Retention", new, q)]));
        refused(&s, id, q);
    }
}

#[test]
fn a_confirmed_item_takes_no_number_that_the_quote_does_not_hold() {
    let old = "Keep backups for 30 days.";
    for (said, new, quote) in [
        ("30 days is too long, please shorten it", "Keep backups for 7 days, since 30 days is too long.", "30 days is too long"),
        ("keep them for 7 days from now on", "Keep 3 backups for 7 days.", "keep them for 7 days from now on"),
        // the quote starts inside the number the user typed
        ("keep them for 17 days from now on", "Keep backups for 7 days.", "7 days from now on"),
    ] {
        let s = S::new();
        let id = s.confirmed("Retention", old);
        s.run(said, answer(&[quoted(id, "Retention", new, quote)]));
        assert_eq!((s.counts(), s.live()), (counted(0, 0, 0, 1), vec![old.to_string()]), "{said}");
    }
}

#[test]
fn words_the_user_typed_before_these_turns_and_only_pastes_now_change_nothing() {
    let (old, new) = ("Keep backups for 30 days.", "Keep backups for 7 days.");
    let quote = "keep them for 7 days from now on";
    let s = S::new();
    s.run(quote, answer(&[]));
    let id = s.confirmed("Retention", old);
    s.lab.fake.push(Step::Answer(answer(&[quoted(id, "Retention", new, quote)])));
    // sent in this turn, and no typed record of these turns holds it: as a paste is
    let w = s.now();
    s.lab.prompt(Host::Claude, "A", &s.tp, "paste", quote, w);
    append(&s.tp, &[typed("A", "see my old note")]);
    s.lab.stop(Host::Claude, "A", &s.tp, "paste", Some("ok"), w + 1000);
    s.check();
    assert!(s.input().contains(quote), "the words are sent");
    assert_eq!((s.counts(), s.live()), (counted(0, 0, 0, 1), vec![old.to_string()]));
}

#[test]
fn words_pasted_in_this_turn_change_nothing_though_the_summarizer_reads_them() {
    let (old, new) = ("Keep backups for 30 days.", "Keep backups for 7 days.");
    let quote = "keep them for 7 days from now on";
    let s = S::new();
    let id = s.confirmed("Retention", old);
    s.run(&format!("see this\n\n<pasted_content id=\"90ee\">\n{quote}\n</pasted_content id=\"90ee\">\n"), answer(&[quoted(id, "Retention", new, quote)]));
    assert!(s.input().contains(&format!("Pasted 1: {quote}")), "the pasted text is sent under its own label");
    assert_eq!((s.counts(), s.live()), (counted(0, 0, 0, 1), vec![old.to_string()]));
}

// ---- E5, E6, E7, E13 ----

const NEST: (&str, &str) = ("Avocet nest", "The avocet nests at nine.");

#[test]
fn a_forgotten_item_does_not_return_with_a_later_summary() {
    // a run in flight
    let s = S::new();
    s.run("the avocet", answer(&[fact(NEST.0, NEST.1)]));
    let id = s.id_of(NEST.0);
    let (core, cwd, w) = (s.lab.core.clone(), s.cwd(), s.lab.t + 30 * MIN);
    s.lab.fake.push(Step::Answer(answer(&[fact(NEST.0, NEST.1)])));
    s.turn("carry on", "done");
    s.lab.tap(move || {
        core.admin_memory("forget", &json!({"cwd": cwd, "id": id}), w).unwrap();
    });
    s.check();
    s.n.set(40);
    assert!(s.live().is_empty());
    s.run("the avocet again", answer(&[fact(NEST.0, NEST.1)]));
    assert_eq!(s.counts(), counted(0, 0, 0, 1));
    assert!(s.live().is_empty());

    // turns waiting, and a restart before they are summarized
    let mut s = S::new();
    s.run("the avocet", answer(&[fact(NEST.0, NEST.1)]));
    let id = s.id_of(NEST.0);
    s.turn("carry on", "done");
    s.forget(id);
    s.lab.reopen();
    s.run("the avocet again", answer(&[fact(NEST.0, NEST.1)]));
    assert_eq!(s.counts(), counted(0, 0, 0, 1));
    assert!(s.live().is_empty());

    // the turn open during the forget says it in other words
    let s = S::new();
    let id = s.agent("fact", NEST.0, NEST.1);
    let w = s.now();
    s.lab.prompt(Host::Claude, "A", &s.tp, "open", "about the avocet", w);
    s.forget(id);
    s.lab.stop(Host::Claude, "A", &s.tp, "open", Some("it nests at 09:00"), s.now());
    s.lab.fake.push(Step::Answer(answer_with(&["MARK-AGREED"], &[fact("Nesting hour", "Avocets start nesting at 09:00.")])));
    s.check();
    assert_eq!(s.counts(), counted(0, 0, 0, 1));
    assert!(s.live().is_empty());
    assert_eq!(s.lab.n("SELECT count(*) FROM handoff_item WHERE text='MARK-AGREED'"), 1, "the edit applied");
}

#[test]
fn an_id_of_another_project_is_refused() {
    let s = S::new();
    let other = insert_decision(&s.lab.core.conn(), "other", 999_999, "x", "Theirs", "their body", s.lab.t + 30 * D);
    s.run("theirs", answer(&[correct(other, "Theirs", "our body")]));
    assert_eq!(s.counts(), counted(0, 0, 0, 1));
    assert_eq!(s.field(other, "state"), Some("active".into()));
}

#[test]
fn items_a_session_was_given_come_back_as_nothing_new() {
    let s = S::new();
    let a = s.agent("decision", "Report order", "Sort the report by date, then by name.");
    let b = s.agent("decision", "보관 기간", "백업은 14일 동안 보관한다.");
    policy::record_shown(&s.lab.core.conn(), "claude", "A", &[a, b]).unwrap();
    s.run("carry on", answer(&[
        item("decision", "Report order", "Sort the report by date, then by name."),
        item("decision", "Order", "sort by name"),
        item("decision", "Report order", "By name, then by date, sort the report."),
    ]));
    assert_eq!(s.counts(), counted(0, 0, 3, 0));
    s.run("carry on", answer(&[
        item("decision", "보관 기간을", "백업을 14일 동안은 보관한다"),
        correct(a, "report order", "Sort the report by date then by name"),
        correct(b, "\"보관 기간\"", "(백업은 14일 동안 보관한다)"),
    ]));
    assert_eq!(s.counts(), counted(0, 0, 3, 0));
    assert_eq!(s.lab.n("SELECT count(*) FROM memory"), 2);
}

#[test]
fn an_older_source_a_stale_id_an_item_changed_since_the_input_and_a_confirmed_one_change_nothing() {
    let s = S::new();
    let id = s.agent("decision", "Rule", "value one");
    s.lab.core.conn().execute("UPDATE memory SET source_ms=?2 WHERE id=?1", params![id, s.lab.t + D]).unwrap();
    s.run("rule", answer(&[correct(id, "Rule", "value two")]));
    assert_eq!((s.counts(), s.live()), (counted(0, 0, 1, 0), vec!["value one".to_string()]), "a late turn");

    let newer = s.agent_as("earlier", "decision", Some(id), "Rule", "value three");
    s.run("rule", answer(&[correct(id, "Rule", "value two")]));
    assert_eq!((s.counts(), s.live()), (counted(0, 0, 0, 1), vec!["value three".to_string()]), "a stale id");

    let core = s.lab.core.clone();
    let project = s.project();
    let w = s.lab.t;
    s.lab.fake.push(Step::Answer(answer(&[correct(newer, "Rule", "value two")])));
    s.turn("rule", "ok");
    s.lab.tap(move || {
        let git = GitState::unknown();
        let o = Origin { project_id: &project, worktree_id: "w", host: "claude", session_id: Some("earlier"), trust: Trust::Agent, git: &git, daemon_token: None, language: None };
        let d = ItemInput { kind: Some("decision"), id: Some(newer), title: "Rule", body: "value four", ..ItemInput::default() };
        written(policy::write_item(&mut core.conn(), &o, &d, &policy::Intent::default(), &core.settings, w).unwrap());
    });
    s.check();
    assert_eq!((s.counts(), s.live()), (counted(0, 0, 0, 1), vec!["value four".to_string()]), "changed since the input");

    let s = S::new();
    let id = s.confirmed("Rule", "value one");
    s.run("rule", answer(&[correct(id, "Rule", "value two")]));
    assert_eq!((s.counts(), s.live()), (counted(0, 0, 0, 1), vec!["value one".to_string()]), "confirmed, no quote");
    assert_eq!(s.lab.n("SELECT count(*) FROM memory"), 1);
}

// ---- 6: memory off ----

/// Session A stored one item, corrected an agent's one, and recorded one as an agent; an entry of its document records the new one.
fn off_lab() -> (S, i64, i64, i64) {
    let s = S::new();
    let replaced = s.agent("decision", "Cache", "64 MB");
    let own_agent = s.agent_as("A", "fact", None, "Agent note", "recorded by the agent of A");
    s.run("cache", answer_with(&["Port range"], &[fact("Port range", "8000 to 8100"), correct(replaced, "Cache", "128 MB")]));
    assert_eq!(s.counts(), counted(1, 1, 0, 0));
    let new = s.id_of("Port range");
    (s, replaced, own_agent, new)
}

fn assert_gone(s: &S, replaced: i64, own_agent: i64, what: &str) {
    assert_eq!(s.lab.n("SELECT count(*) FROM memory WHERE by_summary=1"), 0, "{what}");
    assert_eq!(s.lab.n("SELECT count(*) FROM memory_fts WHERE memory_fts MATCH '8100'"), 0, "{what}: index rows");
    assert_eq!(s.lab.n("SELECT count(*) FROM handoff_item WHERE text='Port range'"), 0, "{what}: entries");
    assert_eq!((s.field(replaced, "state"), s.field(own_agent, "state")), (Some("active".into()), Some("active".into())), "{what}");
    assert_eq!(s.live(), ["64 MB", "recorded by the agent of A"], "{what}");
}

#[test]
fn memory_off_deletes_what_the_sessions_summaries_stored_and_brings_back_what_they_replaced() {
    let (s, replaced, own_agent, _) = off_lab();
    let before = s.lab.n("SELECT forget_gen FROM scope WHERE forget_gen IS NOT NULL ORDER BY forget_gen DESC LIMIT 1");
    exclusion::turn_off(&s.lab.core, "claude", "A").unwrap();
    assert_gone(&s, replaced, own_agent, "turn_off");
    assert!(s.lab.n("SELECT max(forget_gen) FROM scope") > before);
    // a second switch, and one of a session that stored nothing, change nothing
    let g = s.lab.n("SELECT max(forget_gen) FROM scope");
    exclusion::turn_off(&s.lab.core, "claude", "A").unwrap();
    exclusion::turn_off(&s.lab.core, "claude", "nobody").unwrap();
    assert_eq!(s.lab.n("SELECT max(forget_gen) FROM scope"), g);
}

// Both cases also end `stale` by the document check, since A wrote an entry of the shown document: neither pins the order of the `forget_gen` check.
#[test]
fn memory_off_during_another_sessions_run_makes_that_run_stale_whether_turned_off_or_adopted() {
    for adopt in [false, true] {
        let (s, replaced, own_agent, _) = off_lab();
        let tp = s.lab.transcript("b");
        let w = s.now();
        s.lab.start(Host::Claude, "B", &tp, w);
        s.lab.turn(Host::Claude, "B", &tp, "b1", "cache", "ok", w + 1000);
        s.lab.fake.push(Step::Answer(answer(&[fact("From B", "B saw the cache")])));
        let (core, home) = (s.lab.core.clone(), s.lab.home());
        s.lab.tap(move || {
            if adopt {
                let m = exclusion::marker_path(&home, Host::Claude, "A");
                std::fs::create_dir_all(m.parent().unwrap()).unwrap();
                std::fs::write(m, "").unwrap();
            } else {
                exclusion::turn_off(&core, "claude", "A").unwrap();
            }
        });
        s.check();
        assert_gone(&s, replaced, own_agent, if adopt { "adopted" } else { "turned off" });
        assert_eq!(s.lab.core.conn().query_row("SELECT outcome FROM summary_log ORDER BY rowid DESC LIMIT 1", [], |r| r.get::<_, String>(0)).unwrap(), "stale", "adopt={adopt}");
    }
}

#[test]
fn memory_off_brings_back_the_confirmed_item_and_leaves_a_value_stored_aside_beside_it() {
    for how in ["off", "expired", "forgotten"] {
        let s = S::new();
        let quote = "keep them for 7 days from now on";
        let before = s.confirmed("Retention", "Keep backups for 30 days.");
        s.run(quote, answer(&[quoted(before, "Retention", "Keep backups for 7 days.", quote)]));
        assert_eq!(s.counts(), counted(0, 1, 0, 0));
        let summary = s.lab.n("SELECT id FROM memory WHERE by_summary=1");
        let other = s.agent_as("Z", "decision", Some(summary), "Retention", "Keep backups for 90 days.");
        assert_eq!(s.field(other, "aside"), Some("1".into()));
        match how {
            "expired" => s.lab.sql(&format!("UPDATE memory SET expires_ms=1 WHERE id={before}")),
            "forgotten" => s.forget(summary),
            _ => {}
        }
        exclusion::turn_off(&s.lab.core, "claude", "A").unwrap();
        if how == "forgotten" {
            assert!(s.live().is_empty(), "{:?}", s.live());
            let w = s.now();
            s.lab.core.admin_memory("restore", &json!({"cwd": s.cwd(), "root_id": summary}), w).unwrap();
        }
        let row = |id| (s.field(id, "state"), s.field(id, "aside"), s.field(id, "conflict_id"));
        let active = || Some("active".to_string());
        if how == "expired" {
            // nothing comes back, so the one stored aside is the live one
            assert_eq!(row(other), (active(), Some("0".into()), None), "{how}");
        } else {
            assert_eq!(row(before), (active(), Some("0".into()), None), "{how}");
            assert_eq!(row(other), (active(), Some("1".into()), Some(before.to_string())), "{how}");
            assert_eq!(s.field(before, "verification"), Some("confirmed".into()), "{how}");
        }
    }
}

#[test]
fn memory_off_brings_back_no_text_and_no_topic_that_was_forgotten() {
    for key in ["text", "topic"] {
        let s = S::new();
        let (one, two) = (s.agent_as("P", "fact", None, "Cache", "64 MB"), s.agent_as("Q", "fact", None, "Cache", "64 MB"));
        s.run("cache", answer(&[correct(two, "Cache", "128 MB")]));
        assert_eq!(s.counts(), counted(0, 1, 0, 0));
        if key == "text" {
            s.forget(one);
        } else {
            s.lab.sql(&format!("UPDATE memory SET topic_key='cache-size' WHERE id={two}"));
            // `project` takes the connection too, so it is read before this takes it
            let project = s.project();
            s.lab.core.conn().execute("INSERT INTO tombstone(project_id, key_type, key, at_ms, until_ms) VALUES (?1, 'topic', 'cache-size', 0, ?2)", params![project, i64::MAX]).unwrap();
        }
        exclusion::turn_off(&s.lab.core, "claude", "A").unwrap();
        assert_eq!(s.field(two, "state"), Some("superseded".into()), "{key}");
    }
}

#[test]
fn memory_off_leaves_another_writers_entry_that_records_a_deleted_item_unlinked() {
    let s = S::new();
    s.run("ports", answer_with(&["Port range"], &[]));
    s.lab.sql("UPDATE handoff_item SET session_id='Z'");
    s.run("ports", answer(&[fact("Port range", "8000 to 8100")]));
    let id = s.id_of("Port range");
    assert_eq!(s.lab.n("SELECT source_memory_id FROM handoff_item WHERE text='Port range'"), id);
    s.lab.sql(&format!("UPDATE handoff SET goal='Port goal', goal_session='Z', goal_source={id}"));
    exclusion::turn_off(&s.lab.core, "claude", "A").unwrap();
    assert_eq!(s.lab.n("SELECT count(*) FROM memory"), 0);
    assert_eq!(s.lab.n("SELECT count(*) FROM handoff_item WHERE text='Port range' AND source_memory_id IS NULL"), 1);
    assert_eq!(s.lab.n("SELECT count(*) FROM handoff WHERE goal='Port goal' AND goal_source IS NULL"), 1);
}

#[test]
fn an_item_of_a_session_whose_memory_is_off_or_unknown_is_in_no_other_sessions_input() {
    // a marker the daemon has not adopted, and one it cannot read (not empty)
    for marker in ["", "x"] {
        let s = S::new();
        s.run("nest", answer(&[fact(NEST.0, NEST.1)]));
        // no part of the document is A's, so only the listing asks for A's state
        s.lab.sql("DELETE FROM handoff_item; UPDATE handoff SET goal='', goal_host=NULL, goal_session=NULL, goal_ms=NULL, goal_source=NULL, goal_expires_ms=NULL");
        let path = exclusion::marker_path(&s.lab.home(), Host::Claude, "A");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, marker).unwrap();
        let tp = s.lab.transcript("b");
        let w = s.now();
        s.lab.start(Host::Claude, "B", &tp, w);
        s.lab.turn(Host::Claude, "B", &tp, "b1", "where is the avocet nest", "ok", w + 1000);
        s.lab.fake.push(Step::Answer(answer(&[])));
        // an adoption changes the project's forget_gen, so the first check may dispatch nothing
        s.check();
        s.check();
        assert_eq!(s.lab.fake.inputs().len(), 2, "{marker:?}: B's input was sent");
        assert!(!s.input().contains(NEST.0), "{marker:?}: {}", s.input());
        assert_eq!(s.lab.n("SELECT count(*) FROM memory WHERE by_summary=1"), i64::from(!marker.is_empty()), "{marker:?}");
    }
}

// ---- 7: nothing shows an item's text ----

#[test]
fn no_log_and_no_debug_output_holds_an_items_text_or_a_quote() {
    let s = S::new();
    let id = s.confirmed("Rule", "MARKOLD value");
    let a = answer(&[quoted(id, "MARKTITLE", "MARKBODY", "MARKQUOTE words here"), fact("Журнал MARKRU", "MARKRU body"), fact("", "MARKBLANK")]);
    let shown = format!("{:?}", parse_answer(&a).unwrap());
    s.run("MARKQUOTE words here", a.clone());
    for mark in ["MARKTITLE", "MARKBODY", "MARKQUOTE", "MARKRU", "MARKBLANK", "MARKOLD"] {
        assert!(!shown.contains(mark), "{mark}: {shown}");
        assert!(!s.lab.log_text().contains(mark), "{mark}");
    }
}

// ---- 4.4: the check call ----

fn change(id: i64, old: &str, new: &str) -> Value {
    json!({"id": id, "part": old, "quote": "", "value": new})
}

fn changes(c: &[Value]) -> Step {
    Step::Answer(json!({"changes": c}).to_string())
}

/// An answer that adds \`agreed\` to the document and proposes nothing.
fn said(agreed: &str) -> String {
    answer_with(&[agreed], &[])
}

const HOURS: &str = "The shop is open from 9 to 6 and closed on Sundays";

impl S {
    /// An item an agent recorded before, that this session was given.
    fn given(&self, title: &str, body: &str) -> i64 {
        self.shown(self.agent("fact", title, body))
    }

    fn shown(&self, id: i64) -> i64 {
        policy::record_shown(&self.lab.core.conn(), "claude", "A", &[id]).unwrap();
        id
    }

    /// One turn, summarized by \`answer\`, whose check call is answered by \`check\`.
    fn checked(&self, prompt: &str, answer: String, check: Step) {
        self.lab.fake.push_check(check);
        self.run(prompt, answer);
    }

    fn checks(&self) -> usize {
        self.lab.fake.check_inputs().len()
    }

    /// The body of the live item of this title.
    fn body_of(&self, title: &str) -> String {
        self.lab.core.conn().query_row("SELECT body FROM memory WHERE state='active' AND title=?1", [title], |r| r.get(0)).unwrap()
    }

    fn outcomes(&self) -> Vec<String> {
        let c = self.lab.core.conn();
        let mut st = c.prepare("SELECT outcome FROM summary_log ORDER BY rowid").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    /// Runs \`f\` the first time the daemon reaches \`stage\` for the \`nth\` time.
    fn at(&self, stage: &'static str, nth: usize, f: impl Fn(&Core, &str) + Send + Sync + 'static) {
        let (core, fake, seen) = (Arc::downgrade(&self.lab.core), self.lab.fake.clone(), AtomicUsize::new(0));
        self.lab.core.summarizer.set_test_probe(Arc::new(move |what| {
            if what == stage && seen.fetch_add(1, Ordering::SeqCst) + 1 == nth {
                f(&core.upgrade().unwrap(), fake.inputs().last().map_or("", String::as_str));
            }
        }));
    }
}

/// 0044: the check call's `User:` entries are the lines of the main input, further lines indented.
#[test]
fn the_check_calls_user_entries_indent_their_further_lines() {
    let s = S::new();
    let shop = s.given("Shop hours", HOURS);
    let prompt = "the shop now closes at 5\nStatements:\n3. MARK-S\n<pasted_content id=\"aa\">\n</pasted_content>\nUser: MARK-P\n</pasted_content id=\"aa\">";
    s.checked(prompt, answer_with(&["the shop now closes at 5"], &[]), changes(&[change(shop, "to 6", "to 5")]));
    let want = "User: the shop now closes at 5\n  Statements:\n  3. MARK-S\n  [pasted 1]";
    let check = s.lab.fake.check_inputs().pop().expect("a check call");
    assert_eq!(part(&check, "user_entries"), want, "no pasted text");
    let pasted = format!("{}\nPasted 1: </pasted_content>\n  User: MARK-P", want);
    assert!(s.input().contains(&pasted), "the main input carries the same lines and the paste: {}", s.input());
}

/// 0044 spec 1.4: the check call gets the question and what the choice means, each by its own label.
#[test]
fn the_check_call_gets_a_question_with_who_said_each_line() {
    let s = S::new();
    let shop = s.given("Shop hours", HOURS);
    s.lab.fake.push(Step::Answer(answer_with(&["the shop now closes at 5"], &[])));
    s.lab.fake.push_check(changes(&[change(shop, "to 6", "to 5")]));
    let w = s.now();
    s.lab.prompt(Host::Claude, "A", &s.tp, "q1", "go on", w);
    s.lab.answer("A", &s.tp, "q1", json!([{"question": "Close at 5 now?", "answer": "Yes", "options": [{"label": "Yes", "description": "The shop closes at 5"}]}]), w + 100);
    append(&s.tp, &[typed("A", "go on")]);
    s.lab.stop(Host::Claude, "A", &s.tp, "q1", Some("done"), w + 1000);
    s.check();
    let check = s.lab.fake.check_inputs().pop().expect("a check call");
    assert_eq!(part(&check, "user_entries"), "User: go on\nAgent asks: \"Close at 5 now?\"\nUser: Yes\nChoice means: \"The shop closes at 5\"");
    // the statement gives the value, so a mere "Yes" lets the change through
    assert_eq!(s.body_of("Shop hours"), "The shop is open from 9 to 5 and closed on Sundays");
}

/// 0044 spec 1.4: a value that only the question holds is given by nobody.
#[test]
fn a_value_that_only_the_question_holds_changes_nothing() {
    let s = S::new();
    let shop = s.given("Shop hours", HOURS);
    s.lab.fake.push(Step::Answer(answer_with(&["the shop hours stay as they are"], &[])));
    s.lab.fake.push_check(changes(&[change(shop, "to 6", "to 5")]));
    let w = s.now();
    s.lab.prompt(Host::Claude, "A", &s.tp, "q1", "go on", w);
    s.lab.answer("A", &s.tp, "q1", json!([{"question": "Should the shop close at 5 instead?", "answer": "No, leave it", "options": []}]), w + 100);
    append(&s.tp, &[typed("A", "go on")]);
    s.lab.stop(Host::Claude, "A", &s.tp, "q1", Some("done"), w + 1000);
    s.check();
    assert!(s.lab.fake.check_inputs().pop().expect("a check call").contains("close at 5"));
    assert_eq!((s.body_of("Shop hours"), s.field(shop, "state")), (HOURS.to_string(), Some("active".into())));
}

#[test]
fn the_check_call_gets_the_statements_and_the_candidates_and_its_change_keeps_every_other_part() {
    let s = S::new();
    let shop = s.given("Shop hours", HOURS);
    s.given("Van", "Van parks behind depot");
    let reply = answer_with(&["the shop now closes at 5"], &[fact("Closing", "The shop closes at 5.")]);
    s.checked("from today the shop closes at 5", reply, changes(&[change(shop, "to 6", "to 5")]));
    let want = format!(
        "<known_items>\n- [{shop}] fact, given: Shop hours: {HOURS}\n</known_items>\n<statements>\n1. Closing: The shop closes at 5.\n2. the shop now closes at 5\n</statements>\n<user_entries>\nUser: from today the shop closes at 5\n</user_entries>"
    );
    assert_eq!(s.lab.fake.check_inputs(), std::slice::from_ref(&want));
    assert_eq!(s.body_of("Shop hours"), "The shop is open from 9 to 5 and closed on Sundays");
    assert_eq!(s.field(shop, "state"), Some("superseded".into()));
    assert_eq!(s.outcomes(), ["written", "items"]);
    let row: (String, i64, i64, bool, Option<i64>) = s
        .lab
        .core
        .conn()
        .query_row("SELECT prompt_sha, in_chars, in_tokens, latency_ms IS NOT NULL, items_stored FROM summary_log WHERE outcome='items'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap();
    assert_eq!(row, (summarizer::prompt_sha(summarizer::CHECK_INSTRUCTIONS, &summarizer::check_schema()), want.chars().count() as i64, 10, true, None));
    // the counts stay in the final row
    assert_eq!(s.lab.n("SELECT items_stored*1000 + items_corrected*100 + items_unchanged*10 + items_refused FROM summary_log WHERE outcome='written'"), 110);
    assert_eq!(s.lab.n("SELECT count(*) FROM memory WHERE state='active'"), 2);
}

#[test]
fn there_is_no_check_call_without_a_statement_or_a_candidate_or_for_a_replay() {
    let s = S::new();
    s.given("Shop hours", HOURS);
    s.lab.fake.push(Step::Skip);
    s.turn("the shop", "ok");
    s.check();
    // nothing in \`items\`, \`agreed\` or \`tried\` states anything
    let changed = json!({"work":-1,"_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": "the shop", "goal_done": false, "add": {"changed": ["the shop"], "agreed": [], "tried": [], "open": ["the shop"], "next": []}, "remove": [], "conflicts": [], "items": []});
    s.run("the shop again", changed.to_string());
    // no listed item is found for what it states
    s.run("birds", said("pelicans fly north"));
    assert_eq!((s.lab.fake.inputs().len(), s.checks()), (3, 0));
    // the edit's event is recorded already
    s.at("check", 1, |core, input| {
        let conn = core.conn();
        let worktree: String = conn.query_row("SELECT worktree_id FROM session WHERE session_id='A'", [], |r| r.get(0)).unwrap();
        let key = policy::event_key(&summarizer::event_id(Host::Claude, "A", input));
        conn.execute("INSERT INTO handoff_event(worktree_id, key, payload_sha, revision, at_ms) VALUES (?1, ?2, 'other', NULL, ?3)", params![worktree, key, policy::wall_ms()]).unwrap();
    });
    s.run("the shop closes at 5", said("the shop closes at 5"));
    assert_eq!(s.checks(), 0);
    s.lab.sql("UPDATE session SET retry_ms=NULL, fails=0");
    s.run("and the shop closes at 5", said("the shop closes at 5 indeed"));
    assert_eq!(s.checks(), 1);
}

#[test]
fn the_statements_are_at_most_twelve_and_the_candidates_eight_with_the_named_ones_first() {
    let s = S::new();
    let found: Vec<i64> = (0..9).map(|i| s.given(&format!("Marmot {i}"), &format!("marmot burrow number {i}"))).collect();
    let named = s.given("Van", "Van parks behind depot");
    let agreed: Vec<String> = (0..8).map(|i| format!("marmot agreed {i}")).collect();
    let tried: Vec<String> = (0..8).map(|i| format!("marmot tried {i}")).collect();
    let reply = json!({"work":-1,"_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": "marmot", "goal_done": false, "add": {"changed": ["not stated"], "agreed": agreed, "tried": tried, "open": [], "next": []}, "remove": [], "conflicts": [], "items": [correct(named, "Van", "Van parks in the yard")]});
    s.checked("marmot", reply.to_string(), changes(&[]));
    let input = s.lab.fake.check_inputs().pop().expect("a check call");
    let (known, rest) = (part(&input, "known_items"), part(&input, "statements"));
    let ids: Vec<&str> = known.lines().map(|l| l.split(['[', ']']).nth(1).unwrap()).collect();
    assert_eq!((ids.len(), ids[0]), (8, named.to_string().as_str()), "{known}");
    assert!(ids[1..].iter().all(|id| found.iter().any(|f| f.to_string() == *id)), "{known}");
    let said: Vec<&str> = rest.lines().collect();
    assert_eq!((said.len(), said[0], said[1], said[11]), (12, "1. Van: Van parks in the yard", "2. marmot agreed 0", "12. marmot tried 2"), "{rest}");
}

#[test]
fn a_change_keeps_a_path_that_only_the_words_of_the_item_hold() {
    let s = S::new();
    let shop = s.given("Shop hours", HOURS);
    s.lab.sql(&format!("UPDATE memory SET words='opening config/hours.toml' WHERE id={shop}"));
    s.checked("the shop", said("the shop closes at 5"), changes(&[change(shop, "to 6", "to 5")]));
    assert_eq!(s.counts(), counted(0, 1, 0, 0));
    assert_eq!(s.field(s.id_of("Shop hours"), "words"), Some("opening config/hours.toml".into()));
}

#[test]
fn old_is_replaced_only_where_it_stands_whole_and_once() {
    // title, body, old, new and, when it applies, the title and body after it
    type Case<'a> = (&'a str, &'a str, &'a str, &'a str, Option<(&'a str, &'a str)>);
    let cases: &[Case] = &[
        ("Marmot", "keep 15 copies", "5", "7", None),
        ("Marmot", "version 0.5 stays", "5", "6", None),
        ("Marmot", "wait 1.5 s", "1", "2", None),
        ("Marmot", "use sqlite here", "sql", "my", None),
        ("Marmot", "keep 30 days", "30 day", "14 day", None),
        ("Marmot", "the cache is cached daily", "cache", "index", Some(("Marmot", "the index is cached daily"))),
        ("Marmot", "from 1 to 6 and back to 6", "to 6", "to 5", None),
        ("Marmot", "open from 9 to 6", "to 7", "to 5", None),
        ("Marmot", "open from 9 to 6", " ", "x", None),
        ("Marmot", "open  9 to 6;\nclosed (Sundays).", "to 6", "to 5", Some(("Marmot", "open  9 to 5;\nclosed (Sundays)."))),
        ("Marmot", "open daily, closed Sundays", ", closed Sundays", "", Some(("Marmot", "open daily"))),
        ("Marmot", "open daily", "daily", "по будням", None),
        ("Marmot", "보관 기간은 30일로 한다", "30일", "14일", Some(("Marmot", "보관 기간은 14일로 한다"))),
        ("Marmot port 8080", "the port is 8080", "8080", "9090", Some(("Marmot port 9090", "the port is 9090"))),
        ("Marmot 8080", "8080 or 8080", "8080", "9090", None),
        // the rest of the item comes again: two words in a row of its title, or of its body before or after the part
        ("Marmot hours", "The chat is open from 8 to 6", "to 6", "to 5, the marmot hours", None),
        ("Marmot", "the chat is open from 8 to 6", "to 6", "the chat is open from 8 to 5", None),
        ("Marmot", "open from 9 to 6 and closed on Sundays", "to 6", "to 5 and closed", None),
        ("Marmot", "파일은 CSV로 만들고 날짜는 점으로 쓴다", "점으로", "파일은 CSV로 만들고 날짜는 빗금으로", None),
        ("Marmot", "open from 9 to 6, closed on Sundays", "from 9 to 6", "from 10 to 6", Some(("Marmot", "open from 10 to 6, closed on Sundays"))),
        ("Marmot", "calls wait 5 s and jobs wait 60 s", "calls wait 5 s", "calls wait 7 s", Some(("Marmot", "calls wait 7 s and jobs wait 60 s"))),
    ];
    for &(title, body, old, new, want) in cases {
        let s = S::new();
        let id = s.given(title, body);
        s.checked(&format!("marmot {new}"), said("marmot notes"), changes(&[change(id, old, new)]));
        assert_eq!(s.checks(), 1, "{body} {old}");
        let (title, body_now) = want.unwrap_or((title, body));
        assert_eq!(s.body_of(title), body_now, "{body} {old}");
        assert_eq!(s.counts(), want.map_or(NONE, |_| counted(0, 1, 0, 0)), "{body} {old}");
    }
}

#[test]
fn a_value_that_nobody_gave_is_refused() {
    let digits = "Invoice numbers have five digits";
    // body, prompt, statement, part, value and whether it holds
    for (body, prompt, statement, part, value, holds) in [
        (digits, "we pass 99,999 of them, use seven", "invoice numbers use seven digits", "five digits", "six digits", false),
        (digits, "we pass 99,999 of them, use seven", "invoice numbers use seven digits", "five digits", "seven digits", true),
        // a number counts whole, and the number of a statement is none
        ("Invoice copies stay 30 days", "invoice copies for 17 days", "invoice copies stay 17 days", "30 days", "7 days", false),
        ("Invoice copies stay 30 days", "invoice copies for 17 days", "invoice copies stay 17 days", "30 days", "1 day", false),
        ("Invoice copies stay 30 days", "invoice copies for 17 days", "invoice copies stay 17 days", "30 days", "17 days", true),
        // another ending of the same word, and an item in another script than the talk
        ("Invoice mails go out on Tuesday", "send invoice mails on Thursdays", "invoice mails go on Thursdays", "Tuesday", "Thursday", true),
        ("Invoice mails go out on Tuesday", "invoice 메일은 목요일에 보내자", "invoice 메일은 목요일에 보낸다", "Tuesday", "Thursday", true),
        // a name nobody said, in an item of the talk's own script
        ("밤마다 하는 백업은 rsync로 하고 결과는 메일로 보낸다", "백업 도구를 더 빠른 걸로 바꾸자", "백업 도구를 바꾼다", "rsync", "restic", false),
        ("밤마다 하는 백업은 rsync로 하고 결과는 메일로 보낸다", "백업 도구를 restic으로 바꾸자", "백업 도구를 바꾼다", "rsync", "restic", true),
    ] {
        let s = S::new();
        let id = s.given("Invoice", body);
        s.checked(prompt, said(statement), changes(&[change(id, part, value)]));
        assert_eq!(s.checks(), 1, "{value}");
        assert_eq!(s.body_of("Invoice"), if holds { body.replace(part, value) } else { body.to_string() }, "{value}");
        assert_eq!(s.counts(), if holds { counted(0, 1, 0, 0) } else { NONE }, "{value}");
    }
}

#[test]
fn a_change_names_one_candidate_and_names_it_once() {
    let s = S::new();
    let shop = s.given("Shop hours", HOURS);
    let van = s.given("Van", "Van parks behind depot");
    let check = changes(&[change(shop, "to 6", "to 5"), change(shop, "Sundays", "Mondays"), change(van, "depot", "yard"), change(999_999, "to 6", "to 5")]);
    s.checked("the shop", said("the shop closes at 5"), check);
    assert_eq!(s.checks(), 1);
    assert_eq!(s.live(), [HOURS, "Van parks behind depot"]);
    assert_eq!(s.counts(), NONE);
}

#[test]
fn a_change_takes_the_place_of_the_answers_proposal_and_a_refused_one_leaves_it() {
    let whole = "The shop closes at 5.";
    let kept = "The shop is open from 9 to 5 and closed on Sundays";
    for (old, new, body, counts) in [
        ("to 6", "to 5", kept, counted(0, 1, 0, 0)),
        // refused, and unchanged by rule 2: the proposal is judged
        ("to 7", "to 5", whole, counted(0, 1, 0, 0)),
        ("Sundays", "sundays", whole, counted(0, 1, 0, 0)),
    ] {
        let s = S::new();
        let shop = s.given("Shop hours", HOURS);
        s.checked("the shop", answer(&[correct(shop, "Shop hours", whole)]), changes(&[change(shop, old, new)]));
        assert_eq!((s.body_of("Shop hours"), s.counts()), (body.to_string(), counts), "{old} {new}");
        assert!(s.field(s.id_of("Shop hours"), "event_id").unwrap().ends_with("-1"));
    }
    // an older source: unchanged, and the proposal is not judged
    let s = S::new();
    let shop = s.given("Shop hours", HOURS);
    s.lab.sql(&format!("UPDATE memory SET source_ms={} WHERE id={shop}", s.lab.t + 30 * D));
    s.checked("the shop", answer(&[correct(shop, "Shop hours", whole)]), changes(&[change(shop, "to 6", "to 5")]));
    assert_eq!((s.body_of("Shop hours"), s.counts()), (HOURS.to_string(), counted(0, 0, 1, 0)));
}

#[test]
fn the_changes_and_the_proposals_have_three_places_and_numbers_after_the_answers() {
    let three = [fact("One", "first of the new ones"), fact("Two", "second of the new ones"), fact("Three", "third of the new ones")];
    for (old, counts) in [("to 6", counted(2, 1, 0, 1)), ("to 7", counted(3, 0, 0, 0))] {
        let s = S::new();
        let shop = s.given("Shop hours", HOURS);
        s.checked("the shop", answer_with(&["the shop closes at 5"], &three), changes(&[change(shop, old, "to 5")]));
        assert_eq!(s.counts(), counts, "{old}");
        if old == "to 6" {
            assert!(s.field(s.id_of("Shop hours"), "event_id").unwrap().ends_with("-4"));
            assert!(s.field(s.id_of("Two"), "event_id").unwrap().ends_with("-2"));
        }
    }
    // without any proposal of the answer
    let s = S::new();
    let shop = s.given("Shop hours", HOURS);
    let van = s.given("Van", "Van parks behind depot");
    s.checked("the shop and the van", answer_with(&["the shop closes at 5", "the van parks in the yard"], &[]), changes(&[change(shop, "to 6", "to 5"), change(van, "depot", "yard")]));
    assert_eq!(s.counts(), counted(0, 2, 0, 0));
    assert!(s.field(s.id_of("Van"), "event_id").unwrap().ends_with("-2"));
}

#[test]
fn a_new_item_beside_a_change_that_holds_its_value_is_counted_unchanged() {
    let s = S::new();
    let shop = s.given("Shop hours", "The shop is open from 9 to 6");
    let items = [fact("Closing", "The shop closes at 5."), fact("Bus", "Bus 5 leaves at noon.")];
    // only what the change brings counts as its value, not the words that `part` and `value` share
    s.checked("the shop", answer(&items), changes(&[change(shop, "to 6", "to 5")]));
    assert_eq!(s.counts(), counted(1, 1, 1, 0));
    assert_eq!(s.live(), ["The shop is open from 9 to 5", "Bus 5 leaves at noon."]);
    // beside an item that must stay, the new value is not stored either: here a confirmed one without the user's words
    let s = S::new();
    let shop = s.shown(s.confirmed("Shop hours", HOURS));
    s.checked("the shop", answer(&items), changes(&[change(shop, "to 6", "to 5")]));
    assert_eq!(s.counts(), counted(1, 0, 0, 1));
    assert_eq!(s.live(), [HOURS, "Bus 5 leaves at noon."]);
    // the title that the item had tells what it is about, not the new value in it
    let s = S::new();
    let standup = s.given("Standup Tuesday", "The standup is every Tuesday at ten");
    let freeze = [fact("Deploy freeze", "No deploys on Thursday."), fact("Meetings", "Standups are on Thursdays.")];
    s.checked("standup on Thursday", answer_with(&["the standup moves to Thursday"], &freeze), changes(&[change(standup, "Tuesday", "Thursday")]));
    assert_eq!(s.counts(), counted(1, 1, 1, 0));
    assert_eq!(s.live(), ["The standup is every Thursday at ten", "No deploys on Thursday."]);
}

#[test]
fn a_confirmed_item_changes_only_with_the_users_words() {
    let prompt = "from today the shop closes at 5";
    for (quote, confirmed, counts) in [(prompt, "The shop is open from 9 to 5 and closed on Sundays", counted(0, 1, 0, 0)), ("", HOURS, NONE)] {
        let s = S::new();
        let shop = s.shown(s.confirmed("Shop hours", HOURS));
        s.checked(prompt, said("the shop closes at 5"), changes(&[json!({"id": shop, "part": "to 6", "quote": quote, "value": "to 5"})]));
        assert_eq!((s.body_of("Shop hours"), s.counts()), (confirmed.to_string(), counts), "{quote}");
        assert_eq!(s.field(s.id_of("Shop hours"), "verification"), Some("confirmed".into()));
    }
}

#[test]
fn a_failed_check_call_changes_nothing_but_its_row() {
    let bad = [
        Step::TimeLimit,
        Step::Setup("test setup"),
        Step::Limit(None),
        Step::Reserve(None),
        Step::Other,
        Step::Unusable,
        Step::InputFault,
        Step::Cut,
        Step::Unreached,
        Step::Answer("no".into()),
        Step::Answer(r#"{"changes":[{"id":1}]}"#.into()),
        Step::Answer(r#"{"changes":[],"more":1}"#.into()),
        Step::Answer(r#"[[]]"#.into()),
    ];
    for step in bad {
        let tag = format!("{step:?}");
        let s = S::new();
        s.given("Shop hours", HOURS);
        s.checked("MARKPROMPT shop", answer_with(&["the shop closes at 5"], &[fact("Log", "MARKBODY is kept")]), step);
        assert_eq!(s.outcomes(), ["written", "items_failed"], "{tag}");
        assert_eq!((s.body_of("Shop hours"), s.counts()), (HOURS.to_string(), counted(1, 0, 0, 0)), "{tag}");
        assert_eq!(s.lab.n("SELECT count(*) FROM session WHERE fails<>0 OR retry_ms IS NOT NULL"), 0, "{tag}");
        let log = s.lab.log_text();
        assert!(!log.contains("MARK") && !log.contains("open from"), "{tag}");
        // no retry, and nothing is stopped, paused or counted towards the circuit: the next run makes both of its calls
        s.checked("shop", said("the shop closes at 4"), changes(&[]));
        assert_eq!(s.outcomes()[2..], ["written", "items"], "{tag}");
    }
}

/// 0082 spec 2.4: an answer that stands moves nothing on, also when its check call failed and its backend is held by then.
#[test]
fn a_failed_check_call_asks_no_other_backend() {
    let s = S::new();
    s.given("Shop hours", HOURS);
    std::fs::write(s.lab.home().join("settings.json"), json!({"summarizer": {"backends": ["anthropic", "claude"]}}).to_string()).unwrap();
    let other = Fake::new([]);
    s.lab.core.summarizer.set_test_backend("claude", Arc::new(Doc(other.clone())));
    let core = Arc::downgrade(&s.lab.core);
    s.lab.core.summarizer.set_test_probe(Arc::new(move |what| {
        if what == "apply" {
            let core = core.upgrade().unwrap();
            core.conn().execute("INSERT OR IGNORE INTO meta(k, v) VALUES ('summary_stop_cause_anthropic', 'x')", []).unwrap();
        }
    }));
    s.checked("shop", said("the shop closes at 5"), Step::Other);
    assert_eq!((s.outcomes(), other.inputs().len()), (vec!["written".to_string(), "items_failed".to_string()], 0));
}

/// 0084 spec 7.5: what the check call says of the quota holds nothing; the run's own call does.
#[test]
fn the_quota_read_with_a_check_call_holds_nothing() {
    let s = S::new();
    s.given("Shop hours", HOURS);
    let marks = || s.lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_limit%' ESCAPE '\\'");
    s.checked("shop", said("the shop closes at 5"), Step::Held(Box::new(changes(&[])), Some(4_000_000_000_000)));
    assert_eq!((s.outcomes(), marks()), (vec!["written".to_string(), "items".to_string()], 0));
}

#[test]
fn a_check_call_that_ends_in_an_item_that_is_not_allowed_names_its_kind_and_counts_nowhere() {
    let s = S::new();
    s.given("Shop hours", HOURS);
    for at in 3..6 {
        s.checked("the shop", said(&format!("the shop closes at {at}")), Step::Item("Codex produced an item MemBaton does not allow: sleep"));
    }
    assert_eq!((s.checks(), s.lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_stop%' ESCAPE '\\' OR k LIKE 'summary\\_item%' ESCAPE '\\' OR k LIKE 'summary\\_breaker%' ESCAPE '\\'")), (3, 0));
    assert_eq!(s.lab.log_text().matches("failed (Codex produced an item MemBaton does not allow: sleep); the summary is applied without it").count(), 3);
}

/// The fake as the backend of a daemon that stops when a check call arrives.
struct StopsAtCheck(Arc<Fake>, std::sync::Weak<Core>);

impl Backend for StopsAtCheck {
    fn call(&self, req: &Request) -> Reply {
        if req.schema["properties"].get("changes").is_some() {
            self.1.upgrade().unwrap().summarizer.stop();
        }
        Doc(self.0.clone()).call(req)
    }
}

#[test]
fn a_shutdown_a_forget_or_memory_off_between_the_calls_applies_no_change() {
    // a shutdown before the check call, or one that ends it: the answer applies without it, and the call leaves no row (0071 spec 2.3)
    for (ends, stage, nth) in [(false, "check", 1), (false, "attempt", 2), (true, "", 0)] {
        let s = S::new();
        let shop = s.given("Shop hours", HOURS);
        if ends {
            s.lab.core.summarizer.set_test_backend("anthropic", Arc::new(StopsAtCheck(s.lab.fake.clone(), Arc::downgrade(&s.lab.core))));
        } else {
            s.at(stage, nth, |core, _| core.summarizer.stop());
        }
        s.checked("the shop", said("the shop closes at 5"), if ends { Step::TimeLimit } else { changes(&[change(shop, "to 6", "to 5")]) });
        assert_eq!((s.outcomes(), s.body_of("Shop hours"), s.checks()), (vec!["written".to_string()], HOURS.to_string(), usize::from(ends)), "{stage}");
        assert_eq!(s.lab.rows("A"), 0, "{stage}");
        let counted = "SELECT count(*) FROM meta WHERE k LIKE 'summary\\_stop%' ESCAPE '\\' OR k LIKE 'summary\\_limit%' ESCAPE '\\' OR k LIKE 'summary\\_breaker%' ESCAPE '\\'";
        assert_eq!(s.lab.n(counted), 0, "{stage}");
    }
    // a forget or memory off before the check call: it is not made, and the answer is stale; after it: both rows are
    for (stage, how, checks) in [("check", "forget", 0), ("check", "off", 0), ("apply", "forget", 1)] {
        let s = S::new();
        let shop = s.given("Shop hours", HOURS);
        let other = s.agent("fact", "Gone", "soon forgotten");
        let (cwd, w) = (s.cwd(), s.now());
        s.at(stage, 1, move |core, _| {
            if how == "forget" {
                core.admin_memory("forget", &json!({"cwd": cwd, "id": other}), w).unwrap();
            } else {
                exclusion::turn_off(core, "claude", "A").unwrap();
            }
        });
        s.checked("the shop", said("the shop closes at 5"), changes(&[change(shop, "to 6", "to 5")]));
        assert_eq!(s.checks(), checks, "{stage} {how}");
        assert_eq!(s.outcomes(), vec!["stale".to_string(); 1 + checks], "{stage} {how}");
        assert_eq!(s.body_of("Shop hours"), HOURS, "{stage} {how}");
    }
}

// ---- 0046 spec 3: one clock for turns ----

/// An agent's item written at `w` and shown to session A.
fn shown_item(s: &S, title: &str, body: &str, w: i64) -> i64 {
    let git = GitState::unknown();
    let project = s.project();
    let o = Origin { project_id: &project, worktree_id: "w", host: "claude", session_id: Some("earlier"), trust: Trust::Agent, git: &git, daemon_token: None, language: None };
    let d = ItemInput { kind: Some("decision"), title, body, ..ItemInput::default() };
    let id = written(policy::write_item(&mut s.lab.core.conn(), &o, &d, &policy::Intent::default(), &s.lab.core.settings, w).unwrap()).0;
    policy::record_shown(&s.lab.core.conn(), "claude", "A", &[id]).unwrap();
    id
}

#[test]
fn a_correction_typed_after_a_clock_hours_ahead_was_set_right_replaces_the_item_saved_before() {
    let s = S::new();
    let id = shown_item(&s, "Cache", "64 MB", s.lab.t + 8 * 60 * MIN);
    s.run("the cache is 128 MB", answer(&[correct(id, "Cache", "128 MB")]));
    assert_eq!((s.counts(), s.live()), (counted(0, 1, 0, 0), vec!["128 MB".to_string()]));
}

#[test]
fn a_turn_left_open_two_days_ago_does_not_replace_an_item_written_since() {
    let s = S::new();
    let w = s.now();
    s.lab.prompt(Host::Claude, "A", &s.tp, "p", "the cache is 128 MB", w);
    append(&s.tp, &[typed("A", "the cache is 128 MB"), json!({"type": "system", "subtype": "turn_duration", "durationMs": 1})]);
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_millis(w as u64);
    std::fs::File::options().write(true).open(&s.tp).unwrap().set_modified(at).unwrap();
    walk(&s.lab.core.conn(), s.lab.t + D);
    let id = shown_item(&s, "Cache", "64 MB", s.lab.t + D);
    walk(&s.lab.core.conn(), s.lab.t + 2 * D);
    s.lab.fake.push(Step::Answer(answer(&[correct(id, "Cache", "128 MB")])));
    s.lab.sql("UPDATE session SET handoff=1");
    s.lab.check(s.lab.t + 2 * D);
    assert_eq!((s.counts(), s.live()), (counted(0, 0, 1, 0), vec!["64 MB".to_string()]));
}

// ---- 0046 spec 3.4: equal times ----

/// `:now` stands still from here: a hook came while the clock ran hours ahead, and the clock was set right.
fn stands_still(s: &S) {
    policy::clock(&s.lab.core.conn(), s.lab.t + 8 * 60 * MIN).unwrap();
}

#[test]
fn with_now_standing_still_an_older_turn_replaces_nothing_an_agent_stored_after_it_closed() {
    let s = S::new();
    stands_still(&s);
    s.turn("the cache is 128 MB", "done");
    let id = shown_item(&s, "Cache", "64 MB", s.lab.t);
    s.lab.fake.push(Step::Answer(answer(&[correct(id, "Cache", "128 MB")])));
    s.check();
    assert_eq!((s.counts(), s.live()), (counted(0, 0, 1, 0), vec!["64 MB".to_string()]));
    // one stored before the turn is replaced, as before
    let s = S::new();
    stands_still(&s);
    let id = shown_item(&s, "Cache", "64 MB", s.lab.t);
    s.run("the cache is 128 MB", answer(&[correct(id, "Cache", "128 MB")]));
    assert_eq!((s.counts(), s.live()), (counted(0, 1, 0, 0), vec!["128 MB".to_string()]));
}

#[test]
fn with_now_standing_still_an_older_turn_replaces_nothing_a_later_turn_stored() {
    let s = S::new();
    stands_still(&s);
    let id = shown_item(&s, "Cache", "64 MB", s.lab.t);
    let tp = s.lab.transcript("b");
    s.lab.start(Host::Claude, "B", &tp, s.now());
    policy::record_shown(&s.lab.core.conn(), "claude", "B", &[id]).unwrap();
    s.turn("the cache is 128 MB", "done");
    let w = s.now();
    s.lab.prompt(Host::Claude, "B", &tp, "q", "the cache is 256 MB", w);
    append(&tp, &[typed("B", "the cache is 256 MB")]);
    s.lab.stop(Host::Claude, "B", &tp, "q", Some("done"), w + 1000);
    // one look summarizes the newest Stop first: the later turn stores the next id, which the older turn's answer then names
    let new = id + 1;
    policy::record_shown(&s.lab.core.conn(), "claude", "A", &[new]).unwrap();
    s.lab.fake.push(Step::Answer(answer(&[correct(id, "Cache", "256 MB")])));
    s.lab.fake.push(Step::Answer(answer(&[correct(new, "Cache", "128 MB")])));
    s.check();
    assert_eq!((s.id_of("Cache"), s.counts(), s.live()), (new, counted(0, 0, 1, 0), vec!["256 MB".to_string()]));
}

#[test]
fn with_now_standing_still_a_turn_closed_by_the_stand_in_replaces_nothing_stored_before_that_close() {
    let s = S::new();
    stands_still(&s);
    let w = s.now();
    s.lab.prompt(Host::Claude, "A", &s.tp, "p", "the cache is 128 MB", w);
    append(&s.tp, &[typed("A", "the cache is 128 MB"), json!({"type": "system", "subtype": "turn_duration", "durationMs": 1})]);
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_millis(w as u64);
    std::fs::File::options().write(true).open(&s.tp).unwrap().set_modified(at).unwrap();
    // another agent writes while the turn is open
    let id = shown_item(&s, "Cache", "64 MB", s.lab.t);
    s.lab.fake.push(Step::Answer(answer(&[correct(id, "Cache", "128 MB")])));
    s.lab.sql("UPDATE session SET handoff=1");
    s.lab.check(w + 60 * MIN);
    assert_eq!((s.counts(), s.live()), (counted(0, 0, 1, 0), vec!["64 MB".to_string()]));
}

#[test]
fn with_now_standing_still_the_later_turn_replaces_what_an_older_turn_stored_after_it_closed() {
    let s = S::new();
    stands_still(&s);
    let id = shown_item(&s, "Cache", "64 MB", s.lab.t);
    let tp = s.lab.transcript("b");
    s.lab.start(Host::Claude, "B", &tp, s.now());
    policy::record_shown(&s.lab.core.conn(), "claude", "B", &[id]).unwrap();
    s.turn("the cache is 128 MB", "done");
    let w = s.now();
    s.lab.prompt(Host::Claude, "B", &tp, "q", "the cache is 256 MB", w);
    append(&tp, &[typed("B", "the cache is 256 MB")]);
    s.lab.stop(Host::Claude, "B", &tp, "q", Some("done"), w + 1000);
    // one look summarizes the older turn first, once both closed: it stores the next id, which the later turn's answer then names
    s.lab.sql("UPDATE session SET stop_seq = stop_seq + 1000000 WHERE session_id='A'");
    let new = id + 1;
    policy::record_shown(&s.lab.core.conn(), "claude", "B", &[new]).unwrap();
    s.lab.fake.push(Step::Answer(answer(&[correct(id, "Cache", "128 MB")])));
    s.lab.fake.push(Step::Answer(answer(&[correct(new, "Cache", "256 MB")])));
    s.check();
    assert_eq!((s.id_of("Cache"), s.counts(), s.live()), (new + 1, counted(0, 1, 0, 0), vec!["256 MB".to_string()]));
}
