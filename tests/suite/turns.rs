//! 0022 P1: the turn digest's capture (spec section 1), the turns (section 2) and the hook process's request fields. Synthetic hook
//! inputs and transcripts with inert marker strings only; a test home and a free port per test.
#![cfg(debug_assertions)]
use crate::common;

use common::harness::*;
use common::m2c::*;
use common::*;
use membaton::core::Core;
use membaton::hook::{HookRequest, HookResponse};
use membaton::scope::{self, Git, Host};
use membaton::summarizer::{self, transcript};
use membaton::{exclusion, git as mgit, hookcli, policy, settings};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const MIN: i64 = 60_000;
const DTOKEN: &str = "5f1c0e9a7b3d2c4e6f8a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f708192a3b4";
const SECRET: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";

fn open(dir: &Path, g: Git) -> Arc<Core> {
    let home = dir.join("home");
    let s = settings::load(&home, &|_| None).settings;
    Arc::new(Core::open(&home, DTOKEN.into(), s, g, dir.join("userhome")).unwrap())
}

fn real_git() -> Git {
    let reg = mgit::registry_install_path().expect("Git for Windows is registered");
    loaded_git(mgit::choose_git(Some(&reg), None).expect("git.exe"))
}

/// The digest of a host's own identity, as the hook process sends it.
fn rid(host: Host, id: &str) -> Option<String> {
    let v = if host == Host::Claude { json!({"prompt_id": id}) } else { json!({"turn_id": id}) };
    hookcli::request_digest(host, &v)
}

#[derive(Debug, Clone, PartialEq)]
struct Turn {
    turn: i64,
    rid: Option<String>,
    prompt: Option<String>,
    answer: Option<String>,
    closed: Option<i64>,
    version: i64,
    quiet: i64,
    captured: i64,
    task_id: Option<i64>,
    epoch: i64,
    worktree: String,
    close_gen: Option<i64>,
    stop_worktree: Option<String>,
    stop_branch: Option<String>,
    stop_head: Option<String>,
    anchor: Option<i64>,
    spans: Option<String>,
}

struct Lab {
    core: Arc<Core>,
    repo: PathBuf,
    t: i64,
    dir: TempDir,
}

impl Lab {
    fn new(sum: Value) -> Lab {
        let dir = TempDir::new("turns");
        let repo = dir.path().join("repo");
        new_repo(&repo);
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        std::fs::write(dir.path().join("home").join("settings.json"), json!({"summarizer": sum}).to_string()).unwrap();
        let core = open(dir.path(), real_git());
        Lab { core, repo, t: policy::wall_ms(), dir }
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn reopen(&mut self) {
        self.core = open(self.dir.path(), real_git());
    }

    /// Rewrites the summarizer settings with a newer modification time.
    fn set(&self, sum: Value) {
        let p = self.home().join("settings.json");
        std::fs::write(&p, json!({"summarizer": sum}).to_string()).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(5 + (self.t % 1000) as u64);
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(later).unwrap();
    }

    fn req(&self, host: Host, ev: &str, sid: &str, tp: Option<&Path>) -> HookRequest {
        HookRequest {
            host: host.as_str().into(),
            event: ev.into(),
            session_id: sid.into(),
            cwd: self.repo.to_string_lossy().into_owned(),
            claude_project_dir: (host == Host::Claude).then(|| self.repo.to_string_lossy().into_owned()),
            transcript_path: tp.map(|p| p.to_string_lossy().into_owned()),
            source: (ev == "session-start").then(|| "startup".into()),
            ..Default::default()
        }
    }

    fn start(&self, host: Host, sid: &str, tp: Option<&Path>, w: i64) {
        self.core.hook_at(host, &self.req(host, "session-start", sid, tp), w);
    }

    /// A main prompt: its identity (when the host gave one) and its raw text, with the control its first line may carry.
    fn prompt(&self, host: Host, sid: &str, id: Option<&str>, text: &str, w: i64) -> HookResponse {
        self.prompt_at(host, sid, id, text, None, &self.repo, w)
    }

    #[allow(clippy::too_many_arguments)]
    fn prompt_at(&self, host: Host, sid: &str, id: Option<&str>, text: &str, tp: Option<&Path>, cwd: &Path, w: i64) -> HookResponse {
        let mut r = self.req(host, "prompt", sid, tp);
        r.cwd = cwd.to_string_lossy().into_owned();
        r.rid = id.and_then(|i| rid(host, i));
        r.ctl = membaton::control::parse(text);
        r.prompt = Some(text.into());
        self.core.hook_at(host, &r, w)
    }

    /// A Stop (or, without an answer, a StopFailure or Interrupt): its identity and the final answer when the host gave one.
    fn stop(&self, host: Host, sid: &str, id: Option<&str>, answer: Option<&str>, tp: Option<&Path>, w: i64) -> HookResponse {
        let mut r = self.req(host, "stop", sid, tp);
        r.rid = id.and_then(|i| rid(host, i));
        r.answer = answer.map(Into::into);
        self.core.hook_at(host, &r, w)
    }

    fn rows(&self, host: Host, sid: &str) -> Vec<Turn> {
        let c = self.core.conn();
        let mut st = c
            .prepare(
                "SELECT turn, rid, prompt, answer, closed_ms, version, quiet, captured_ms, task_id, task_epoch, worktree_id, close_gen,
                   stop_worktree, stop_branch, stop_head, anchor, prompt_spans FROM turn WHERE host=?1 AND session_id=?2 ORDER BY turn",
            )
            .unwrap();
        st.query_map([host.as_str(), sid], |r| {
            Ok(Turn {
                turn: r.get(0)?,
                rid: r.get(1)?,
                prompt: r.get(2)?,
                answer: r.get(3)?,
                closed: r.get(4)?,
                version: r.get(5)?,
                quiet: r.get(6)?,
                captured: r.get(7)?,
                task_id: r.get(8)?,
                epoch: r.get(9)?,
                worktree: r.get(10)?,
                close_gen: r.get(11)?,
                stop_worktree: r.get(12)?,
                stop_branch: r.get(13)?,
                stop_head: r.get(14)?,
                anchor: r.get(15)?,
                spans: r.get(16)?,
            })
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn n(&self, sql: &str) -> i64 {
        self.core.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn hook_seq(&self, host: Host, sid: &str) -> i64 {
        self.core.conn().query_row("SELECT hook_seq FROM session WHERE host=?1 AND session_id=?2", [host.as_str(), sid], |r| r.get(0)).unwrap()
    }

    fn check(&self, w: i64) {
        summarizer::check(&self.core, &|| w);
    }
}

const HOSTS: [Host; 2] = [Host::Claude, Host::Codex];

// ---- section 1: capture ----

#[test]
fn a_main_prompt_opens_a_row_with_the_redacted_digest_and_no_raw_text_anywhere_else() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), &format!("MARK-PROMPT fix the parser {SECRET} tail"), t + 1000);
        let rows = lab.rows(host, "S");
        assert_eq!(rows.len(), 1, "{host:?}");
        let r = &rows[0];
        let p = r.prompt.as_deref().unwrap();
        assert_eq!(p, "MARK-PROMPT fix the parser [REDACTED] tail", "{host:?}");
        assert_eq!((r.rid.clone(), r.answer.clone(), r.closed, r.captured, r.quiet), (rid(host, "p1"), None, None, t + 1000, 0), "{host:?}");
        assert_eq!(r.worktree, lab.core.conn().query_row("SELECT worktree_id FROM session WHERE session_id='S' AND host=?1", [host.as_str()], |x| x.get::<_, String>(0)).unwrap());
    }
    // no raw text in the log, the database file or any Debug output
    let logs = lab.home().join("logs");
    assert!(!logs.exists() || hits(&logs, "hook.log", "MARK-PROMPT") == 0);
    assert_eq!(hits(&lab.home(), "membaton.db", SECRET), 0, "the secret was never stored");
    let dbg = format!("{:?}", HookRequest { prompt: Some("MARK-PROMPT".into()), answer: Some("MARK-ANSWER".into()), ..Default::default() });
    assert!(!dbg.contains("MARK-"), "{dbg}");
}

#[test]
fn a_stop_attaches_the_answer_by_identity_and_closes_the_turn() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), "MARK-PROMPT", t + 1000);
        let before = lab.rows(host, "S")[0].version;
        assert_eq!(lab.stop(host, "S", Some("p1"), Some(&format!("MARK-ANSWER {SECRET} done")), None, t + 5000).output, "");
        let r = lab.rows(host, "S").remove(0);
        assert_eq!(r.answer.as_deref(), Some("MARK-ANSWER [REDACTED] done"), "{host:?}");
        assert_eq!((r.closed, r.close_gen), (Some(t + 5000), Some(lab.hook_seq(host, "S"))), "{host:?}");
        assert!(r.version > before, "{host:?}: the close and the answer bump the version");
    }
}

#[test]
fn a_closing_event_without_identity_or_matching_no_row_attaches_and_closes_nothing_and_creates_no_row() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), "MARK-PROMPT", t + 1000);
        let open = lab.rows(host, "S");
        lab.stop(host, "S", None, Some("MARK-ANSWER"), None, t + 2000);
        lab.stop(host, "S", Some("zzz"), Some("MARK-ANSWER"), None, t + 3000);
        assert_eq!(lab.rows(host, "S"), open, "{host:?}: nothing attached, closed or created");
        // a StopFailure or Interrupt (no answer) closes by identity and never sets one
        lab.stop(host, "S", Some("p1"), None, None, t + 4000);
        let r = lab.rows(host, "S").remove(0);
        assert_eq!((r.closed, r.answer), (Some(t + 4000), None), "{host:?}");
    }
    // a Stop for a session with no row creates none
    lab.start(Host::Codex, "N", None, t);
    lab.stop(Host::Codex, "N", Some("p9"), Some("MARK-ANSWER"), None, t + 10);
    assert!(lab.rows(Host::Codex, "N").is_empty());
}

