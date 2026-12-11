mod common;
use common::*;
use membaton::policy::{self, Outcome, Trust};
use membaton::scope::{self, BindError, Git, GitState, HookCall, Host, RegisterError, Scoper};
use std::path::Path;
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;

fn scoper(home: &Path) -> Scoper {
    Scoper::new(loaded_git("git"), home)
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
    let g = loaded_git("git");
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
    // the home folder exists, so git answers "not a git repository" there and the home refusal decides
    std::fs::create_dir_all(t.path().join("home")).unwrap();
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
            daemon_token: None, language: None,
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

// ---- 0014 P1: git's three outcomes and fresh lookups (spec 2) ----

use membaton::core::Core;
use membaton::hook::HookRequest;
use membaton::scope::{Located, NoAnswer};
use membaton::settings::Settings;

/// A batch file standing in for git.
fn bat(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body.replace('\n', "\r\n")).unwrap();
    p
}

fn core_at(t: &TempDir, name: &str, g: Git) -> Core {
    let dir = t.path().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    Core::open(&dir, "t".repeat(64), Settings::default(), g, t.path().join("home")).unwrap()
}

fn codex(event: &str, sid: &str, cwd: &str) -> HookRequest {
    HookRequest { host: "codex".into(), event: event.into(), session_id: sid.into(), cwd: cwd.into(), ..Default::default() }
}

fn project_of(core: &Core, sid: &str) -> Option<String> {
    scope::load_session(&core.conn(), Host::Codex, sid).unwrap().map(|s| s.project_id)
}

#[test]
fn git_without_an_answer_gives_no_scope_below_a_marker() {
    let t = TempDir::new("noanswer");
    let parent = t.path().join("parent");
    std::fs::create_dir_all(&parent).unwrap();
    std::fs::write(parent.join(".membaton"), "").unwrap();
    // the user's and system git config stay out: a global safe.directory=* (as on CI runners) would let git answer
    let empty = t.path().join("empty.gitconfig");
    std::fs::write(&empty, "").unwrap();
    let owner = bat(t.path(), "owner.bat", &format!("@set GIT_CONFIG_NOSYSTEM=1\n@set GIT_CONFIG_GLOBAL={}\n@set GIT_TEST_ASSUME_DIFFERENT_OWNER=1\n@git %*\n", empty.display()));
    let malformed = bat(t.path(), "malformed.bat", "@echo only-one-line\n");
    // another project's two paths, then a third line: not git's two-line answer
    let other = t.path().join("other");
    new_repo(&other);
    let o = scope::display_path(&s(&other));
    let three = bat(t.path(), "three.bat", &format!("@echo {o}\n@echo {o}/.git\n@echo extra\n"));
    let zero = Git { path: "git".into(), timeout: Duration::ZERO };
    let cases = [
        ("timeout", zero, false),
        ("safe.directory", Git::new(&owner), false),
        ("broken .git", Git::new("git"), true),
        ("malformed", Git::new(&malformed), false),
        ("three lines", Git::new(&three), false),
    ];
    for (case, g, broken) in cases {
        let folder = parent.join(case.replace([' ', '.'], "_"));
        if broken {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(".git"), "not a gitfile").unwrap();
        } else {
            new_repo(&folder);
        }
        let path = s(&folder);
        assert_eq!(g.locate(&folder), Located::NoAnswer, "{case}");
        let mut core = core_at(&t, case, g);
        assert_eq!(core.scoper.fresh(&path), Err(NoAnswer), "{case}");
        assert_eq!(core.scoper.identify(&path), None, "{case}: no marker scope");
        let r = core.hook_at(Host::Codex, &codex("session-start", "s1", &path), T0);
        assert!(r.output.is_empty() && r.log.as_deref() == Some("scope unknown: git did not answer"), "{case}: no injection");
        assert_eq!(project_of(&core, "s1"), None, "{case}: not registered");
        // git answers again: the same Scoper finds the Git scope (nothing was cached) and a new session registers it
        core.scoper.git = loaded_git("git");
        if broken {
            std::fs::remove_file(folder.join(".git")).unwrap();
            new_repo(&folder);
        }
        let found = core.scoper.identify(&path).unwrap_or_else(|| panic!("{case}: a scope after recovery"));
        assert!(found.git && found.worktree_path.ends_with(&case.replace([' ', '.'], "_")), "{case}");
        let r = core.hook_at(Host::Codex, &codex("session-start", "s2", &path), T0);
        assert!(r.log.is_none(), "{case}: {:?}", r.log);
        assert_eq!(project_of(&core, "s2"), Some(found.project_id), "{case}");
    }
}

