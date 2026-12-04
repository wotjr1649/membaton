//! M2b library pieces without the daemon: process liveness, the git executable choice, the
//! merge-base cache, the token in the write path, the reindex, the source_ids limit, the nonce.
mod common;

use common::*;
use membaton::git::{self, MergeBaseCache};
use membaton::policy::{self, Origin, Outcome, Trust};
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
    assert!(Git::new(&from_reg).locate(&repo).is_some());
}

#[test]
fn without_any_git_scopes_are_unavailable_but_the_marker_lookup_works() {
    let dir = TempDir::new("nogit");
    let repo = dir.path().join("r");
    new_repo(&repo);
    let none = Git::new(PathBuf::new());
    assert!(none.locate(&repo).is_none() && none.run(&repo, &["status"]).is_none());
    let sc = Scoper::new(none, dir.path().join("home"));
    assert!(sc.identify(&repo.to_string_lossy()).is_none(), "a Git scope needs git");
    let marked = dir.path().join("marked");
    std::fs::create_dir_all(marked.join("sub")).unwrap();
    std::fs::write(marked.join(".membaton"), "").unwrap();
    let s = sc.identify(&marked.join("sub").to_string_lossy()).unwrap();
    assert!(!s.git);
}

#[test]
fn merge_base_cache_reuses_answers_and_caches_every_exit_code() {
    let dir = TempDir::new("mb");
    let repo = dir.path().join("r");
    new_repo(&repo);
    let c1 = git(&repo, &["rev-parse", "HEAD"]);
    commit(&repo, "two");
    let c2 = git(&repo, &["rev-parse", "HEAD"]);
    let g = Git::new(real_git());
    let cache = MergeBaseCache::default();
    assert_eq!(cache.git_calls(), 0);
    assert!(cache.is_ancestor(&g, &repo, &c1, &c2));
    assert_eq!(cache.git_calls(), 1);
    for _ in 0..3 {
        assert!(cache.is_ancestor(&g, &repo, &c1, &c2));
    }
    assert_eq!(cache.git_calls(), 1, "the same (sha, HEAD) pair is not asked again");
    assert!(!cache.is_ancestor(&g, &repo, &c2, &c1), "the reverse pair is another key (exit code 1)");
    assert!(!cache.is_ancestor(&g, &repo, &c2, &c1));
    assert_eq!(cache.git_calls(), 2);
    // a sha that is not in the repository: exit code 128 is an answer and is cached
    let ghost = "a".repeat(40);
    assert!(!cache.is_ancestor(&g, &repo, &ghost, &c2));
    assert!(!cache.is_ancestor(&g, &repo, &ghost, &c2));
    assert_eq!(cache.git_calls(), 3);
    // a new HEAD is a new pair
    commit(&repo, "three");
    let c3 = git(&repo, &["rev-parse", "HEAD"]);
    assert!(cache.is_ancestor(&g, &repo, &c1, &c3));
    assert_eq!(cache.git_calls(), 4);
    // git that cannot answer (None) goes uncached
    let broken = Git::new(PathBuf::new());
    let c = MergeBaseCache::default();
    assert!(!c.is_ancestor(&broken, &repo, &c1, &c2));
    assert!(!c.is_ancestor(&broken, &repo, &c1, &c2));
    assert_eq!(c.git_calls(), 2, "an unanswered call is asked again");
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
    let (cid, _) = written(
        policy::write_checkpoint(
            &mut d.conn,
            &o,
            &policy::CheckpointInput { goal: SECRET, changed: &[SECRET], why: SECRET, verified: &[SECRET], open: &[SECRET], next: &[SECRET], source_ids: &[], event_id: None },
            &Default::default(),
            T0,
        )
        .unwrap(),
    );
    let r = row(&d.conn, cid);
    assert!(!format!("{} {}", r.title, r.body).contains(SECRET));
    let (norm, fts): (String, String) = d.conn.query_row("SELECT norm_text, fts_text FROM memory WHERE id=?1", [cid], |x| Ok((x.get(0)?, x.get(1)?))).unwrap();
    assert!(!norm.contains(SECRET) && !fts.contains(SECRET));
    // negative control: without the token (the CLI path) the same value is stored, so the token option is what redacts it
    let o2 = Origin { daemon_token: None, ..origin(Trust::Agent, "s", &g) };
    let plain = policy::DecisionInput { topic_key: "t2", title: "x", body: &format!("b {SECRET} c"), evidence: None, expected_revision: None, event_id: None };
    let (pid, _) = written(policy::write_decision(&mut d.conn, &o2, &plain, &Default::default(), T0).unwrap());
    assert!(row(&d.conn, pid).body.contains(SECRET));
}