#[test]
fn a_continued_turn_replaces_the_answer_and_keeps_the_first_close_and_attribution() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), "MARK-PROMPT", t + 1000);
        lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER-1"), None, t + 2000);
        summarizer::turn::attribute(&lab.core).unwrap();
        let first = lab.rows(host, "S").remove(0);
        assert!(first.stop_branch.is_some(), "{host:?}: attributed");
        lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER-2"), None, t + 3000);
        let second = lab.rows(host, "S").remove(0);
        assert_eq!(second.answer.as_deref(), Some("MARK-ANSWER-2"), "{host:?}");
        assert_eq!((second.closed, second.close_gen, second.stop_worktree.clone(), second.stop_branch.clone(), second.stop_head.clone()), (first.closed, first.close_gen, first.stop_worktree.clone(), first.stop_branch.clone(), first.stop_head.clone()), "{host:?}: closed_ms once, the first close's attribution kept");
        assert!(second.version > first.version);
        // the same answer again, and a Stop without text, change nothing
        lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER-2"), None, t + 4000);
        lab.stop(host, "S", Some("p1"), None, None, t + 5000);
        assert_eq!(lab.rows(host, "S").remove(0), second, "{host:?}");
    }
}

#[test]
fn a_prompt_while_a_turn_is_open_closes_it_as_a_stand_in_and_a_late_stop_still_sets_its_answer() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), "MARK-PROMPT-1", t + 1000);
        lab.prompt(host, "S", Some("p2"), "MARK-PROMPT-2", t + 9000);
        let rows = lab.rows(host, "S");
        assert_eq!(rows.len(), 2, "{host:?}");
        assert_eq!((rows[0].closed, rows[1].closed), (Some(t + 9000), None), "{host:?}: closed at the new prompt's capture time");
        assert!(rows[0].close_gen.is_some() && rows[1].close_gen.is_none());
        // the first turn's own Stop comes late: it sets the answer, the close time stays
        lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER-1"), None, t + 12_000);
        let r = lab.rows(host, "S");
        assert_eq!((r[0].answer.as_deref(), r[0].closed, r[0].close_gen), (Some("MARK-ANSWER-1"), Some(t + 9000), rows[0].close_gen), "{host:?}");
        assert_eq!(r[1], rows[1], "{host:?}: the open turn is untouched");
    }
}

#[test]
fn a_redelivered_prompt_or_one_with_a_marked_identity_creates_nothing() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), "MARK-PROMPT", t + 1000);
        lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER"), None, t + 2000);
        let one = lab.rows(host, "S");
        lab.prompt(host, "S", Some("p1"), "MARK-PROMPT", t + 3000);
        assert_eq!(lab.rows(host, "S"), one, "{host:?}: the same identity again is the same turn");
        // the row was consumed and its identity stays as a mark: the host's retry creates nothing
        lab.core.conn().execute("DELETE FROM turn WHERE host=?1 AND session_id='S'", [host.as_str()]).unwrap();
        lab.core.conn().execute("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES (?1, 'S', ?2, ?3)", rusqlite::params![host.as_str(), rid(host, "p1"), t + 86_400_000]).unwrap();
        lab.prompt(host, "S", Some("p1"), "MARK-PROMPT", t + 4000);
        assert!(lab.rows(host, "S").is_empty(), "{host:?}");
        // a new identity opens a row; an identity-less prompt always does
        lab.prompt(host, "S", Some("p2"), "MARK-PROMPT-2", t + 5000);
        lab.prompt(host, "S", None, "MARK-PROMPT-3", t + 6000);
        lab.prompt(host, "S", None, "MARK-PROMPT-3", t + 7000);
        assert_eq!(lab.rows(host, "S").len(), 3, "{host:?}");
    }
}

#[test]
fn a_subagents_prompt_never_reaches_a_turn() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    lab.start(Host::Claude, "S", None, t);
    lab.prompt(Host::Claude, "S", Some("p1"), "MARK-PROMPT", t + 1000);
    let before = lab.rows(Host::Claude, "S");
    let mut r = lab.req(Host::Claude, "prompt", "S", None);
    (r.sub, r.rid, r.prompt) = (true, rid(Host::Claude, "sub1"), Some("MARK-SUBAGENT".into()));
    lab.core.hook_at(Host::Claude, &r, t + 2000);
    assert_eq!(lab.rows(Host::Claude, "S"), before, "no row, and the main turn stays open");
}

#[test]
fn excluded_switched_and_unconfirmed_sessions_store_nothing_and_a_final_exclusion_deletes_the_turns() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    // a command-switched session: the request that carries the switch stores nothing, and neither does any later hook
    lab.start(host, "X", None, t);
    let mut r = lab.req(host, "prompt", "X", None);
    (r.off, r.rid, r.prompt) = (true, rid(host, "x1"), Some("MARK-PROMPT".into()));
    lab.core.hook_at(host, &r, t + 1000);
    lab.prompt(host, "X", Some("x2"), "MARK-PROMPT", t + 2000);
    assert!(lab.rows(host, "X").is_empty());
    // a marker only the disk has is adopted and stores nothing; a marker that cannot be looked at stores nothing either
    lab.start(host, "D", None, t);
    let m = exclusion::marker_path(&lab.home(), host, "D");
    std::fs::create_dir_all(m.parent().unwrap()).unwrap();
    std::fs::write(&m, b"").unwrap();
    lab.prompt(host, "D", Some("d1"), "MARK-PROMPT", t + 1000);
    assert!(lab.rows(host, "D").is_empty());
    lab.start(host, "U", None, t);
    std::fs::create_dir_all(exclusion::marker_path(&lab.home(), host, "U")).unwrap();
    lab.prompt(host, "U", Some("u1"), "MARK-PROMPT", t + 1000);
    assert!(lab.rows(host, "U").is_empty());
    // an exclusion that becomes final deletes the rows and the marks in its own transaction
    lab.start(host, "N", None, t);
    lab.prompt(host, "N", Some("n1"), "MARK-PROMPT", t + 1000);
    lab.core.conn().execute("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('codex', 'N', 'm', 1)", []).unwrap();
    assert_eq!(lab.rows(host, "N").len(), 1);
    exclusion::turn_off(&lab.core, "codex", "N").unwrap();
    assert_eq!((lab.n("SELECT count(*) FROM turn WHERE session_id='N'"), lab.n("SELECT count(*) FROM turn_mark WHERE session_id='N'")), (0, 0));
    // a session that is removed takes its turns with it
    lab.start(host, "R", None, t);
    lab.prompt(host, "R", Some("r1"), "MARK-PROMPT", t + 1000);
    lab.core.conn().execute("DELETE FROM session WHERE session_id='R'", []).unwrap();
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE session_id='R'"), 0);
}

/// 0023 section 1 (U227): an empty or absent list is a pause. Nothing new is captured and no hook touches a row; the held rows, marks and
/// pending work wait for a restored list, retention or an exclusion, through checks and a restart.
#[test]
fn an_empty_or_absent_list_captures_nothing_and_keeps_every_held_row_mark_and_pending_state() {
    for (name, paused) in [("empty", json!({"backends": []})), ("absent", json!({}))] {
        let mut lab = Lab::new(json!({"backends": ["anthropic"]}));
        let (t, host) = (lab.t, Host::Codex);
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), "MARK-PROMPT", t + 1000);
        lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER"), None, t + 2000);
        lab.start(host, "O", None, t);
        lab.prompt(host, "O", Some("o1"), "MARK-OPEN", t + 1500);
        lab.core.conn().execute("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('codex', 'S', 'm', ?1)", [t + 30 * 86_400_000]).unwrap();
        let pending = |lab: &Lab| -> Option<i64> { lab.core.conn().query_row("SELECT pending_ms FROM session WHERE session_id='S'", [], |r| r.get(0)).unwrap() };
        let held = |lab: &Lab| (lab.rows(host, "S"), lab.rows(host, "O"), lab.n("SELECT count(*) FROM turn_mark"), pending(lab));
        let before = held(&lab);
        assert_eq!((before.0.len(), before.1.len(), before.2), (1, 1, 1), "{name}");
        assert!(before.3.is_some(), "{name}: the closed turn is pending work");
        lab.set(paused.clone());
        lab.prompt(host, "S", Some("p2"), "MARK-PROMPT-2", t + 3000);
        lab.stop(host, "O", Some("o1"), Some("MARK-LATE"), None, t + 3500);
        lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER-2"), None, t + 3600);
        lab.check(t + 4000);
        lab.check(t + 5000);
        assert_eq!(held(&lab), before, "{name}: nothing captured, nothing touched or deleted");
        lab.reopen();
        lab.check(t + 6000);
        assert_eq!(held(&lab), before, "{name}: a restart keeps them too");
        // a restored list captures again and the held work is still there
        lab.set(json!({"backends": ["anthropic"]}));
        lab.prompt(host, "S", Some("p3"), "MARK-PROMPT-3", t + 7000);
        assert_eq!(lab.rows(host, "S").len(), 2, "{name}");
        assert_eq!(lab.rows(host, "S")[0], before.0[0], "{name}: the held turn is the same row");
    }
}

