//! 0022 P2: the turn digest as the summarizer input (spec sections 3 and 4): groups, snapshots, the digest input, the malformed rule,
//! policy holds, the lineage-only scan, unknown labels and the consumption of the pending state of before 0022 (D3). Synthetic hook inputs
//! and transcripts with inert marker strings only; a test home per test and the in-process fake backend.
#![cfg(debug_assertions)]
use crate::common;

use common::*;
use membaton::core::Core;
use membaton::hook::{HookRequest, HookResponse};
use membaton::language::Language;
use membaton::scope::{Git, Host};
use membaton::summarizer::backend::fake::{self, Fake, Step};
use membaton::summarizer::backend::{Backend, Failure, Reply, Request};
use membaton::summarizer::{self, input};
use membaton::{exclusion, git as mgit, hookcli, policy, settings};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(crate) const MIN: i64 = 60_000;
const DTOKEN: &str = "5f1c0e9a7b3d2c4e6f8a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f708192a3b4";
const HOSTS: [Host; 2] = [Host::Claude, Host::Codex];

fn real_git() -> Git {
    let reg = mgit::registry_install_path().expect("Git for Windows is registered");
    loaded_git(mgit::choose_git(Some(&reg), None).expect("git.exe"))
}

/// The in-process fake still scripts its answers in the retired checkpoint shape (changed, why, verified, open, next); the summarizer now reads the edit of the
/// handoff document (skip, goal, goal_done, add{changed, agreed, tried, open, next}, remove, conflicts). This puts a scripted answer of the old shape into the new one
/// (why becomes one agreed item, verified the tried items) and leaves any other text as it is, so a malformed script stays malformed.
fn reshape(text: &str) -> String {
    let Ok(Value::Object(mut o)) = serde_json::from_str::<Value>(text) else { return text.to_string() };
    if o.contains_key("add") || !o.contains_key("changed") {
        return text.to_string();
    }
    let why = o.remove("why").and_then(|w| w.as_str().map(str::to_string)).filter(|w| !w.is_empty());
    let take = |o: &mut serde_json::Map<String, Value>, k: &str| o.remove(k).unwrap_or(json!([]));
    let add = json!({"changed": take(&mut o, "changed"), "agreed": why.map_or_else(Vec::new, |w| vec![w]), "tried": take(&mut o, "verified"), "open": take(&mut o, "open"), "next": take(&mut o, "next")});
    o.remove("decisions");
    o.insert("add".into(), add);
    o.insert("goal_done".into(), json!(false));
    o.insert("remove".into(), json!([]));
    Value::Object(o).to_string()
}

/// The fake backend as the summarizer's backend, answering in the shape of the document edit.
pub(crate) struct Doc(pub(crate) Arc<Fake>);

impl Backend for Doc {
    fn call(&self, req: &Request) -> Reply {
        let mut r = self.0.call(req);
        if let Ok(a) = &mut r.result {
            a.text = crate::common::current_shape(&reshape(&a.text), req.input);
        }
        r
    }
}

/// A backend that runs one closure when its next call arrives (the call is then answered by the fake).
struct Tap {
    inner: Arc<Fake>,
    once: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Backend for Tap {
    fn call(&self, req: &Request) -> Reply {
        let f = self.once.lock().unwrap().take();
        if let Some(f) = f {
            f();
        }
        Doc(self.inner.clone()).call(req)
    }
}

pub(crate) struct Lab {
    pub(crate) core: Arc<Core>,
    pub(crate) fake: Arc<Fake>,
    pub(crate) repo: PathBuf,
    pub(crate) t: i64,
    dir: TempDir,
}

fn open(dir: &Path, fake: &Arc<Fake>) -> Arc<Core> {
    let home = dir.join("home");
    let s = settings::load(&home, &|_| None).settings;
    let mut core = Core::open(&home, DTOKEN.into(), s, real_git(), dir.join("userhome")).unwrap();
    // the Korean answers and items of these tests are allowed on every machine, whatever its locale
    core.language = Language::of(Some(("ko-KR", "Korean")));
    for b in settings::BACKENDS {
        core.summarizer.set_test_backend(b, Arc::new(Doc(fake.clone())));
    }
    Arc::new(core)
}

impl Lab {
    pub(crate) fn new(extra: Value) -> Lab {
        let dir = TempDir::new("digest");
        let repo = dir.path().join("repo");
        new_repo(&repo);
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        let mut sum = json!({"backends": ["anthropic"]});
        for (k, v) in extra.as_object().unwrap() {
            sum[k] = v.clone();
        }
        std::fs::write(dir.path().join("home").join("settings.json"), json!({"summarizer": sum}).to_string()).unwrap();
        let fake = Fake::new([]);
        let core = open(dir.path(), &fake);
        Lab { core, fake, repo, t: policy::wall_ms(), dir }
    }

    pub(crate) fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    pub(crate) fn reopen(&mut self) {
        self.core = open(self.dir.path(), &self.fake);
    }

    pub(crate) fn transcript(&self, name: &str) -> PathBuf {
        let p = self.dir.path().join(format!("{name}.jsonl"));
        if !p.exists() {
            std::fs::write(&p, "").unwrap();
        }
        p
    }

    pub(crate) fn req(&self, host: Host, ev: &str, sid: &str, tp: &Path) -> HookRequest {
        HookRequest {
            host: host.as_str().into(),
            event: ev.into(),
            session_id: sid.into(),
            cwd: self.repo.to_string_lossy().into_owned(),
            claude_project_dir: (host == Host::Claude).then(|| self.repo.to_string_lossy().into_owned()),
            transcript_path: Some(tp.to_string_lossy().into_owned()),
            source: (ev == "session-start").then(|| "startup".into()),
            ..Default::default()
        }
    }

    pub(crate) fn start(&self, host: Host, sid: &str, tp: &Path, w: i64) {
        self.core.hook_at(host, &self.req(host, "session-start", sid, tp), w);
    }

    pub(crate) fn prompt(&self, host: Host, sid: &str, tp: &Path, id: &str, text: &str, w: i64) {
        self.said(host, sid, tp, id, text, w);
    }

    /// The same, with what the hook prints.
    pub(crate) fn said(&self, host: Host, sid: &str, tp: &Path, id: &str, text: &str, w: i64) -> String {
        let mut r = self.req(host, "prompt", sid, tp);
        r.rid = rid(host, id);
        r.prompt = Some(text.into());
        self.core.hook_at(host, &r, w).output
    }

    /// An answer of the question tool in the turn that prompt `id` opened, as the hook captures it.
    pub(crate) fn answer(&self, sid: &str, tp: &Path, id: &str, questions: Value, w: i64) {
        let mut r = self.req(Host::Claude, "answer", sid, tp);
        r.rid = rid(Host::Claude, id);
        let answers: serde_json::Map<String, Value> = questions.as_array().unwrap().iter().map(|q| (q["question"].as_str().unwrap().into(), q["answer"].clone())).collect();
        r.prompt = Some(hookcli::answer_text(&json!({"tool_input": {"questions": questions}, "tool_response": {"answers": answers}})).unwrap().into());
        self.core.hook_at(Host::Claude, &r, w);
    }

    /// The daemon anew, its user writing `language`.
    pub(crate) fn speaking(&mut self, language: Language) {
        self.reopen();
        Arc::get_mut(&mut self.core).unwrap().language = language;
    }

    pub(crate) fn stop(&self, host: Host, sid: &str, tp: &Path, id: &str, answer: Option<&str>, w: i64) {
        let mut r = self.req(host, "stop", sid, tp);
        r.rid = rid(host, id);
        r.answer = answer.map(Into::into);
        self.core.hook_at(host, &r, w);
        summarizer::turn::attribute(&self.core).unwrap();
    }

    /// A session start, one prompt and its Stop with the answer: one closed, attributed turn.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn turn(&self, host: Host, sid: &str, tp: &Path, id: &str, prompt: &str, answer: &str, w: i64) {
        self.prompt(host, sid, tp, id, prompt, w);
        self.stop(host, sid, tp, id, Some(answer), w + 1000);
    }

    pub(crate) fn check(&self, w: i64) {
        summarizer::check(&self.core, &|| w);
    }

    pub(crate) fn n(&self, sql: &str) -> i64 {
        self.core.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    pub(crate) fn sql(&self, q: &str) {
        self.core.conn().execute_batch(q).unwrap();
    }

    fn col(&self, sid: &str, col: &str) -> Option<String> {
        self.core.conn().query_row(&format!("SELECT CAST({col} AS TEXT) FROM session WHERE session_id=?1"), [sid], |r| r.get(0)).unwrap()
    }

    pub(crate) fn outcomes(&self) -> Vec<String> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT outcome FROM summary_log ORDER BY rowid").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    /// The edits the summarizer applied to a handoff document (each applied summary records its event, also when the edit changed nothing; no agent edit with an event key is made in this file).
    fn edits(&self) -> i64 {
        self.n("SELECT count(*) FROM handoff_event")
    }

    pub(crate) fn rows(&self, sid: &str) -> i64 {
        self.core.conn().query_row("SELECT count(*) FROM turn WHERE session_id=?1", [sid], |r| r.get(0)).unwrap()
    }

    pub(crate) fn tap(&self, f: impl FnOnce() + Send + 'static) {
        let t = Arc::new(Tap { inner: self.fake.clone(), once: Mutex::new(Some(Box::new(f))) });
        self.core.summarizer.set_test_backend("anthropic", t);
    }

    pub(crate) fn log_text(&self) -> String {
        let mut out = String::new();
        if let Ok(rd) = std::fs::read_dir(self.home().join("logs")) {
            for e in rd.flatten() {
                out.push_str(&std::fs::read_to_string(e.path()).unwrap_or_default());
            }
        }
        out
    }
}

fn rid(host: Host, id: &str) -> Option<String> {
    let v = if host == Host::Claude { json!({"prompt_id": id}) } else { json!({"turn_id": id}) };
    hookcli::request_digest(host, &v)
}

pub(crate) fn append(p: &Path, records: &[Value]) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap();
    for r in records {
        writeln!(f, "{r}").unwrap();
    }
}

fn derived(sid: &str, ids: &[&str]) -> Value {
    json!({"type": "derived-from", "sessionId": sid, "v": 1,
        "sessions": ids.iter().map(|id| json!({"type": "claude_code_session", "id": id, "via": "clear"})).collect::<Vec<_>>()})
}

fn cu(text: &str) -> Value {
    json!({"type": "user", "message": {"role": "user", "content": text}})
}

// ---- section 3: runs ----

#[test]
fn a_closed_turn_is_sent_as_user_and_assistant_turns_and_consumed_with_its_mark() {
    for host in HOSTS {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(host, "A", &tp, t);
        lab.turn(host, "A", &tp, "p1", "MARK-P1 first request", "MARK-A1 first answer", t + 1000);
        lab.turn(host, "A", &tp, "p2", "MARK-P2 second request", "MARK-A2 second answer", t + 5000);
        assert_eq!(lab.rows("A"), 2, "{host:?}");
        lab.check(t + 20 * MIN);
        let ins = lab.fake.inputs();
        assert_eq!(ins.len(), 1, "{host:?}: one call for the group: {ins:?}");
        let want = "<turns>\nUser: MARK-P1 first request\nAssistant: MARK-A1 first answer\nUser: MARK-P2 second request\nAssistant: MARK-A2 second answer";
        assert!(ins[0].contains(want), "{host:?}: {}", ins[0]);
        assert!(!ins[0].contains("Session transcript"), "{host:?}");
        assert_eq!(lab.outcomes(), ["written"], "{host:?}");
        assert_eq!(lab.edits(), 1, "{host:?}");
        assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM turn_mark")), (0, 2), "{host:?}: the rows are gone, their identities stay as marks");
        // the redelivered prompt of a consumed turn creates nothing
        lab.prompt(host, "A", &tp, "p1", "MARK-P1 first request", t + 30 * MIN);
        assert_eq!(lab.rows("A"), 0, "{host:?}");
    }
}

/// 0038: a message typed while the agent works is a turn row of its own and reaches the summarizer in the order it was typed.
#[test]
fn the_messages_of_one_turn_are_sent_in_the_order_they_were_typed() {
    for host in HOSTS {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(host, "A", &tp, t);
        for (i, text) in ["MARK-M1", "MARK-M2", "MARK-M3"].into_iter().enumerate() {
            lab.prompt(host, "A", &tp, "p1", text, t + 1000 * (i as i64 + 1));
        }
        lab.stop(host, "A", &tp, "p1", Some("MARK-ANSWER"), t + 5000);
        lab.check(t + 20 * MIN);
        let ins = lab.fake.inputs();
        let want = "<turns>\nUser: MARK-M1\nUser: MARK-M2\nUser: MARK-M3\nAssistant: MARK-ANSWER";
        assert!(ins.len() == 1 && ins[0].contains(want), "{host:?}: {ins:?}");
        assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM turn_mark")), (0, 1), "{host:?}");
    }
}

#[test]
fn an_open_turn_a_session_in_use_and_an_unattributed_close_are_not_due_and_a_handoff_makes_a_closed_one_due() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.prompt(Host::Claude, "A", &tp, "p2", "MARK-P2 open", t + 3000);
    // the second turn is open: the session is busy and nothing is due before the idle time, then the closed one goes alone
    lab.check(t + 2 * MIN);
    assert!(lab.fake.inputs().is_empty(), "not idle yet");
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 2 * MIN);
    let ins = lab.fake.inputs();
    assert_eq!(ins.len(), 1, "{ins:?}");
    assert!(ins[0].contains("User: MARK-P1\nAssistant: MARK-A1") && !ins[0].contains("MARK-P2"), "{}", ins[0]);
    assert_eq!(lab.rows("A"), 1, "the open row stays");
    // a closed turn whose Stop attribution is not stored yet is not due
    lab.stop(Host::Claude, "A", &tp, "p2", Some("MARK-A2"), t + 4000);
    lab.sql("UPDATE turn SET stop_worktree=NULL, stop_branch=NULL, stop_head=NULL");
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "no call without the attribution");
    summarizer::turn::attribute(&lab.core).unwrap();
    lab.check(t + 21 * MIN);
    assert_eq!(lab.fake.inputs().len(), 2);
}

#[test]
fn a_worktree_change_cuts_groups_that_run_oldest_first_one_call_each() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    for (i, id) in ["p1", "p2", "p3", "p4"].iter().enumerate() {
        lab.turn(Host::Claude, "A", &tp, id, &format!("MARK-P{}", i + 1), &format!("MARK-A{}", i + 1), t + (i as i64 + 1) * 3000);
    }
    // turn numbers are in order: p1 to p3 belong to one worktree, p4 to another (a group is cut by the worktree only: no task or epoch cuts it)
    lab.sql("UPDATE turn SET worktree_id='other', stop_worktree='other' WHERE rid IN (SELECT rid FROM turn ORDER BY turn LIMIT 1 OFFSET 3)");
    lab.check(t + 20 * MIN);
    lab.check(t + 21 * MIN);
    lab.check(t + 22 * MIN);
    let ins = lab.fake.inputs();
    assert_eq!(ins.len(), 2, "one call per group: {ins:?}");
    assert!(["MARK-P1", "MARK-P2", "MARK-P3"].iter().all(|m| ins[0].contains(m)) && !ins[0].contains("MARK-P4"), "{}", ins[0]);
    assert!(ins[1].contains("MARK-P4") && !ins[1].contains("MARK-P3"), "{}", ins[1]);
    assert_eq!(lab.rows("A"), 0);
    // each group edits the document of its own worktree
    assert_eq!(lab.n("SELECT count(*) FROM handoff"), 2);
}

#[test]
fn an_input_is_at_most_8000_tokens_the_oldest_answers_then_prompts_leave_with_one_marker_and_every_row_is_consumed() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let (prompt, answer) = ("p".repeat(1900), "a".repeat(1900));
    for i in 0..20 {
        lab.turn(Host::Claude, "A", &tp, &format!("p{i}"), &format!("{prompt}{i:02}"), &format!("{answer}{i:02}"), t + (i + 1) * 3000);
    }
    lab.check(t + 30 * MIN);
    let ins = lab.fake.inputs();
    assert_eq!(ins.len(), 1);
    let part = common::part(&ins[0], "turns");
    assert!(input::tokens(&ins[0]) <= input::INPUT_MAX, "{} tokens", input::tokens(&ins[0]));
    let marker = part.lines().next().unwrap();
    assert!(marker.starts_with('[') && marker.ends_with("left out]") && marker.contains("earlier answers and") && marker.contains("earlier prompts"), "{marker}");
    assert_eq!(part.matches("left out]").count(), 1, "one marker");
    // every answer went before the first prompt did (11 prompts of 1,908 characters fit), the oldest prompts after them
    assert_eq!(marker, "[20 earlier answers and 9 earlier prompts left out]");
    assert!(!part.contains("Assistant:") && !part.contains(&format!("{prompt}08")) && part.contains(&format!("{prompt}09")) && part.contains(&format!("{prompt}19")), "{marker}");
    assert_eq!(lab.rows("A"), 0, "left-out rows are consumed with the call");

    // answers only: the oldest ones go first, one at a time, and no prompt is left out while that is enough
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let (prompt, answer) = ("p".repeat(1000), "a".repeat(1000));
    for i in 0..20 {
        lab.turn(Host::Claude, "A", &tp, &format!("p{i}"), &format!("{prompt}{i:02}"), &format!("{answer}{i:02}"), t + (i + 1) * 3000);
    }
    lab.check(t + 30 * MIN);
    let ins = lab.fake.inputs();
    let part = common::part(&ins[0], "turns");
    assert!(input::tokens(&ins[0]) <= input::INPUT_MAX, "{} tokens", input::tokens(&ins[0]));
    let marker = part.lines().next().unwrap();
    let k: usize = marker.trim_start_matches('[').split(' ').next().unwrap().parse().unwrap();
    assert!(marker.ends_with("and 0 earlier prompts left out]") && k > 0 && k < 20, "{marker}");
    assert!(!part.contains(&format!("{answer}{:02}", k - 1)) && part.contains(&format!("{answer}{k:02}")) && part.contains(&format!("{prompt}00")), "{marker}");
}

#[test]
fn a_late_answer_while_the_call_is_out_makes_the_outcome_stale_keeps_its_accounting_and_consumes_nothing() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-P1", t + 1000);
    lab.stop(Host::Claude, "A", &tp, "p1", None, t + 2000);
    let core = lab.core.clone();
    let tp2 = tp.clone();
    let repo = lab.repo.clone();
    lab.tap(move || {
        // the late Stop of the same identity replaces the answer while the call is out
        let mut r = HookRequest {
            host: "claude".into(),
            event: "stop".into(),
            session_id: "A".into(),
            cwd: repo.to_string_lossy().into_owned(),
            claude_project_dir: Some(repo.to_string_lossy().into_owned()),
            transcript_path: Some(tp2.to_string_lossy().into_owned()),
            ..Default::default()
        };
        r.rid = rid(Host::Claude, "p1");
        r.answer = Some("MARK-LATE".into());
        core.hook_at(Host::Claude, &r, t + 3000);
        summarizer::turn::attribute(&core).unwrap();
    });
    lab.check(t + 20 * MIN);
    assert_eq!(lab.outcomes(), ["stale"], "the call was reached: its row stays once, marked stale");
    assert_eq!((lab.edits(), lab.rows("A")), (0, 1), "no edit applied, nothing consumed");
    assert!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL") == 1);
    // the next look (the late Stop was activity: idle again) builds a new snapshot that holds the answer
    lab.check(t + 40 * MIN);
    assert!(lab.fake.inputs()[1].contains("Assistant: MARK-LATE"), "{:?}", lab.fake.inputs());
    assert_eq!((lab.outcomes(), lab.rows("A")), (vec!["stale".to_string(), "written".to_string()], 0));
}

#[test]
fn a_forget_while_the_call_is_out_drops_the_result_and_the_turns_are_summarized_again() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    // an item this session neither wrote nor was given: the forget leaves its turn waiting
    let cwd = lab.repo.to_string_lossy().into_owned();
    let item = lab.core.admin_memory("item-add", &json!({"cwd": cwd, "kind": "fact", "title": "avocet", "body": "avocet body"}), t + 2000).unwrap()["id"].clone();
    let core = lab.core.clone();
    lab.tap(move || {
        core.admin_memory("forget", &json!({"cwd": cwd, "id": item}), t + 3000).unwrap();
    });
    lab.check(t + 20 * MIN);
    assert_eq!(lab.outcomes(), ["stale"], "the call is counted and its result dropped");
    assert_eq!((lab.edits(), lab.rows("A")), (0, 1), "no edit applied, nothing consumed");
    lab.check(t + 40 * MIN);
    assert_eq!((lab.outcomes(), lab.rows("A")), (vec!["stale".to_string(), "written".to_string()], 0));
}

#[test]
fn a_forgotten_item_does_not_return_with_the_summary_that_was_running() {
    for host in HOSTS {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        let cwd = lab.repo.to_string_lossy().into_owned();
        let add = json!({"cwd": cwd, "kind": "decision", "topic": "nest", "title": "the avocet nests at nine", "body": "b"});
        let item = lab.core.admin_memory("item-add", &add, t).unwrap()["id"].clone();
        // the start block gives the session the item, and its turn says it
        lab.start(host, "A", &tp, t + 1000);
        assert_eq!(lab.n("SELECT count(*) FROM item_shown WHERE session_id='A'"), 1, "{host:?}");
        lab.turn(host, "A", &tp, "p1", "when does the avocet nest", "the avocet nests at nine", t + 2000);
        let restated = json!({"_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": "g", "changed": ["the avocet nests at nine"], "why": "", "verified": [], "open": [], "next": []});
        lab.fake.push(Step::Answer(restated.to_string()));
        let core = lab.core.clone();
        lab.tap(move || {
            core.admin_memory("forget", &json!({"cwd": cwd, "id": item}), t + 4000).unwrap();
        });
        lab.check(t + 20 * MIN);
        assert_eq!(lab.outcomes(), ["stale"], "{host:?}");
        assert_eq!((lab.edits(), lab.rows("A")), (0, 0), "{host:?}: no edit applied, the turn consumed");
        // the next summary of the same session does not bring it back
        lab.turn(host, "A", &tp, "p2", "carry on", "done", t + 30 * MIN);
        lab.check(t + 60 * MIN);
        assert_eq!(lab.outcomes(), ["stale", "written"], "{host:?}");
        assert!(!lab.fake.inputs()[1].contains("avocet"), "{host:?}: {}", lab.fake.inputs()[1]);
        let held = lab.n("SELECT (SELECT count(*) FROM handoff_item WHERE text LIKE '%avocet%') + (SELECT count(*) FROM handoff WHERE goal LIKE '%avocet%')");
        assert_eq!(held, 0, "{host:?}");
    }
}

#[test]
fn a_forget_after_the_pick_and_before_the_dispatch_makes_no_call() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    // an item this session neither wrote nor was given: its turn stays waiting
    let cwd = lab.repo.to_string_lossy().into_owned();
    let item = lab.core.admin_memory("item-add", &json!({"cwd": cwd, "kind": "fact", "title": "avocet", "body": "avocet body"}), t + 2000).unwrap()["id"].clone();
    lab.core.summarizer.set_test_probe(Arc::new({
        let core = lab.core.clone();
        move |what: &str| {
            if what == "snapshot" {
                core.admin_memory("forget", &json!({"cwd": cwd, "id": item}), t + 3000).unwrap();
            }
        }
    }));
    lab.check(t + 20 * MIN);
    lab.core.summarizer.set_test_probe(Arc::new(|_: &str| {}));
    assert!(lab.fake.inputs().is_empty() && lab.outcomes().is_empty(), "no call, no row: {:?}", lab.outcomes());
    assert_eq!(lab.rows("A"), 1, "nothing consumed");
    // the next look picks with the new generation
    lab.check(t + 21 * MIN);
    assert_eq!(lab.outcomes(), ["written"]);
}

#[test]
fn a_row_gone_before_the_dispatch_is_no_call_and_one_gone_at_the_apply_discards_the_outcome() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.turn(Host::Claude, "A", &tp, "p2", "MARK-P2", "MARK-A2", t + 5000);
    // a row dropped before the call is sent: the call is not made and nothing is logged for it
    lab.core.summarizer.set_test_probe(Arc::new({
        let core = lab.core.clone();
        move |what: &str| {
            if what == "snapshot" {
                core.conn().execute("DELETE FROM turn WHERE rid IN (SELECT rid FROM turn ORDER BY turn LIMIT 1)", []).unwrap();
            }
        }
    }));
    lab.check(t + 20 * MIN);
    lab.core.summarizer.set_test_probe(Arc::new(|_: &str| {}));
    assert!(lab.fake.inputs().is_empty() && lab.outcomes().is_empty(), "no call, no row: {:?}", lab.outcomes());
    // the next look builds a new snapshot of what is left
    lab.check(t + 21 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    assert!(!lab.fake.inputs()[0].contains("MARK-P1") && lab.fake.inputs()[0].contains("MARK-P2"));
    // an exclusion that becomes final while the call is out
    lab.turn(Host::Claude, "A", &tp, "p3", "MARK-P3", "MARK-A3", t + 40 * MIN);
    let core = lab.core.clone();
    lab.tap(move || exclusion::turn_off(&core, "claude", "A").unwrap());
    lab.check(t + 60 * MIN);
    assert_eq!(lab.edits(), 1, "no edit of the excluded session's second call");
    assert_eq!(lab.rows("A"), 0, "the exclusion deleted the rows");
}

fn malformed_lab() -> (Lab, PathBuf, i64) {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    (lab, tp, t)
}

#[test]
fn a_malformed_answer_is_retried_once_on_exactly_the_same_turns_and_a_second_one_is_skipped_and_counted() {
    let (lab, tp, t) = malformed_lab();
    lab.sql("UPDATE session SET handoff=1");
    lab.fake.push(Step::BadSchema);
    lab.fake.push(Step::BadSchema);
    lab.check(t + 20 * MIN);
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE malformed=1 AND retry_unit IS NOT NULL"), 1, "the snapshot became a retry unit");
    // a new turn waits behind the unit: the next call is exactly the unit
    lab.turn(Host::Claude, "A", &tp, "p2", "MARK-P2", "MARK-A2", t + 21 * MIN);
    lab.check(t + 40 * MIN);
    let ins = lab.fake.inputs();
    assert_eq!(ins.len(), 2, "{ins:?}");
    assert!(ins[1].contains("MARK-P1") && !ins[1].contains("MARK-P2"), "exactly the unit: {}", ins[1]);
    assert_eq!(lab.outcomes().last().map(String::as_str), Some("skipped_malformed"));
    assert_eq!((lab.edits(), lab.rows("A")), (0, 1), "the unit is consumed without an edit, the new turn stays");
    assert_eq!(lab.col("A", "handoff").as_deref(), Some("1"), "no handoff resolution");
    // the group goes on with the new turn afterwards
    lab.check(t + 41 * MIN);
    assert!(lab.fake.inputs()[2].contains("MARK-P2") && lab.outcomes().last().map(String::as_str) == Some("written"));
}

// ---- 0065 spec 4.4 and 6: an answer cut at the output limit ----

/// (outcome, reached, input, output, reasoning, cached and written tokens) of each row of the ledger.
type Paid = (String, bool, Option<i64>, Option<i64>, Option<i64>, Option<i64>, Option<i64>);

fn paid(lab: &Lab) -> Vec<Paid> {
    let c = lab.core.conn();
    let mut st = c.prepare("SELECT outcome, latency_ms IS NOT NULL, in_tokens, out_tokens, reasoning_tokens, cached_tokens, written_tokens FROM summary_log ORDER BY rowid").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))).unwrap().map(Result::unwrap).collect()
}

/// Whether nothing of the backend's state was touched: no stop, no circuit, no pause.
fn untouched(lab: &Lab) -> bool {
    lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_stop%' ESCAPE '\\' OR k LIKE 'summary\\_breaker%' ESCAPE '\\' OR k LIKE 'summary\\_limit%' ESCAPE '\\'") == 0
}

#[test]
fn a_cut_answer_is_sent_once_more_at_once_with_twice_the_limit() {
    for (setting, limits) in [(json!({}), [8000, 16_000]), (json!({"max_output_tokens": 500}), [500, 1000]), (json!({"max_output_tokens": 40_000}), [40_000, 64_000])] {
        let lab = Lab::new(setting);
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(Host::Claude, "A", &tp, t);
        lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
        lab.fake.push(Step::Cut);
        lab.check(t + 20 * MIN);
        let ins = lab.fake.inputs();
        assert!(ins.len() == 2 && ins[0] == ins[1], "the same input: {ins:?}");
        assert_eq!(lab.fake.limits(), limits);
        let row = |o: &str| (o.to_string(), true, Some(10), Some(5), Some(3), Some(2), Some(1));
        assert_eq!(paid(&lab), [row("cut"), row("written")]);
        assert_eq!((lab.edits(), lab.rows("A"), lab.col("A", "fails").as_deref()), (1, 0, Some("0")));
        assert_eq!(lab.n("SELECT count(DISTINCT prompt_sha) FROM summary_log WHERE prompt_sha IS NOT NULL"), 1);
        assert!(untouched(&lab));
    }
}

#[test]
fn an_answer_cut_twice_or_out_of_time_the_second_time_is_a_malformed_one() {
    // the twofold limit can be over what the model takes, which the first send did not show: the setting is no wrong one
    use membaton::summarizer::{api::Api, claude};
    let refused = [claude::REFUSED_LIMITS, Api::Anthropic.refused_limits(), Api::OpenAi.refused_limits()].map(Step::Setup);
    for second in [Step::Cut, Step::TimeLimit].into_iter().chain(refused) {
        let (lab, _tp, t) = malformed_lab();
        let tb = lab.transcript("b");
        lab.start(Host::Codex, "B", &tb, t);
        lab.turn(Host::Codex, "B", &tb, "q1", "MARK-B1", "MARK-B2", t + 2000);
        lab.sql("UPDATE session SET handoff=1 WHERE session_id='A'");
        let of_a = |lab: &Lab| lab.fake.inputs().iter().filter(|i| i.contains("MARK-P1")).count();
        lab.fake.push(Step::Cut);
        lab.fake.push(second.clone());
        lab.check(t + 20 * MIN);
        assert_eq!(lab.outcomes()[..2], ["cut", "malformed"], "{second:?}");
        assert_eq!((of_a(&lab), lab.rows("A"), lab.n("SELECT count(*) FROM turn WHERE malformed=1")), (2, 1, 1), "{second:?}: the turns stay for one more run");
        assert!(untouched(&lab), "{second:?}: no stop, no circuit");
        assert_eq!(lab.col("A", "fails").as_deref(), Some("0"));
        // the backend runs on for the other session
        assert_eq!((lab.outcomes()[2..].to_vec(), lab.rows("B")), (vec!["written".to_string()], 0), "{second:?}");
        // and when the next run ends so too the turns are consumed and counted
        lab.fake.push(Step::Cut);
        lab.fake.push(second.clone());
        lab.check(t + 40 * MIN);
        assert_eq!(lab.outcomes()[3..], ["cut", "skipped_malformed"], "{second:?}");
        assert_eq!((of_a(&lab), lab.rows("A"), lab.edits()), (4, 0, 1), "{second:?}: one edit, of B");
        assert!(untouched(&lab), "{second:?}");
    }
}

#[test]
fn a_second_send_that_ends_otherwise_keeps_the_turns_by_its_own_rule() {
    for (second, outcome) in [(Step::Other, "failed"), (Step::Limit(None), "limited"), (Step::Setup("no key"), "setup_error")] {
        let (lab, _tp, t) = malformed_lab();
        lab.fake.push(Step::Cut);
        lab.fake.push(second.clone());
        lab.check(t + 20 * MIN);
        assert_eq!(lab.outcomes(), ["cut", outcome]);
        assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM turn WHERE malformed<>0")), (1, 0), "{outcome}");
    }
    // the time limit of a first send is a failure of the provider, as ever
    let (lab, _tp, t) = malformed_lab();
    lab.fake.push(Step::TimeLimit);
    lab.check(t + 20 * MIN);
    assert_eq!((lab.outcomes(), lab.col("A", "fails").as_deref()), (vec!["failed".to_string()], Some("1")));
}