#[test]
fn source_ids_hold_at_most_50() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let o = origin(Trust::Agent, "s", &g);
    let ids: Vec<i64> = (0..51).map(|i| written(policy::write_decision(&mut d.conn, &o, &dec(&format!("t{i}"), &format!("d{i}")), &Default::default(), T0).unwrap()).0).collect();
    let before: i64 = d.conn.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
    let out = policy::write_checkpoint(&mut d.conn, &o, &cp("too many", &ids), &Default::default(), T0).unwrap();
    assert!(matches!(&out, Outcome::Rejected(m) if m.contains("at most 50")), "{out:?}");
    assert_eq!(d.conn.query_row::<i64, _, _>("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap(), before, "nothing stored");
    let out = policy::write_checkpoint(&mut d.conn, &o, &cp("fifty", &ids[..50]), &Default::default(), T0).unwrap();
    assert!(matches!(out, Outcome::Written { .. }), "{out:?}");
}

#[test]
fn reindex_rebuilds_norm_text_and_keeps_json_keys_out_of_fts_text() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let o = origin(Trust::Agent, "s", &g);
    let (did, _) = written(policy::write_decision(&mut d.conn, &o, &dec("dec", "Decision Title"), &Default::default(), T0).unwrap());
    let cpi = policy::CheckpointInput { goal: "Checkpoint Goal", changed: &["Alpha Edit"], why: "Because", verified: &["cargo test passes"], open: &["Pending Item"], next: &["Following Step"], source_ids: &[], event_id: None };
    let (cid, _) = written(policy::write_checkpoint(&mut d.conn, &o, &cpi, &Default::default(), T0).unwrap());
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

#[test]
fn hooks_run_git_without_the_connection_and_no_more_than_needed() {
    // U25: a new session's session-start runs four git commands, a Stop two, none with the connection held
    use membaton::core::Core;
    use membaton::hook::HookRequest;
    use membaton::scope::Host;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    let dir = TempDir::new("hookgit");
    let repo = dir.path().join("r");
    new_repo(&repo);
    let (log, slow, db_dir) = (dir.path().join("git.log"), dir.path().join("slowgit.cmd"), dir.path().join("db"));
    std::fs::create_dir_all(&db_dir).unwrap();
    // each git call takes about two seconds longer
    std::fs::write(&slow, format!("@echo %* >> \"{}\"\r\n@ping -n 3 127.0.0.1 >nul\r\n@\"{}\" %*\r\n", log.display(), real_git().display())).unwrap();
    let git = Git { path: slow, timeout: Duration::from_secs(10) };
    let core = Arc::new(Core::open(&db_dir, "t".repeat(64), Default::default(), git, dir.path().join("home")).unwrap());
    let req = |event: &str| HookRequest { host: "codex".into(), event: event.into(), session_id: "s1".into(), cwd: repo.to_string_lossy().into_owned(), ..Default::default() };
    let calls = || std::fs::read_to_string(&log).unwrap_or_default().lines().map(|l| l.split(" -C ").nth(1).unwrap_or(l).split_once(' ').map_or("", |x| x.1).trim().replace('"', "")).collect::<Vec<_>>();
    let run = |event: &'static str| {
        let (c, r) = (core.clone(), req(event));
        let t = std::thread::spawn(move || c.hook(Host::Codex, &r));
        let mut worst = Duration::ZERO;
        while !t.is_finished() {
            let t0 = Instant::now();
            drop(core.conn());
            worst = worst.max(t0.elapsed());
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(worst < Duration::from_millis(1000), "{event}: the connection was held {worst:?}");
        t.join().unwrap()
    };
    run("session-start");
    assert_eq!(calls(), ["rev-parse --path-format=absolute --show-toplevel --git-common-dir", "rev-parse HEAD", "symbolic-ref --short -q HEAD", "status --porcelain=v1 -z"]);
    std::fs::write(repo.join("new.txt"), "work").unwrap();
    let stop = run("stop");
    assert!(stop.output.contains("block"), "{stop:?}");
    assert_eq!(calls()[4..], ["rev-parse HEAD", "status --porcelain=v1 -z"]);
}
