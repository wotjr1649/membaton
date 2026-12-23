//! 0017 P8a (U116) in process: the candidate path's file checks (the open handle, not the name) and the write transaction's own recheck of
//! the exact offered path and generation. Synthetic files below a test folder, synthetic session rows; no daemon.
use crate::common;

use common::*;
use membaton::evidence::{self, Bound, Cand, Candidates, Proof, Verified};
use membaton::policy::{self, Intent, Outcome, Trust};
use membaton::scope::Host;
use membaton::settings::Settings;
use std::path::Path;
use std::sync::Arc;

const SAID: &str = "sort the fictional weekly list alphabetically";
const PATH: &str = r"C:\membaton-synthetic\a.jsonl";

fn codex_file(p: &Path, sid: &str) {
    let item = serde_json::json!({"type": "UserMessage", "content": [{"type": "text", "text": SAID}]});
    let meta = serde_json::json!({"type": "session_meta", "payload": {"id": sid, "originator": "codex-tui"}});
    let msg = serde_json::json!({"type": "event_msg", "payload": {"type": "item_completed", "item": item}});
    std::fs::write(p, format!("{meta}\n{msg}\n")).unwrap();
}

fn candidate(reg: &Arc<Candidates>, sid: &str, seq: i64, path: &Path) -> Bound {
    Bound { host: Host::Codex, session: sid.into(), project: "p".into(), worktree: "w".into(), pid: None, ctime: None, path: path.to_string_lossy().into(), cand: Some(Cand { seq, reg: reg.clone() }) }
}

fn check(b: Bound) -> &'static str {
    match evidence::verify(b, SAID, 2000, None) {
        Proof::Verified(v) if v.strong => "strong",
        Proof::Verified(_) => "weak",
        Proof::Failed(c) => c,
    }
}

fn junction(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
    assert!(made.status.success(), "a junction: {made:?}");
}

#[test]
fn a_candidate_file_is_judged_by_its_open_handle() {
    let t = TempDir::new("p8au");
    let reg = Arc::new(Candidates::default());
    let f = t.path().join("a.jsonl");
    assert_eq!(check(candidate(&reg, "s1", 1, &f)), "no_transcript", "absent is absent, not unbound");
    codex_file(&f, "s1");
    assert_eq!(check(candidate(&reg, "s1", 1, &f)), "strong");
    // another session's records, and a Codex file without its own first record
    assert_eq!(check(candidate(&reg, "s2", 1, &f)), "unbound");
    let nometa = t.path().join("nometa.jsonl");
    let item = serde_json::json!({"type": "UserMessage", "content": [{"type": "text", "text": SAID}]});
    std::fs::write(&nometa, format!("{}\n", serde_json::json!({"type": "event_msg", "payload": {"type": "item_completed", "item": item}}))).unwrap();
    assert_eq!(check(candidate(&reg, "s1", 1, &nometa)), "unbound");
    // a second name of the same file
    let twin = t.path().join("twin.jsonl");
    std::fs::hard_link(&f, &twin).unwrap();
    assert_eq!(check(candidate(&reg, "s1", 1, &f)), "unbound", "a hard link is no plain transcript");
    std::fs::remove_file(&twin).unwrap();
    assert_eq!(check(candidate(&reg, "s1", 1, &f)), "strong");
    // a folder, a junction above the file, a short or network spelling
    let dir = t.path().join("dir.jsonl");
    std::fs::create_dir(&dir).unwrap();
    assert!(["unbound", "unreadable"].contains(&check(candidate(&reg, "s1", 1, &dir))));
    let real = t.path().join("real");
    std::fs::create_dir(&real).unwrap();
    codex_file(&real.join("b.jsonl"), "s1");
    junction(&t.path().join("link"), &real);
    assert_eq!(check(candidate(&reg, "s1", 1, &t.path().join("link").join("b.jsonl"))), "unbound", "a junction above the file");
    assert_eq!(check(candidate(&reg, "s1", 1, &real.join("b.jsonl"))), "strong");
    assert_eq!(check(candidate(&reg, "s1", 1, Path::new(r"\\localhost\c$\x.jsonl"))), "unbound", "a UNC name is never local");
    // a stored (non-candidate) binding keeps its old rules
    let mut stored = candidate(&reg, "s1", 1, &twin);
    stored.cand = None;
    assert_eq!(check(stored), "no_transcript");
}

