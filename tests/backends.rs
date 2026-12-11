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
use membaton::scope::Host;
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

/// The summarizer instruction with English only.
fn instr() -> String {
    summarizer::instructions(&membaton::language::Language::english())
}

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

/// A symbolic link at `link` to `target`. Creating one needs elevation or Developer Mode; without either this is
/// false and the link cases are skipped.
fn try_link(target: &Path, link: &Path, dir: bool) -> bool {
    let r = if dir { std::os::windows::fs::symlink_dir(target, link) } else { std::os::windows::fs::symlink_file(target, link) };
    match r {
        Ok(()) => true,
        Err(e) if e.raw_os_error() == Some(1314) => {
            eprintln!("SKIP link creation: this process may not create symbolic links (not elevated, Developer Mode off)");
            false
        }
        Err(e) => panic!("cannot create the test link: {e}"),
    }
}

fn real_git() -> PathBuf {
    let reg = git::registry_install_path().expect("Git for Windows is registered");
    git::choose_git(Some(&reg), None).expect("cmd\\git.exe exists")
}

/// An in-process daemon core with the fake as `summarizer.claude_path` (or an API backend), a test home and a repository.
struct Rig {
    home: PathBuf,
    bin: PathBuf,
    repo: PathBuf,
    core: Arc<Core>,
    t: i64,
    /// Last: the core's database must be closed before the folder is removed.
    dir: TempDir,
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
        let core = Arc::new(Core::open(&home, DTOKEN.into(), st, common::loaded_git(real_git()), dir.path().join("profile")).unwrap());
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

    fn env_file(&self, text: &str) {
        std::fs::write(self.home.join(".env"), text).unwrap();
    }

    /// One call of the backend itself, with the keys of `.env` (the scheduler's deletions around it are not made).
    fn call(&self) -> Reply {
        self.call_for(Duration::from_secs(30))
    }