/// A Stop under pause sets no pending work. It moves the cursor of a session that holds no turn, and leaves a session that holds turns alone,
/// so the lineage judgement of what is held is kept.
#[test]
fn a_stop_under_pause_sets_no_pending_and_moves_the_cursor_only_of_a_session_that_holds_no_turn() {
    for (name, paused) in [("empty", json!({"backends": []})), ("absent", json!({}))] {
        let lab = Lab::new(json!({"backends": ["anthropic"]}));
        let (t, host) = (lab.t, Host::Claude);
        let (a, b) = (lab.dir.path().join("a.jsonl"), lab.dir.path().join("b.jsonl"));
        for p in [&a, &b] {
            std::fs::write(p, "{\"type\":\"user\"}\n").unwrap();
        }
        lab.start(host, "A", Some(&a), t);
        lab.start(host, "B", Some(&b), t);
        lab.prompt_at(host, "B", Some("b1"), "MARK-B", Some(&b), &lab.repo, t + 1000);
        lab.stop(host, "B", Some("b1"), Some("MARK-ANSWER"), Some(&b), t + 2000);
        let col = |sid: &str, c: &str| -> Option<String> { lab.core.conn().query_row(&format!("SELECT CAST({c} AS TEXT) FROM session WHERE session_id='{sid}'"), [], |r| r.get(0)).unwrap() };
        let (pending_b, offset_b) = (col("B", "pending_ms"), col("B", "summary_offset"));
        assert!(pending_b.is_some() && offset_b.is_some(), "{name}");
        lab.set(paused);
        for p in [&a, &b] {
            std::fs::OpenOptions::new().append(true).open(p).unwrap().write_all(b"{\"type\":\"user\"}\n").unwrap();
        }
        lab.stop(host, "A", None, None, Some(&a), t + 3000);
        lab.stop(host, "B", None, None, Some(&b), t + 3000);
        assert_eq!((col("A", "pending_ms"), col("A", "summary_offset")), (None, Some(std::fs::metadata(&a).unwrap().len().to_string())), "{name}: no turn held: no pending, the cursor at the end");
        assert_eq!((col("B", "pending_ms"), col("B", "summary_offset")), (pending_b, offset_b), "{name}: the held turn keeps its pending work and its cursor");
        assert_eq!(lab.rows(host, "B").len(), 1, "{name}");
    }
}

#[test]
fn controls_follow_the_flow_rules_and_the_row_takes_the_selection_this_hook_committed() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    lab.start(host, "S", None, t);
    let sel = || -> (Option<i64>, i64) { lab.core.conn().query_row("SELECT task_id, task_epoch FROM session WHERE session_id='S'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap() };
    lab.prompt(host, "S", Some("p0"), "MARK-PROMPT-0", t + 500);
    let earlier = sel();
    // an analysis suppresses its turn's prompt and answer, and closes the earlier turn
    lab.prompt(host, "S", Some("a1"), "analyze previous session", t + 1000);
    lab.stop(host, "S", Some("a1"), Some("MARK-ANSWER-ANALYSIS"), None, t + 2000);
    let rows = lab.rows(host, "S");
    assert_eq!((rows[0].closed, rows[1].prompt.clone(), rows[1].answer.clone(), rows[1].quiet), (Some(t + 1000), None, None, 1), "{rows:?}");
    // a control only: a content-free row that closes the earlier turn and suppresses its own answer
    lab.prompt(host, "S", Some("c1"), "new task", t + 3000);
    lab.stop(host, "S", Some("c1"), Some("MARK-ANSWER-CONTROL"), None, t + 4000);
    let rows = lab.rows(host, "S");
    assert_eq!((rows[2].prompt.clone(), rows[2].answer.clone(), rows[2].quiet), (None, None, 1), "{rows:?}");
    let after = sel();
    assert_ne!(after, earlier, "the control switched the task");
    assert_eq!((rows[2].task_id, rows[2].epoch), after, "the row has the selection this hook committed");
    assert_eq!((rows[0].task_id, rows[0].epoch), earlier, "an earlier row keeps its own");
    // a control followed by work keeps the work text, and its answer
    lab.prompt(host, "S", Some("w1"), "new task\nMARK-WORK implement it", t + 5000);
    lab.stop(host, "S", Some("w1"), Some("MARK-ANSWER-WORK"), None, t + 6000);
    let rows = lab.rows(host, "S");
    assert!(rows[3].prompt.as_deref() == Some("MARK-WORK implement it") && rows[3].answer.as_deref() == Some("MARK-ANSWER-WORK") && rows[3].quiet == 0, "{rows:?}");
    // a selection that is not applied leaves the earlier values on the row
    let kept = sel();
    lab.prompt(host, "S", Some("f1"), "continue T999\nMARK-WORK-2", t + 7000);
    let rows = lab.rows(host, "S");
    assert_eq!(sel(), kept, "nothing was selected");
    assert_eq!((rows[4].task_id, rows[4].epoch), kept);
}

#[test]
fn harness_records_blocks_redactions_and_the_cut_are_applied_in_order_and_their_seams_recorded() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    lab.start(host, "S", None, t);
    let one = |id: &str, text: &str, w: i64| -> Turn {
        lab.prompt(host, "S", Some(id), text, w);
        lab.rows(host, "S").into_iter().find(|r| r.rid == rid(host, id)).unwrap()
    };
    // a host record is no typed prompt
    assert_eq!(one("h1", "<system-reminder>MARK-HARNESS</system-reminder>", t + 1000).prompt, None);
    // an embedded data block is removed whole, the typed text around it stays, and the join is a seam
    let r = one("b1", "before <membaton-data nonce=0123456789abcdef>MARK-BLOCK</membaton-data nonce=0123456789abcdef> after", t + 2000);
    assert_eq!((r.prompt.as_deref(), r.spans.as_deref()), (Some("before  after"), Some("[[0,7],[7,13]]")));
    // a redaction is a seam: the marker belongs to no preserved span
    let r = one("s1", &format!("key {SECRET} rest"), t + 3000);
    assert_eq!((r.prompt.as_deref(), r.spans.as_deref()), (Some("key [REDACTED] rest"), Some("[[0,4],[14,19]]")));
    // a long text keeps its first 60% and last 30% around the existing marker, and that marker is a seam
    let long = "word ".repeat(800);
    let r = one("l1", &long, t + 4000);
    let want = transcript::limit_item(long.trim(), 2000);
    assert_eq!(r.prompt.as_deref(), Some(want.as_str()));
    let spans: Vec<(usize, usize)> = serde_json::from_str(r.spans.as_deref().unwrap()).unwrap();
    assert_eq!(spans.len(), 2, "{spans:?}");
    assert_eq!(spans.iter().map(|s| want[s.0..s.1].chars().count()).sum::<usize>(), 1800);
    assert!(!want[spans[0].1..spans[1].0].is_empty() && want[spans[0].1..spans[1].0].contains("characters left out"));
    // a secret across the cut boundary is redacted before the cut: no part of it is stored
    let r = one("c1", &format!("{}{SECRET} {}", "w ".repeat(595), "tail ".repeat(800)), t + 5000);
    let p = r.prompt.unwrap();
    assert!(p.contains("[REDACTED]") && !p.contains("sk-") && !p.contains("abcdef"), "{}", p.chars().take(40).collect::<String>());
    // Unicode at the cut: whole scalar values, spans on character boundaries
    let r = one("k1", &"가나다라마 ".repeat(700), t + 6000);
    let (p, spans): (String, Vec<(usize, usize)>) = (r.prompt.unwrap(), serde_json::from_str(r.spans.as_deref().unwrap()).unwrap());
    assert!(spans.iter().all(|s| p.is_char_boundary(s.0) && p.is_char_boundary(s.1)));
    assert_eq!(spans.iter().map(|s| p[s.0..s.1].chars().count()).sum::<usize>(), 1800);
    // the same pipeline for the answer
    lab.stop(host, "S", Some("k1"), Some(&format!("MARK-ANSWER <membaton-data nonce=0123456789abcdef>MARK-BLOCK</membaton-data nonce=0123456789abcdef> {SECRET}")), None, t + 7000);
    let a = lab.rows(host, "S").into_iter().find(|r| r.rid == rid(host, "k1")).unwrap().answer.unwrap();
    assert_eq!(a, "MARK-ANSWER  [REDACTED]");
}

// ---- section 2: the turn-end check ----

fn cu(text: &str) -> Value {
    json!({"type": "user", "message": {"role": "user", "content": text}})
}
fn ca(text: &str) -> Value {
    json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
}
fn cend() -> Value {
    json!({"type": "system", "subtype": "turn_duration", "durationMs": 1200})
}
fn append(p: &Path, records: &[Value]) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap();
    for r in records {
        writeln!(f, "{r}").unwrap();
    }
}
fn len(p: &Path) -> i64 {
    std::fs::metadata(p).unwrap().len() as i64
}

