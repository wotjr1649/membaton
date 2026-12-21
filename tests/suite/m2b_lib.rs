//! M2b library pieces without the daemon: process liveness, the git executable choice, the
//! token in the write path, the reindex, the source_ids limit, the nonce, the hooks' git use.
use crate::common;

use common::*;
use membaton::git;
use membaton::handoff::{self, Section};
use membaton::policy::{self, Origin, Trust};
use membaton::scope::{Git, Scoper};
use membaton::{db, proc, search};
use std::path::{Path, PathBuf};

fn real_git() -> PathBuf {
    let reg = git::registry_install_path().expect("Git for Windows is registered under HKLM\\SOFTWARE\\GitForWindows on this machine");
    git::choose_git(Some(&reg), None).expect("cmd\\git.exe exists under the registry install path")
}

#[test]
fn process_creation_time_and_liveness() {
    let me = i64::from(std::process::id());
    let ct = proc::creation_time(me).unwrap();
    // FILETIME ticks (100 ns) since 1601: this process started within the last day
    let unix_ms = ct / 10_000 - 11_644_473_600_000;
    let now = membaton::auth::now_ms();
    assert!((now - 86_400_000..=now).contains(&unix_ms), "{unix_ms} vs {now}");
    assert!(proc::is_alive(me, ct));
    assert!(!proc::is_alive(me, ct + 1), "another creation time is another process");
    assert!(!proc::is_alive(me, ct - 1));
    for pid in [0, -5, 4_000_000_000_i64, 99_999_999] {
        assert_eq!(proc::creation_time(pid), None, "{pid}");
        assert!(!proc::is_alive(pid, ct), "{pid}");
    }
}

#[test]
fn git_is_found_through_the_registry_and_through_git_path() {
    let reg = git::registry_install_path().expect("Git for Windows is registered on this machine");
    let from_reg = git::choose_git(Some(&reg), None).unwrap();
    assert!(from_reg.ends_with("cmd\\git.exe") && from_reg.is_file(), "{from_reg:?}");
    // the registry value given as none: git.path (a file) is used
    assert_eq!(git::choose_git(None, from_reg.to_str()), Some(from_reg.clone()));
    // the registry wins when both exist
    let other = std::env::current_exe().unwrap();
    assert_eq!(git::choose_git(Some(&reg), other.to_str()), Some(from_reg.clone()));
    // a registry value is used only if its cmd\git.exe exists
    assert_eq!(git::choose_git(Some("C:\\no\\such\\folder"), from_reg.to_str()), Some(from_reg.clone()));
    assert_eq!(git::choose_git(Some("C:\\no\\such\\folder"), None), None);
    // git.path is a file only
    let dir = TempDir::new("gp");
    assert_eq!(git::choose_git(None, dir.path().to_str()), None);
    assert_eq!(git::choose_git(None, Some("C:\\no\\such\\git.exe")), None);
    assert_eq!(git::choose_git(None, None), None);
    // the chosen git runs
    let repo = dir.path().join("r");
    new_repo(&repo);
    assert!(matches!(Git::new(&from_reg).locate(&repo), membaton::scope::Located::Repo(..)));
}

#[test]
fn without_any_git_scopes_are_unavailable_but_the_marker_lookup_works() {
    let dir = TempDir::new("nogit");
    let repo = dir.path().join("r");
    new_repo(&repo);
    let none = Git::new(PathBuf::new());
    assert!(none.locate(&repo) == membaton::scope::Located::NotRepo && none.run(&repo, &["status"]).is_none(), "no git: the marker decides");
    let sc = Scoper::new(none, dir.path().join("home"));
    assert!(sc.identify(&repo.to_string_lossy()).is_none(), "a Git scope needs git");
    let marked = dir.path().join("marked");
    std::fs::create_dir_all(marked.join("sub/.membaton")).unwrap();
    assert!(sc.identify(&marked.join("sub").to_string_lossy()).is_none(), "a .membaton folder is no marker");
    std::fs::write(marked.join(".membaton"), "").unwrap();
    let s = sc.identify(&marked.join("sub").to_string_lossy()).unwrap();
    assert!(!s.git);
}