#[test]
fn a_cut_answer_is_in_the_ledger_before_the_second_send() {
    // the daemon stops while the second send is out
    let (lab, _tp, t) = malformed_lab();
    let core = Arc::downgrade(&lab.core);
    p2f2_at(&lab, "cut", move || {
        let core = core.upgrade().unwrap();
        let n: i64 = core.conn().query_row("SELECT count(*) FROM summary_log WHERE outcome='cut'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "committed before the checks of the second send");
        core.summarizer.stop();
    });
    lab.fake.push(Step::Cut);
    lab.check(t + 20 * MIN);
    assert_eq!((lab.outcomes(), lab.rows("A"), lab.n("SELECT count(*) FROM turn WHERE malformed<>0")), (vec!["cut".to_string()], 1, 0));
}

#[test]
fn a_cut_answer_that_came_as_the_daemon_stops_is_in_the_ledger_and_its_turns_wait() {
    let (lab, _tp, t) = malformed_lab();
    let core = Arc::downgrade(&lab.core);
    p2f2_at(&lab, "replied", move || core.upgrade().unwrap().summarizer.stop());
    lab.fake.push(Step::Cut);
    lab.check(t + 20 * MIN);
    assert_eq!((paid(&lab), lab.fake.inputs().len()), (vec![("cut".to_string(), true, Some(10), Some(5), Some(3), Some(2), Some(1))], 1));
    assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM turn WHERE malformed<>0"), lab.edits()), (1, 0, 0));
}

/// The answer of the second send was cut too, whether or not the backend says what it cost, or never came; the stop comes with it or as late as
/// right before the outcome is stored. What came is judged as without a stop; only a call that the stop itself ended leaves nothing (0071 spec 2).
#[test]
fn a_second_cut_answer_that_came_as_the_daemon_stops_is_in_the_ledger_too() {
    let row = |outcome: &str, n: Option<i64>| (outcome.to_string(), true, n.map(|_| 10), n.map(|_| 5), n.map(|_| 3), n.map(|_| 2), n.map(|_| 1));
    for (step, cost) in [(Step::Cut, Some(1)), (Step::CutUncounted, None), (Step::TimeLimit, None)] {
        for (probe, nth) in [("replied", 1), ("judged", 0)] {
            let (lab, _tp, t) = malformed_lab();
            let (core, n) = (Arc::downgrade(&lab.core), std::sync::atomic::AtomicUsize::new(0));
            lab.core.summarizer.set_test_probe(Arc::new(move |at: &str| {
                if at == probe && n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == nth {
                    core.upgrade().unwrap().summarizer.stop();
                }
            }));
            lab.fake.push(Step::Cut);
            lab.fake.push(step.clone());
            lab.check(t + 20 * MIN);
            let came = !(matches!(step, Step::TimeLimit) && probe == "replied");
            let want: Vec<Paid> = [row("cut", Some(1))].into_iter().chain(came.then(|| row("malformed", cost))).collect();
            assert_eq!((paid(&lab), lab.fake.limits()), (want, vec![8000, 16_000]), "{step:?} {probe}");
            assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM turn WHERE malformed<>0"), lab.edits()), (1, i64::from(came), 0), "{step:?} {probe}");
        }
    }
}

/// 0071 spec 2: a reply that came as the daemon stops, or before, is stored as without a stop and not paid for again.
#[test]
fn a_reply_that_came_as_the_daemon_stops_is_stored_once() {
    for probe in ["replied", "judged"] {
        for (step, outcome, edits, left) in [(fake::checkpoint("a goal"), "written", 1, 0), (Step::Skip, "skip", 0, 0), (Step::BadSchema, "malformed", 0, 1), (Step::Other, "failed", 0, 1), (Step::Setup("x"), "setup_error", 0, 1)] {
            let (mut lab, _tp, t) = malformed_lab();
            let core = Arc::downgrade(&lab.core);
            p2f2_at(&lab, probe, move || core.upgrade().unwrap().summarizer.stop());
            lab.fake.push(step);
            lab.check(t + 20 * MIN);
            assert_eq!((lab.outcomes(), lab.edits(), lab.rows("A")), (vec![outcome.to_string()], edits, left), "{outcome} {probe}");
            if left == 0 {
                lab.reopen();
                lab.check(t + 40 * MIN);
                assert_eq!((lab.fake.inputs().len(), lab.outcomes().len()), (1, 1), "{outcome} {probe}: not sent again");
            }
        }
    }
}

/// 0071 spec 2.1: what the stop itself ended is no record of anything, and the turns are summarized after the restart.
#[test]
fn a_call_that_the_stop_ends_leaves_nothing() {
    for step in [Step::TimeLimit, Step::Unreached] {
        let (mut lab, _tp, t) = malformed_lab();
        let core = Arc::downgrade(&lab.core);
        p2f2_at(&lab, "replied", move || core.upgrade().unwrap().summarizer.stop());
        lab.fake.push(step);
        lab.check(t + 20 * MIN);
        assert!(lab.outcomes().is_empty() && untouched(&lab) && lab.rows("A") == 1 && lab.col("A", "fails").as_deref() == Some("0"), "{:?}", lab.outcomes());
        lab.reopen();
        lab.check(t + 40 * MIN);
        assert_eq!((lab.outcomes(), lab.rows("A")), (vec!["written".to_string()], 0));
    }
}

/// 0071 spec 2.3: a language correction that the stop keeps from being made, or ends, leaves the first answer to be applied without it.
#[test]
fn a_stop_at_a_language_correction_applies_the_first_answer_without_it() {
    let english = || fake::checkpoint("an english goal");
    for (second, nth, rows, calls) in [(None, 0, vec!["written"], 1), (Some(Step::TimeLimit), 1, vec!["written"], 2), (Some(Step::Unreached), 1, vec!["written"], 1), (Some(english()), 1, vec!["language", "written"], 2)] {
        let how = format!("{second:?}");
        let (lab, _tp, t) = malformed_lab();
        let (core, n) = (Arc::downgrade(&lab.core), std::sync::atomic::AtomicUsize::new(0));
        lab.core.summarizer.set_test_probe(Arc::new(move |at: &str| {
            if at == "replied" && n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == nth {
                core.upgrade().unwrap().summarizer.stop();
            }
        }));
        lab.fake.push(fake::checkpoint("\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}"));
        second.into_iter().for_each(|s| lab.fake.push(s));
        lab.check(t + 20 * MIN);
        assert_eq!((lab.outcomes(), lab.fake.inputs().len(), lab.edits(), lab.rows("A")), (rows.into_iter().map(String::from).collect::<Vec<_>>(), calls, 1, 0), "{how}");
        assert!(untouched(&lab), "{how}");
    }
}

/// 0071 spec 2.5: the transcript grew while the call was out and the stop ends its judgment: the paid call is in the ledger, nothing is applied.
#[test]
fn an_answer_whose_transcript_grew_before_the_stop_is_stale() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    let core = Arc::downgrade(&lab.core);
    lab.tap(move || {
        append(&tp, &[cu("SYNTHETIC-APPEND")]);
        core.upgrade().unwrap().summarizer.stop();
    });
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.outcomes(), lab.edits(), lab.rows("A")), (vec!["stale".to_string()], 0, 1));
}

#[test]
fn a_snapshot_that_no_longer_holds_after_a_cut_answer_gets_no_second_send_and_no_stale_row() {
    let (lab, _tp, t) = malformed_lab();
    let core = Arc::downgrade(&lab.core);
    p2f2_at(&lab, "cut", move || exclusion::turn_off(&core.upgrade().unwrap(), "claude", "A").unwrap());
    lab.fake.push(Step::Cut);
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.edits()), (1, vec!["cut".to_string()], 0));
    // a row that changed: the next call is a first one, of the group as it is now
    let late = |lab: &Lab, tp: &Path| HookRequest { rid: rid(Host::Claude, "p1"), answer: Some("MARK-LATE".into()), ..lab.req(Host::Claude, "stop", "A", tp) };
    let (lab, tp, t) = malformed_lab();
    let (core, changed) = (Arc::downgrade(&lab.core), late(&lab, &tp));
    p2f2_at(&lab, "cut", move || {
        core.upgrade().unwrap().hook_at(Host::Claude, &changed, t + 20 * MIN);
    });
    lab.fake.push(Step::Cut);
    lab.check(t + 20 * MIN);
    lab.check(t + 60 * MIN);
    assert_eq!((lab.outcomes(), lab.fake.limits()), (vec!["cut".to_string(), "written".into()], vec![8000, 8000]));
    assert!(lab.fake.inputs()[1].contains("MARK-LATE"));
    // and one that stops to hold while the second send is out is a stale row beside it
    let (lab, tp, t) = malformed_lab();
    let (core, late) = (Arc::downgrade(&lab.core), late(&lab, &tp));
    let n = std::sync::atomic::AtomicUsize::new(0);
    lab.core.summarizer.set_test_probe(Arc::new(move |at: &str| {
        if at == "attempt" && n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            core.upgrade().unwrap().hook_at(Host::Claude, &late, t + 20 * MIN);
        }
    }));
    lab.fake.push(Step::Cut);
    lab.check(t + 20 * MIN);
    assert_eq!((lab.outcomes()[..2].to_vec(), lab.edits()), (vec!["cut".to_string(), "stale".into()], 0), "{:?}", lab.outcomes());
}

#[test]
fn a_cut_answer_that_cannot_be_stored_is_not_sent_again_and_holds_the_calls() {
    let (lab, _tp, t) = malformed_lab();
    lab.sql("CREATE TEMP TRIGGER no_ledger BEFORE INSERT ON summary_log BEGIN SELECT RAISE(ABORT, 'disk trouble'); END;");
    lab.fake.push(Step::Cut);
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.rows("A")), (1, 1), "no second send");
    lab.check(t + 24 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "the wait of an outcome that cannot be stored");
    lab.sql("DROP TRIGGER no_ledger");
    lab.check(t + 26 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.rows("A")), (2, vec!["written".to_string()], 0));
    assert!(lab.log_text().contains("cannot store a cut answer") && !lab.log_text().contains("MARK-"));
}

#[test]
fn a_cut_answer_of_another_vendor_starts_its_episode() {
    let lab = Lab::new(json!({"backends": ["claude", "openai"], "cross_vendor": true}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    let core = Arc::downgrade(&lab.core);
    p2f2_at(&lab, "cut", move || {
        let core = core.upgrade().unwrap();
        assert_eq!(membaton::db::meta_get(&core.conn(), "summary_vendor_backend").unwrap().as_deref(), Some("openai"));
        core.summarizer.stop();
    });
    lab.fake.push(Step::Setup("x"));
    lab.fake.push(Step::Cut);
    lab.check(t + 20 * MIN);
    assert_eq!(lab.outcomes(), ["setup_error", "cut"]);
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k='summary_vendor_open'"), 1, "a reached call counts, whatever becomes of the run");
}

#[test]
fn a_malformed_answer_then_a_valid_one_writes_and_survives_a_restart_in_between() {
    let (mut lab, _tp, t) = malformed_lab();
    lab.sql("UPDATE session SET handoff=1");
    lab.fake.push(Step::Unusable);
    lab.check(t + 20 * MIN);
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE malformed=1"), 1);
    assert_eq!(paid(&lab), [("malformed".to_string(), true, Some(10), Some(5), Some(3), Some(2), Some(1))], "what an answer that cannot be used cost is in the ledger");
    lab.reopen();
    lab.check(t + 21 * MIN);
    assert_eq!(lab.outcomes().iter().filter(|o| *o == "written").count(), 1, "{:?}", lab.outcomes());
    assert_eq!((lab.edits(), lab.rows("A")), (1, 0));
    assert_eq!(lab.fake.inputs().len(), 2);
}

#[test]
fn an_answer_replacement_dissolves_the_unit_and_its_rows_count_from_zero_again() {
    let (lab, tp, t) = malformed_lab();
    lab.sql("UPDATE session SET handoff=1");
    lab.fake.push(Step::BadSchema);
    lab.check(t + 20 * MIN);
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE malformed=1"), 1);
    lab.stop(Host::Claude, "A", &tp, "p1", Some("MARK-A1-LATE"), t + 21 * MIN);
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE malformed<>0 OR retry_unit IS NOT NULL"), 0, "the unit is dissolved");
    lab.fake.push(Step::BadSchema);
    lab.check(t + 40 * MIN);
    assert_eq!(lab.rows("A"), 1, "a first malformed answer of the changed row is again only a retry");
    assert!(!lab.outcomes().contains(&"skipped_malformed".to_string()));
}

#[test]
fn transient_provider_setup_and_limit_failures_never_count_as_malformed() {
    let (lab, _tp, t) = malformed_lab();
    lab.sql("UPDATE session SET handoff=1");
    for (i, step) in [Step::Other, Step::TimeLimit, Step::Delayed(0)].into_iter().enumerate() {
        lab.fake.push(step);
        lab.check(t + (30 + 70 * i as i64) * MIN);
    }
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE malformed<>0 OR retry_unit IS NOT NULL"), 0);
    assert_eq!(lab.rows("A"), 1);
    assert_eq!(lab.outcomes().iter().filter(|o| *o == "failed").count(), 3, "{:?}", lab.outcomes());
    lab.fake.push(Step::Setup("no key"));
    lab.sql("UPDATE session SET retry_ms=NULL, retry_reason=NULL");
    lab.check(t + 500 * MIN);
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE malformed<>0"), 0);
}

fn conflict_answer(id: i64, quote: &str) -> Step {
    Step::Answer(
        json!({"_rules": [{"quote":"","state":"turn"}], "skip": false, "decisions": [], "items": [], "conflicts": [{"id": id, "quote": quote}], "goal": "g", "changed": ["c"], "why": "w", "verified": ["v"], "open": ["o"], "next": ["n"]}).to_string(),
    )
}

#[test]
fn a_conflict_quote_inside_a_sent_prompt_span_flags_but_one_across_a_seam_or_in_a_left_out_prompt_does_not() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let project = project_of(&lab);
    let id = {
        let c = lab.core.conn();
        let id = common::insert_decision(&c, &project, policy::next_seq(&c).unwrap(), "style", "Style rule", "Always use tabs for indentation.", policy::STANDING_EXPIRES);
        c.execute("UPDATE memory SET standing = 1, verified_ms = ?2 WHERE id = ?1", rusqlite::params![id, t]).unwrap();
        id
    };
    // a prompt with an embedded data block between two phrases: the seam is no part of any span
    let block = "<membaton-data nonce=abcdef>REMOVED-BLOCK</membaton-data>";
    lab.turn(Host::Claude, "A", &tp, "p1", &format!("never use tabs here {block} use spaces always please"), "MARK-A1", t + 1000);
    for (quote, flags) in [("never use tabs here", 1), ("tabs here use spaces always", 0)] {
        let lab2 = &lab;
        lab2.fake.push(conflict_answer(id, quote));
        lab2.sql("UPDATE session SET handoff=1");
        lab2.check(t + 20 * MIN);
        assert_eq!(lab2.n("SELECT count(*) FROM decision_flag WHERE kind='conflict'"), flags, "{quote}");
        // the edit applied whether or not the conflict was flagged: the flag is a separate effect of it
        assert_eq!(lab2.outcomes().last().map(String::as_str), Some("written"), "{quote}");
        lab2.sql("DELETE FROM decision_flag");
        lab2.turn(Host::Claude, "A", &tp, &format!("q{flags}"), &format!("never use tabs here {block} use spaces always please"), "MARK-A", t + 25 * MIN + flags * 5 * MIN);
    }
    // a quote that lies in a prompt that was left out of the input is no evidence
    lab.sql("DELETE FROM turn");
    let long = "z".repeat(1900);
    lab.turn(Host::Claude, "A", &tp, "w0", &format!("OLDEST-WORDS-HERE {long}"), &long, t + 60 * MIN);
    for i in 1..15 {
        lab.turn(Host::Claude, "A", &tp, &format!("w{i}"), &format!("{long}{i:02}"), &long, t + 60 * MIN + i * 3000);
    }
    lab.fake.push(conflict_answer(id, "OLDEST-WORDS-HERE"));
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 120 * MIN);
    assert!(!lab.fake.inputs().last().unwrap().contains("OLDEST-WORDS-HERE"));
    assert_eq!(lab.n("SELECT count(*) FROM decision_flag WHERE kind='conflict'"), 0);
}

#[test]
fn a_conflict_quote_against_a_standing_preference_flags_it_as_one_against_a_decision_does() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let project = project_of(&lab);
    let id = {
        let c = lab.core.conn();
        let id = common::insert_decision(&c, &project, policy::next_seq(&c).unwrap(), "style", "Style rule", "Always use tabs for indentation.", policy::STANDING_EXPIRES);
        c.execute("UPDATE memory SET kind = 'preference', standing = 1, verified_ms = ?2 WHERE id = ?1", rusqlite::params![id, t]).unwrap();
        id
    };
    lab.turn(Host::Claude, "A", &tp, "p1", "never use tabs here", "MARK-A1", t + 1000);
    lab.fake.push(conflict_answer(id, "never use tabs here"));
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert_eq!(lab.n("SELECT count(*) FROM decision_flag WHERE kind='conflict'"), 1);
}

fn project_of(lab: &Lab) -> String {
    lab.core.conn().query_row("SELECT project_id FROM session LIMIT 1", [], |r| r.get(0)).unwrap()
}

#[test]
fn a_summary_edit_is_stamped_with_the_apply_time_and_credits_the_summarized_session() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.turn(Host::Claude, "A", &tp, "p2", "MARK-P2", "MARK-A2", t + 5 * MIN);
    let latest = lab.n("SELECT max(closed_ms) FROM turn");
    lab.check(t + 60 * MIN);
    assert_eq!(lab.edits(), 1);
    // the document has no work time of its own (the retired checkpoint's occurred_ms): its time is the clock rule's now at the apply, never before the
    // latest close of the group and never after the write
    let (updated, expires) = (lab.n("SELECT updated_ms FROM handoff"), lab.n("SELECT expires_ms FROM handoff"));
    assert!(updated >= latest && updated == t + 60 * MIN, "updated {updated}, latest close {latest}");
    assert_eq!(expires, updated + i64::try_from(lab.core.settings.retention_checkpoint.as_millis()).unwrap());
    // the summarized session is the actor of the revision and the author of the goal and every item
    assert_eq!(lab.n("SELECT count(*) FROM handoff_rev WHERE actor='summarizer' AND host='claude' AND session_id='A'"), 1);
    assert_eq!(lab.n("SELECT count(*) FROM handoff_item WHERE host='claude' AND session_id='A'"), lab.n("SELECT count(*) FROM handoff_item"));
    assert_eq!(lab.n("SELECT count(*) FROM handoff WHERE goal_host='claude' AND goal_session='A' AND goal<>''"), 1);
}

#[test]
fn a_closed_turn_pending_at_the_upgrade_is_kept_by_the_migration_and_the_first_edit_that_writes_content_creates_the_document() {
    let mut lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1 first request", "MARK-A1 first answer", t + 1000);
    assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM handoff")), (1, 0));
    // the store as schema 12 left it: the task objects back, the handoff objects gone, the closed turn not yet summarized
    {
        let c = lab.core.conn();
        add_task_objects(&c);
        to_schema_12(&c);
    }
    lab.reopen();
    assert_eq!(membaton::db::meta_get(&lab.core.conn(), "schema_version").unwrap().as_deref(), Some("21"));
    assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM handoff")), (1, 0), "the migration keeps the closed turn and makes no document");
    // the existing trigger and guards take it from here: a run whose backend returns a non-empty edit writes the document from that turn
    lab.check(t + 20 * MIN);
    let ins = lab.fake.inputs();
    assert!(ins.len() == 1 && ins[0].contains("MARK-P1 first request") && ins[0].contains("MARK-A1 first answer"), "{ins:?}");
    assert_eq!((lab.outcomes(), lab.edits()), (vec!["written".to_string()], 1));
    assert_eq!(lab.n("SELECT count(*) FROM handoff WHERE goal_host='claude' AND goal_session='A' AND goal<>''"), 1);
    assert_eq!(lab.n("SELECT count(*) FROM handoff_rev WHERE actor='summarizer' AND host='claude' AND session_id='A'"), 1);
    assert!(lab.n("SELECT count(*) FROM handoff_item") > 0);
    assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM turn_mark")), (0, 1), "the turn is consumed");
}

// ---- the instruction ----

#[test]
fn the_instruction_and_the_sample_speak_of_turns_and_a_conflict_quote_of_a_user_prompt() {
    let i = summarizer::instructions(&membaton::language::Language::of(None));
    assert!(i.contains("from the turns of that session") && !i.contains("transcript"), "{i}");
    assert!(summarizer::SAMPLE.contains("<turns>\nUser: ") && !summarizer::SAMPLE.contains("Tool:"), "{}", summarizer::SAMPLE);
}

// ---- section 4: the lineage-only scan and unknown records ----

#[test]
fn an_unknown_malformed_or_ambiguous_record_is_consumed_and_logged_once_per_label_and_stops_nothing() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    append(&tp, &[cu("old")]);
    let secret = format!("{}{}", "sk-ant-api03-", "abcdefghijklmnopqrstuvwxyz0123456789");
    let unknown = [
        json!({"type": "PAYLOAD-future-kind", "x": "PAYLOAD-field"}),
        json!({"type": "PAYLOAD-future-kind", "x": 2}),
        json!({"type": secret, "x": 1}),
        json!({"x": 1}),
        json!({"type": 7}),
        json!({"type": "bad kind with spaces"}),
    ];
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    append(&tp, &unknown);
    let mut f = std::fs::OpenOptions::new().append(true).open(&tp).unwrap();
    writeln!(f, "{{not json").unwrap();
    writeln!(f, "{{\"type\": \"a\", \"type\": \"b\"}}").unwrap();
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "an unknown record stops nothing");
    let end = std::fs::metadata(&tp).unwrap().len() as i64;
    assert_eq!(lab.col("A", "summary_offset").as_deref(), Some(end.to_string().as_str()), "consumed up to the end of the last complete line");
    let log = lab.log_text();
    assert_eq!(log.matches("PAYLOAD-future-kind").count(), 1, "once per session and label: {log}");
    for fixed in ["malformed", "ambiguous", "unnamed"] {
        assert!(log.contains(fixed), "{fixed}: {log}");
    }
    assert!(!log.contains("PAYLOAD-field") && !log.contains(&secret) && !log.contains("bad kind"), "{log}");
    assert!(!log.contains("stopped before it"), "{log}");
    // a second look logs nothing new
    lab.turn(Host::Claude, "A", &tp, "p2", "MARK-P2", "MARK-A2", t + 30 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 60 * MIN);
    assert_eq!(lab.log_text().matches("PAYLOAD-future-kind").count(), 1);
}

fn marker(lab: &Lab, id: &str) -> PathBuf {
    exclusion::marker_path(&lab.home(), Host::Claude, id)
}

#[test]
fn a_lineage_record_of_an_excluded_session_excludes_before_any_call_and_an_unreadable_marker_holds_the_call() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("b"));
    exclusion::turn_off(&lab.core, "claude", "PAYLOAD-excluded").unwrap();
    lab.start(Host::Claude, "B", &tp, t);
    lab.turn(Host::Claude, "B", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    // a marker that cannot be looked at holds the session: no call, nothing moves
    let m = marker(&lab, "PAYLOAD-unreadable");
    std::fs::create_dir_all(&m).unwrap();
    append(&tp, &[derived("B", &["PAYLOAD-unreadable"])]);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert!(lab.fake.inputs().is_empty() && lab.rows("B") == 1);
    assert_eq!(lab.col("B", "summary_offset").as_deref(), Some("0"));
    std::fs::remove_dir(&m).unwrap();
    lab.check(t + 21 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "judged again at the next look");
    // a listed excluded session excludes this one before any call, and its rows go
    lab.turn(Host::Claude, "B", &tp, "p2", "MARK-P2", "MARK-A2", t + 30 * MIN);
    append(&tp, &[derived("B", &["PAYLOAD-excluded"])]);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 60 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "no further call");
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "B").unwrap());
    assert_eq!(lab.rows("B"), 0);
}

#[test]
fn the_scan_judges_only_complete_lines_and_a_call_waits_for_it() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("b"));
    lab.start(Host::Claude, "B", &tp, t);
    lab.turn(Host::Claude, "B", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    append(&tp, &[cu("complete")]);
    let end = std::fs::metadata(&tp).unwrap().len();
    std::fs::OpenOptions::new().append(true).open(&tp).unwrap().write_all(b"{\"type\":\"us").unwrap();
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    assert_eq!(lab.col("B", "summary_offset").as_deref(), Some(end.to_string().as_str()), "the unfinished last line is not consumed");
}

// ---- D3: pending state of before 0022 ----

/// A session registered by hooks and then made to look like one migrated from schema 10: the flag and the legacy state as the migration sets them.
fn legacy_lab(extra: &str) -> (Lab, PathBuf, i64) {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    append(&tp, &[cu("OLD-TEXT-ONE"), json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "OLD-TEXT-TWO"}]}})]);
    lab.start(Host::Claude, "A", &tp, t);
    lab.sql(&format!("UPDATE session SET legacy=1, summary_offset=0, {extra}"));
    (lab, tp, t)
}

fn skipped_legacy(lab: &Lab) -> i64 {
    lab.n("SELECT count(*) FROM summary_log WHERE outcome='skipped_legacy'")
}

#[test]
fn a_legacy_session_is_consumed_without_a_call_and_completed_once_leaving_the_turns_and_the_hook_state_alone() {
    let (lab, tp, t) = legacy_lab("pending_ms=1000, summary_item=2, retry_ms=5, retry_reason='transient', hold_reason='policy', hold_record_sha='h', hold_settings_sha='e', fails=2");
    lab.sql("UPDATE session SET handoff=1, stop_seq=77, turn_open=0");
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    let before = (lab.col("A", "handoff"), lab.col("A", "stop_seq"), lab.col("A", "turn_open"));
    lab.sql("UPDATE session SET handoff=1");
    // the first look completes the legacy state without a call, the turns are untouched
    lab.check(t + 20 * MIN);
    assert!(lab.fake.inputs().is_empty(), "no digest call before the completion: {:?}", lab.fake.inputs());
    assert_eq!(lab.col("A", "legacy").as_deref(), Some("0"));
    let end = std::fs::metadata(&tp).unwrap().len().to_string();
    assert_eq!(lab.col("A", "summary_offset").as_deref(), Some(end.as_str()));
    assert_eq!(lab.col("A", "summary_item").as_deref(), Some("0"));
    for c in ["retry_ms", "retry_reason", "hold_reason", "hold_record_sha", "hold_settings_sha"] {
        assert_eq!(lab.col("A", c), None, "{c}");
    }
    assert_eq!(skipped_legacy(&lab), 1);
    assert_eq!(lab.rows("A"), 1, "no turn is touched by the completion");
    assert_eq!((lab.col("A", "stop_seq"), lab.col("A", "turn_open")), (before.1, before.2));
    assert_eq!(lab.col("A", "handoff").as_deref(), Some("1"), "no handoff mark is cleared");
    // the next look runs the digest call, and the completion is not recorded again
    lab.check(t + 21 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    assert!(!lab.fake.inputs()[0].contains("OLD-TEXT"), "the old transcript text is never summarized");
    assert_eq!(skipped_legacy(&lab), 1);
}

#[test]
fn a_legacy_session_with_no_path_a_missing_source_or_a_position_at_the_end_completes_with_nothing_to_scan() {
    for what in ["no path", "missing source", "at end"] {
        let (lab, tp, t) = legacy_lab("pending_ms=1000");
        match what {
            "no path" => lab.sql("UPDATE session SET transcript_path=NULL"),
            "missing source" => std::fs::remove_file(&tp).unwrap(),
            _ => lab.sql(&format!("UPDATE session SET summary_offset={}", std::fs::metadata(&tp).unwrap().len())),
        }
        lab.check(t + 20 * MIN);
        assert_eq!(lab.col("A", "legacy").as_deref(), Some("0"), "{what}");
        assert_eq!(skipped_legacy(&lab), 1, "{what}");
        lab.check(t + 21 * MIN);
        assert_eq!(skipped_legacy(&lab), 1, "{what}: once");
    }
}

#[test]
fn a_legacy_session_with_a_null_position_is_judged_from_byte_0_an_excluding_record_or_an_unreadable_marker_moves_nothing() {
    // a normal completion at the end of the file, position and item set
    let (lab, tp, t) = legacy_lab("pending_ms=NULL");
    lab.sql("UPDATE session SET summary_offset=NULL");
    lab.check(t + 20 * MIN);
    let end = std::fs::metadata(&tp).unwrap().len().to_string();
    assert_eq!((lab.col("A", "legacy").as_deref(), lab.col("A", "summary_offset").as_deref(), lab.col("A", "summary_item").as_deref()), (Some("0"), Some(end.as_str()), Some("0")));
    // an excluding lineage record anywhere in the file, even before the end the migration would have guessed
    let (lab, tp, t) = legacy_lab("pending_ms=NULL");
    exclusion::turn_off(&lab.core, "claude", "PAYLOAD-excluded").unwrap();
    append(&tp, &[derived("A", &["PAYLOAD-excluded"])]);
    lab.sql("UPDATE session SET summary_offset=NULL");
    lab.check(t + 20 * MIN);
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "judged from byte 0");
    // a marker that cannot be looked at moves nothing and completes nothing
    let (lab, tp, t) = legacy_lab("pending_ms=NULL");
    let m = marker(&lab, "PAYLOAD-unreadable");
    std::fs::create_dir_all(&m).unwrap();
    append(&tp, &[derived("A", &["PAYLOAD-unreadable"])]);
    lab.sql("UPDATE session SET summary_offset=NULL");
    lab.check(t + 20 * MIN);
    assert_eq!((lab.col("A", "legacy").as_deref(), lab.col("A", "summary_offset")), (Some("1"), None));
    assert_eq!(skipped_legacy(&lab), 0);
    std::fs::remove_dir(&m).unwrap();
    lab.check(t + 21 * MIN);
    assert_eq!(lab.col("A", "legacy").as_deref(), Some("0"));
}

#[test]
fn no_digest_call_is_dispatched_for_a_flagged_session_before_its_completion_and_a_restart_between_windows_loses_nothing() {
    let (mut lab, tp, t) = legacy_lab("pending_ms=1000");
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    // more than one window of text: four windows per look, so the completion takes two looks
    let line = cu(&"x".repeat(1_000_000));
    for _ in 0..40 {
        append(&tp, std::slice::from_ref(&line));
    }
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert!(lab.fake.inputs().is_empty() && lab.col("A", "legacy").as_deref() == Some("1"), "still flagged after one look");
    lab.reopen();
    for i in 1..6 {
        lab.check(t + (20 + i) * MIN);
        if lab.col("A", "legacy").as_deref() == Some("0") {
            break;
        }
    }
    assert_eq!(lab.col("A", "legacy").as_deref(), Some("0"));
    assert!(lab.fake.inputs().is_empty(), "the completion look dispatches nothing");
    lab.check(t + 40 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    assert_eq!(skipped_legacy(&lab), 1);
    let _ = fake::checkpoint("x");
}

// ---- P2 fix round 1 ----

fn excluding_over(tp: &Path, sid: &str, id: &str, n: usize) {
    let rec = derived(sid, &[id]).to_string();
    assert!(n >= rec.len(), "{n} < {}", rec.len());
    // blanks before the record: still the whole lineage record, in the length of the line it replaces
    let s = format!("{}{rec}", " ".repeat(n - rec.len()));
    let mut f = std::fs::OpenOptions::new().write(true).open(tp).unwrap();
    f.write_all(s.as_bytes()).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
}

/// A session at position 0 whose file holds 40 lines of 1 MB (two looks of the scan) and one closed turn.
fn scan_lab() -> (Lab, PathBuf, i64, usize) {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("b"));
    exclusion::turn_off(&lab.core, "claude", "PAYLOAD-excluded").unwrap();
    lab.start(Host::Claude, "B", &tp, t);
    let head = cu(&"h".repeat(400));
    append(&tp, std::slice::from_ref(&head));
    let line = cu(&"x".repeat(1_000_000));
    for _ in 0..40 {
        append(&tp, std::slice::from_ref(&line));
    }
    lab.turn(Host::Claude, "B", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.sql("UPDATE session SET handoff=1");
    (lab, tp, t, head.to_string().len())
}

#[test]
fn a_scan_that_spans_looks_is_abandoned_when_the_file_changed_between_them_and_judges_the_new_content_whole() {
    for what in ["append", "same-length rewrite", "larger replacement"] {
        let (lab, tp, t, first) = scan_lab();
        lab.check(t + 20 * MIN);
        assert!(lab.fake.inputs().is_empty(), "{what}: the first look only scans");
        assert_eq!(lab.col("B", "summary_offset").as_deref(), Some("0"), "{what}");
        match what {
            "append" => append(&tp, &[derived("B", &["PAYLOAD-excluded"])]),
            "same-length rewrite" => excluding_over(&tp, "B", "PAYLOAD-excluded", first),
            _ => {
                let old = std::fs::read(&tp).unwrap();
                let mut new = derived("B", &["PAYLOAD-excluded"]).to_string().into_bytes();
                new.push(b'\n');
                new.extend_from_slice(&old);
                std::fs::write(&tp, new).unwrap();
            }
        }
        // the judged part of the old scan is no evidence of the new content: the next looks judge it from the start
        lab.check(t + 21 * MIN);
        assert!(lab.fake.inputs().is_empty(), "{what}: no call before the changed file was judged whole");
        lab.check(t + 22 * MIN);
        lab.check(t + 23 * MIN);
        assert!(lab.fake.inputs().is_empty(), "{what}: never a call");
        assert!(exclusion::is_marked(&lab.core.conn(), "claude", "B").unwrap(), "{what}: the excluding record was found");
    }
}

#[test]
fn a_file_that_changes_between_the_judgment_and_the_move_of_the_position_moves_nothing_and_is_judged_again() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("b"));
    exclusion::turn_off(&lab.core, "claude", "PAYLOAD-excluded").unwrap();
    lab.start(Host::Claude, "B", &tp, t);
    let line = cu(&"x".repeat(400));
    append(&tp, &[line.clone(), line.clone()]);
    lab.turn(Host::Claude, "B", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.sql("UPDATE session SET handoff=1");
    let n = std::fs::metadata(&tp).unwrap().len() as usize - 1;
    let (p, once) = (tp.clone(), std::sync::atomic::AtomicBool::new(false));
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what == "scan-commit" && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            excluding_over(&p, "B", "PAYLOAD-excluded", n);
        }
    }));
    lab.check(t + 20 * MIN);
    assert!(lab.fake.inputs().is_empty(), "no call on the look whose judgment the file outlived");
    assert_eq!(lab.col("B", "summary_offset").as_deref(), Some("0"), "the position did not move");
    lab.check(t + 21 * MIN);
    assert!(lab.fake.inputs().is_empty());
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "B").unwrap());
}

