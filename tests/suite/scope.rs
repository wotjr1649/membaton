use crate::common;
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


#[test]
fn a_session_that_really_moves_to_another_worktree_leaves_its_transient_choice_behind_and_a_return_does_not_bring_it_back() {
    let mut f = fixture();
    let (main, wt, other) = (f.p("main"), f.p("wt"), f.p("other"));
    for (sid, parent) in [("s1", (100, 1)), ("s2", (200, 2)), ("s3", (300, 3))] {
        f.claude(sid, Some(&main), &main, parent).unwrap();
    }
    // s1 and s2 chose a task and wait for a handoff; s3 chose nothing
    f.db.conn.execute("UPDATE session SET task_id = 7, task_epoch = 3, recheck_host = 'codex', recheck_session = 'x', recheck_epoch = 4 WHERE session_id IN ('s1', 's2')", []).unwrap();
    let read = |f: &Fixture, sid: &str| -> (Option<i64>, i64, Option<i64>) {
        f.db.conn.query_row("SELECT task_id, task_epoch, recheck_epoch FROM session WHERE session_id = ?1", [sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
    };
    // the same worktree again, and a cwd of another project (ignored): nothing moves
    f.claude("s1", Some(&main), &main, (100, 1)).unwrap();
    f.claude("s1", Some(&main), &other, (100, 1)).unwrap();
    assert_eq!(read(&f, "s1"), (Some(7), 3, Some(4)));
    // the move: the choice and the waiting look are gone, with a generation of the move
    let seq = f.claude("s1", Some(&main), &wt, (100, 1)).unwrap().session.hook_seq;
    assert_eq!(read(&f, "s1"), (None, seq, None));
    // back again: nothing is reapplied; the other sessions are untouched
    f.claude("s1", Some(&main), &main, (100, 1)).unwrap();
    assert_eq!(read(&f, "s1").0, None);
    assert_eq!(read(&f, "s1").2, None);
    assert_eq!(read(&f, "s2"), (Some(7), 3, Some(4)));
    // a session with nothing to leave behind keeps its generation
    let before = read(&f, "s3");
    f.claude("s3", Some(&main), &wt, (300, 3)).unwrap();
    assert_eq!(read(&f, "s3"), before);
}

// ---- 0017 U131: a damaged checkout never borrows the Git facts of an enclosing repository ----

struct Nest {
    t: TempDir,
    outer: std::path::PathBuf,
    inner: std::path::PathBuf,
    sub: std::path::PathBuf,
    parent_head: String,
    child_head: String,
}

/// An outer repository with an inner one inside it (a Korean name with a space, as real paths have) and a plain subfolder of the inner one.
fn nest() -> Nest {
    let t = TempDir::new("nest");
    let outer = t.path().join("한글 outer");
    new_repo(&outer);
    commit(&outer, "parentonly");
    let inner = outer.join("inner");
    new_repo(&inner);
    commit(&inner, "childonly");
    let sub = inner.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join(".gitignore"), "").unwrap();
    let g = loaded_git("git");
    let (parent_head, child_head) = (g.head(&outer).unwrap(), g.head(&inner).unwrap());
    assert_ne!(parent_head, child_head);
    Nest { t, outer, inner, sub, parent_head, child_head }
}

/// Every Git read of a known worktree root: nothing is answered, whatever an enclosing repository holds.
fn no_facts(g: &Git, root: &Path, other_head: &str, why: &str) {
    assert_eq!(g.head(root), None, "{why}: head");
    assert_eq!(g.status_paths(root), None, "{why}: status");
    assert_eq!(g.commits(root, 3, &["HEAD"]), None, "{why}: commits");
    assert_eq!(g.commits(root, 3, &["--since=@0", "HEAD"]), None, "{why}: window commits");
    assert!(!g.is_ancestor(root, other_head), "{why}: ancestor");
    assert_eq!(g.unpushed(root, other_head), None, "{why}: unpushed");
    assert_eq!(g.any_ignored(root, &["x"]), None, "{why}: ignored");
    assert!(!g.has_upstream(root), "{why}: upstream");
    assert_eq!(g.state(root), GitState::unknown(), "{why}: state");
    assert_eq!(g.branch(root), GitState::unknown(), "{why}: branch");
}

const DAMAGES: [&str; 6] = ["garbage HEAD", "missing HEAD", "a bad gitfile", "a gitfile to nowhere", "an empty .git folder", "an empty .git file"];

/// Git itself ends its search at a gitfile that points nowhere ("not a git repository"): no scope then, never the enclosing one.
const NOWHERE: &str = "a gitfile to nowhere";

fn withheld(why: &str, found: Result<Option<scope::Scope>, NoAnswer>) -> bool {
    if why == NOWHERE { matches!(found, Ok(None) | Err(NoAnswer)) } else { found == Err(NoAnswer) }
}

/// One way an inner checkout becomes unreadable to Git; `repair` puts the same checkout back exactly.
fn damage(kind: &str, inner: &Path) {
    let (dot, off) = (inner.join(".git"), inner.join(".git.off"));
    match kind {
        "garbage HEAD" => std::fs::write(dot.join("HEAD"), "garbage\n").unwrap(),
        "missing HEAD" => std::fs::remove_file(dot.join("HEAD")).unwrap(),
        _ => {
            std::fs::rename(&dot, &off).unwrap();
            match kind {
                "a bad gitfile" => std::fs::write(&dot, "not a gitfile").unwrap(),
                "a gitfile to nowhere" => std::fs::write(&dot, "gitdir: ./nowhere\n").unwrap(),
                "an empty .git folder" => std::fs::create_dir(&dot).unwrap(),
                _ => std::fs::write(&dot, "").unwrap(),
            }
        }
    }
}

fn repair(kind: &str, inner: &Path) {
    let (dot, off) = (inner.join(".git"), inner.join(".git.off"));
    if kind.ends_with("HEAD") {
        std::fs::write(dot.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    } else {
        if dot.is_dir() { std::fs::remove_dir(&dot).unwrap() } else { std::fs::remove_file(&dot).unwrap() }
        std::fs::rename(&off, &dot).unwrap();
    }
}

#[test]
fn a_damaged_nested_checkout_never_borrows_the_enclosing_repository_and_recovers_without_a_restart() {
    let n = nest();
    let (g, home) = (loaded_git("git"), n.t.path().join("home"));
    let (sub, outer_path) = (s(&n.sub), s(&n.outer));
    for why in DAMAGES {
        let sc = Scoper::new(g.clone(), &home);
        let work = sc.fresh(&sub).unwrap().unwrap();
        let outside = sc.fresh(&outer_path).unwrap().unwrap();
        assert_ne!(outside.project_id, work.project_id, "{why}");
        assert_eq!(sc.state(&work.worktree_path).head_sha, Some(n.child_head.clone()), "{why}");
        damage(why, &n.inner);
        // the registered worktree, cached and not: no facts at all, and nothing of the enclosing repository
        no_facts(&g, &n.inner, &n.parent_head, why);
        assert_eq!(sc.state(&work.worktree_path), GitState::unknown(), "{why}: cached state");
        assert_eq!(sc.branch(&work.worktree_path), GitState::unknown(), "{why}: cached branch");
        // a fresh lookup through the damage gives no answer, never the enclosing project, and drops what it had cached
        assert!(withheld(why, sc.fresh(&sub)), "{why}: fresh");
        assert_eq!(sc.identify(&sub), None, "{why}: no cached or enclosing scope");
        // the folder and its root are different cache keys: the root's own entry is the registered scope at most, never the enclosing one ...
        assert!(sc.identify(&work.worktree_path).is_none_or(|c| c == work), "{why}: the root's cached scope, never the enclosing one");
        // ... and a fresh lookup of the root through the damage drops that key too, so nothing stale is served for it
        assert!(withheld(why, sc.fresh(&work.worktree_path)), "{why}: fresh at the root");
        assert_eq!(sc.identify(&work.worktree_path), None, "{why}: the root's key is invalidated");
        assert_eq!(sc.state(&work.worktree_path), GitState::unknown(), "{why}: state after the invalidated lookup");
        // a daemon restart (a new cache) changes nothing
        let restarted = Scoper::new(g.clone(), &home);
        assert!(withheld(why, restarted.fresh(&sub)), "{why}: restarted fresh");
        assert_eq!(restarted.identify(&sub), None, "{why}: restarted");
        assert_eq!(restarted.state(&work.worktree_path), GitState::unknown(), "{why}: restarted state");
        // the damage repaired: the same Scoper finds it again, with its facts
        repair(why, &n.inner);
        assert_eq!(sc.fresh(&sub).unwrap().unwrap(), work, "{why}: recovered");
        assert_eq!(sc.state(&work.worktree_path).head_sha, Some(n.child_head.clone()), "{why}: recovered state");
        assert_eq!(g.head(&n.inner), Some(n.child_head.clone()), "{why}");
        // the folder really gone from Git: a fresh lookup may now see the enclosing scope, the registered worktree still no facts of it
        std::fs::rename(n.inner.join(".git"), n.inner.join(".git.gone")).unwrap();
        assert_eq!(sc.fresh(&sub).unwrap().unwrap().project_id, outside.project_id, "{why}: after the removal the enclosing scope");
        no_facts(&g, &n.inner, &n.parent_head, &format!("{why} removed"));
        assert_eq!(sc.state(&work.worktree_path), GitState::unknown(), "{why}: removed state");
        std::fs::rename(n.inner.join(".git.gone"), n.inner.join(".git")).unwrap();
        assert_eq!(sc.fresh(&sub).unwrap().unwrap(), work, "{why}: back");
    }
}

#[test]
fn nested_repositories_linked_checkouts_and_subfolders_are_found_as_before() {
    let n = nest();
    let (g, home) = (loaded_git("git"), n.t.path().join("home"));
    let sc = Scoper::new(g.clone(), &home);
    let (outer, inner, sub) = (sc.fresh(&s(&n.outer)).unwrap().unwrap(), sc.fresh(&s(&n.inner)).unwrap().unwrap(), sc.fresh(&s(&n.sub)).unwrap().unwrap());
    assert_eq!(inner, sub, "a subfolder is its checkout");
    assert_ne!(outer.project_id, inner.project_id);
    let deep = n.outer.join("plain").join("deep");
    std::fs::create_dir_all(&deep).unwrap();
    assert_eq!(sc.fresh(&s(&deep)).unwrap().unwrap(), outer, "a plain subfolder of the outer repository");
    // a linked checkout of the inner repository, inside the outer one
    let linked = n.outer.join("linked");
    git(&n.inner, &["worktree", "add", "-q", "-b", "alternate", &s(&linked)]);
    let ls = linked.join("sub");
    std::fs::create_dir_all(&ls).unwrap();
    let l = sc.fresh(&s(&ls)).unwrap().unwrap();
    assert_eq!((l.project_id.as_str(), l.git), (inner.project_id.as_str(), true));
    assert_ne!(l.worktree_id, inner.worktree_id);
    for (root, head) in [(&n.outer, &n.parent_head), (&n.inner, &n.child_head), (&linked, &n.child_head)] {
        assert_eq!(g.head(root).as_ref(), Some(head));
        assert_eq!(sc.state(&s(root)).head_sha.as_ref(), Some(head), "{}", root.display());
        assert!(g.status_paths(root).is_some() && g.commits(root, 3, &["HEAD"]).is_some());
    }
    assert!(g.commits(&n.inner, 3, &["HEAD"]).unwrap().0.iter().any(|(t, _)| t == "childonly"));
    // a damaged linked checkout gives no facts of its main repository's parent either
    std::fs::write(linked.join(".git"), "not a gitfile").unwrap();
    no_facts(&g, &linked, &n.parent_head, "damaged linked checkout");
    assert_eq!(sc.fresh(&s(&ls)), Err(NoAnswer));
}

#[test]
fn a_damaged_checkout_below_a_marker_gives_no_marker_scope_and_a_removed_one_does() {
    let t = TempDir::new("nest-marker");
    let (parent, inner) = (t.path().join("parent"), t.path().join("parent").join("inner"));
    std::fs::create_dir_all(&parent).unwrap();
    std::fs::write(parent.join(scope::MARKER), "").unwrap();
    new_repo(&inner);
    let sub = inner.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let sc = scoper(&t.path().join("home"));
    let work = sc.fresh(&s(&sub)).unwrap().unwrap();
    assert!(work.git);
    for why in DAMAGES {
        damage(why, &inner);
        assert_eq!(sc.fresh(&s(&sub)), Err(NoAnswer), "{why}: not the marker's scope");
        assert_eq!(sc.identify(&s(&sub)), None, "{why}");
        assert_eq!(sc.state(&work.worktree_path), GitState::unknown(), "{why}");
        repair(why, &inner);
        assert_eq!(sc.fresh(&s(&sub)).unwrap().unwrap(), work, "{why}: recovered");
    }
    std::fs::rename(inner.join(".git"), inner.join(".git.gone")).unwrap();
    let marker = sc.fresh(&s(&sub)).unwrap().unwrap();
    assert!(!marker.git && marker.worktree_path.ends_with("/parent"), "after a real removal the marker scope");
    std::fs::rename(inner.join(".git.gone"), inner.join(".git")).unwrap();
}

#[test]
fn registered_sessions_of_both_hosts_keep_their_scope_and_new_ones_wait_while_a_checkout_is_damaged() {
    let n = nest();
    let core = core_at(&n.t, "db", loaded_git("git"));
    let sub = s(&n.sub);
    core.hook_at(Host::Codex, &codex("session-start", "old", &sub), T0);
    let project = project_of(&core, "old").unwrap();
    let work = core.scoper.identify(&sub).unwrap();
    let old = scope::load_session(&core.conn(), Host::Codex, "old").unwrap().unwrap(); // the connection guard ends with this statement: git_state takes it again
    assert_eq!(core.git_state(&old).unwrap().head_sha, Some(n.child_head.clone()));
    let mut db = db();
    let call = |sid, cwd| HookCall { host: Host::Claude, session_id: sid, cwd, claude_project_dir: Some(&sub), parent: Some((7, 7)), clear_host: false };
    let claude = scope::register(&mut db.conn, &core.scoper, &call("c-old", &sub), T0).unwrap();
    assert_eq!(claude.session.project_id, project);
    for why in DAMAGES.into_iter().filter(|w| *w != NOWHERE) {
        damage(why, &n.inner);
        let ses = scope::load_session(&core.conn(), Host::Codex, "old").unwrap().unwrap();
        assert_eq!(core.git_state(&ses).unwrap(), GitState::unknown(), "{why}: the registered worktree has no facts");
        assert_eq!(core.worktree_git(&ses.worktree_id).unwrap().head_sha, None, "{why}");
        let r = core.hook_at(Host::Codex, &codex("session-start", "new", &sub), T0);
        assert_eq!(r.log.as_deref(), Some("scope unknown: git did not answer"), "{why}: a new Codex session waits");
        assert_eq!(project_of(&core, "new"), None, "{why}");
        assert!(matches!(scope::register(&mut db.conn, &core.scoper, &call("c-new", &sub), T0), Err(scope::RegisterError::NoAnswer)), "{why}: a new Claude session waits");
        // a hook of the registered sessions keeps its project, and the damaged folder is not a worktree move
        core.hook_at(Host::Codex, &codex("prompt", "old", &sub), T0);
        assert_eq!(project_of(&core, "old"), Some(project.clone()), "{why}");
        let again = scope::register(&mut db.conn, &core.scoper, &call("c-old", &sub), T0).unwrap();
        assert_eq!((again.session.project_id.as_str(), again.session.worktree_id.as_str()), (project.as_str(), work.worktree_id.as_str()), "{why}");
        repair(why, &n.inner);
        core.hook_at(Host::Codex, &codex("session-start", "new", &sub), T0);
        assert_eq!(project_of(&core, "new"), Some(project.clone()), "{why}: registered after the recovery");
        core.conn().execute("DELETE FROM session WHERE session_id = 'new'", []).unwrap();
        assert_eq!(core.git_state(&ses).unwrap().head_sha, Some(n.child_head.clone()), "{why}: facts again");
        db.conn.execute("DELETE FROM session WHERE session_id = 'c-new'", []).unwrap();
    }
}

#[test]
fn a_boundary_that_cannot_be_proven_gives_no_answer_while_case_aliases_and_dot_segments_of_a_valid_checkout_still_resolve() {
    let t = TempDir::new("amb");
    let (outer, inner, other) = (t.path().join("outer"), t.path().join("outer").join("inner"), t.path().join("other"));
    new_repo(&outer);
    new_repo(&inner);
    new_repo(&other);
    let sub = inner.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let say = |top: &Path| {
        let d = scope::display_path(&s(top));
        bat(t.path(), &format!("say{}.bat", top.file_name().unwrap().to_string_lossy()), &format!("@echo {d}\n@echo {d}/.git\n"))
    };
    let (real, fake) = (scoper(&t.path().join("home")), |top: &Path| Scoper::new(Git::new(say(top)), t.path().join("home")));
    let work = real.fresh(&s(&sub)).unwrap().unwrap();
    // git's answer taken at its word: the checkout itself is the control
    assert_eq!(fake(&inner).fresh(&s(&sub)).unwrap().unwrap().worktree_path, work.worktree_path);
    // an enclosing root past a .git that is there, a root that is no ancestor and one that does not resolve: no answer
    assert_eq!(fake(&outer).fresh(&s(&sub)), Err(NoAnswer), "a .git between the path and the root");
    assert_eq!(fake(&other).fresh(&s(&sub)), Err(NoAnswer), "a root that is not proven to be an ancestor");
    assert_eq!(fake(&t.path().join("nowhere")).fresh(&s(&sub)), Err(NoAnswer), "a root that does not resolve");
    assert_eq!(fake(&inner).fresh(&s(&inner.join("missing"))), Err(NoAnswer), "a path that does not resolve");
    // spellings of the one valid checkout, in other cases, through a junction and with dot segments, are still that checkout
    let upper = s(&sub).to_uppercase();
    let alias = t.path().join("alias");
    let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&alias).arg(&inner).output().unwrap();
    assert!(made.status.success(), "a junction: {made:?}");
    for (how, spelled) in [("upper case", upper), ("junction", s(&alias.join("sub"))), ("dot segments", s(&inner.join("sub").join("..").join("sub")))] {
        assert_eq!(real.fresh(&spelled).unwrap().unwrap(), work, "{how}");
    }
}

/// A valid checkout answers every read with its own data: the positive control of `no_facts` (one commit above the first, one untracked file).
fn own_facts(g: &Git, root: &Path, head: &str, subject: &str, branch: &str, why: &str) {
    assert_eq!(g.head(root).as_deref(), Some(head), "{why}: head");
    assert_eq!(g.state(root), GitState::new(branch, Some(head.to_string())), "{why}: state");
    assert_eq!(g.branch(root).branch, branch, "{why}: branch");
    assert_eq!(g.status_paths(root), Some((vec!["mine".to_string()], true)), "{why}: status");
    let (log, whole) = g.commits(root, 1, &["HEAD"]).unwrap_or_else(|| panic!("{why}: commits"));
    assert!(whole && log.len() == 1 && log[0].0 == subject, "{why}: commits {log:?}");
}

/// Under `base` (and the heads of its valid, linked and damaged checkouts before the damage): a valid checkout, a linked one of it, a damaged one and a damaged linked one (each valid one has its own commit and an untracked file).
struct Family {
    valid: std::path::PathBuf,
    linked: std::path::PathBuf,
    damaged: std::path::PathBuf,
    dlinked: std::path::PathBuf,
}

fn family(base: &Path) -> (Family, [String; 3]) {
    let f = Family { valid: base.join("valid"), linked: base.join("linked"), damaged: base.join("damaged"), dlinked: base.join("dlinked") };
    new_repo(&f.valid);
    commit(&f.valid, "validonly");
    git(&f.valid, &["worktree", "add", "-q", "-b", "alternate", &s(&f.linked)]);
    commit(&f.linked, "linkedonly");
    git(&f.valid, &["worktree", "add", "-q", "-b", "spare", &s(&f.dlinked)]);
    std::fs::write(f.dlinked.join(".git"), "garbage\n").unwrap();
    new_repo(&f.damaged);
    let heads = [&f.valid, &f.linked, &f.damaged].map(|d| git(d, &["rev-parse", "HEAD"]));
    for d in [&f.valid, &f.linked, &f.damaged, &f.dlinked] {
        std::fs::write(d.join("mine"), "").unwrap();
        std::fs::create_dir_all(d.join("sub")).unwrap();
    }
    std::fs::write(f.damaged.join(".git").join("HEAD"), "garbage\n").unwrap();
    (f, heads)
}

/// Mends the damaged checkout of a family (the parent test alone writes; `exercise` only reads, so a subprocess may run it on a path it was given).
fn mend(f: &Family) {
    std::fs::write(f.damaged.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

/// What a family under one parent must do, read only: with the heads of its valid, linked and damaged checkouts and an enclosing repository's head,
/// while `mended` is false the damaged ones answer nothing, and once `mend` ran the damaged checkout answers with its own facts and scope.
fn exercise(g: &Git, sc: &Scoper, f: &Family, heads: [&str; 3], outer_head: &str, mended: bool, why: &str) {
    let [valid, linked, damaged] = heads;
    own_facts(g, &f.valid, valid, "validonly", "main", &format!("{why}: valid"));
    own_facts(g, &f.linked, linked, "linkedonly", "alternate", &format!("{why}: linked"));
    for (root, own) in [(&f.valid, &f.valid), (&f.linked, &f.valid)] {
        let found = sc.fresh(&s(&root.join("sub"))).unwrap().unwrap_or_else(|| panic!("{why}: no scope below {}", root.display()));
        assert_eq!(found.worktree_path, scope::display_path(&s(root)), "{why}: worktree of {}", root.display());
        assert!(found.git && found.project_path.starts_with(&scope::display_path(&s(own))), "{why}: project {}", found.project_path);
    }
    let still = if mended { vec![&f.dlinked] } else { vec![&f.damaged, &f.dlinked] };
    for root in still {
        no_facts(g, root, outer_head, &format!("{why}: {}", root.display()));
        assert_eq!(sc.fresh(&s(root)), Err(NoAnswer), "{why}: fresh {}", root.display());
        assert_eq!(sc.fresh(&s(&root.join("sub"))), Err(NoAnswer), "{why}: fresh below {}", root.display());
    }
    if mended {
        own_facts(g, &f.damaged, damaged, "first", "main", &format!("{why}: recovered"));
        assert!(sc.fresh(&s(&f.damaged.join("sub"))).unwrap().is_some_and(|c| c.worktree_path == scope::display_path(&s(&f.damaged))), "{why}: scope recovered");
    }
}

/// A repository holding families under a plain folder, one named with the path-list separator and a Korean one with spaces.
const PARENTS: [&str; 3] = ["plain", "a;b", "한글 ;x y"];

fn tree(t: &TempDir) -> (std::path::PathBuf, [(Family, [String; 3]); 3]) {
    let outer = t.path().join("outer");
    new_repo(&outer);
    commit(&outer, "parentonly");
    (outer.clone(), PARENTS.map(|p| family(&outer.join(p))))
}

#[test]
fn valid_checkouts_answer_with_their_own_facts_and_damaged_ones_with_none_under_plain_and_separator_parents() {
    let t = TempDir::new("semi");
    let (outer, families) = tree(&t);
    let (g, sc) = (loaded_git("git"), scoper(&t.path().join("home")));
    let outer_head = git(&outer, &["rev-parse", "HEAD"]);
    for (name, (f, h)) in PARENTS.iter().zip(&families) {
        exercise(&g, &sc, f, [&h[0], &h[1], &h[2]], &outer_head, false, name);
        mend(f);
        exercise(&g, &sc, f, [&h[0], &h[1], &h[2]], &outer_head, true, name);
    }
    // a relative root is no known root, and an enclosing repository still answers for itself
    assert_eq!(g.head(Path::new(".")), None);
    assert!(g.head(&outer).is_some() && g.status_paths(&outer).is_some());
}

#[test]
fn a_valid_root_under_a_separator_folder_cannot_fall_back_to_its_parent_when_it_is_damaged_after_it_was_checked() {
    let t = TempDir::new("flip");
    let outer = t.path().join("outer");
    new_repo(&outer);
    commit(&outer, "parentonly");
    let (f, [own, ..]) = family(&outer.join("a;b"));
    let outer_head = git(&outer, &["rev-parse", "HEAD"]);
    assert_ne!(own, outer_head);
    // git itself, except that the checkout is damaged right after its first call (the check): a later call must not find the parent
    let head_file = f.valid.join(".git").join("HEAD");
    let flip = bat(
        t.path(),
        "flip.bat",
        &format!("@echo off\nif exist \"%~dp0seen\" goto later\ntype nul > \"%~dp0seen\"\ngit %*\nset RC=%ERRORLEVEL%\necho garbage> \"{}\"\nexit /b %RC%\n:later\ngit %*\nexit /b %ERRORLEVEL%\n", head_file.display()),
    );
    let g = Git { path: flip, timeout: Duration::from_secs(20) };
    assert_eq!(g.head(&f.valid), None);
    assert!(t.path().join("seen").exists(), "the first call was the check");
    assert_eq!(std::fs::read_to_string(&head_file).unwrap().trim(), "garbage");
    assert_eq!(g.head(&f.valid), None, "damaged now: nothing, and never the enclosing repository's {outer_head}");
}

#[test]
fn the_check_of_a_separator_path_shares_the_time_allowance_of_the_read() {
    let t = TempDir::new("slow");
    let outer = t.path().join("outer");
    new_repo(&outer);
    let ((plain, [plain_head, ..]), (semi, [semi_head, ..])) = (family(&outer.join("plain")), family(&outer.join("a;b")));
    // every call of this git takes about two seconds: one fits the three of the allowance, the check and the read after it do not
    let slow = bat(t.path(), "slow.bat", "@echo off\nping -n 3 127.0.0.1 >nul\ngit %*\nexit /b %ERRORLEVEL%\n");
    let g = Git { path: slow, timeout: Duration::from_secs(3) };
    assert_eq!(g.head(&plain.valid).as_deref(), Some(plain_head.as_str()), "one call fits");
    let at = Instant::now();
    assert_eq!(g.head(&semi.valid), None, "{semi_head}: the check and the read are two calls");
    assert!(at.elapsed() < Duration::from_secs(5), "the read ended with its allowance: {:?}", at.elapsed());
}

/// The child of `inherited_repository_variables_are_not_followed`: its environment (set by that test on this child alone) names the enclosing repository
/// through every repository-location variable; every read must still be of the checkout it is asked about. It never writes: the fixture it
/// reads is the parent's own folder, and the parent does the repair between its two runs.
#[test]
fn inherited_repository_variables_child() {
    let Some(root) = std::env::var_os("MB_INHERIT_ROOT") else { return };
    let mended = std::env::var("MB_INHERIT_MENDED").is_ok_and(|v| v == "1");
    let root = std::path::PathBuf::from(root);
    let heads = std::env::var("MB_INHERIT_HEADS").unwrap();
    let heads: Vec<&str> = heads.split('|').collect();
    let (g, sc) = (loaded_git("git"), scoper(&root.join("home")));
    for (i, name) in PARENTS.iter().enumerate() {
        let f = Family { valid: root.join("outer").join(name).join("valid"), linked: root.join("outer").join(name).join("linked"), damaged: root.join("outer").join(name).join("damaged"), dlinked: root.join("outer").join(name).join("dlinked") };
        exercise(&g, &sc, &f, [heads[1 + 3 * i], heads[2 + 3 * i], heads[3 + 3 * i]], heads[0], mended, name);
    }
    // the enclosing repository itself, asked for directly, is its own
    assert_eq!(g.head(&root.join("outer")).as_deref(), Some(heads[0]));
}

#[test]
fn inherited_repository_variables_are_not_followed() {
    let t = TempDir::new("inherit");
    let (outer, families) = tree(&t);
    let mut heads = vec![git(&outer, &["rev-parse", "HEAD"])];
    heads.extend(families.iter().flat_map(|f| f.1.clone()));
    let (common, objects) = (outer.join(".git"), outer.join(".git").join("objects"));
    // the child only reads the fixture and its output is not shown: only its exit status and whether its one test passed
    let name = common::libtest_name(module_path!(), "inherited_repository_variables_child");
    let run = |mended: &str| {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name.as_str(), "--nocapture"])
        .env("MB_INHERIT_ROOT", t.path())
        .env("MB_INHERIT_MENDED", mended)
        .env("MB_INHERIT_HEADS", heads.join("|"))
        .env("GIT_DIR", &common)
        .env("GIT_WORK_TREE", &outer)
        .env("GIT_COMMON_DIR", &common)
        .env("GIT_INDEX_FILE", common.join("index"))
        .env("GIT_OBJECT_DIRECTORY", &objects)
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &objects)
        .output()
        .unwrap();
        (child.status.success(), String::from_utf8_lossy(&child.stdout).contains("1 passed"))
    };
    assert_eq!(run("0"), (true, true), "the child, before the repair");
    for (f, _) in &families {
        mend(f);
    }
    assert_eq!(run("1"), (true, true), "the child, after the repair");
}