#[test]
fn a_replaced_file_is_not_the_one_that_was_read() {
    let t = TempDir::new("p8au");
    let f = t.path().join("a.jsonl");
    codex_file(&f, "s1");
    let open = std::fs::File::open(&f).unwrap();
    assert!(evidence::same_file(&open, &f));
    std::fs::remove_file(&f).unwrap();
    codex_file(&f, "s1");
    assert!(!evidence::same_file(&open, &f), "a new file at the same name is another file");
}

#[test]
fn the_registry_orders_completions_and_answers_for_one_generation_and_path() {
    let reg = Candidates::default();
    reg.set("codex", "s1", 6, None);
    reg.set("codex", "s1", 5, Some(PATH.into()));
    assert_eq!(reg.get("codex", "s1", 5), None, "a stale completion is dropped");
    reg.set("codex", "s1", 7, Some(PATH.into()));
    assert_eq!((reg.get("codex", "s1", 6), reg.get("codex", "s1", 7).as_deref()), (None, Some(PATH)));
    assert!(reg.holds("codex", "s1", 7, PATH) && !reg.holds("codex", "s1", 7, r"C:\other.jsonl") && !reg.holds("codex", "s1", 8, PATH));
    reg.set("codex", "s2", 1, Some(PATH.to_uppercase()));
    assert!(!reg.holds("codex", "s1", 7, PATH), "a second session offering the same path voids both");
    // the tick's prune: what the live snapshot does not name goes, except a registration made after the counter was read for it
    reg.set("codex", "s3", 90, Some(r"C:\late.jsonl".into()));
    reg.keep_upto(50, |_, s| s == "s1");
    assert_eq!((reg.len(), reg.get("codex", "s2", 1)), (2, None), "s2 (not live, seq 1) goes; s1 (live) and s3 (seq 90 > 50) stay");
    assert_eq!(reg.get("codex", "s3", 90).as_deref(), Some(r"C:\late.jsonl"));
}

struct Rig {
    d: Db,
    reg: Arc<Candidates>,
}

impl Rig {
    fn new() -> Rig {
        let d = db();
        for sid in ["s1", "s2"] {
            d.conn
                .execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path) VALUES ('codex', ?1, 'w', 'p', 'x', 0, 0, 0, 5, NULL)", [sid])
                .unwrap();
        }
        let reg = Arc::new(Candidates::default());
        reg.set("codex", "s1", 5, Some(PATH.into()));
        Rig { d, reg }
    }

    fn proof(&self) -> Proof {
        Proof::Verified(Verified { chosen: false, strong: true, attest: "a".repeat(64), bound: Bound { cand: Some(Cand { seq: 5, reg: self.reg.clone() }), ..candidate(&self.reg, "s1", 5, Path::new(PATH)) } })
    }

    /// Whether a strong promotion of a fresh topic is accepted now.
    fn promoted(&mut self, topic: &str) -> bool {
        let p = self.proof();
        let g = gs("main", Some('a'));
        let o = origin(Trust::Agent, "s1", &g);
        let title = format!("Rule {topic}");
        let d = policy::DecisionInput { topic_key: topic, title: &title, body: "body", evidence: None, expected_revision: Some(0), event_id: None };
        let it = Intent { standing: Some(true), expected_state: Some("none"), proof: Some(&p), observed: None };
        let (id, _) = written(policy::write_decision_as(&mut self.d.conn, &o, &d, &it, &Settings::default(), T0 + 1).unwrap());
        row(&self.d.conn, id).standing
    }
}