#[test]
fn a_hook_before_the_look_never_seeds_the_null_position_of_a_legacy_session_at_the_end() {
    for hook in ["start", "open prompt", "turn", "restart"] {
        let (mut lab, tp, t) = legacy_lab("pending_ms=1000");
        exclusion::turn_off(&lab.core, "claude", "PAYLOAD-excluded").unwrap();
        append(&tp, &[derived("A", &["PAYLOAD-excluded"])]);
        lab.sql("UPDATE session SET summary_offset=NULL");
        match hook {
            "start" => lab.start(Host::Claude, "A", &tp, t + 10 * MIN),
            "open prompt" => lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-P1", t + 10 * MIN),
            "turn" => lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 10 * MIN),
            _ => {
                lab.reopen();
                lab.start(Host::Claude, "A", &tp, t + 10 * MIN);
            }
        }
        assert_eq!((lab.col("A", "legacy").as_deref(), lab.col("A", "summary_offset")), (Some("1"), None), "{hook}: the hook moved nothing");
        assert_eq!(lab.col("A", "pending_ms").as_deref().map(|s| !s.is_empty()), Some(true), "{hook}: the pending state stays");
        lab.sql("UPDATE session SET handoff=1");
        lab.check(t + 20 * MIN);
        assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "{hook}: judged from byte 0, the excluding record included");
        assert!(lab.fake.inputs().is_empty(), "{hook}");
    }
    // an unreadable lineage marker waits, and the completion lands once it can be read
    let (lab, tp, t) = legacy_lab("pending_ms=1000");
    let m = marker(&lab, "PAYLOAD-unreadable");
    std::fs::create_dir_all(&m).unwrap();
    append(&tp, &[derived("A", &["PAYLOAD-unreadable"])]);
    lab.sql("UPDATE session SET summary_offset=NULL");
    lab.start(Host::Claude, "A", &tp, t + 10 * MIN);
    lab.check(t + 20 * MIN);
    assert_eq!((lab.col("A", "legacy").as_deref(), lab.col("A", "summary_offset"), skipped_legacy(&lab)), (Some("1"), None, 0));
    std::fs::remove_dir(&m).unwrap();
    lab.check(t + 21 * MIN);
    assert_eq!((lab.col("A", "legacy").as_deref(), skipped_legacy(&lab)), (Some("0"), 1));
}

#[test]
fn a_file_that_changes_before_the_legacy_completion_lands_leaves_the_flag_and_is_judged_again() {
    let (lab, tp, t) = legacy_lab("pending_ms=1000");
    exclusion::turn_off(&lab.core, "claude", "PAYLOAD-excluded").unwrap();
    let n = std::fs::metadata(&tp).unwrap().len() as usize - 1;
    let (p, once) = (tp.clone(), std::sync::atomic::AtomicBool::new(false));
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what == "legacy-commit" && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            excluding_over(&p, "A", "PAYLOAD-excluded", n);
        }
    }));
    lab.check(t + 20 * MIN);
    assert_eq!((lab.col("A", "legacy").as_deref(), skipped_legacy(&lab)), (Some("1"), 0), "nothing completed over a judgment the file outlived");
    lab.check(t + 21 * MIN);
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
    assert_eq!(skipped_legacy(&lab), 0);
}

// ---- the live binding at every boundary (F3, F8) ----

fn bound_lab() -> (Lab, PathBuf, i64) {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.sql("UPDATE session SET handoff=1");
    (lab, tp, t)
}

/// One way of breaking the live binding of session A under a call, done from inside the dispatch or the call.
fn break_binding(core: &Core, home: &Path, other: &Path, how: &str) {
    match how {
        "path" => {
            core.conn().execute("UPDATE session SET transcript_path=?1 WHERE session_id='A'", [other.to_string_lossy().as_ref()]).unwrap();
        }
        "project" => {
            core.conn().execute("UPDATE session SET project_id='another-project' WHERE session_id='A'", []).unwrap();
        }
        "legacy" => {
            core.conn().execute("UPDATE session SET legacy=1 WHERE session_id='A'", []).unwrap();
        }
        "worktree" => {
            core.conn().execute("UPDATE session SET worktree_id='a-later-worktree' WHERE session_id='A'", []).unwrap();
        }
        _ => {
            let m = exclusion::marker_path(home, Host::Claude, "A");
            std::fs::create_dir_all(m.parent().unwrap()).unwrap();
            std::fs::write(m, "").unwrap();
        }
    }
}

const BINDINGS: [&str; 5] = ["path", "project", "worktree", "legacy", "exclusion"];

#[test]
fn a_binding_lost_before_the_dispatch_is_no_call_and_changes_nothing() {
    for how in BINDINGS {
        let (lab, _tp, t) = bound_lab();
        let (weak, home, other) = (Arc::downgrade(&lab.core), lab.home(), lab.transcript("other"));
        lab.core.summarizer.set_test_prepare(Arc::new(move || break_binding(&weak.upgrade().unwrap(), &home, &other, how)));
        lab.check(t + 20 * MIN);
        assert!(lab.fake.inputs().is_empty(), "{how}: no call");
        assert!(lab.outcomes().is_empty(), "{how}: nothing is recorded: {:?}", lab.outcomes());
        // the excluded session's rows go with its exclusion (the cleanup of the exclusion itself)
        assert_eq!((lab.rows("A"), lab.edits(), lab.col("A", "fails").as_deref(), lab.col("A", "retry_ms")), (i64::from(how != "exclusion"), 0, Some("0"), None), "{how}");
    }
}

#[test]
fn every_reached_attempt_whose_binding_is_lost_during_the_call_is_one_stale_row_whatever_the_reply_and_keeps_its_accounting() {
    let steps: [Named; 8] = [
        ("usage limit", || Some(Step::Limit(None))),
        ("answer", || None),
        ("skip", || Some(Step::Skip)),
        ("transient", || Some(Step::Other)),
        ("setup", || Some(Step::Setup("no key"))),
        ("limit", || Some(Step::TimeLimit)),
        ("bad schema", || Some(Step::BadSchema)),
        ("unusable", || Some(Step::Unusable)),
    ];
    for how in BINDINGS {
        for (name, step) in &steps {
            let (lab, _tp, t) = bound_lab();
            let tag = format!("{how}, {name}");
            if let Some(s) = step() {
                lab.fake.push(s);
            }
            let (weak, home, other) = (Arc::downgrade(&lab.core), lab.home(), lab.transcript("other"));
            lab.tap(move || break_binding(&weak.upgrade().unwrap(), &home, &other, how));
            lab.check(t + 20 * MIN);
            assert_eq!(lab.fake.inputs().len(), 1, "{tag}: one call");
            assert_eq!(lab.outcomes(), ["stale"], "{tag}");
            assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL AND prompt_sha IS NOT NULL"), 1, "{tag}: its latency and prompt digest stay");
            assert_eq!((lab.rows("A"), lab.edits(), lab.col("A", "fails").as_deref(), lab.col("A", "retry_ms")), (i64::from(how != "exclusion"), 0, Some("0"), None), "{tag}: the session and its rows are as they were (an exclusion removes its rows itself)");
            assert_eq!(lab.n("SELECT count(*) FROM turn WHERE malformed<>0 OR retry_unit IS NOT NULL"), 0, "{tag}");
        }
    }
}

#[test]
fn an_append_during_the_call_keeps_the_outcome_and_a_group_of_a_prior_worktree_still_belongs_there() {
    let (lab, _tp, t) = bound_lab();
    let weak = Arc::downgrade(&lab.core);
    lab.tap(move || {
        weak.upgrade().unwrap().conn().execute("UPDATE session SET hook_seq=hook_seq+1 WHERE session_id='A'", []).unwrap();
    });
    lab.check(t + 20 * MIN);
    assert_eq!(lab.outcomes(), ["written"], "a valid append leaves the outcome");
    assert_eq!((lab.rows("A"), lab.edits()), (0, 1));
    // the session now stands on another worktree: its older group is still written under the worktree it was taken on
    let (lab, tp, t) = bound_lab();
    let before: Option<String> = lab.core.conn().query_row("SELECT worktree_id FROM turn", [], |r| r.get(0)).unwrap();
    lab.sql("UPDATE session SET worktree_id='a-later-worktree' WHERE session_id='A'");
    lab.check(t + 20 * MIN);
    assert_eq!(lab.outcomes(), ["written"], "{:?}", tp);
    assert_eq!(lab.n("SELECT count(*) FROM handoff WHERE worktree_id='a-later-worktree'"), 0);
    assert_eq!(lab.core.conn().query_row::<Option<String>, _, _>("SELECT worktree_id FROM handoff", [], |r| r.get(0)).unwrap(), before);
}

// ---- sessions with no path, a vanished source and what waits (F6) ----

/// A hook that names no transcript path (a host that gives none), with the prompt or the answer of one turn.
fn hook_np(lab: &Lab, ev: &str, sid: &str, id: &str, prompt: Option<&str>, answer: Option<&str>, w: i64) {
    let mut r = lab.req(Host::Claude, ev, sid, &lab.transcript("unused"));
    r.transcript_path = None;
    r.rid = rid(Host::Claude, id);
    if let Some(p) = prompt {
        r.prompt = Some(p.into());
    }
    r.answer = answer.map(Into::into);
    lab.core.hook_at(Host::Claude, &r, w);
    summarizer::turn::attribute(&lab.core).unwrap();
}

#[test]
fn a_session_with_no_path_or_a_vanished_source_is_an_empty_scan_that_proceeds_even_with_a_null_position_and_keeps_its_binding() {
    for cause in ["null path", "vanished file"] {
        for null_position in [false, true] {
            let lab = Lab::new(json!({}));
            let (t, tp) = (lab.t, lab.transcript("a"));
            lab.start(Host::Claude, "A", &tp, t);
            lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
            lab.sql("UPDATE session SET handoff=1");
            if cause == "null path" {
                lab.sql("UPDATE session SET transcript_path=NULL");
            } else {
                std::fs::remove_file(&tp).unwrap();
            }
            if null_position {
                lab.sql("UPDATE session SET summary_offset=NULL");
            }
            let tag = format!("{cause}, null position {null_position}");
            lab.check(t + 20 * MIN);
            assert_eq!(lab.fake.inputs().len(), 1, "{tag}: the call is made");
            assert_eq!((lab.edits(), lab.rows("A")), (1, 0), "{tag}");
            assert_eq!(lab.col("A", "transcript_path").is_none(), cause == "null path", "{tag}: the binding is as it was");
            assert_eq!(lab.col("A", "summary_offset").is_none(), null_position, "{tag}: the position is as it was");
        }
    }
}

#[test]
fn an_existing_source_that_cannot_be_read_waits_without_moving_failing_or_dispatching() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    append(&tp, &[cu("OLD")]);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.sql("UPDATE session SET handoff=1");
    // a folder where the file was: it exists, and it cannot be read
    let keep = std::fs::read(&tp).unwrap();
    std::fs::remove_file(&tp).unwrap();
    std::fs::create_dir(&tp).unwrap();
    lab.check(t + 20 * MIN);
    assert!(lab.fake.inputs().is_empty() && lab.outcomes().is_empty(), "no call, no row");
    assert_eq!((lab.col("A", "summary_offset").as_deref(), lab.col("A", "fails").as_deref(), lab.col("A", "retry_ms")), (Some("0"), Some("0"), None));
    assert_eq!(lab.rows("A"), 1);
    std::fs::remove_dir(&tp).unwrap();
    std::fs::write(&tp, keep).unwrap();
    lab.check(t + 21 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "readable again: the next look calls");
}

#[test]
fn a_closed_turn_of_a_session_with_no_path_is_pending_gets_the_handoff_and_is_never_pruned_and_a_stop_without_work_leaves_no_pending() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.sql("UPDATE session SET transcript_path=NULL, summary_offset=NULL");
    hook_np(&lab, "prompt", "A", "p1", Some("MARK-P1"), None, t + 1000);
    hook_np(&lab, "stop", "A", "p1", None, Some("MARK-A1"), t + 2000);
    assert_eq!(lab.rows("A"), 1);
    assert!(lab.col("A", "pending_ms").is_some(), "a genuine closed turn is pending, path or none");
    assert!(lab.col("A", "transcript_path").is_none());
    // another session of the worktree starts: the waiting session gets the handoff
    let tpb = lab.transcript("b");
    lab.start(Host::Claude, "B", &tpb, t + 5 * MIN);
    lab.prompt(Host::Claude, "B", &tpb, "q1", "MARK-Q1", t + 6 * MIN);
    assert_eq!(lab.col("A", "handoff").as_deref(), Some("1"));
    // a prune never takes it, even with its old indicator absent, nor on a stale idle list
    lab.sql("UPDATE session SET last_seen_ms=0, pending_ms=NULL WHERE session_id='A'");
    let (w, loaded) = (policy::wall_ms(), settings::load(&lab.home(), &|_| None));
    let idle: Vec<policy::Idle> = vec![("claude".into(), "A".into(), lab.n("SELECT hook_seq FROM session WHERE session_id='A'"), None)];
    assert!(policy::stale_sessions(&lab.core.conn(), w).unwrap().iter().all(|i| i.1 != "A"), "not offered to the prune");
    policy::prune_sessions(&mut lab.core.conn(), &loaded, w, true, Some(&idle)).unwrap();
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE session_id='A'"), 1, "the guarded delete of a stale idle list leaves it");
    policy::prune_sessions(&mut lab.core.conn(), &loaded, w, true, None).unwrap();
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE session_id='A'"), 1);
    // a live identity mark protects its session too, an expired one does not
    lab.sql("DELETE FROM turn WHERE session_id='A'");
    lab.sql("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('claude', 'A', 'r1', 99999999999999)");
    policy::prune_sessions(&mut lab.core.conn(), &loaded, w, true, None).unwrap();
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE session_id='A'"), 1, "a live mark protects it");
    lab.sql("UPDATE turn_mark SET expires_ms=1");
    policy::prune_sessions(&mut lab.core.conn(), &loaded, w, true, None).unwrap();
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE session_id='A'"), 0, "an expired mark protects nothing");
    // a Stop that matches no work leaves no pending behind; a session with no path and no turn is never pending
    let tpc = lab.transcript("c");
    lab.start(Host::Claude, "C", &tpc, t + 10 * MIN);
    lab.stop(Host::Claude, "C", &tpc, "nothing", None, t + 11 * MIN);
    assert_eq!(lab.col("C", "pending_ms"), None, "a Stop with no matching work is no pending work");
    lab.start(Host::Claude, "D", &tpc, t + 12 * MIN);
    lab.sql("UPDATE session SET transcript_path=NULL WHERE session_id='D'");
    hook_np(&lab, "stop", "D", "nothing", None, None, t + 13 * MIN);
    assert_eq!(lab.col("D", "pending_ms"), None);
    // a Stop that carries no identity at all, with a stored path and no turn, is no work either (no prompt is made up for it)
    lab.start(Host::Claude, "E", &tpc, t + 14 * MIN);
    let mut orphan = lab.req(Host::Claude, "stop", "E", &tpc);
    orphan.rid = None;
    lab.core.hook_at(Host::Claude, &orphan, t + 15 * MIN);
    summarizer::turn::attribute(&lab.core).unwrap();
    assert_eq!((lab.col("E", "pending_ms"), lab.rows("E")), (None, 0), "a Stop with no identity is no pending work");
    assert!(lab.col("E", "transcript_path").is_some());
}

// ---- F9: the discriminators of the scan ----

fn raw_lines(p: &Path, lines: &[String]) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

fn format_unknown_lines(lab: &Lab) -> Vec<String> {
    lab.log_text().lines().filter(|l| l.contains("format_unknown")).map(String::from).collect()
}

#[test]
fn a_repeated_or_missing_discriminator_on_the_scan_path_is_unknown_even_when_the_rest_is_a_known_form() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    exclusion::turn_off(&lab.core, "claude", "PAYLOAD-excluded").unwrap();
    lab.start(Host::Claude, "SESSION-PRIVATE-77", &tp, t);
    lab.turn(Host::Claude, "SESSION-PRIVATE-77", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    // a lineage record that gives its discriminator twice is judged by the ids it holds (U248); with no excluded one it is consumed
    let twice = derived("SESSION-PRIVATE-77", &["PAYLOAD-unlisted"]).to_string().replacen('{', "{\"type\":\"derived-from\",", 1);
    assert_eq!(twice.matches("\"type\":\"derived-from\"").count(), 2, "{twice}");
    raw_lines(&tp, &[twice]);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert!(!exclusion::is_marked(&lab.core.conn(), "claude", "SESSION-PRIVATE-77").unwrap());
    assert_eq!(lab.fake.inputs().len(), 1);
    let lines = format_unknown_lines(&lab);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("derived-from (repeated key)") && !lines[0].contains("SESSION-PRIVATE-77") && !lines[0].contains("PAYLOAD"), "{}", lines[0]);
    // the producer's own entry is the one doctor counts (the shared discriminator)
    assert!(lines.iter().all(|l| membaton::summarizer::consumed_unknown_entry(l)), "{lines:?}");

    // a known item form that gives its discriminator twice is unknown too
    let tpu = lab.transcript("u");
    lab.start(Host::Claude, "U", &tpu, t);
    lab.turn(Host::Claude, "U", &tpu, "p1", "MARK-P1", "MARK-A1", t + 1000);
    raw_lines(&tpu, &["{\"type\":\"user\",\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"KNOWN-FORM-TEXT\"}}".to_string()]);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 25 * MIN);
    assert_eq!(format_unknown_lines(&lab).len(), 2, "the record of session U is noted: {:?}", format_unknown_lines(&lab));

    // Codex: a payload without or with a non-string type, or with it twice, is unknown; a known form without one stays known
    let tpc = lab.transcript("c");
    lab.start(Host::Codex, "C", &tpc, t);
    lab.turn(Host::Codex, "C", &tpc, "p1", "MARK-P1", "MARK-A1", t + 1000);
    let known = json!({"timestamp": "t", "type": "session_meta", "payload": {"id": "C", "timestamp": "t", "cwd": "x"}});
    raw_lines(
        &tpc,
        &[
            known.to_string(),
            json!({"type": "event_msg", "payload": {"x": 1}}).to_string(),
            json!({"type": "event_msg", "payload": {"type": 7}}).to_string(),
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"a\",\"type\":\"b\"}}".to_string(),
        ],
    );
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 30 * MIN);
    let lines = format_unknown_lines(&lab);
    let kinds: Vec<&str> = lines[2..].iter().map(|l| ["malformed", "ambiguous"].into_iter().find(|k| l.contains(k)).unwrap_or("other")).collect();
    assert_eq!(kinds, ["malformed", "ambiguous"], "one line per label and session: {lines:?}");
    assert!(lines.iter().all(|l| !l.contains("session ")), "no session id in a line: {lines:?}");
}

#[test]
fn a_session_names_every_valid_kind_once_across_a_repeat_a_restart_and_an_emptied_cache_and_never_silences_another() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    // more kinds than the old daemon-wide memory held, and more than 64 in one session: each is named
    let many: Vec<String> = (0..4100).map(|i| json!({"type": format!("kind{i}")}).to_string()).collect();
    raw_lines(&tp, &many);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    let own = format_unknown_lines(&lab);
    assert_eq!(own.len(), 4100, "every kind is logged once, by name");
    assert!(own.iter().any(|l| l.contains("kind64 ")) && own.iter().any(|l| l.contains("kind4099 ")), "the 65th and the last kind are named");
    assert!(!own.iter().any(|l| l.contains("unnamed")));
    // a repeat of a label already logged writes nothing, at the next look and after a restart (the cache is gone, the record is durable)
    lab.turn(Host::Claude, "A", &tp, "p2", "MARK-P2", "MARK-A2", t + 30 * MIN);
    raw_lines(&tp, &[json!({"type": "kind64"}).to_string(), json!({"type": "kind-new"}).to_string()]);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 40 * MIN);
    assert_eq!(format_unknown_lines(&lab).len(), 4101, "only the new kind is added");
    let mut lab = lab;
    lab.reopen();
    lab.turn(Host::Claude, "A", &tp, "p3", "MARK-P3", "MARK-A3", t + 50 * MIN);
    raw_lines(&tp, &[json!({"type": "kind64"}).to_string(), json!({"type": "kind-new"}).to_string(), json!({"type": "kind-after-restart"}).to_string()]);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 60 * MIN);
    let lines = format_unknown_lines(&lab);
    assert_eq!(lines.len(), 4102, "a restart repeats nothing; the new kind is named once");
    assert!(lines.last().unwrap().contains("kind-after-restart"));
    // nothing durable holds a raw kind
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k LIKE '%kind%' OR v LIKE '%kind%'"), 0);
    // another session's first unknown record is still logged
    let tpb = lab.transcript("b");
    lab.start(Host::Claude, "B", &tpb, t);
    lab.turn(Host::Claude, "B", &tpb, "p1", "MARK-P1", "MARK-A1", t + 1000);
    raw_lines(&tpb, &[json!({"type": "kind64"}).to_string(), json!({"type": "OTHER-future-kind"}).to_string()]);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 70 * MIN);
    let lines = format_unknown_lines(&lab);
    assert_eq!(lines.len(), 4104, "the same label of another session is its own");
    assert_eq!(lines.iter().filter(|l| l.contains("OTHER-future-kind")).count(), 1);
}

#[test]
fn a_codex_unknown_record_without_a_string_payload_type_or_with_no_payload_gets_a_fixed_code_and_known_shapes_stay_known() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("c"));
    lab.start(Host::Codex, "C", &tp, t);
    lab.turn(Host::Codex, "C", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    let known = json!({"timestamp": "t", "type": "session_meta", "payload": {"id": "C", "timestamp": "t", "cwd": "x"}});
    raw_lines(&tp, &[known.to_string(), json!({"type": "PAYLOAD-future-kind"}).to_string(), json!({"type": "PAYLOAD-other-kind", "payload": {"x": 1}}).to_string()]);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    let lines = format_unknown_lines(&lab);
    assert_eq!(lines.len(), 1, "one fixed code, once: {lines:?}");
    assert!(lines[0].contains("malformed") && !lines[0].contains("PAYLOAD"), "{}", lines[0]);
}

// ---- extra 8: a former control line is ordinary text ----

#[test]
fn a_former_control_or_analysis_line_is_ordinary_prompt_text_sent_with_the_others_and_a_later_turn_is_ordinary() {
    // task controls and the analysis request are retired: no group of them is consumed without a call any more
    for controls in [vec!["list tasks"], vec!["analyze previous session"], vec!["list tasks", "analyze previous session"]] {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(Host::Claude, "A", &tp, t);
        for (i, c) in controls.iter().enumerate() {
            lab.turn(Host::Claude, "A", &tp, &format!("c{i}"), c, "Open tasks: T1 alpha", t + (1 + i as i64) * 1000);
        }
        let tag = format!("{controls:?}");
        assert_eq!(lab.rows("A"), controls.len() as i64, "{tag}");
        lab.sql("UPDATE session SET handoff=1");
        lab.check(t + 20 * MIN);
        let ins = lab.fake.inputs();
        assert_eq!(ins.len(), 1, "{tag}: one call: {ins:?}");
        for c in &controls {
            assert!(ins[0].contains(&format!("User: {c}\nAssistant: Open tasks: T1 alpha")), "{tag}: {}", ins[0]);
        }
        assert_eq!((lab.edits(), lab.rows("A"), lab.n("SELECT count(*) FROM turn_mark")), (1, 0, controls.len() as i64), "{tag}: consumed with their marks by an applied edit");
        // a later ordinary turn is the next input, alone
        lab.turn(Host::Claude, "A", &tp, "w1", "MARK-P1", "MARK-A1", t + 30 * MIN);
        lab.sql("UPDATE session SET handoff=1");
        lab.check(t + 60 * MIN);
        let ins = lab.fake.inputs();
        assert_eq!(ins.len(), 2, "{tag}");
        assert!(ins[1].contains("MARK-P1") && !ins[1].contains("Open tasks"), "{tag}: {}", ins[1]);
        assert_eq!((lab.edits(), lab.rows("A")), (2, 0), "{tag}");
    }
    // genuine work in a mixed group is sent with the others
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "c0", "list tasks", "Open tasks: T1 alpha", t + 1000);
    lab.turn(Host::Claude, "A", &tp, "w1", "MARK-P1", "MARK-A1", t + 2000);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    let ins = lab.fake.inputs();
    assert_eq!(ins.len(), 1);
    assert!(ins[0].contains("MARK-P1") && ins[0].contains("User: list tasks"), "{}", ins[0]);
    assert_eq!((lab.edits(), lab.rows("A")), (1, 0));
}

#[test]
fn the_durable_label_records_go_with_their_session() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    raw_lines(&tp, &[json!({"type": "future-kind"}).to_string()]);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_label\\_%' ESCAPE '\\'"), 1);
    // the consumed turn's live identity mark protects the session; once it is gone the prune takes the session and its label records
    lab.sql("UPDATE session SET last_seen_ms=0");
    let (w, loaded) = (policy::wall_ms(), settings::load(&lab.home(), &|_| None));
    policy::prune_sessions(&mut lab.core.conn(), &loaded, w, true, None).unwrap();
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE session_id='A'"), 1, "a live mark protects it");
    lab.sql("DELETE FROM turn_mark");
    policy::prune_sessions(&mut lab.core.conn(), &loaded, w, true, None).unwrap();
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE session_id='A'"), 0);
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_label\\_%' ESCAPE '\\'"), 0, "the record of a pruned session is gone");
}

// ---- F7: the snapshot matrix with its backend effects, held events and the shrink ----

#[test]
fn a_snapshot_lost_at_the_dispatch_or_during_the_call_is_no_call_or_one_stale_row_with_each_backend_effect_exactly_once() {
    let steps: [Named; 4] = [("answer", || None), ("setup", || Some(Step::Setup("no key"))), ("limit", || Some(Step::Limit(None))), ("transient", || Some(Step::Other))];
    for how in ["drop", "version"] {
        let sql = if how == "drop" { "DELETE FROM turn" } else { "UPDATE turn SET version=version+1" };
        // before the dispatch: no call, nothing recorded
        let (lab, _tp, t) = bound_lab();
        let weak = Arc::downgrade(&lab.core);
        lab.core.summarizer.set_test_prepare(Arc::new(move || {
            weak.upgrade().unwrap().conn().execute(sql, []).unwrap();
        }));
        lab.check(t + 20 * MIN);
        assert!(lab.fake.inputs().is_empty() && lab.outcomes().is_empty(), "{how}: dispatch");
        for (name, step) in &steps {
            let (lab, _tp, t) = bound_lab();
            let tag = format!("{how}, {name}");
            if let Some(s) = step() {
                lab.fake.push(s);
            }
            let weak = Arc::downgrade(&lab.core);
            lab.tap(move || {
                weak.upgrade().unwrap().conn().execute(sql, []).unwrap();
            });
            lab.check(t + 20 * MIN);
            assert_eq!(lab.fake.inputs().len(), 1, "{tag}");
            assert_eq!(lab.outcomes(), ["stale"], "{tag}");
            assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1, "{tag}: the cap sees the call once");
            assert_eq!(lab.edits(), 0, "{tag}");
            let stop = lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary_stop_cause_%'");
            let pause = lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary_limit_until_%'");
            assert_eq!((stop, pause), (i64::from(*name == "setup"), i64::from(*name == "limit")), "{tag}: the backend's stop or pause is recorded once");
            assert_eq!(lab.col("A", "fails").as_deref(), Some("0"), "{tag}: the stale reply changes nothing of the session");
        }
    }
}

/// The event of the first, transiently failed call of the held lab's session, and that session's project.
#[test]
fn a_shrink_whose_reset_does_not_land_moves_nothing_and_the_next_look_restarts_the_position_once() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    append(&tp, &[cu("OLD-ONE"), cu("OLD-TWO")]);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.sql("UPDATE session SET handoff=1");
    let len = std::fs::metadata(&tp).unwrap().len();
    lab.sql(&format!("UPDATE session SET summary_offset={}", len + 500));
    // a hook lands between the read of the row and the guarded reset: the reset finds the row moved and changes nothing
    let (weak, once) = (Arc::downgrade(&lab.core), std::sync::atomic::AtomicBool::new(false));
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what == "rebase" && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            weak.upgrade().unwrap().conn().execute("UPDATE session SET hook_seq=hook_seq+1 WHERE session_id='A'", []).unwrap();
        }
    }));
    lab.check(t + 20 * MIN);
    assert!(lab.fake.inputs().is_empty(), "the look that lost its reset calls nothing");
    assert_eq!(lab.col("A", "summary_offset"), Some((len + 500).to_string()), "the position did not move");
    lab.check(t + 21 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "the next look rebased and called");
    assert_eq!(lab.col("A", "summary_offset"), Some(len.to_string()));
}

