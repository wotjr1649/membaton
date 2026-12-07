mod common;
use common::*;
use membaton::policy::{self, Outcome, Trust};
use membaton::scope::{self, BindError, Git, GitState, HookCall, Host, RegisterError, Scoper};
use std::path::Path;
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;

fn scoper(home: &Path) -> Scoper {
    Scoper::new(Git::new("git"), home)
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn scope_id_normalization_table() {
    let id = scope::scope_id;
    // case and drive letter
    assert_eq!(id("Z:/NoSuch/Proj"), id("z:/nosuch/proj"));
    assert_eq!(id("Z:/NoSuch/Proj"), id("z:\\NOSUCH\\Proj\\"));
    assert!(scope::display_path("z:\\a\\b").starts_with("Z:/a/b"));
    // verbatim prefix removed by dunce
    assert_eq!(id("\\\\?\\Z:\\NoSuch\\Proj"), id("Z:/NoSuch/Proj"));
    // Korean and spaces, NFC and NFD
    let nfc = "Z:/작업 폴더/한글 경로";
    let nfd: String = nfc.nfd().collect();
    assert_ne!(nfc, nfd);
    assert_eq!(id(nfc), id(&nfd));
    // different paths differ; the id is 16 bytes in hex
    assert_ne!(id("Z:/a"), id("Z:/b"));
    assert_eq!(id("Z:/a").len(), 32);
    assert!(id("Z:/a").bytes().all(|b| b.is_ascii_hexdigit()));
}

#[test]
fn git_repository_with_korean_and_space_path() {
    let t = TempDir::new("scope");
    let repo = t.path().join("한글 경로 repo");
    new_repo(&repo);
    std::fs::create_dir_all(repo.join("sub dir")).unwrap();
    let sc = scoper(&t.path().join("home"));
    let a = sc.identify(&s(&repo)).unwrap();
    let b = sc.identify(&s(&repo.join("sub dir"))).unwrap();
    assert_eq!(a, b);
    assert!(a.git);
    assert!(a.project_path.ends_with("/.git"), "{}", a.project_path);
    assert!(a.worktree_path.ends_with("/한글 경로 repo"), "{}", a.worktree_path);
    assert_eq!(a.worktree_id, scope::scope_id(&a.worktree_path));
    assert_ne!(a.project_id, a.worktree_id);
}

#[test]
fn linked_worktree_shares_the_project_id() {
    let t = TempDir::new("scope");
    let main = t.path().join("main");
    new_repo(&main);
    let wt = t.path().join("wt two");
    git(&main, &["worktree", "add", "-q", &s(&wt), "-b", "feature"]);
    let sc = scoper(&t.path().join("home"));
    let (a, b) = (sc.identify(&s(&main)).unwrap(), sc.identify(&s(&wt)).unwrap());
    assert_eq!(a.project_id, b.project_id);
    assert_ne!(a.worktree_id, b.worktree_id);
}

#[test]
fn non_git_folder_uses_the_membaton_marker() {
    let t = TempDir::new("scope");
    let plain = t.path().join("plain");
    std::fs::create_dir_all(plain.join("deep/er")).unwrap();
    let sc = scoper(&t.path().join("home"));
    assert_eq!(sc.identify(&s(&plain.join("deep/er"))), None);
    // a folder named .membaton (like the home ~/.membaton) is no marker
    std::fs::create_dir_all(plain.join("deep/.membaton")).unwrap();
    assert_eq!(scoper(&t.path().join("home")).identify(&s(&plain.join("deep/er"))), None);
    std::fs::write(plain.join(".membaton"), "").unwrap();
    let sc = scoper(&t.path().join("home"));
    let a = sc.identify(&s(&plain.join("deep/er"))).unwrap();
    assert!(!a.git);
    assert!(a.worktree_path.ends_with("/plain"));
    assert_eq!(sc.state(&a.worktree_path), GitState::no_git());
    assert_eq!(GitState::no_git().branch, "(none)");
}

#[test]
fn home_folder_and_drive_root_are_refused() {
    let t = TempDir::new("scope");
    let home = t.path().join("home");
    std::fs::create_dir_all(home.join("x")).unwrap();
    std::fs::write(home.join(".membaton"), "").unwrap();
    let sc = scoper(&home);
    assert_eq!(sc.identify(&s(&home)), None);
    assert_eq!(sc.identify(&s(&home.join("x"))), None); // the marker found is the home folder's
    // a Git repository at the home folder is refused too
    let home2 = t.path().join("home2");
    new_repo(&home2);
    assert_eq!(scoper(&home2).identify(&s(&home2)), None);
    assert!(sc.refused("C:/"));
    assert!(sc.refused(&scope::display_path(&s(&home))));
    assert!(!sc.refused("C:/work"));
    assert_eq!(sc.identify("C:\\"), None);
}

#[test]
fn result_is_cached_per_path_string() {
    let t = TempDir::new("scope");
    let plain = t.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join(".membaton"), "").unwrap();
    let sc = scoper(&t.path().join("home"));
    let a = sc.identify(&s(&plain)).unwrap();
    std::fs::remove_file(plain.join(".membaton")).unwrap();
    assert_eq!(sc.identify(&s(&plain)), Some(a));
    assert_eq!(scoper(&t.path().join("home")).identify(&s(&plain)), None);
}