#[test]
fn the_stand_in_closes_an_open_row_only_when_the_transcript_ends_its_turn() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let (host, tp) = (Host::Claude, lab.dir.path().join("a.jsonl"));
    // the prompt record is written before the hook ran
    append(&tp, &[cu("MARK-PROMPT")]);
    lab.start(host, "S", Some(&tp), t);
    lab.prompt_at(host, "S", Some("p1"), "MARK-PROMPT", Some(&tp), &lab.repo, t + 1000);
    let anchor = lab.rows(host, "S")[0].anchor;
    assert_eq!(anchor, Some(len(&tp)), "the end of the transcript when the prompt was handled");
    // idle, but the last turn record is the assistant's: a live turn
    append(&tp, &[ca("MARK-ASSISTANT")]);
    lab.check(t + 7 * MIN);
    assert_eq!(lab.rows(host, "S")[0].closed, None);
    // the turn-end record closes it prompt-only, once the idle time has passed
    append(&tp, &[cend()]);
    lab.check(t + 2 * MIN);
    assert_eq!(lab.rows(host, "S")[0].closed, None, "not idle yet");
    lab.check(t + 7 * MIN);
    let r = lab.rows(host, "S").remove(0);
    assert!(r.closed.is_some_and(|c| c >= r.captured && c <= t + 7 * MIN) && r.close_gen.is_some() && r.answer.is_none(), "{r:?}");
    // the record written after the hook: nothing before the anchor counts
    let tp2 = lab.dir.path().join("b.jsonl");
    std::fs::write(&tp2, "").unwrap(); // the host creates the file before its first prompt
    lab.start(host, "T", Some(&tp2), t);
    lab.prompt_at(host, "T", Some("q1"), "MARK-PROMPT", Some(&tp2), &lab.repo, t + 1000);
    append(&tp2, &[cu("MARK-PROMPT"), ca("MARK-ASSISTANT"), cend()]);
    lab.check(t + 14 * MIN);
    assert!(lab.rows(host, "T")[0].closed.is_some());
}

#[test]
fn the_anchor_is_the_earlier_of_the_previous_close_and_this_prompts_end_and_a_row_changed_during_the_scan_is_not_closed() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let (host, tp) = (Host::Claude, lab.dir.path().join("a.jsonl"));
    append(&tp, &[cu("MARK-PROMPT-1"), ca("a")]);
    lab.start(host, "S", Some(&tp), t);
    lab.prompt_at(host, "S", Some("p1"), "MARK-PROMPT-1", Some(&tp), &lab.repo, t + 1000);
    let at_close = len(&tp);
    lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER-1"), Some(&tp), t + 2000);
    // the host writes the turn's end record after the Stop hook, then the next prompt's hook runs
    append(&tp, &[cend()]);
    lab.prompt_at(host, "S", Some("p2"), "MARK-PROMPT-2", Some(&tp), &lab.repo, t + 3000);
    let rows = lab.rows(host, "S");
    assert_eq!(rows[1].anchor, Some(at_close), "the earlier of the two ends");
    assert!(len(&tp) > at_close);
    // the previous turn's end record lies after the anchor, but the prompt record that follows it is the last turn record
    append(&tp, &[cu("MARK-PROMPT-2")]);
    lab.check(t + 8 * MIN);
    assert_eq!(lab.rows(host, "S")[1].closed, None);
    // a hook of the session between the scan and the close: the new prompt closed the row itself and the stale scan changes nothing
    append(&tp, &[ca("MARK-ASSISTANT"), cend()]);
    // weak: the probe is stored in the core, and a strong handle would keep the core (and its database) alive after the lab is dropped
    let (core, repo, tp2) = (Arc::downgrade(&lab.core), lab.repo.clone(), tp.clone());
    let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let f2 = fired.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what.starts_with("turn ") && !f2.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let mut r = HookRequest { host: "claude".into(), event: "prompt".into(), session_id: "S".into(), cwd: repo.to_string_lossy().into_owned(), claude_project_dir: Some(repo.to_string_lossy().into_owned()), transcript_path: Some(tp2.to_string_lossy().into_owned()), ..Default::default() };
            (r.rid, r.prompt) = (rid(Host::Claude, "p3"), Some("MARK-PROMPT-3".into()));
            core.upgrade().unwrap().hook_at(Host::Claude, &r, t + 8 * MIN - 1000);
        }
    }));
    lab.check(t + 8 * MIN);
    assert!(fired.load(std::sync::atomic::Ordering::SeqCst), "the scan reached the turn-end check");
    let rows = lab.rows(host, "S");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].closed, Some(t + 8 * MIN - 1000), "closed by the new prompt, not by the stale scan");
    assert_eq!(rows[2].closed, None, "the new turn is open");
}

// ---- section 2: Stop attribution ----

#[test]
fn each_closed_turn_gets_its_own_attribution_from_its_own_worktree_even_after_a_move_and_a_restart() {
    let mut lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    let repo2 = lab.dir.path().join("repo2");
    git(&lab.repo, &["worktree", "add", "-q", "-b", "feature", &repo2.to_string_lossy()]);
    let head = git(&lab.repo, &["rev-parse", "HEAD"]);
    lab.start(host, "S", None, t);
    lab.prompt(host, "S", Some("a"), "MARK-PROMPT-A", t + 1000);
    lab.stop(host, "S", Some("a"), Some("MARK-ANSWER-A"), None, t + 2000);
    // B begins in the other worktree before A's read ran
    lab.prompt_at(host, "S", Some("b"), "MARK-PROMPT-B", None, &repo2, t + 3000);
    lab.stop(host, "S", Some("b"), Some("MARK-ANSWER-B"), None, t + 4000);
    let rows = lab.rows(host, "S");
    assert_ne!(rows[0].worktree, rows[1].worktree, "bound at the prompt");
    assert!(rows.iter().all(|r| r.stop_worktree.is_none()), "no read ran yet");
    // a restart with several rows lacking attribution reads them all
    lab.reopen();
    summarizer::restart_reads(&lab.core).unwrap();
    summarizer::turn::attribute(&lab.core).unwrap();
    let rows = lab.rows(host, "S");
    let got: Vec<_> = rows.iter().map(|r| (r.stop_worktree.clone(), r.stop_branch.clone(), r.stop_head.clone())).collect();
    assert_eq!(got, [(Some(rows[0].worktree.clone()), Some("main".into()), Some(head.clone())), (Some(rows[1].worktree.clone()), Some("feature".into()), Some(head))]);
    // a worktree that cannot be read stores the unknown branch and no head
    lab.core.conn().execute("UPDATE turn SET worktree_id='gone', stop_worktree=NULL, stop_branch=NULL, stop_head=NULL WHERE turn=?1", [rows[0].turn]).unwrap();
    summarizer::turn::attribute(&lab.core).unwrap();
    let r = &lab.rows(host, "S")[0];
    assert_eq!((r.stop_worktree.as_deref(), r.stop_branch.as_deref(), r.stop_head.as_deref()), (Some("gone"), Some(scope::UNKNOWN_BRANCH), None));
    // an open row is never attributed
    lab.prompt(host, "S", Some("c"), "MARK-PROMPT-C", t + 5000);
    summarizer::turn::attribute(&lab.core).unwrap();
    assert!(lab.rows(host, "S")[2].stop_worktree.is_none());
}

// ---- the hook process's request ----

const OK: &str = r#"{"output":"","seq":null,"log":null}"#;

fn listener() -> (Listener, TestHome) {
    let fake = Listener::start(Mode::Hook { api: membaton::daemon::API, delay_ms: 0, body: OK.into() });
    let h = TestHome::on_port(fake.port, true);
    (fake, h)
}

fn cli(h: &TestHome, host: &str, event: &str, input: Value, env: &[(&str, &str)]) -> Out {
    let mut c = membaton(h.path());
    c.args(["hook", host, event]);
    for (k, v) in env {
        c.env(k, v);
    }
    run(c, input.to_string().as_bytes(), Duration::from_secs(30))
}

/// The JSON bodies of the hook POSTs to /hook/<route>.
fn sent(fake: &Listener, route: &str) -> Vec<Value> {
    fake.requests()
        .into_iter()
        .filter(|r| r.starts_with(&format!("POST /hook/{route} ")))
        .map(|r| serde_json::from_str(r.split("\r\n\r\n").nth(1).unwrap()).unwrap())
        .collect()
}

