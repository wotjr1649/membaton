//! 0041 P2: the knowledge items of a summary (spec sections 3 to 7). Synthetic data; the backend is the in-process fake.
#![cfg(debug_assertions)]
use crate::common::*;
use crate::digest::{Lab, MIN, append};

use membaton::exclusion;
use membaton::policy::{self, ItemInput, Origin, Trust};
use membaton::scope::{Host, GitState};
use membaton::search::bigram;
use membaton::summarizer::backend::fake::Step;
use membaton::summarizer::{parse_answer, setup};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;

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
    json!({"skip": false, "goal": "g", "goal_done": false, "add": {"changed": [], "agreed": agreed, "tried": [], "open": [], "next": []}, "remove": [], "conflicts": [], "items": items})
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

    /// The lines of the input's `Known items:` part; empty without one.
    fn known(&self) -> Vec<String> {
        let i = self.input();
        let Some((_, rest)) = i.split_once("\n\nKnown items:\n") else { return Vec::new() };
        rest.split_once("\n\nGit facts:").expect("the facts follow").0.lines().map(String::from).collect()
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
            .query_row("SELECT items_stored, items_corrected, items_unchanged, items_refused FROM summary_log WHERE outcome <> 'language' ORDER BY rowid DESC LIMIT 1", [], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]))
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
        ("보관 기간은 14일로, 값을 바꾼다.", &["보관", "기간", "14일", "값을", "바꾼다"]),
        ("Redis를 「설정에서」 \"백업으로\"", &["redis", "설정", "백업"]),
        ("DB는 -5 유지", &["db", "-5", "유지"]),
        ("`8080`으로", &["8080"]),
        // after punctuation that closes nothing the run is a stem: it keeps the 2 syllables search keeps
        ("e2e-결과는", &["e2e-결과"]),
        ("속도·정확도", &["속도·정확"]),
        ("속도·정도", &["속도·정도"]),
        ("「설정」을", &["설정"]),
    ] {
        assert_eq!(bigram::words(text), words, "{text}");
    }
}

// ---- 3: the input ----

#[test]
fn the_known_items_are_those_given_or_stored_by_the_session_then_those_search_finds_for_the_newest_prompts() {
    let s = S::new();
    s.run("nothing here yet", answer(&[]));
    assert!(!s.input().contains("Known items"), "no item gives no part");

    let given = s.agent("decision", "Cache size", "The cache\nholds 64 MB.");
    let found = s.confirmed("Pelican route", "The pelican flies north.");
    policy::record_shown(&s.lab.core.conn(), "claude", "A", &[given]).unwrap();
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
    assert!(s.input().contains(&format!("\n\nKnown items:\n- [{own}] ")), "after the turns: {}", s.input());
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
    let part = format!("Known items:\n{}", s.known().join("\n"));
    assert!(part.chars().count() <= 6000, "{}", part.chars().count());
    let lines = s.known();
    assert_eq!(lines.len(), 4, "three long ones and the short one");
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
    assert!(parse_answer(r#"{"skip":true,"goal":"","goal_done":false,"add":{"changed":[],"agreed":[],"tried":[],"open":[],"next":[]},"remove":[],"conflicts":[]}"#).is_none(), "items is required");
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
    ] {
        let s = S::new();
        let id = s.confirmed("Retention", old);
        s.run(&format!("Right: {quote}. Thanks."), answer(&[quoted(id, "Retention", new, quote)]));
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
    assert!(s.input().contains(quote), "the pasted text stays in the User: entry");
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
