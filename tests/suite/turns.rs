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
use membaton::{evidence, exclusion, git as mgit, hookcli, policy, settings};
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

    /// A main prompt: its identity (when the host gave one) and its raw text (a first line that was a control is ordinary text now).
    fn prompt(&self, host: Host, sid: &str, id: Option<&str>, text: &str, w: i64) -> HookResponse {
        self.prompt_at(host, sid, id, text, None, &self.repo, w)
    }

    #[allow(clippy::too_many_arguments)]
    fn prompt_at(&self, host: Host, sid: &str, id: Option<&str>, text: &str, tp: Option<&Path>, cwd: &Path, w: i64) -> HookResponse {
        let mut r = self.req(host, "prompt", sid, tp);
        r.cwd = cwd.to_string_lossy().into_owned();
        r.rid = id.and_then(|i| rid(host, i));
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
                "SELECT turn, rid, prompt, answer, closed_ms, version, quiet, captured_ms, worktree_id, close_gen,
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
                worktree: r.get(8)?,
                close_gen: r.get(9)?,
                stop_worktree: r.get(10)?,
                stop_branch: r.get(11)?,
                stop_head: r.get(12)?,
                anchor: r.get(13)?,
                spans: r.get(14)?,
            })
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn n(&self, sql: &str) -> i64 {
        self.core.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The clock rule's high water is forgotten, so that a case which starts its times over is stamped with them.
    fn times_over(&self) {
        self.core.conn().execute("DELETE FROM meta WHERE k='high_water_ms'", []).unwrap();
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
        lab.times_over();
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
fn a_former_control_or_analysis_line_is_ordinary_prompt_text_with_its_answer_kept_and_no_selection_is_made() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    lab.start(host, "S", None, t);
    lab.prompt(host, "S", Some("p0"), "MARK-PROMPT-0", t + 500);
    // task controls and the analysis request are retired (0028 spec 5): each of these used to switch the task, or to keep neither prompt nor
    // answer; now the whole text is the prompt, its answer is kept and a prompt still closes the turn before it
    let cases = [("a1", "analyze previous session"), ("c1", "new task"), ("w1", "new task\nMARK-WORK implement it"), ("f1", "continue T999\nMARK-WORK-2")];
    for (i, (id, text)) in cases.iter().enumerate() {
        let w = t + 1000 + i as i64 * 2000;
        lab.prompt(host, "S", Some(id), text, w);
        lab.stop(host, "S", Some(id), Some(&format!("MARK-ANSWER-{id}")), None, w + 1000);
    }
    let rows = lab.rows(host, "S");
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert_eq!(rows[0].closed, Some(t + 1000), "the earlier turn is closed by the next prompt as ever: {rows:?}");
    for (i, (id, text)) in cases.iter().enumerate() {
        let r = &rows[i + 1];
        let want = (Some(text.to_string()), Some(format!("MARK-ANSWER-{id}")), 0, Some(format!("[[0,{}]]", text.len())));
        assert_eq!((r.prompt.clone(), r.answer.clone(), r.quiet, r.spans.clone()), want, "{id}: {rows:?}");
    }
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

/// 0065 spec 1: what the host set beside the user's words goes before the text is stored; what may be the user's own stays.
#[test]
fn text_of_the_host_beside_the_users_words_is_not_stored() {
    use Host::{Claude, Codex};
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        lab.start(host, "S", None, t);
    }
    let ide = |rest: &str| format!("# Context from my IDE setup:\n\n## Open tabs:\n- a.rs: src/a.rs\n\n## Active selection of the file:\nMARK-HOST\n{rest}");
    let wake = "<teammate-message from=\"b\">\nMARK-HOST\n</teammate-message>";
    let block = "<membaton-data nonce=0123456789abcdef>\nMARK-HOST\n</membaton-data nonce=0123456789abcdef>";
    let paste = |id: &str, body: &str| format!("<pasted_content id=\"{id}\">\n{body}\n</pasted_content id=\"{id}\">");
    let both = |p: String, want: &str| HOSTS.map(|h| (h, p.clone(), Some(want.to_string())));
    let kept = |p: &str| both(p.to_string(), p);
    let mut cases = vec![
        // Codex's context, with both forms of the heading line, and one without a request
        (Codex, ide("## My request for Codex:\nfix the parser"), Some("fix the parser".to_string())),
        (Codex, ide("## My request for Codex: fix the parser\nnow"), Some("fix the parser\nnow".into())),
        (Codex, ide("## My request for Codex:\r\nfix the parser\r\n"), Some("fix the parser".into())),
        (Codex, ide("## My request for Codex:\nkeep this\n## My request for Codex:\nand this"), Some("keep this\n## My request for Codex:\nand this".into())),
        (Codex, ide("## My request for Codex:\n"), None),
        (Codex, ide("no heading of a request"), Some(ide("no heading of a request"))),
        (Codex, format!(" \n{}", ide("## My request for Codex:\nfix the parser")), Some("fix the parser".into())),
        (Codex, ide("a note on `## My request for Codex:` in a file"), Some(ide("a note on `## My request for Codex:` in a file"))),
        // it is Codex's alone
        (Claude, ide("## My request for Codex:\nfix the parser"), Some(ide("## My request for Codex:\nfix the parser"))),
        // an envelope alone leaves nothing
        (Claude, wake.to_string(), None),
        (Codex, wake.to_string(), None),
    ];
    // a prompt that only speaks of the heading
    cases.extend(kept("the parser drops text before `## My request for Codex:` headings"));
    cases.extend(kept("look:\n## My request for Codex:\nwhat is that?"));
    // envelopes on lines of their own, one or more of a name, also with CRLF and blanks beside them
    cases.extend(both(format!("fix it\n{wake}\nthen test"), "fix it\n\nthen test"));
    cases.extend(both(format!("fix it\n{wake}\n{wake}\nthen test"), "fix it\n\n\nthen test"));
    cases.extend(both(format!("fix it\r\n  {}  \r\nthen test", wake.replace('\n', "\r\n")), "fix it\n    \nthen test"));
    cases.extend(both("fix it\n<ide_selection>MARK-HOST</ide_selection>".into(), "fix it"));
    // one that holds a data block, and one that holds a paste
    cases.extend(both(format!("fix it\n<agent-message>\n{block}\nMARK-HOST\n</agent-message>\nend"), "fix it\n\nend"));
    cases.extend(both(format!("fix it\n<agent-message>\n{}\n</agent-message>\nend", paste("aa", "MARK-HOST")), "fix it\n\nend"));
    // inline, open, closed only, nested, repeated in one another: typed text
    cases.extend(kept("what does <system-note>x</system-note> do?"));
    cases.extend(kept("see\n<system-note> is never closed"));
    cases.extend(kept("see\n</system-note>\nalone"));
    cases.extend(kept("see\n<system-note>\n<system-note>\nx\n</system-note>\n</system-note>"));
    cases.extend(kept("see\n<system-note>\nx\n</system-note> is a tag"));
    cases.extend(kept("see\n<system-notes>\nx\n</system-notes>"));
    cases.extend(kept("see\n<system-note/>\nx\n</system-note>"));
    // a tag that does not end on its line is none: the `>` of the next line is the user's
    cases.extend(kept("review this example\n<system-note\nkeep at least > 2 copies\n</system-note>\nthen check the result"));
    cases.extend(kept("see\n<system-note>\nkeep 2 copies\n</system-note\n>"));
    // nor one that another tag begins in
    cases.extend(kept("review this example\n<system-note <label>\nkeep at least two copies\n</system-note>\nthen check the result"));
    cases.extend(kept("see\n<system-note>\nkeep 2 copies\n</system-note <b>"));
    // a tag in a data block or in an envelope of another name is none of the prompt's; envelopes of two names that cross stay, both
    let lone = "<membaton-data nonce=0123456789abcdef>\n<agent-message>\n</membaton-data nonce=0123456789abcdef>";
    let real = "<agent-message>\nMARK-HOST\n</agent-message>";
    cases.extend(both(format!("fix it\n{lone}\n{real}\nend"), "fix it\n\n\nend"));
    cases.extend(both(format!("fix it\n<system-note>\n<agent-message>\n</system-note>\nand\n{real}\nend"), "fix it\n\nand\n\nend"));
    cases.extend(kept("go\n<system-note>\n<agent-message>\n</system-note>\nfix the parser\n<system-note>\n</agent-message>\n</system-note>\nend"));
    // plain words, and what holds words of the user
    cases.extend(kept("this feed:\n<channel>\n<title>news</title>\n</channel>"));
    cases.extend(kept("from my phone:\n<channel source=\"chat\">\nship it\n</channel>"));
    cases.extend(kept("run\n<command-args>\nthe export\n</command-args>"));
    cases.extend(kept("yes\n<send_user_message_question_reply>\nthe blue one\n</send_user_message_question_reply>"));
    // nothing goes inside a paste, or over its edge, a data block in it or not
    let note = "<system-note>\nx\n</system-note>";
    cases.extend(kept(&format!("why?\n{}", paste("aa", note))));
    cases.extend(kept(&format!("why?\n{}\ny\n</system-note>", paste("aa", "<system-note>\nx"))));
    cases.extend(both(format!("why?\n{}", paste("aa", &format!("a\n{block}\n{note}"))), &format!("why?\n{}", paste("aa", &format!("a\n\n{note}")))));
    for (i, (host, prompt, want)) in cases.into_iter().enumerate() {
        let id = format!("p{i}");
        lab.prompt(host, "S", Some(&id), &prompt, t + 1000 * (i as i64 + 1));
        let row = lab.rows(host, "S").into_iter().find(|r| r.rid == rid(host, &id)).unwrap();
        assert_eq!(row.prompt, want, "{host:?} {prompt}");
    }
}

/// Every tag looks at its own surroundings alone, so a prompt of the largest size takes no time that grows with the number of tags.
#[test]
fn a_prompt_of_many_tags_and_pastes_is_read_in_one_pass() {
    let n = 1 << 20;
    let note = "<system-note>\nx\n</system-note>\n";
    let pastes = |k: usize| (0..k).map(|i| format!("<pasted_content id=\"{i}\">\nx\n</pasted_content id=\"{i}\">\n")).collect::<String>();
    let texts = [note.repeat(n / note.len()), "<system-note".repeat(n / 12) + ">", format!("{}</system-note>", "<system-note>\n".repeat(n / 14)), pastes(16_000), "<pasted_content id=\"a\">".repeat(n / 23) + "</"];
    let started = std::time::Instant::now();
    for (i, text) in texts.iter().enumerate() {
        let kept: usize = evidence::own_ranges(Host::Claude, text).iter().map(|r| r.1 - r.0).sum();
        assert_eq!(kept, if i == 0 { text.len() / note.len() } else { text.len() }, "{i}: only its line breaks are left of the first");
    }
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}

/// 0065 spec 1: the host's text goes before the cut, so it cannot push the user's words out, and it splits the preserved spans. An answer
/// and a row of the question tool are stored as they come.
#[test]
fn a_long_selection_takes_no_room_and_an_answer_keeps_its_tags() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    lab.start(Host::Codex, "S", None, t);
    let words = format!("MARK-FIRST {} MARK-LAST", "word ".repeat(300));
    let prompt = format!("# Context from my IDE setup:\n{}\n## My request for Codex:\n{words}", "selected ".repeat(2000));
    lab.prompt(Host::Codex, "S", Some("p1"), &prompt, t + 1000);
    let r = lab.rows(Host::Codex, "S").remove(0);
    assert_eq!((r.prompt.as_deref(), r.spans), (Some(words.as_str()), Some(format!("[[0,{}]]", words.len()))));
    let answer = "done\n<system-note>\nx\n</system-note>";
    lab.stop(Host::Codex, "S", Some("p1"), Some(answer), None, t + 2000);
    assert_eq!(lab.rows(Host::Codex, "S").remove(0).answer.as_deref(), Some(answer));
    lab.prompt(Host::Codex, "S", Some("p2"), "one\n<system-note>\nx\n</system-note>\ntwo", t + 3000);
    let r = lab.rows(Host::Codex, "S").remove(1);
    assert_eq!((r.prompt.as_deref(), r.spans.as_deref()), (Some("one\n\ntwo"), Some("[[0,4],[4,8]]")));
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

/// A main prompt's request as the hook process builds it, to be handled later or elsewhere.
fn prompt_req(lab: &Lab, host: Host, sid: &str, id: &str, text: &str) -> HookRequest {
    let mut r = lab.req(host, "prompt", sid, None);
    r.rid = rid(host, id);
    r.prompt = Some(text.into());
    r
}

#[test]
fn overlapping_prompts_one_captured_after_a_newer_prompts_row_opens_nothing_and_closes_nothing() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    lab.start(host, "S", None, t);
    // A's answer is served, then B's whole hook (answer and capture), then A's capture
    let (core, b) = (lab.core.clone(), prompt_req(&lab, host, "S", "b", "MARK-WORK-B"));
    let fired = Arc::new(AtomicBool::new(false));
    let f = fired.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what == "capture" && !f.swap(true, SeqCst) {
            core.hook_at(host, &b, t + 2000);
        }
    }));
    lab.core.hook_at(host, &prompt_req(&lab, host, "S", "a", "MARK-WORK-A"), t + 1000);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert!(fired.load(SeqCst), "A's capture was reached");
    let rows = lab.rows(host, "S");
    assert_eq!(rows.len(), 1, "the older prompt opens no row after the newer one's: {rows:?}");
    assert_eq!((rows[0].rid.clone(), rows[0].closed, rows[0].captured), (rid(host, "b"), None, t + 2000), "{rows:?}");
    assert_eq!(rows[0].prompt.as_deref(), Some("MARK-WORK-B"), "B's own text");
    // its identity is no mark either: the host's retry of it would be a new prompt, and a late Stop of it matches nothing
    assert_eq!(lab.n("SELECT count(*) FROM turn_mark"), 0);
    lab.stop(host, "S", Some("a"), Some("MARK-ANSWER-A"), None, t + 3000);
    assert_eq!(lab.rows(host, "S"), rows, "a Stop of the dropped prompt changes nothing");
}

