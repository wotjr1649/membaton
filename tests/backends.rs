//! The `claude`, `anthropic` and `openai` summarizer backends (M3s-c2, M3s-c3; spec section 16, revision 17): claude
//! against the fake `examples/fake_claude.rs` (copied per test as `claude.exe`), the API backends through the real
//! `%SystemRoot%\System32\curl.exe` against a local HTTP server on 127.0.0.1. No test starts the real Claude Code,
//! sends a request beyond 127.0.0.1, or touches the real `~/.membaton` or `~/.claude`.
// The test-home and in-process backend paths need a debug build.
#![cfg(debug_assertions)]
mod common;

use common::harness::Env;
use common::*;
use membaton::core::Core;
use membaton::daemon::Home;
use membaton::hook::HookRequest;
use membaton::policy;
use membaton::scope::{Git, Host};
use membaton::summarizer::api::{self, Api};
use membaton::summarizer::backend::{self, Answer, Failure, Reply, Request};
use membaton::summarizer::{self, claude, codex, setup};
use membaton::{git, settings};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MIN: i64 = 60_000;
const DTOKEN: &str = "5f1c0e9a7b3d2c4e6f8a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f708192a3b4";
const ANSWER: &str = r#"{"skip":false,"goal":"fake goal","changed":["c"],"why":"w","verified":["v"],"open":["o"],"next":["n"]}"#;

fn fake_exe() -> PathBuf {
    let p = Path::new(env!("CARGO_BIN_EXE_membaton")).with_file_name("examples").join("fake_claude.exe");
    assert!(p.is_file(), "{} is missing: run the whole `cargo test` (or `cargo build --examples`) first", p.display());
    p
}

/// A copy of the fake as `<dir>\claude.exe`.
fn install_fake(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let exe = dir.join("claude.exe");
    std::fs::copy(fake_exe(), &exe).unwrap();
    exe
}

fn system32() -> String {
    membaton::ensure::daemon_env().unwrap().into_iter().find(|(k, _)| k == "PATH").unwrap().1
}

/// A file the test user cannot read: a DACL entry denies it `FILE_READ_DATA`, so any read fails the test.
fn deny_read(p: &Path) {
    let sid = membaton::port::user_sid().unwrap();
    let out = Command::new("icacls").arg(p).args(["/deny", &format!("*{sid}:(RD)")]).output().unwrap();
    assert!(out.status.success(), "icacls: {}", String::from_utf8_lossy(&out.stdout));
    assert!(std::fs::read(p).is_err(), "the DACL must make any read of {} fail", p.display());
}

/// A user Claude folder with an unreadable `.credentials.json`.
fn user_claude(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(".credentials.json"), "not a credential").unwrap();
    deny_read(&dir.join(".credentials.json"));
    dir.to_path_buf()
}

/// Creating a symbolic link needs elevation or Developer Mode; without either the link cases are skipped.
fn linked(target: &Option<PathBuf>, cause: Option<&str>) -> bool {
    match (target, cause) {
        (Some(_), _) => true,
        (None, Some(c)) if c == codex::NO_PRIVILEGE => {
            eprintln!("SKIP link creation: this process may not create symbolic links (not elevated, Developer Mode off)");
            false
        }
        other => panic!("unexpected link result {other:?}"),
    }
}

fn real_git() -> PathBuf {
    let reg = git::registry_install_path().expect("Git for Windows is registered");
    git::choose_git(Some(&reg), None).expect("cmd\\git.exe exists")
}

/// An in-process daemon core with the fake as `summarizer.claude_path` (or an API backend), a test home and a repository.
struct Rig {
    dir: TempDir,
    home: PathBuf,
    bin: PathBuf,
    repo: PathBuf,
    core: Arc<Core>,
    t: i64,
}

impl Rig {
    fn new(sum: Value) -> Rig {
        let dir = TempDir::new("backends");
        let home = dir.path().join("home").join(".membaton");
        std::fs::create_dir_all(&home).unwrap();
        let bin = dir.path().join("bin");
        let exe = install_fake(&bin);
        let repo = dir.path().join("repo");
        new_repo(&repo);
        let mut s = json!({"backends": ["claude"], "claude_path": exe.to_string_lossy(), "timeout_seconds": 30});
        for (k, v) in sum.as_object().unwrap() {
            s[k] = v.clone();
        }
        std::fs::write(home.join("settings.json"), json!({"summarizer": s}).to_string()).unwrap();
        let st = settings::load(&home, &|_| None).settings;
        let core = Arc::new(Core::open(&home, DTOKEN.into(), st, Git::new(real_git()), dir.path().join("profile")).unwrap());
        Rig { dir, home, bin, repo, core, t: policy::wall_ms() }
    }

    /// An API backend against the local server, as the scheduler's backend.
    fn api(api: Api, stub: &Stub) -> Rig {
        let name = if api == Api::Anthropic { "anthropic" } else { "openai" };
        let rig = Rig::new(json!({"backends": [name]}));
        rig.core.summarizer.set_test_backend(name, api::with_base(api, &stub.url));
        rig.env_file("ANTHROPIC_API_KEY=sk-ant-test-key\nOPENAI_API_KEY=sk-test-key\n");
        rig
    }

    /// The fake's script for its next launches (the launch count starts again).
    fn script(&self, v: Value) {
        let _ = std::fs::remove_file(self.bin.join("fake_claude.n"));
        std::fs::write(self.bin.join("fake_claude.json"), v.to_string()).unwrap();
    }