#[test]
fn branch_head_detached_and_unknown() {
    let t = TempDir::new("scope");
    let repo = t.path().join("r");
    new_repo(&repo);
    let g = Git::new("git");
    let st = g.state(&repo);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    assert_eq!(st, GitState { branch: "main".into(), head_sha: Some(head.clone()) });
    assert_eq!(g.branch(&repo), GitState { branch: "main".into(), head_sha: None }, "the branch alone, no HEAD");
    git(&repo, &["checkout", "-q", "--detach"]);
    assert_eq!(g.state(&repo).branch, format!("(detached@{})", &head[..7]));
    assert_eq!(g.branch(&repo), g.state(&repo), "a detached HEAD reads HEAD as well");
    // empty repository and a folder that is not a repository
    let empty = t.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    git(&empty, &["init", "-q"]);
    assert_eq!(g.state(&empty), GitState::unknown());
    assert_eq!(g.state(&t.path().join("nothing")), GitState::unknown());
    assert_eq!(g.branch(&t.path().join("nothing")), GitState::unknown());
    assert_eq!(GitState::unknown().branch, "(unknown)");
}

#[cfg(windows)]
#[test]
fn git_is_killed_after_its_time_limit() {
    let t = TempDir::new("scope");
    let slow = t.path().join("slow-git.bat");
    std::fs::write(&slow, "@ping -n 6 127.0.0.1 >nul\r\n").unwrap();
    let g = Git::new(&slow);
    assert_eq!(g.timeout, Duration::from_secs(2));
    let start = Instant::now();
    assert_eq!(g.state(t.path()), GitState::unknown());
    let took = start.elapsed();
    assert!(took >= Duration::from_secs(2) && took < Duration::from_millis(4500), "{took:?}");
}

struct Fixture {
    db: Db,
    t: TempDir,
    sc: Scoper,
}

fn fixture() -> Fixture {
    let t = TempDir::new("bind");
    new_repo(&t.path().join("main"));
    git(&t.path().join("main"), &["worktree", "add", "-q", &s(&t.path().join("wt")), "-b", "feature"]);
    new_repo(&t.path().join("other"));
    let sc = scoper(&t.path().join("home"));
    Fixture { db: db(), t, sc }
}

impl Fixture {
    fn p(&self, name: &str) -> String {
        s(&self.t.path().join(name))
    }
    fn claude(&mut self, sid: &str, project_dir: Option<&str>, cwd: &str, parent: (i64, i64)) -> Result<scope::Registered, RegisterError> {
        let call = HookCall { host: Host::Claude, session_id: sid, cwd, claude_project_dir: project_dir, parent: Some(parent), clear_host: false };
        scope::register(&mut self.db.conn, &self.sc, &call, T0)
    }
}

#[test]
fn session_project_is_fixed_and_only_a_worktree_move_is_reflected() {
    let mut f = fixture();
    let (main, wt, other) = (f.p("main"), f.p("wt"), f.p("other"));
    let r = f.claude("s1", Some(&main), &main, (100, 1)).unwrap();
    assert!(r.new && r.ignored_cwd.is_none());
    let first = r.session;
    let main_scope = f.sc.identify(&main).unwrap();
    assert_eq!((first.project_id.as_str(), first.worktree_id.as_str()), (main_scope.project_id.as_str(), main_scope.worktree_id.as_str()));
    assert_eq!(r.start_git, Some(GitState { branch: "main".into(), head_sha: None }), "the start reads the branch alone");
    // the model moved into the linked worktree: only worktree_id changes
    let r = f.claude("s1", Some(&main), &wt, (100, 1)).unwrap();
    assert!(!r.new);
    assert_eq!(r.session.project_id, first.project_id);
    assert_eq!(r.session.worktree_id, f.sc.identify(&wt).unwrap().worktree_id);
    assert!(r.session.hook_seq > first.hook_seq);
    // another repository (and a changed CLAUDE_PROJECT_DIR) is ignored and reported for the log
    let r = f.claude("s1", Some(&other), &other, (100, 1)).unwrap();
    assert_eq!(r.ignored_cwd.as_deref(), Some(other.as_str()));
    assert_eq!(r.session.project_id, first.project_id);
    assert_eq!(r.session.worktree_id, f.sc.identify(&wt).unwrap().worktree_id);
    // a path with no scope is ignored too
    let r = f.claude("s1", None, &f.p("home"), (100, 1)).unwrap();
    assert!(r.ignored_cwd.is_some());
    assert_eq!(r.session.project_id, first.project_id);
}