#[test]
fn a_plain_folder_and_a_missing_git_get_the_marker() {
    let t = TempDir::new("marker");
    let parent = t.path().join("parent");
    std::fs::create_dir_all(parent.join("plain/sub")).unwrap();
    std::fs::write(parent.join(".membaton"), "").unwrap();
    new_repo(&parent.join("repo"));
    let sc = scoper(&t.path().join("home"));
    assert_eq!(sc.git.locate(&parent.join("plain/sub")), Located::NotRepo);
    let m = sc.fresh(&s(&parent.join("plain/sub"))).unwrap().unwrap();
    assert!(!m.git && m.worktree_path.ends_with("/parent"));
    let none = Scoper::new(Git::new(t.path().join("no/such/git.exe")), t.path().join("home"));
    assert_eq!(none.git.locate(&parent.join("repo")), Located::NotRepo);
    assert_eq!(none.fresh(&s(&parent.join("repo"))).unwrap(), Some(m));
}

#[test]
fn new_sessions_and_memory_commands_see_a_boundary_created_later() {
    let t = TempDir::new("fresh");
    let parent = t.path().join("parent");
    let child = parent.join("child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(parent.join(".membaton"), "").unwrap();
    let core = core_at(&t, "db", loaded_git("git"));
    let path = s(&child);
    core.hook_at(Host::Codex, &codex("session-start", "a", &path), T0);
    let parent_project = project_of(&core, "a").unwrap();
    // the folder gets its own marker: new sessions with the same string and with an alias see it
    std::fs::write(child.join(".membaton"), "").unwrap();
    let own = core.scoper.fresh(&path).unwrap().unwrap();
    assert_ne!(own.project_id, parent_project);
    core.hook_at(Host::Codex, &codex("session-start", "b", &path), T0);
    core.hook_at(Host::Codex, &codex("session-start", "c", &format!("{path}\\.")), T0);
    assert_eq!((project_of(&core, "b"), project_of(&core, "c")), (Some(own.project_id.clone()), Some(own.project_id.clone())));
    // a memory command identifies afresh too
    let mut v = serde_json::json!({"cwd": path, "topic": "t", "title": "a title", "body": "a body"});
    core.admin_memory("decision-add", &v, T0).unwrap();
    let stored: String = core.conn().query_row("SELECT project_id FROM memory", [], |r| r.get(0)).unwrap();
    assert_eq!(stored, own.project_id);
    // the registered session keeps its project, also while its hooks race new sessions' registrations
    std::thread::scope(|sc| {
        sc.spawn(|| {
            for _ in 0..10 {
                core.hook_at(Host::Codex, &codex("prompt", "a", &path), T0);
            }
        });
        sc.spawn(|| {
            for i in 0..5 {
                core.hook_at(Host::Codex, &codex("session-start", &format!("n{i}"), &path), T0);
            }
        });
    });
    assert_eq!(project_of(&core, "a"), Some(parent_project));
    for i in 0..5 {
        assert_eq!(project_of(&core, &format!("n{i}")), Some(own.project_id.clone()), "n{i}");
    }
    // a nested repository
    new_repo(&child);
    core.hook_at(Host::Codex, &codex("session-start", "d", &path), T0);
    let repo = core.scoper.identify(&path).unwrap();
    assert!(repo.git);
    assert_eq!(project_of(&core, "d"), Some(repo.project_id.clone()));
    v["topic"] = serde_json::json!("u");
    core.admin_memory("decision-add", &v, T0).unwrap();
    let latest: String = core.conn().query_row("SELECT project_id FROM memory WHERE topic_key='u'", [], |r| r.get(0)).unwrap();
    assert_eq!(latest, repo.project_id);
}

#[test]
fn a_removed_marker_gives_the_next_boundary_or_none() {
    let t = TempDir::new("removed");
    let (grand, parent) = (t.path().join("grand"), t.path().join("grand/parent"));
    let x = parent.join("x");
    std::fs::create_dir_all(&x).unwrap();
    std::fs::write(grand.join(".membaton"), "").unwrap();
    std::fs::write(parent.join(".membaton"), "").unwrap();
    let core = core_at(&t, "db", loaded_git("git"));
    let path = s(&x);
    core.hook_at(Host::Codex, &codex("session-start", "a", &path), T0);
    let first = core.scoper.identify(&path).unwrap();
    assert!(first.worktree_path.ends_with("/parent"));
    std::fs::remove_file(parent.join(".membaton")).unwrap();
    core.hook_at(Host::Codex, &codex("session-start", "b", &path), T0);
    let above = core.scoper.identify(&path).unwrap();
    assert!(above.worktree_path.ends_with("/grand"), "{}", above.worktree_path);
    assert_eq!(project_of(&core, "b"), Some(above.project_id));
    assert_eq!(project_of(&core, "a"), Some(first.project_id), "a registered session keeps its project");
    std::fs::remove_file(grand.join(".membaton")).unwrap();
    let r = core.hook_at(Host::Codex, &codex("session-start", "c", &path), T0);
    assert!(r.log.unwrap().starts_with("no scope for the project path"));
    assert_eq!(project_of(&core, "c"), None);
    assert_eq!(core.scoper.identify(&path), None, "a fresh none removed the cached scope");
}

/// A git stand-in whose first call after `hold` appears runs git, writes `held` and answers only once `go` appears.
fn holding_git(dir: &Path) -> Git {
    let body = "@echo off\nif not exist \"%~dp0hold\" goto plain\nren \"%~dp0hold\" holding >nul 2>&1 || goto plain\n\
        git %* >\"%~dp0out.txt\" 2>\"%~dp0err.txt\"\nset rc=%errorlevel%\necho.>\"%~dp0held\"\n\
        :wait\nif exist \"%~dp0go\" goto done\nping -n 2 127.0.0.1 >nul\ngoto wait\n\
        :done\ntype \"%~dp0out.txt\"\ntype \"%~dp0err.txt\" 1>&2\nexit /b %rc%\n:plain\ngit %*\n";
    Git { path: bat(dir, "hold-git.bat", body), timeout: Duration::from_secs(60) }
}

fn await_file(p: &Path) {
    let t0 = Instant::now();
    while !p.exists() {
        assert!(t0.elapsed() < Duration::from_secs(30), "the held git call did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_older_lookup_never_overrides_a_newer_one() {
    let t = TempDir::new("generation");
    let stub = t.path().join("stub");
    std::fs::create_dir_all(&stub).unwrap();
    let sc = Scoper::new(holding_git(&stub), t.path().join("home"));
    let arm = || {
        for f in ["holding", "held", "go"] {
            let _ = std::fs::remove_file(stub.join(f));
        }
        std::fs::write(stub.join("hold"), "").unwrap();
    };
    // an older positive finishing after a newer none is dropped
    let f = t.path().join("f");
    new_repo(&f);
    let path = s(&f);
    arm();
    std::thread::scope(|scope| {
        let older = scope.spawn(|| sc.fresh(&path));
        await_file(&stub.join("held"));
        std::fs::rename(f.join(".git"), f.join("git-off")).unwrap();
        assert_eq!(sc.fresh(&path), Ok(None), "the newer lookup");
        std::fs::write(stub.join("go"), "").unwrap();
        assert!(older.join().unwrap().unwrap().is_some_and(|s| s.git), "the older lookup saw the repository");
    });
    assert_eq!(sc.identify(&path), None, "the newer none stays");
    // an older none finishing after a newer positive is dropped
    let g = t.path().join("g");
    std::fs::create_dir_all(&g).unwrap();
    let path = s(&g);
    arm();
    let newer = std::thread::scope(|scope| {
        let older = scope.spawn(|| sc.fresh(&path));
        await_file(&stub.join("held"));
        new_repo(&g);
        let newer = sc.fresh(&path).unwrap().unwrap();
        std::fs::write(stub.join("go"), "").unwrap();
        assert_eq!(older.join().unwrap(), Ok(None), "the older lookup saw no repository");
        newer
    });
    std::fs::rename(g.join(".git"), g.join("git-off")).unwrap();
    assert_eq!(sc.identify(&path), Some(newer), "the newer positive stays cached");
}

/// 0016 P0 row 7: the tick clears the found entries at once when no lookup is in flight; with one in flight, when the last
/// one ends, so a lookup in flight keeps its generation rule.
#[test]
fn found_entries_are_cleared_once_no_lookup_is_in_flight() {
    let t = TempDir::new("clear");
    let stub = t.path().join("stub");
    std::fs::create_dir_all(&stub).unwrap();
    let sc = Scoper::new(holding_git(&stub), t.path().join("home"));
    let (r1, r2) = (t.path().join("r1"), t.path().join("r2"));
    new_repo(&r1);
    new_repo(&r2);
    let found = sc.fresh(&s(&r1)).unwrap().unwrap();
    assert_eq!(sc.cache_len(), 2);
    sc.clear_found();
    assert_eq!(sc.cache_len(), 0, "nothing in flight: cleared at once");
    assert_eq!(sc.identify(&s(&r1)), Some(found), "looked up again");
    assert_eq!(sc.cache_len(), 2);
    std::fs::write(stub.join("hold"), "").unwrap();
    std::thread::scope(|scope| {
        let held = scope.spawn(|| sc.fresh(&s(&r2)));
        await_file(&stub.join("held"));
        sc.clear_found();
        assert_eq!(sc.cache_len(), 2, "kept while a lookup is in flight");
        std::fs::write(stub.join("go"), "").unwrap();
        assert!(held.join().unwrap().unwrap().is_some(), "the lookup in flight found its repository");
    });
    assert_eq!(sc.cache_len(), 0, "cleared when the last lookup ended");
}

#[test]
fn a_new_session_looks_up_one_path_string_once() {
    let t = TempDir::new("once");
    let repo = t.path().join("r");
    new_repo(&repo);
    let counting = bat(t.path(), "count.bat", "@echo %*>>\"%~dp0calls.txt\"\n@git %*\n");
    let sc = Scoper::new(Git::new(&counting), t.path().join("home"));
    let lookups = || std::fs::read_to_string(t.path().join("calls.txt")).unwrap_or_default().matches("--show-toplevel").count();
    let path = s(&repo);
    let call = HookCall { host: Host::Codex, session_id: "c", cwd: &path, claude_project_dir: None, parent: None, clear_host: false };
    scope::prepare(&sc, &call, true);
    assert_eq!(lookups(), 1, "Codex: the anchor is cwd");
    let call = HookCall { host: Host::Claude, claude_project_dir: Some(&path), ..call };
    scope::prepare(&sc, &call, true);
    assert_eq!(lookups(), 2, "Claude with CLAUDE_PROJECT_DIR equal to cwd");
    let sub = s(&repo.join("."));
    let call = HookCall { cwd: &sub, ..call };
    scope::prepare(&sc, &call, true);
    assert_eq!(lookups(), 4, "two strings, two lookups");
    scope::prepare(&sc, &call, false);
    assert_eq!(lookups(), 4, "a known session's cwd uses the cache");
}

#[test]
fn a_registering_hook_without_git_is_followed_by_a_registering_later_hook() {
    let t = TempDir::new("late");
    let repo = t.path().join("r");
    new_repo(&repo);
    let path = s(&repo);
    let mut core = core_at(&t, "db", Git { path: "git".into(), timeout: Duration::ZERO });
    let r = core.hook_at(Host::Codex, &codex("prompt", "s", &path), T0);
    assert!(r.output.is_empty() && r.log.as_deref() == Some("scope unknown: git did not answer"), "no injection, the scope log line");
    assert_eq!(project_of(&core, "s"), None);
    core.scoper.git = loaded_git("git");
    let r = core.hook_at(Host::Codex, &codex("prompt", "s", &path), T0 + 1000);
    assert!(r.log.is_none(), "{:?}", r.log);
    assert_eq!(project_of(&core, "s"), Some(core.scoper.identify(&path).unwrap().project_id));
}

#[test]
fn removals_are_not_kept_once_no_lookup_is_in_flight() {
    let t = TempDir::new("reclaim");
    let mut sc = Scoper::new(Git { path: "git".into(), timeout: Duration::ZERO }, t.path().join("home"));
    for i in 0..200 {
        let p = t.path().join(format!("f{i}"));
        std::fs::create_dir_all(&p).unwrap();
        assert_eq!(sc.fresh(&s(&p)), Err(NoAnswer));
    }
    assert_eq!(sc.cache_len(), 0, "200 sequential failures leave no entry");
    // found scopes stay (under the path string and the worktree path); a later failure removes only its own
    sc.git = loaded_git("git");
    let repo = t.path().join("r");
    new_repo(&repo);
    let found = sc.fresh(&s(&repo)).unwrap().unwrap();
    assert_eq!(sc.cache_len(), 2);
    sc.git.timeout = Duration::ZERO;
    assert_eq!(sc.fresh(&s(&repo)), Err(NoAnswer));
    assert_eq!(sc.cache_len(), 1, "the worktree path's entry stays");
    assert_eq!(sc.identify(&found.worktree_path), Some(found));
}

#[test]
fn a_lookup_that_panics_still_ends_its_flight() {
    let t = TempDir::new("unwind");
    let mut sc = Scoper::new(Git { path: "git".into(), timeout: Duration::ZERO }, t.path().join("home"));
    let boom = t.path().join("boom");
    std::fs::create_dir_all(&boom).unwrap();
    sc.panic_at = Some(s(&boom));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sc.fresh(&s(&boom))));
    assert!(r.is_err(), "the injected panic unwinds out of the lookup");
    for i in 0..20 {
        let p = t.path().join(format!("f{i}"));
        std::fs::create_dir_all(&p).unwrap();
        assert_eq!(sc.fresh(&s(&p)), Err(NoAnswer));
    }
    assert_eq!(sc.cache_len(), 0, "sequential failures after the panic leave no entry");
}


// ---- git on the runner (0016 spec 3, P0 row 4) ----

/// git's alias (repository-local config in a temporary repository, never the user's) starts a PowerShell grandchild that
/// records its pid and creation time and sleeps past the limit: the call gives no answer and leaves no survivor.
#[test]
fn a_git_alias_that_sleeps_past_the_limit_leaves_no_survivor() {
    let t = TempDir::new("alias");
    let repo = t.path().join("r");
    new_repo(&repo);
    git(&repo, &["config", "alias.sleepy", "!powershell.exe -NoProfile -NonInteractive -Command 'Set-Content -LiteralPath gc.tmp -Value ([string]$PID + [char]32 + [Diagnostics.Process]::GetCurrentProcess().StartTime.ToFileTimeUtc()); Move-Item -LiteralPath gc.tmp -Destination gc.txt; Start-Sleep 60'"]);
    let g = Git { path: "git".into(), timeout: Duration::from_secs(8) };
    let start = Instant::now();
    assert_eq!(g.run(&repo, &["sleepy"]), None);
    assert!(start.elapsed() < Duration::from_secs(12), "{:?}", start.elapsed());
    let id = std::fs::read_to_string(repo.join("gc.txt")).expect("the grandchild started");
    let mut w = id.split_whitespace().map(|n| n.parse::<i64>().unwrap());
    let (pid, ctime) = (w.next().unwrap(), w.next().unwrap());
    // only that identity, held open from the check to its end, so a reused pid is never ended
    let Some(p) = membaton::proc::Process::open_to_end(pid as u32).filter(|p| p.ctime() == Some(ctime)) else { return };
    if !p.wait(Duration::from_secs(5)) {
        p.end();
        p.wait(Duration::from_secs(10));
        panic!("the alias's grandchild {pid} survived");
    }
}

#[test]
fn git_output_cut_at_the_cap_keeps_whole_records_only() {
    use scope::{parse_log, parse_status, whole_records};
    let text = |b: &[u8]| String::from_utf8_lossy(whole_records(b)).into_owned();
    // a NUL record cut by the cap goes
    assert_eq!(parse_status(&text(b"?? a.txt\0 M b.txt\0?? c.t")), ["a.txt", "b.txt"]);
    // a UTF-8 sequence cut in its middle: no replacement character, the record goes
    let mut k = "?? 한글.txt\0?? 한".as_bytes().to_vec();
    k.pop();
    assert!(!text(&k).contains('\u{FFFD}'));
    assert_eq!(parse_status(&text(&k)), ["한글.txt"]);
    // a rename pair cut after its new path goes; a whole pair gives the new path
    assert_eq!(parse_status(&text(b"?? a\0R  new.txt\0old.t")), ["a"]);
    assert_eq!(parse_status(&text(b"?? a\0R  new.txt\0old.txt\0")), ["a", "new.txt"]);
    // a log record cut in a path keeps its whole lines; one cut in its subject goes
    let own = |v: &[(&str, &[&str])]| v.iter().map(|(s, p)| (s.to_string(), p.iter().map(|x| x.to_string()).collect::<Vec<_>>())).collect::<Vec<_>>();
    assert_eq!(parse_log(&text(b"\0first\n\na.txt\nb.txt\n\0second\n\nc.txt\nd.t")), own(&[("first", &["a.txt", "b.txt"]), ("second", &["c.txt"])]));
    assert_eq!(parse_log(&text(b"\0first\n\na.txt\n\0sec")), own(&[("first", &["a.txt"])]));
    assert!(whole_records(b"no end").is_empty());
}

#[test]
fn a_status_over_256_kib_is_incomplete() {
    let t = TempDir::new("cap");
    let repo = t.path().join("r");
    new_repo(&repo);
    let long = "x".repeat(100);
    // 3,000 records of 112 bytes: more than 256 KiB
    for i in 0..3000 {
        std::fs::write(repo.join(format!("{long}{i:04}.txt")), "").unwrap();
    }
    let g = Git { path: "git".into(), timeout: Duration::from_secs(60) };
    let (paths, complete) = g.status_paths(&repo).unwrap();
    assert!(!complete);
    assert_eq!(paths.len(), scope::GIT_OUTPUT_CAP / 112, "only whole records");
    assert!(paths.iter().all(|p| p.len() == 108 && p.starts_with(&long)), "{:?}", paths.last());
    std::fs::write(repo.join(".gitignore"), "x*\n").unwrap();
    assert_eq!(g.status_paths(&repo), Some((vec![".gitignore".to_string()], true)));
}