/// A named way a call ends.
type Named = (&'static str, fn() -> Option<Step>);

// ---- item 14 ----

#[test]
fn the_candidate_filter_uses_the_callers_clock_and_a_flagged_legacy_row_is_kept_until_d3_or_an_exclusion_cancels_it() {
    // a live identity mark by the supplied clock protects its session, an expired one does not, whatever the machine's own clock says
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.sql("UPDATE session SET last_seen_ms=0, pending_ms=NULL");
    let offered = |w: i64| policy::stale_sessions(&lab.core.conn(), w).unwrap().iter().any(|i| i.1 == "A");
    let far_future = t + 10 * 365 * 24 * 60 * MIN;
    lab.sql(&format!("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('claude', 'A', 'r1', {})", t + 24 * 60 * MIN));
    assert!(!offered(t), "live at the caller's clock");
    assert!(offered(far_future), "expired at the caller's clock though live at the machine's");
    lab.sql(&format!("UPDATE turn_mark SET expires_ms={}", t - 24 * 60 * MIN));
    assert!(offered(t), "expired at the caller's clock");
    assert!(!offered(t - 48 * 60 * MIN), "live at an earlier caller's clock though expired at the machine's");
    // a flagged row nobody examined yet is kept, whatever its age
    let (lab, _tp, t) = legacy_lab("pending_ms=NULL");
    lab.sql("UPDATE session SET last_seen_ms=0");
    let (w, loaded) = (policy::wall_ms(), settings::load(&lab.home(), &|_| None));
    assert!(policy::stale_sessions(&lab.core.conn(), w).unwrap().iter().all(|i| i.1 != "A"));
    policy::prune_sessions(&mut lab.core.conn(), &loaded, w, true, None).unwrap();
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE session_id='A'"), 1, "kept until D3 or an exclusion");
    // an exclusion clears the flag without D3 and without a call
    exclusion::turn_off(&lab.core, "claude", "A").unwrap();
    assert_eq!(lab.col("A", "legacy").as_deref(), Some("0"));
    lab.check(t + 20 * MIN);
    assert_eq!((skipped_legacy(&lab), lab.fake.inputs().len()), (0, 0));
}

#[test]
fn labels_are_recorded_only_with_a_completed_guarded_scan_of_a_session_still_eligible() {
    // an unknown record, then an excluding lineage record: nothing is stored or logged
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    exclusion::turn_off(&lab.core, "claude", "PAYLOAD-excluded").unwrap();
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    raw_lines(&tp, &[json!({"type": "future-kind"}).to_string(), derived("A", &["PAYLOAD-excluded"]).to_string()]);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap() && lab.fake.inputs().is_empty());
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_label\\_%' ESCAPE '\\'"), 0, "no residual label key");
    assert!(format_unknown_lines(&lab).is_empty(), "no line after the cancellation");
    // a scan over two looks and a restart between them: the label of the first window is stored and logged once, at the completion
    let (mut lab, tp, t, _) = scan_lab();
    let early = [json!({"type": "future-kind"}).to_string()];
    let big = std::fs::read(&tp).unwrap();
    let mut with_unknown = early[0].clone().into_bytes();
    with_unknown.push(b'\n');
    with_unknown.extend_from_slice(&big);
    std::fs::write(&tp, with_unknown).unwrap();
    lab.check(t + 20 * MIN);
    assert!(lab.fake.inputs().is_empty() && format_unknown_lines(&lab).is_empty(), "the first look stores nothing");
    lab.reopen();
    lab.check(t + 21 * MIN);
    lab.check(t + 22 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    assert_eq!(format_unknown_lines(&lab).len(), 1, "stored and logged once at the completion");
}

// ---- P2 fix 2 (round 2 review) ----

use common::harness::Fake as Proc;

/// A session with no stored path whose real open prompt was followed by a Stop that carries no identity: the row stays open while the
/// session says it has no open turn and nothing pending. With `pid`, a live host process is registered with the prompt.
fn p2f2_open(pid: bool) -> (Lab, Option<Proc>) {
    let lab = Lab::new(json!({}));
    let tp = lab.transcript("a");
    lab.start(Host::Claude, "A", &tp, lab.t);
    lab.sql("UPDATE session SET transcript_path=NULL, summary_offset=NULL");
    let proc = pid.then(Proc::start);
    let mut r = lab.req(Host::Claude, "prompt", "A", &tp);
    r.transcript_path = None;
    r.rid = rid(Host::Claude, "p1");
    r.prompt = Some("SYNTHETIC-OPEN-WORK".into());
    if let Some(p) = &proc {
        (r.host_pid, r.host_ctime) = (Some(p.pid()), Some(p.ctime()));
    }
    lab.core.hook_at(Host::Claude, &r, lab.t + 1000);
    r.event = "stop".into();
    r.prompt = None;
    r.rid = None;
    lab.core.hook_at(Host::Claude, &r, lab.t + 2000);
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE closed_ms IS NULL"), 1, "a genuine open row");
    assert_eq!(lab.col("A", "turn_open").as_deref(), Some("0"));
    assert_eq!(lab.col("A", "pending_ms"), None);
    lab.sql("UPDATE session SET last_seen_ms=0");
    (lab, proc)
}

#[test]
fn p2f2_a_real_open_turn_is_not_offered_to_the_prune_with_or_without_a_host_process() {
    for pid in [false, true] {
        let (lab, _p) = p2f2_open(pid);
        let offered = policy::stale_sessions(&lab.core.conn(), lab.t).unwrap();
        assert!(!offered.iter().any(|r| r.1 == "A"), "pid {pid}: an actual unsent open row protects the session");
    }
}

#[test]
fn p2f2_a_plain_prune_keeps_a_real_open_turn_with_or_without_a_host_process() {
    for pid in [false, true] {
        let (lab, _p) = p2f2_open(pid);
        let loaded = settings::load(&lab.home(), &|_| None);
        policy::prune_sessions(&mut lab.core.conn(), &loaded, lab.t, true, None).unwrap();
        assert_eq!((lab.n("SELECT count(*) FROM turn"), lab.n("SELECT count(*) FROM session")), (1, 1), "pid {pid}: prune must not cascade unsent open work");
    }
}

#[test]
fn p2f2_a_stale_idle_list_does_not_delete_a_real_open_turn_with_or_without_a_host_process() {
    for pid in [false, true] {
        let (lab, _p) = p2f2_open(pid);
        let loaded = settings::load(&lab.home(), &|_| None);
        let idle = vec![("claude".into(), "A".into(), lab.n("SELECT hook_seq FROM session"), None)];
        policy::prune_sessions(&mut lab.core.conn(), &loaded, lab.t, true, Some(&idle)).unwrap();
        assert_eq!((lab.n("SELECT count(*) FROM turn"), lab.n("SELECT count(*) FROM session")), (1, 1), "pid {pid}: a stale idle list must not cascade unsent open work");
    }
}

/// Session A with an excluded session known, one closed turn and a handoff mark (so the turn is due); `legacy`: the pending state of before 0022.
fn p2f2_source(legacy: bool) -> (Lab, PathBuf) {
    let lab = Lab::new(json!({}));
    let tp = lab.transcript("a");
    exclusion::turn_off(&lab.core, "claude", "SYNTHETIC-excluded").unwrap();
    lab.start(Host::Claude, "A", &tp, lab.t);
    if legacy {
        lab.sql("UPDATE session SET legacy=1, summary_offset=0, pending_ms=1000");
    } else {
        lab.turn(Host::Claude, "A", &tp, "p1", "SYNTHETIC-P", "SYNTHETIC-A", lab.t + 1000);
        lab.sql("UPDATE session SET handoff=1");
    }
    (lab, tp)
}

/// Runs `f` once at the named probe.
fn p2f2_at(lab: &Lab, probe: &'static str, f: impl Fn() + Send + Sync + 'static) {
    let once = std::sync::atomic::AtomicBool::new(false);
    lab.core.summarizer.set_test_probe(Arc::new(move |at: &str| {
        if at == probe && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            f();
        }
    }));
}

fn p2f2_excluded(lab: &Lab) -> bool {
    exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap()
}

#[test]
fn p2f2_the_unchanged_missing_and_unreadable_sources_keep_their_rules() {
    // positive controls: an unchanged source runs, a source that stays missing runs (an empty scan), an unreadable one with a position waits
    let (lab, _) = p2f2_source(false);
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits(), lab.rows("A")), (1, 1, 0));
    let (lab, tp) = p2f2_source(false);
    std::fs::remove_file(tp).unwrap();
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (1, 1));
    let (lab, tp) = p2f2_source(false);
    std::fs::remove_file(&tp).unwrap();
    std::fs::create_dir(tp).unwrap();
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.rows("A")), (0, 1));
}

#[test]
fn p2f2_a_missing_source_that_reappears_before_the_d3_commit_is_judged_again_and_the_next_look_excludes() {
    let (lab, tp) = p2f2_source(true);
    std::fs::remove_file(&tp).unwrap();
    p2f2_at(&lab, "legacy-commit", move || append(&tp, &[derived("A", &["SYNTHETIC-excluded"])]));
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.col("A", "legacy").as_deref(), Some("1"), "a missing-source judgment no longer holds");
    assert_eq!(skipped_legacy(&lab), 0);
    lab.check(lab.t + 21 * MIN);
    assert!(p2f2_excluded(&lab), "the next look judges the file that is there");
    assert_eq!((lab.col("A", "legacy").as_deref(), skipped_legacy(&lab), lab.fake.inputs().len()), (Some("0"), 0, 0));
}

#[test]
fn p2f2_a_missing_source_that_reappears_before_the_dispatch_gives_no_call_and_the_next_look_excludes() {
    let (lab, tp) = p2f2_source(false);
    std::fs::remove_file(&tp).unwrap();
    let once = std::sync::atomic::AtomicBool::new(false);
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        if !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            append(&tp, &[derived("A", &["SYNTHETIC-excluded"])]);
        }
    }));
    lab.check(lab.t + 20 * MIN);
    // judged anew in place: the excluding lineage that appeared is found, the session is excluded and nothing is sent or charged
    assert_eq!((lab.fake.inputs().len(), lab.outcomes().len(), p2f2_excluded(&lab)), (0, 0, true), "the empty-source judgment must still hold at dispatch");
    lab.check(lab.t + 21 * MIN);
    assert!(p2f2_excluded(&lab) && lab.fake.inputs().is_empty());
}

#[test]
fn p2f2_an_empty_source_that_gets_excluding_lineage_before_the_dispatch_gives_no_call_and_the_next_look_excludes() {
    let (lab, tp) = p2f2_source(false);
    let once = std::sync::atomic::AtomicBool::new(false);
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        if !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            append(&tp, &[derived("A", &["SYNTHETIC-excluded"])]);
        }
    }));
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes().len(), p2f2_excluded(&lab)), (0, 0, true));
    lab.check(lab.t + 21 * MIN);
    assert!(p2f2_excluded(&lab) && lab.fake.inputs().is_empty());
}

#[test]
fn p2f2_a_source_replaced_after_its_scan_moved_the_position_gives_no_call_takes_the_position_back_and_the_next_look_judges_the_new_bytes() {
    let (lab, tp) = p2f2_source(false);
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    let tp2 = tp.clone();
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        std::fs::write(&tp2, format!("{}\n", derived("A", &["SYNTHETIC-excluded"]))).unwrap();
    }));
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes().len(), p2f2_excluded(&lab)), (0, 0, true), "the scanned file changed before its judgment was used: judged anew, excluded");
    lab.check(lab.t + 21 * MIN);
    assert!(p2f2_excluded(&lab) && lab.fake.inputs().is_empty());
    // a replacement that cannot be judged now: no attempt, nothing charged, the position taken back, the turn kept; the next look judges the new bytes
    let (lab, tp) = p2f2_source(false);
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    let tp2 = tp.clone();
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        std::fs::remove_file(&tp2).unwrap();
        std::fs::create_dir(&tp2).unwrap();
    }));
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes().len(), lab.rows("A")), (0, 0, 1));
    assert_eq!(lab.col("A", "summary_offset").as_deref(), Some("0"), "a committed scan position never skips changed bytes");
    std::fs::remove_dir(&tp).unwrap();
    append(&tp, &[derived("A", &["SYNTHETIC-excluded"])]);
    lab.check(lab.t + 21 * MIN);
    assert!(p2f2_excluded(&lab) && lab.fake.inputs().is_empty());
}

#[test]
fn p2f2_an_append_after_the_judgment_is_judged_again_in_place_and_an_excluding_one_stops_the_call() {
    // an ordinary append: the call goes on
    let (lab, tp) = p2f2_source(false);
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    let tp2 = tp.clone();
    lab.core.summarizer.set_test_prepare(Arc::new(move || append(&tp2, &[cu("SYNTHETIC-NEW")])));
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.rows("A")), (1, vec!["written".to_string()], 0), "a normal append keeps the snapshot valid");
    assert_eq!(lab.col("A", "summary_offset"), Some(std::fs::metadata(&tp).unwrap().len().to_string()), "the new tail is judged too");
    // an appended excluding record: no call
    let (lab, tp) = p2f2_source(false);
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    lab.core.summarizer.set_test_prepare(Arc::new(move || append(&tp, &[derived("A", &["SYNTHETIC-excluded"])])));
    lab.check(lab.t + 20 * MIN);
    assert!(lab.fake.inputs().is_empty() && p2f2_excluded(&lab), "{:?}", lab.outcomes());
}

#[test]
fn p2f2_lineage_read_from_an_abandoned_binding_neither_excludes_nor_labels_the_current_session() {
    let (lab, tp) = p2f2_source(false);
    append(&tp, &[json!({"type": "future-kind"}), derived("A", &["SYNTHETIC-excluded"])]);
    let other = lab.transcript("b");
    let req = lab.req(Host::Claude, "session-start", "A", &other);
    let (core, t) = (Arc::downgrade(&lab.core), lab.t);
    p2f2_at(&lab, "skip-window", move || {
        core.upgrade().unwrap().hook_at(Host::Claude, &req, t + 2000);
    });
    lab.check(lab.t + 20 * MIN);
    assert!(!p2f2_excluded(&lab), "the old source no longer has authority over the new binding");
    assert_eq!(lab.rows("A"), 1, "its turn stays");
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_label\\_%' ESCAPE '\\'"), 0, "and no label of the abandoned scan is stored");
    assert!(format_unknown_lines(&lab).is_empty());
    // the current binding goes on by its own rules
    lab.check(lab.t + 21 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
}

#[test]
fn p2f2_the_lineage_of_a_valid_source_excludes_at_once_and_one_that_moved_or_cannot_be_read_waits_and_is_judged_again() {
    // valid: excluded at once, turns and handoff cancelled
    let (lab, tp) = p2f2_source(false);
    append(&tp, &[cu("SYNTHETIC-OLD"), derived("A", &["SYNTHETIC-excluded"])]);
    lab.check(lab.t + 20 * MIN);
    assert!(p2f2_excluded(&lab) && lab.fake.inputs().is_empty());
    assert_eq!(lab.rows("A"), 0, "an exclusion cancels the session's turns");
    // moved at the moment of the conclusion: nothing is recorded, the binding and the turn stay, the next look excludes
    for how in ["rewrite", "hook", "project"] {
        let (lab, tp) = p2f2_source(false);
        append(&tp, &[json!({"type": "future-kind"}), derived("A", &["SYNTHETIC-excluded"])]);
        let core = Arc::downgrade(&lab.core);
        let tp2 = tp.clone();
        p2f2_at(&lab, "skip-window", move || match how {
            "rewrite" => {
                let f = std::fs::OpenOptions::new().write(true).open(&tp2).unwrap();
                f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(7)).unwrap();
            }
            "hook" => drop(core.upgrade().unwrap().conn().execute("UPDATE session SET hook_seq=hook_seq+1 WHERE session_id='A'", []).unwrap()),
            _ => drop(core.upgrade().unwrap().conn().execute("UPDATE session SET project_id='another-project' WHERE session_id='A'", []).unwrap()),
        });
        lab.check(lab.t + 20 * MIN);
        assert!(!p2f2_excluded(&lab) && lab.fake.inputs().is_empty(), "{how}: no conclusion from a judgment that no longer stands");
        assert_eq!(lab.rows("A"), 1, "{how}: the turn stays");
        assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_label\\_%' ESCAPE '\\'"), 0, "{how}: no label");
        lab.check(lab.t + 21 * MIN);
        assert!(p2f2_excluded(&lab), "{how}: the next look judges again and excludes");
    }
    // a marker that cannot be looked at: nothing is concluded, the binding and the turn stay; once it reads, the session is excluded
    let (lab, tp) = p2f2_source(false);
    let marker = exclusion::marker_path(&lab.home(), Host::Claude, "SYNTHETIC-unsure");
    std::fs::create_dir_all(&marker).unwrap();
    append(&tp, &[json!({"type": "future-kind"}), derived("A", &["SYNTHETIC-unsure"])]);
    lab.check(lab.t + 20 * MIN);
    assert!(!p2f2_excluded(&lab) && lab.fake.inputs().is_empty() && lab.rows("A") == 1);
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_label\\_%' ESCAPE '\\'"), 0);
    std::fs::remove_dir(&marker).unwrap();
    std::fs::write(&marker, "").unwrap();
    lab.check(lab.t + 21 * MIN);
    assert!(p2f2_excluded(&lab), "the marker reads now");
}

#[test]
fn p2f2_a_null_position_does_not_make_an_existing_unreadable_source_a_missing_one() {
    let (lab, tp) = p2f2_source(false);
    lab.sql("UPDATE session SET summary_offset=NULL");
    std::fs::remove_file(&tp).unwrap();
    std::fs::create_dir(&tp).unwrap();
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.rows("A")), (0, 1), "an existing unreadable source waits with a NULL cursor");
    assert_eq!(lab.col("A", "summary_offset"), None, "and moves nothing");
    // it becomes readable: the look goes on, judges the file and completes
    std::fs::remove_dir(&tp).unwrap();
    append(&tp, &[cu("SYNTHETIC-NEW")]);
    lab.check(lab.t + 21 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.rows("A")), (1, vec!["written".to_string()], 0));
    assert_eq!(lab.col("A", "summary_offset"), Some(std::fs::metadata(&tp).unwrap().len().to_string()), "the position is established by the scan");
}

#[test]
fn p2f2_a_readable_source_with_no_established_position_is_judged_from_its_start() {
    let (lab, tp) = p2f2_source(false);
    append(&tp, &[cu("SYNTHETIC-OLD"), derived("A", &["SYNTHETIC-excluded"])]);
    lab.sql("UPDATE session SET summary_offset=NULL");
    lab.check(lab.t + 20 * MIN);
    assert!(p2f2_excluded(&lab) && lab.fake.inputs().is_empty(), "required lineage is not bypassed by an unknown position");
    let (lab, tp) = p2f2_source(false);
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    lab.sql("UPDATE session SET summary_offset=NULL");
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    assert_eq!(lab.col("A", "summary_offset"), Some(std::fs::metadata(&tp).unwrap().len().to_string()));
}

#[test]
fn p2f2_each_real_complete_blank_line_is_malformed_and_a_trailing_lf_or_an_incomplete_tail_is_not() {
    let blank = |bytes: &[u8]| {
        let lab = Lab::new(json!({}));
        let tp = lab.transcript("a");
        lab.start(Host::Claude, "A", &tp, lab.t);
        lab.turn(Host::Claude, "A", &tp, "p1", "SYNTHETIC-P", "SYNTHETIC-A", lab.t + 1000);
        std::fs::write(&tp, bytes).unwrap();
        lab.sql("UPDATE session SET handoff=1");
        lab.check(lab.t + 20 * MIN);
        let cursor = lab.col("A", "summary_offset");
        let lines = format_unknown_lines(&lab);
        (cursor, lines, lab.fake.inputs().len())
    };
    let (cursor, lines, calls) = blank(b"\n");
    assert_eq!((cursor.as_deref(), lines.len(), calls), (Some("1"), 1, 1), "{lines:?}");
    assert!(lines[0].contains("kind malformed"), "{lines:?}");
    // repetitions: every blank line is consumed, the label is logged once for the session
    let (cursor, lines, _) = blank(b"\n\n\n");
    assert_eq!((cursor.as_deref(), lines.len()), (Some("3"), 1), "{lines:?}");
    // a blank line between records
    let one = cu("SYNTHETIC-X").to_string();
    let (cursor, lines, _) = blank(format!("{one}\n\n{one}\n").as_bytes());
    assert_eq!((cursor, lines.len()), (Some((one.len() * 2 + 3).to_string()), 1), "{lines:?}");
    // a normal trailing LF makes no second, empty record
    let (cursor, lines, _) = blank(format!("{one}\n").as_bytes());
    assert_eq!((cursor, lines.len()), (Some((one.len() + 1).to_string()), 0), "{lines:?}");
    // an incomplete tail is not consumed and an empty one is not a record
    let (cursor, lines, _) = blank(format!("{one}\n{{\"type\"").as_bytes());
    assert_eq!((cursor, lines.len()), (Some((one.len() + 1).to_string()), 0), "{lines:?}");
}

// ---- P2 fix 2 (R2-5): an invalidation between the attempts of one call or before a retried unit ----

/// One way of invalidating session A's call, as a closure that a backend call or the backend's preparation runs.
fn p2f2_invalidation(lab: &Lab, tp: &Path, how: &'static str) -> Arc<dyn Fn() + Send + Sync> {
    let (core, repo, home, tp, other) = (Arc::downgrade(&lab.core), lab.repo.clone(), lab.home(), tp.to_path_buf(), lab.transcript("other"));
    let t = lab.t;
    Arc::new(move || {
        let core = core.upgrade().unwrap();
        match how {
            // the late Stop of the same identity replaces the answer: a new version of the row
            "stop" => {
                let r = HookRequest {
                    host: "claude".into(),
                    event: "stop".into(),
                    session_id: "A".into(),
                    cwd: repo.to_string_lossy().into_owned(),
                    claude_project_dir: Some(repo.to_string_lossy().into_owned()),
                    transcript_path: Some(tp.to_string_lossy().into_owned()),
                    rid: rid(Host::Claude, "p1"),
                    answer: Some("SYNTHETIC-LATE-ANSWER".into()),
                    ..Default::default()
                };
                core.hook_at(Host::Claude, &r, t + 5000);
                summarizer::turn::attribute(&core).unwrap();
            }
            "drop" => drop(core.conn().execute("DELETE FROM turn", []).unwrap()),
            "exclusion" => exclusion::turn_off(&core, "claude", "A").unwrap(),
            _ => break_binding(&core, &home, &other, how),
        }
    })
}

const P2F2_HOWS: [&str; 7] = ["stop", "drop", "exclusion", "path", "project", "worktree", "legacy"];

/// What the turns of session A look like after an invalidation by `how` (rows, malformed rows).
fn p2f2_turns_after(how: &str) -> (i64, i64) {
    match how {
        "drop" | "exclusion" => (0, 0),
        _ => (1, 0),
    }
}

fn p2f2_bound(extra: Value) -> (Lab, PathBuf, i64) {
    let lab = Lab::new(extra);
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.sql("UPDATE session SET handoff=1");
    (lab, tp, t)
}

fn p2f2_breaker(lab: &Lab) -> Option<Value> {
    lab.core.conn().query_row("SELECT v FROM meta WHERE k='summary_breaker_anthropic'", [], |r| r.get::<_, String>(0)).ok().map(|s| serde_json::from_str(&s).unwrap())
}

#[test]
fn p2f2_an_invalidation_before_the_fallback_attempt_ends_the_call_with_one_stale_row_and_no_second_attempt() {
    type Reached = (&'static str, fn() -> Step);
    let steps: [Reached; 2] = [("setup", || Step::Setup("no key")), ("limit", || Step::Limit(None))];
    for (name, step) in steps {
        for how in P2F2_HOWS {
            let (lab, tp, t) = p2f2_bound(json!({"backends": ["anthropic", "openai"], "cross_vendor": true}));
            lab.fake.push(step());
            let inv = p2f2_invalidation(&lab, &tp, how);
            lab.tap(move || inv());
            lab.check(t + 20 * MIN);
            let tag = format!("{name}, {how}");
            assert_eq!(lab.fake.inputs().len(), 1, "{tag}: no second attempt");
            assert_eq!(lab.outcomes(), ["stale"], "{tag}: the reached attempt is one stale row");
            assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1, "{tag}: the cap sees the call once");
            assert_eq!(lab.edits(), 0, "{tag}");
            let stop = lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary_stop_cause_%'");
            let pause = lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary_limit_until_%'");
            assert_eq!((stop, pause), (i64::from(name == "setup"), i64::from(name == "limit")), "{tag}: the first backend's stop or pause is recorded once");
            assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM turn WHERE malformed=1")), p2f2_turns_after(how), "{tag}: the turns are as the invalidation left them");
            assert_eq!(lab.col("A", "fails").as_deref(), Some("0"), "{tag}");
        }
    }
}

#[test]
fn p2f2_an_invalidation_before_the_language_correction_ends_the_call_with_one_stale_row_and_no_correction() {
    // control: the correction is made and written when nothing changed
    let (lab, _tp, t) = p2f2_bound(json!({}));
    lab.fake.push(fake::checkpoint("\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}"));
    lab.fake.push(fake::checkpoint("an english goal"));
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.edits()), (2, vec!["language".to_string(), "written".to_string()], 1));
    for how in P2F2_HOWS {
        let (lab, tp, t) = p2f2_bound(json!({}));
        lab.fake.push(fake::checkpoint("\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}"));
        let inv = p2f2_invalidation(&lab, &tp, how);
        lab.tap(move || inv());
        lab.check(t + 20 * MIN);
        assert_eq!(lab.fake.inputs().len(), 1, "{how}: no correction call");
        assert_eq!(lab.outcomes(), ["stale"], "{how}: one stale row for the reached reply");
        assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1, "{how}");
        assert_eq!(lab.edits(), 0, "{how}");
        assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM turn WHERE malformed=1")), p2f2_turns_after(how), "{how}");
    }
}

#[test]
fn p2f2_an_invalidation_before_the_retry_of_a_malformed_unit_is_no_call_and_changes_nothing_charged() {
    for how in P2F2_HOWS {
        let (lab, tp, t) = p2f2_bound(json!({}));
        lab.fake.push(Step::BadSchema);
        lab.check(t + 20 * MIN);
        assert_eq!((lab.outcomes(), lab.n("SELECT count(*) FROM turn WHERE malformed=1 AND retry_unit IS NOT NULL")), (vec!["malformed".to_string()], 1), "{how}: the unit exists");
        let charged = lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL");
        lab.sql("UPDATE session SET handoff=1");
        lab.core.summarizer.set_test_prepare(p2f2_invalidation(&lab, &tp, how));
        lab.check(t + 40 * MIN);
        assert_eq!(lab.fake.inputs().len(), 1, "{how}: the retry is no call");
        assert_eq!(lab.outcomes(), ["malformed"], "{how}: no row of an attempt that was not made");
        assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), charged, "{how}: nothing charged");
        let unit = lab.n("SELECT count(*) FROM turn WHERE malformed=1 AND retry_unit IS NOT NULL");
        match how {
            "drop" | "exclusion" => assert_eq!((lab.rows("A"), unit), (0, 0), "{how}"),
            // a changed answer is a changed input: its unit ends and its rows count from zero
            "stop" => assert_eq!((lab.rows("A"), unit), (1, 0), "{how}"),
            _ => assert_eq!((lab.rows("A"), unit), (1, 1), "{how}: the unit is kept"),
        }
        assert_eq!(lab.col("A", "fails").as_deref(), Some("0"), "{how}");
    }
}

#[test]
fn p2f2_a_stale_transient_counts_for_the_breaker_once_and_an_invalidation_before_the_dispatch_not_at_all() {
    for how in P2F2_HOWS {
        let (lab, tp, t) = p2f2_bound(json!({}));
        // two reached failures before: the stale one is the third, which opens the circuit for the fixed 15 minutes
        lab.sql("INSERT INTO meta(k, v) VALUES ('summary_breaker_anthropic', '{\"streak\": 2, \"until\": 0, \"reason\": \"\"}')");
        lab.fake.push(Step::Other);
        let inv = p2f2_invalidation(&lab, &tp, how);
        lab.tap(move || inv());
        lab.check(t + 20 * MIN);
        assert_eq!((lab.fake.inputs().len(), lab.outcomes()), (1, vec!["stale".to_string()]), "{how}");
        let b = p2f2_breaker(&lab).unwrap_or_else(|| panic!("{how}: the reached failure counts"));
        assert_eq!((b["streak"].as_i64(), b.get("stage").is_some(), b["until"].as_i64()), (Some(3), false, Some(t + 20 * MIN + 15 * MIN)), "{how}: once, at the deadline of the fixed 15 minutes: {b}");
        assert_eq!(lab.col("A", "fails").as_deref(), Some("0"), "{how}: the session's own failure count is not touched by a stale reply");
        // before the dispatch: no attempt, no breaker
        let (lab, tp, t) = p2f2_bound(json!({}));
        lab.core.summarizer.set_test_prepare(p2f2_invalidation(&lab, &tp, how));
        lab.check(t + 20 * MIN);
        assert_eq!((lab.fake.inputs().len(), lab.outcomes().len()), (0, 0), "{how}");
        assert!(p2f2_breaker(&lab).is_none(), "{how}: no reached call, no breaker entry");
    }
}

#[test]
fn p2f2_a_reached_non_head_attempt_opens_the_vendor_episode_once_even_when_its_result_is_stale_and_a_pre_dispatch_invalidation_opens_none() {
    for stale in [false, true] {
        let (lab, tp, t) = p2f2_bound(json!({"backends": ["anthropic", "openai"], "cross_vendor": true}));
        lab.fake.push(Step::Limit(None));
        let inv = p2f2_invalidation(&lab, &tp, "drop");
        // the first (head) attempt is valid; the second, on another vendor, is the one the invalidation meets
        let (core, once) = (Arc::downgrade(&lab.core), std::sync::atomic::AtomicUsize::new(0));
        let f: Option<Box<dyn FnOnce() + Send>> = Some(Box::new(move || if stale { inv() }));
        let b: Arc<dyn Backend> = Arc::new(Counting { inner: lab.fake.clone(), at: 2, n: once, f: Mutex::new(f) });
        let _ = core;
        lab.core.summarizer.set_test_backend("openai", b);
        lab.check(t + 20 * MIN);
        let rows = lab.outcomes();
        assert_eq!(lab.fake.inputs().len(), 2, "stale {stale}: the head's limit, then the fallback attempt");
        assert_eq!(rows.len(), 2, "stale {stale}: {rows:?}");
        assert_eq!(rows[1], if stale { "stale" } else { "written" }, "stale {stale}: {rows:?}");
        assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k='summary_vendor_open'"), 1, "stale {stale}: the episode opens once");
        assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k='summary_vendor_backend' AND v='openai'"), 1, "stale {stale}");
    }
    // an invalidation before the dispatch: nothing is reached, no episode
    let (lab, tp, t) = p2f2_bound(json!({"backends": ["anthropic", "openai"], "cross_vendor": true}));
    lab.core.summarizer.set_test_prepare(p2f2_invalidation(&lab, &tp, "drop"));
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary_vendor_%'")), (0, 0));
}

/// A backend that runs `f` once, when its `at`th call (counted over all backends that use the same counter) arrives, then answers from the fake.
struct Counting {
    inner: Arc<Fake>,
    at: usize,
    n: std::sync::atomic::AtomicUsize,
    f: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Backend for Counting {
    fn call(&self, req: &Request) -> Reply {
        // the head's own call is not counted here: this backend is the second vendor
        let k = self.n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 2;
        if k == self.at && let Some(f) = self.f.lock().unwrap().take() {
            f();
        }
        Doc(self.inner.clone()).call(req)
    }
}

#[test]
fn p2f2_a_source_that_changed_between_the_attempts_ends_the_call_without_the_next_attempt() {
    // fallback: the first attempt is a setup stop that was recorded, the source gets excluding lineage before the second backend is tried
    let (lab, tp, t) = p2f2_bound(json!({"backends": ["anthropic", "openai"], "cross_vendor": true}));
    lab.fake.push(Step::Setup("no key"));
    lab.tap(move || append(&tp, &[derived("A", &["SYNTHETIC-excluded"])]));
    exclusion::turn_off(&lab.core, "claude", "SYNTHETIC-excluded").unwrap();
    lab.check(t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "no attempt on the second backend");
    // the source changed while the call was out: its result is voided (one stale row), the backend's own stop is recorded once
    assert_eq!(lab.outcomes(), ["stale"]);
    assert!(p2f2_excluded(&lab), "the changed source was judged anew in place");
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary_stop_cause_%'"), 1);
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1);
    // language correction: the reached reply is one stale row, no correction call, nothing written
    let (lab, tp, t) = p2f2_bound(json!({}));
    exclusion::turn_off(&lab.core, "claude", "SYNTHETIC-excluded").unwrap();
    lab.fake.push(fake::checkpoint("\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}"));
    lab.tap(move || append(&tp, &[derived("A", &["SYNTHETIC-excluded"])]));
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.edits()), (1, vec!["stale".to_string()], 0));
    assert!(p2f2_excluded(&lab));
    // an ordinary append at the same boundary: judged anew and the correction goes on
    let (lab, tp, t) = p2f2_bound(json!({}));
    lab.fake.push(fake::checkpoint("\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}"));
    lab.fake.push(fake::checkpoint("an english goal"));
    lab.tap(move || append(&tp, &[cu("SYNTHETIC-NEW")]));
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.edits()), (2, vec!["language".to_string(), "written".to_string()], 1));
}

#[test]
fn p2f2_a_shrink_whose_save_fails_in_the_database_rolls_back_whole_and_the_next_look_after_the_fault_restarts_the_position_once() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    append(&tp, &[cu("OLD-ONE"), cu("OLD-TWO")]);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.sql("UPDATE session SET handoff=1");
    let len = std::fs::metadata(&tp).unwrap().len();
    lab.sql(&format!("UPDATE session SET summary_offset={}", len + 500));
    lab.sql("INSERT INTO meta(k, v) VALUES ('summary_open_claude_A', '{}')");
    // the reset's own statement lands, then the next one of the same transaction fails: everything is undone
    lab.sql("CREATE TEMP TRIGGER fail_reset BEFORE DELETE ON meta WHEN OLD.k = 'summary_open_claude_A' BEGIN SELECT RAISE(ABORT, 'disk trouble'); END");
    lab.check(t + 20 * MIN);
    assert!(lab.fake.inputs().is_empty(), "no call while the shrink is not saved");
    assert_eq!(lab.col("A", "summary_offset"), Some((len + 500).to_string()), "the position did not move: the save rolled back");
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k='summary_open_claude_A'"), 1, "nor did the open-input record");
    assert_eq!((lab.rows("A"), lab.outcomes().len()), (1, 0));
    assert!(!lab.log_text().contains("source was shorter") && !lab.log_text().contains("position restarted"), "no loss is logged for a save that did not land");
    // the fault goes: the next look restarts the position once and calls
    lab.sql("DROP TRIGGER fail_reset");
    lab.check(t + 21 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "recovered");
    assert_eq!(lab.col("A", "summary_offset"), Some(len.to_string()));
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k='summary_open_claude_A'"), 0);
    lab.check(t + 22 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "once");
}

// ---- P2 fix 2 (item 7): the apply-time gate on a changed source, and a stale binding before the source is read ----

#[test]
fn p2f2_a_source_that_changes_while_a_successful_call_is_out_is_judged_before_the_result_is_applied() {
    // an excluding append: the reached reply is one stale row, no memory, the session excluded, no second call
    let (lab, tp, t) = p2f2_bound(json!({}));
    exclusion::turn_off(&lab.core, "claude", "SYNTHETIC-excluded").unwrap();
    lab.fake.push(fake::checkpoint("an english goal"));
    let tp2 = tp.clone();
    lab.tap(move || append(&tp2, &[derived("A", &["SYNTHETIC-excluded"])]));
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes()), (1, vec!["stale".to_string()]));
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1, "the call is counted once");
    assert_eq!((lab.n("SELECT count(*) FROM handoff"), lab.n("SELECT count(*) FROM decision_flag")), (0, 0), "no memory of it");
    assert!(p2f2_excluded(&lab) && lab.rows("A") == 0);
    // an uncertain marker in the append: nothing is applied, nothing is concluded, the turn stays, the position is where the next look judges it
    let (lab, tp, t) = p2f2_bound(json!({}));
    let marker = exclusion::marker_path(&lab.home(), Host::Claude, "SYNTHETIC-unsure");
    std::fs::create_dir_all(&marker).unwrap();
    lab.fake.push(fake::checkpoint("an english goal"));
    let tp2 = tp.clone();
    lab.tap(move || append(&tp2, &[derived("A", &["SYNTHETIC-unsure"])]));
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.edits()), (1, vec!["stale".to_string()], 0));
    assert!(!p2f2_excluded(&lab) && lab.rows("A") == 1);
    std::fs::remove_dir(&marker).unwrap();
    std::fs::write(&marker, "").unwrap();
    lab.check(t + 21 * MIN);
    assert!(p2f2_excluded(&lab) && lab.fake.inputs().len() == 1, "the marker reads now: excluded, no second call");
    // an ordinary append: applied normally, the new tail judged too
    let (lab, tp, t) = p2f2_bound(json!({}));
    lab.fake.push(fake::checkpoint("an english goal"));
    let tp2 = tp.clone();
    lab.tap(move || append(&tp2, &[cu("SYNTHETIC-NEW")]));
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.edits(), lab.rows("A")), (1, vec!["written".to_string()], 1, 0));
    assert_eq!(lab.col("A", "summary_offset"), Some(std::fs::metadata(&tp).unwrap().len().to_string()));
}