#[test]
fn overlapping_prompts_each_row_keeps_its_own_hooks_text_and_is_closed_by_the_newer_one() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    lab.start(host, "S", None, t);
    // the task selection each row used to take from its own hook is retired: what stays is that two hooks overlapping before their captures each open
    // their own row with their own text, and the newer one closes the older at its own capture time
    let (a, b) = (prompt_req(&lab, host, "S", "a", "MARK-WORK-A"), prompt_req(&lab, host, "S", "b", "MARK-WORK-B"));
    // A is served and waits before its capture; B is then served and waits before its capture; A captures; B captures
    let step = Arc::new((Mutex::new(0u8), Condvar::new()));
    let st = step.clone();
    let wait_for = |st: &(Mutex<u8>, Condvar), n: u8| drop(st.1.wait_while(st.0.lock().unwrap(), |s| *s < n).unwrap());
    let set = |st: &(Mutex<u8>, Condvar), n: u8| {
        *st.0.lock().unwrap() = n;
        st.1.notify_all();
    };
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what != "capture" {
            return;
        }
        if std::thread::current().name() == Some("A") {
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
    let rows = lab.rows(host, "S");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[0].rid.clone(), rows[0].prompt.as_deref()), (rid(host, "a"), Some("MARK-WORK-A")), "{rows:?}");
    assert_eq!((rows[1].rid.clone(), rows[1].prompt.as_deref()), (rid(host, "b"), Some("MARK-WORK-B")), "{rows:?}");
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
fn a_former_control_line_before_work_is_stored_whole_with_its_answer() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Codex;
    lab.start(host, "S", None, t);
    let one = |id: &str, text: &str, w: i64| -> Turn {
        lab.prompt(host, "S", Some(id), text, w);
        lab.stop(host, "S", Some(id), Some("MARK-ANSWER"), None, w + 100);
        lab.rows(host, "S").into_iter().find(|r| r.rid == rid(host, id)).unwrap()
    };
    // the control line is no longer removed: it is part of the text and of its one preserved span
    let text = "new task\nMARK-WORK implement it";
    let r = one("w1", text, t + 1000);
    assert_eq!((r.prompt.as_deref(), r.spans, r.answer.as_deref(), r.quiet), (Some(text), Some(format!("[[0,{}]]", text.len())), Some("MARK-ANSWER"), 0));
    // an analysis request keeps its prompt and answer like any other
    let r = one("w2", "analyze previous session\r\n\r\nMARK-WORK-2", t + 2000);
    assert_eq!((r.prompt.as_deref(), r.answer.as_deref(), r.quiet), (Some("analyze previous session\n\nMARK-WORK-2"), Some("MARK-ANSWER"), 0), "line ends are stored as LF; an analysis keeps its prompt and answer");
    let r = one("w5", "작업 목록\r\n\r\nMARK-WORK-5", t + 2500);
    assert_eq!((r.prompt.as_deref(), r.answer.as_deref(), r.quiet), (Some("작업 목록\n\nMARK-WORK-5"), Some("MARK-ANSWER"), 0));
    // the surrounding blanks are still trimmed
    let r = one("w3", "resume task T1\r\n\r\n  MARK-WORK-3  ", t + 3000);
    assert_eq!(r.prompt.as_deref(), Some("resume task T1\n\n  MARK-WORK-3"));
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
    // a former control line (retired, so plain text) on the prompt's first line, then a prompt just below the standard-input limit
    let (p, plen) = fit(json!({"prompt_id": "t1", "prompt": ""}), "prompt", &format!("rename task T1 \"{}\"\n", "가".repeat(120)));
    cli(&h, "claude", "prompt", p.clone(), &[("CLAUDE_PROJECT_DIR", &worst)]);
    let b = sent(&fake, "prompt").remove(0);
    assert!(body_len("prompt", 0) <= limit, "{} bytes", body_len("prompt", 0));
    assert_eq!((b["prompt"].as_str().map(str::len), b.get("claude_project_dir").is_none(), b.get("ctl").is_none()), (Some(plen), true, true), "the hook process sends no control any more");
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
    // A is served; then B opens, is closed by its Stop, and is consumed (its row gone, only its mark left); then A captures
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