fn input(sid: &str, cwd: &Path, extra: Value) -> Value {
    let mut v = json!({"session_id": sid, "cwd": cwd.to_string_lossy()});
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

#[test]
fn the_hook_process_sends_the_prompt_the_answer_and_the_identity_for_the_main_session_only() {
    let (fake, h) = listener();
    let t = TempDir::new("turns-cli");
    let r = t.path().join("repo");
    new_repo(&r);
    // a main prompt: the raw prompt and the identity's digest
    cli(&h, "codex", "prompt", input("S", &r, json!({"prompt": "MARK-PROMPT", "turn_id": "t1", "hook_event_name": "UserPromptSubmit"})), &[]);
    let b = sent(&fake, "prompt").remove(0);
    assert_eq!((b["prompt"].as_str(), b["rid"].as_str().map(String::from), b.get("answer")), (Some("MARK-PROMPT"), rid(Host::Codex, "t1"), None));
    // the same on Claude, whose identity is prompt_id
    cli(&h, "claude", "prompt", input("C", &r, json!({"prompt": "MARK-PROMPT", "prompt_id": "t1"})), &[("CLAUDE_PROJECT_DIR", &r.to_string_lossy())]);
    let b = sent(&fake, "prompt").remove(1);
    assert_eq!((b["prompt"].as_str(), b["rid"].as_str().map(String::from)), (Some("MARK-PROMPT"), rid(Host::Claude, "t1")));
    // a subagent's prompt carries neither text nor identity
    cli(&h, "claude", "prompt", input("C", &r, json!({"prompt": "MARK-SUBAGENT", "prompt_id": "t2", "agent_id": "ag-1"})), &[("CLAUDE_PROJECT_DIR", &r.to_string_lossy())]);
    let b = sent(&fake, "prompt").remove(2);
    assert_eq!((b.get("prompt"), b.get("rid"), b["sub"].as_bool()), (None, None, Some(true)));
    // a Stop: its answer when the host gave a string; none for null, StopFailure (whose field is an error string) or Interrupt
    let stops: [(&str, &str, Value, bool); 5] = [
        ("codex", "Stop", json!("MARK-ANSWER"), true),
        ("codex", "Stop", Value::Null, false),
        ("codex", "Interrupt", json!("MARK-ANSWER"), false),
        ("claude", "Stop", json!("MARK-ANSWER"), true),
        ("claude", "StopFailure", json!("MARK-API-ERROR"), false),
    ];
    for (i, (host, name, msg, answer)) in stops.iter().enumerate() {
        let id = if *host == "codex" { json!({"turn_id": "t1"}) } else { json!({"prompt_id": "t1"}) };
        let mut inp = input("S", &r, json!({"hook_event_name": name, "last_assistant_message": msg}));
        inp[if *host == "codex" { "turn_id" } else { "prompt_id" }] = id.as_object().unwrap().values().next().unwrap().clone();
        cli(&h, host, "stop", inp, &[("CLAUDE_PROJECT_DIR", &r.to_string_lossy())]);
        let b = sent(&fake, "stop").remove(i);
        let h2 = Host::parse(host).unwrap();
        assert_eq!((b["answer"].as_str().is_some(), b["rid"].as_str().map(String::from)), (*answer, rid(h2, "t1")), "{host} {name}");
    }
    // a Claude subagent's Stop sends nothing at all; a session start carries no text
    let before = fake.requests().len();
    cli(&h, "claude", "stop", input("C", &r, json!({"hook_event_name": "Stop", "last_assistant_message": "MARK-SUBAGENT", "agent_id": "ag-1"})), &[("CLAUDE_PROJECT_DIR", &r.to_string_lossy())]);
    assert_eq!(fake.requests().len(), before);
    cli(&h, "codex", "session-start", input("S", &r, json!({"prompt": "MARK-PROMPT", "turn_id": "t1", "source": "startup"})), &[]);
    let b = sent(&fake, "session-start").remove(0);
    assert_eq!((b.get("prompt"), b.get("answer"), b.get("rid")), (None, None, None));
    // nothing of any text in the log
    assert!(!read_log(h.path()).contains("MARK-"));
}

#[test]
fn a_switched_off_or_marked_session_sends_no_text_and_a_long_environment_field_is_left_out_with_a_fixed_code() {
    let (fake, h) = listener();
    let t = TempDir::new("turns-cli2");
    let r = t.path().join("repo");
    new_repo(&r);
    cli(&h, "codex", "prompt", input("S", &r, json!({"prompt": "memory off\nMARK-PROMPT", "turn_id": "t1"})), &[]);
    let b = sent(&fake, "prompt").remove(0);
    assert_eq!((b.get("prompt"), b.get("rid").is_some(), b["off"].as_bool()), (None, false, Some(true)));
    cli(&h, "codex", "prompt", input("S", &r, json!({"prompt": "MARK-PROMPT", "turn_id": "t2"})), &[]);
    let b = sent(&fake, "prompt").remove(1);
    assert_eq!((b.get("prompt"), b["off"].as_bool()), (None, Some(true)), "the marker the command left");
    // 20,000 Korean characters are 60,000 bytes: over 32 KiB, so the field is left out
    let long = "가".repeat(20_000);
    cli(&h, "claude", "prompt", input("C", &r, json!({"prompt": "MARK-PROMPT", "prompt_id": "t3"})), &[("CLAUDE_PROJECT_DIR", &long)]);
    let b = sent(&fake, "prompt").remove(2);
    assert!(b.get("claude_project_dir").is_none() && b["prompt"].as_str() == Some("MARK-PROMPT"), "{}", b.to_string().len());
    let log = read_log(h.path());
    assert!(log.contains("CLAUDE_PROJECT_DIR is over 32 KiB; left out") && !log.contains("가가가") && !log.contains("MARK-"), "{log}");
    let ok = "나".repeat(10_000);
    cli(&h, "claude", "prompt", input("C", &r, json!({"prompt": "MARK-PROMPT", "prompt_id": "t4"})), &[("CLAUDE_PROJECT_DIR", &ok)]);
    assert_eq!(sent(&fake, "prompt").remove(3)["claude_project_dir"].as_str(), Some(ok.as_str()));
}

#[test]
fn a_slow_standard_input_ends_at_the_watchdog_without_a_request_or_any_text_in_the_log() {
    let (fake, h) = listener();
    let t = TempDir::new("turns-cli3");
    let r = t.path().join("repo");
    new_repo(&r);
    let mut c = membaton(h.path());
    c.args(["hook", "codex", "prompt"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let mut child = c.spawn().unwrap();
    let body = input("S", &r, json!({"prompt": "MARK-PROMPT", "turn_id": "t1"})).to_string();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&body.as_bytes()[..body.len() / 2]).unwrap();
    stdin.flush().unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    let status = child.try_wait().unwrap();
    assert!(status.is_some_and(|s| s.success()), "the watchdog ended the hook: {status:?}");
    let _ = stdin.write_all(&body.as_bytes()[body.len() / 2..]);
    drop(stdin);
    assert!(sent(&fake, "prompt").is_empty());
    assert!(!read_log(h.path()).contains("MARK-"));
}

// ---- the daemon's body limit ----

#[test]
fn the_daemon_takes_a_hook_body_up_to_the_limit_plus_its_room_and_refuses_one_byte_more() {
    let env = Env::start_with(json!({"summarizer": {"backends": ["anthropic"]}}));
    let t = TempDir::new("turns-body");
    let r = t.path().join("repo");
    new_repo(&r);
    env.hook_ok("session-start", &hreq("codex", "session-start", "B", &r));
    let max = membaton::hook::HOOK_BODY_MAX;
    assert_eq!(max, 1024 * 1024 + 128 * 1024);
    let body = |pad: usize| {
        let mut v = hreq("codex", "prompt", "B", &r);
        v["prompt"] = json!("a".repeat(pad));
        v.to_string()
    };
    let base = body(0).len();
    let post = |b: &str| env.raw("POST", "/hook/prompt", &[("Authorization", &format!("Bearer {TOKEN}")), ("Content-Type", "application/json")], b.as_bytes()).status;
    assert_eq!(post(&body(max - base)), 200);
    assert_eq!(post(&body(max - base + 1)), 413);
    // a prompt just below the stdin limit, heavily escaped, reaches the daemon whole through the real hook process
    let quotes = "\"".repeat(500_000);
    // the hook process leaves after about a second whatever the daemon is doing, with exit 0: the write lock held here keeps the daemon from
    // committing the row until the hook has gone, as a loaded machine does
    let hold = env.db();
    hold.execute_batch("BEGIN IMMEDIATE").unwrap();
    let o = run({ let mut c = membaton(env.dir.path()); c.args(["hook", "codex", "prompt"]); c }, input("B", &r, json!({"prompt": quotes, "turn_id": "big"})).to_string().as_bytes(), Duration::from_secs(60));
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    hold.execute_batch("COMMIT").unwrap();
    // the exit of the hook is no proof of the commit: the row is waited for by its identity, on a monotonic clock, for at most 10 seconds
    let until = std::time::Instant::now() + Duration::from_secs(10);
    let p: String = loop {
        match env.db().query_row("SELECT prompt FROM turn WHERE rid=?1", [rid(Host::Codex, "big")], |x| x.get(0)) {
            Ok(p) => break p,
            Err(rusqlite::Error::QueryReturnedNoRows) if std::time::Instant::now() < until => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => panic!("no turn row for the identity within 10 s: {e}; turn rows of the session: {}", env.db().query_row("SELECT count(*) FROM turn WHERE session_id='B'", [], |x| x.get::<_, i64>(0)).unwrap_or(-1)),
        }
    };
    assert!(p.contains(&format!("[… {} characters left out …]", 500_000 - 1800)), "the whole text reached the cut");
}

// ---- 0022 P1 fix round 1 ----

fn selection(lab: &Lab, sid: &str) -> (Option<i64>, i64) {
    lab.core.conn().query_row("SELECT task_id, task_epoch FROM session WHERE session_id=?1", [sid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

/// A main prompt's request as the hook process builds it, to be handled later or elsewhere.
fn prompt_req(lab: &Lab, host: Host, sid: &str, id: &str, text: &str) -> HookRequest {
    let mut r = lab.req(host, "prompt", sid, None);
    r.rid = rid(host, id);
    r.ctl = membaton::control::parse(text);
    r.prompt = Some(text.into());
    r
}

#[test]
fn overlapping_prompts_one_captured_after_a_newer_prompts_row_opens_nothing_and_closes_nothing() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    lab.start(host, "S", None, t);
    // A's selection runs, then B's whole hook (selection and capture), then A's capture
    let (core, b) = (lab.core.clone(), prompt_req(&lab, host, "S", "b", "new task\nMARK-WORK-B"));
    let fired = Arc::new(AtomicBool::new(false));
    let f = fired.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what == "capture" && !f.swap(true, SeqCst) {
            core.hook_at(host, &b, t + 2000);
        }
    }));
    lab.core.hook_at(host, &prompt_req(&lab, host, "S", "a", "new task\nMARK-WORK-A"), t + 1000);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert!(fired.load(SeqCst), "A's capture was reached");
    let rows = lab.rows(host, "S");
    assert_eq!(rows.len(), 1, "the older prompt opens no row after the newer one's: {rows:?}");
    assert_eq!((rows[0].rid.clone(), rows[0].closed, rows[0].captured), (rid(host, "b"), None, t + 2000), "{rows:?}");
    assert_eq!((rows[0].task_id, rows[0].epoch), selection(&lab, "S"), "B's own selection");
    // its identity is no mark either: the host's retry of it would be a new prompt, and a late Stop of it matches nothing
    assert_eq!(lab.n("SELECT count(*) FROM turn_mark"), 0);
    lab.stop(host, "S", Some("a"), Some("MARK-ANSWER-A"), None, t + 3000);
    assert_eq!(lab.rows(host, "S"), rows, "a Stop of the dropped prompt changes nothing");
}

#[test]
fn overlapping_prompts_each_row_takes_the_selection_its_own_hook_committed_and_is_closed_by_the_newer_one() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    lab.start(host, "S", None, t);
    // A is an ordinary prompt (the selection stays), B switches the task
    let (a, b) = (prompt_req(&lab, host, "S", "a", "MARK-WORK-A"), prompt_req(&lab, host, "S", "b", "new task\nMARK-WORK-B"));
    // A selects and waits before its capture; B then selects and waits before its capture; A captures; B captures
    let step = Arc::new((Mutex::new(0u8), Condvar::new()));
    type Seen = Vec<(String, (Option<i64>, i64))>;
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let (st, sn, core) = (step.clone(), seen.clone(), lab.core.clone());
    let wait_for = |st: &(Mutex<u8>, Condvar), n: u8| drop(st.1.wait_while(st.0.lock().unwrap(), |s| *s < n).unwrap());
    let set = |st: &(Mutex<u8>, Condvar), n: u8| {
        *st.0.lock().unwrap() = n;
        st.1.notify_all();
    };
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what != "capture" {
            return;
        }
        let me = std::thread::current().name().unwrap_or("").to_string();
        let sel = core.conn().query_row("SELECT task_id, task_epoch FROM session WHERE session_id='S'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        sn.lock().unwrap().push((me.clone(), sel));
        if me == "A" {
            set(&st, 1);
            wait_for(&st, 2);
        } else {
            set(&st, 2);
            wait_for(&st, 3);
        }
    }));
    let run = |name: &str, r: HookRequest, w: i64| {
        let c = lab.core.clone();
        std::thread::Builder::new().name(name.into()).spawn(move || c.hook_at(host, &r, w)).unwrap()
    };
    let ta = run("A", a, t + 1000);
    wait_for(&step, 1);
    let tb = run("B", b, t + 2000);
    wait_for(&step, 2);
    ta.join().unwrap();
    set(&step, 3);
    tb.join().unwrap();
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    let seen = seen.lock().unwrap().clone();
    let of = |n: &str| seen.iter().find(|(m, _)| m == n).unwrap().1;
    assert_ne!(of("A"), of("B"), "the two selections differ");
    let rows = lab.rows(host, "S");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[0].rid.clone(), (rows[0].task_id, rows[0].epoch)), (rid(host, "a"), of("A")), "A keeps what its own selection committed: {rows:?}");
    assert_eq!((rows[1].rid.clone(), (rows[1].task_id, rows[1].epoch)), (rid(host, "b"), of("B")), "{rows:?}");
    assert_eq!((rows[0].closed, rows[1].closed), (Some(t + 2000), None), "the newer prompt closes the older row at its own capture time: {rows:?}");
}