const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn the_daemon_token_is_redacted_from_stored_writes() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let o = Origin { daemon_token: Some(SECRET), ..origin(Trust::Agent, "s", &g) };
    let ev = serde_json::json!({"k": format!("v {SECRET}")});
    let input = policy::DecisionInput { topic_key: "t", title: &format!("a {SECRET}"), body: &format!("b {SECRET} c"), evidence: Some(&ev), expected_revision: None, event_id: None };
    let (id, _) = written(policy::write_decision(&mut d.conn, &o, &input, &Default::default(), T0).unwrap());
    let r = row(&d.conn, id);
    let all = format!("{} {} {:?}", r.title, r.body, r.evidence);
    assert!(!all.contains(SECRET) && all.contains("[REDACTED]"), "{all}");
    // the document is the other write path of an agent: its goal and every item are redacted as the decision was
    let who = handoff::Who { actor: handoff::Actor::Agent, host: "codex", session: Some("s") };
    let all = |t: &'static str| vec![(Section::Changed, t), (Section::Agreed, t), (Section::Tried, t), (Section::Open, t), (Section::Next, t)];
    let ctx = |token| handoff::Ctx { token, language: None, retention_ms: 30 * D };
    let edit = handoff::Edit { goal: Some(SECRET), add: all(SECRET), remove: vec![], event_id: None };
    let done = handoff::edit(&mut d.conn, "p", "w", &who, &edit, &ctx(Some(SECRET)), T0).unwrap();
    assert!(matches!(done.outcome, handoff::Outcome::Applied { .. }), "{:?}", done.outcome);
    let stored = handoff::load(&d.conn, "p", "w").unwrap().unwrap();
    assert_eq!(stored.section(Section::Next).count(), 1);
    let shown = format!("{} {}", stored.goal, stored.render());
    assert!(!shown.contains(SECRET) && shown.contains("[REDACTED]"), "{shown}");
    let items: Vec<String> = d.conn.prepare("SELECT text FROM handoff_item").unwrap().query_map([], |x| x.get(0)).unwrap().map(Result::unwrap).collect();
    assert!(items.len() == 5 && items.iter().all(|t| !t.contains(SECRET)), "{items:?}");
    // negative control: without the token (the CLI path) the same value is stored, so the token option is what redacts it
    let o2 = Origin { daemon_token: None, ..origin(Trust::Agent, "s", &g) };
    let plain = policy::DecisionInput { topic_key: "t2", title: "x", body: &format!("b {SECRET} c"), evidence: None, expected_revision: None, event_id: None };
    let (pid, _) = written(policy::write_decision(&mut d.conn, &o2, &plain, &Default::default(), T0).unwrap());
    assert!(row(&d.conn, pid).body.contains(SECRET));
    let other = handoff::edit(&mut d.conn, "p", "w2", &who, &edit, &ctx(None), T0).unwrap();
    assert!(matches!(other.outcome, handoff::Outcome::Applied { .. }), "{:?}", other.outcome);
    assert!(handoff::load(&d.conn, "p", "w2").unwrap().unwrap().goal.contains(SECRET), "the token option is what redacts a document too");
}