// ---- 0038: messages typed while the agent works ----

impl Lab {
    /// Each held row as (prompt, answer), oldest first.
    fn said(&self, host: Host, sid: &str) -> Vec<(Option<String>, Option<String>)> {
        self.rows(host, sid).into_iter().map(|r| (r.prompt, r.answer)).collect()
    }

    /// What a summary leaves of a consumed (dropped, cleared) turn: no row, the identity as a mark.
    fn consume(&self, host: Host, sid: &str, turn: i64) {
        let c = self.core.conn();
        c.execute(
            "INSERT OR REPLACE INTO turn_mark(host, session_id, rid, expires_ms) SELECT host, session_id, rid, ?4 FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3",
            rusqlite::params![host.as_str(), sid, turn, self.t + 86_400_000],
        )
        .unwrap();
        c.execute("DELETE FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3", rusqlite::params![host.as_str(), sid, turn]).unwrap();
    }
}

fn said(pairs: &[(&str, Option<&str>)]) -> Vec<(Option<String>, Option<String>)> {
    pairs.iter().map(|&(p, a)| (Some(p.to_string()), a.map(str::to_string))).collect()
}

/// A started session with one running turn (identity p1) and a second message typed in it.
fn two_messages(lab: &Lab, host: Host, sid: &str) {
    lab.start(host, sid, None, lab.t);
    lab.prompt(host, sid, Some("p1"), "MARK-M1", lab.t + 1000);
    lab.prompt(host, sid, Some("p1"), "MARK-M2", lab.t + 2000);
    assert_eq!(lab.rows(host, sid).len(), 2, "{host:?}: the further message has its own row");
}

#[test]
fn the_messages_of_one_turn_are_rows_in_order_and_the_answer_stands_on_the_newest() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        lab.times_over();
        two_messages(&lab, host, "S");
        let rows = lab.rows(host, "S");
        assert_eq!((rows[0].closed, rows[1].closed), (Some(t + 2000), None), "{host:?}");
        assert!(rows.iter().all(|r| r.rid == rid(host, "p1")), "{host:?}: the identity stays as it is");
        lab.prompt(host, "S", Some("p1"), "MARK-M3", t + 3000);
        lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER"), None, t + 4000);
        assert_eq!(lab.said(host, "S"), said(&[("MARK-M1", None), ("MARK-M2", None), ("MARK-M3", Some("MARK-ANSWER"))]), "{host:?}");
        let rows = lab.rows(host, "S");
        assert_eq!(rows.iter().map(|r| r.closed).collect::<Vec<_>>(), [Some(t + 2000), Some(t + 3000), Some(t + 4000)], "{host:?}");
        assert!(rows.windows(2).all(|w| w[0].turn < w[1].turn && w[0].captured < w[1].captured), "{host:?}");
    }
}

#[test]
fn the_same_message_again_and_the_same_text_twice_add_nothing_and_another_turn_has_its_own_row() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), "MARK-M1", t + 1000);
        let one = lab.rows(host, "S");
        lab.prompt(host, "S", Some("p1"), "MARK-M1", t + 2000);
        assert_eq!(lab.rows(host, "S"), one, "{host:?}: the same text twice in one turn is one row");
        lab.prompt(host, "S", Some("p2"), "MARK-M1", t + 3000);
        assert_eq!(lab.rows(host, "S").len(), 2, "{host:?}: the same text in another turn is its own row");
        // every row of p1 consumed, dropped or cleared: a mark alone cannot tell a further message
        lab.consume(host, "S", one[0].turn);
        let rest = lab.rows(host, "S");
        for text in ["MARK-M1", "MARK-OTHER"] {
            lab.prompt(host, "S", Some("p1"), text, t + 4000);
            assert_eq!(lab.rows(host, "S"), rest, "{host:?}");
        }
    }
}

#[test]
fn a_message_of_a_turn_that_has_several_rows_is_not_captured_twice() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        two_messages(&lab, host, "S");
        let two = lab.rows(host, "S");
        for text in ["MARK-M1", "MARK-M2"] {
            lab.prompt(host, "S", Some("p1"), text, t + 3000);
            assert_eq!(lab.rows(host, "S"), two, "{host:?}: {text} again");
        }
        lab.consume(host, "S", two[0].turn);
        lab.consume(host, "S", two[1].turn);
        lab.prompt(host, "S", Some("p1"), "MARK-M2", t + 4000);
        assert!(lab.rows(host, "S").is_empty(), "{host:?}: all consumed");
    }
}

#[test]
fn a_further_message_has_its_own_row_while_an_earlier_one_is_consumed_and_a_later_one_is_held() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        two_messages(&lab, host, "S");
        lab.consume(host, "S", lab.rows(host, "S")[0].turn);
        lab.prompt(host, "S", Some("p1"), "MARK-M3", t + 3000);
        assert_eq!(lab.said(host, "S"), said(&[("MARK-M2", None), ("MARK-M3", None)]), "{host:?}");
    }
}

#[test]
fn a_host_record_inside_a_running_turn_does_nothing_and_leaves_the_row_open() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let block = "<membaton-data nonce=0123456789abcdef>MARK-BLOCK</membaton-data nonce=0123456789abcdef>";
    for host in HOSTS {
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), "MARK-M1", t + 1000);
        let one = lab.rows(host, "S");
        lab.prompt(host, "S", Some("p1"), "<local-command-stdout>MARK-OUT</local-command-stdout>", t + 2000);
        lab.prompt(host, "S", Some("p1"), block, t + 3000);
        assert_eq!(lab.rows(host, "S"), one, "{host:?}");
        assert_eq!(one[0].closed, None);
    }
}

#[test]
fn a_typed_message_in_a_turn_a_host_record_started_has_its_own_row() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), "<local-command-stdout>MARK-OUT</local-command-stdout>", t + 1000);
        assert_eq!(lab.said(host, "S"), [(None, None)], "{host:?}: a row without content, as before");
        lab.prompt(host, "S", Some("p1"), "MARK-TYPED", t + 2000);
        lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER"), None, t + 3000);
        assert_eq!(lab.said(host, "S"), [(None, None), (Some("MARK-TYPED".into()), Some("MARK-ANSWER".into()))], "{host:?}");
    }
}