#[test]
fn a_stand_in_close_reads_its_attribution_with_no_later_hook_and_no_restart() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let (host, tp) = (Host::Claude, lab.dir.path().join("a.jsonl"));
    append(&tp, &[cu("MARK-PROMPT")]);
    lab.start(host, "S", Some(&tp), t);
    lab.prompt_at(host, "S", Some("p1"), "MARK-PROMPT", Some(&tp), &lab.repo, t + 1000);
    append(&tp, &[ca("MARK-ASSISTANT"), cend()]);
    let head = git(&lab.repo, &["rev-parse", "HEAD"]);
    lab.check(t + 7 * MIN);
    let r = lab.rows(host, "S").remove(0);
    assert!(r.closed.is_some(), "{r:?}");
    assert_eq!((r.stop_worktree.clone(), r.stop_branch.as_deref(), r.stop_head.as_deref()), (Some(r.worktree.clone()), Some("main"), Some(head.as_str())), "{r:?}");
}

#[test]
fn control_then_work_stores_only_the_work_text_and_the_removed_control_is_no_span() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    lab.start(host, "S", None, t);
    let one = |id: &str, text: &str, w: i64| -> Turn {
        lab.prompt(host, "S", Some(id), text, w);
        lab.stop(host, "S", Some(id), Some("MARK-ANSWER"), None, w + 100);
        lab.rows(host, "S").into_iter().find(|r| r.rid == rid(host, id)).unwrap()
    };
    let r = one("w1", "new task\nMARK-WORK implement it", t + 1000);
    assert_eq!((r.prompt.as_deref(), r.spans.as_deref(), r.answer.as_deref(), r.quiet), (Some("MARK-WORK implement it"), Some("[[0,22]]"), Some("MARK-ANSWER"), 0));
    let r = one("w2", "analyze previous session\r\n\r\nMARK-WORK-2", t + 2000);
    assert_eq!((r.prompt.as_deref(), r.answer.as_deref(), r.quiet), (None, None, 1), "an analysis keeps neither prompt nor answer");
    let r = one("w5", "작업 목록\r\n\r\nMARK-WORK-5", t + 2500);
    assert_eq!((r.prompt.as_deref(), r.answer.as_deref(), r.quiet), (Some("MARK-WORK-5"), Some("MARK-ANSWER"), 0));
    let r = one("w3", "resume task T1\r\n\r\n  MARK-WORK-3  ", t + 3000);
    assert_eq!((r.prompt.as_deref(), r.spans.as_deref()), (Some("MARK-WORK-3"), Some("[[0,11]]")));
    // work on the control's own line has no boundary to cut at: the line stays whole
    let r = one("w4", "Continue the work from the previous session and finish it.", t + 4000);
    assert_eq!(r.prompt.as_deref(), Some("Continue the work from the previous session and finish it."));
}

#[test]
fn a_later_stops_empty_answer_replaces_the_earlier_one_and_an_absent_one_changes_nothing() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    lab.start(host, "S", None, t);
    lab.prompt(host, "S", Some("p1"), "MARK-PROMPT", t + 1000);
    let row = || lab.rows(host, "S").remove(0);
    lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER-1"), None, t + 2000);
    let first = row();
    assert_eq!(first.answer.as_deref(), Some("MARK-ANSWER-1"));
    // absent (null or missing): nothing changes
    lab.stop(host, "S", Some("p1"), None, None, t + 3000);
    assert_eq!(row(), first);
    // present and empty, or empty once sanitized: the answer goes and the version moves
    lab.stop(host, "S", Some("p1"), Some(""), None, t + 4000);
    let r = row();
    assert_eq!((r.answer.clone(), r.version, r.closed, r.close_gen), (None, first.version + 1, first.closed, first.close_gen));
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE answer_spans IS NOT NULL"), 0);
    lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER-2"), None, t + 5000);
    assert_eq!((row().answer.as_deref(), row().version), (Some("MARK-ANSWER-2"), first.version + 2));
    lab.stop(host, "S", Some("p1"), Some(" \n\t "), None, t + 6000);
    let r = row();
    assert_eq!((r.answer.clone(), r.version), (None, first.version + 3));
    // empty again: nothing left to change
    lab.stop(host, "S", Some("p1"), Some(""), None, t + 7000);
    assert_eq!(row(), r);
}

#[test]
fn a_prompt_handled_before_its_transcript_exists_is_closed_and_attributed_with_no_later_hook_and_survives_a_restart() {
    let mut lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    let head = git(&lab.repo, &["rev-parse", "HEAD"]);
    // the host has not created the file when the prompt hook runs, and no other hook of the session follows
    let (tp, tu) = (lab.dir.path().join("late.jsonl"), lab.dir.path().join("late-u.jsonl"));
    for (sid, p) in [("S", &tp), ("U", &tu)] {
        lab.start(host, sid, Some(p), t);
        lab.prompt_at(host, sid, Some("p1"), "MARK-PROMPT", Some(p), &lab.repo, t + 1000);
        assert!(!p.exists());
        append(p, &[cu("MARK-PROMPT"), ca("MARK-ASSISTANT"), cend()]);
    }
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE transcript_path IS NOT NULL"), 0, "the daemon never stored a path");
    lab.check(t + 7 * MIN);
    let r = lab.rows(host, "S").remove(0);
    assert!(r.closed.is_some_and(|c| c >= r.captured) && r.close_gen.is_some() && r.answer.is_none(), "{r:?}");
    assert_eq!((r.stop_worktree.clone(), r.stop_branch.as_deref(), r.stop_head.as_deref()), (Some(r.worktree.clone()), Some("main"), Some(head.as_str())), "{r:?}");
    // the stored anchor and its path survive a restart: the row of U was closed by the same check, so look at a new one after reopening
    lab.reopen();
    lab.start(host, "V", Some(&lab.dir.path().join("late-v.jsonl")), t);
    let tv = lab.dir.path().join("late-v.jsonl");
    lab.prompt_at(host, "V", Some("p1"), "MARK-PROMPT", Some(&tv), &lab.repo, t + 1000);
    lab.reopen();
    append(&tv, &[cu("MARK-PROMPT"), ca("MARK-ASSISTANT"), cend()]);
    lab.check(t + 14 * MIN);
    assert!(lab.rows(host, "V")[0].closed.is_some() && lab.rows(host, "U")[0].closed.is_some());
    // the position belongs to the path it was taken on: a session that now has another file is not judged by it
    let (tp2, tp3) = (lab.dir.path().join("other.jsonl"), lab.dir.path().join("late2.jsonl"));
    lab.start(host, "T", Some(&tp3), t);
    lab.prompt_at(host, "T", Some("q1"), "MARK-PROMPT", Some(&tp3), &lab.repo, t + 1000);
    append(&tp3, &[cu("MARK-PROMPT"), ca("MARK-ASSISTANT"), cend()]);
    append(&tp2, &[cu("MARK-OTHER"), ca("MARK-ASSISTANT"), cend()]);
    lab.core.conn().execute("UPDATE session SET transcript_path=?1 WHERE session_id='T'", [tp2.to_string_lossy().into_owned()]).unwrap();
    lab.check(t + 30 * MIN);
    assert_eq!(lab.rows(host, "T")[0].closed, None);
}