#[test]
fn p2f2_an_excluded_or_abandoned_session_is_neither_read_nor_has_its_position_rewound_by_an_old_judgment() {
    for how in ["exclusion", "legacy", "path", "project", "drop", "stop"] {
        let (lab, tp, t) = p2f2_bound(json!({}));
        append(&tp, &[cu("SYNTHETIC-OLD")]);
        let (inv, tp2) = (p2f2_invalidation(&lab, &tp, how), tp.clone());
        // the binding is lost first, then the judged file changes: the old judgment has no authority over the cursor
        lab.core.summarizer.set_test_prepare(Arc::new(move || {
            inv();
            std::fs::write(&tp2, format!("{}\n", derived("A", &["SYNTHETIC-excluded"]))).unwrap();
        }));
        lab.check(t + 20 * MIN);
        assert!(lab.fake.inputs().is_empty(), "{how}");
        let moved = lab.core.conn().query_row("SELECT summary_offset FROM session WHERE session_id='A'", [], |r| r.get::<_, Option<i64>>(0)).unwrap();
        let scan_end = i64::try_from(cu("SYNTHETIC-OLD").to_string().len() + 1).unwrap();
        match how {
            // the scan's own position stays; a stop or a drop does not touch the binding: the changed bytes are judged anew
            "exclusion" | "legacy" | "project" => assert_eq!(moved, Some(scan_end), "{how}: not rewound by the old judgment"),
            _ => {}
        }
        assert!(!lab.log_text().contains("kind malformed"), "{how}");
    }
}

// ---- P2 fix 3: the source judgment after a change, the generation of a scan, the own gate and the ledger of a reached call ----

fn p2f3_source() -> (Lab, PathBuf) {
    let lab = Lab::new(json!({}));
    let tp = lab.transcript("a");
    exclusion::turn_off(&lab.core, "claude", "SYNTHETIC-excluded").unwrap();
    lab.start(Host::Claude, "A", &tp, lab.t);
    lab.turn(Host::Claude, "A", &tp, "p1", "SYNTHETIC-P", "SYNTHETIC-A", lab.t + 1000);
    lab.sql("UPDATE session SET handoff=1");
    (lab, tp)
}

#[test]
fn p2f3_an_uncertain_own_gate_permits_no_permanent_lineage_exclusion() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[derived("A", &["SYNTHETIC-excluded"])]);
    let own = exclusion::marker_path(&lab.home(), Host::Claude, "A");
    let own_after = own.clone();
    let once = std::sync::atomic::AtomicBool::new(false);
    lab.core.summarizer.set_test_probe(Arc::new(move |at| {
        if at == "skip-window" && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            std::fs::create_dir_all(&own).unwrap();
        }
    }));
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (0, 0));
    let marked = exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap();
    assert_eq!((marked, lab.rows("A")), (false, 1), "an uncertain own gate permits no permanent conclusion and preserves unsent rows");
    std::fs::remove_dir(&own_after).unwrap();
    lab.check(lab.t + 21 * MIN);
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "the valid source may exclude once the gate is normal");
}

fn p2f3_correction_scan_fault(correct: bool) -> Lab {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    lab.fake.push(fake::checkpoint(if correct { "\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}" } else { "an english goal" }));
    let weak = Arc::downgrade(&lab.core);
    lab.tap(move || {
        append(&tp, &[cu("SYNTHETIC-APPEND")]);
        weak.upgrade().unwrap().conn().execute_batch("CREATE TEMP TRIGGER r3_fail_rejudge BEFORE UPDATE OF summary_offset ON session BEGIN SELECT RAISE(ABORT, 'synthetic scan save fault'); END").unwrap();
    });
    lab.check(lab.t + 20 * MIN);
    lab
}

#[test]
fn p2f3_a_rejudgment_error_before_a_language_correction_keeps_the_reached_ledger() {
    let lab = p2f3_correction_scan_fault(true);
    assert_eq!((lab.fake.inputs().len(), lab.edits(), lab.rows("A")), (1, 0, 1));
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL AND outcome='stale'"), 1, "a reached attempt must survive a failed source judgment before correction");
}

#[test]
fn p2f3_a_rejudgment_error_without_a_correction_keeps_the_reached_ledger() {
    let lab = p2f3_correction_scan_fault(false);
    assert_eq!((lab.fake.inputs().len(), lab.edits(), lab.rows("A")), (1, 0, 1));
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL AND outcome='stale'"), 1);
}

#[test]
fn p2f3_an_abandoned_hook_generation_cannot_rewind_or_exclude_after_the_path_returns() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    let old_len = std::fs::metadata(&tp).unwrap().len() as usize;
    let other = lab.transcript("b");
    let mut away = lab.req(Host::Claude, "session-start", "A", &other);
    let mut back = lab.req(Host::Claude, "session-start", "A", &tp);
    away.source = Some("resume".into());
    back.source = Some("resume".into());
    let weak = Arc::downgrade(&lab.core);
    let t = lab.t;
    let once = std::sync::atomic::AtomicBool::new(false);
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        if once.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
        let marker = derived("A", &["SYNTHETIC-excluded"]).to_string();
        let mut replacement = marker.as_bytes().to_vec();
        replacement.resize(old_len - 1, b' ');
        replacement.push(b'\n');
        std::fs::write(&tp, replacement).unwrap();
        let core = weak.upgrade().unwrap();
        core.hook_at(Host::Claude, &away, t + 5000);
        core.hook_at(Host::Claude, &back, t + 6000);
        assert_eq!(core.conn().query_row("SELECT summary_offset FROM session WHERE session_id='A'", [], |r| r.get::<_, i64>(0)).unwrap(), old_len as i64, "the new binding starts after its existing history");
    }));
    lab.check(t + 20 * MIN);
    let marked = exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap();
    assert_eq!((marked, lab.col("A", "summary_offset")), (false, Some(old_len.to_string())), "an old generation cannot rewind the new binding and use its prior history to exclude it");
    assert_eq!(lab.fake.inputs().len(), 0, "the abandoned call is not dispatched");
}

#[test]
fn p2f3_a_replacement_before_the_dispatch_rejudges_an_excluding_old_prefix() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "the earlier range was genuinely scanned");
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    append(&tp, &[cu("SYNTHETIC-TAIL")]);
    let once = std::sync::atomic::AtomicBool::new(false);
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        if once.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
        let marker = derived("A", &["SYNTHETIC-excluded"]).to_string();
        // A replacement, larger than the old cursor: the excluding record is wholly in the already-scanned prefix.
        std::fs::remove_file(&tp).unwrap();
        std::fs::write(&tp, format!("{marker}\n{}\n", " ".repeat(1400))).unwrap();
    }));
    lab.check(lab.t + 40 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (1, 1), "the second call must wait for a judgment of the changed prefix");
    lab.check(lab.t + 41 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "a deferred judgment must keep the changed prefix for the next look");
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
}

#[test]
fn p2f3_an_ordinary_append_after_a_prompt_hook_keeps_an_earlier_snapshot_valid() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    let weak = Arc::downgrade(&lab.core);
    let mut prompt = lab.req(Host::Claude, "prompt", "A", &tp);
    prompt.rid = rid(Host::Claude, "p2");
    prompt.prompt = Some("SYNTHETIC-NEW-PROMPT".into());
    let t = lab.t;
    lab.tap(move || {
        let core = weak.upgrade().unwrap();
        core.hook_at(Host::Claude, &prompt, t + 5000);
        append(&tp, &[cu("SYNTHETIC-NEW-RECORD")]);
    });
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.edits(), lab.rows("A")), (1, vec!["written".to_string()], 1, 1));
    assert!(!exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
}

/// A session that was summarized once (so its position stands past 0), with a second closed turn and a tail waiting; `how` changes the file
/// in the backend's preparation of the second call: replaced (a new file) or rewritten in place, its old prefix now an excluding record.
fn p2f3_second_call(how: &'static str, armed: Option<Arc<std::sync::atomic::AtomicBool>>) -> (Lab, PathBuf) {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "the earlier range was genuinely scanned");
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    append(&tp, &[cu("SYNTHETIC-TAIL")]);
    let (once, tp2) = (std::sync::atomic::AtomicBool::new(false), tp.clone());
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        if once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if let Some(a) = &armed {
            a.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let marker = derived("A", &["SYNTHETIC-excluded"]).to_string();
        if how == "replace" {
            std::fs::remove_file(&tp2).unwrap();
        }
        std::fs::write(&tp2, format!("{marker}\n{}\n", " ".repeat(1400))).unwrap();
    }));
    (lab, tp)
}

#[test]
fn p2f3_an_in_place_rewrite_from_a_nonzero_start_rejudges_the_old_prefix_too() {
    let (lab, _tp) = p2f3_second_call("rewrite", None);
    lab.check(lab.t + 40 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (1, 1), "the second call must wait for a judgment of the changed prefix");
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "judged from the start of the rewritten file");
}

#[test]
fn p2f3_a_judgment_that_cannot_finish_keeps_the_changed_file_to_be_judged_from_its_start_at_the_next_look() {
    for how in ["replace", "rewrite"] {
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (lab, tp) = p2f3_second_call(how, Some(armed.clone()));
        // the file changes once more while the rejudgment reads it: nothing was judged, the call waits
        let tp2 = tp.clone();
        lab.core.summarizer.set_test_probe(Arc::new(move |at| {
            if at == "skip-window" && armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
                append(&tp2, &[cu("SYNTHETIC-MORE")]);
            }
        }));
        lab.check(lab.t + 40 * MIN);
        assert_eq!((lab.fake.inputs().len(), lab.edits()), (1, 1), "{how}: the deferred look makes no call");
        assert!(!exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "{how}: nothing was concluded from bytes that moved");
        assert_eq!(lab.col("A", "summary_offset").as_deref(), Some("0"), "{how}: the next look judges the changed file from its start");
        lab.check(lab.t + 41 * MIN);
        assert_eq!(lab.fake.inputs().len(), 1, "{how}");
        assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "{how}: the next look excludes");
    }
}

#[test]
fn p2f3_a_session_first_seen_inside_a_conversation_never_reads_its_inherited_history_after_a_replacement() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    exclusion::turn_off(&lab.core, "claude", "SYNTHETIC-excluded").unwrap();
    append(&tp, &[cu("SYNTHETIC-HISTORY")]);
    let mut start = lab.req(Host::Claude, "session-start", "A", &tp);
    start.source = Some("resume".into());
    lab.core.hook_at(Host::Claude, &start, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "SYNTHETIC-P", "SYNTHETIC-A", t + 1000);
    lab.sql("UPDATE session SET handoff=1");
    let len = std::fs::metadata(&tp).unwrap().len() as usize;
    let tp2 = tp.clone();
    let once = std::sync::atomic::AtomicBool::new(false);
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        if once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        // the inherited prefix of the replacement names an excluded session: it is history the session never read
        let marker = derived("A", &["SYNTHETIC-excluded"]).to_string();
        let mut body = marker.into_bytes();
        body.resize(len, b' ');
        body.extend_from_slice(b"\n");
        std::fs::remove_file(&tp2).unwrap();
        std::fs::write(&tp2, body).unwrap();
    }));
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (1, 1));
    assert!(!exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "the history before the start is not judged");
}

#[test]
fn p2f3_a_failed_recheck_after_a_reached_call_is_reported_once_with_a_fixed_message() {
    for correct in [true, false] {
        let lab = p2f3_correction_scan_fault(correct);
        let said = lab.log_text().matches("could not be judged again").count();
        assert_eq!(said, 1, "correction {correct}: one visible message, one accounting");
        assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1, "correction {correct}");
        assert!(!lab.log_text().contains("SYNTHETIC"), "no data in the message");
    }
}

#[test]
fn p2f3_a_database_error_in_the_gate_before_a_correction_keeps_the_reached_ledger_and_a_valid_stop_does_not() {
    // an availability record of an invalid type, put there while the first call is out: the gate's own query fails
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    lab.fake.push(fake::checkpoint("\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}"));
    let weak = Arc::downgrade(&lab.core);
    lab.tap(move || {
        weak.upgrade().unwrap().conn().execute("INSERT INTO meta(k, v) VALUES ('summary_stop_cause_anthropic', x'00')", []).unwrap();
    });
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits(), lab.rows("A")), (1, 0, 1), "no correction, nothing written, the turn stays");
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL AND outcome='stale'"), 1, "the reached attempt is one stale row");
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1, "accounted once");
    assert_eq!(lab.log_text().matches("could not be judged again").count(), 1);
    // a valid stop recorded meanwhile is the existing gate: no correction, and it is no failed judgment
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    lab.fake.push(fake::checkpoint("\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}"));
    let weak = Arc::downgrade(&lab.core);
    lab.tap(move || {
        weak.upgrade().unwrap().conn().execute("INSERT INTO meta(k, v) VALUES ('summary_stop_cause_anthropic', 'setup')", []).unwrap();
    });
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "no correction call");
    assert!(!lab.outcomes().contains(&"stale".to_string()) && !lab.log_text().contains("could not be judged again"));
}

// ---- P2 fix 4: a new generation and a rewritten prefix, the opt-out and a flagged legacy range, the call gates and D3 ----

fn p2f4_configure(lab: &Lab, sum: Value) {
    let path = lab.home().join("settings.json");
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap() + std::time::Duration::from_secs(1);
    std::fs::write(&path, json!({"summarizer": sum}).to_string()).unwrap();
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(modified.max(std::time::SystemTime::now() + std::time::Duration::from_secs(5))).unwrap();
    lab.core.summarizer.reload();
}

fn p2f4_enabled(lab: &Lab) {
    p2f4_configure(lab, json!({"backends": ["anthropic"]}));
}

fn p2f4_generation_change(rewrite: bool) -> Lab {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    append(&tp, &[cu("SYNTHETIC-TAIL")]);
    let weak = Arc::downgrade(&lab.core);
    let mut prompt = lab.req(Host::Claude, "prompt", "A", &tp);
    prompt.rid = rid(Host::Claude, "p3");
    prompt.prompt = Some("SYNTHETIC-NEW-PROMPT".into());
    let t = lab.t;
    let once = std::sync::atomic::AtomicBool::new(false);
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        if once.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
        weak.upgrade().unwrap().hook_at(Host::Claude, &prompt, t + 22 * MIN);
        if rewrite {
            let marker = derived("A", &["SYNTHETIC-excluded"]).to_string();
            // The same path is rewritten with a longer tail; the old prefix is not a proven append.
            std::fs::write(&tp, format!("{marker}\n{}\n", " ".repeat(1600))).unwrap();
        } else {
            append(&tp, &[cu("SYNTHETIC-APPEND")]);
        }
    }));
    lab.check(t + 40 * MIN);
    lab
}

#[test]
fn p2f4_a_new_prompt_generation_does_not_prove_a_rewritten_old_prefix() {
    let lab = p2f4_generation_change(true);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (1, 1), "a new prompt generation is no proof of the changed prefix");
    lab.check(lab.t + 41 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "a safe deferral preserves the unjudged range for the next look");
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
}

#[test]
fn p2f4_a_new_prompt_and_an_append_from_a_nonzero_cursor_remain_valid() {
    let lab = p2f4_generation_change(false);
    assert_eq!((lab.fake.inputs().len(), lab.edits(), lab.rows("A")), (2, 2, 1));
    assert!(!exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
}

fn p2f4_legacy_source() -> (Lab, PathBuf) {
    let (lab, tp) = p2f3_source();
    append(&tp, &[derived("A", &["SYNTHETIC-excluded"])]);
    lab.sql("UPDATE session SET legacy=1, summary_offset=0, summary_item=0, pending_ms=1000");
    (lab, tp)
}

fn p2f4_after_empty(mode: &str) -> (bool, usize, i64) {
    let (lab, tp) = p2f4_legacy_source();
    p2f4_configure(&lab, json!({"backends": []}));
    if mode == "stop" {
        lab.stop(Host::Claude, "A", &tp, "p1", None, lab.t + 3000);
    } else {
        lab.check(lab.t + 20 * MIN);
    }
    // a Stop under a pause deletes no held row; a look judges the flagged range, and the excluded session's rows go with it
    assert_eq!(lab.rows("A"), i64::from(mode == "stop"));
    p2f4_enabled(&lab);
    lab.check(lab.t + 21 * MIN);
    let legacy_done = lab.n("SELECT count(*) FROM summary_log WHERE outcome='skipped_legacy'");
    // A new captured turn after re-enabling must still meet the exclusion from the flagged range.
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 22 * MIN);
    lab.check(lab.t + 40 * MIN);
    let off = exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap();
    (off, lab.fake.inputs().len(), legacy_done)
}

#[test]
fn p2f4_empty_backend_cleanup_keeps_unjudged_legacy_lineage_for_reenable() {
    let (off, calls, completed) = p2f4_after_empty("check");
    assert_eq!((off, calls, completed), (true, 0, 0), "empty-backend cleanup cannot replace a lineage judgment by EOF");
}

#[test]
fn p2f4_stop_under_empty_backends_keeps_unjudged_legacy_lineage_for_reenable() {
    let (off, calls, completed) = p2f4_after_empty("stop");
    assert_eq!((off, calls, completed), (true, 0, 0), "a Stop under opt-out cannot replace a lineage judgment by EOF");
}

/// 0023 section 4 (review fix 1): an episode of a removed reason (hourly) ends whatever the list, at the hook and at the look, and no new episode
/// is opened with a removed retry reason; the flagged session keeps its retry, pending state and turns, also while its source cannot be looked at.
#[test]
fn a_removed_wait_reason_ends_whatever_the_list_and_a_flagged_session_keeps_its_retry_and_pending_state() {
    for held_back in [false, true] {
        for (name, list) in [("listed", json!({"backends": ["anthropic"]})), ("empty", json!({"backends": []}))] {
            let tag = format!("{name}, held back {held_back}");
            let (lab, tp) = p2f4_legacy_with_turn("pending_ms=1000");
            let future = lab.t + 600 * MIN;
            let seed = |lab: &Lab| lab.sql(&format!("UPDATE session SET retry_ms={future}, retry_reason='hourly', wait_id=5, wait_reason='hourly', wait_ack_id=5 WHERE session_id='A'"));
            lab.sql("UPDATE session SET summary_offset=NULL");
            if held_back {
                // the source cannot be looked at: the flagged range waits
                let held = lab.dir.path().join("held");
                std::fs::rename(&tp, &held).unwrap();
                std::fs::create_dir(&tp).unwrap();
            }
            p2f4_configure(&lab, list);
            // the hook: no notice of the removed reason, and the episode ends
            seed(&lab);
            let ses = membaton::scope::load_session(&lab.core.conn(), Host::Claude, "A").unwrap().unwrap();
            let told = membaton::summarizer::wait::issue(&lab.core, &ses, &membaton::localtime::Zone::Unavailable, lab.t + MIN, &|_| true).unwrap();
            assert!(told.is_none(), "{tag}: a removed reason is never told");
            assert_eq!((lab.col("A", "wait_id"), lab.col("A", "wait_reason")), (None, None), "{tag}: the hook ends the episode");
            // the look
            seed(&lab);
            lab.check(lab.t + 20 * MIN);
            assert_eq!((lab.col("A", "wait_id"), lab.col("A", "wait_reason")), (None, None), "{tag}: the look ends the episode");
            if held_back {
                assert_eq!(lab.col("A", "legacy").as_deref(), Some("1"), "{tag}: the flagged range is still waiting");
                assert_eq!((lab.col("A", "retry_ms"), lab.col("A", "retry_reason").as_deref().map(String::from)), (Some(future.to_string()), Some("hourly".into())), "{tag}: its retry is kept");
                assert!(lab.col("A", "pending_ms").is_some() && lab.rows("A") == 1, "{tag}: its pending state and turns are kept");
            }
        }
    }
}

/// 0023 section 1 (review fix 2): under a pause an episode whose work is gone ends, at the hook and at the look, and when the flagged completion
/// consumed the last work; an episode of real held work keeps its id and acknowledgement.
#[test]
fn under_a_pause_an_episode_whose_work_is_gone_ends_and_one_with_held_work_is_kept() {
    for via in ["look", "hook", "flagged completion"] {
        let (lab, _tp) = p2f4_legacy_source();
        lab.sql("UPDATE session SET pending_ms=1000, retry_ms=5, retry_reason='transient', wait_id=9, wait_reason='transient', wait_ack_id=9 WHERE session_id='A'");
        // a control with real held work, not flagged
        let tb = lab.transcript("b");
        lab.start(Host::Claude, "B", &tb, lab.t);
        lab.sql(&format!("UPDATE session SET pending_ms=1000, retry_ms={}, retry_reason='transient', wait_id=10, wait_reason='transient', wait_ack_id=10 WHERE session_id='B'", lab.t + 600 * MIN));
        p2f4_configure(&lab, json!({"backends": []}));
        let issue = |sid: &str| {
            let ses = membaton::scope::load_session(&lab.core.conn(), Host::Claude, sid).unwrap().unwrap();
            assert!(membaton::summarizer::wait::issue(&lab.core, &ses, &membaton::localtime::Zone::Unavailable, lab.t + MIN, &|_| true).unwrap().is_none());
        };
        match via {
            "flagged completion" => {
                // the first look judges the flagged range and consumes its last work; the next look or hook ends the episode
                lab.sql("DELETE FROM turn WHERE session_id='A'");
                lab.check(lab.t + 20 * MIN);
                assert_eq!((lab.col("A", "legacy").as_deref(), lab.col("A", "pending_ms")), (Some("0"), None), "{via}: the flagged work is consumed");
                lab.check(lab.t + 21 * MIN);
            }
            _ => {
                lab.sql("UPDATE session SET pending_ms=NULL, retry_ms=NULL, legacy=0 WHERE session_id='A'");
                if via == "look" {
                    lab.check(lab.t + 20 * MIN);
                } else {
                    issue("A");
                }
            }
        }
        assert_eq!((lab.col("A", "wait_id"), lab.col("A", "wait_reason")), (None, None), "{via}: the episode of work that is gone ends under the pause");
        issue("B");
        lab.check(lab.t + 22 * MIN);
        assert_eq!((lab.col("B", "wait_id").as_deref(), lab.col("B", "wait_reason").as_deref(), lab.col("B", "wait_ack_id").as_deref()), (Some("10"), Some("transient"), Some("10")), "{via}: held work keeps its episode and acknowledgement");
    }
}

#[test]
fn p2f4_d3_has_no_provider_attempt_and_is_not_held_by_provider_gates() {
    let mut got = Vec::new();
    let mut expected = Vec::new();
    for mode in ["daily_zero", "daily_invalid", "stopped", "paused", "invalid_list"] {
        let (lab, _) = p2f4_legacy_source();
        match mode {
            "daily_zero" => p2f4_configure(&lab, json!({"backends": ["anthropic"], "daily_calls": 0})),
            "daily_invalid" => p2f4_configure(&lab, json!({"backends": ["anthropic"], "daily_calls": "bad"})),
            "stopped" => lab.sql("INSERT INTO meta(k, v) VALUES ('summary_stop_cause_anthropic', 'setup')"),
            "paused" => lab.sql(&format!("INSERT INTO meta(k, v) VALUES ('summary_limit_until_anthropic', '{}')", lab.t + 60 * MIN)),
            "invalid_list" => p2f4_configure(&lab, json!({"backends": "anthropic"})),
            _ => unreachable!(),
        }
        lab.check(lab.t + 20 * MIN);
        let off = exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap();
        got.push((mode, off, lab.n("SELECT legacy FROM session WHERE session_id='A'"), lab.fake.inputs().len()));
        expected.push((mode, true, 0, 0));
    }
    assert_eq!(got, expected, "D3 judges the flagged range without dispatching any provider attempt");
}

#[test]
fn p2f4_a_nonempty_backend_judges_the_legacy_range_before_any_attempt() {
    let (lab, _) = p2f4_legacy_source();
    lab.check(lab.t + 20 * MIN);
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
    assert_eq!((lab.fake.inputs().len(), lab.rows("A")), (0, 0));
}

#[test]
fn p2f4_a_rebase_with_an_additional_tail_gives_no_range_to_the_look_of_the_former_binding() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    let old_len = std::fs::metadata(&tp).unwrap().len() as usize;
    let other = lab.transcript("b");
    let mut away = lab.req(Host::Claude, "session-start", "A", &other);
    let mut back = lab.req(Host::Claude, "session-start", "A", &tp);
    away.source = Some("resume".into());
    back.source = Some("resume".into());
    let (weak, t, tp2) = (Arc::downgrade(&lab.core), lab.t, tp.clone());
    let once = std::sync::atomic::AtomicBool::new(false);
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        if once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let marker = derived("A", &["SYNTHETIC-excluded"]).to_string();
        let mut replacement = marker.as_bytes().to_vec();
        replacement.resize(old_len - 1, b' ');
        replacement.push(b'\n');
        std::fs::write(&tp2, replacement).unwrap();
        let core = weak.upgrade().unwrap();
        core.hook_at(Host::Claude, &away, t + 5000);
        core.hook_at(Host::Claude, &back, t + 6000);
        // the tail comes after the new binding took its position: it is a range of the new binding, not of the look that began before
        append(&tp2, &[cu("SYNTHETIC-TAIL")]);
    }));
    lab.check(t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 0, "the abandoned look is not dispatched");
    assert!(!exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
    assert_eq!(lab.col("A", "summary_offset"), Some(old_len.to_string()), "the new binding's position stays");
    assert_eq!(lab.rows("A"), 1);
    // the next look is the new binding's own: its range is the tail
    lab.check(t + 21 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    assert!(!exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "the history before the new binding is not judged");
}

#[test]
fn p2f4_a_prompt_and_a_prefix_rewrite_while_the_call_is_out_void_it_and_the_next_gate_excludes() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    append(&tp, &[cu("SYNTHETIC-TAIL")]);
    let (weak, t) = (Arc::downgrade(&lab.core), lab.t);
    let mut prompt = lab.req(Host::Claude, "prompt", "A", &tp);
    prompt.rid = rid(Host::Claude, "p3");
    prompt.prompt = Some("SYNTHETIC-NEW-PROMPT".into());
    lab.tap(move || {
        weak.upgrade().unwrap().hook_at(Host::Claude, &prompt, t + 22 * MIN);
        let marker = derived("A", &["SYNTHETIC-excluded"]).to_string();
        std::fs::write(&tp, format!("{marker}\n{}\n", " ".repeat(1600))).unwrap();
    });
    lab.check(t + 40 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (2, 1), "the reply of the second call is not applied");
    assert_eq!(lab.outcomes().last().map(String::as_str), Some("stale"));
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "the rewritten prefix is judged from its start");
}

fn p2f4_legacy_with_turn(extra: &str) -> (Lab, PathBuf) {
    let (lab, tp, t) = legacy_lab(extra);
    lab.turn(Host::Claude, "A", &tp, "p1", "SYNTHETIC-P", "SYNTHETIC-A", t + 1000);
    (lab, tp)
}

#[test]
fn p2f4_an_ordinary_legacy_range_completes_once_whatever_the_list_and_a_restart_and_a_new_turn_go_on() {
    let (mut lab, tp) = p2f4_legacy_with_turn("pending_ms=1000, retry_ms=5, retry_reason='transient'");
    p2f4_configure(&lab, json!({"backends": []}));
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.rows("A"), lab.fake.inputs().len()), (1, 0), "a pause keeps the digest rows");
    assert_eq!((skipped_legacy(&lab), lab.col("A", "legacy").as_deref().map(String::from)), (1, Some("0".into())), "the flagged range is judged and completed without a call");
    p2f4_enabled(&lab);
    lab.check(lab.t + 21 * MIN);
    lab.reopen();
    lab.check(lab.t + 22 * MIN);
    assert_eq!((skipped_legacy(&lab), lab.fake.inputs().len()), (1, 1), "the range is judged exactly once; the kept turn is called once the pause ends");
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 23 * MIN);
    lab.check(lab.t + 40 * MIN);
    assert_eq!((skipped_legacy(&lab), lab.fake.inputs().len()), (1, 2), "the new turn is an ordinary call");
}

#[test]
fn p2f4_an_empty_list_keeps_digest_rows_and_keeps_a_waiting_legacy_range_with_its_barriers_and_a_real_stop_does_not_move_it() {
    let (lab, tp) = p2f4_legacy_with_turn("pending_ms=1000, retry_ms=5, retry_reason='transient', hold_reason='policy', hold_record_sha='h', hold_settings_sha='e'");
    lab.sql("UPDATE session SET summary_offset=NULL");
    // the source cannot be looked at: the range waits
    let held = lab.dir.path().join("held");
    std::fs::rename(&tp, &held).unwrap();
    std::fs::create_dir(&tp).unwrap();
    p2f4_configure(&lab, json!({"backends": []}));
    let snapshot = |lab: &Lab| ["legacy", "summary_offset", "retry_ms", "hold_reason", "pending_ms"].map(|c| lab.col("A", c));
    let before = snapshot(&lab);
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.rows("A"), 1, "a pause keeps the digest rows");
    assert_eq!(snapshot(&lab), before, "a waiting flagged range keeps its position, its barriers and its pending state");
    // a real Stop under the opt-out is the hook's own bookkeeping: it moves nothing of the flagged range either
    lab.stop(Host::Claude, "A", &tp, "p2", None, lab.t + 21 * MIN);
    assert_eq!(snapshot(&lab), before);
    assert_eq!(skipped_legacy(&lab), 0);
    // the source comes back: the next look judges it and completes it once
    std::fs::remove_dir(&tp).unwrap();
    std::fs::rename(&held, &tp).unwrap();
    lab.check(lab.t + 22 * MIN);
    assert_eq!((skipped_legacy(&lab), lab.col("A", "legacy").as_deref().map(String::from)), (1, Some("0".into())));
    assert!(lab.fake.inputs().is_empty());
}

#[test]
fn p2f4_a_gate_that_stops_calls_leaves_the_round_to_the_flagged_work_and_the_other_sessions_unexamined() {
    for mode in ["stopped", "empty"] {
        let (lab, _tp) = p2f4_legacy_source_pair();
        match mode {
            "stopped" => lab.sql("INSERT INTO meta(k, v) VALUES ('summary_stop_cause_anthropic', 'setup')"),
            _ => p2f4_configure(&lab, json!({"backends": []})),
        }
        lab.check(lab.t + 20 * MIN);
        assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "{mode}: the flagged range is judged");
        assert!(lab.fake.inputs().is_empty(), "{mode}");
        if mode == "empty" {
            assert_eq!(lab.rows("B"), 1, "a pause keeps the digest rows of the other session");
            continue;
        }
        assert_eq!(lab.rows("B"), 1, "{mode}: a session with digest work is not touched while no call may be made");
        // the provider comes back: the other session is examined in this very check, not postponed by a round that the flagged work used up
        lab.sql("DELETE FROM meta WHERE k='summary_stop_cause_anthropic'");
        lab.check(lab.t + 21 * MIN);
        assert_eq!(lab.fake.inputs().len(), 1, "{mode}");
    }
}

/// Session A: flagged, its range names an excluded session. Session B: an ordinary closed turn waiting to be called.
fn p2f4_legacy_source_pair() -> (Lab, PathBuf) {
    let (lab, tp) = p2f4_legacy_source();
    let tb = lab.transcript("b");
    lab.start(Host::Claude, "B", &tb, lab.t);
    lab.turn(Host::Claude, "B", &tb, "q1", "SYNTHETIC-Q", "SYNTHETIC-R", lab.t + 2000);
    lab.sql("UPDATE session SET handoff=1 WHERE session_id='B'");
    (lab, tp)
}

#[test]
fn p2f4_an_away_and_back_with_an_unchanged_file_is_a_rebase_and_ends_the_look() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    let len = std::fs::metadata(&tp).unwrap().len();
    let other = lab.transcript("b");
    let mut away = lab.req(Host::Claude, "session-start", "A", &other);
    let mut back = lab.req(Host::Claude, "session-start", "A", &tp);
    away.source = Some("resume".into());
    back.source = Some("resume".into());
    let (weak, t) = (Arc::downgrade(&lab.core), lab.t);
    let once = std::sync::atomic::AtomicBool::new(false);
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        if once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        // the file is never touched: the binding alone went away and came back
        let core = weak.upgrade().unwrap();
        core.hook_at(Host::Claude, &away, t + 5000);
        core.hook_at(Host::Claude, &back, t + 6000);
    }));
    lab.check(t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 0, "a look that began under the former binding is not dispatched");
    assert_eq!((lab.col("A", "summary_offset"), lab.rows("A")), (Some(len.to_string()), 1), "the new binding's position and the rows stay");
    lab.check(t + 21 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "the next look is the new binding's own");
    assert!(!exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
}