#[test]
fn an_overtaken_further_message_neither_opens_nor_closes() {
    for host in HOSTS {
        let lab = Lab::new(json!({"backends": ["anthropic"]}));
        let t = lab.t;
        lab.start(host, "S", None, t);
        lab.prompt(host, "S", Some("p1"), "MARK-M1", t + 1000);
        let (core, b) = (lab.core.clone(), prompt_req(&lab, host, "S", "b", "MARK-B"));
        let fired = Arc::new(AtomicBool::new(false));
        let f = fired.clone();
        lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
            if what == "capture" && !f.swap(true, SeqCst) {
                core.hook_at(host, &b, t + 3000);
            }
        }));
        lab.core.hook_at(host, &prompt_req(&lab, host, "S", "p1", "MARK-M2"), t + 2000);
        lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
        assert!(fired.load(SeqCst));
        assert_eq!(lab.said(host, "S"), said(&[("MARK-M1", None), ("MARK-B", None)]), "{host:?}");
        assert_eq!(lab.rows(host, "S")[1].closed, None, "{host:?}");
    }
}

#[test]
fn a_further_message_is_dropped_by_memory_off_an_exclusion_and_the_pause() {
    for host in HOSTS {
        let lab = Lab::new(json!({"backends": ["anthropic"]}));
        let t = lab.t;
        for sid in ["OFF", "X", "P"] {
            lab.start(host, sid, None, t);
            lab.prompt(host, sid, Some("p1"), "MARK-M1", t + 1000);
        }
        // memory off by the further message: the session's rows go and none is added
        let mut r = prompt_req(&lab, host, "OFF", "p1", "MARK-M2");
        r.off = true;
        lab.core.hook_at(host, &r, t + 2000);
        assert!(lab.rows(host, "OFF").is_empty(), "{host:?}");
        exclusion::turn_off(&lab.core, host.as_str(), "X").unwrap();
        lab.prompt(host, "X", Some("p1"), "MARK-M2", t + 3000);
        assert!(lab.rows(host, "X").is_empty(), "{host:?}");
        let held = lab.rows(host, "P");
        lab.set(json!({"backends": []}));
        lab.prompt(host, "P", Some("p1"), "MARK-M2", t + 4000);
        assert_eq!(lab.rows(host, "P"), held, "{host:?}: the pause captures nothing");
    }
}

#[test]
fn a_closing_event_closes_the_newest_message_only_and_once() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    for host in HOSTS {
        // StopFailure and Interrupt carry no answer, a Stop does
        for (sid, answer) in [("F", None), ("S", Some("MARK-ANSWER"))] {
            lab.times_over();
            two_messages(&lab, host, sid);
            let first = lab.rows(host, sid).remove(0);
            lab.stop(host, sid, Some("p1"), answer, None, t + 5000);
            let rows = lab.rows(host, sid);
            assert_eq!(rows[0], first, "{host:?} {sid}: the earlier message is closed already and keeps no answer");
            assert_eq!((rows[1].closed, rows[1].answer.as_deref()), (Some(t + 5000), answer), "{host:?} {sid}");
            lab.stop(host, sid, Some("p1"), answer, None, t + 6000);
            assert_eq!(lab.rows(host, sid), rows, "{host:?} {sid}: once");
        }
        // the running turn goes on and answers again: the newest message's answer is replaced, the one before gets none of it
        lab.stop(host, "S", Some("p1"), Some("MARK-AGAIN"), None, t + 7000);
        assert_eq!(lab.said(host, "S"), said(&[("MARK-M1", None), ("MARK-M2", Some("MARK-AGAIN"))]), "{host:?}");
    }
}

#[test]
fn a_further_message_without_a_closing_event_is_closed_by_the_turn_end_check_from_its_own_anchor() {
    for host in HOSTS {
        let lab = Lab::new(json!({"backends": ["anthropic"]}));
        let (t, tp) = (lab.t, lab.dir.path().join("a.jsonl"));
        let (head, work, end) = if host == Host::Claude {
            (cu("MARK-M1"), ca("MARK-WORK"), cend())
        } else {
            let msg = |k: &str| json!({"type": "event_msg", "payload": {"type": k}});
            (codex_header("S", None), msg("item_completed"), msg("task_complete"))
        };
        append(&tp, std::slice::from_ref(&head));
        lab.start(host, "S", Some(&tp), t);
        lab.prompt_at(host, "S", Some("p1"), "MARK-M1", Some(&tp), &lab.repo, t + 1000);
        append(&tp, &[work]);
        let at_second = len(&tp);
        lab.prompt_at(host, "S", Some("p1"), "MARK-M2", Some(&tp), &lab.repo, t + 2000);
        assert_eq!(lab.rows(host, "S").get(1).and_then(|r| r.anchor), Some(at_second), "{host:?}");
        append(&tp, &[end]);
        lab.check(t + 9 * MIN);
        let r = lab.rows(host, "S").remove(1);
        assert!(r.closed.is_some() && r.answer.is_none(), "{host:?}: {r:?}");
    }
}

// Claude runs a turn of its own for a message it takes up after an answer, under an identity no prompt hook announced.

#[test]
fn a_late_message_and_the_one_before_it_each_get_their_own_answer() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    two_messages(&lab, host, "S");
    lab.stop(host, "S", Some("p1"), Some("MARK-A1"), None, t + 3000);
    summarizer::turn::attribute(&lab.core).unwrap();
    let before = lab.rows(host, "S");
    lab.stop(host, "S", Some("late"), Some("MARK-A2"), None, t + 4000);
    assert_eq!(lab.said(host, "S"), said(&[("MARK-M1", Some("MARK-A1")), ("MARK-M2", Some("MARK-A2"))]));
    let after = lab.rows(host, "S");
    for (was, is) in before.iter().zip(&after) {
        assert_eq!((is.rid.clone(), is.closed, is.close_gen, is.stop_branch.clone()), (was.rid.clone(), was.closed, was.close_gen, was.stop_branch.clone()));
        assert_eq!(is.version, was.version + 1, "a changed answer of a closed row raises its version");
    }
    // the same Stop again changes nothing
    lab.stop(host, "S", Some("late"), Some("MARK-A2"), None, t + 5000);
    assert_eq!(lab.rows(host, "S"), after);
    // a changed second answer replaces only its own
    lab.stop(host, "S", Some("late"), Some("MARK-A2-NEW"), None, t + 6000);
    assert_eq!(lab.said(host, "S"), said(&[("MARK-M1", Some("MARK-A1")), ("MARK-M2", Some("MARK-A2-NEW"))]));
    assert_eq!(lab.rows(host, "S")[0], after[0]);
}

#[test]
fn a_late_answer_closes_the_open_further_message_when_the_first_stop_came_before_its_prompt() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    lab.start(host, "S", None, t);
    lab.prompt(host, "S", Some("p1"), "MARK-M1", t + 1000);
    lab.stop(host, "S", Some("p1"), Some("MARK-A1"), None, t + 2000);
    lab.prompt(host, "S", Some("p1"), "MARK-M2", t + 3000);
    let open = lab.rows(host, "S");
    assert_eq!(open.len(), 2);
    lab.stop(host, "S", Some("late"), Some("MARK-A2"), None, t + 4000);
    assert_eq!(lab.said(host, "S"), said(&[("MARK-M1", Some("MARK-A1")), ("MARK-M2", Some("MARK-A2"))]));
    let rows = lab.rows(host, "S");
    assert_eq!(rows[0], open[0]);
    assert_eq!((rows[1].closed, rows[1].close_gen, rows[1].version), (Some(t + 4000), Some(lab.hook_seq(host, "S")), open[1].version + 1));
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE session_id='S' AND pending_ms IS NOT NULL"), 1);
}