#[test]
fn the_write_transaction_confirms_the_exact_path_and_generation_of_a_candidate() {
    assert!(Rig::new().promoted("control"), "the offered path of the bound registration promotes");
    type Change = Box<dyn Fn(&Rig)>;
    let changes: Vec<(&str, Change)> = vec![
        ("another path offered by the same registration", Box::new(|r| r.reg.set("codex", "s1", 5, Some(r"C:\membaton-synthetic\b.jsonl".into())))),
        ("a newer registration offered no path", Box::new(|r| r.reg.set("codex", "s1", 6, None))),
        ("a newer registration offered the same path", Box::new(|r| r.reg.set("codex", "s1", 6, Some(PATH.into())))),
        ("the session registered again in the database", Box::new(|r| {
            r.d.conn.execute("UPDATE session SET hook_seq=6 WHERE session_id='s1'", []).unwrap();
        })),
        ("a path became stored", Box::new(|r| {
            r.d.conn.execute("UPDATE session SET transcript_path='T-s1' WHERE session_id='s1'", []).unwrap();
        })),
        ("another session offered the path during the read", Box::new(|r| r.reg.set("codex", "s2", 5, Some(PATH.into())))),
        ("another session stored the path during the read", Box::new(|r| {
            r.d.conn.execute("UPDATE session SET transcript_path=?1 WHERE session_id='s2'", [PATH]).unwrap();
        })),
        ("the session was deleted", Box::new(|r| {
            r.d.conn.execute("DELETE FROM session WHERE session_id='s1'", []).unwrap();
        })),
    ];
    for (what, change) in changes {
        let mut r = Rig::new();
        change(&r);
        let p = r.proof();
        let g = gs("main", Some('a'));
        let o = origin(Trust::Agent, "s1", &g);
        let d = policy::DecisionInput { topic_key: "t", title: "T", body: "body", evidence: None, expected_revision: Some(0), event_id: None };
        let it = Intent { standing: Some(true), expected_state: Some("none"), proof: Some(&p), observed: None };
        let out = policy::write_decision_as(&mut r.d.conn, &o, &d, &it, &Settings::default(), T0 + 1).unwrap();
        // an answer that refuses the write as a whole gives no evidence either
        if let Outcome::Written { id, .. } = out {
            assert!(!row(&r.d.conn, id).standing, "{what}: no promotion");
            assert_eq!(policy::decision_result(&r.d.conn, "p", id, T0 + 1, &Settings::default()).unwrap().reason.as_deref(), Some("unbound"), "{what}");
        }
        assert_eq!(r.d.conn.query_row("SELECT count(*) FROM memory WHERE standing=1", [], |x| x.get::<_, i64>(0)).unwrap(), 0, "{what}");
    }
}

// ---- in process, through the real hook path ----

use membaton::core::Core;
use membaton::daemon::Home;
use membaton::hook::HookRequest;
use membaton::scope;
use std::path::PathBuf;

struct Live {
    core: Arc<Core>,
    home: PathBuf,
    repo: PathBuf,
    _t: TempDir,
}

impl Live {
    fn new() -> Live {
        let t = TempDir::new("p8al");
        let repo = t.path().join("repo");
        new_repo(&repo);
        let home = t.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let core = Arc::new(Core::open(&home, "t".repeat(64), Settings::default(), loaded_git("git"), t.path().join("userhome")).unwrap());
        Live { core, home, repo, _t: t }
    }

    fn req(&self, event: &str, path: Option<&str>) -> HookRequest {
        HookRequest { host: "codex".into(), event: event.into(), session_id: "s1".into(), cwd: self.repo.to_string_lossy().into_owned(), source: Some("startup".into()), transcript_path: path.map(String::from), ..Default::default() }
    }

    fn hook(&self, event: &str, path: Option<&str>, w: i64) {
        let a = self.core.hook_at(Host::Codex, &self.req(event, path), w);
        assert!(a.log.is_none(), "{a:?}");
    }

    fn session(&self) -> scope::Session {
        scope::load_session(&self.core.conn(), Host::Codex, "s1").unwrap().unwrap()
    }
}