#[test]
fn a_combining_character_after_a_removed_block_is_composed_and_what_joined_is_no_span() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    lab.start(host, "S", None, t);
    let blk = "<membaton-data nonce=0123456789abcdef>MARK-BLOCK</membaton-data nonce=0123456789abcdef>";
    let one = |id: &str, text: &str, w: i64| -> Turn {
        lab.prompt(host, "S", Some(id), text, w);
        lab.rows(host, "S").into_iter().find(|r| r.rid == rid(host, id)).unwrap()
    };
    // e + (block) + U+0301: one scalar value after the NFC of the whole, which belongs to no span
    let r = one("n1", &format!("xe{blk}\u{301} rest"), t + 1000);
    assert_eq!((r.prompt.as_deref(), r.spans.as_deref()), (Some("x\u{e9} rest"), Some("[[0,1],[3,8]]")));
    // Hangul jamo that compose across the removed block
    let r = one("n2", &format!("\u{1100}{blk}\u{1161}"), t + 2000);
    assert_eq!((r.prompt.as_deref(), r.spans.as_deref()), (Some("\u{ac00}"), Some("[]")));
    // the cut counts the composed text: 2,001 scalar values before the composition, 2,000 after it
    let r = one("n3", &format!("{}e{blk}\u{301}", "w".repeat(1999)), t + 3000);
    assert_eq!(r.prompt.as_deref().map(|p| p.chars().count()), Some(2000), "{:?}", r.prompt.as_deref().map(|p| p.chars().rev().take(3).collect::<String>()));
}

#[test]
fn the_digest_shows_no_text_in_its_debug_output() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let d = summarizer::turn::digest(&lab.core, "MARK-PROMPT");
    assert!(d.text.is_some());
    let shown = format!("{d:?} {:#?}", d);
    assert!(!shown.contains("MARK-"), "{shown}");
}

#[test]
fn the_request_stays_within_the_daemons_body_limit_with_the_largest_escaped_environment_field_and_a_prompt_or_answer_near_the_stdin_limit() {
    let (fake, h) = listener();
    let t = TempDir::new("turns-cli4");
    let r = t.path().join("repo");
    new_repo(&r);
    let (limit, stdin_max) = (membaton::hook::HOOK_BODY_MAX, membaton::hook::MAX_BODY);
    // a field filled so that the whole standard input is 8 bytes under its limit
    let fit = |extra: Value, key: &str, head: &str| -> (Value, usize) {
        let mut v = input("S", &r, extra);
        v[key] = json!(head);
        let pad = stdin_max - 8 - v.to_string().len();
        v[key] = json!(format!("{head}{}", "a".repeat(pad)));
        assert_eq!(v.to_string().len(), stdin_max - 8);
        (v, head.len() + pad)
    };
    let body_len = |route: &str, n: usize| fake.requests().into_iter().filter(|q| q.starts_with(&format!("POST /hook/{route} "))).nth(n).unwrap().split("\r\n\r\n").nth(1).unwrap().len();
    // the largest raw environment field made only of characters JSON writes as six bytes: 196,608 bytes once serialized
    let worst = "\u{1}".repeat(32 * 1024);
    // a control on the prompt's first line, then a prompt just below the standard-input limit
    let (p, plen) = fit(json!({"prompt_id": "t1", "prompt": ""}), "prompt", &format!("rename task T1 \"{}\"\n", "가".repeat(120)));
    cli(&h, "claude", "prompt", p.clone(), &[("CLAUDE_PROJECT_DIR", &worst)]);
    let b = sent(&fake, "prompt").remove(0);
    assert!(body_len("prompt", 0) <= limit, "{} bytes", body_len("prompt", 0));
    assert_eq!((b["prompt"].as_str().map(str::len), b.get("claude_project_dir").is_none(), b["ctl"]["action"].as_str()), (Some(plen), true, Some("rename")));
    assert!(read_log(h.path()).contains("CLAUDE_PROJECT_DIR is over 32 KiB; left out"));
    // the largest escaped field that fits its own bound reaches the daemon whole beside the same prompt, and beside an answer
    let fits = "\u{1}".repeat(5_000);
    cli(&h, "claude", "prompt", p, &[("CLAUDE_PROJECT_DIR", &fits)]);
    let b = sent(&fake, "prompt").remove(1);
    assert!(body_len("prompt", 1) <= limit && b["claude_project_dir"].as_str() == Some(fits.as_str()), "{} bytes", body_len("prompt", 1));
    let (s, alen) = fit(json!({"prompt_id": "t1", "hook_event_name": "Stop", "last_assistant_message": ""}), "last_assistant_message", "");
    cli(&h, "claude", "stop", s, &[("CLAUDE_PROJECT_DIR", &fits)]);
    let b = sent(&fake, "stop").remove(0);
    assert!(body_len("stop", 0) <= limit && b["claude_project_dir"].as_str() == Some(fits.as_str()), "{} bytes", body_len("stop", 0));
    assert_eq!(b["answer"].as_str().map(str::len), Some(alen));
    assert!(!read_log(h.path()).contains("MARK-"));
}

#[test]
fn an_overtaken_prompt_opens_nothing_even_after_the_newer_row_was_consumed_and_marked() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    lab.start(host, "S", None, t);
    // A's selection runs; then B opens, is closed by its Stop, and is consumed (its row gone, only its mark left); then A captures
    let (core, b) = (lab.core.clone(), prompt_req(&lab, host, "S", "b", "MARK-WORK-B"));
    let mut stop = lab.req(host, "stop", "S", None);
    stop.rid = rid(host, "b");
    stop.answer = Some("MARK-ANSWER-B".into());
    let fired = Arc::new(AtomicBool::new(false));
    let f = fired.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what == "capture" && !f.swap(true, SeqCst) {
            core.hook_at(host, &b, t + 2000);
            core.hook_at(host, &stop, t + 3000);
            let c = core.conn();
            c.execute("DELETE FROM turn WHERE session_id='S'", []).unwrap();
            c.execute("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('codex', 'S', ?1, ?2)", rusqlite::params![rid(host, "b"), t + 86_400_000]).unwrap();
        }
    }));
    lab.core.hook_at(host, &prompt_req(&lab, host, "S", "a", "MARK-WORK-A"), t + 1000);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert!(fired.load(SeqCst), "A's capture was reached");
    assert_eq!((lab.n("SELECT count(*) FROM turn"), lab.n("SELECT count(*) FROM turn_mark")), (0, 1), "the overtaken prompt creates no row and no mark");
    // the barrier stays with the session: a newer prompt opens, an older one is still refused, and a late Stop of the newer one applies
    lab.prompt(host, "S", Some("c"), "MARK-WORK-C", t + 5000);
    lab.stop(host, "S", Some("c"), Some("MARK-ANSWER-C"), None, t + 6000);
    assert_eq!(lab.rows(host, "S").iter().map(|r| r.answer.clone()).collect::<Vec<_>>(), [Some("MARK-ANSWER-C".to_string())]);
}

#[test]
fn a_later_stops_digest_with_the_same_text_and_other_spans_replaces_the_answer_and_an_identical_one_changes_nothing() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    lab.start(host, "S", None, t);
    lab.prompt(host, "S", Some("p1"), "MARK-PROMPT", t + 1000);
    let blk = "<membaton-data nonce=0123456789abcdef>MARK-BLOCK</membaton-data nonce=0123456789abcdef>";
    let answer = || -> (Option<String>, Option<String>, i64) {
        lab.core.conn().query_row("SELECT answer, answer_spans, version FROM turn WHERE session_id='S'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
    };
    lab.stop(host, "S", Some("p1"), Some("ab"), None, t + 2000);
    let first = answer();
    assert_eq!((first.0.as_deref(), first.1.as_deref()), (Some("ab"), Some("[[0,2]]")));
    let closed = lab.rows(host, "S")[0].clone();
    // the same text, but a removed block between its two parts: the preserved spans are not the same
    lab.stop(host, "S", Some("p1"), Some(&format!("a{blk}b")), None, t + 3000);
    let second = answer();
    assert_eq!((second.0.as_deref(), second.1.as_deref(), second.2), (Some("ab"), Some("[[0,1],[1,2]]"), first.2 + 1));
    // the same digest again changes nothing, and the first close is kept
    lab.stop(host, "S", Some("p1"), Some(&format!("a{blk}b")), None, t + 4000);
    assert_eq!(answer(), second);
    let r = lab.rows(host, "S").remove(0);
    assert_eq!((r.closed, r.close_gen), (closed.closed, closed.close_gen));
}