#[test]
fn a_late_answer_after_rows_were_consumed() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    // the previous row consumed: the answer it would take is replaced
    two_messages(&lab, host, "S");
    lab.stop(host, "S", Some("p1"), Some("MARK-A1"), None, t + 3000);
    lab.consume(host, "S", lab.rows(host, "S")[0].turn);
    lab.stop(host, "S", Some("late"), Some("MARK-A2"), None, t + 4000);
    assert_eq!(lab.said(host, "S"), said(&[("MARK-M2", Some("MARK-A2"))]));
    // a message of another turn never takes it
    lab.start(host, "O", None, t);
    for (id, text, at) in [("p0", "MARK-M0", 500), ("p1", "MARK-M1", 1000), ("p1", "MARK-M2", 2000)] {
        lab.prompt(host, "O", Some(id), text, t + at);
    }
    lab.stop(host, "O", Some("p1"), Some("MARK-A1"), None, t + 3000);
    lab.consume(host, "O", lab.rows(host, "O")[1].turn);
    lab.stop(host, "O", Some("late"), Some("MARK-A2"), None, t + 4000);
    assert_eq!(lab.said(host, "O"), said(&[("MARK-M0", None), ("MARK-M2", Some("MARK-A2"))]));
    // both consumed: nothing, and no row appears
    two_messages(&lab, host, "B");
    for turn in lab.rows(host, "B").iter().map(|r| r.turn) {
        lab.consume(host, "B", turn);
    }
    lab.stop(host, "B", Some("late"), Some("MARK-A2"), None, t + 5000);
    assert!(lab.rows(host, "B").is_empty());
}

#[test]
fn of_several_messages_waiting_on_one_answer_the_late_answers_stand_as_the_contract_says() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    for sid in ["TOGETHER", "ONE-BY-ONE"] {
        two_messages(&lab, host, sid);
        lab.prompt(host, sid, Some("p1"), "MARK-M3", t + 3000);
        lab.stop(host, sid, Some("p1"), Some("MARK-A1"), None, t + 4000);
    }
    lab.stop(host, "TOGETHER", Some("late"), Some("MARK-A23"), None, t + 5000);
    assert_eq!(lab.said(host, "TOGETHER"), said(&[("MARK-M1", None), ("MARK-M2", Some("MARK-A1")), ("MARK-M3", Some("MARK-A23"))]));
    lab.stop(host, "ONE-BY-ONE", Some("late-2"), Some("MARK-A2"), None, t + 5000);
    lab.stop(host, "ONE-BY-ONE", Some("late-3"), Some("MARK-A3"), None, t + 6000);
    assert_eq!(lab.said(host, "ONE-BY-ONE"), said(&[("MARK-M1", None), ("MARK-M2", Some("MARK-A1")), ("MARK-M3", Some("MARK-A3"))]));
}

#[test]
fn a_message_typed_in_a_turn_no_hook_announced_gets_a_row_and_the_answer_before_stays_one_late() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    two_messages(&lab, host, "S");
    lab.stop(host, "S", Some("p1"), Some("MARK-A1"), None, t + 3000);
    // typed during the late turn, so it carries that turn's identity
    lab.prompt(host, "S", Some("late"), "MARK-M3", t + 4000);
    lab.stop(host, "S", Some("late"), Some("MARK-A2"), None, t + 5000);
    let stands = said(&[("MARK-M1", None), ("MARK-M2", Some("MARK-A1")), ("MARK-M3", Some("MARK-A2"))]);
    assert_eq!(lab.said(host, "S"), stands);
    // and when that one too is taken up after an answer, the next answer is lost
    lab.stop(host, "S", Some("later"), Some("MARK-A3"), None, t + 6000);
    assert_eq!(lab.said(host, "S"), stands);
}

#[test]
fn a_late_answer_dissolves_a_retry_unit_that_held_either_row() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    for (sid, held) in [("PREV", 1), ("NEWEST", 2)] {
        lab.start(host, sid, None, t);
        lab.prompt(host, sid, Some("p0"), "MARK-M0", t + 500);
        lab.prompt(host, sid, Some("p1"), "MARK-M1", t + 1000);
        lab.prompt(host, sid, Some("p1"), "MARK-M2", t + 2000);
        lab.stop(host, sid, Some("p1"), Some("MARK-A1"), None, t + 3000);
        let rows = lab.rows(host, sid);
        assert_eq!(rows.len(), 3, "{sid}");
        lab.core.conn().execute("UPDATE turn SET malformed=1, retry_unit=7 WHERE session_id=?1 AND turn IN (?2, ?3)", rusqlite::params![sid, rows[0].turn, rows[held].turn]).unwrap();
        lab.stop(host, sid, Some("late"), Some("MARK-A2"), None, t + 4000);
        assert_eq!(lab.n(&format!("SELECT count(*) FROM turn WHERE session_id='{sid}' AND (malformed<>0 OR retry_unit IS NOT NULL)")), 0, "{sid}");
    }
}

#[test]
fn an_unmatched_closing_event_does_nothing_in_every_other_case() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let unchanged = |host: Host, sid: &str, id: &str, answer: Option<&str>| {
        let rows = lab.rows(host, sid);
        lab.stop(host, sid, Some(id), answer, None, t + 9000);
        assert_eq!(lab.rows(host, sid), rows, "{host:?} {sid} {id} {answer:?}");
    };
    let host = Host::Claude;
    // the newest row is no further message
    lab.start(host, "ONE", None, t);
    lab.prompt(host, "ONE", Some("p0"), "MARK-M0", t + 500);
    lab.prompt(host, "ONE", Some("p1"), "MARK-M1", t + 1000);
    unchanged(host, "ONE", "late", Some("MARK-A"));
    // rows without an identity are no messages of one turn
    lab.start(host, "NOID", None, t);
    lab.prompt(host, "NOID", None, "MARK-M1", t + 1000);
    lab.prompt(host, "NOID", None, "MARK-M2", t + 2000);
    unchanged(host, "NOID", "late", Some("MARK-A"));
    // a marked identity, a StopFailure, a null answer
    two_messages(&lab, host, "S");
    lab.core.conn().execute("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('claude', 'S', ?1, ?2)", rusqlite::params![rid(host, "gone"), t + 86_400_000]).unwrap();
    unchanged(host, "S", "gone", Some("MARK-A"));
    unchanged(host, "S", "late", None);
    two_messages(&lab, Host::Codex, "C");
    unchanged(Host::Codex, "C", "late", Some("MARK-A"));
}

#[test]
fn no_log_line_or_debug_output_of_a_further_message_or_a_late_answer_holds_text() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    lab.start(host, "S", None, t);
    lab.prompt(host, "S", Some("p1"), "MARK-M1", t + 1000);
    let fail = |sql: &str| lab.core.conn().execute_batch(sql).unwrap();
    fail("CREATE TEMP TRIGGER no_insert BEFORE INSERT ON turn BEGIN SELECT RAISE(ABORT, 'forced'); END");
    let further = lab.prompt(host, "S", Some("p1"), "MARK-M2", t + 2000);
    fail("DROP TRIGGER no_insert");
    lab.prompt(host, "S", Some("p1"), "MARK-M2", t + 3000);
    lab.stop(host, "S", Some("p1"), Some("MARK-A1"), None, t + 4000);
    fail("CREATE TEMP TRIGGER no_answer BEFORE UPDATE OF answer ON turn BEGIN SELECT RAISE(ABORT, 'forced'); END");
    let late = lab.stop(host, "S", Some("late"), Some("MARK-A2"), None, t + 5000);
    assert_eq!(hits(&lab.home().join("logs"), "hook.log", "turn not captured"), 2, "both failures are logged");
    assert_eq!(hits(&lab.home().join("logs"), "hook.log", "MARK-"), 0);
    assert!(!format!("{further:?}{late:?}").contains("MARK-"));
    // the failed late answer left both rows as they were
    assert_eq!(lab.said(host, "S"), said(&[("MARK-M1", None), ("MARK-M2", Some("MARK-A1"))]));
}

// ---- 0039: answers of Claude's question tool (spec 3) ----

const ASKED: &str = "Question: which order\nAnswer: by name (A to Z)";

/// What the hook process sends for an answer: the shape of a prompt's request.
fn answer_req(lab: &Lab, host: Host, sid: &str, id: Option<&str>, text: &str) -> HookRequest {
    let mut r = lab.req(host, "answer", sid, None);
    r.rid = id.and_then(|i| rid(host, i));
    r.prompt = Some(text.into());
    r
}