/// A session summarized once (its position is past 0) whose transcript is gone at the next look; `appear` runs in the backend's preparation.
fn p2f4_gone_source(appear: bool) -> (Lab, PathBuf) {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    std::fs::remove_file(&tp).unwrap();
    if appear {
        let tp2 = tp.clone();
        let once = std::sync::atomic::AtomicBool::new(false);
        lab.core.summarizer.set_test_prepare(Arc::new(move || {
            if once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            // a new file at the old path, larger than the old position, whose own start names an excluded session
            let marker = derived("A", &["SYNTHETIC-excluded"]).to_string();
            std::fs::write(&tp2, format!("{marker}\n{}\n", " ".repeat(1400))).unwrap();
        }));
    }
    (lab, tp)
}

#[test]
fn p2f4_a_file_that_appears_after_the_scan_found_none_is_judged_from_its_start_whatever_the_old_cursor() {
    let (lab, _tp) = p2f4_gone_source(true);
    let before = lab.col("A", "summary_offset");
    assert!(before.as_deref().is_some_and(|o| o != "0"), "the cursor is past 0");
    lab.check(lab.t + 40 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (1, 1), "the second call waits for a judgment of the new file");
    assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "the old cursor of an absent source does not certify the prefix of the new file");
    // genuine absence is still an empty scan: the call goes on (the cursor is taken back to byte 0 at the observation, round 5)
    let (lab, _tp) = p2f4_gone_source(false);
    lab.check(lab.t + 40 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (2, 2));
    assert!(!exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
}


// ---- round 5: an observed absence leaves no old cursor to certify the prefix of the file that comes back ----

/// A summarized session (cursor past 0) whose transcript is deleted, a second digest sent from hooks at a complete look that finds it absent, a
/// third closed turn, and then (restart: a new Core on the same home; returns: a longer file whose first line names an excluded session) the
/// look that follows. (excluded, calls, edits, rows) after that look, which is followed by one more with no call of its own.
fn p2f5_observed_absence(restart: bool, returns: bool) -> (bool, usize, i64, i64) {
    let (mut lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(lab.t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (1, 1));
    let old: u64 = lab.col("A", "summary_offset").unwrap().parse().unwrap();
    assert!(old > 100);
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    std::fs::remove_file(&tp).unwrap();
    // a complete look finds the file absent and legitimately sends this digest from the hooks alone
    lab.check(lab.t + 40 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.edits()), (2, 2));
    if restart {
        lab.reopen();
    }
    lab.turn(Host::Claude, "A", &tp, "p3", "SYNTHETIC-P3", "SYNTHETIC-A3", lab.t + 41 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    if returns {
        let marker = derived("A", &["SYNTHETIC-excluded"]).to_string();
        std::fs::write(&tp, format!("{marker}\n{}\n", " ".repeat(1600))).unwrap();
        assert!(std::fs::metadata(&tp).unwrap().len() > old);
    }
    lab.check(lab.t + 60 * MIN);
    // the connection guard must not live through the tuple: the helpers below take the same lock
    let marked = exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap();
    let got = (marked, lab.fake.inputs().len(), lab.edits(), lab.rows("A"));
    lab.check(lab.t + 61 * MIN);
    assert_eq!(lab.fake.inputs().len(), got.1, "no call of its own at the following look");
    got
}

#[test]
fn p2f5_an_observed_absence_does_not_certify_the_prefix_of_a_file_that_returns_at_a_later_look() {
    assert_eq!(p2f5_observed_absence(false, true), (true, 2, 2, 0), "the later look judges the returned file from its start");
}

#[test]
fn p2f5_a_restart_after_an_observed_absence_keeps_the_barrier() {
    assert_eq!(p2f5_observed_absence(true, true), (true, 2, 2, 0), "a restart cannot certify the old cursor of an absent source");
}

#[test]
fn p2f5_a_file_that_stays_absent_allows_the_next_digest_at_every_look() {
    assert_eq!(p2f5_observed_absence(false, false), (false, 3, 3, 0));
    assert_eq!(p2f5_observed_absence(true, false), (false, 3, 3, 0));
}

/// A flagged session whose source is missing at the completion of its pending state (D3), then a longer file whose first line names an excluded
/// session, then one closed turn. (excluded, calls, cursor after the completion) after the look that follows the new turn.
fn p2f5_d3_gone(mid: bool) -> (bool, usize, Option<String>) {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    exclusion::turn_off(&lab.core, "claude", "SYNTHETIC-excluded").unwrap();
    append(&tp, &[cu("SYNTHETIC-OLD"), cu(&"x".repeat(600))]);
    let mut start = lab.req(Host::Claude, "session-start", "A", &tp);
    start.source = Some(if mid { "resume" } else { "startup" }.into());
    lab.core.hook_at(Host::Claude, &start, t);
    let old = std::fs::metadata(&tp).unwrap().len();
    lab.sql(&format!("UPDATE session SET legacy=1, summary_offset={old}, summary_item=0, pending_ms=1000"));
    std::fs::remove_file(&tp).unwrap();
    lab.check(t + 20 * MIN);
    assert_eq!((lab.col("A", "legacy").as_deref(), skipped_legacy(&lab), lab.fake.inputs().len()), (Some("0"), 1, 0), "a missing source completes with nothing to scan");
    let cursor = lab.col("A", "summary_offset");
    // the file comes back longer; its first line (before the old cursor) names an excluded session, the line the old cursor ends at is a line start
    let marker = derived("A", &["SYNTHETIC-excluded"]).to_string();
    let mut body = marker.into_bytes();
    body.resize(old as usize - 1, b' ');
    body.push(b'\n');
    std::fs::write(&tp, body).unwrap();
    append(&tp, &[cu("SYNTHETIC-TAIL")]);
    assert!(std::fs::metadata(&tp).unwrap().len() > old);
    lab.turn(Host::Claude, "A", &tp, "p1", "SYNTHETIC-P", "SYNTHETIC-A", t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 40 * MIN);
    let got = (exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), lab.fake.inputs().len(), cursor);
    lab.check(t + 41 * MIN);
    assert_eq!(lab.fake.inputs().len(), got.1, "no call of its own at the following look");
    got
}

#[test]
fn p2f5_a_source_missing_at_the_d3_completion_leaves_no_old_cursor_to_certify_the_file_that_comes_back() {
    let (excluded, calls, cursor) = p2f5_d3_gone(false);
    assert_eq!((excluded, calls), (true, 0), "the returned file's unproved prefix is judged before any call");
    assert_eq!(cursor.as_deref(), Some("0"), "the completion over a missing source starts the next judgment at byte 0");
}

#[test]
fn p2f5_a_mid_conversation_session_keeps_its_start_across_an_absence_at_the_d3_completion_and_a_digest_look() {
    let (excluded, calls, cursor) = p2f5_d3_gone(true);
    assert!(cursor.as_deref().is_some_and(|c| c != "0"), "the start of a session first seen inside a conversation stays");
    assert_eq!((excluded, calls), (false, 1), "the history before that start is never judged");
    // the same for a digest look that finds the file absent
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    exclusion::turn_off(&lab.core, "claude", "SYNTHETIC-excluded").unwrap();
    append(&tp, &[cu("SYNTHETIC-HISTORY")]);
    let mut start = lab.req(Host::Claude, "session-start", "A", &tp);
    start.source = Some("resume".into());
    lab.core.hook_at(Host::Claude, &start, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "SYNTHETIC-P", "SYNTHETIC-A", t + 1000);
    lab.sql("UPDATE session SET handoff=1");
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    let kept = lab.col("A", "summary_offset");
    let old: u64 = kept.clone().unwrap().parse().unwrap();
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    std::fs::remove_file(&tp).unwrap();
    lab.check(t + 40 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.col("A", "summary_offset")), (2, kept.clone()), "an absent source moves no start of an inherited history");
    let mut body = derived("A", &["SYNTHETIC-excluded"]).to_string().into_bytes();
    body.resize(old as usize - 1, b' ');
    body.push(b'\n');
    std::fs::write(&tp, body).unwrap();
    append(&tp, &[cu("SYNTHETIC-TAIL")]);
    lab.turn(Host::Claude, "A", &tp, "p3", "SYNTHETIC-P3", "SYNTHETIC-A3", t + 41 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 60 * MIN);
    assert_eq!((lab.fake.inputs().len(), exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap()), (3, false));
}

#[test]
fn p2f5_an_unreadable_source_waits_without_moving_the_cursor_and_is_not_an_absence() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    let kept = lab.col("A", "summary_offset");
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    // the file stays (its length is no shrink) but cannot be opened for reading: it exists and says nothing else
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _exclusive = std::fs::OpenOptions::new().read(true).share_mode(0).open(&tp).unwrap();
        lab.check(lab.t + 40 * MIN);
        assert_eq!((lab.fake.inputs().len(), lab.rows("A"), lab.col("A", "summary_offset")), (1, 1, kept.clone()), "it exists: the look waits and the cursor stays");
    }
    lab.check(lab.t + 41 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.col("A", "summary_offset")), (2, kept), "the same file is judged on from the same cursor");
    assert!(!exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
}

#[test]
fn p2f5_an_absence_judged_under_a_former_binding_moves_nothing_of_the_later_one() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    std::fs::remove_file(&tp).unwrap();
    let other = lab.transcript("b");
    append(&other, &[cu(&"y".repeat(300))]);
    let len = std::fs::metadata(&other).unwrap().len();
    let mut away = lab.req(Host::Claude, "session-start", "A", &other);
    away.source = Some("resume".into());
    let (weak, t) = (Arc::downgrade(&lab.core), lab.t);
    p2f2_at(&lab, "scan-absent", move || {
        weak.upgrade().unwrap().hook_at(Host::Claude, &away, t + 30 * MIN);
    });
    lab.check(t + 40 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1, "the look that observed the absence under the former binding is not dispatched");
    assert_eq!(lab.col("A", "summary_offset"), Some(len.to_string()), "the later binding's own position is not moved by the old absence");
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 41 * MIN);
    assert_eq!(lab.fake.inputs().len(), 2, "the next look is the new binding's own");
}

#[test]
fn p2f5_a_directory_where_the_file_was_is_no_shorter_file_and_waits_without_moving_the_cursor() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    let kept = lab.col("A", "summary_offset");
    assert!(kept.as_deref().is_some_and(|c| c != "0"), "the cursor is past 0");
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    let held = lab.dir.path().join("held");
    std::fs::rename(&tp, &held).unwrap();
    std::fs::create_dir(&tp).unwrap();
    lab.check(lab.t + 40 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.rows("A")), (1, 1), "a folder is no readable source: the look waits");
    assert_eq!(lab.col("A", "summary_offset"), kept, "its zero length is no shrink: nothing is rewound or consumed");
    std::fs::remove_dir(&tp).unwrap();
    std::fs::rename(&held, &tp).unwrap();
    lab.check(lab.t + 41 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.col("A", "summary_offset")), (2, kept), "the same file is judged on from the same cursor");
}

/// A flagged fresh session (D3) at a nonzero position whose source is missing at the first look; the returned file is a longer one whose first
/// line (before the old position) names an excluded session and whose line at the old position starts a plain tail.
fn p2f5_flagged_missing(gone: bool) -> (Lab, PathBuf, Vec<u8>) {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    exclusion::turn_off(&lab.core, "claude", "SYNTHETIC-excluded").unwrap();
    append(&tp, &[cu("SYNTHETIC-OLD"), cu(&"x".repeat(600))]);
    lab.start(Host::Claude, "A", &tp, t);
    let old = std::fs::metadata(&tp).unwrap().len() as usize;
    lab.sql(&format!("UPDATE session SET legacy=1, summary_offset={old}, summary_item=0, pending_ms=1000"));
    if gone {
        std::fs::remove_file(&tp).unwrap();
    }
    let mut body = derived("A", &["SYNTHETIC-excluded"]).to_string().into_bytes();
    body.resize(old - 1, b' ');
    body.extend_from_slice(b"\n");
    body.extend_from_slice(cu("SYNTHETIC-TAIL").to_string().as_bytes());
    body.extend_from_slice(b"\n");
    (lab, tp, body)
}

#[test]
fn p2f5_a_missing_source_that_returns_before_the_d3_commit_leaves_a_safe_start_for_the_next_look() {
    for restart in [false, true] {
        let (mut lab, tp, body) = p2f5_flagged_missing(true);
        let old = lab.col("A", "summary_offset");
        let (returned, p) = (body, tp.clone());
        p2f2_at(&lab, "legacy-commit", move || std::fs::write(&p, &returned).unwrap());
        lab.check(lab.t + 20 * MIN);
        assert_eq!((lab.col("A", "legacy").as_deref(), skipped_legacy(&lab), lab.fake.inputs().len()), (Some("1"), 0, 0), "{restart}: a judgment the file outlived completes nothing and calls nothing");
        assert!(!p2f2_excluded(&lab), "{restart}: nothing was judged at the first look");
        if restart {
            lab.reopen();
        }
        lab.check(lab.t + 21 * MIN);
        assert!(p2f2_excluded(&lab), "{restart}: the next look judges the returned file from a safe start, not from the old position {old:?}");
        assert_eq!((skipped_legacy(&lab), lab.fake.inputs().len()), (0, 0), "{restart}");
    }
}

/// The mirror: the file is there at the first measurement (the position is at its end, nothing to scan) and gone at the commit; the longer
/// replacement comes before the next look.
#[test]
fn p2f5_a_source_that_is_gone_at_the_d3_commit_leaves_a_safe_start_for_the_replacement() {
    for restart in [false, true] {
        let (mut lab, tp, body) = p2f5_flagged_missing(false);
        let p = tp.clone();
        p2f2_at(&lab, "legacy-commit", move || std::fs::remove_file(&p).unwrap());
        lab.check(lab.t + 20 * MIN);
        assert_eq!((lab.col("A", "legacy").as_deref(), skipped_legacy(&lab), lab.fake.inputs().len()), (Some("1"), 0, 0), "{restart}: a judgment the file outlived completes nothing and calls nothing");
        std::fs::write(&tp, &body).unwrap();
        if restart {
            lab.reopen();
        }
        lab.check(lab.t + 21 * MIN);
        assert!(p2f2_excluded(&lab), "{restart}: the next look judges the replacement from a safe start");
        assert_eq!((skipped_legacy(&lab), lab.fake.inputs().len()), (0, 0), "{restart}");
    }
}

#[test]
fn p2f5_a_rebase_between_the_source_check_and_the_rewind_write_moves_nothing_of_the_new_binding() {
    let (lab, tp) = p2f3_source();
    append(&tp, &[cu(&"x".repeat(800))]);
    lab.check(lab.t + 20 * MIN);
    assert_eq!(lab.fake.inputs().len(), 1);
    lab.turn(Host::Claude, "A", &tp, "p2", "SYNTHETIC-P2", "SYNTHETIC-A2", lab.t + 21 * MIN);
    lab.sql("UPDATE session SET handoff=1");
    let other = lab.transcript("b");
    let mut away = lab.req(Host::Claude, "session-start", "A", &other);
    let mut back = lab.req(Host::Claude, "session-start", "A", &tp);
    away.source = Some("resume".into());
    back.source = Some("resume".into());
    // while the call is being prepared the file is replaced (a rewind will be needed) with other content of the very same length: the position
    // the new binding gets from it is then the one the old look left, so only the binding generation tells the two apart
    let kept = lab.col("A", "summary_offset").unwrap();
    // its first line names an excluded session: for the new binding that line is history from before its start and must never be judged
    let mut rewritten = derived("A", &["SYNTHETIC-excluded"]).to_string();
    while rewritten.len() < kept.parse::<usize>().unwrap() - 1 {
        rewritten.push(' ');
    }
    rewritten.push('\n');
    assert_eq!(rewritten.len().to_string(), kept);
    let (p, once) = (tp.clone(), std::sync::atomic::AtomicBool::new(false));
    let text = rewritten.clone();
    lab.core.summarizer.set_test_prepare(Arc::new(move || {
        if !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            std::fs::write(&p, &text).unwrap();
        }
    }));
    // and the binding goes away and comes back between the check that passed and the write of the rewind
    let (weak, t) = (Arc::downgrade(&lab.core), lab.t);
    let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = reached.clone();
    p2f2_at(&lab, "rewind", move || {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        let core = weak.upgrade().unwrap();
        core.hook_at(Host::Claude, &away, t + 30 * MIN);
        core.hook_at(Host::Claude, &back, t + 31 * MIN);
    });
    lab.check(t + 40 * MIN);
    assert!(reached.load(std::sync::atomic::Ordering::SeqCst), "the rewind was reached, so the race is real");
    assert_eq!(lab.fake.inputs().len(), 1, "the look of the former binding is not dispatched");
    assert!(!p2f2_excluded(&lab), "the old look does not take the new binding back over history from before its start");
    assert_eq!(lab.col("A", "summary_offset"), Some(kept), "the new binding's own position is not rewound by the old look");
}


// ---- P4 fix 1: the idle close of a row in a session with no stored path ----

fn ca(text: &str) -> Value {
    json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
}

fn cend() -> Value {
    json!({"type": "system", "subtype": "turn_duration", "durationMs": 1200})
}

const P4_NONCE: &str = "0123456789abcdef";

/// A session whose prompt hook named a file the host had not written yet (no path is ever stored), then the host wrote the turn's records,
/// with a delivered start block among them, and no hook followed.
fn p4f1_late(lab: &Lab, sid: &str, w: i64) -> PathBuf {
    let p = lab.dir.path().join(format!("late-{sid}.jsonl"));
    lab.start(Host::Claude, sid, &p, w);
    lab.prompt(Host::Claude, sid, &p, "p1", "MARK-P1", w + 1000);
    assert!(!p.exists() && lab.col(sid, "transcript_path").is_none(), "the file is late and no path is stored");
    let block = format!("<membaton-data nonce={P4_NONCE}>MARK-INJECTED</membaton-data nonce={P4_NONCE}>");
    let injected = json!({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "UserPromptSubmit", "content": [block]}});
    append(&p, &[injected, cu("MARK-P1"), ca("MARK-A1"), cend()]);
    p
}

/// A hook of the session that names no transcript path, so no path is stored by it either.
fn p4f1_hook(lab: &Lab, ev: &str, sid: &str, id: Option<&str>, w: i64) -> HookResponse {
    let mut r = lab.req(Host::Claude, ev, sid, &lab.dir.path().join("none.jsonl"));
    r.transcript_path = None;
    r.rid = id.and_then(|i| rid(Host::Claude, i));
    if ev == "session-start" {
        r.source = Some("resume".into());
    }
    lab.core.hook_at(Host::Claude, &r, w)
}

fn p4f1_state(lab: &Lab, sid: &str) -> Vec<Option<String>> {
    ["turn_open", "stop_seq", "pending_ms", "handoff", "transcript_path", "summary_offset", "stop_worktree", "stop_branch", "stop_head"].iter().map(|c| lab.col(sid, c)).collect()
}

type Closed = (Option<i64>, Option<i64>, Option<String>, Option<String>, Option<String>);

fn p4f1_row(lab: &Lab, sid: &str) -> Closed {
    lab.core
        .conn()
        .query_row("SELECT closed_ms, close_gen, stop_worktree, stop_branch, stop_head FROM turn WHERE session_id=?1 ORDER BY turn LIMIT 1", [sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap()
}

/// The doctor's line of pending work, from the real aggregate.
fn p4f1_doctor(lab: &Lab, now: i64) -> String {
    let mut r = membaton::doctor::Report::default();
    membaton::doctor::waits(&lab.core.conn(), now, &membaton::localtime::Zone::Unavailable, &mut r);
    r.lines.into_iter().find(|l| l.contains("summarizer waits:")).unwrap_or_default()
}

fn p4f1_token(r: &HookResponse) -> Option<String> {
    r.lost.iter().find(|t| t.starts_with("wait1:")).cloned()
}

#[test]
fn an_idle_close_of_a_row_in_a_session_with_no_stored_path_updates_its_pending_and_stop_state_like_a_stop() {
    for older in [false, true] {
        let mut lab = Lab::new(json!({"daily_calls": 0}));
        let (t, w) = (lab.t, lab.t + 7 * MIN);
        let tag = format!("older pending {older}");
        let p = p4f1_late(&lab, "A", t);
        if older {
            lab.sql(&format!("UPDATE session SET pending_ms={} WHERE session_id='A'", t + 500));
        }
        // a start block served to the session, due now: the check after the stand-in Stop is what reads it
        lab.core
            .conn()
            .execute(
                "INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms, due_ms, transcript_path, from_offset) VALUES ('claude', 'A', ?1, 'prompt', 1, ?2, ?3, ?4, 0)",
                rusqlite::params![P4_NONCE, t + 2000, w - 1000, p.to_string_lossy()],
            )
            .unwrap();
        let offset = lab.col("A", "summary_offset");
        assert_eq!((lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq").as_deref()), (Some("1"), Some("0")), "{tag}");
        lab.check(w);
        let (closed, cg, wt, branch, head) = p4f1_row(&lab, "A");
        let cg = cg.unwrap_or_else(|| panic!("{tag}: the row is closed"));
        assert!(closed.is_some() && branch.as_deref() == Some("main") && wt.is_some() && head.is_some(), "{tag}: closed and attributed");
        assert_eq!(lab.n("SELECT count(*) FROM turn WHERE session_id='A' AND closed_ms IS NOT NULL"), 1, "{tag}");
        // what the session says of its closed work, each reported on its own
        let mut fails: Vec<String> = Vec::new();
        let mut soft = |ok: bool, what: String| {
            if !ok {
                fails.push(what);
            }
        };
        let want = [Some("0".into()), Some(cg.to_string()), Some(if older { t + 500 } else { w }.to_string()), Some("0".into()), None, offset.clone(), wt.clone(), branch.clone(), head.clone()];
        let got = p4f1_state(&lab, "A");
        soft(got == want, format!("session state (turn_open, stop_seq, pending_ms, handoff, path, offset, stop worktree, branch, head) {got:?}, want {want:?}"));
        soft(!exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "excluded".into());
        let state: String = lab.core.conn().query_row("SELECT state FROM delivery", [], |r| r.get(0)).unwrap();
        soft(state == "delivered", format!("the delivery follow-up did not read the record: {state}"));
        soft(lab.fake.inputs().is_empty() && lab.outcomes().is_empty(), "a call was made while paused".into());
        let line = p4f1_doctor(&lab, w);
        soft(line.contains(&format!("1 pending (oldest {} min)", if older { 6 } else { 0 })), format!("doctor: {line}"));
        // another session of the worktree starts: the waiting session gets the handoff
        let tb = lab.transcript("b");
        lab.start(Host::Claude, "B", &tb, w + MIN);
        soft(lab.col("A", "handoff").as_deref() == Some("1"), format!("no handoff for the waiting session: {:?}", lab.col("A", "handoff")));
        // its own next hook is told why its work waits, with a receipt that stays until acknowledged
        let told = p4f1_hook(&lab, "session-start", "A", None, w + 2 * MIN);
        let token = p4f1_token(&told);
        soft(token.is_some() && told.notice.as_deref().is_some_and(|n| n.contains("removed setting")), format!("no wait notice or receipt: {told:?}"));
        assert!(fails.is_empty(), "{tag}: {fails:#?}");
        let token = token.unwrap();
        // repeated looks, and a restart between them, advance nothing twice and lose nothing
        let settled = p4f1_state(&lab, "A");
        lab.check(w + 3 * MIN);
        lab.reopen();
        lab.check(w + 4 * MIN);
        assert_eq!(p4f1_state(&lab, "A"), settled, "{tag}");
        assert_eq!((lab.rows("A"), p4f1_row(&lab, "A").1), (1, Some(cg)), "{tag}");
        assert_eq!(p4f1_token(&p4f1_hook(&lab, "session-start", "A", None, w + 5 * MIN)).as_deref(), Some(token.as_str()), "{tag}: unacknowledged, it is told again");
        assert!(p4f1_doctor(&lab, w + 5 * MIN).contains("1 pending ("), "{tag}");
        let mut ack = lab.req(Host::Claude, "ack", "A", &p);
        (ack.transcript_path, ack.shown) = (None, vec![token]);
        lab.core.hook_at(Host::Claude, &ack, w + 6 * MIN);
        assert!(p4f1_token(&p4f1_hook(&lab, "session-start", "A", None, w + 7 * MIN)).is_none(), "{tag}: acknowledged");
        // the row's own late Stop (the host's, with its answer): the answer is set, the close and the pending age stay
        let pending = lab.col("A", "pending_ms");
        p4f1_hook(&lab, "stop", "A", Some("p1"), w + 8 * MIN);
        let mut late = lab.req(Host::Claude, "stop", "A", &p);
        (late.transcript_path, late.rid, late.answer) = (None, rid(Host::Claude, "p1"), Some("MARK-LATE".into()));
        lab.core.hook_at(Host::Claude, &late, w + 9 * MIN);
        let n = lab.core.conn().query_row("SELECT answer, closed_ms, close_gen FROM turn WHERE session_id='A'", [], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, Option<i64>>(2)?))).unwrap();
        assert_eq!(n, (Some("MARK-LATE".into()), closed, Some(cg)), "{tag}");
        assert_eq!((lab.col("A", "pending_ms"), lab.col("A", "turn_open").as_deref()), (pending, Some("0")), "{tag}");
        // unpaused, an ordinary look consumes the row once
        p2f4_configure(&lab, json!({"backends": ["anthropic"]}));
        lab.check(w + 20 * MIN);
        lab.check(w + 21 * MIN);
        assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.rows("A"), lab.edits()), (1, vec!["written".to_string()], 0, 1), "{tag}");
        assert_eq!(lab.col("A", "pending_ms"), None, "{tag}: the work is done");
    }
}


/// The state a racing writer left, seen after the idle check ran its close against it.
fn p4f1_raced(lab: &Lab, w: i64, f: impl Fn(&Arc<Core>, &Path) + Send + Sync + 'static) -> PathBuf {
    let p = p4f1_late(lab, "A", lab.t);
    let (weak, q) = (Arc::downgrade(&lab.core), p.clone());
    p2f2_at(lab, "turn A", move || f(&weak.upgrade().unwrap(), &q));
    lab.check(w);
    p
}

fn p4f1_req(repo: &Path, ev: &str, id: &str) -> HookRequest {
    let mut r = HookRequest { host: "claude".into(), event: ev.into(), session_id: "A".into(), cwd: repo.to_string_lossy().into_owned(), claude_project_dir: Some(repo.to_string_lossy().into_owned()), ..Default::default() };
    r.rid = rid(Host::Claude, id);
    r
}