// ---- the exclusion judgment of a path only the turn row knows ----

/// A Codex rollout's first record: the session's own metadata, naming the session it was copied from when there is one.
fn codex_header(sid: &str, parent: Option<&str>) -> Value {
    let mut p = json!({"id": sid, "originator": "codex-tui"});
    if let Some(f) = parent {
        p["forked_from_id"] = json!(f);
    }
    json!({"type": "session_meta", "payload": p})
}

#[test]
fn a_codex_copy_of_an_excluded_session_prompted_before_its_file_exists_is_excluded_at_the_idle_check_after_a_restart_while_a_normal_one_closes() {
    let mut lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    let head = git(&lab.repo, &["rev-parse", "HEAD"]);
    exclusion::turn_off(&lab.core, "codex", "ORIG-O").unwrap();
    let (ts, tn) = (lab.dir.path().join("copy.jsonl"), lab.dir.path().join("normal.jsonl"));
    for (sid, p) in [("COPY-S", &ts), ("NORM-N", &tn)] {
        lab.start(host, sid, Some(p), t);
        lab.prompt_at(host, sid, Some("p1"), "MARK-PROMPT", Some(p), &lab.repo, t + 1000);
        assert!(!p.exists());
    }
    lab.core.conn().execute("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('codex', 'COPY-S', 'old-mark', ?1)", [t + 86_400_000]).unwrap();
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE transcript_path IS NOT NULL"), 0);
    // a restart: the offers of the paths the hooks named before their files existed are gone
    lab.reopen();
    let end = json!({"type": "event_msg", "payload": {"type": "task_complete"}});
    append(&ts, &[codex_header("COPY-S", Some("ORIG-O")), end.clone()]);
    append(&tn, &[codex_header("NORM-N", None), end]);
    // no hook of either session follows
    lab.check(t + 7 * MIN);
    let off = |sid: &str| lab.n(&format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(host, sid)));
    assert_eq!(off("COPY-S"), 1, "the copy's own first header excludes it");
    assert_eq!((lab.n("SELECT count(*) FROM turn WHERE session_id='COPY-S'"), lab.n("SELECT count(*) FROM turn_mark WHERE session_id='COPY-S'")), (0, 0), "its turns and marks are gone");
    assert_eq!(off("NORM-N"), 0);
    let r = lab.rows(host, "NORM-N").remove(0);
    assert!(r.closed.is_some(), "{r:?}");
    assert_eq!((r.stop_worktree.clone(), r.stop_branch.as_deref(), r.stop_head.as_deref()), (Some(r.worktree.clone()), Some("main"), Some(head.as_str())), "{r:?}");
}

#[test]
fn a_path_source_the_gate_refuses_is_neither_scanned_nor_closed_and_is_used_once_the_conflict_is_gone() {
    let mut lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    exclusion::turn_off(&lab.core, "codex", "ORIG-O").unwrap();
    // two sessions named the same file before it existed
    let tp = lab.dir.path().join("shared.jsonl");
    for sid in ["COPY-S", "RIVAL-T"] {
        lab.start(host, sid, Some(&tp), t);
        lab.prompt_at(host, sid, Some("p1"), "MARK-PROMPT", Some(&tp), &lab.repo, t + 1000);
    }
    lab.reopen();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let sn = seen.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| sn.lock().unwrap().push(what.to_string())));
    append(&tp, &[codex_header("COPY-S", Some("ORIG-O")), json!({"type": "event_msg", "payload": {"type": "task_complete"}})]);
    let excluded = || lab.n(&format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(host, "COPY-S")));
    let untouched = |why: &str| {
        lab.check(t + 7 * MIN);
        let r = lab.rows(host, "COPY-S");
        assert!(r.len() == 1 && r[0].closed.is_none() && r[0].stop_worktree.is_none(), "{why}: {r:?}");
        assert_eq!(excluded(), 0, "{why}: nothing was judged");
        assert!(!seen.lock().unwrap().iter().any(|w| w == "turn COPY-S" || w == "header COPY-S"), "{why}: the file was neither read nor scanned: {:?}", seen.lock().unwrap());
    };
    // a closed row another session keeps with the same path refuses the source as an open one does: who owns the file is unclear
    lab.core.conn().execute("UPDATE turn SET closed_ms=captured_ms+1, close_gen=1 WHERE session_id='RIVAL-T'", []).unwrap();
    untouched("a closed rival row");
    lab.core.conn().execute("UPDATE turn SET closed_ms=NULL, close_gen=NULL WHERE session_id='RIVAL-T'", []).unwrap();
    untouched("an open rival row");
    // the path stored by another session
    lab.core.conn().execute("DELETE FROM turn WHERE session_id='RIVAL-T'", []).unwrap();
    lab.core.conn().execute("UPDATE session SET transcript_path=?1 WHERE session_id='RIVAL-T'", [tp.to_string_lossy().into_owned()]).unwrap();
    untouched("a path another session stores");
    // no conflict left: the source is the gate's, and the copy of the excluded session is excluded with its turns and marks
    lab.core.conn().execute("UPDATE session SET transcript_path=NULL WHERE session_id='RIVAL-T'", []).unwrap();
    lab.check(t + 7 * MIN);
    assert_eq!((excluded(), lab.n("SELECT count(*) FROM turn WHERE session_id='COPY-S'")), (1, 0));
}

#[test]
fn a_live_offer_another_session_contests_refuses_the_source_for_the_stand_in_too_until_it_is_released() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    exclusion::turn_off(&lab.core, "codex", "ORIG-O").unwrap();
    let tp = lab.dir.path().join("contested.jsonl");
    lab.start(host, "COPY-S", Some(&tp), t);
    lab.prompt_at(host, "COPY-S", Some("p1"), "MARK-PROMPT", Some(&tp), &lab.repo, t + 1000);
    // another session offers the same file that does not exist yet (a start only: no turn, no stored path), and nothing restarts
    lab.start(host, "RIVAL-T", Some(&tp), t + 1500);
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let sn = seen.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| sn.lock().unwrap().push(what.to_string())));
    append(&tp, &[codex_header("COPY-S", Some("ORIG-O")), json!({"type": "event_msg", "payload": {"type": "task_complete"}})]);
    let excluded = || lab.n(&format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(host, "COPY-S")));
    lab.check(t + 7 * MIN);
    let r = lab.rows(host, "COPY-S");
    assert!(r.len() == 1 && r[0].closed.is_none() && r[0].stop_worktree.is_none(), "{r:?}");
    assert_eq!(excluded(), 0);
    assert!(!seen.lock().unwrap().iter().any(|w| w == "turn COPY-S" || w == "header COPY-S"), "the file was neither read nor scanned: {:?}", seen.lock().unwrap());
    // the other session's offer is released by a later registration of its own: the gate binds the file and judges its first header
    lab.stop(host, "RIVAL-T", None, None, None, t + 2000);
    lab.check(t + 7 * MIN);
    assert_eq!((excluded(), lab.n("SELECT count(*) FROM turn WHERE session_id='COPY-S'")), (1, 0));
}

#[test]
fn a_live_offer_of_another_path_than_the_rows_anchor_is_the_one_the_gate_judges_and_the_row_is_not_scanned_on_its_own() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    exclusion::turn_off(&lab.core, "codex", "ORIG-O").unwrap();
    let (p1, p2) = (lab.dir.path().join("first.jsonl"), lab.dir.path().join("second.jsonl"));
    lab.start(host, "COPY-S", Some(&p1), t);
    lab.prompt_at(host, "COPY-S", Some("p1"), "MARK-PROMPT", Some(&p1), &lab.repo, t + 1000);
    // the latest registration of the session offers another absent file
    let mut later = lab.req(host, "session-start", "COPY-S", Some(&p2));
    later.source = Some("compact".into());
    lab.core.hook_at(host, &later, t + 2000);
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let sn = seen.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| sn.lock().unwrap().push(what.to_string())));
    let end = json!({"type": "event_msg", "payload": {"type": "task_complete"}});
    append(&p1, &[codex_header("COPY-S", Some("ORIG-O")), end]);
    let excluded = || lab.n(&format!("SELECT count(*) FROM meta WHERE k='exclude_session_{}'", exclusion::digest(host, "COPY-S")));
    // the gate's file does not exist yet: nothing of the row's own file is read, scanned or closed
    lab.check(t + 7 * MIN);
    let r = lab.rows(host, "COPY-S");
    assert!(r.len() == 1 && r[0].closed.is_none() && r[0].stop_worktree.is_none(), "{r:?}");
    assert!(!seen.lock().unwrap().iter().any(|w| w == "turn COPY-S"), "{:?}", seen.lock().unwrap());
    assert_eq!(excluded(), 0);
    // the gate's file appears and says the session is a copy of an excluded one
    append(&p2, &[codex_header("COPY-S", Some("ORIG-O"))]);
    lab.check(t + 7 * MIN);
    assert!(seen.lock().unwrap().iter().any(|w| w == "header COPY-S"));
    assert_eq!((excluded(), lab.n("SELECT count(*) FROM turn WHERE session_id='COPY-S'")), (1, 0));
}