#[test]
fn a_hook_overtaken_by_a_newer_registration_changes_no_summary_state_and_no_offer() {
    let l = Live::new();
    let p = format!(r"{}\not-yet.jsonl", l.repo.parent().unwrap().display());
    l.hook("session-start", Some(&p), T0);
    let old = l.session();
    assert_eq!(l.core.summarizer.candidate_offer("codex", "s1", old.hook_seq).as_deref(), Some(p.as_str()));
    l.hook("prompt", None, T0 + 1);
    let state = |l: &Live| -> (i64, Option<i64>) { l.core.conn().query_row("SELECT turn_open, stop_seq FROM session WHERE session_id='s1'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap() };
    assert_eq!(state(&l), (1, Some(0)));
    // the Stop of the older registration finishes late
    let mut stop = l.req("stop", Some(&p));
    stop.source = None;
    membaton::summarizer::on_hook(&l.core, &old, false, &stop, T0 + 2).unwrap();
    assert_eq!(state(&l), (1, Some(0)), "the stale Stop leaves the open turn");
    // and a late completion of the older start does not bring its offer back
    membaton::summarizer::on_hook(&l.core, &old, false, &l.req("session-start", Some(&p)), T0 + 3).unwrap();
    assert_eq!(l.core.summarizer.candidate_offer("codex", "s1", old.hook_seq), None);
    assert_eq!(l.core.summarizer.candidate_offer("codex", "s1", l.session().hook_seq), None, "the newer prompt offered no path");
}

#[test]
fn the_tick_drops_the_offers_of_sessions_that_are_gone_and_keeps_live_ones() {
    let l = Live::new();
    let p = format!(r"{}\not-yet.jsonl", l.repo.parent().unwrap().display());
    l.hook("session-start", Some(&p), T0);
    assert_eq!(l.core.summarizer.candidate_count(), 1);
    let tick = |w: i64| {
        let _ = l.core.tick(&Home { dir: l.home.clone(), test: true }, w);
    };
    l.core.conn().execute("UPDATE session SET last_seen_ms=?1", [T0 + 10]).unwrap();
    tick(T0 + 10);
    assert_eq!(l.core.summarizer.candidate_count(), 1, "a live session keeps its offer");
    l.core.conn().execute("DELETE FROM session", []).unwrap();
    tick(T0 + 20);
    assert_eq!(l.core.summarizer.candidate_count(), 0, "a registration that is gone is dropped");
}

/// A flow of hooks whose transcript appears late: with the path named from the start (a candidate offered) or only once the file is there.
/// Returns the summary offset, whether a summary is pending and the stored path after Stop.
fn late_flow(first: &str, source: &str, named_early: bool) -> (Option<i64>, bool) {
    let l = Live::new();
    // a summarizer is configured (nothing runs it here): Stop leaves the session pending instead of moving the offset itself
    std::fs::write(l.home.join("settings.json"), r#"{"summarizer": {"backends": ["anthropic"]}}"#).unwrap();
    let p = format!(r"{}\late.jsonl", l.repo.parent().unwrap().display());
    let early = named_early.then_some(p.as_str());
    let hook = |event: &str, path: Option<&str>, w: i64| {
        let mut q = l.req(event, path);
        q.source = Some(source.into());
        let a = l.core.hook_at(Host::Codex, &q, w);
        assert!(a.log.is_none(), "{a:?}");
    };
    let line = |t: &str| format!("{}\n", serde_json::json!({"type": "session_meta", "payload": {"id": "s1", "originator": "codex-tui", "text": t}}));
    hook(first, early, T0);
    if first == "session-start" {
        hook("prompt", early, T0 + 1);
    }
    std::fs::write(&p, line("one") + &line("two")).unwrap();
    // the hook that first sees the file, then more input before Stop
    hook("prompt", Some(&p), T0 + 2);
    let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
    std::io::Write::write_all(&mut f, line("three").as_bytes()).unwrap();
    drop(f);
    hook("stop", Some(&p), T0 + 3);
    let (offset, pending, stored): (Option<i64>, bool, Option<String>) =
        l.core.conn().query_row("SELECT summary_offset, pending_ms IS NOT NULL, transcript_path FROM session WHERE session_id='s1'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    // each flow has its own folder: the stored path is this flow's own fixture, only then are the two flows' numbers compared
    assert_eq!(stored.as_deref(), Some(p.as_str()), "{first} {source} {named_early}");
    (offset, pending)
}

#[test]
fn a_candidate_leaves_the_offsets_and_pending_state_of_late_and_resumed_sessions_as_they_were() {
    for (first, source) in [("session-start", "startup"), ("session-start", "resume"), ("prompt", "startup")] {
        let with = late_flow(first, source, true);
        let without = late_flow(first, source, false);
        assert_eq!(with, without, "{first} {source}: naming the path early changes nothing the summary uses");
        assert!(with.1, "{first} {source}: a Stop with the file there leaves the summary pending after Stop");
        // a new conversation reads from its start; a resumed or late-registered one starts after the history seen when it first had the file
        let line_len = serde_json::json!({"type": "session_meta", "payload": {"id": "s1", "originator": "codex-tui", "text": "one"}}).to_string().len() as i64 + 1;
        let expected = if source == "startup" && first == "session-start" { 0 } else { 2 * line_len };
        assert_eq!(with.0, Some(expected), "{first} {source}");
    }
}

// ---- one comparison of paths everywhere ----

#[test]
fn path_spellings_agree_by_unicode_case_slashes_and_prefix_in_every_comparison() {
    let k = evidence::path_key;
    assert_eq!(k(r"C:\Users\Éclair\Ünï.JSONL"), k("c:/users//éclair/ünï.jsonl"), "non-ASCII case and slash aliases");
    assert_eq!(k(r"\\?\C:\a\b.jsonl"), k(r"C:\a\b.jsonl"));
    assert_ne!(k(r"C:\a\b.jsonl"), k(r"C:\a\c.jsonl"));
    assert_ne!(k(r"C:\é\b.jsonl"), k(r"C:\e\b.jsonl"), "an accent is no case");
    // another session offering the same file in another spelling voids the offer
    let reg = Candidates::default();
    reg.set("codex", "s1", 1, Some(r"C:\Éclair\a.jsonl".into()));
    assert!(reg.holds("codex", "s1", 1, r"C:\Éclair\a.jsonl"));
    reg.set("codex", "s2", 1, Some("c:/éclair/A.JSONL".into()));
    assert!(!reg.holds("codex", "s1", 1, r"C:\Éclair\a.jsonl"));
    // a stored path of another session, in another spelling, is taken; a session's own never is
    let r = Rig::new();
    r.d.conn.execute("UPDATE session SET transcript_path=?1 WHERE session_id='s2'", [r"C:\Éclair\a.jsonl"]).unwrap();
    assert!(evidence::path_taken(&r.d.conn, "codex", "s1", "c:/éclair/A.JSONL").unwrap());
    assert!(!evidence::path_taken(&r.d.conn, "codex", "s2", "c:/éclair/A.JSONL").unwrap());
    assert!(!evidence::path_taken(&r.d.conn, "codex", "s1", r"C:\Éclair\b.jsonl").unwrap());
}

#[test]
fn a_candidate_spelled_in_another_case_and_with_slashes_is_the_same_file_to_the_handle_check() {
    let t = TempDir::new("p8au");
    let reg = Arc::new(Candidates::default());
    let dir = t.path().join("Éclair");
    std::fs::create_dir(&dir).unwrap();
    codex_file(&dir.join("a.jsonl"), "s1");
    let spelled = format!("{}/éclair/a.jsonl", t.path().to_string_lossy().replace('\\', "/"));
    assert_eq!(check(candidate(&reg, "s1", 1, Path::new(&spelled))), "strong");
    let other = format!("{}/éclair2/a.jsonl", t.path().to_string_lossy().replace('\\', "/"));
    assert_eq!(check(candidate(&reg, "s1", 1, Path::new(&other))), "no_transcript");
}

#[test]
fn a_database_error_while_the_transaction_rechecks_a_candidate_is_an_error_not_an_ordinary_fallback() {
    let mut r = Rig::new();
    // a stored path that is not text: the scan of the other sessions' paths cannot read it
    r.d.conn.execute("UPDATE session SET transcript_path=X'00' WHERE session_id='s2'", []).unwrap();
    let p = r.proof();
    let g = gs("main", Some('a'));
    let o = origin(Trust::Agent, "s1", &g);
    let d = policy::DecisionInput { topic_key: "t", title: "T", body: "body", evidence: None, expected_revision: Some(0), event_id: None };
    let it = Intent { standing: Some(true), expected_state: Some("none"), proof: Some(&p), observed: None };
    assert!(policy::write_decision_as(&mut r.d.conn, &o, &d, &it, &Settings::default(), T0 + 1).is_err());
    assert_eq!(r.d.conn.query_row("SELECT count(*) FROM memory", [], |x| x.get::<_, i64>(0)).unwrap(), 0, "nothing written");
}