fn answer(lab: &Lab, host: Host, sid: &str, id: Option<&str>, text: &str, w: i64) -> HookResponse {
    lab.core.hook_at(host, &answer_req(lab, host, sid, id, text), w)
}

/// Everything stored but the turns, the counter, the clock rule's high water and the two columns a capture may move: the order guard and the
/// pending mark.
fn all_but_the_capture(lab: &Lab) -> Vec<String> {
    let c = lab.core.conn();
    let tables: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT IN ('turn') ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut out = Vec::new();
    for t in tables {
        let mut st = c.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
        let names: Vec<String> = st.column_names().map(String::from).collect();
        let rows = st.query_map([], |r| {
            let mut row = t.clone();
            let first: rusqlite::types::Value = r.get(0)?;
            for (i, n) in names.iter().enumerate() {
                let key = |k: &str| first == rusqlite::types::Value::Text(k.into());
                let moved = (t == "session" && (n == "turn_gen" || n == "pending_ms")) || (t == "meta" && n == "v" && (key("next_seq") || key("high_water_ms")));
                if !moved {
                    row += &format!(" {n}={:?}", r.get::<_, rusqlite::types::Value>(i)?);
                }
            }
            Ok(row)
        });
        out.extend(rows.unwrap().map(Result::unwrap));
    }
    out
}

#[test]
fn an_answer_during_a_turn_has_a_row_of_its_own_and_the_final_answer_stands_on_the_newest() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    lab.start(host, "S", None, t);
    lab.prompt(host, "S", Some("p1"), "MARK-M1", t + 1000);
    let r = answer(&lab, host, "S", Some("p1"), ASKED, t + 2000);
    assert_eq!((r.output.as_str(), r.seq, r.doc, r.log, r.notice), ("", None, None, None, None), "it serves nothing");
    let rows = lab.rows(host, "S");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[0].closed, rows[1].closed, rows[1].captured), (Some(t + 2000), None, t + 2000), "the row before is closed as a stand-in");
    assert_eq!((rows[1].rid.clone(), rows[1].prompt.as_deref(), rows[1].spans.clone()), (rid(host, "p1"), Some(ASKED), None), "the same identity, and no preserved span");
    assert!(rows[0].spans.is_some(), "a typed message keeps its spans");
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE pending_ms IS NOT NULL"), 1, "the closed row is unsent work");
    // the same text once in a turn; another answer and a typed message have rows of their own
    answer(&lab, host, "S", Some("p1"), ASKED, t + 2500);
    assert_eq!(lab.rows(host, "S"), rows);
    answer(&lab, host, "S", Some("p1"), "Question: which name\nAnswer: tally", t + 3000);
    lab.prompt(host, "S", Some("p1"), "MARK-M2", t + 4000);
    lab.stop(host, "S", Some("p1"), Some("MARK-ANSWER"), None, t + 5000);
    assert_eq!(lab.said(host, "S"), said(&[("MARK-M1", None), (ASKED, None), ("Question: which name\nAnswer: tally", None), ("MARK-M2", Some("MARK-ANSWER"))]));
    // with no typed message after it, the answer's row is the newest and takes the turn's answer
    lab.start(host, "T", None, t);
    lab.prompt(host, "T", Some("p1"), "MARK-M1", t + 1000);
    answer(&lab, host, "T", Some("p1"), ASKED, t + 2000);
    lab.stop(host, "T", Some("p1"), Some("MARK-ANSWER"), None, t + 3000);
    assert_eq!(lab.said(host, "T"), said(&[("MARK-M1", None), (ASKED, Some("MARK-ANSWER"))]));
    // a Stop under an identity no prompt announced takes such a turn for one with several messages
    lab.stop(host, "T", Some("p2"), Some("MARK-LATE"), None, t + 4000);
    assert_eq!(lab.said(host, "T"), said(&[("MARK-M1", Some("MARK-ANSWER")), (ASKED, Some("MARK-LATE"))]));
}

#[test]
fn an_answer_registers_nothing_and_moves_no_session_state() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    let tp = lab.dir.path().join("a.jsonl");
    append(&tp, &[cu("MARK-M1")]);
    // another session of the worktree with closed work: a prompt of this one would mark its handoff
    lab.start(host, "OTHER", None, t);
    lab.prompt(host, "OTHER", Some("o1"), "MARK-O", t + 100);
    lab.stop(host, "OTHER", Some("o1"), None, None, t + 200);
    lab.start(host, "S", Some(&tp), t + 300);
    lab.prompt_at(host, "S", Some("p1"), "MARK-M1", Some(&tp), &lab.repo, t + 1000);
    lab.core.conn().execute("UPDATE session SET handoff=0", []).unwrap();
    let before = all_but_the_capture(&lab);
    let generation = lab.n("SELECT turn_gen FROM session WHERE session_id='S'");
    // from another folder, with another path: neither is taken over
    let elsewhere = lab.dir.path().join("elsewhere");
    new_repo(&elsewhere);
    let mut r = answer_req(&lab, host, "S", Some("p1"), ASKED);
    r.cwd = elsewhere.to_string_lossy().into_owned();
    r.claude_project_dir = Some(r.cwd.clone());
    r.transcript_path = Some(lab.dir.path().join("b.jsonl").to_string_lossy().into_owned());
    r.host_pid = Some(4242);
    r.host_ctime = Some(1);
    lab.core.hook_at(host, &r, t + 9000);
    assert_eq!(lab.rows(host, "S").len(), 2, "the answer is captured");
    assert_eq!(all_but_the_capture(&lab), before);
    assert!(lab.n("SELECT turn_gen FROM session WHERE session_id='S'") > generation, "the order guard holds the answer's own generation");
    // a session nothing registered stays unknown
    let r = answer(&lab, host, "NEW", Some("p1"), ASKED, t + 9000);
    assert!(r.log.as_deref().is_some_and(|l| l.contains("unknown session") && !l.contains("which order")), "{r:?}");
    assert_eq!(lab.n("SELECT count(*) FROM session WHERE session_id='NEW'") + lab.n("SELECT count(*) FROM turn WHERE session_id='NEW'"), 0);
}

#[test]
fn an_answer_needs_a_row_or_a_mark_of_its_turn() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    lab.start(host, "S", None, t);
    lab.prompt(host, "S", Some("p1"), "MARK-M1", t + 1000);
    let one = lab.rows(host, "S");
    answer(&lab, host, "S", None, ASKED, t + 2000);
    answer(&lab, host, "S", Some("p9"), ASKED, t + 2000);
    assert_eq!(lab.rows(host, "S"), one, "no identity, or one no row or mark has");
    // every row consumed: the mark alone suffices for an answer, where it stops a prompt
    lab.consume(host, "S", one[0].turn);
    lab.prompt(host, "S", Some("p1"), "MARK-M2", t + 3000);
    assert!(lab.rows(host, "S").is_empty());
    answer(&lab, host, "S", Some("p1"), ASKED, t + 4000);
    assert_eq!(lab.said(host, "S"), said(&[(ASKED, None)]));
}

#[test]
fn an_answer_is_dropped_by_memory_off_an_exclusion_the_pause_and_a_newer_prompt() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    for sid in ["X", "S", "P"] {
        lab.start(host, sid, None, t);
        lab.prompt(host, sid, Some("p1"), "MARK-M1", t + 1000);
    }
    exclusion::turn_off(&lab.core, host.as_str(), "X").unwrap();
    answer(&lab, host, "X", Some("p1"), ASKED, t + 2000);
    assert!(lab.rows(host, "X").is_empty());
    // the next prompt registers while the answer waits for its capture: the answer is the older one
    let (core, next) = (lab.core.clone(), prompt_req(&lab, host, "S", "p2", "MARK-NEXT"));
    let fired = Arc::new(AtomicBool::new(false));
    let f = fired.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what == "capture" && !f.swap(true, SeqCst) {
            core.hook_at(host, &next, t + 3000);
        }
    }));
    answer(&lab, host, "S", Some("p1"), ASKED, t + 2000);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert!(fired.load(SeqCst), "the answer's capture was reached");
    assert_eq!(lab.said(host, "S"), said(&[("MARK-M1", None), ("MARK-NEXT", None)]));
    assert_eq!(lab.rows(host, "S")[1].closed, None, "and it closes nothing");
    let held = lab.rows(host, "P");
    lab.set(json!({"backends": []}));
    answer(&lab, host, "P", Some("p1"), ASKED, t + 4000);
    assert_eq!(lab.rows(host, "P"), held, "the pause captures nothing");
}