#[test]
fn reindex_rebuilds_norm_text_and_keeps_json_keys_out_of_fts_text() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let o = origin(Trust::Agent, "s", &g);
    let (did, _) = written(policy::write_decision(&mut d.conn, &o, &dec("dec", "Decision Title"), &Default::default(), T0).unwrap());
    // an old checkpoint row (nothing writes one any more, but its row stays readable and searchable, so its index must survive a reindex)
    let cid = Legacy { changed: &["Alpha Edit"], why: "Because", open: &["Pending Item"], next: &["Following Step"], ..Legacy::new("s", "Checkpoint Goal", &[]) }.seed(&d.conn, T0);
    // the seed leaves `verified` empty and indexes no line for it; the retired writer had one, so the row is made whole as it wrote it: the body holds
    // every field and the index text is the goal, then changed, why, verified, open and next
    let body = serde_json::json!({"changed": ["Alpha Edit"], "why": "Because", "verified": ["cargo test passes"], "open": ["Pending Item"], "next": ["Following Step"]});
    let (norm, fts) = search::index_row("Checkpoint Goal", "Alpha Edit\nBecause\ncargo test passes\nPending Item\nFollowing Step");
    d.conn.execute("UPDATE memory SET body=?2, norm_text=?3, fts_text=?4 WHERE id=?1", rusqlite::params![cid, body.to_string(), norm, fts]).unwrap();
    let texts = |c: &rusqlite::Connection| -> Vec<(i64, String, String)> {
        let mut st = c.prepare("SELECT id, norm_text, fts_text FROM memory ORDER BY id").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    };
    let written_texts = texts(&d.conn);
    let cp_fts = &written_texts.iter().find(|t| t.0 == cid).unwrap().2;
    for key in ["changed", "verified", "open", "next", "why"] {
        assert!(!cp_fts.split_whitespace().any(|w| w == key), "a JSON key {key} is not indexed: {cp_fts}");
    }
    d.conn.execute("UPDATE meta SET v='0' WHERE k='tokenizer_version'", []).unwrap();
    d.conn.execute("UPDATE memory SET fts_text='stale', norm_text='stale'", []).unwrap();
    assert!(db::reindex_if_stale(&mut d.conn).unwrap());
    assert_eq!(texts(&d.conn), written_texts, "norm_text and fts_text are exactly what a write made");
    let p = search::Params { project_id: "p", now_ms: T0, limit: 10 };
    let ids = |q: &str| search::search(&d.conn, q, &p).unwrap().iter().map(|h| h.id).collect::<Vec<_>>();
    assert_eq!(ids("alpha"), [cid]);
    assert_eq!(ids("verified"), Vec::<i64>::new(), "no hit on a JSON key");
    assert_eq!(ids("decision"), [did]);
    assert!(ids("stale").is_empty());
}

#[test]
fn the_nonce_comes_from_the_os_generator() {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sanitize.rs")).unwrap();
    assert!(!src.contains("RandomState"), "src/sanitize.rs must not use RandomState");
    let seen: std::collections::HashSet<String> = (0..200).map(|_| membaton::sanitize::nonce()).collect();
    assert_eq!(seen.len(), 200);
    for n in &seen {
        assert!(n.len() == 16 && n.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)), "{n}");
    }
    let block = membaton::sanitize::data_block("body");
    assert!(block.starts_with("<membaton-data nonce="));
}

/// A git stand-in: each call logs its arguments to `git.log`, then waits at a gate until the test has made sure the
/// database connection is free and opened the gate (`go`). git's own timeout is far past that wait for the connection,
/// so a connection held over git cannot be freed by git's timeout either.
struct Gate {
    log: PathBuf,
    go: PathBuf,
}

impl Gate {
    fn new(dir: &Path) -> (Gate, Git) {
        let (log, go, path) = (dir.join("git.log"), dir.join("go"), dir.join("gatedgit.cmd"));
        let script = format!(
            "@echo %* >> \"{log}\"\r\n:gate\r\n@if exist \"{go}\" goto run\r\n@ping -n 2 127.0.0.1 >nul\r\n@goto gate\r\n:run\r\n@del \"{go}\"\r\n@\"{git}\" %*\r\n",
            log = log.display(),
            go = go.display(),
            git = real_git().display()
        );
        std::fs::write(&path, script).unwrap();
        (Gate { log, go }, Git { path, timeout: std::time::Duration::from_secs(300) })
    }