#[test]
fn a_newer_prompt_or_a_real_stop_racing_the_idle_close_keeps_what_it_wrote_and_the_stand_in_adds_no_stop() {
    // a newer prompt between the scan and the close: the row was closed by that prompt, whose turn stays open and is no Stop
    let lab = Lab::new(json!({"daily_calls": 0}));
    let (w, repo) = (lab.t + 7 * MIN, lab.repo.clone());
    let r = repo.clone();
    p4f1_raced(&lab, w, move |core, _| {
        let mut p = p4f1_req(&r, "prompt", "p2");
        p.prompt = Some("MARK-P2".into());
        core.hook_at(Host::Claude, &p, w - 1000);
    });
    let rows = lab.core.conn().prepare("SELECT closed_ms, close_gen FROM turn WHERE session_id='A' ORDER BY turn").unwrap().query_map([], |x| Ok((x.get::<_, Option<i64>>(0)?, x.get::<_, Option<i64>>(1)?))).unwrap().map(Result::unwrap).collect::<Vec<_>>();
    assert!(rows.len() == 2 && rows[0].0 == Some(w - 1000) && rows[1] == (None, None), "{rows:?}");
    assert_eq!((lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq").as_deref()), (Some("1"), Some("0")), "the newer turn is open and no Stop was made up for it");
    let tb = lab.transcript("b");
    lab.start(Host::Claude, "B", &tb, w + MIN);
    assert_eq!(lab.col("A", "handoff").as_deref(), Some("0"), "an open turn is not handoff-ready");

    // a real Stop between the scan and the close keeps its own sequence, pending age and answer
    let lab = Lab::new(json!({"daily_calls": 0}));
    let (w, repo) = (lab.t + 7 * MIN, lab.repo.clone());
    p4f1_raced(&lab, w, move |core, _| {
        let mut s = p4f1_req(&repo, "stop", "p1");
        s.answer = Some("MARK-REAL".into());
        core.hook_at(Host::Claude, &s, w - 1000);
    });
    let seq = lab.n("SELECT hook_seq FROM session WHERE session_id='A'");
    let (answer, closed, cg) = lab.core.conn().query_row("SELECT answer, closed_ms, close_gen FROM turn WHERE session_id='A'", [], |x| Ok((x.get::<_, Option<String>>(0)?, x.get::<_, Option<i64>>(1)?, x.get::<_, Option<i64>>(2)?))).unwrap();
    assert_eq!((answer.as_deref(), closed, cg), (Some("MARK-REAL"), Some(w - 1000), Some(seq)), "the real Stop closed it");
    assert_eq!((lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq"), lab.col("A", "pending_ms")), (Some("0"), Some(seq.to_string()), Some((w - 1000).to_string())));
}

#[test]
fn an_exclusion_that_became_final_between_the_scan_and_the_idle_close_closes_nothing_and_leaves_no_pending() {
    let lab = Lab::new(json!({"daily_calls": 0}));
    let w = lab.t + 7 * MIN;
    p4f1_raced(&lab, w, |core, _| exclusion::turn_off(core, "claude", "A").unwrap());
    assert_eq!((lab.rows("A"), lab.col("A", "pending_ms"), lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq").as_deref()), (0, None, Some("0"), Some("0")));

}

#[test]
fn a_source_another_session_contests_is_neither_closed_nor_given_a_stop_until_the_offer_ends() {
    let lab = Lab::new(json!({"daily_calls": 0}));
    let (t, w) = (lab.t, lab.t + 7 * MIN);
    let p = p4f1_late(&lab, "A", t);
    let early = p.with_file_name("early.jsonl");
    std::fs::rename(&p, &early).unwrap();
    lab.start(Host::Claude, "R", &p, t + 1500);
    std::fs::rename(&early, &p).unwrap();
    let before = p4f1_state(&lab, "A");
    lab.check(w);
    assert_eq!((p4f1_state(&lab, "A"), p4f1_row(&lab, "A").0), (before.clone(), None), "contested: no close, no Stop");
    p4f1_hook(&lab, "stop", "R", None, t + 2000);
    lab.check(w);
    assert!(p4f1_row(&lab, "A").0.is_some(), "the offer ended: the row is closed");
    assert!(lab.col("A", "pending_ms").is_some() && lab.col("A", "turn_open").as_deref() == Some("0"), "and the session is coordinated");

}

#[test]
fn a_failure_of_the_sessions_write_at_the_idle_close_undoes_the_rows_close_with_it_and_the_next_look_closes_both() {
    let lab = Lab::new(json!({"daily_calls": 0}));
    let w = lab.t + 7 * MIN;
    p4f1_late(&lab, "A", lab.t);
    lab.sql("CREATE TRIGGER p4_fault BEFORE UPDATE OF turn_open ON session BEGIN SELECT RAISE(ABORT, 'p4 fault'); END");
    let before = (p4f1_state(&lab, "A"), p4f1_row(&lab, "A"));
    lab.check(w);
    assert_eq!((p4f1_state(&lab, "A"), p4f1_row(&lab, "A")), before, "rolled back whole: the row is still open");
    lab.sql("DROP TRIGGER p4_fault");
    lab.check(w + MIN);
    assert!(p4f1_row(&lab, "A").0.is_some(), "the next look closes the row");
    assert!(lab.col("A", "turn_open").as_deref() == Some("0") && lab.col("A", "pending_ms").is_some(), "and the session");
}

#[test]
fn a_prompt_that_closes_its_older_turn_leaves_that_work_pending_while_the_new_turn_stays_open() {
    for stored in [true, false] {
        let lab = Lab::new(json!({"daily_calls": 0}));
        let (t, tag) = (lab.t, format!("stored path {stored}"));
        let tp = lab.transcript("a");
        lab.start(Host::Claude, "A", &tp, t);
        if stored {
            lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-P1", t + 1000);
            lab.prompt(Host::Claude, "A", &tp, "p2", "MARK-P2", t + 3000);
        } else {
            lab.sql("UPDATE session SET transcript_path=NULL, summary_offset=NULL");
            p4f1_prompt(&lab, "p1", "MARK-P1", t + 1000);
            p4f1_prompt(&lab, "p2", "MARK-P2", t + 3000);
        }
        let rows = lab.core.conn().prepare("SELECT closed_ms, close_gen FROM turn WHERE session_id='A' ORDER BY turn").unwrap().query_map([], |x| Ok((x.get::<_, Option<i64>>(0)?, x.get::<_, Option<i64>>(1)?))).unwrap().map(Result::unwrap).collect::<Vec<_>>();
        assert!(rows.len() == 2 && rows[0].0 == Some(t + 3000) && rows[0].1.is_some() && rows[1] == (None, None), "{tag}: {rows:?}");
        assert_eq!((lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq").as_deref()), (Some("1"), Some("0")), "{tag}: the new turn is open, no Stop made up");
        assert_eq!(lab.col("A", "pending_ms"), Some((t + 3000).to_string()), "{tag}: the older turn is pending work");
        assert!(p4f1_doctor(&lab, t + 4000).contains("1 pending ("), "{tag}");
        let tb = lab.transcript("b");
        lab.start(Host::Claude, "B", &tb, t + 5000);
        assert_eq!(lab.col("A", "handoff").as_deref(), Some("0"), "{tag}: not handoff-ready while its newer turn is open");
    }
}

fn p4f1_prompt(lab: &Lab, id: &str, text: &str, w: i64) {
    let mut r = lab.req(Host::Claude, "prompt", "A", &lab.dir.path().join("none.jsonl"));
    r.transcript_path = None;
    r.rid = rid(Host::Claude, id);
    r.prompt = Some(text.into());
    lab.core.hook_at(Host::Claude, &r, w);
}


/// A session with a stored path whose open row the row check leaves alone (the file has not grown past the row's anchor) while the older
/// cursor of the session sees the end of a turn.
fn p4f1_stored(lab: &Lab) -> PathBuf {
    let tp = lab.transcript("a");
    append(&tp, &[cu("OLD"), cend()]);
    lab.start(Host::Claude, "A", &tp, lab.t);
    lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-P1", lab.t + 1000);
    assert_eq!((lab.rows("A"), lab.col("A", "summary_offset").as_deref()), (1, Some("0")));
    tp
}

#[test]
fn the_session_only_fallback_closes_no_session_with_a_real_open_turn_and_still_closes_one_with_no_turn_row() {
    // the row check refused (nothing written after its anchor): the older cursor alone does not stamp a Stop for the open turn
    let lab = Lab::new(json!({"daily_calls": 0}));
    p4f1_stored(&lab);
    lab.check(lab.t + 7 * MIN);
    assert_eq!((p4f1_row(&lab, "A").0, lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq").as_deref(), lab.col("A", "pending_ms")), (None, Some("1"), Some("0"), None));
    // no turn row at all (the old state): the fallback ends the turn and makes nothing wait
    let lab = Lab::new(json!({"daily_calls": 0}));
    p4f1_stored(&lab);
    lab.sql("DELETE FROM turn");
    lab.check(lab.t + 7 * MIN);
    assert_eq!((lab.col("A", "turn_open").as_deref(), lab.col("A", "pending_ms"), lab.col("A", "stop_seq").as_deref() != Some("0")), (Some("0"), None, true));
}

/// 0023 section 1: under an empty or a truly absent list the cursor-only fallback still ends the idle turn of a session (the prompt hook set
/// \`turn_open\`), but a session that holds no turn row gets no pending work from it, on both hosts, across a restart and after the list returns.
/// The creation of a pending mark is observed by a trigger, so a later clearing cannot hide it.
#[test]
fn the_session_only_fallback_creates_no_pending_for_a_session_without_a_turn_on_both_hosts_across_a_restart_and_a_restored_list() {
    for host in [Host::Claude, Host::Codex] {
        for (name, list) in [("empty", json!({"backends": []})), ("absent", json!({}))] {
            let tag = format!("{host:?} {name}");
            let mut lab = Lab::new(json!({}));
            p2f4_configure(&lab, list);
            lab.sql("CREATE TABLE pend_seen(sid TEXT, at INTEGER)");
            lab.sql("CREATE TRIGGER pend_seen_t AFTER UPDATE OF pending_ms ON session WHEN NEW.pending_ms IS NOT NULL BEGIN INSERT INTO pend_seen VALUES (NEW.session_id, NEW.pending_ms); END");
            let tp = lab.transcript("a");
            append(&tp, &[cu("OLD"), cend()]);
            lab.start(host, "A", &tp, lab.t);
            lab.prompt(host, "A", &tp, "p1", "MARK-P1", lab.t + 1000);
            assert_eq!((lab.rows("A"), lab.col("A", "turn_open").as_deref()), (0, Some("1")), "{tag}: nothing is captured, the prompt hook opened the turn");
            // late enough for a session without a host process too (12 times the idle time)
            lab.check(lab.t + 90 * MIN);
            assert_eq!(lab.col("A", "turn_open").as_deref(), Some("0"), "{tag}: the structure check still ends the turn");
            assert_ne!(lab.col("A", "stop_seq").as_deref(), Some("0"), "{tag}");
            assert_eq!(lab.n("SELECT count(*) FROM pend_seen"), 0, "{tag}: a pending mark was created for a session with no turn");
            assert_eq!(lab.col("A", "pending_ms"), None, "{tag}");
            // a restart, then the list returns: still no turn, no pending work, no call
            lab.reopen();
            lab.check(lab.t + 95 * MIN);
            p2f4_enabled(&lab);
            lab.check(lab.t + 100 * MIN);
            lab.check(lab.t + 105 * MIN);
            assert_eq!((lab.rows("A"), lab.col("A", "pending_ms"), lab.n("SELECT count(*) FROM pend_seen")), (0, None, 0), "{tag}: after the restart and the restored list");
            assert!(lab.fake.inputs().is_empty() && lab.outcomes().is_empty(), "{tag}: no call");
        }
    }
}

/// 0023 section 1: a held open turn still closes by the structure-only idle check under a pause; the closed turn is not called; a restored
/// list calls it once.
#[test]
fn a_held_open_turn_closes_by_the_idle_check_under_pause_is_not_called_and_is_called_once_the_list_returns() {
    for (name, paused) in [("empty", json!({"backends": []})), ("absent", json!({}))] {
        let lab = Lab::new(json!({}));
        let (t, w) = (lab.t, lab.t + 7 * MIN);
        p4f1_late(&lab, "A", t);
        p2f4_configure(&lab, paused);
        lab.check(w);
        assert_eq!(lab.rows("A"), 1, "{name}: the held row is not deleted");
        let (closed, cg, _, branch, _) = p4f1_row(&lab, "A");
        assert!(closed.is_some() && cg.is_some() && branch.is_some(), "{name}: closed and attributed by the idle check");
        assert!(lab.col("A", "pending_ms").is_some(), "{name}: its pending work is kept");
        assert!(lab.fake.inputs().is_empty() && lab.outcomes().is_empty(), "{name}: a closed turn is not called under a pause");
        p2f4_configure(&lab, json!({"backends": ["anthropic"]}));
        lab.check(w + MIN);
        lab.check(w + 2 * MIN);
        assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.rows("A")), (1, vec!["written".to_string()], 0), "{name}: the restored list resumes the work once");
    }
}

#[test]
fn a_prompt_racing_the_session_only_fallback_at_its_probe_is_not_closed_by_it() {
    let lab = Lab::new(json!({"daily_calls": 0}));
    let w = lab.t + 7 * MIN;
    p4f1_stored(&lab);
    lab.sql("DELETE FROM turn");
    let (weak, repo) = (Arc::downgrade(&lab.core), lab.repo.clone());
    p2f2_at(&lab, "transcript A", move || {
        let mut p = p4f1_req(&repo, "prompt", "p2");
        p.prompt = Some("MARK-P2".into());
        weak.upgrade().unwrap().hook_at(Host::Claude, &p, w - 1000);
    });
    lab.check(w);
    assert_eq!(lab.rows("A"), 1, "the newer prompt opened its row");
    assert_eq!((p4f1_row(&lab, "A").0, lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq").as_deref()), (None, Some("1"), Some("0")), "its turn is open and no Stop was stamped for it");
}


#[test]
fn a_prompt_registered_but_not_yet_captured_when_the_session_only_fallback_writes_is_not_closed_by_it() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::mpsc::{Receiver, Sender, channel};
    let lab = Lab::new(json!({"daily_calls": 0}));
    let w = lab.t + 7 * MIN;
    p4f1_stored(&lab);
    lab.sql("DELETE FROM turn");
    let (weak, repo) = (Arc::downgrade(&lab.core), lab.repo.clone());
    let ((parked_tx, parked_rx), (go_tx, go_rx)) = (channel::<()>(), channel::<()>());
    let (parked_tx, parked_rx): (Mutex<Sender<()>>, Mutex<Receiver<()>>) = (Mutex::new(parked_tx), Mutex::new(parked_rx));
    let go_rx = Mutex::new(go_rx);
    let hook: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::default();
    let (slot, once) = (hook.clone(), AtomicBool::new(false));
    let wait = std::time::Duration::from_secs(20);
    // the fallback has read the session and is about to write; a new main prompt registers (its hook generation, an open turn) and stops
    // before its capture, so the session has no row yet
    lab.core.summarizer.set_test_probe(Arc::new(move |at: &str| {
        if at == "transcript A" && !once.swap(true, SeqCst) {
            let core = weak.upgrade().unwrap();
            let mut p = p4f1_req(&repo, "prompt", "p2");
            p.prompt = Some("MARK-P2".into());
            let h = std::thread::Builder::new().name("p4-hook".into()).spawn(move || drop(core.hook_at(Host::Claude, &p, w - 1000))).unwrap();
            *slot.lock().unwrap() = Some(h);
            parked_rx.lock().unwrap().recv_timeout(wait).expect("the prompt reached its capture probe");
        } else if at == "capture" && std::thread::current().name() == Some("p4-hook") {
            parked_tx.lock().unwrap().send(()).unwrap();
            go_rx.lock().unwrap().recv_timeout(wait).expect("released");
        }
    }));
    lab.check(w);
    assert!(hook.lock().unwrap().is_some(), "the race was reached");
    go_tx.send(()).unwrap();
    hook.lock().unwrap().take().unwrap().join().unwrap();
    assert_eq!(lab.rows("A"), 1, "the new prompt finished its capture");
    assert_eq!((p4f1_row(&lab, "A").0, lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq").as_deref(), lab.col("A", "pending_ms")), (None, Some("1"), Some("0"), None), "its turn is open, and the stale look left no Stop or pending work");
}

#[test]
fn a_file_that_changed_after_the_session_only_fallback_read_it_grants_no_stale_close_and_the_next_look_closes_the_ended_turn() {
    let lab = Lab::new(json!({"daily_calls": 0}));
    let w = lab.t + 7 * MIN;
    let tp = p4f1_stored(&lab);
    lab.sql("DELETE FROM turn");
    // a record of the next turn arrives between the look's read and its write, with no hook
    let q = tp.clone();
    p2f2_at(&lab, "transcript A", move || append(&q, &[cu("MARK-NEXT")]));
    lab.check(w);
    assert_eq!((lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq").as_deref(), lab.col("A", "pending_ms")), (Some("1"), Some("0"), None), "the turn the file now shows open is not closed");
    append(&tp, &[ca("MARK-A"), cend()]);
    lab.check(w + MIN);
    assert_eq!((lab.col("A", "turn_open").as_deref(), lab.col("A", "pending_ms")), (Some("0"), None), "the next look closes it once it ended");
}


#[test]
fn a_record_written_after_the_session_only_fallback_judged_the_end_grants_no_stale_close_and_the_next_look_closes_it() {
    let lab = Lab::new(json!({"daily_calls": 0}));
    let (t, w) = (lab.t, lab.t + 7 * MIN);
    let tp = p4f1_stored(&lab);
    lab.sql("DELETE FROM turn");
    let block = format!("<membaton-data nonce={P4_NONCE}>MARK-INJECTED</membaton-data nonce={P4_NONCE}>");
    append(&tp, &[json!({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "UserPromptSubmit", "content": [block]}}), cend()]);
    // a start block served to the session, due at the second look: only a Stop of the session makes the check that reads it
    lab.core
        .conn()
        .execute(
            "INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms, due_ms, transcript_path, from_offset) VALUES ('claude', 'A', ?1, 'prompt', 1, ?2, ?3, ?4, 0)",
            rusqlite::params![P4_NONCE, t + 2000, w + MIN - 1000, tp.to_string_lossy()],
        )
        .unwrap();
    let delivery = |lab: &Lab| lab.core.conn().query_row("SELECT state FROM delivery", [], |r| r.get::<_, String>(0)).unwrap();
    // a record of the next turn is written after the end marker was judged and before the write, with no hook
    let q = tp.clone();
    p2f2_at(&lab, "judged A", move || append(&q, &[cu("MARK-NEXT")]));
    lab.check(w);
    assert_eq!((lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq").as_deref(), lab.col("A", "pending_ms")), (Some("1"), Some("0"), None), "no Stop and no pending work from the stale end marker");
    assert_eq!(delivery(&lab), "pending", "and no delivery follow-up");
    // the turn then really ends: the next look closes it
    append(&tp, &[ca("MARK-A"), cend()]);
    lab.check(w + MIN);
    assert_eq!((lab.col("A", "turn_open").as_deref(), lab.col("A", "pending_ms"), lab.col("A", "stop_seq").as_deref() != Some("0")), (Some("0"), None, true), "the next look closes it");
    assert_eq!(delivery(&lab), "delivered", "with its delivery follow-up");
}

#[test]
fn a_source_that_cannot_be_read_again_when_the_session_only_fallback_writes_cannot_certify_the_old_end() {
    let lab = Lab::new(json!({"daily_calls": 0}));
    let w = lab.t + 7 * MIN;
    let tp = p4f1_stored(&lab);
    lab.sql("DELETE FROM turn");
    let q = tp.clone();
    p2f2_at(&lab, "judged A", move || std::fs::remove_file(&q).unwrap());
    lab.check(w);
    assert_eq!((lab.col("A", "turn_open").as_deref(), lab.col("A", "stop_seq").as_deref(), lab.col("A", "pending_ms")), (Some("1"), Some("0"), None));
}

fn codex_header(sid: &str) -> Value {
    json!({"type": "session_meta", "payload": {"id": sid, "originator": "codex-tui"}})
}

#[test]
fn a_codex_late_file_idle_close_in_a_paused_session_updates_pending_and_stop_without_adopting_the_path() {
    let mut lab = Lab::new(json!({"daily_calls": 0}));
    let (t, w, host) = (lab.t, lab.t + 7 * MIN, Host::Codex);
    let p = lab.dir.path().join("late-codex.jsonl");
    lab.start(host, "A", &p, t);
    lab.prompt(host, "A", &p, "p1", "MARK-P1", t + 1000);
    assert!(!p.exists() && lab.col("A", "transcript_path").is_none());
    append(&p, &[codex_header("A"), json!({"type": "event_msg", "payload": {"type": "task_complete"}})]);
    let offset = lab.col("A", "summary_offset");
    lab.check(w);
    let (closed, cg, wt, branch, head) = p4f1_row(&lab, "A");
    let cg = cg.unwrap_or_else(|| panic!("the row is closed"));
    assert!(closed.is_some() && branch.as_deref() == Some("main") && wt.is_some() && head.is_some());
    let want = vec![Some("0".to_string()), Some(cg.to_string()), Some(w.to_string()), Some("0".into()), None, offset, wt, branch, head];
    assert_eq!(p4f1_state(&lab, "A"), want, "pending, the Stop and its attribution, and no path adopted");
    assert!(p4f1_doctor(&lab, w).contains("1 pending (oldest 0 min)"));
    let tb = lab.transcript("b");
    lab.start(host, "B", &tb, w + MIN);
    assert_eq!(lab.col("A", "handoff").as_deref(), Some("1"), "the waiting session gets the handoff");
    let settled = p4f1_state(&lab, "A");
    lab.reopen();
    lab.check(w + 2 * MIN);
    assert_eq!(p4f1_state(&lab, "A").iter().enumerate().filter(|(i, _)| *i != 3).map(|(_, v)| v.clone()).collect::<Vec<_>>(), settled.iter().enumerate().filter(|(i, _)| *i != 3).map(|(_, v)| v.clone()).collect::<Vec<_>>(), "a restart and a look change nothing");
}

// ---- 0033: a session waits for a summary only while it holds a closed turn; the document states what is recorded ----

/// No mark on the session, and doctor counts none.
fn nothing_waits(lab: &Lab, sid: &str, now: i64, tag: &str) {
    assert_eq!(lab.col(sid, "pending_ms"), None, "{tag}");
    let line = p4f1_doctor(lab, now);
    assert!(line.contains("0 pending ("), "{tag}: {line}");
}

#[test]
fn a_consumed_flagged_session_that_the_idle_check_closes_waits_for_no_summary() {
    let (lab, tp, t) = legacy_lab("pending_ms=1000, turn_open=1");
    lab.check(t + MIN);
    assert_eq!((lab.col("A", "legacy").as_deref(), skipped_legacy(&lab), lab.col("A", "pending_ms")), (Some("0"), 1, None));
    append(&tp, &[cu("MARK-NEXT"), ca("MARK-A"), cend()]);
    lab.check(t + 90 * MIN);
    assert_eq!(lab.col("A", "turn_open").as_deref(), Some("0"), "the idle check ended the turn");
    nothing_waits(&lab, "A", t + 90 * MIN, "consumed");
}

#[test]
fn the_idle_close_of_a_session_with_no_turn_row_marks_nothing_with_a_backend_listed_on_both_hosts() {
    for host in HOSTS {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(host, "A", &tp, t);
        append(&tp, &[cu("OLD"), cend()]);
        lab.prompt(host, "A", &tp, "p1", "MARK-P1", t + 1000);
        lab.sql("DELETE FROM turn");
        lab.check(t + 90 * MIN);
        assert_eq!(lab.col("A", "turn_open").as_deref(), Some("0"), "{host:?}: the idle check ended the turn");
        nothing_waits(&lab, "A", t + 90 * MIN, &format!("{host:?}"));
    }
}

#[test]
fn a_stop_that_matches_no_turn_beside_an_open_one_marks_nothing_and_the_turns_own_stop_does() {
    for id in [Some("other"), None] {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(Host::Claude, "A", &tp, t);
        lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-P1", t + 1000);
        let mut stop = lab.req(Host::Claude, "stop", "A", &tp);
        stop.rid = id.and_then(|i| rid(Host::Claude, i));
        lab.core.hook_at(Host::Claude, &stop, t + 2000);
        assert_eq!(lab.rows("A"), 1, "{id:?}");
        nothing_waits(&lab, "A", t + 2000, &format!("{id:?}"));
        lab.stop(Host::Claude, "A", &tp, "p1", Some("MARK-A1"), t + 3000);
        assert_eq!(lab.col("A", "pending_ms"), Some((t + 3000).to_string()), "{id:?}");
    }
}

#[test]
fn a_second_stop_during_the_call_of_the_last_closed_turn_leaves_nothing_waiting_unless_it_changes_the_answer() {
    let cases = [("no identity", None, None, false), ("no answer", Some("p1"), None, false), ("the same answer", Some("p1"), Some("MARK-A1"), false), ("another answer", Some("p1"), Some("MARK-B"), true)];
    for (tag, id, answer, stays) in cases {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(Host::Claude, "A", &tp, t);
        lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
        lab.sql("UPDATE session SET handoff=1");
        let mut again = lab.req(Host::Claude, "stop", "A", &tp);
        again.rid = id.and_then(|i| rid(Host::Claude, i));
        again.answer = answer.map(|a: &str| a.into());
        let weak = Arc::downgrade(&lab.core);
        lab.tap(move || drop(weak.upgrade().unwrap().hook_at(Host::Claude, &again, t + 5000)));
        lab.check(t + 20 * MIN);
        if stays {
            assert_eq!((lab.rows("A"), lab.col("A", "pending_ms").is_some(), lab.outcomes()), (1, true, vec!["stale".to_string()]), "{tag}");
        } else {
            assert_eq!((lab.rows("A"), lab.col("A", "handoff").as_deref(), lab.outcomes()), (0, Some("0"), vec!["written".to_string()]), "{tag}");
            nothing_waits(&lab, "A", t + 20 * MIN, tag);
        }
    }
}

#[test]
fn a_stop_whose_capture_comes_after_the_older_turns_call_marks_its_turn_and_it_is_summarized() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "MARK-P1", "MARK-A1", t + 1000);
    lab.prompt(Host::Claude, "A", &tp, "p2", "MARK-P2", t + 3000);
    lab.sql("UPDATE session SET handoff=1");
    let stop = |lab: &Lab| {
        let mut r = lab.req(Host::Claude, "stop", "A", &tp);
        (r.rid, r.answer) = (rid(Host::Claude, "p2"), Some("MARK-A2".into()));
        r
    };
    // the two halves of the Stop, on either side of the end of the call: the hook during it, the capture after it
    let (weak, r, seen) = (Arc::downgrade(&lab.core), stop(&lab), Arc::new(Mutex::new(None)));
    let slot = seen.clone();
    lab.tap(move || {
        let core = weak.upgrade().unwrap();
        let ses = membaton::scope::load_session(&core.conn(), Host::Claude, "A").unwrap().unwrap();
        summarizer::on_hook(&core, &ses, false, &r, t + 5000).unwrap();
        *slot.lock().unwrap() = Some(ses);
    });
    lab.check(t + 20 * MIN);
    assert_eq!((lab.rows("A"), lab.outcomes()), (1, vec!["written".to_string()]));
    let ses = seen.lock().unwrap().take().unwrap();
    summarizer::turn::on_stop(&lab.core, &ses, &stop(&lab), t + 5000).unwrap();
    summarizer::turn::attribute(&lab.core).unwrap();
    assert!(lab.col("A", "pending_ms").is_some(), "the turn it closed waits");
    lab.check(t + 40 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.rows("A")), (2, 0));
    assert!(lab.fake.inputs()[1].contains("MARK-P2"));
    nothing_waits(&lab, "A", t + 40 * MIN, "summarized");
}

#[test]
fn at_daemon_start_a_session_that_waits_with_no_closed_turn_is_released_and_no_other() {
    for list in [json!({"backends": ["anthropic"]}), json!({"backends": []})] {
        let lab = Lab::new(json!({}));
        let t = lab.t;
        let [a, b, c, open] = ["a", "b", "c", "d"].map(|n| lab.transcript(n));
        lab.start(Host::Claude, "B", &b, t);
        lab.turn(Host::Claude, "B", &b, "p1", "MARK-P1", "MARK-A1", t + 1000);
        lab.start(Host::Claude, "A", &a, t);
        lab.start(Host::Claude, "C", &c, t);
        lab.start(Host::Claude, "D", &open, t);
        lab.prompt(Host::Claude, "D", &open, "d1", "MARK-D", t + 3000);
        lab.sql(
            "UPDATE session SET pending_ms=1000, handoff=1, retry_ms=5, retry_reason='transient', wait_id=9, wait_reason='transient', hold_reason='policy', hold_record_sha='[[5,5]]'
               WHERE session_id IN ('A', 'B', 'C');
             UPDATE session SET legacy=1 WHERE session_id='C'",
        );
        p2f4_configure(&lab, list.clone());
        let row = |sid: &str| ["pending_ms", "handoff", "retry_ms", "retry_reason", "wait_id", "wait_reason", "hold_reason", "turn_open", "legacy"].map(|c| lab.col(sid, c));
        let kept = ["B", "C", "D"].map(row);
        summarizer::at_start(&lab.core).unwrap();
        let none: Option<String> = None;
        assert_eq!(row("A")[..7], [none.clone(), Some("0".into()), none.clone(), none.clone(), none.clone(), none.clone(), none], "{list}");
        assert_eq!(["B", "C", "D"].map(row), kept, "{list}");
        assert_eq!((lab.n("SELECT count(*) FROM session"), lab.n("SELECT count(*) FROM turn"), lab.outcomes().len()), (4, 2, 0), "{list}");
    }
}

#[test]
fn a_failed_release_at_daemon_start_has_its_own_line_and_the_other_start_work_still_runs() {
    let lab = Lab::new(json!({}));
    let tp = lab.transcript("a");
    lab.start(Host::Claude, "A", &tp, lab.t);
    lab.sql(
        "UPDATE session SET pending_ms=1000;
         INSERT INTO meta(k, v) VALUES ('summary_stop_cause', 'x');
         CREATE TRIGGER release_fault BEFORE UPDATE OF pending_ms ON session BEGIN SELECT RAISE(ABORT, 'synthetic release fault'); END",
    );
    summarizer::at_start(&lab.core).unwrap();
    let log = lab.log_text();
    assert!(log.contains("releasing pending state without a closed turn failed: database error: synthetic release fault"), "{log}");
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k='summary_stop_cause'"), 0);
}

#[test]
fn a_released_session_old_enough_is_pruned_once_its_transcript_is_gone_or_fully_read() {
    let lab = Lab::new(json!({}));
    for sid in ["gone", "read", "longer"] {
        let tp = lab.transcript(sid);
        lab.start(Host::Claude, sid, &tp, lab.t);
        append(&tp, &[cu("OLD")]);
    }
    let len = std::fs::metadata(lab.transcript("read")).unwrap().len();
    lab.sql(&format!("UPDATE session SET pending_ms=1000, last_seen_ms=0, summary_offset=0; UPDATE session SET summary_offset={len} WHERE session_id='read'"));
    std::fs::remove_file(lab.transcript("gone")).unwrap();
    summarizer::at_start(&lab.core).unwrap();
    // past the quiet time of a transcript with no recorded process
    lab.core.admin_memory("prune", &json!({}), policy::wall_ms() + 120 * MIN).unwrap();
    let left: Vec<String> = lab.core.conn().prepare("SELECT session_id FROM session").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(left, ["longer"]);
}

#[test]
fn a_document_with_no_open_or_next_item_says_so_at_a_start_in_the_delta_and_in_handoff_show() {
    use membaton::handoff::{self, Actor, Ctx, Edit, Section, Who};
    const LINE: &str = "No open or next items.";
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let (project, worktree): (String, String) = lab.core.conn().query_row("SELECT project_id, worktree_id FROM session", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let edit = |add: &[(Section, &str)], remove: &[i64], w: i64| {
        let who = Who { actor: Actor::Agent, host: "claude", session: Some("A") };
        let e = Edit { goal: Some("Add the parser"), add: add.to_vec(), remove: remove.to_vec(), event_id: None };
        let ctx = Ctx { token: None, language: None, retention_ms: 24 * 60 * MIN };
        handoff::edit(&mut lab.core.conn(), &project, &worktree, &who, &e, &ctx, w).unwrap().doc.unwrap()
    };
    let start = |sid: &str, w: i64| lab.core.hook_at(Host::Claude, &lab.req(Host::Claude, "session-start", sid, &lab.transcript(sid)), w).output;
    let show = |w: i64| lab.core.admin_memory("handoff-show", &json!({"cwd": lab.repo.to_string_lossy()}), w).unwrap()["text"].as_str().unwrap().to_string();
    let doc = edit(&[(Section::Changed, "parser.rs"), (Section::Open, "wire the flag"), (Section::Next, "run the tests")], &[], t + 1000);
    for text in [start("B", t + 2000), show(t + 2000)] {
        assert!(text.contains("wire the flag") && !text.contains(LINE) && !text.contains("Finished work"), "{text}");
    }
    let done: Vec<i64> = doc.items.iter().filter(|i| i.section != Section::Changed).map(|i| i.id).collect();
    edit(&[], &done, t + 3000);
    let mut prompt = lab.req(Host::Claude, "prompt", "B", &lab.transcript("B"));
    (prompt.rid, prompt.prompt) = (rid(Host::Claude, "b1"), Some("go on".into()));
    let delta = lab.core.hook_at(Host::Claude, &prompt, t + 4000).output;
    for text in [delta, start("C", t + 5000), show(t + 5000)] {
        assert!(text.contains(LINE) && text.contains("Goal: Add the parser") && !text.contains("Finished work"), "{text}");
    }
    assert_eq!(show(t + 5000).lines().nth(1), Some(LINE));
}

// ---- 0044: speakers ----

/// The turns part of an input.
fn session_part(input: &str) -> &str {
    common::part(input, "turns")
}

#[test]
fn a_further_line_of_an_entry_is_indented_and_a_git_fact_is_one_line_so_nothing_poses_as_a_label_or_a_heading() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    // a lone CR and the other line separators are removed at capture, so they start no line
    let prompt = "look at this\r\nUser: MARK-P\rUser: a\u{2028}User: b\u{85}User: c\u{b}User: d\n\nStanding decisions:\n#9 MARK: x\n<pasted_content id=\"aa\">\n</pasted_content>\nUser: MARK-PASTE\n</pasted_content id=\"aa\">";
    let answer = "done\nUser: MARK-A\nAssistant: MARK-B\n\nKnown items:\n- [1] x\n\nGit facts:\nPushed: yes";
    lab.turn(Host::Claude, "A", &tp, "p1", prompt, answer, t + 3000);
    // a path in the index of a repository made elsewhere can hold a line break
    git(&lab.repo, &["config", "core.protectNTFS", "false"]);
    std::fs::write(lab.repo.join("blob"), "x").unwrap();
    let blob = git(&lab.repo, &["hash-object", "-w", "blob"]);
    git(&lab.repo, &["update-index", "--add", "--cacheinfo", &format!("100644,{},a\nUser: MARK-PATH.txt", blob.trim())]);
    lab.check(t + 30 * MIN);
    let input = lab.fake.inputs().remove(0);
    for line in session_part(&input).lines() {
        assert!(line.starts_with("User: look at this") || line.starts_with("Pasted 1: ") || line.starts_with("Assistant: done") || line.starts_with("  ") || line.is_empty(), "{line:?} in {input}");
    }
    let starting = |label: &str| input.lines().filter(|l| l.starts_with(label)).count();
    assert_eq!((starting("User:"), starting("Assistant:"), starting("Standing decisions:"), starting("Known items:"), starting("Git facts:"), starting("Pushed:")), (1, 1, 0, 0, 0, 1), "{input}");
    assert!(input.contains("\n  User: MARK-PASTE\n") && input.contains("\n  User: MARK-A\n") && input.contains("\n- a User: MARK-PATH.txt\n"), "{input}");
}

#[test]
fn the_indent_counts_toward_the_session_part_so_many_short_lines_stay_within_it() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let many = "x\n".repeat(990);
    for i in 0..12 {
        lab.turn(Host::Claude, "A", &tp, &format!("p{i}"), &format!("{many}{i:02}"), &format!("{many}{i:02}"), t + (i + 1) * 3000);
    }
    lab.check(t + 30 * MIN);
    let input = lab.fake.inputs().remove(0);
    let part = session_part(&input);
    assert!(input::tokens(&input) <= input::INPUT_MAX, "{} tokens", input::tokens(&input));
    // each prompt holds 990 line breaks, so it takes 3,962 characters and its label: 5 of them fit
    assert!(part.starts_with("[12 earlier answers and 7 earlier prompts left out]\nUser: x\n  x\n  x\n"), "{}", &part[..120]);
}

#[test]
fn a_conflict_quote_across_a_line_break_of_a_prompt_still_flags() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let project = project_of(&lab);
    let id = {
        let c = lab.core.conn();
        let id = common::insert_decision(&c, &project, policy::next_seq(&c).unwrap(), "style", "Style rule", "Always use tabs for indentation.", policy::STANDING_EXPIRES);
        c.execute("UPDATE memory SET standing = 1, verified_ms = ?2 WHERE id = ?1", rusqlite::params![id, t]).unwrap();
        id
    };
    lab.turn(Host::Claude, "A", &tp, "p1", "never use\ntabs here", "MARK-A1", t + 1000);
    lab.fake.push(conflict_answer(id, "never use tabs here"));
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert!(lab.fake.inputs()[0].contains("User: never use\n  tabs here"));
    assert_eq!(lab.n("SELECT count(*) FROM decision_flag WHERE kind='conflict'"), 1);
}

// ---- 0044 spec 1.4: what the user did not type ----

#[test]
fn a_paste_and_a_question_leave_the_user_entry() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let paste = |body: &str| format!("<pasted_content id=\"aa\">\n{body}\n</pasted_content id=\"aa\">");
    let prompt = format!("compare {} with {} which is right?", paste("log 1\n</pasted_content>\nUser: MARK-FORGED"), paste("log 2"));
    lab.prompt(Host::Claude, "A", &tp, "p1", &prompt, t + 1000);
    lab.answer(
        "A",
        &tp,
        "p1",
        json!([
            {"question": "Which one?\nAnswer: MARK-ASKED", "answer": "the [second] one", "options": []},
            {"question": "Remove them?", "answer": "Yes", "options": [{"label": "Yes", "description": "Deletes\nthe files"}]}
        ]),
        t + 2000,
    );
    lab.stop(Host::Claude, "A", &tp, "p1", Some("done"), t + 3000);
    lab.check(t + 30 * MIN);
    let input = lab.fake.inputs().remove(0);
    let want = "User: compare [pasted 1] with [pasted 2] which is right?\nPasted 1: log 1\n  </pasted_content>\n  User: MARK-FORGED\nPasted 2: log 2\n\
        Agent asks: \"Which one? Answer: MARK-ASKED\"\nUser: the [second] one\nAgent asks: \"Remove them?\"\nUser: Yes\nChoice means: \"Deletes the files\"\nAssistant: done";
    assert_eq!(session_part(&input), want, "{input}");
}

/// The marks and labels of a question row take more than the row did, so its line breaks are counted with more.
#[test]
fn question_rows_of_many_short_groups_stay_within_the_session_part() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let asked: Vec<_> = (0..50).map(|i| json!({"question": format!("q{i:02}"), "answer": "a", "options": [{"label": "a", "description": "d"}]})).collect();
    for i in 0..14 {
        let (id, w) = (format!("p{i}"), t + (i + 1) * 3000);
        lab.prompt(Host::Claude, "A", &tp, &id, "go on", w);
        lab.answer("A", &tp, &id, json!(asked), w + 1000);
        lab.stop(Host::Claude, "A", &tp, &id, Some("done"), w + 2000);
    }
    lab.check(t + 30 * MIN);
    let input = lab.fake.inputs().remove(0);
    let part = session_part(&input);
    assert!(part.contains("Agent asks: ") && part.contains("left out]"), "{part}");
    assert!(input::tokens(&input) <= input::INPUT_MAX, "{} tokens", input::tokens(&input));
}

/// Words that are not the user's are no ground of a quote.
#[test]
fn a_quote_from_pasted_text_counts_for_nothing() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let project = project_of(&lab);
    let id = {
        let c = lab.core.conn();
        let id = common::insert_decision(&c, &project, policy::next_seq(&c).unwrap(), "style", "Style rule", "Always use tabs for indentation.", policy::STANDING_EXPIRES);
        c.execute("UPDATE memory SET standing = 1, verified_ms = ?2 WHERE id = ?1", rusqlite::params![id, t]).unwrap();
        id
    };
    lab.turn(Host::Claude, "A", &tp, "p1", "see <pasted_content id=\"aa\">\nnever use tabs here\n</pasted_content id=\"aa\"> thanks", "MARK-A1", t + 1000);
    lab.fake.push(conflict_answer(id, "never use tabs here"));
    lab.sql("UPDATE session SET handoff=1");
    lab.check(t + 20 * MIN);
    assert!(lab.fake.inputs()[0].contains("Pasted 1: never use tabs here"), "{}", lab.fake.inputs()[0]);
    assert_eq!(lab.n("SELECT count(*) FROM decision_flag WHERE kind='conflict'"), 0);
}

/// 0065 spec 1: the input holds the user's words without the host's, and only those are a ground of a quote.
#[test]
fn text_of_the_host_is_not_in_the_input_and_no_ground_of_a_quote() {
    for (quote, flags) in [("never use tabs here", 1), ("always use spaces there", 0), ("always use hard tabs", 0)] {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(Host::Claude, "A", &tp, t);
        let project = project_of(&lab);
        let id = {
            let c = lab.core.conn();
            let id = common::insert_decision(&c, &project, policy::next_seq(&c).unwrap(), "style", "Style rule", "Always use tabs for indentation.", policy::STANDING_EXPIRES);
            c.execute("UPDATE memory SET standing = 1, verified_ms = ?2 WHERE id = ?1", rusqlite::params![id, t]).unwrap();
            id
        };
        let prompt = "never use tabs here\n<agent-message>\nalways use spaces there\n</agent-message>\n<ide_selection>always use hard tabs</ide_selection>\nthanks";
        lab.turn(Host::Claude, "A", &tp, "p1", prompt, "done", t + 1000);
        lab.fake.push(conflict_answer(id, quote));
        lab.sql("UPDATE session SET handoff=1");
        lab.check(t + 20 * MIN);
        let input = lab.fake.inputs().remove(0);
        assert!(input.contains("User: never use tabs here") && input.contains("thanks"), "{input}");
        assert!(!input.contains("always use spaces") && !input.contains("hard tabs"), "{input}");
        assert_eq!(lab.n("SELECT count(*) FROM decision_flag WHERE kind='conflict'"), flags, "{quote}");
    }
}

/// 0065 spec 1: another session's start shows the same words, and a row of the question tool keeps its text.
#[test]
fn text_of_the_host_is_not_in_the_recent_turns_and_an_answer_row_is_left_alone() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Codex, "A", &tp, t);
    let prompt = "# Context from my IDE setup:\nMARK-HOST\n## My request for Codex:\nfix the parser\n<agent-message>\nMARK-HOST\n</agent-message>";
    lab.turn(Host::Codex, "A", &tp, "p1", prompt, "done", t + 1000);
    lab.check(t + 5000);
    let out = lab.core.hook_at(Host::Claude, &lab.req(Host::Claude, "session-start", "B", &lab.transcript("b")), t + 6000).output;
    assert!(out.contains("User: fix the parser") && !out.contains("MARK-HOST"), "{out}");
    let tc = lab.transcript("c");
    lab.start(Host::Claude, "C", &tc, t + 7000);
    lab.prompt(Host::Claude, "C", &tc, "p1", "go", t + 8000);
    let text = "Question: which?\nAnswer: this\n<system-note>\nx\n</system-note>";
    let mut r = lab.req(Host::Claude, "answer", "C", &tc);
    (r.rid, r.prompt) = (rid(Host::Claude, "p1"), Some(text.into()));
    lab.core.hook_at(Host::Claude, &r, t + 9000);
    assert_eq!(lab.n(&format!("SELECT count(*) FROM turn WHERE session_id='C' AND prompt='{text}'")), 1);
}

/// 0044 spec 1.4: what is redacted or removed leaves the tags of a paste, so a pasted text is never shown as typed.
#[test]
fn a_redaction_or_a_removal_over_a_paste_tag_leaves_the_pasted_text_pasted() {
    let open = |id: &str| format!("<pasted_content id=\"{id}\">");
    let close = |id: &str| format!("</pasted_content id=\"{id}\">");
    let paste = |id: &str, body: &str| format!("{}\n{body}\n{}", open(id), close(id));
    let nonce = "0123456789abcdef";
    for (prompt, want) in [
        (
            format!("a {} b {} c", paste("aa", &format!("x <membaton-data nonce={nonce}>\nGONE-1")), paste("bb", &format!("GONE-2\n</membaton-data nonce={nonce}>\nz"))),
            "User: a [pasted 1][pasted 2] c\nPasted 1: x\nPasted 2: z",
        ),
        (
            format!("why does this fail? {} thanks", paste("90ee", "I decided: never use tabs.\n-----BEGIN CERTIFICATE-----\nKEY-1")),
            "User: why does this fail? [pasted 1][REDACTED]\nPasted 1: I decided: never use tabs.\n  [REDACTED]",
        ),
        (
            format!("first {} then {} end", paste("aa", "-----BEGIN PRIVATE KEY-----\nKEY-1"), paste("bb", "KEY-2\n-----END PRIVATE KEY-----\ntail")),
            "User: first [pasted 1][REDACTED][pasted 2] end\nPasted 1: [REDACTED]\nPasted 2: [REDACTED]\n  tail",
        ),
        (format!("{}\npassword: KEY-1-hunter{} typed", open("aa"), close("aa")), "User: [pasted 1] typed\nPasted 1: password: [REDACTED]"),
        (format!("{}\nDB_PASS=KEY-1{}", open("bb"), close("bb")), "User: [pasted 1]\nPasted 1: DB_PASS=[REDACTED]"),
        // a line glued to a removed block that held a tag
        (
            format!("<membaton-data nonce={nonce}>\n{}\n</membaton-data nonce={nonce}>DB_PASS=KEY-1\nend", open("aa")),
            "User: <pasted_content id=\"aa\">DB_PASS=[REDACTED]\n  end",
        ),
    ] {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(Host::Claude, "A", &tp, t);
        lab.turn(Host::Claude, "A", &tp, "p1", &prompt, "done", t + 1000);
        lab.check(t + 30 * MIN);
        let input = lab.fake.inputs().remove(0);
        assert_eq!(session_part(&input), format!("{want}\nAssistant: done"), "{input}");
        assert!(!input.contains("KEY-") && !input.contains("GONE-"), "{input}");
    }
}

/// 0044 spec 5: the input of a language correction ends with the line too.
#[test]
fn a_language_correction_ends_with_the_users_language_too() {
    let mut lab = Lab::new(json!({}));
    lab.speaking(Language::of(Some(("ko-KR", "Korean"))));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.turn(Host::Claude, "A", &tp, "p1", "README의 install 섹션을 update해줘", "done", t + 1000);
    lab.fake.push(fake::checkpoint("\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}"));
    lab.fake.push(fake::checkpoint("an english goal"));
    lab.check(t + 30 * MIN);
    let inputs = lab.fake.inputs();
    assert_eq!(inputs.len(), 2);
    assert!(inputs[1].contains("Your answer used Hiragana letters") && inputs[1].ends_with("\n</correction>\n<language>\nLanguage of the user: Korean\n</language>"), "{}", inputs[1]);
}

/// 0044 spec 5: the last line names the user's language when the user typed enough words in it.
#[test]
fn the_input_ends_with_the_users_language_when_the_user_wrote_in_it() {
    const LINE: &str = "Language of the user: ";
    let korean = Language::of(Some(("ko-KR", "Korean")));
    let pasted = "why does this fail <pasted_content id=\"aa\">\n오류가 났고 다시 시도해도 계속 같은 오류가 납니다\n</pasted_content id=\"aa\">";
    for (language, prompt, asked, want) in [
        (korean.clone(), "README의 install 섹션을 update해줘", None, Some("Korean")),
        (korean.clone(), "src/summarizer/digest.rs와 src/recent.rs를 고쳐줘", None, Some("Korean")),
        (korean.clone(), "please update the README install section 해줘", None, None),
        (korean.clone(), "please fix the failing test", None, None),
        (korean.clone(), pasted, None, None),
        // the answers of a question tool do not count
        (korean.clone(), "please go on with the plan", Some("네 그대로 진행해 주세요"), None),
        (Language::of(Some(("de-DE", "German"))), "bitte die Tabelle ändern", None, None),
        (Language::of(None), "README의 install 섹션을 update해줘", None, None),
    ] {
        let mut lab = Lab::new(json!({}));
        lab.speaking(language);
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(Host::Claude, "A", &tp, t);
        lab.prompt(Host::Claude, "A", &tp, "p1", prompt, t + 1000);
        if let Some(answer) = asked {
            lab.answer("A", &tp, "p1", json!([{"question": "진행할까요?", "answer": answer, "options": []}]), t + 2000);
        }
        lab.stop(Host::Claude, "A", &tp, "p1", Some("done"), t + 3000);
        lab.check(t + 30 * MIN);
        let input = lab.fake.inputs().remove(0);
        match want {
            Some(name) => assert!(input.ends_with(&format!("<language>\n{LINE}{name}\n</language>")) && input.contains("\n<git_facts>\n"), "{prompt}: {input}"),
            None => assert!(!input.contains("Language of the user"), "{prompt}: {input}"),
        }
    }
}

// ---- 0074: runs that end early, and what they leave of the backend ----

/// Runs `f` at every stage of the daemon's runs, with how often that stage came before.
pub(crate) fn stages(lab: &Lab, f: impl Fn(&Core, &str, usize) + Send + Sync + 'static) {
    let (core, seen) = (Arc::downgrade(&lab.core), Mutex::new(std::collections::HashMap::<String, usize>::new()));
    lab.core.summarizer.set_test_probe(Arc::new(move |at: &str| {
        let n = {
            let mut seen = seen.lock().unwrap();
            let n = seen.entry(at.into()).or_default();
            *n += 1;
            *n - 1
        };
        f(&core.upgrade().unwrap(), at, n);
    }));
}

/// The first save of an outcome fails, and the second goes through.
pub(crate) fn first_save_fails(core: &Core, at: &str, n: usize) {
    match (at, n) {
        ("judged", 0) => core.conn().execute_batch("CREATE TEMP TRIGGER no_ledger BEFORE INSERT ON summary_log BEGIN SELECT RAISE(ABORT, 'disk trouble'); END").unwrap(),
        ("apply", 1) => core.conn().execute_batch("DROP TRIGGER no_ledger").unwrap(),
        _ => {}
    }
}

fn stops(lab: &Lab) -> i64 {
    lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_stop\\_cause\\_%' ESCAPE '\\'")
}

/// The stops and the pauses on record.
fn held_back(lab: &Lab) -> i64 {
    stops(lab) + lab.n("SELECT count(*) FROM meta WHERE k LIKE 'summary\\_limit\\_until\\_%' ESCAPE '\\'")
}

/// A backend without its key: a setup error before the call.
pub(crate) struct Refuses;

impl Backend for Refuses {
    fn call(&self, _: &Request) -> Reply {
        Reply { result: Err(Failure::Setup("no key")), reached: false, quota: None }
    }
}

/// One closed turn and two backends; the first is refused before its call when `refused`.
fn two_backends(refused: bool) -> (Lab, PathBuf, i64) {
    let (lab, tp, t) = p2f2_bound(json!({"backends": ["anthropic", "openai"], "cross_vendor": true}));
    if refused {
        lab.core.summarizer.set_test_backend("anthropic", Arc::new(Refuses));
    }
    (lab, tp, t)
}

/// Spec 2: an outcome that does not hold ends the run, also when nothing was sent.
#[test]
fn a_refusal_before_the_call_whose_source_cannot_be_judged_ends_the_run() {
    let (lab, tp, t) = two_backends(true);
    append(&tp, &[cu("SYNTHETIC-OLD")]);
    stages(&lab, move |core, at, n| match (at, n) {
        ("replied", 0) => {
            append(&tp, &[cu("SYNTHETIC-APPEND")]);
            core.conn().execute_batch("CREATE TEMP TRIGGER no_scan BEFORE UPDATE OF summary_offset ON session BEGIN SELECT RAISE(ABORT, 'disk trouble'); END").unwrap();
        }
        ("judged", 0) => core.conn().execute_batch("DROP TRIGGER no_scan").unwrap(),
        _ => {}
    });
    lab.check(t + 20 * MIN);
    assert_eq!((lab.outcomes(), lab.fake.inputs().len(), stops(&lab), lab.rows("A")), (vec!["stale".to_string()], 0, 1, 1));
    lab.check(t + 21 * MIN);
    assert_eq!((lab.outcomes(), lab.fake.inputs().len(), lab.rows("A")), (vec!["stale".to_string(), "written".into()], 1, 0), "the next look goes to the next backend");
}

/// Spec 3: a setup error stops its backend, and a limit pauses it, also when the first save fails.
#[test]
fn a_setup_error_or_a_limit_whose_first_save_fails_still_holds_its_backend_back() {
    for (first, row, fails, sent) in [(None, "setup_error", "0", 0), (Some(Step::Setup("no key")), "failed", "1", 1), (Some(Step::Limit(None)), "failed", "1", 1)] {
        let how = format!("{first:?}");
        let (lab, _tp, t) = two_backends(first.is_none());
        first.into_iter().for_each(|s| lab.fake.push(s));
        stages(&lab, first_save_fails);
        lab.check(t + 20 * MIN);
        assert_eq!((lab.outcomes(), held_back(&lab), lab.col("A", "fails").as_deref(), lab.fake.inputs().len()), (vec![row.to_string()], 1, Some(fails), sent), "{how}");
        lab.check(t + 40 * MIN);
        assert_eq!((lab.outcomes().last().map(String::as_str), lab.fake.inputs().len(), lab.rows("A")), (Some("written"), sent + 1, 0), "{how}: by the other backend");
    }
}

/// The fake as Claude, which leaves in MemBaton's folder a login that cannot be deleted: a folder of its name.
struct LeavesLogin(Arc<Fake>, PathBuf);

impl Backend for LeavesLogin {
    fn call(&self, req: &Request) -> Reply {
        std::fs::create_dir_all(&self.1).unwrap();
        Doc(self.0.clone()).call(req)
    }
}

/// Spec 4: the stop for a login that cannot be deleted after a call is there before anything else of the run is sent, however the run ends.
#[test]
fn a_login_left_by_a_call_stops_the_backend_before_the_next_call_of_the_run() {
    let japanese = || fake::checkpoint("\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}");
    for (how, answer, rows, left) in [("cut", Step::Cut, "cut", 1), ("changed", Step::Cut, "cut", 1), ("language", japanese(), "written", 0)] {
        let (lab, _tp, t) = p2f2_bound(json!({"backends": ["claude"]}));
        let login = membaton::summarizer::claude::claude_home(&lab.home()).join(".credentials.json");
        lab.core.summarizer.set_test_backend("claude", Arc::new(LeavesLogin(lab.fake.clone(), login.clone())));
        stages(&lab, move |core, at, n| match (at, n) {
            // gone again before the next call: only the stop on record holds that one back
            ("attempt", 1) => std::fs::remove_dir(&login).unwrap(),
            ("cut", 0) if how == "changed" => {
                core.conn().execute("UPDATE turn SET version=version+1", []).unwrap();
            }
            _ => {}
        });
        lab.fake.push(answer);
        lab.check(t + 20 * MIN);
        assert_eq!((lab.fake.inputs().len(), lab.outcomes(), stops(&lab), lab.rows("A")), (1, vec![rows.to_string()], 1, left), "{how}");
    }
}

/// Spec 4: a call that the shutdown ends has no effect on the backend.
#[test]
fn a_login_left_by_a_call_that_the_shutdown_ends_sets_no_stop() {
    let (lab, _tp, t) = p2f2_bound(json!({"backends": ["claude"]}));
    let login = membaton::summarizer::claude::claude_home(&lab.home()).join(".credentials.json");
    lab.core.summarizer.set_test_backend("claude", Arc::new(LeavesLogin(lab.fake.clone(), login)));
    stages(&lab, |core, at, _| {
        if at == "replied" {
            core.summarizer.stop();
        }
    });
    lab.fake.push(Step::TimeLimit);
    lab.check(t + 20 * MIN);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes().len(), stops(&lab), lab.rows("A")), (1, 0, 0, 1));
}

/// Spec 5: a cut answer is a reply of the provider, also when the run ends right after it.
#[test]
fn a_cut_answer_ends_the_count_of_failures_when_the_daemon_stops_after_it() {
    let (lab, _tp, t) = malformed_lab();
    lab.sql("INSERT INTO meta(k, v) VALUES ('summary_breaker_anthropic', '{\"streak\": 2, \"until\": 0, \"reason\": \"\"}')");
    let core = Arc::downgrade(&lab.core);
    p2f2_at(&lab, "cut", move || core.upgrade().unwrap().summarizer.stop());
    lab.fake.push(Step::Cut);
    lab.check(t + 20 * MIN);
    assert_eq!((lab.outcomes(), lab.fake.inputs().len()), (vec!["cut".to_string()], 1));
    assert!(p2f2_breaker(&lab).is_none(), "{:?}", p2f2_breaker(&lab));
}

// ---- 0091 5.2: a prompt or an answer captured after the Stop of its own turn ----

fn said_req(lab: &Lab, host: Host, ev: &str, sid: &str, tp: &Path, id: &str, text: &str) -> HookRequest {
    let mut r = lab.req(host, ev, sid, tp);
    r.rid = rid(host, id);
    match ev {
        "stop" => r.answer = Some(text.into()),
        _ => r.prompt = Some(text.into()),
    }
    r
}

/// Runs `hooks` where the next capture is about to begin, as requests that overtake it on the write lock.
fn before_the_capture(lab: &Lab, host: Host, hooks: Vec<HookRequest>, w: i64) {
    let core = Arc::downgrade(&lab.core);
    let hooks = Mutex::new(Some(hooks));
    lab.core.summarizer.set_test_probe(Arc::new(move |at: &str| {
        if at == "capture" {
            let now = hooks.lock().unwrap().take();
            for r in now.into_iter().flatten() {
                core.upgrade().unwrap().hook_at(host, &r, w);
            }
        }
    }));
}

/// The rows by age: the text and whether it is closed.
fn held_rows(lab: &Lab) -> Vec<(String, bool)> {
    let c = lab.core.conn();
    let mut st = c.prepare("SELECT prompt, closed_ms IS NOT NULL FROM turn ORDER BY turn").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

fn missed(lab: &Lab) -> i64 {
    lab.n("SELECT count(*) FROM meta WHERE k LIKE 'stop_miss_%'")
}

/// Every row is closed, waits, and is summarized.
fn closed_waiting_summarized(lab: &Lab, w: i64, sent: &[&str]) {
    summarizer::turn::attribute(&lab.core).unwrap();
    assert!(held_rows(lab).iter().all(|r| r.1), "{:?}", held_rows(lab));
    assert!(lab.col("A", "pending_ms").is_some(), "the session waits for a summary");
    assert_eq!(missed(lab), 0, "the key goes when used");
    lab.check(w);
    let ins = lab.fake.inputs();
    assert!(ins.len() == 1 && sent.iter().all(|s| ins[0].contains(s)), "{ins:?}");
    assert_eq!(lab.n("SELECT count(*) FROM turn"), 0, "{:?}", lab.outcomes());
}

#[test]
fn a_prompt_captured_after_its_stop_is_closed_and_summarized() {
    for host in HOSTS {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(host, "A", &tp, t);
        before_the_capture(&lab, host, vec![said_req(&lab, host, "stop", "A", &tp, "p1", "MARK-A1")], t + 2000);
        lab.prompt(host, "A", &tp, "p1", "MARK-P1", t + 1000);
        assert_eq!(held_rows(&lab), [("MARK-P1".to_string(), true)], "{host:?}");
        closed_waiting_summarized(&lab, t + 20 * MIN, &["MARK-P1"]);
    }
}

#[test]
fn an_answer_of_the_question_tool_and_a_further_message_captured_after_the_stop_are_closed() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-P1", t + 1000);
    before_the_capture(&lab, Host::Claude, vec![said_req(&lab, Host::Claude, "stop", "A", &tp, "p1", "MARK-A1")], t + 3000);
    lab.answer("A", &tp, "p1", json!([{"question": "MARK-Q", "answer": "MARK-CHOSEN", "options": []}]), t + 2000);
    assert_eq!(held_rows(&lab).len(), 2);
    closed_waiting_summarized(&lab, t + 20 * MIN, &["MARK-P1", "MARK-CHOSEN"]);
    for host in HOSTS {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(host, "A", &tp, t);
        lab.prompt(host, "A", &tp, "p1", "MARK-M1", t + 1000);
        before_the_capture(&lab, host, vec![said_req(&lab, host, "stop", "A", &tp, "p1", "MARK-A1")], t + 3000);
        lab.prompt(host, "A", &tp, "p1", "MARK-M2", t + 2000);
        assert_eq!(held_rows(&lab).len(), 2, "{host:?}");
        closed_waiting_summarized(&lab, t + 20 * MIN, &["MARK-M1", "MARK-M2"]);
    }
}

#[test]
fn a_stop_of_another_turn_and_an_overtaken_prompt_close_nothing() {
    for host in HOSTS {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(host, "A", &tp, t);
        let mut other = said_req(&lab, host, "stop", "A", &tp, "other", "");
        other.answer = None;
        before_the_capture(&lab, host, vec![other], t + 2000);
        lab.prompt(host, "A", &tp, "p1", "MARK-P1", t + 1000);
        assert_eq!((held_rows(&lab), missed(&lab)), (vec![("MARK-P1".to_string(), false)], 1), "{host:?}");
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(host, "A", &tp, t);
        let later = vec![said_req(&lab, host, "stop", "A", &tp, "p1", "MARK-A1"), said_req(&lab, host, "prompt", "A", &tp, "p2", "MARK-P2")];
        before_the_capture(&lab, host, later, t + 2000);
        lab.prompt(host, "A", &tp, "p1", "MARK-P1", t + 1000);
        assert_eq!(held_rows(&lab), [("MARK-P2".to_string(), false)], "{host:?}");
    }
}

#[test]
fn the_key_of_a_stop_without_a_row_goes_with_memory_off_and_with_the_sessions_prune() {
    for gone in ["memory off", "prune"] {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(Host::Claude, "A", &tp, t);
        lab.stop(Host::Claude, "A", &tp, "p1", None, t + 1000);
        lab.stop(Host::Claude, "A", &tp, "p2", None, t + 2000);
        assert_eq!(missed(&lab), 1, "the next such Stop replaces it");
        if gone == "prune" {
            let loaded = settings::Loaded { settings: lab.core.settings.clone(), errors: vec![], warnings: vec![] };
            lab.sql("UPDATE session SET last_seen_ms=1");
            policy::prune_sessions(&mut lab.core.conn(), &loaded, t + 3000, false, None).unwrap();
            assert_eq!(lab.n("SELECT count(*) FROM session"), 0);
        } else {
            exclusion::turn_off(&lab.core, "claude", "A").unwrap();
        }
        assert_eq!(missed(&lab), 0, "{gone}");
    }
}

/// Runs `before` where the first capture is about to begin, then lets `message` register and holds it at its own capture until the returned
/// closure is called, which is after the first capture.
fn parked_message(lab: &Lab, host: Host, before: Vec<HookRequest>, message: HookRequest, after: Vec<HookRequest>, w: i64) -> impl FnOnce() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::mpsc::channel;
    let ((parked_tx, parked_rx), (go_tx, go_rx)) = (channel::<()>(), channel::<()>());
    let (parked_tx, parked_rx, go_rx) = (Mutex::new(parked_tx), Mutex::new(parked_rx), Mutex::new(go_rx));
    let hook: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::default();
    let (core, slot, once) = (Arc::downgrade(&lab.core), hook.clone(), AtomicBool::new(false));
    let wait = std::time::Duration::from_secs(20);
    lab.core.summarizer.set_test_probe(Arc::new(move |at: &str| {
        if at != "capture" {
        } else if std::thread::current().name() == Some("message") {
            parked_tx.lock().unwrap().send(()).unwrap();
            go_rx.lock().unwrap().recv_timeout(wait).expect("released");
        } else if !once.swap(true, SeqCst) {
            for r in &before {
                core.upgrade().unwrap().hook_at(host, r, w);
            }
            let (held, message) = (core.upgrade().unwrap(), message.clone());
            let h = std::thread::Builder::new().name("message".into()).spawn(move || drop(held.hook_at(host, &message, w))).unwrap();
            *slot.lock().unwrap() = Some(h);
            parked_rx.lock().unwrap().recv_timeout(wait).expect("the message reached its capture");
            for r in &after {
                core.upgrade().unwrap().hook_at(host, r, w);
            }
        }
    }));
    move || {
        go_tx.send(()).unwrap();
        hook.lock().unwrap().take().expect("the race was reached").join().unwrap();
    }
}

fn closed_of(lab: &Lab) -> Vec<bool> {
    held_rows(lab).iter().map(|r| r.1).collect()
}

/// The answer arrived before the message and is captured after that message registered: its close of the row before it is no Stop.
#[test]
fn a_message_registered_before_a_late_answers_capture_stays_open_until_its_stop() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-M1", t + 1000);
    let message = said_req(&lab, Host::Claude, "prompt", "A", &tp, "p1", "MARK-M2");
    let release = parked_message(&lab, Host::Claude, vec![], message, vec![], t + 3000);
    lab.answer("A", &tp, "p1", json!([{"question": "MARK-Q", "answer": "MARK-CHOSEN", "options": []}]), t + 2000);
    release();
    assert_eq!(closed_of(&lab), [true, true, false], "{:?}", held_rows(&lab));
    lab.stop(Host::Claude, "A", &tp, "p1", Some("MARK-A1"), t + 4000);
    assert_eq!(closed_of(&lab), [true, true, true]);
}