#[test]
fn claude_does_not_register_without_claude_project_dir() {
    let mut f = fixture();
    let main = f.p("main");
    assert!(matches!(f.claude("s1", None, &main, (1, 1)), Err(RegisterError::NoProjectDir)));
    assert!(scope::load_session(&f.db.conn, Host::Claude, "s1").unwrap().is_none());
    // Codex anchors on cwd
    let call = HookCall { host: Host::Codex, session_id: "c1", cwd: &main, claude_project_dir: None, parent: None, clear_host: false };
    let r = scope::register(&mut f.db.conn, &f.sc, &call, T0).unwrap();
    assert_eq!(r.session.project_id, f.sc.identify(&main).unwrap().project_id);
    let call = HookCall { host: Host::Codex, session_id: "c2", cwd: &f.p("home"), claude_project_dir: None, parent: None, clear_host: false };
    assert!(matches!(scope::register(&mut f.db.conn, &f.sc, &call, T0), Err(RegisterError::NoScope)));
}

#[test]
fn claude_mcp_call_binds_to_the_exact_session_by_process_key() {
    let mut f = fixture();
    let main = f.p("main");
    f.claude("s1", Some(&main), &main, (100, 1)).unwrap();
    f.claude("s2", Some(&main), &main, (200, 2)).unwrap();
    let all = |_: i64, _: i64| true;
    let bind = |f: &Fixture, h: &str| scope::bind(&f.db.conn, Some(h), None, &all).map(|s| s.session_id);
    assert_eq!(bind(&f, "555.9;100.1;7.7").unwrap(), "s1");
    assert_eq!(bind(&f, "200.2").unwrap(), "s2");
    assert_eq!(bind(&f, "200.2;100.1").unwrap(), "s2"); // nearest ancestor wins
    assert!(matches!(bind(&f, "100.999"), Err(BindError::SessionNotRegistered))); // creation time differs
    assert!(matches!(bind(&f, "garbage"), Err(BindError::SessionNotRegistered)));
    let dead = |pid: i64, _: i64| pid != 100;
    assert!(matches!(scope::bind(&f.db.conn, Some("100.1"), None, &dead), Err(BindError::SessionNotRegistered)));
    assert_eq!(scope::bind(&f.db.conn, Some("100.1;200.2"), None, &dead).unwrap().session_id, "s2");
    // /clear: a new session in the same Claude process; the largest hook_seq wins
    f.claude("s3", Some(&main), &main, (100, 1)).unwrap();
    assert_eq!(bind(&f, "100.1").unwrap(), "s3");
    f.claude("s1", Some(&main), &main, (100, 1)).unwrap();
    assert_eq!(bind(&f, "100.1").unwrap(), "s1");
    // no identity at all; an unregistered Codex session
    assert!(matches!(scope::bind(&f.db.conn, None, None, &all), Err(BindError::NoIdentity)));
    assert!(matches!(scope::bind(&f.db.conn, None, Some("nope"), &all), Err(BindError::SessionNotRegistered)));
    // more than 8 ancestors is malformed
    let nine = ["1.1"; 9].join(";");
    assert!(scope::parse_host_process(&nine).is_none());
    assert_eq!(scope::parse_host_process("1.2;3.4"), Some(vec![(1, 2), (3, 4)]));
}

#[test]
fn writes_from_two_claude_sessions_of_one_project_do_not_mix() {
    let mut f = fixture();
    let (main, wt) = (f.p("main"), f.p("wt"));
    f.claude("s1", Some(&main), &main, (100, 1)).unwrap();
    f.claude("s2", Some(&main), &wt, (200, 2)).unwrap();
    let all = |_: i64, _: i64| true;
    let mut ids = Vec::new();
    for (header, goal) in [("100.1", "goal of s1"), ("200.2", "goal of s2")] {
        let ses = scope::bind(&f.db.conn, Some(header), None, &all).unwrap();
        let path = scope::worktree_path(&f.db.conn, &ses.worktree_id).unwrap().unwrap();
        let state = f.sc.state(&path);
        let o = policy::Origin {
            project_id: &ses.project_id,
            worktree_id: &ses.worktree_id,
            host: "claude",
            session_id: Some(&ses.session_id),
            trust: Trust::Agent,
            git: &state,
            daemon_token: None,
        };
        let out = policy::write_checkpoint(&mut f.db.conn, &o, &cp(goal, &[]), &Default::default(), T0).unwrap();
        let Outcome::Written { id, .. } = out else { panic!("{out:?}") };
        ids.push((id, ses));
    }
    for (id, ses) in &ids {
        let r = policy::row_any(&f.db.conn, &ses.project_id, *id).unwrap().unwrap();
        assert_eq!(r.session_id.as_deref(), Some(ses.session_id.as_str()));
        assert_eq!(r.worktree_id.as_deref(), Some(ses.worktree_id.as_str()));
    }
    assert_ne!(ids[0].1.worktree_id, ids[1].1.worktree_id);
    let r = policy::row_any(&f.db.conn, &ids[1].1.project_id, ids[1].0).unwrap().unwrap();
    assert_eq!(r.branch.as_deref(), Some("feature"));
}