    fn launches(&self) -> Vec<Value> {
        std::fs::read_to_string(self.bin.join("fake_claude.log")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    fn record(&self, v: &str) {
        self.core.conn().execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('summary_claude_cred', ?1)", [v]).unwrap();
    }

    fn env_file(&self, text: &str) {
        std::fs::write(self.home.join(".env"), text).unwrap();
    }

    /// The link to the user's `.credentials.json` made and recorded as `summarizer test` would; None when links cannot be made here.
    fn link(&self, user: &Path) -> Option<PathBuf> {
        let (target, cause) = claude::link_login(&self.home, user).unwrap();
        self.record(&claude::cred_meta(target.as_deref()));
        linked(&target, cause).then(|| target.unwrap())
    }

    /// One call as a run makes it, with the keys of `.env` and the check after it.
    fn call(&self) -> (Reply, Option<&'static str>) {
        self.core.summarizer.reload();
        let s = self.core.summarizer.settings();
        let schema = summarizer::schema();
        let keys = backend::read_env(&self.home);
        let req = Request { instructions: summarizer::INSTRUCTIONS, input: "INPUT", schema: &schema, model: s.model("claude"), effort: s.effort("claude"), timeout: Duration::from_secs(30), keys: &keys };
        let b = claude::prepare(&self.core, &s);
        let r = b.call(&req);
        (r, b.after())
    }

    fn req(&self, ev: &str, sid: &str, tp: &Path) -> HookRequest {
        HookRequest {
            host: "codex".into(),
            event: ev.into(),
            session_id: sid.into(),
            cwd: self.repo.to_string_lossy().into_owned(),
            transcript_path: Some(tp.to_string_lossy().into_owned()),
            source: (ev == "session-start").then(|| "startup".into()),
            ..Default::default()
        }
    }

    /// A session with one turn's transcript, stopped and its branch read: pending.
    fn pending(&self, sid: &str, w: i64) -> PathBuf {
        let tp = self.dir.path().join(format!("{sid}.jsonl"));
        let rec = json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": format!("work of {sid}")}]}}});
        std::fs::write(&tp, format!("{rec}\n")).unwrap();
        for ev in ["session-start", "prompt", "stop"] {
            let r = self.core.hook_at(Host::Codex, &self.req(ev, sid, &tp), w);
            assert!(r.log.is_none(), "{r:?}");
        }
        summarizer::stop_read(&self.core, Host::Codex, sid).unwrap();
        tp
    }

    fn check(&self, w: i64) {
        summarizer::check(&self.core, &|| w);
    }

    fn outcomes(&self) -> Vec<String> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT outcome FROM summary_log ORDER BY rowid").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    fn meta(&self, k: &str) -> Option<String> {
        membaton::db::meta_get(&self.core.conn(), k).unwrap()
    }

    /// (summary_offset, pending, fails) of a session.
    fn ses(&self, sid: &str) -> (i64, bool, i64) {
        self.core
            .conn()
            .query_row("SELECT summary_offset, pending_ms IS NOT NULL, fails FROM session WHERE session_id=?1", [sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
    }

    fn hook_log(&self) -> String {
        std::fs::read_to_string(self.home.join("logs").join("hook.log")).unwrap_or_default()
    }
}

fn len(p: &Path) -> i64 {
    std::fs::metadata(p).unwrap().len() as i64
}

// ---- claude ----

/// A Claude `is_error` result.
fn claude_err(status: Value, result: &str, subtype: &str) -> Value {
    json!({"type": "result", "subtype": subtype, "is_error": true, "api_error_status": status, "result": result})
}

#[test]
fn claude_runs_the_section_16_command_line_in_its_own_folder_with_only_the_token_from_env() {
    let rig = Rig::new(json!({}));
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok-test-123\nANTHROPIC_API_KEY=sk-ant-other\nOTHER=x\n");
    let (r, after) = rig.call();
    let a = r.result.clone().unwrap();
    assert_eq!(summarizer::parse_answer(&a.text), summarizer::parse_answer(ANSWER));
    assert_eq!((a.in_tokens, a.out_tokens, r.reached, after), (Some(1766), Some(737), true, None), "cache tokens count as input");
    let l = &rig.launches()[0];
    let argv: Vec<String> = serde_json::from_value(l["argv"].clone()).unwrap();
    let schema = summarizer::schema().to_string();
    let want = [
        "-p", "--model", "haiku", "--effort", "low", "--tools", "", "--setting-sources", "", "--strict-mcp-config", "--mcp-config", r#"{"mcpServers":{}}"#,
        "--no-session-persistence", "--output-format", "json", "--json-schema", &schema, "--system-prompt", summarizer::INSTRUCTIONS,
    ];
    assert_eq!(argv[1..], want);
    assert_eq!(l["config_dir"], json!(claude::claude_home(&rig.home).to_string_lossy()), "always MemBaton's Claude folder");
    assert_eq!(l["cwd"], json!(codex::work_dir(&rig.home).to_string_lossy()));
    assert_eq!(l["path"], json!(system32()));
    assert_eq!((&l["token"], &l["stdin"]), (&json!("tok-test-123"), &json!("INPUT")));
    let names = |l: &Value| {
        let mut n: Vec<String> = serde_json::from_value::<Vec<String>>(l["env_names"].clone()).unwrap().iter().map(|n| n.to_uppercase()).collect();
        n.sort();
        n
    };
    assert_eq!(names(l), ["APPDATA", "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CONFIG_DIR", "LOCALAPPDATA", "PATH", "SYSTEMROOT", "TEMP", "USERPROFILE", "WINDIR"], "no other .env value");
    // without a token the call runs through the link and passes no token
    std::fs::remove_file(rig.home.join(".env")).unwrap();
    if rig.link(&user_claude(&rig.dir.path().join("user"))).is_none() {
        return;
    }
    assert!(rig.call().0.result.is_ok());
    let l = &rig.launches()[1];
    assert_eq!((names(l).len(), &l["token"]), (8, &Value::Null));
}

#[test]
fn claude_logs_in_by_token_else_link_else_not_at_all_and_checks_the_link_before_the_call() {
    let rig = Rig::new(json!({}));
    let unreached = |cause| (Reply { result: Err(Failure::Setup(cause)), reached: false }, None);
    assert_eq!(rig.call(), unreached(claude::NO_LOGIN), "no token, no record");
    rig.record("none");
    assert_eq!(rig.call(), unreached(claude::NO_LOGIN));
    assert!(claude::NO_LOGIN.contains("CLAUDE_CODE_OAUTH_TOKEN") && claude::NO_LOGIN.contains("Developer Mode"));
    // a recorded target whose link is missing or a regular file
    let user = user_claude(&rig.dir.path().join("user"));
    let target = user.join(".credentials.json");
    rig.record(&target.to_string_lossy());
    assert_eq!(rig.call(), unreached(claude::LINK));
    let link = claude::claude_home(&rig.home).join(".credentials.json");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::fs::write(&link, "a regular file").unwrap();
    assert_eq!(rig.call(), unreached(claude::LINK));
    assert!(rig.launches().is_empty(), "no process before the checks pass");
    // the token comes first: with it the link is not needed
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    assert!(rig.call().0.result.is_ok());
    std::fs::remove_file(rig.home.join(".env")).unwrap();
    std::fs::remove_file(&link).unwrap();
    if rig.link(&user).is_none() {
        return;
    }
    assert!(rig.call().0.result.is_ok());
    // retargeted
    std::fs::remove_file(&link).unwrap();
    let elsewhere = rig.dir.path().join("elsewhere.json");
    std::fs::write(&elsewhere, "x").unwrap();
    std::os::windows::fs::symlink_file(&elsewhere, &link).unwrap();
    assert_eq!(rig.call(), unreached(claude::LINK));
    assert_eq!(rig.launches().len(), 2);
    assert!(std::fs::read(&target).is_err(), "the target is still unreadable, so nothing read it");
}

#[test]
fn a_link_the_run_replaces_keeps_the_runs_outcome_and_then_stops_runs() {
    let rig = Rig::new(json!({}));
    let user = user_claude(&rig.dir.path().join("user"));
    if rig.link(&user).is_none() {
        return;
    }
    rig.script(json!({"replace_link": true}));
    rig.pending("A", rig.t);
    rig.pending("B", rig.t);
    rig.check(rig.t + 6 * MIN);
    assert_eq!(rig.outcomes(), ["written"], "the run's own outcome stands, then runs stop");
    assert_eq!(rig.meta("summary_stop_cause_claude").as_deref(), Some(claude::REPLACED));
    assert!(rig.ses("B").1, "B is still pending");
    assert!(codex::exists_unopened(&user.join(".credentials.json")) && std::fs::read(user.join(".credentials.json")).is_err(), "the user's file is untouched");
    // before the next run, the regular file is a link missing or changed
    rig.script(json!({}));
    assert_eq!(rig.call().0.result, Err(Failure::Setup(claude::LINK)));
}

#[test]
fn claude_results_are_classified_and_only_status_subtype_and_prefix_are_logged() {
    let c = |v: Value, token: bool| claude::classify(v.to_string().as_bytes(), token).0;
    let setup = |cause| Err(Failure::Setup(cause));
    assert_eq!(c(claude_err(json!(401), "x", "success"), true), setup(claude::TOKEN_REJECTED));
    assert_eq!(c(claude_err(json!(403), "x", "success"), false), setup(claude::LINK_REJECTED));
    assert_eq!(c(claude_err(Value::Null, "Failed to authenticate: OAuth session expired and could not be refreshed", "success"), false), setup(claude::LINK_REJECTED));
    assert_eq!(c(claude_err(Value::Null, "Not logged in · Please run /login", "success"), true), setup(claude::TOKEN_REJECTED));
    assert!(claude::TOKEN_REJECTED.contains("CLAUDE_CODE_OAUTH_TOKEN") && claude::LINK_REJECTED.contains("linked login"));
    assert_eq!(c(claude_err(json!(429), "x", "success"), false), Err(Failure::Limit(None)));
    assert_eq!(c(claude_err(json!(400), "x", "success"), false), Err(Failure::InputFault));
    assert_eq!(c(claude_err(Value::Null, "x", "error_max_structured_output_retries"), false), Err(Failure::Unusable));
    assert!(matches!(c(claude_err(json!(500), "x", "success"), false), Err(Failure::Transient(_))));
    assert!(matches!(c(claude_err(Value::Null, "usage limit reached", "success"), false), Err(Failure::Transient(_))), "a limit with status null stays transient");
    assert_eq!(c(json!({"type": "result", "is_error": false}), false), Err(Failure::Unusable), "no structured_output");
    for out in ["not json", "[1]", "{}{}", ""] {
        assert!(matches!(claude::classify(out.as_bytes(), false).0, Err(Failure::Transient(_))), "{out:?}");
    }
    let (_, note) = claude::classify(claude_err(Value::Null, "Failed to authenticate: CANARY-7731", "success").to_string().as_bytes(), false);
    assert_eq!(note.as_deref(), Some("claude result is_error: api_error_status null, subtype success, prefix Failed to authenticate"));
    // through the fake: the log names the status, never the result text
    let rig = Rig::new(json!({}));
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    rig.script(json!({"result": claude_err(json!(500), "CANARY-7731 secret detail", "success")}));
    assert!(matches!(rig.call().0.result, Err(Failure::Transient(_))));
    let log = rig.hook_log();
    assert!(log.contains("api_error_status 500, subtype success, prefix none") && !log.contains("CANARY"), "{log}");
}

#[test]
fn claude_failures_through_the_scheduler() {
    let rig = Rig::new(json!({}));
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    let t = rig.t;
    let unpause = || rig.core.conn().execute("DELETE FROM meta WHERE k LIKE 'summary_limit_%' OR k LIKE 'summary_stop_%'", []).unwrap();
    // 429: runs pause for 60 minutes, fails unchanged
    rig.script(json!({"result": claude_err(json!(429), "x", "success")}));
    let ta = rig.pending("A", t);
    rig.check(t + 6 * MIN);
    assert_eq!(rig.outcomes(), ["limited"]);
    assert_eq!(rig.meta("summary_limit_until_claude"), Some((t + 66 * MIN).to_string()));
    assert_eq!(rig.ses("A"), (0, true, 0));
    rig.check(t + 30 * MIN);
    assert_eq!(rig.launches().len(), 1);
    // 400 whose sample gets 429: the usage-limit row
    unpause();
    rig.script(json!([{"result": claude_err(json!(400), "x", "success")}, {"result": claude_err(json!(429), "x", "success")}]));
    rig.check(t + 31 * MIN);
    assert_eq!(rig.outcomes()[1..], ["limited", "sample"]);
    assert_eq!(rig.ses("A"), (0, true, 0));
    assert_eq!(rig.meta("summary_limit_until_claude"), Some((t + 91 * MIN).to_string()));
    unpause();
    rig.script(json!({}));
    rig.check(t + 92 * MIN);
    assert_eq!(rig.ses("A"), (len(&ta), false, 0), "A runs once the pause is over");
    // the input-fault path, the sample succeeding: 400, the retries subtype, a missing and a schema-invalid structured_output
    let bad_schema = json!({"type": "result", "is_error": false, "structured_output": {"skip": false}});
    let missing = json!({"type": "result", "is_error": false});
    let retries = claude_err(Value::Null, "x", "error_max_structured_output_retries");
    for (n, first) in [claude_err(json!(400), "x", "success"), retries, missing, bad_schema].into_iter().enumerate() {
        unpause();
        rig.script(json!([{"result": first}, {}]));
        let sid = format!("R{n}");
        let w = t + (100 + 10 * n as i64) * MIN;
        let tp = rig.pending(&sid, w);
        rig.check(w + 6 * MIN);
        assert_eq!(rig.outcomes()[rig.outcomes().len() - 2..], ["rejected", "sample"], "case {n}");
        assert_eq!(rig.ses(&sid), (len(&tp), false, 0), "case {n}");
    }
    // another status, and output that is not one JSON object, are transient
    for (n, script) in [json!({"result": claude_err(json!(529), "x", "success")}), json!({"print": "Error: something"})].into_iter().enumerate() {
        rig.script(script);
        let sid = format!("T{n}");
        let w = t + (150 + 10 * n as i64) * MIN;
        rig.pending(&sid, w);
        rig.check(w + 6 * MIN);
        assert_eq!(rig.outcomes().last().map(String::as_str), Some("failed"), "case {n}");
        assert_eq!(rig.ses(&sid).2, 1, "case {n}");
    }
    // a rejected login stops runs with a cause naming the token
    rig.script(json!({"result": claude_err(json!(401), "x", "success")}));
    rig.pending("S", t + 180 * MIN);
    rig.check(t + 186 * MIN);
    assert_eq!(rig.meta("summary_stop_cause_claude").as_deref(), Some(claude::TOKEN_REJECTED));
}

#[test]
fn claude_user_folder_and_path_lookup() {
    let profile = Path::new(r"C:\Users\someone");
    assert_eq!(claude::user_dir(None, profile), profile.join(".claude"));
    assert_eq!(claude::user_dir(Some(std::ffi::OsStr::new("")), profile), profile.join(".claude"));
    assert_eq!(claude::user_dir(Some(std::ffi::OsStr::new(r"D:\cc")), profile), PathBuf::from(r"D:\cc"));
    let d = TempDir::new("clpath");
    let (empty, bin) = (d.path().join("empty"), d.path().join("bin"));
    std::fs::create_dir_all(&empty).unwrap();
    let exe = install_fake(&bin);
    let path = std::env::join_paths([&empty, &bin, &PathBuf::from(system32())]).unwrap();
    assert_eq!(claude::find_claude(Some(&path)), Some(exe));
    assert_eq!(claude::find_claude(None), None);
    assert_eq!((claude::cred_meta(None), claude::parse_cred("none"), claude::parse_cred("relative")), ("none".to_string(), Some(None), None));
}

#[test]
fn summarizer_test_makes_keeps_and_replaces_the_claude_link_or_records_none_without_reading_the_target() {
    let d = TempDir::new("cllink");
    let home = d.path().join("home");
    let user = user_claude(&d.path().join("user"));
    let target = user.join(".credentials.json");
    let link = claude::claude_home(&home).join(".credentials.json");
    // the user's file missing, or no link privilege: none
    let nofile = d.path().join("nofile");
    std::fs::create_dir_all(&nofile).unwrap();
    assert_eq!(claude::link_login(&home, &nofile).unwrap(), (None, Some(claude::NO_CRED)));
    let refused = |_: &Path, _: &Path| Err(std::io::Error::from_raw_os_error(1314));
    assert_eq!(claude::link_with(&home, &user, &refused).unwrap(), (None, Some(codex::NO_PRIVILEGE)));
    let other = |_: &Path, _: &Path| Err(std::io::Error::from_raw_os_error(5));
    assert!(claude::link_with(&home, &user, &other).is_err());
    let (t, cause) = claude::link_login(&home, &user).unwrap();
    if !linked(&t, cause) {
        return;
    }
    assert_eq!(t.as_deref(), Some(target.as_path()));
    assert!(codex::is_link_to(&link, &target));
    let never = |_: &Path, _: &Path| -> std::io::Result<()> { panic!("a same-target link was recreated") };
    assert_eq!(claude::link_with(&home, &user, &never).unwrap(), (Some(target.clone()), None));
    // a regular file the test user cannot read, another link, a folder: replaced unread
    std::fs::remove_file(&link).unwrap();
    std::fs::write(&link, "old").unwrap();
    deny_read(&link);
    assert_eq!(claude::link_login(&home, &user).unwrap().0.as_deref(), Some(target.as_path()));
    let elsewhere = d.path().join("elsewhere.json");
    std::fs::write(&elsewhere, "x").unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::windows::fs::symlink_file(&elsewhere, &link).unwrap();
    assert_eq!(claude::link_login(&home, &user).unwrap().0.as_deref(), Some(target.as_path()));
    std::fs::remove_file(&link).unwrap();
    std::fs::create_dir_all(link.join("sub")).unwrap();
    assert_eq!(claude::link_login(&home, &user).unwrap().0.as_deref(), Some(target.as_path()));
    assert!(codex::is_link_to(&link, &target));
    assert!(std::fs::read(&target).is_err(), "the target is still unreadable, so nothing read it");
}

#[test]
fn elevated_summarizer_test_for_claude_only_makes_the_link() {
    let d = TempDir::new("clelev");
    let home = d.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("settings.json"), json!({"summarizer": {"backends": ["claude"]}, "daemon": {"port": 1}}).to_string()).unwrap();
    let user = user_claude(&d.path().join("user"));
    let bin = d.path().join("bin");
    install_fake(&bin);
    let path = std::env::join_paths([&bin, &PathBuf::from(system32())]).unwrap();
    let h = Home { dir: home.clone(), test: true };
    let r = setup::cli_test(&h, Path::new(env!("CARGO_BIN_EXE_membaton")), true, None, &d.path().join("no-codex"), &user, Some(&path));
    let out = r.clone().unwrap_or_else(|e| e);
    assert!(out.contains("Claude login:") && out.contains("from a normal terminal"), "{out}");
    assert_eq!(r.is_ok(), !out.contains(codex::NO_PRIVILEGE), "exit 0 only when the link was made: {out}");
    assert!(!home.join("daemon.lock").exists() && !home.join("token").exists(), "the daemon was neither started nor called");
    assert_eq!(settings::load(&home, &|_| None).settings.summarizer.claude_path, None, "only the link");
}

#[test]
fn summarizer_test_for_claude_fills_claude_path_links_and_runs_one_sample_through_the_daemon() {
    let t = TempDir::new("clcli");
    let user = user_claude(&t.path().join("user-claude"));
    let bin = t.path().join("bin");
    let exe = install_fake(&bin);
    let path = std::env::join_paths([&bin, &PathBuf::from(system32())]).unwrap();
    let env = Env::start_env(json!({"summarizer": {"backends": ["claude"]}}), &[]);
    // the token, so the run logs in whether or not this process may create the link
    std::fs::write(env.dir.path().join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=tok-daemon\n").unwrap();
    let home = Home { dir: env.dir.path().to_path_buf(), test: true };
    let out = setup::cli_test(&home, Path::new(env!("CARGO_BIN_EXE_membaton")), false, None, &t.path().join("no-codex"), &user, Some(&path)).unwrap();
    assert!(out.contains(&format!("summarizer.claude_path set to {}", exe.display())), "{out}");
    assert!(out.contains("tokens: 1766 in, 737 out"), "{out}");
    assert_eq!(settings::load(&home.dir, &|_| None).settings.summarizer.claude_path.as_deref(), Some(&*exe.to_string_lossy()));
    let recorded: String = env.db().query_row("SELECT v FROM meta WHERE k='summary_claude_cred'", [], |r| r.get(0)).unwrap();
    if out.contains(codex::NO_PRIVILEGE) {
        eprintln!("SKIP link creation: this process may not create symbolic links");
        assert_eq!(recorded, "none");
    } else {
        assert_eq!(recorded, user.join(".credentials.json").to_string_lossy());
    }
    let launches: Vec<Value> = std::fs::read_to_string(bin.join("fake_claude.log")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(launches.len(), 1);
    assert_eq!((&launches[0]["config_dir"], &launches[0]["token"]), (&json!(claude::claude_home(&home.dir).to_string_lossy()), &json!("tok-daemon")));
    assert!(std::fs::read(user.join(".credentials.json")).is_err());
    // the user's file missing: none is recorded, and the token still logs in
    let empty = t.path().join("empty-claude");
    std::fs::create_dir_all(&empty).unwrap();
    let out = setup::cli_test(&home, Path::new(env!("CARGO_BIN_EXE_membaton")), false, None, &t.path().join("no-codex"), &empty, Some(&path)).unwrap();
    assert!(out.contains(claude::NO_CRED), "{out}");
    let recorded: String = env.db().query_row("SELECT v FROM meta WHERE k='summary_claude_cred'", [], |r| r.get(0)).unwrap();
    assert_eq!(recorded, "none");
}

// ---- anthropic and openai ----

/// One request the local server received.
#[derive(Debug, Clone)]
struct Got {
    head: String,
    body: Vec<u8>,
}

type Replies = Arc<Mutex<VecDeque<(u16, String)>>>;

/// A local HTTP server answering each request with the next scripted reply (500 when none is left).
struct Stub {
    url: String,
    got: Arc<Mutex<Vec<Got>>>,
    replies: Replies,
}

impl Stub {
    fn start() -> Stub {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let (got, replies): (Arc<Mutex<Vec<Got>>>, Replies) = Default::default();
        let (g, r) = (got.clone(), replies.clone());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { continue };
                let mut rd = BufReader::new(s.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if rd.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                let n = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                let mut body = vec![0; n];
                rd.read_exact(&mut body).unwrap();
                g.lock().unwrap().push(Got { head, body });
                let (status, text) = r.lock().unwrap().pop_front().unwrap_or((500, "{}".into()));
                let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        Stub { url, got, replies }
    }

    fn reply(&self, status: u16, body: impl ToString) {
        self.replies.lock().unwrap().push_back((status, body.to_string()));
    }

    fn got(&self) -> Vec<Got> {
        self.got.lock().unwrap().clone()
    }
}

fn anthropic_ok(text: &str) -> Value {
    json!({"type": "message", "content": [{"type": "text", "text": text}], "stop_reason": "end_turn", "usage": {"input_tokens": 896, "output_tokens": 319}})
}

fn openai_ok(text: &str) -> Value {
    json!({"status": "completed", "output": [{"type": "reasoning", "summary": []}, {"type": "message", "content": [{"type": "output_text", "text": text}]}], "usage": {"input_tokens": 391, "output_tokens": 143}})
}

fn call_api(api: Api, base: &str, input: &str, effort: &str) -> Reply {
    let keys = backend::parse_env("ANTHROPIC_API_KEY=sk-ant-k1\nOPENAI_API_KEY=sk-oa-k2\n");
    let schema = summarizer::schema();
    let model = if api == Api::Anthropic { "claude-haiku-5-5" } else { "gpt-6-luna" };
    let req = Request { instructions: summarizer::INSTRUCTIONS, input, schema: &schema, model, effort, timeout: Duration::from_secs(30), keys: &keys };
    api::with_base(api, base).call(&req)
}

#[test]
fn the_curl_argument_list_starts_with_q_and_holds_no_key() {
    let a = api::curl_args(Duration::from_secs(120));
    assert_eq!(a, ["-q", "--silent", "--show-error", "--max-time", "120", "--config", "-"]);
}

#[test]
fn api_requests_have_the_s1d_shape_byte_for_byte() {
    let stub = Stub::start();
    let input = "path C:\\dir\\ \"quoted\"\nline two\r\n\t한글 끝";
    let schema = summarizer::schema();
    let i = summarizer::INSTRUCTIONS;
    for (api, effort) in [(Api::Anthropic, "low"), (Api::Anthropic, "none"), (Api::OpenAi, "none"), (Api::OpenAi, "low")] {
        let (body, ok) = match api {
            Api::Anthropic => {
                let mut b = json!({"model": "claude-haiku-5-5", "max_tokens": 4000, "system": i, "messages": [{"role": "user", "content": input}],
                    "output_config": {"format": {"type": "json_schema", "schema": schema}, "effort": "low"}});
                if effort == "none" {
                    b["thinking"] = json!({"type": "disabled"});
                }
                (b, anthropic_ok(ANSWER))
            }
            Api::OpenAi => (
                json!({"model": "gpt-6-luna", "instructions": i, "input": input, "reasoning": {"effort": effort},
                    "text": {"format": {"type": "json_schema", "name": "checkpoint", "schema": schema, "strict": true}}, "max_output_tokens": 4000, "store": false}),
                openai_ok(ANSWER),
            ),
        };
        stub.reply(200, ok);
        let r = call_api(api, &stub.url, input, effort);
        let tokens = if api == Api::Anthropic { (896, 319) } else { (391, 143) };
        assert_eq!(r, Reply { result: Ok(Answer { text: ANSWER.into(), in_tokens: Some(tokens.0), out_tokens: Some(tokens.1) }), reached: true }, "{api:?} {effort}");
        let g = stub.got().pop().unwrap();
        assert_eq!(String::from_utf8(g.body.clone()).unwrap(), body.to_string(), "{api:?} {effort}: the body byte for byte");
        let head = g.head.to_ascii_lowercase();
        assert!(head.contains("content-type: application/json"), "{head}");
        match api {
            Api::Anthropic => {
                assert!(g.head.starts_with("POST /v1/messages HTTP/1.1"), "{}", g.head);
                assert!(head.contains("x-api-key: sk-ant-k1") && head.contains("anthropic-version: 2026-10-21") && !head.contains("authorization"), "{head}");
            }
            Api::OpenAi => {
                assert!(g.head.starts_with("POST /v1/responses HTTP/1.1"), "{}", g.head);
                assert!(head.contains("authorization: bearer sk-oa-k2") && !head.contains("x-api-key"), "{head}");
            }
        }
    }
}

#[test]
fn the_status_comes_from_the_write_out_line_and_the_rules_apply_in_order() {
    let stub = Stub::start();
    let via = |api: Api, status: u16, body: &str| {
        stub.reply(status, body);
        let r = call_api(api, &stub.url, "x", "low");
        assert!(r.reached);
        r.result
    };
    let (an, oa) = (Api::Anthropic, Api::OpenAi);
    assert_eq!(via(an, 401, r#"{"type":"error","error":{"type":"authentication_error"}}"#), Err(Failure::Setup(an.refused())));
    assert_eq!(via(oa, 404, r#"{"error":{"code":"model_not_found"}}"#), Err(Failure::Setup(oa.refused())));
    assert_eq!(via(an, 402, r#"{"type":"error","error":{"type":"billing_error"}}"#), Err(Failure::Setup(an.spend())));
    assert_eq!(via(oa, 429, r#"{"error":{"code":"credit_balance_exhausted","type":"insufficient_quota"}}"#), Err(Failure::Setup(oa.spend())));
    assert_eq!(via(an, 400, r#"{"type":"error","error":{"type":"invalid_request_error"}}"#), Err(Failure::InputFault));
    assert_eq!(via(an, 500, "{}"), Err(Failure::Transient("HTTP 500".into())));
    assert_eq!(via(oa, 429, "Too Many Requests"), Err(Failure::Transient("HTTP 429".into())), "a 429 whose body is not JSON");
    assert_eq!(via(an, 200, &anthropic_ok("not json").to_string()).map(|a| a.text), Ok("not json".to_string()), "the schema check is the scheduler's");
    // nothing listening: no status
    let closed = format!("http://127.0.0.1:{}", common::harness::free_port());
    assert_eq!(call_api(an, &closed, "x", "low").result, Err(Failure::Transient("no HTTP status".into())));
    // a missing key reaches nothing
    let keys = backend::Keys::default();
    let schema = summarizer::schema();
    let req = Request { instructions: "i", input: "x", schema: &schema, model: "m", effort: "low", timeout: Duration::from_secs(30), keys: &keys };
    assert_eq!(api::with_base(oa, &stub.url).call(&req), Reply { result: Err(Failure::Setup(oa.no_key())), reached: false });
}

#[test]
fn every_status_rule_and_answer_sign_of_both_apis() {
    let (an, oa) = (Api::Anthropic, Api::OpenAi);
    let c = |api, status: Option<u16>, body: Value| api::classify(api, status, &body.to_string());
    // 1. credit or spend limits, before any other rule
    assert_eq!(c(an, Some(402), json!({"error": {"type": "billing_error"}})), Err(Failure::Setup(an.spend())));
    assert_eq!(c(an, Some(429), json!({"error": {"type": "rate_limit_error", "details": {"error_code": "enforced_spend_limit_reached"}}})), Err(Failure::Setup(an.spend())));
    for code in ["credit_balance_exhausted", "organization_spend_limit_exceeded", "project_spend_limit_exceeded", "api_key_spend_limit_exceeded", "organization_usage_limit_exceeded"] {
        assert_eq!(c(oa, Some(429), json!({"error": {"code": code}})), Err(Failure::Setup(oa.spend())), "{code}");
    }
    assert_eq!(c(oa, Some(429), json!({"error": {"type": "insufficient_quota", "code": null}})), Err(Failure::Setup(oa.spend())));
    assert!(an.spend().contains("Anthropic") && oa.spend().contains("OpenAI"));
    // the billing codes belong to their own API only
    assert!(matches!(c(an, Some(429), json!({"error": {"code": "credit_balance_exhausted"}})), Err(Failure::Transient(_))));
    assert!(matches!(c(oa, Some(402), json!({})), Err(Failure::Transient(_))));
    // 2. 401, 403, 404; 3. 400; 4. the rest, or no status
    for (api, s) in [(an, 401), (an, 403), (an, 404), (oa, 401), (oa, 403), (oa, 404)] {
        assert_eq!(c(api, Some(s), json!({})), Err(Failure::Setup(api.refused())), "{api:?} {s}");
    }
    assert_eq!(c(oa, Some(400), json!({})), Err(Failure::InputFault));
    for s in [Some(429), Some(500), Some(529), Some(201), None] {
        assert!(matches!(c(an, s, json!({"error": {"type": "rate_limit_error"}})), Err(Failure::Transient(_))), "{s:?}");
        assert!(matches!(c(oa, s, json!({"error": {"code": "rate_limit_exceeded"}})), Err(Failure::Transient(_))), "{s:?}");
    }
    // HTTP 200: the answer, or an unusable one
    let ok = Some(200);
    assert_eq!(c(an, ok, anthropic_ok(ANSWER)).map(|a| a.text), Ok(ANSWER.to_string()));
    for reason in ["max_tokens", "refusal"] {
        let mut v = anthropic_ok(ANSWER);
        v["stop_reason"] = json!(reason);
        assert_eq!(c(an, ok, v), Err(Failure::Unusable), "{reason}");
    }
    assert_eq!(c(an, ok, json!({"content": [{"type": "thinking", "thinking": "t"}], "stop_reason": "end_turn"})), Err(Failure::Unusable), "end_turn without a text block");
    assert_eq!(c(oa, ok, openai_ok(ANSWER)).map(|a| a.text), Ok(ANSWER.to_string()));
    let mut v = openai_ok(ANSWER);
    v["status"] = json!("incomplete");
    assert_eq!(c(oa, ok, v), Err(Failure::Unusable), "incomplete");
    let refusal = json!({"status": "completed", "output": [{"type": "message", "content": [{"type": "refusal", "refusal": "no"}]}]});
    assert_eq!(c(oa, ok, refusal), Err(Failure::Unusable));
    assert_eq!(c(oa, ok, json!({"status": "completed", "output": [{"type": "reasoning"}]})), Err(Failure::Unusable), "completed without a message item");
    assert_eq!(api::classify(an, ok, "not json"), Err(Failure::Unusable));
}

#[test]
fn api_input_faults_and_unusable_answers_through_the_scheduler() {
    let stub = Stub::start();
    let rig = Rig::api(Api::Anthropic, &stub);
    let t = rig.t;
    let n = || stub.got().len();
    // a 400 for one session's input fails only that session: the sample succeeds and its offset passes the content
    stub.reply(400, json!({"type": "error", "error": {"type": "invalid_request_error"}}));
    stub.reply(200, anthropic_ok(ANSWER));
    let ta = rig.pending("A", t);
    rig.check(t + 6 * MIN);
    assert_eq!(rig.outcomes(), ["rejected", "sample"]);
    assert_eq!(rig.ses("A"), (len(&ta), false, 0));
    assert!(String::from_utf8_lossy(&stub.got()[1].body).contains("Add a unit test for the date parser"), "the second request is the fixed sample");
    assert_eq!(rig.meta("summary_stop_cause_anthropic"), None);
    // unusable answers: the input once and the sample at most once
    let mut cut = anthropic_ok(ANSWER);
    cut["stop_reason"] = json!("max_tokens");
    let mut refusal = anthropic_ok(ANSWER);
    refusal["stop_reason"] = json!("refusal");
    let cases = [cut, refusal, anthropic_ok(r#"{"skip": false}"#), json!({"content": [], "stop_reason": "end_turn"})];
    for (k, bad) in cases.into_iter().enumerate() {
        let before = n();
        stub.reply(200, bad);
        stub.reply(200, anthropic_ok(ANSWER));
        let sid = format!("U{k}");
        let w = t + (10 + 10 * k as i64) * MIN;
        let tp = rig.pending(&sid, w);
        rig.check(w + 6 * MIN);
        assert_eq!((n() - before, rig.ses(&sid)), (2, (len(&tp), false, 0)), "case {k}: {:?} {:?}", rig.outcomes(), rig.meta("summary_stop_cause_anthropic"));
    }
    // other 429s and 500 are retried
    for (k, (status, body)) in [(429, json!({"error": {"type": "rate_limit_error"}})), (500, json!({}))].into_iter().enumerate() {
        stub.reply(status, body);
        let sid = format!("T{k}");
        let w = t + (60 + 10 * k as i64) * MIN;
        rig.pending(&sid, w);
        rig.check(w + 6 * MIN);
        assert_eq!((rig.outcomes().last().map(String::as_str), rig.ses(&sid).2), (Some("failed"), 1), "{status}");
        rig.core.conn().execute("UPDATE session SET pending_ms=NULL WHERE session_id=?1", [&sid]).unwrap();
    }
    // a 400 the sample also gets stops runs, with the anthropic hint
    stub.reply(400, json!({}));
    stub.reply(400, json!({}));
    rig.pending("S", t + 80 * MIN);
    rig.check(t + 86 * MIN);
    assert_eq!(rig.meta("summary_stop_cause_anthropic").as_deref(), Some(backend::SAMPLE_INPUT_FAULT_ANTHROPIC));
    // openai: incomplete and a refusal item take the input-fault path; a 400 the sample also gets has the plain cause
    let stub = Stub::start();
    let rig = Rig::api(Api::OpenAi, &stub);
    let mut incomplete = openai_ok(ANSWER);
    incomplete["status"] = json!("incomplete");
    let refusal = json!({"status": "completed", "output": [{"type": "message", "content": [{"type": "refusal", "refusal": "no"}]}]});
    for (k, bad) in [incomplete, refusal].into_iter().enumerate() {
        stub.reply(200, bad);
        stub.reply(200, openai_ok(ANSWER));
        let sid = format!("O{k}");
        let w = t + 10 * k as i64 * MIN;
        let tp = rig.pending(&sid, w);
        rig.check(w + 6 * MIN);
        assert_eq!(rig.ses(&sid), (len(&tp), false, 0), "case {k}");
    }
    assert_eq!(rig.outcomes(), ["rejected", "sample", "rejected", "sample"]);
    stub.reply(400, json!({}));
    stub.reply(400, json!({}));
    rig.pending("S", t + 30 * MIN);
    rig.check(t + 36 * MIN);
    assert_eq!(rig.meta("summary_stop_cause_openai").as_deref(), Some(backend::SAMPLE_INPUT_FAULT));
}

#[test]
fn through_the_daemon_the_test_url_is_used_and_the_key_reaches_no_log_or_summary_log() {
    let stub = Stub::start();
    stub.reply(200, anthropic_ok(ANSWER));
    let env = Env::start_env(json!({"summarizer": {"backends": ["anthropic"]}}), &[("MEMBATON_TEST_SUMMARIZER_URL", std::ffi::OsStr::new(&stub.url))]);
    let key = "sk-ant-api03-SECRETKEYVALUE0123456789abcdef";
    std::fs::write(env.dir.path().join(".env"), format!("ANTHROPIC_API_KEY={key}\n")).unwrap();
    let auth = format!("Bearer {}", common::harness::TOKEN);
    let post = || env.raw("POST", "/admin/summarizer/test", &[("Authorization", &auth), ("Content-Type", "application/json")], br#"{"backend": "anthropic"}"#).json();
    let v = post();
    assert_eq!((&v["ok"], &v["in_tokens"], &v["out_tokens"]), (&json!(true), &json!(896), &json!(319)), "{v}");
    assert!(stub.got()[0].head.contains(&format!("x-api-key: {key}")), "the request carried the key");
    // a refused key: a setup error with a fixed cause
    stub.reply(401, json!({"type": "error", "error": {"type": "authentication_error", "message": format!("invalid x-api-key {key}")}}));
    let v = post();
    assert_eq!((&v["outcome"], &v["error"]), (&json!("setup_error"), &json!(Api::Anthropic.refused())), "{v}");
    let dump: String = {
        let db = env.db();
        let mut st = db.prepare("SELECT * FROM summary_log").unwrap();
        let n = st.column_count();
        st.query_map([], |r| Ok((0..n).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|"))).unwrap().map(Result::unwrap).collect()
    };
    let log = std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap_or_default();
    assert!(!dump.contains("SECRETKEYVALUE") && !log.contains("SECRETKEYVALUE"), "{dump}\n{log}");
    assert!(!v.to_string().contains("SECRETKEYVALUE"));
}


// ---- 0002: `membaton summarizer test` over the list ----

#[test]
fn summarizer_test_runs_each_listed_backend_in_order_or_only_the_named_one_and_fails_when_any_fails() {
    let stub = Stub::start();
    let t = TempDir::new("cllist");
    let bin = t.path().join("bin");
    let exe = install_fake(&bin);
    let path = std::env::join_paths([&bin, &PathBuf::from(system32())]).unwrap();
    let sum = json!({"backends": ["claude", "anthropic"], "claude_path": exe.to_string_lossy()});
    let env = Env::start_env(json!({"summarizer": sum}), &[("MEMBATON_TEST_SUMMARIZER_URL", std::ffi::OsStr::new(&stub.url))]);
    std::fs::write(env.dir.path().join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=tok\nANTHROPIC_API_KEY=sk-ant-k\nOPENAI_API_KEY=sk-oa-k\n").unwrap();
    let home = Home { dir: env.dir.path().to_path_buf(), test: true };
    let no_claude = t.path().join("no-claude");
    std::fs::create_dir_all(&no_claude).unwrap();
    let test = |only: Option<&str>| setup::cli_test(&home, Path::new(env!("CARGO_BIN_EXE_membaton")), false, only, &t.path().join("no-codex"), &no_claude, Some(&path));
    let tested = |db: &rusqlite::Connection| -> Vec<(String, String)> {
        db.prepare("SELECT backend, outcome FROM summary_log ORDER BY rowid").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    // the list in order, one sample each
    stub.reply(200, anthropic_ok(ANSWER));
    let out = test(None).unwrap();
    let (c, a) = (out.find("[claude]").unwrap(), out.find("[anthropic]").unwrap());
    assert!(c < a && out.contains("tokens: 1766 in, 737 out") && out.contains("tokens: 896 in, 319 out"), "{out}");
    let pair = |b: &str, o: &str| (b.to_string(), o.to_string());
    assert_eq!(tested(&env.db()), [pair("claude", "test"), pair("anthropic", "test")]);
    // --backend: one backend, listed or not
    stub.reply(200, openai_ok(ANSWER));
    let out = test(Some("openai")).unwrap();
    assert!(out.contains("[openai]") && !out.contains("[claude]"), "{out}");
    assert_eq!(tested(&env.db())[2..], [pair("openai", "test")]);
    // one failing backend fails the command (exit 1), after the others ran
    stub.reply(401, json!({"type": "error", "error": {"type": "authentication_error"}}));
    let out = test(None).unwrap_err();
    assert!(out.contains("tokens: 1766 in, 737 out") && out.contains(Api::Anthropic.refused()), "{out}");
    assert!(setup::cli_test(&home, Path::new(env!("CARGO_BIN_EXE_membaton")), false, Some("ollama"), &no_claude, &no_claude, Some(&path)).is_err());
    // the list error: no backend is tested without --backend; with it the test runs and leaves the error in place
    let n = stub.got().len();
    std::fs::write(home.dir.join("settings.json"), json!({"daemon": {"port": env.port}, "summarizer": {"backends": ["anthropic", "anthropic"]}}).to_string()).unwrap();
    let out = test(None).unwrap_err();
    assert!(out.contains(settings::LIST_TWICE), "{out}");
    assert_eq!(stub.got().len(), n, "no backend was called");
    stub.reply(200, anthropic_ok(ANSWER));
    assert!(test(Some("anthropic")).is_ok());
    assert_eq!(settings::load(&home.dir, &|_| None).settings.summarizer.backends, Err(settings::LIST_TWICE));
    assert_eq!(tested(&env.db()).last(), Some(&pair("anthropic", "test")));
}