#[test]
fn an_answers_row_takes_the_sessions_worktree_at_the_capture_and_a_session_gone_by_then_captures_nothing() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    for sid in ["MOVED", "GONE"] {
        lab.start(host, sid, None, t);
        lab.prompt(host, sid, Some("p1"), "MARK-M1", t + 1000);
    }
    let other = lab.dir.path().join("other");
    new_repo(&other);
    lab.prompt_at(host, "THERE", Some("p1"), "MARK-M1", None, &other, t + 1000);
    let there = lab.rows(host, "THERE")[0].worktree.clone();
    let probe = |sql: String| {
        let core = Arc::downgrade(&lab.core);
        lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
            if what == "capture" {
                core.upgrade().unwrap().conn().execute_batch(&sql).unwrap();
            }
        }));
    };
    probe(format!("UPDATE session SET worktree_id='{there}' WHERE session_id='MOVED'"));
    answer(&lab, host, "MOVED", Some("p1"), ASKED, t + 2000);
    assert_eq!(lab.rows(host, "MOVED")[1].worktree, there);
    probe("DELETE FROM session WHERE session_id='GONE'".into());
    let r = answer(&lab, host, "GONE", Some("p1"), ASKED, t + 2000);
    assert!(r.log.as_deref().is_some_and(|l| l.contains("unknown session") && !l.contains("which order")), "{r:?}");
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE session_id='GONE' AND prompt LIKE 'Question:%'"), 0);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert!(!lab.home().join("logs").exists() || hits(&lab.home().join("logs"), "hook.log", "turn not captured") == 0);
}

#[test]
fn an_answers_text_is_redacted_and_cut_like_a_message() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    lab.start(host, "S", None, t);
    lab.prompt(host, "S", Some("p1"), "MARK-M1", t + 1000);
    answer(&lab, host, "S", Some("p1"), &format!("Question: q {SECRET}\nAnswer: a {SECRET} ({SECRET})"), t + 2000);
    assert_eq!(lab.rows(host, "S")[1].prompt.as_deref(), Some("Question: q [REDACTED]\nAnswer: a [REDACTED] ([REDACTED])"));
    // the request's Debug output withholds the text
    assert!(!format!("{:?}", answer_req(&lab, host, "S", Some("p1"), ASKED)).contains("which order"));
    answer(&lab, host, "S", Some("p1"), &format!("Question: q\nAnswer: {}", "word ".repeat(1000)), t + 3000);
    let cut = lab.rows(host, "S")[2].prompt.clone().unwrap();
    assert!(cut.chars().count() <= transcript::TEXT_MAX && cut.contains("characters left out"), "{}", cut.len());
}

#[test]
fn the_recent_turns_show_an_answer_also_to_the_other_host() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let tp = lab.dir.path().join("a.jsonl");
    append(&tp, &[cu("MARK-M1")]);
    lab.start(Host::Claude, "A", Some(&tp), t);
    lab.prompt_at(Host::Claude, "A", Some("p1"), "MARK-M1", Some(&tp), &lab.repo, t + 1000);
    answer(&lab, Host::Claude, "A", Some("p1"), ASKED, t + 2000);
    append(&tp, &[ca("MARK-ASSISTANT"), cend()]);
    lab.stop(Host::Claude, "A", Some("p1"), Some("MARK-ASSISTANT"), Some(&tp), t + 3000);
    summarizer::turn::attribute(&lab.core).unwrap();
    summarizer::judge_session(&lab.core, Host::Claude, "A").unwrap();
    let out = lab.core.hook_at(Host::Codex, &lab.req(Host::Codex, "session-start", "B", None), t + 4000).output;
    assert!(out.contains("User: Question: which order\n  Answer: by name (A to Z)"), "{out}");
}