    /// The git calls so far, without `-C <path>` and quotes.
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log).unwrap_or_default().lines().map(|l| l.split(" -C ").nth(1).unwrap_or(l).split_once(' ').map_or("", |x| x.1).trim().replace('"', "")).collect()
    }

    /// Runs `hook` on its own thread. While each git call it makes waits at the gate, the connection must be free;
    /// then `at_gate` runs with the call and the gate opens.
    fn run(&self, core: &std::sync::Arc<membaton::core::Core>, r: membaton::hook::HookRequest, mut at_gate: impl FnMut(&str)) -> membaton::hook::HookResponse {
        use std::time::Duration;
        let c = core.clone();
        let t = std::thread::spawn(move || c.hook(membaton::scope::Host::Codex, &r));
        let mut released = self.calls().len();
        while !t.is_finished() {
            if let Some(call) = self.calls().get(released).cloned() {
                let (c, (tx, rx)) = (core.clone(), std::sync::mpsc::channel());
                std::thread::spawn(move || {
                    drop(c.conn());
                    tx.send(())
                });
                assert!(rx.recv_timeout(Duration::from_secs(60)).is_ok(), "the connection is held while git {call} runs");
                at_gate(&call);
                released += 1;
                std::fs::write(&self.go, "").unwrap();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        t.join().unwrap()
    }
}

fn gated_core(dir: &TempDir) -> (Gate, std::sync::Arc<membaton::core::Core>) {
    let db_dir = dir.path().join("db");
    std::fs::create_dir_all(&db_dir).unwrap();
    let (gate, git) = Gate::new(dir.path());
    (gate, std::sync::Arc::new(membaton::core::Core::open(&db_dir, "t".repeat(64), Default::default(), git, dir.path().join("home")).unwrap()))
}

fn hook_req(event: &str, cwd: &Path) -> membaton::hook::HookRequest {
    membaton::hook::HookRequest { host: "codex".into(), event: event.into(), session_id: "s1".into(), cwd: cwd.to_string_lossy().into_owned(), ..Default::default() }
}

#[test]
fn hooks_run_git_without_the_connection_and_no_more_than_needed() {
    // U25, U28: a new session's session-start runs two git commands (scope and branch), a Stop none, a
    // known session's session-start reads only the branch (and HEAD when detached); none with the connection held
    let dir = TempDir::new("hookgit");
    let repo = dir.path().join("r");
    new_repo(&repo);
    let (gate, core) = gated_core(&dir);
    gate.run(&core, hook_req("session-start", &repo), |_| {});
    assert_eq!(gate.calls(), ["rev-parse --path-format=absolute --show-toplevel --git-common-dir", "symbolic-ref --short -q HEAD"]);
    std::fs::write(repo.join("new.txt"), "work").unwrap();
    let stop = gate.run(&core, hook_req("stop", &repo), |_| {});
    assert_eq!(stop.output, "", "{stop:?}");
    assert_eq!(gate.calls().len(), 2, "Stop runs no git");
    // a known session's session-start (resume, clear, compact) on a detached HEAD
    common::git(&repo, &["checkout", "-q", "--detach"]);
    gate.run(&core, hook_req("session-start", &repo), |_| {});
    assert_eq!(gate.calls()[2..], ["symbolic-ref --short -q HEAD", "rev-parse HEAD"]);
}

#[test]
fn a_session_gone_after_the_hooks_check_is_looked_up_again_without_the_connection() {
    // U25: the hook found the session known, so it looked up only its new cwd; the session is deleted (as by prune)
    // while that git call runs, so registration needs a new session's fresh lookup and branch, also without the connection
    let dir = TempDir::new("hookgone");
    let repo = dir.path().join("r");
    new_repo(&repo);
    let sub = repo.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let (gate, core) = gated_core(&dir);
    gate.run(&core, hook_req("session-start", &repo), |_| {});
    let session = || core.conn().query_row("SELECT count(*) FROM session WHERE session_id='s1'", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(session(), 1);
    let mut deleted = false;
    let out = gate.run(&core, hook_req("session-start", &sub), |_| {
        if !deleted {
            core.conn().execute("DELETE FROM session WHERE session_id='s1'", []).unwrap();
            deleted = true;
        }
    });
    assert!(out.log.is_none(), "{out:?}");
    let scope = "rev-parse --path-format=absolute --show-toplevel --git-common-dir";
    assert_eq!(gate.calls()[2..], [scope, scope, "symbolic-ref --short -q HEAD"], "the cwd's lookup, then the new session's");
    assert_eq!(session(), 1, "registered again");
}