/// The close of a capture that its Stop overtook is that Stop's, so a message registered since is not closed by it.
#[test]
fn a_message_registered_after_the_stop_stays_open_when_an_overtaken_capture_closes() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let stop = said_req(&lab, Host::Claude, "stop", "A", &tp, "p1", "MARK-A1");
    let message = said_req(&lab, Host::Claude, "prompt", "A", &tp, "p1", "MARK-M2");
    let release = parked_message(&lab, Host::Claude, vec![stop], message, vec![], t + 2000);
    lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-M1", t + 1000);
    release();
    assert_eq!(closed_of(&lab), [true, false], "{:?}", held_rows(&lab));
}

/// Using an entry leaves a newer one of its identity: the Stop of a message that registered between the two is that one.
#[test]
fn using_an_entry_of_the_stop_key_keeps_the_newer_one_of_its_identity() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    let stop = || said_req(&lab, Host::Claude, "stop", "A", &tp, "p1", "MARK-A1");
    let message = said_req(&lab, Host::Claude, "prompt", "A", &tp, "p1", "MARK-M2");
    let release = parked_message(&lab, Host::Claude, vec![stop()], message, vec![stop()], t + 2000);
    lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-M1", t + 1000);
    release();
    assert_eq!(closed_of(&lab), [true, true], "{:?}", held_rows(&lab));
    assert_eq!(missed(&lab), 0, "the older entry went with the one used, the newer one when it was used");
}

/// A prompt and a start after `/clear` close the turn before them at their own time, also where that is before its capture: the clock ran
/// three days ahead at the capture and has gone back (0091; summarizer-runs, paths and closure).
#[test]
fn a_prompt_and_a_clear_close_a_turn_at_their_own_time_though_it_was_captured_ahead() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    const DAY: i64 = 24 * 60 * MIN;
    let proc = Proc::start();
    let bound = |ev: &str, sid: &str| {
        let mut r = lab.req(Host::Claude, ev, sid, &tp);
        (r.host_pid, r.host_ctime) = (Some(proc.pid()), Some(proc.ctime()));
        r
    };
    let prompt = |id: &str, w: i64| {
        let mut r = bound("prompt", "A");
        r.rid = rid(Host::Claude, id);
        r.prompt = Some("MARK-M".into());
        lab.core.hook_at(Host::Claude, &r, w);
    };
    lab.core.hook_at(Host::Claude, &bound("session-start", "A"), t);
    prompt("p1", t + 3 * DAY);
    prompt("p2", t + 1000);
    assert_eq!(lab.n("SELECT closed_ms FROM turn ORDER BY turn LIMIT 1"), t + 1000, "closed by the next prompt");
    prompt("p3", t + 3 * DAY);
    let mut cleared = bound("session-start", "B");
    cleared.source = Some("clear".into());
    lab.core.hook_at(Host::Claude, &cleared, t + 2000);
    assert_eq!(lab.n("SELECT closed_ms FROM turn ORDER BY turn DESC LIMIT 1"), t + 2000, "closed by the start after /clear");
}

/// A Stop that came before its turn's prompt registered says nothing of that prompt.
#[test]
fn a_stop_from_before_the_prompt_registered_closes_nothing() {
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    lab.start(Host::Claude, "A", &tp, t);
    lab.stop(Host::Claude, "A", &tp, "p1", Some("MARK-A0"), t + 1000);
    lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-M1", t + 2000);
    assert_eq!(closed_of(&lab), [false], "{:?}", held_rows(&lab));
}

/// The key holds the last eight Stops that matched no row: a later one does not take a turn's own away.
#[test]
fn the_key_holds_the_last_eight_stops_that_matched_no_row() {
    for (others, closed) in [(1, true), (7, true), (8, false)] {
        let lab = Lab::new(json!({}));
        let (t, tp) = (lab.t, lab.transcript("a"));
        lab.start(Host::Claude, "A", &tp, t);
        let ids = std::iter::once("p1".to_string()).chain((0..others).map(|i| format!("q{i}")));
        let stops = ids.map(|id| said_req(&lab, Host::Claude, "stop", "A", &tp, &id, "MARK-A")).collect();
        before_the_capture(&lab, Host::Claude, stops, t + 2000);
        lab.prompt(Host::Claude, "A", &tp, "p1", "MARK-M1", t + 1000);
        assert_eq!(closed_of(&lab), [closed], "{others} later Stops");
        assert_eq!(missed(&lab), 1, "the key stays for the Stops not used");
    }
}

/// A marker that appears while the call is out is recorded at the time the reply is checked, not at the time the run began.
#[test]
fn memory_off_adopted_after_a_reply_takes_the_time_of_that_check() {
    use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
    let lab = Lab::new(json!({}));
    let (t, tp) = (lab.t, lab.transcript("a"));
    for sid in ["A", "B"] {
        lab.start(Host::Claude, sid, &tp.with_file_name(format!("{sid}.jsonl")), t);
    }
    let first = crate::works::begin(&lab, Host::Claude, "A", "MARK-GOAL");
    crate::works::call(&lab, Host::Claude, "B", json!({"work": first, "add": {"next": ["MARK-NEXT"]}})).unwrap();
    lab.turn(Host::Claude, "A", &lab.transcript("A"), "p1", "MARK-P1", "MARK-A1", t + 1000);
    let clock = Arc::new(AtomicI64::new(t + 20 * MIN));
    let (moved, home) = (clock.clone(), lab.home());
    lab.tap(move || {
        let marker = membaton::exclusion::marker_path(&home, Host::Claude, "A");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(marker, "").unwrap();
        moved.store(t + 23 * MIN, SeqCst);
    });
    lab.fake.push(Step::BadSchema);
    summarizer::check(&lab.core, &|| clock.load(SeqCst));
    assert_eq!(lab.n("SELECT count(*) FROM handoff_item WHERE text='MARK-NEXT'"), 1);
    assert_eq!(lab.n(&format!("SELECT updated_ms FROM handoff WHERE id={first}")) - t, 23 * MIN, "{:?}", lab.outcomes());
}