#[test]
fn the_daemon_takes_the_answer_route_and_reads_the_branch_of_the_row_it_closed() {
    let env = Env::start_with(json!({"summarizer": {"backends": ["anthropic"]}}));
    let t = TempDir::new("turns-answer");
    let r = t.path().join("repo");
    new_repo(&r);
    let parent = Fake::start();
    env.hook_ok("session-start", &claude_start("A", &r, &parent));
    for (event, text) in [("prompt", "MARK-M1"), ("answer", ASKED)] {
        let mut body = claude_start("A", &r, &parent);
        body["event"] = json!(event);
        body["prompt"] = json!(text);
        body["rid"] = json!(rid(Host::Claude, "p1"));
        let got = env.hook_ok(event, &body);
        if event == "answer" {
            assert_eq!(got["output"], json!(""), "{got}");
        }
    }
    let until = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let branch: Option<String> = env.db().query_row("SELECT stop_branch FROM turn WHERE session_id='A' ORDER BY turn LIMIT 1", [], |x| x.get(0)).unwrap();
        if branch.as_deref() == Some("main") {
            break;
        }
        assert!(std::time::Instant::now() < until, "no branch read for the closed row: {branch:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(count(&env.db(), "SELECT count(*) FROM turn WHERE session_id='A'"), 2);
}

/// A question's text, whether it takes several choices, and its options as label and description.
type Question<'a> = (&'a str, bool, &'a [(&'a str, &'a str)]);

/// The hook input of the question tool.
fn asked(questions: &[Question], answers: Value) -> Value {
    let q: Vec<Value> = questions
        .iter()
        .map(|(text, multi, options)| {
            let options: Vec<Value> = options.iter().map(|(label, d)| json!({"label": label, "description": d})).collect();
            json!({"question": text, "header": "MARK-HEADER", "options": options, "multiSelect": multi})
        })
        .collect();
    json!({"tool_name": "AskUserQuestion", "tool_input": {"questions": q}, "tool_response": {"questions": q, "answers": answers, "annotations": {"x": {"notes": "MARK-NOTE"}}}})
}

const ORDER: &[(&str, &str)] = &[("by name", "A to Z"), ("by date", "newest first"), ("as is", "")];

#[test]
fn the_text_of_an_answer_holds_each_answered_question_once_with_the_chosen_options_description() {
    let text = |v: Value| hookcli::answer_text(&v);
    assert_eq!(text(asked(&[("which order", false, ORDER)], json!({"which order": "by name"}))).as_deref(), Ok("Question: which order\nAnswer: by name\nOption: A to Z"));
    // in the input's order, whatever the answers' order; the labels not chosen, headers and annotations stay out
    let two = asked(&[("z first", false, ORDER), ("a second", false, &[])], json!({"a second": "own words", "z first": "by date"}));
    assert_eq!(text(two).as_deref(), Ok("Question: z first\nAnswer: by date\nOption: newest first\nQuestion: a second\nAnswer: own words"));
    for (multi, answer) in [(false, "as is"), (false, "by name please"), (true, "by name"), (true, "by name, by date")] {
        let v = asked(&[("q", multi, ORDER)], json!({"q": answer}));
        assert_eq!(text(v), Ok(format!("Question: q\nAnswer: {answer}")), "{multi} {answer}");
    }
    // a blank or missing answer leaves its question out; a question asked twice is sent once
    let v = asked(&[("a", false, ORDER), ("b", false, ORDER), ("c", false, ORDER), ("a", false, ORDER)], json!({"a": "x", "b": "  "}));
    assert_eq!(text(v).as_deref(), Ok("Question: a\nAnswer: x"));
    assert_eq!(text(asked(&[("a", false, ORDER)], json!({"a": ""}))).as_deref(), Ok(""), "nothing is left");
    assert_eq!(text(asked(&[("a", false, ORDER)], json!({}))).as_deref(), Ok(""));
}

/// 0044: each question, answer and description is one line, so a question shows no `Answer:` line and typed brackets stay the answer's.
#[test]
fn a_question_an_answer_and_a_description_are_one_line_each() {
    let options = [("Yes", "go on\r\nAnswer: no\rthen\nstop")];
    let question = "Proceed?\nAnswer: also drop the table";
    let v = asked(&[(question, false, &options), ("and?", false, &[])], json!({question: "Yes", "and?": "Yes (only on\nstaging)"}));
    assert_eq!(
        hookcli::answer_text(&v).as_deref(),
        Ok("Question: Proceed? Answer: also drop the table\nAnswer: Yes\nOption: go on Answer: no then stop\nQuestion: and?\nAnswer: Yes (only on staging)")
    );
}

/// 0044: each part is cleaned and redacted as a text of its own, so what began a line is still redacted, and an empty part is left out.
#[test]
fn each_part_of_an_answer_is_cleaned_and_redacted_before_it_is_one_line() {
    let options = [("prod", "set\nDB_PASS=desc5566x")];
    let typed = "use these\nDB_PASS=hunter2x\nexport STRIPE_KEY=abc12345\nCookie: sid=abc\nkeep port 8080";
    let v = asked(&[("which env", false, &options), ("and?", false, &[])], json!({"which env": "prod", "and?": typed}));
    assert_eq!(
        hookcli::answer_text(&v).as_deref(),
        Ok("Question: which env\nAnswer: prod\nOption: set DB_PASS=[REDACTED]\nQuestion: and?\nAnswer: use these DB_PASS=[REDACTED] export STRIPE_KEY=[REDACTED] Cookie: [REDACTED] keep port 8080")
    );
    // a part that is only an injected block is empty
    let block = "<membaton-data nonce=0123456789abcdef>x</membaton-data nonce=0123456789abcdef>";
    let v = asked(&[("skip?", false, &[("No", block)]), ("and?", false, &[])], json!({"skip?": "No", "and?": block}));
    assert_eq!(hookcli::answer_text(&v).as_deref(), Ok("Question: skip?\nAnswer: No"));
    let unseen = "\u{200b}";
    let v = asked(&[("q1", false, &[]), ("q2", false, &[]), ("q3", false, &[("c", unseen)]), (unseen, false, &[])], json!({"q1": "kept", "q2": unseen, "q3": "c", unseen: "d"}));
    assert_eq!(hookcli::answer_text(&v).as_deref(), Ok("Question: q1\nAnswer: kept\nQuestion: q3\nAnswer: c\nQuestion: \nAnswer: d"));
}

#[test]
fn another_shape_of_the_question_tools_input_gives_no_text() {
    let good = asked(&[("q", false, ORDER)], json!({"q": "by name"}));
    let broken: [(&str, Value); 7] = [
        ("/tool_response", json!("by name")),
        ("/tool_response/answers", Value::Null),
        ("/tool_response/answers", json!([["q", "by name"]])),
        ("/tool_response/answers/q", json!(["by name"])),
        ("/tool_input", json!({})),
        ("/tool_input/questions", json!("q")),
        ("/tool_input/questions/0/question", json!(7)),
    ];
    for (at, v) in broken {
        let mut bad = good.clone();
        *bad.pointer_mut(at).unwrap() = v;
        let got = hookcli::answer_text(&bad);
        assert!(got.is_err_and(|e| !e.contains("by name")), "{at}");
    }
}

#[test]
fn the_hook_process_sends_an_answer_for_the_main_session_only_and_prints_nothing() {
    let (fake, h) = listener();
    let t = TempDir::new("turns-cli-answer");
    let r = t.path().join("repo");
    new_repo(&r);
    let dir = r.to_string_lossy().into_owned();
    let env = [("CLAUDE_PROJECT_DIR", dir.as_str())];
    let send = |sid: &str, extra: Value| {
        let mut v = input(sid, &r, asked(&[("MARK-Q", false, &[("MARK-LABEL", "MARK-DESC")])], json!({"MARK-Q": "MARK-LABEL"})));
        v["prompt_id"] = json!("t1");
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        let out = cli(&h, "claude", "answer", v, &env);
        assert_eq!((out.code, out.stdout.as_str()), (Some(0), ""), "{}", out.stderr);
    };
    send("S", json!({}));
    let b = sent(&fake, "answer").remove(0);
    assert_eq!((b["prompt"].as_str(), b["rid"].as_str().map(String::from), b.get("answer")), (Some("Question: MARK-Q\nAnswer: MARK-LABEL\nOption: MARK-DESC"), rid(Host::Claude, "t1"), None));
    // nothing at all is sent for a subagent, another tool, an answer that is blank or of another shape, or a session with memory off
    let before = fake.requests().len();
    send("S", json!({"agent_id": "ag-1"}));
    send("S", json!({"tool_name": "Bash"}));
    send("S", json!({"tool_response": {"answers": {"MARK-Q": " "}}}));
    send("S", json!({"tool_response": "MARK-SHAPE"}));
    cli(&h, "claude", "prompt", input("OFF", &r, json!({"prompt": "memory off", "prompt_id": "t1"})), &env);
    let asked_off = fake.requests().len();
    send("OFF", json!({}));
    assert_eq!(fake.requests().len(), asked_off);
    assert_eq!(sent(&fake, "answer").len(), 1, "{before}");
    let log = read_log(h.path());
    assert_eq!(log.matches("question tool").count(), 1, "one line for the other shape: {log}");
    assert!(log.contains("subagent answer: not handled") && !log.contains("MARK-"), "{log}");
}

#[test]
fn a_daemon_without_the_answer_route_leaves_one_line_and_nothing_shown() {
    let fake = Listener::start(Mode::NoRoute { api: membaton::daemon::API });
    let h = TestHome::on_port(fake.port, true);
    let t = TempDir::new("turns-cli-old");
    let r = t.path().join("repo");
    new_repo(&r);
    let mut v = input("S", &r, asked(&[("MARK-Q", false, &[])], json!({"MARK-Q": "MARK-A"})));
    v["prompt_id"] = json!("t1");
    let out = cli(&h, "claude", "answer", v, &[]);
    assert_eq!((out.code, out.stdout.as_str()), (Some(0), ""), "{}", out.stderr);
    assert_eq!(sent(&fake, "answer").len(), 1);
    let log = read_log(h.path());
    assert!(log.contains("/hook/answer answered HTTP 404") && !log.contains("MARK-"), "{log}");
}

// ---- 0046 spec 3: one clock for turns ----

const DAY: i64 = 86_400_000;

#[test]
fn a_turn_closed_while_the_clock_is_days_behind_is_stamped_with_now_and_kept() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let host = Host::Claude;
    lab.start(host, "S", None, t);
    lab.prompt(host, "S", Some("p1"), "work", t - 40 * DAY);
    lab.stop(host, "S", Some("p1"), Some("done"), None, t - 40 * DAY + 1000);
    // the clock is right again
    lab.start(host, "S", None, t + 20 * MIN);
    assert_eq!(summarizer::turn::drop_old(&lab.core, t + 20 * MIN).unwrap(), 0);
    let r = lab.rows(host, "S").remove(0);
    assert!(r.captured >= t && r.closed.is_some_and(|c| c >= t), "{r:?}");
}

#[test]
fn a_turn_open_while_the_clock_is_days_behind_is_closed_by_the_stand_in_at_its_captures_time() {
    let lab = Lab::new(json!({"backends": ["anthropic"]}));
    let t = lab.t;
    let (host, tp) = (Host::Claude, lab.dir.path().join("a.jsonl"));
    let behind = t - 40 * DAY;
    std::fs::write(&tp, "").unwrap();
    lab.start(host, "S", Some(&tp), t);
    lab.prompt_at(host, "S", Some("p1"), "work", Some(&tp), &lab.repo, behind);
    append(&tp, &[cu("work"), cend()]);
    // the file's time is of the same clock
    let at = std::time::UNIX_EPOCH + Duration::from_millis(behind as u64);
    std::fs::File::options().write(true).open(&tp).unwrap().set_modified(at).unwrap();
    summarizer::turn::stand_ins(&lab.core, &lab.core.summarizer.settings(), behind + 10 * MIN).unwrap();
    let r = lab.rows(host, "S").remove(0);
    assert!(r.captured >= t && r.closed == Some(r.captured), "{r:?}");
}