    /// `call` with this time limit.
    fn call_for(&self, timeout: Duration) -> Reply {
        self.core.summarizer.reload();
        let s = self.core.summarizer.settings();
        let schema = summarizer::schema();
        let keys = backend::read_env(&self.home);
        let req = Request { instructions: &instr(), input: "INPUT", schema: &schema, model: s.model("claude"), effort: s.effort("claude"), timeout, keys: &keys };
        claude::prepare(&self.core, &s).call(&req)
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
    let r = rig.call();
    let a = r.result.clone().unwrap();
    assert_eq!(summarizer::parse_answer(&a.text), summarizer::parse_answer(ANSWER));
    assert_eq!((a.in_tokens, a.out_tokens, r.reached), (Some(1766), Some(737), true), "cache tokens count as input");
    let l = &rig.launches()[0];
    let argv: Vec<String> = serde_json::from_value(l["argv"].clone()).unwrap();
    let schema = summarizer::schema().to_string();
    let want = [
        "-p", "--model", "haiku", "--effort", "low", "--tools", "", "--setting-sources", "", "--strict-mcp-config", "--mcp-config", r#"{"mcpServers":{}}"#,
        "--no-session-persistence", "--output-format", "json", "--json-schema", &schema, "--system-prompt", &instr(),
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
}

#[test]
fn claude_without_the_token_is_the_setup_error_and_starts_no_process() {
    let rig = Rig::new(json!({}));
    let no_token = Reply { result: Err(Failure::Setup(claude::NO_TOKEN)), reached: false };
    assert_eq!(rig.call(), no_token, "no .env");
    rig.env_file("ANTHROPIC_API_KEY=sk-ant-other\n");
    assert_eq!(rig.call(), no_token, "another key only");
    for (text, case) in [("CLAUDE_CODE_OAUTH_TOKEN=\n", "empty"), ("CLAUDE_CODE_OAUTH_TOKEN=\" \"\n", "blank in quotes"), ("CLAUDE_CODE_OAUTH_TOKEN=''\n", "empty quotes")] {
        rig.env_file(text);
        assert_eq!(rig.call(), no_token, "{case}");
    }
    // a .credentials.json in MemBaton's Claude folder is no login either
    let cred = claude::claude_home(&rig.home).join(".credentials.json");
    std::fs::create_dir_all(cred.parent().unwrap()).unwrap();
    std::fs::write(&cred, "a login").unwrap();
    assert_eq!(rig.call(), no_token);
    assert!(rig.launches().is_empty(), "no process without the token");
    assert!(claude::NO_TOKEN.contains("CLAUDE_CODE_OAUTH_TOKEN") && claude::NO_TOKEN.contains("claude setup-token"));
    // through the scheduler: claude stops with that cause, still without a process
    rig.pending("A", rig.t);
    rig.check(rig.t + 6 * MIN);
    assert_eq!(rig.meta("summary_stop_cause_claude").as_deref(), Some(claude::NO_TOKEN));
    assert_eq!(rig.outcomes(), ["setup_error"]);
    assert!(rig.launches().is_empty());
    // with the token it runs
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    assert!(rig.call().result.is_ok());
}

#[test]
fn a_credentials_file_around_a_real_claude_call_is_deleted_before_and_after_it_and_the_outcome_stands() {
    let rig = Rig::new(json!({}));
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    let cred = claude::claude_home(&rig.home).join(".credentials.json");
    // one left from before is deleted before the call, so the process never sees it; the one the call writes goes after it
    std::fs::create_dir_all(cred.parent().unwrap()).unwrap();
    std::fs::write(&cred, "an old login").unwrap();
    rig.script(json!({"write_cred": true}));
    rig.pending("A", rig.t);
    rig.check(rig.t + 6 * MIN);
    assert_eq!(rig.outcomes(), ["written"], "the run's own outcome stands");
    assert_eq!(rig.launches()[0]["cred_present"], json!(false), "deleted before the call");
    assert!(std::fs::symlink_metadata(&cred).is_err(), "deleted after the call");
    assert_eq!(rig.meta("summary_stop_cause_claude"), None);
    assert!(rig.meta("summary_claude_login_deleted").is_some());
    assert!(rig.hook_log().contains("deleted a separate Claude login"), "{}", rig.hook_log());
}

#[test]
fn claude_results_are_classified_and_only_status_subtype_and_prefix_are_logged() {
    let c = |v: Value| claude::classify(v.to_string().as_bytes()).0;
    let setup = |cause| Err(Failure::Setup(cause));
    assert_eq!(c(claude_err(json!(401), "x", "success")), setup(claude::TOKEN_REJECTED));
    assert_eq!(c(claude_err(json!(403), "x", "success")), setup(claude::TOKEN_REJECTED));
    assert_eq!(c(claude_err(Value::Null, "Failed to authenticate: OAuth session expired and could not be refreshed", "success")), setup(claude::TOKEN_REJECTED));
    assert_eq!(c(claude_err(Value::Null, "Not logged in · Please run /login", "success")), setup(claude::TOKEN_REJECTED));
    assert!(claude::TOKEN_REJECTED.contains("CLAUDE_CODE_OAUTH_TOKEN"));
    assert_eq!(c(claude_err(json!(429), "x", "success")), Err(Failure::Limit(None)));
    assert_eq!(c(claude_err(json!(400), "x", "success")), Err(Failure::InputFault));
    assert_eq!(c(claude_err(Value::Null, "x", "error_max_structured_output_retries")), Err(Failure::Unusable));
    assert!(matches!(c(claude_err(json!(500), "x", "success")), Err(Failure::Transient(_))));
    assert!(matches!(c(claude_err(Value::Null, "usage limit reached", "success")), Err(Failure::Transient(_))), "a limit with status null stays transient");
    assert_eq!(c(json!({"type": "result", "is_error": false})), Err(Failure::Unusable), "no structured_output");
    for out in ["not json", "[1]", "{}{}", ""] {
        assert!(matches!(claude::classify(out.as_bytes()).0, Err(Failure::Transient(_))), "{out:?}");
    }
    let (_, note) = claude::classify(claude_err(Value::Null, "Failed to authenticate: CANARY-7731", "success").to_string().as_bytes());
    assert_eq!(note.as_deref(), Some("claude result is_error: api_error_status null, subtype success, prefix Failed to authenticate"));
    // through the fake: the log names the status, never the result text
    let rig = Rig::new(json!({}));
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    rig.script(json!({"result": claude_err(json!(500), "CANARY-7731 secret detail", "success")}));
    assert!(matches!(rig.call().result, Err(Failure::Transient(_))));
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
fn claude_path_lookup() {
    let d = TempDir::new("clpath");
    let (empty, bin) = (d.path().join("empty"), d.path().join("bin"));
    std::fs::create_dir_all(&empty).unwrap();
    let exe = install_fake(&bin);
    let path = std::env::join_paths([&empty, &bin, &PathBuf::from(system32())]).unwrap();
    assert_eq!(claude::find_claude(Some(&path)), Some(exe));
    assert_eq!(claude::find_claude(None), None);
}

#[test]
fn delete_cred_removes_a_file_a_file_link_or_a_directory_link_unfollowed_and_refuses_a_real_directory() {
    let d = TempDir::new("cldel");
    let home = d.path().join("home");
    let cred = claude::claude_home(&home).join(".credentials.json");
    assert_eq!(claude::delete_cred(&home), Ok(false), "no folder");
    std::fs::create_dir_all(cred.parent().unwrap()).unwrap();
    assert_eq!(claude::delete_cred(&home), Ok(false), "nothing there");
    std::fs::write(&cred, "a login").unwrap();
    assert_eq!(claude::delete_cred(&home), Ok(true), "a regular file");
    assert!(std::fs::symlink_metadata(&cred).is_err());
    // a file held open without delete sharing cannot be deleted
    std::fs::write(&cred, "a login").unwrap();
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&cred).unwrap();
        assert_eq!(claude::delete_cred(&home), Err(claude::CANNOT_DELETE));
    }
    assert_eq!(claude::delete_cred(&home), Ok(true));
    // a real directory of that name is not deleted
    std::fs::create_dir_all(cred.join("sub")).unwrap();
    assert_eq!(claude::delete_cred(&home), Err(claude::CANNOT_DELETE));
    assert!(cred.join("sub").is_dir());
    std::fs::remove_dir_all(&cred).unwrap();
    // links go without their target being followed, opened or changed
    let target = user_claude(&d.path().join("user")).join(".credentials.json");
    let before = std::fs::symlink_metadata(&target).unwrap().modified().unwrap();
    if !try_link(&target, &cred, false) {
        return;
    }
    assert_eq!(claude::delete_cred(&home), Ok(false), "a link is not a login saved there");
    assert!(std::fs::symlink_metadata(&cred).is_err());
    let target_dir = d.path().join("target-dir");
    std::fs::create_dir_all(target_dir.join("inner")).unwrap();
    assert!(try_link(&target_dir, &cred, true));
    assert_eq!(claude::delete_cred(&home), Ok(false));
    assert!(std::fs::symlink_metadata(&cred).is_err() && target_dir.join("inner").is_dir(), "only the link went");
    assert!(codex::exists_unopened(&target) && std::fs::read(&target).is_err(), "the target stays, unread");
    assert_eq!(std::fs::symlink_metadata(&target).unwrap().modified().unwrap(), before);
}

#[test]
fn summarizer_test_for_claude_fills_claude_path_runs_one_sample_and_reports_a_deleted_login() {
    let t = TempDir::new("clcli");
    let bin = t.path().join("bin");
    let exe = install_fake(&bin);
    let path = std::env::join_paths([&bin, &PathBuf::from(system32())]).unwrap();
    let env = Env::start_env(json!({"summarizer": {"backends": ["claude"]}}), &[]);
    std::fs::write(env.dir.path().join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=tok-daemon\n").unwrap();
    let home = Home { dir: env.dir.path().to_path_buf(), test: true };
    let cred = claude::claude_home(&home.dir).join(".credentials.json");
    std::fs::create_dir_all(cred.parent().unwrap()).unwrap();
    std::fs::write(&cred, "a separate login").unwrap();
    let test = || setup::cli_test(&home, Path::new(env!("CARGO_BIN_EXE_membaton")), None, &t.path().join("no-codex"), Some(&path));
    let out = test().unwrap();
    assert!(out.contains(&format!("summarizer.claude_path set to {}", exe.display())), "{out}");
    assert!(out.contains("tokens: 1766 in, 737 out") && out.contains(claude::LOGIN_DELETED), "{out}");
    assert_eq!(settings::load(&home.dir, &|_| None).settings.summarizer.claude_path.as_deref(), Some(&*exe.to_string_lossy()));
    let launches = || -> Vec<Value> { std::fs::read_to_string(bin.join("fake_claude.log")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect() };
    assert_eq!(launches().len(), 1);
    let l = &launches()[0];
    assert_eq!((&l["config_dir"], &l["token"], &l["cred_present"]), (&json!(claude::claude_home(&home.dir).to_string_lossy()), &json!("tok-daemon"), &json!(false)));
    assert!(std::fs::symlink_metadata(&cred).is_err(), "deleted, and no link made");
    let mark = |db: &rusqlite::Connection| db.query_row("SELECT count(*) FROM meta WHERE k='summary_claude_login_deleted'", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(mark(&env.db()), 1);
    // nothing to delete: no sentence
    let out = test().unwrap();
    assert!(!out.contains(claude::LOGIN_DELETED), "{out}");
    // a login the call saves is deleted after it, and the test says so
    std::fs::write(bin.join("fake_claude.json"), json!({"write_cred": true}).to_string()).unwrap();
    let out = test().unwrap();
    assert!(out.contains(claude::LOGIN_DELETED) && std::fs::symlink_metadata(&cred).is_err(), "{out}");
    assert_eq!(launches().len(), 3);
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
    let req = Request { instructions: &instr(), input, schema: &schema, model, effort, timeout: Duration::from_secs(30), keys: &keys };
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
    let i = &instr();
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
    // a missing, empty or blank key reaches nothing
    let schema = summarizer::schema();
    for (api, text) in [(oa, ""), (an, "ANTHROPIC_API_KEY=\" \"\n"), (oa, "OPENAI_API_KEY=''\n"), (an, "ANTHROPIC_API_KEY=\n")] {
        let keys = backend::parse_env(text);
        let req = Request { instructions: "i", input: "x", schema: &schema, model: "m", effort: "low", timeout: Duration::from_secs(30), keys: &keys };
        assert_eq!(api::with_base(api, &stub.url).call(&req), Reply { result: Err(Failure::Setup(api.no_key())), reached: false });
    }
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
    let test = |only: Option<&str>| setup::cli_test(&home, Path::new(env!("CARGO_BIN_EXE_membaton")), only, &t.path().join("no-codex"), Some(&path));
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
    assert!(setup::cli_test(&home, Path::new(env!("CARGO_BIN_EXE_membaton")), Some("ollama"), &no_claude, Some(&path)).is_err());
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

// ---- 0016: backends on the runner, spawn errors, proxy variables, the daemon's job ----

/// The process has ended (exited, or its pid no longer opens) within 5 seconds.
fn ends(pid: i64) -> bool {
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < until {
        match membaton::proc::creation_time(pid) {
            None => return true,
            Some(c) if membaton::proc::has_ended(pid, c) => return true,
            Some(_) => {}
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The pids of the fake's last launch: (itself, its grandchild).
fn pids(launch: &Value) -> (i64, i64) {
    (launch["pid"].as_i64().unwrap(), launch["grandchild"].as_i64().expect("a grandchild was started"))
}

#[test]
fn claude_answers_although_a_grandchild_holds_stdout_and_its_tree_ends_after_the_call_and_at_the_limit() {
    let rig = Rig::new(json!({}));
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    rig.script(json!({"grandchild": true}));
    let t0 = std::time::Instant::now();
    let r = rig.call_for(Duration::from_secs(30));
    assert!(r.reached && r.result.as_ref().is_ok_and(|a| a.text.contains("fake goal")), "a schema-valid answer counts: {r:?}");
    assert!(t0.elapsed() < Duration::from_secs(10), "not held by the grandchild: {:?}", t0.elapsed());
    let l = rig.launches().pop().unwrap();
    assert_eq!(l["proxy"], json!([null, null, null, null]), "a call outside the daemon passes no proxy variable");
    let (_, gc) = pids(&l);
    assert!(ends(gc), "the grandchild {gc} outlived the call");
    rig.script(json!({"grandchild": true, "hang": true}));
    let t0 = std::time::Instant::now();
    let r = rig.call_for(Duration::from_secs(3));
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true });
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    let (pid, gc) = pids(rig.launches().last().unwrap());
    assert!(ends(pid) && ends(gc), "the tree ({pid}, {gc}) outlived the limit");
}

/// The fake as `<dir>\curl.exe`, answering an Anthropic 200 as curl's write-out does, with `more` script keys.
fn fake_curl(dir: &Path, more: Value) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let curl = dir.join("curl.exe");
    std::fs::copy(fake_exe(), &curl).unwrap();
    let mut s = json!({"print": format!("{}\n200", anthropic_ok(ANSWER))});
    for (k, v) in more.as_object().unwrap() {
        s[k] = v.clone();
    }
    std::fs::write(dir.join("fake_claude.json"), s.to_string()).unwrap();
    curl
}

fn curl_call(curl: &Path, timeout: Duration) -> Reply {
    let keys = backend::parse_env("ANTHROPIC_API_KEY=sk-ant-k1\n");
    let schema = summarizer::schema();
    let req = Request { instructions: &instr(), input: "INPUT", schema: &schema, model: "claude-haiku-5-5", effort: "low", timeout, keys: &keys };
    api::with_curl(Api::Anthropic, "http://127.0.0.1:9", curl).call(&req)
}

fn fake_launches(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("fake_claude.log")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn curl_answers_although_a_grandchild_holds_stdout_and_its_tree_ends_after_the_call_and_at_the_limit() {
    let t = TempDir::new("curlrun");
    let bin = t.path().join("bin");
    let curl = fake_curl(&bin, json!({"grandchild": true}));
    let t0 = std::time::Instant::now();
    let r = curl_call(&curl, Duration::from_secs(30));
    assert_eq!((r.result.map(|a| a.text), r.reached), (Ok(ANSWER.to_string()), true));
    assert!(t0.elapsed() < Duration::from_secs(10), "not held by the grandchild: {:?}", t0.elapsed());
    let (_, gc) = pids(fake_launches(&bin).last().unwrap());
    assert!(ends(gc), "the grandchild {gc} outlived the call");
    fake_curl(&bin, json!({"grandchild": true, "hang": true}));
    let r = curl_call(&curl, Duration::from_secs(3));
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true });
    let (pid, gc) = pids(fake_launches(&bin).last().unwrap());
    assert!(ends(pid) && ends(gc), "the tree ({pid}, {gc}) outlived the limit");
}

#[test]
fn a_backend_program_that_exists_but_cannot_run_is_transient_and_reaches_nothing() {
    let cannot_start = |r: &Reply| !r.reached && matches!(&r.result, Err(Failure::Transient(m)) if m.starts_with("cannot start the backend ("));
    let rig = Rig::new(json!({}));
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    std::fs::write(rig.bin.join("claude.exe"), "not a program").unwrap();
    let r = rig.call();
    assert!(cannot_start(&r), "{r:?}");
    let t = TempDir::new("curlbad");
    let bad = t.path().join("curl.exe");
    std::fs::write(&bad, "not a program").unwrap();
    let r = curl_call(&bad, Duration::from_secs(30));
    assert!(cannot_start(&r), "{r:?}");
}

#[test]
fn only_a_missing_program_is_a_setup_stop_and_a_failed_job_step_is_transient() {
    use membaton::proc::Error;
    use std::io::{Error as IoError, ErrorKind};
    let f = |e| backend::not_started(e, claude::NO_EXE);
    assert_eq!(f(Error::Spawn(IoError::from(ErrorKind::NotFound))), Failure::Setup(claude::NO_EXE));
    assert_eq!(f(Error::Spawn(IoError::from(ErrorKind::PermissionDenied))), Failure::Transient("cannot start the backend (permission denied)".into()));
    assert_eq!(f(Error::Job { step: "assign: Access is denied. (os error 5)".into(), pid: 1 }), Failure::Transient("job: assign".into()));
}

const PROXY_MARK: &str = "http://proxy-marker.invalid:9";
const PROXY_NAMES: [&str; 4] = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"];

/// The four proxy variables set to markers.
fn proxy_vars() -> Vec<(&'static str, &'static str)> {
    PROXY_NAMES.iter().map(|k| (*k, if *k == "NO_PROXY" { "marker.invalid" } else { PROXY_MARK })).collect()
}

/// `/admin/summarizer/test` for claude on the daemon at `port`; its JSON answer.
fn admin_claude_test(port: u16, wait: Duration) -> std::io::Result<Value> {
    let auth = format!("Bearer {}", common::harness::TOKEN);
    let headers = [("Authorization", auth.as_str()), ("Content-Type", "application/json")];
    membaton::client::request(port, "POST", "/admin/summarizer/test", &headers, br#"{"backend":"claude"}"#, wait).map(|r| r.json())
}

#[test]
fn proxy_variables_reach_the_summarizer_children_and_not_git() {
    let t = TempDir::new("proxy");
    let bin = t.path().join("bin");
    let exe = install_fake(&bin);
    let repo = t.path().join("repo");
    new_repo(&repo);
    let trace = t.path().join("trace2.json");
    let mut vars: Vec<(&str, &std::ffi::OsStr)> = proxy_vars().into_iter().map(|(k, v)| (k, std::ffi::OsStr::new(v))).collect();
    // git reports the variables it sees among these (a real git; LC_ALL=C of its lookup is the control)
    vars.push(("GIT_TRACE2_ENV_VARS", std::ffi::OsStr::new("LC_ALL,HTTP_PROXY,HTTPS_PROXY,ALL_PROXY,NO_PROXY")));
    vars.push(("GIT_TRACE2_EVENT", trace.as_os_str()));
    let env = Env::start_env(json!({"summarizer": {"backends": ["claude"], "claude_path": exe.to_string_lossy()}}), &vars);
    std::fs::write(env.dir.path().join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=tok\n").unwrap();
    env.hook_ok("session-start", &common::harness::hreq("claude", "session-start", "px1", &repo));
    let tr = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(tr.contains(r#""param":"LC_ALL""#), "git ran under the daemon with trace2 on");
    assert!(PROXY_NAMES.iter().all(|k| !tr.contains(&format!(r#""param":"{k}""#))) && !tr.contains("proxy-marker"), "git saw a proxy variable");
    let v = admin_claude_test(env.port, Duration::from_secs(60)).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    let l = fake_launches(&bin).pop().unwrap();
    assert_eq!(l["proxy"], json!([true, true, true, true]), "each proxy variable reached the backend as the marker");
}

#[test]
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which cargo test's job refuses; run the test executable with --ignored"]
fn ensure_starts_the_daemon_with_the_proxy_variables_of_its_caller() {
    use common::m2c::{Guard, TestHome, membaton, record_daemon};
    let t = TempDir::new("proxyens");
    let exe = install_fake(&t.path().join("bin"));
    let h = TestHome::new(true);
    let s = json!({"daemon": {"port": h.port}, "summarizer": {"backends": ["claude"], "claude_path": exe.to_string_lossy()}});
    std::fs::write(h.path().join("settings.json"), s.to_string()).unwrap();
    std::fs::write(h.path().join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=tok\n").unwrap();
    let g = Guard::new(h.path());
    g.mark();
    let out = membaton(h.path()).arg("ensure").envs(proxy_vars()).output().unwrap();
    record_daemon(&h);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v = admin_claude_test(h.port, Duration::from_secs(60)).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    let l = fake_launches(&t.path().join("bin")).pop().unwrap();
    assert_eq!(l["proxy"], json!([true, true, true, true]), "each proxy variable reached the backend as the marker");
}

#[test]
fn a_killed_daemon_takes_its_summarizer_children_with_it() {
    let t = TempDir::new("djob");
    let bin = t.path().join("bin");
    let exe = install_fake(&bin);
    std::fs::write(bin.join("fake_claude.json"), json!({"grandchild": true, "hang": true}).to_string()).unwrap();
    let mut env = Env::start_with(json!({"summarizer": {"backends": ["claude"], "claude_path": exe.to_string_lossy()}}));
    std::fs::write(env.dir.path().join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=tok\n").unwrap();
    let port = env.port;
    let call = std::thread::spawn(move || admin_claude_test(port, Duration::from_secs(60)));
    let until = std::time::Instant::now() + Duration::from_secs(20);
    let launch = loop {
        if let Some(l) = fake_launches(&bin).pop() {
            break l;
        }
        assert!(std::time::Instant::now() < until, "the daemon started no backend");
        std::thread::sleep(Duration::from_millis(100));
    };
    let (pid, gc) = pids(&launch);
    env.stop();
    assert!(ends(pid) && ends(gc), "the tree ({pid}, {gc}) outlived the killed daemon");
    assert!(call.join().unwrap().is_err(), "the call ended with the daemon");
    let log = std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap_or_default();
    assert!(!log.contains("daemon start job:"), "the daemon joined its job: {log}");
}
