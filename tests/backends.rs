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
use membaton::summarizer::backend::{self, Answer, Failure, Reply, Request, Usage};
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
const ANSWER: &str = r#"{"work":-1,"_rules":[{"quote":"","state":"turn"}],"skip":false,"goal":"fake goal","goal_done":false,"add":{"changed":["c"],"agreed":[{"quote":"","step":"","text":"w"}],"tried":["v"],"open":["o"],"next":["n"]},"remove":[],"items":[],"conflicts":[]}"#;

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
        let req = Request { instructions: &instr(), input: "INPUT", schema: &schema, model: s.model("claude"), effort: s.effort("claude"), max_output: 8000, timeout, keys: &keys, hold_at: None };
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
            let mut req = self.req(ev, sid, &tp);
            // the turn digest (0022): one closed turn with its prompt and answer
            if ev != "session-start" {
                req.rid = turn_rid(Host::Codex, &format!("turn-{sid}"));
            }
            match ev {
                "prompt" => req.prompt = Some(format!("work of {sid}").into()),
                "stop" => req.answer = Some(format!("done {sid}").into()),
                _ => {}
            }
            let r = self.core.hook_at(Host::Codex, &req, w);
            assert!(r.log.is_none(), "{r:?}");
        }
        summarizer::turn::attribute(&self.core).unwrap();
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

    /// The kind of hold a session waits in (0018 U106), if any.
    fn hold(&self, sid: &str) -> Option<String> {
        self.core.conn().query_row("SELECT hold_reason FROM session WHERE session_id=?1", [sid], |r| r.get(0)).unwrap()
    }

    /// (turn rows left, pending, fails) of a session: a row stays until its call's outcome consumes it (0022).
    fn ses(&self, sid: &str) -> (i64, bool, i64) {
        self.core
            .conn()
            .query_row(
                "SELECT (SELECT count(*) FROM turn WHERE session_id=?1), pending_ms IS NOT NULL, fails FROM session WHERE session_id=?1",
                [sid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    fn hook_log(&self) -> String {
        std::fs::read_to_string(self.home.join("logs").join("hook.log")).unwrap_or_default()
    }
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
    let usage = Usage { input: Some(1766), output: Some(737), reasoning: None, cached: Some(0), written: Some(1764) };
    assert_eq!((a.usage, r.reached), (usage, true), "cache tokens count as input");
    let l = &rig.launches()[0];
    let argv: Vec<String> = serde_json::from_value(l["argv"].clone()).unwrap();
    let schema = summarizer::schema().to_string();
    let want = [
        "-p", "--model", "haiku", "--effort", "low", "--tools", "", "--setting-sources", "", "--strict-mcp-config", "--mcp-config", r#"{"mcpServers":{}}"#,
        "--no-session-persistence", "--output-format", "stream-json", "--verbose", "--json-schema", &schema, "--system-prompt", &instr(),
    ];
    assert_eq!(argv[1..], want);
    assert_eq!(l["config_dir"], json!(claude::claude_home(&rig.home).to_string_lossy()), "always MemBaton's Claude folder");
    assert_eq!(l["cwd"], json!(codex::work_dir(&rig.home).to_string_lossy()));
    assert_eq!(l["path"], json!(system32()));
    assert_eq!((&l["token"], &l["stdin"]), (&json!("tok-test-123"), &json!("INPUT")));
    assert_eq!(l["max_output"], json!("8000"));
    let names = |l: &Value| {
        let mut n: Vec<String> = serde_json::from_value::<Vec<String>>(l["env_names"].clone()).unwrap().iter().map(|n| n.to_uppercase()).collect();
        n.sort();
        n
    };
    assert_eq!(names(l), ["APPDATA", "CLAUDE_CODE_MAX_OUTPUT_TOKENS", "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CONFIG_DIR", "LOCALAPPDATA", "PATH", "SYSTEMROOT", "TEMP", "USERPROFILE", "WINDIR"], "no other .env value");
}

#[test]
fn claude_without_the_token_is_the_setup_error_and_starts_no_process() {
    let rig = Rig::new(json!({}));
    let no_token = Reply { result: Err(Failure::Setup(claude::NO_TOKEN)), reached: false, quota: None };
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
    assert_eq!(c(claude_err(Value::Null, "x", "error_max_structured_output_retries")), Err(Failure::Unusable(Usage::default())));
    assert!(matches!(c(claude_err(json!(500), "x", "success")), Err(Failure::Transient(_))));
    assert!(matches!(c(claude_err(Value::Null, "usage limit reached", "success")), Err(Failure::Transient(_))), "a limit with status null stays transient");
    assert_eq!(c(json!({"type": "result", "is_error": false})), Err(Failure::Unusable(Usage::default())), "no structured_output");
    for out in ["not json", "[1]", "{}{}", "", "{\"type\":\"system\"}\n{\"type\":\"rate_limit_event\"}\n", "{\"is_error\":false,\"structured_output\":{}}"] {
        assert!(matches!(claude::classify(out.as_bytes()).0, Err(Failure::Transient(_))), "{out:?}");
    }
    // 0084: the last result line counts, whatever stands around it
    let line = |v: i64| json!({"type": "result", "is_error": false, "structured_output": {"n": v}}).to_string();
    let out = format!("Warning: x\n{}\r\n{}\n[2]\n{}\n{{\"type\": \"result\"\n", json!({"type": "system", "is_error": true}), line(1), line(2));
    assert_eq!(claude::classify(out.as_bytes()).0.unwrap().text, r#"{"n":2}"#);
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

/// What the CLI 0065 looked at reports for an answer cut at the output limit, against a local server.
#[test]
fn a_cut_answer_of_claude_is_told_from_an_unusable_one() {
    let usage = json!({"input_tokens": 400, "cache_creation_input_tokens": 28, "cache_read_input_tokens": 20, "output_tokens": 2560, "output_tokens_details": {"thinking_tokens": 2400}});
    let whole = Usage { input: Some(448), output: Some(2560), reasoning: Some(2400), cached: Some(20), written: Some(28) };
    let cut = Err(Failure::Cut(whole));
    let with = |mut v: Value, more: Value| {
        v["usage"] = usage.clone();
        for (k, x) in more.as_object().unwrap() {
            v[k] = x.clone();
        }
        claude::classify(v.to_string().as_bytes()).0
    };
    let retries = || claude_err(Value::Null, "", "error_max_structured_output_retries");
    assert_eq!(with(retries(), json!({"stop_reason": "max_tokens"})), cut, "the tool call was cut");
    assert_eq!(with(claude_err(Value::Null, "API Error: Claude's response exceeded the 8000 output token maximum.", "success"), json!({"api_error": "max_output_tokens", "stop_reason": "stop_sequence"})), cut, "the text was cut");
    assert_eq!(with(retries(), json!({"stop_reason": "end_turn"})), Err(Failure::Unusable(whole)));
    assert!(matches!(with(claude_err(Value::Null, "x", "success"), json!({"stop_reason": "max_tokens"})), Err(Failure::Transient(_))));
    assert_eq!(with(claude_err(json!(401), "x", "success"), json!({"api_error": "max_output_tokens"})), Err(Failure::Setup(claude::TOKEN_REJECTED)));
}

#[test]
fn an_effort_or_limit_that_claude_does_not_take_is_its_setup_error() {
    for text in ["API Error: 400 This model does not support the effort parameter.", "API Error: 400 thinking.type: x", "API Error: 400 max_tokens: 64000 > 32000"] {
        let (r, note) = claude::classify(claude_err(json!(400), text, "success").to_string().as_bytes());
        assert_eq!(r, Err(Failure::Setup(claude::REFUSED_LIMITS)), "{text}");
        assert!(!note.unwrap().contains("API Error"), "the message is not logged");
    }
    // a word the CLI would run at its default is refused before a process starts
    let rig = Rig::new(json!({"claude": {"effort": "minimal"}}));
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    assert_eq!(rig.call(), Reply { result: Err(Failure::Setup(claude::WRONG_EFFORT)), reached: false, quota: None });
    assert!(rig.launches().is_empty());
    for effort in claude::EFFORTS {
        let rig = Rig::new(json!({"claude": {"effort": effort}}));
        rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
        assert!(rig.call().result.is_ok());
        assert_eq!(rig.launches()[0]["argv"][5], json!(effort));
    }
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
    assert_eq!(rig.ses("A"), (1, true, 0));
    rig.check(t + 30 * MIN);
    assert_eq!(rig.launches().len(), 1);
    // a 400 is a malformed answer (0022): no sample and no hold; the snapshot becomes a retry unit, and the second one consumes it
    unpause();
    rig.script(json!({"result": claude_err(json!(400), "x", "success")}));
    rig.check(t + 31 * MIN);
    assert_eq!(rig.outcomes()[1..], ["malformed"]);
    assert_eq!((rig.ses("A"), rig.hold("A").as_deref()), ((1, true, 0), None));
    rig.script(json!({"result": claude_err(json!(400), "x", "success")}));
    rig.check(t + 40 * MIN);
    assert_eq!(rig.outcomes()[1..], ["malformed", "skipped_malformed"]);
    assert_eq!(rig.ses("A"), (0, false, 0), "the unit is consumed; no checkpoint");
    assert!(ta.exists());
    // the malformed path: 400, the retries subtype, a missing and a schema-invalid structured_output
    let bad_schema = json!({"type": "result", "is_error": false, "structured_output": {"work":-1,"_rules": [{"quote":"","state":"turn"}], "skip": false}});
    let missing = json!({"type": "result", "is_error": false});
    let retries = claude_err(Value::Null, "x", "error_max_structured_output_retries");
    for (n, first) in [claude_err(json!(400), "x", "success"), retries, missing, bad_schema].into_iter().enumerate() {
        unpause();
        rig.script(json!({"result": first}));
        let sid = format!("R{n}");
        let w = t + (100 + 10 * n as i64) * MIN;
        let tp = rig.pending(&sid, w);
        rig.check(w + 6 * MIN);
        assert_eq!(rig.outcomes().last().map(String::as_str), Some("malformed"), "case {n}");
        assert_eq!((rig.ses(&sid), rig.hold(&sid).as_deref()), ((1, true, 0), None), "case {n}");
        assert!(tp.exists());
        // the unit would be called again by the next case's check: end it here
        rig.core.conn().execute("DELETE FROM turn WHERE session_id=?1", [&sid]).unwrap();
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

type Replies = Arc<Mutex<VecDeque<(u16, Vec<String>, String)>>>;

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
                let (status, extra, text) = r.lock().unwrap().pop_front().unwrap_or((500, vec![], "{}".into()));
                let extra: String = extra.iter().map(|h| format!("{h}\r\n")).collect();
                let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        Stub { url, got, replies }
    }

    fn reply(&self, status: u16, body: impl ToString) {
        self.reply_with(status, &[], body);
    }

    /// A reply with these extra response header lines.
    fn reply_with(&self, status: u16, headers: &[&str], body: impl ToString) {
        self.replies.lock().unwrap().push_back((status, headers.iter().map(|h| h.to_string()).collect(), body.to_string()));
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
    let req = Request { instructions: &instr(), input, schema: &schema, model, effort, max_output: 8000, timeout: Duration::from_secs(30), keys: &keys, hold_at: None };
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
                let system = json!([{"type": "text", "text": i, "cache_control": {"type": "ephemeral", "ttl": "1h"}}]);
                let mut b = json!({"model": "claude-haiku-5-5", "max_tokens": 8000, "system": system, "messages": [{"role": "user", "content": input}],
                    "output_config": {"format": {"type": "json_schema", "schema": schema}, "effort": "low"}});
                if effort == "none" {
                    b["thinking"] = json!({"type": "disabled"});
                }
                (b, anthropic_ok(ANSWER))
            }
            Api::OpenAi => (
                json!({"model": "gpt-6-luna", "prompt_cache_options": {"mode": "explicit"}, "reasoning": {"effort": effort},
                    "input": [{"role": "developer", "content": [{"type": "input_text", "text": i, "prompt_cache_breakpoint": {"mode": "explicit"}}]}, {"role": "user", "content": input}],
                    "text": {"format": {"type": "json_schema", "name": "checkpoint", "schema": schema, "strict": true}}, "max_output_tokens": 8000, "store": false}),
                openai_ok(ANSWER),
            ),
        };
        stub.reply(200, ok);
        let r = call_api(api, &stub.url, input, effort);
        let tokens = if api == Api::Anthropic { (896, 319) } else { (391, 143) };
        let usage = Usage { input: Some(tokens.0), output: Some(tokens.1), ..Usage::default() };
        assert_eq!(r, Reply { result: Ok(Answer { text: ANSWER.into(), usage }), reached: true, quota: None }, "{api:?} {effort}");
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

/// 0065 spec 4.1, 4.3 and 5.1: any word goes out as it is, with the limit; an OpenAI model that takes no breakpoint gets the request without one.
#[test]
fn the_effort_the_limit_and_the_cache_mark_of_a_request() {
    let schema = json!({"type": "object"});
    let keys = backend::parse_env("");
    let body = |api, model: &str, effort: &str, max_output| api::body(api, &Request { instructions: "I", input: "X", schema: &schema, model, effort, max_output, timeout: Duration::from_secs(30), keys: &keys, hold_at: None });
    let a = body(Api::Anthropic, "m", "xhigh", 16_000);
    assert_eq!((&a["output_config"]["effort"], &a["max_tokens"], a.get("thinking")), (&json!("xhigh"), &json!(16_000), None));
    let a = body(Api::Anthropic, "m", "none", 500);
    assert_eq!((&a["output_config"]["effort"], &a["max_tokens"], &a["thinking"]), (&json!("low"), &json!(500), &json!({"type": "disabled"})));
    for model in ["gpt-5.6", "gpt-5.6-luna", "gpt-5.10", "gpt-6-luna", "gpt-6.2-sol", "gpt-10"] {
        let o = body(Api::OpenAi, model, "minimal", 64_000);
        assert_eq!((&o["reasoning"]["effort"], &o["max_output_tokens"], &o["prompt_cache_options"]["mode"]), (&json!("minimal"), &json!(64_000), &json!("explicit")), "{model}");
        assert!(o.get("instructions").is_none() && o["input"][0]["content"][0]["text"] == "I" && o["input"][1] == json!({"role": "user", "content": "X"}), "{model}: {o}");
    }
    for model in ["gpt-5.5", "gpt-5", "gpt-4.1-mini", "o5", "luna", "gpt-", "gpt-x.9", "gpt-6.x", "my-gpt-6"] {
        let o = body(Api::OpenAi, model, "low", 8000);
        assert!(o["instructions"] == "I" && o["input"] == "X" && !o.to_string().contains("prompt_cache"), "{model}: {o}");
    }
}

#[test]
fn an_effort_that_is_no_word_reaches_no_api() {
    let stub = Stub::start();
    for api in [Api::Anthropic, Api::OpenAi] {
        for effort in ["", "High", "x-high", "abcdefghijklmnopq"] {
            assert_eq!(call_api(api, &stub.url, "x", effort), Reply { result: Err(Failure::Setup(api.wrong_effort())), reached: false, quota: None }, "{effort}");
        }
    }
    assert!(stub.got().is_empty());
}

/// 0065 spec 4.2 and 4.4, by status and body alone.
#[test]
fn a_refused_setting_and_a_cut_answer_of_both_apis() {
    let (an, oa) = (Api::Anthropic, Api::OpenAi);
    let c = |api, status: u16, body: Value| api::classify(api, Some(status), &body.to_string());
    let message = |m: &str| json!({"type": "error", "error": {"type": "invalid_request_error", "message": m}});
    for m in ["This model does not support the effort parameter.", "adaptive thinking is not supported on this model", "max_tokens: 64000 > 32000, which is the maximum"] {
        assert_eq!(c(an, 400, message(m)), Err(Failure::Setup(an.refused_limits())), "{m}");
    }
    assert_eq!(c(an, 400, message("messages: text content blocks must be non-empty")), Err(Failure::InputFault));
    for p in ["reasoning.effort", "reasoning", "max_output_tokens"] {
        assert_eq!(c(oa, 400, json!({"error": {"param": p, "message": "x"}})), Err(Failure::Setup(oa.refused_limits())), "{p}");
    }
    for e in [json!({"param": "input", "message": "effort"}), json!({"param": null, "message": "max_output_tokens"})] {
        assert_eq!(c(oa, 400, json!({"error": e})), Err(Failure::InputFault), "only the parameter tells");
    }
    let mut a = anthropic_ok("{\"work\":");
    a["stop_reason"] = json!("max_tokens");
    a["usage"] = json!({"input_tokens": 50, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 850, "output_tokens": 8000, "output_tokens_details": {"thinking_tokens": 7000}});
    assert_eq!(c(an, 200, a), Err(Failure::Cut(Usage { input: Some(900), output: Some(8000), reasoning: Some(7000), cached: Some(850), written: Some(0) })), "the whole input");
    let cut = |reason: &str| {
        json!({"status": "incomplete", "incomplete_details": {"reason": reason}, "output": [{"type": "reasoning"}],
            "usage": {"input_tokens": 900, "input_tokens_details": {"cached_tokens": 768, "cache_write_tokens": 128}, "output_tokens": 8000, "output_tokens_details": {"reasoning_tokens": 8000}}})
    };
    let usage = Usage { input: Some(900), output: Some(8000), reasoning: Some(8000), cached: Some(768), written: Some(128) };
    assert_eq!(c(oa, 200, cut("max_output_tokens")), Err(Failure::Cut(usage)));
    assert_eq!(c(oa, 200, cut("content_filter")), Err(Failure::Unusable(usage)), "what a filtered answer cost is known");
    let mut refused = cut("max_output_tokens");
    refused["output"] = json!([{"type": "message", "content": [{"type": "refusal", "refusal": "no"}]}]);
    assert_eq!(c(oa, 200, refused), Err(Failure::Unusable(usage)), "a refusal is no cut answer");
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
    assert_eq!(via(oa, 429, "Too Many Requests"), Err(Failure::Limit(None)), "a 429 whose body is not JSON is a usage limit without a deadline");
    assert_eq!(via(an, 200, &anthropic_ok("not json").to_string()).map(|a| a.text), Ok("not json".to_string()), "the schema check is the scheduler's");
    // nothing listening: no status
    let closed = format!("http://127.0.0.1:{}", common::harness::free_port());
    assert_eq!(call_api(an, &closed, "x", "low").result, Err(Failure::Transient("no HTTP status".into())));
    // a missing, empty or blank key reaches nothing
    let schema = summarizer::schema();
    for (api, text) in [(oa, ""), (an, "ANTHROPIC_API_KEY=\" \"\n"), (oa, "OPENAI_API_KEY=''\n"), (an, "ANTHROPIC_API_KEY=\n")] {
        let keys = backend::parse_env(text);
        let req = Request { instructions: "i", input: "x", schema: &schema, model: "m", effort: "low", max_output: 8000, timeout: Duration::from_secs(30), keys: &keys, hold_at: None };
        assert_eq!(api::with_base(api, &stub.url).call(&req), Reply { result: Err(Failure::Setup(api.no_key())), reached: false, quota: None });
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
    // Anthropic answers 400 for a limit that the user set, told by the start of its message, before the rule on the effort (0079 spec 1)
    let own = |status, kind: &str, m: &str| c(an, Some(status), json!({"type": "error", "error": {"type": kind, "message": m}}));
    for m in [
        "You have reached your specified API usage limits. You will regain access on 2026-09-01 at 00:00 UTC.",
        "You have reached your specified workspace API usage limits. You will regain access on 2026-09-01 at 00:00 UTC.",
        "You have reached your specified API usage limits, whatever the effort or max_tokens.",
    ] {
        assert_eq!(own(400, "invalid_request_error", m), Err(Failure::Setup(an.spend())), "{m}");
        assert_eq!(own(400, "another_error", &m.replace("effort or max_tokens", "rest")), Err(Failure::InputFault), "another type: {m}");
        assert!(matches!(own(500, "invalid_request_error", m), Err(Failure::Transient(_))), "another status: {m}");
        assert_eq!(c(oa, Some(400), json!({"error": {"type": "invalid_request_error", "message": m}})), Err(Failure::InputFault), "another API: {m}");
    }
    for m in ["messages.0: You have reached your specified API usage limits", "You have reached your specified number of blocks", "Your credit balance is too low"] {
        assert_eq!(own(400, "invalid_request_error", m), Err(Failure::InputFault), "{m}");
    }
    // the billing codes belong to their own API only
    assert_eq!(c(an, Some(429), json!({"error": {"code": "credit_balance_exhausted"}})), Err(Failure::Limit(None)), "another API's billing code is no spend limit");
    assert!(matches!(c(oa, Some(402), json!({})), Err(Failure::Transient(_))));
    // 2. 401, 403, 404; 3. 400; 4. the rest, or no status
    for (api, s) in [(an, 401), (an, 403), (an, 404), (oa, 401), (oa, 403), (oa, 404)] {
        assert_eq!(c(api, Some(s), json!({})), Err(Failure::Setup(api.refused())), "{api:?} {s}");
    }
    assert_eq!(c(oa, Some(400), json!({})), Err(Failure::InputFault));
    for s in [Some(500), Some(502), Some(529), Some(503), Some(201), None] {
        assert!(matches!(c(an, s, json!({"error": {"type": "rate_limit_error"}})), Err(Failure::Transient(_))), "{s:?}");
        assert!(matches!(c(oa, s, json!({"error": {"code": "rate_limit_exceeded"}})), Err(Failure::Transient(_))), "{s:?}");
    }
    // HTTP 200: the answer, or an unusable one with what it cost
    let ok = Some(200);
    let used = |input, output| Usage { input: Some(input), output: Some(output), ..Usage::default() };
    assert_eq!(c(an, ok, anthropic_ok(ANSWER)).map(|a| a.text), Ok(ANSWER.to_string()));
    let mut v = anthropic_ok(ANSWER);
    v["stop_reason"] = json!("refusal");
    assert_eq!(c(an, ok, v), Err(Failure::Unusable(used(896, 319))), "refusal");
    assert_eq!(c(an, ok, json!({"content": [{"type": "thinking", "thinking": "t"}], "stop_reason": "end_turn"})), Err(Failure::Unusable(Usage::default())), "end_turn without a text block");
    assert_eq!(c(oa, ok, openai_ok(ANSWER)).map(|a| a.text), Ok(ANSWER.to_string()));
    let mut v = openai_ok(ANSWER);
    v["status"] = json!("incomplete");
    assert_eq!(c(oa, ok, v), Err(Failure::Unusable(used(391, 143))), "incomplete");
    let refusal = json!({"status": "completed", "output": [{"type": "message", "content": [{"type": "refusal", "refusal": "no"}]}]});
    assert_eq!(c(oa, ok, refusal), Err(Failure::Unusable(Usage::default())));
    assert_eq!(c(oa, ok, json!({"status": "completed", "output": [{"type": "reasoning"}]})), Err(Failure::Unusable(Usage::default())), "completed without a message item");
    assert_eq!(api::classify(an, ok, "not json"), Err(Failure::Unusable(Usage::default())));
}

#[test]
fn api_input_faults_and_unusable_answers_through_the_scheduler() {
    let stub = Stub::start();
    let rig = Rig::api(Api::Anthropic, &stub);
    let t = rig.t;
    let n = || stub.got().len();
    // a 400 for one session's input is a malformed answer (0022): one call, no sample and no hold; its snapshot becomes a retry unit
    stub.reply(400, json!({"type": "error", "error": {"type": "invalid_request_error"}}));
    let ta = rig.pending("A", t);
    rig.check(t + 6 * MIN);
    assert_eq!(rig.outcomes(), ["malformed"]);
    assert_eq!((rig.ses("A"), rig.hold("A").as_deref(), n()), ((1, true, 0), None, 1));
    assert!(ta.exists());
    assert_eq!(rig.meta("summary_stop_cause_anthropic"), None);
    // the second one consumes the unit with the fixed outcome and writes nothing
    stub.reply(400, json!({"type": "error", "error": {"type": "invalid_request_error"}}));
    rig.check(t + 20 * MIN);
    assert_eq!(rig.outcomes(), ["malformed", "skipped_malformed"]);
    assert_eq!((rig.ses("A"), n()), ((0, false, 0), 2));
    // unusable answers count the same way: the input once, then once more on the same turns, never a sample
    let mut refusal = anthropic_ok(ANSWER);
    refusal["stop_reason"] = json!("refusal");
    let cases = [refusal, anthropic_ok(r#"{"work":-1,"_rules": [{"quote":"","state":"turn"}], "skip": false}"#), json!({"content": [], "stop_reason": "end_turn"})];
    for (k, bad) in cases.into_iter().enumerate() {
        let before = n();
        stub.reply(200, bad);
        let sid = format!("U{k}");
        let w = t + (30 + 30 * k as i64) * MIN;
        let tp = rig.pending(&sid, w);
        rig.check(w + 6 * MIN);
        assert_eq!((n() - before, rig.ses(&sid), rig.hold(&sid).as_deref()), (1, (1, true, 0), None), "case {k}: {:?} {:?}", rig.outcomes(), rig.meta("summary_stop_cause_anthropic"));
        assert!(tp.exists());
        rig.core.conn().execute("DELETE FROM turn WHERE session_id=?1", [&sid]).unwrap();
    }
    // an answer cut at the limit goes out once more in the same run, with twice the limit and nothing else changed (0065 spec 4.4)
    let mut cut = anthropic_ok(ANSWER);
    cut["stop_reason"] = json!("max_tokens");
    let before = n();
    stub.reply(200, cut);
    stub.reply(200, anthropic_ok(ANSWER));
    rig.pending("C0", t + 130 * MIN);
    rig.check(t + 136 * MIN);
    let mut sent: Vec<Value> = stub.got()[before..].iter().map(|g| serde_json::from_slice(&g.body).unwrap()).collect();
    assert_eq!(sent.iter().map(|b| b["max_tokens"].as_i64().unwrap()).collect::<Vec<_>>(), [8000, 16_000]);
    sent[1]["max_tokens"] = json!(8000);
    assert_eq!(sent[0], sent[1]);
    assert_eq!((&rig.outcomes()[rig.outcomes().len() - 2..], rig.ses("C0").0), (&["cut".to_string(), "written".into()][..], 0));
    // a refused effort or limit stops the backend and costs no turn (0065 spec 4.2)
    stub.reply(400, json!({"type": "error", "error": {"type": "invalid_request_error", "message": "CANARY-91: effort is not supported"}}));
    rig.pending("C1", t + 140 * MIN);
    rig.check(t + 146 * MIN);
    assert_eq!((rig.meta("summary_stop_cause_anthropic").as_deref(), rig.ses("C1").0), (Some(Api::Anthropic.refused_limits()), 1));
    assert!(!rig.hook_log().contains("CANARY-91"), "the message is never logged");
    rig.core.conn().execute_batch("DELETE FROM meta WHERE k LIKE 'summary_stop%'; DELETE FROM turn WHERE session_id='C1'; UPDATE session SET pending_ms=NULL WHERE session_id='C1';").unwrap();
    // Anthropic's limit that the user set stops the backend and costs no turn either (0079 spec 1)
    stub.reply(400, json!({"type": "error", "error": {"type": "invalid_request_error", "message": "You have reached your specified API usage limits. You will regain access on 2026-09-01 at 00:00 UTC."}}));
    rig.pending("C2", t + 150 * MIN);
    rig.check(t + 156 * MIN);
    assert_eq!((rig.outcomes().last().map(String::as_str), rig.meta("summary_stop_cause_anthropic").as_deref(), rig.ses("C2").0), (Some("setup_error"), Some(Api::Anthropic.spend()), 1));
    assert!(!rig.hook_log().contains("regain access"), "the message is never logged");
    rig.core.conn().execute_batch("DELETE FROM meta WHERE k LIKE 'summary_stop%'; DELETE FROM turn WHERE session_id='C2'; UPDATE session SET pending_ms=NULL WHERE session_id='C2';").unwrap();
    // a 500 is retried
    stub.reply(500, json!({}));
    rig.pending("T0", t + 160 * MIN);
    rig.check(t + 166 * MIN);
    assert_eq!((rig.outcomes().last().map(String::as_str), rig.ses("T0").2), (Some("failed"), 1));
    rig.core.conn().execute("UPDATE session SET pending_ms=NULL WHERE session_id='T0'", []).unwrap();
    // a rate limit that is no spend limit pauses the backend for `limit_retry_minutes`: fails unchanged, no further call
    stub.reply(429, json!({"error": {"type": "rate_limit_error"}}));
    rig.pending("T1", t + 170 * MIN);
    rig.check(t + 176 * MIN);
    assert_eq!((rig.outcomes().last().map(String::as_str), rig.ses("T1").2), (Some("limited"), 0));
    assert_eq!(rig.meta("summary_limit_until_anthropic"), Some((t + 236 * MIN).to_string()));
    rig.core.conn().execute("DELETE FROM meta WHERE k='summary_limit_until_anthropic'", []).unwrap();
    rig.core.conn().execute("UPDATE session SET pending_ms=NULL WHERE session_id='T1'", []).unwrap();
    // openai: incomplete and a refusal item are malformed answers too
    let stub = Stub::start();
    let rig = Rig::api(Api::OpenAi, &stub);
    let mut incomplete = openai_ok(ANSWER);
    incomplete["status"] = json!("incomplete");
    let refusal = json!({"status": "completed", "output": [{"type": "message", "content": [{"type": "refusal", "refusal": "no"}]}]});
    for (k, bad) in [incomplete, refusal].into_iter().enumerate() {
        stub.reply(200, bad);
        let sid = format!("O{k}");
        let w = t + 10 * k as i64 * MIN;
        let tp = rig.pending(&sid, w);
        rig.check(w + 6 * MIN);
        assert_eq!((rig.ses(&sid), rig.hold(&sid).as_deref()), ((1, true, 0), None), "case {k}");
        assert!(tp.exists());
        rig.core.conn().execute("DELETE FROM turn WHERE session_id=?1", [&sid]).unwrap();
    }
    assert_eq!(rig.outcomes(), ["malformed", "malformed"]);
}

#[test]
fn through_the_daemon_the_test_url_is_used_and_the_key_reaches_no_log_or_summary_log() {
    let stub = Stub::start();
    stub.reply(200, anthropic_ok(ANSWER));
    let env = Env::start_env(json!({"summarizer": {"backends": ["anthropic"]}}), &[("MEMBATON_TEST_SUMMARIZER_URL", std::ffi::OsStr::new(&stub.url))]);
    let key = "sk-ant-api03-SECRETKEYVALUE0123456789abcdef";
    std::fs::write(env.dir.path().join(".env"), format!("ANTHROPIC_API_KEY={key}\n")).unwrap();
    let auth = format!("Bearer {}", common::harness::TOKEN);
    let post = || env.raw("POST", "/admin/summarizer/test", &[("Authorization", &auth), ("Content-Type", "application/json")], br#"{"backend": "anthropic", "wait_ms": 1830000}"#).json();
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
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true, quota: None });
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
    let req = Request { instructions: &instr(), input: "INPUT", schema: &schema, model: "claude-haiku-5-5", effort: "low", max_output: 8000, timeout, keys: &keys, hold_at: None };
    api::with_curl(Api::Anthropic, "http://127.0.0.1:9", curl).call(&req)
}

fn fake_launches(dir: &Path) -> Vec<Value> {
    // a line still being written (the reader polls beside the writer) is left for the next read
    std::fs::read_to_string(dir.join("fake_claude.log")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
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
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true, quota: None });
    let (pid, gc) = pids(fake_launches(&bin).last().unwrap());
    assert!(ends(pid) && ends(gc), "the tree ({pid}, {gc}) outlived the limit");
}

#[test]
fn a_backend_program_that_exists_but_cannot_run_is_transient_and_reaches_nothing() {
    use std::os::windows::fs::OpenOptionsExt;
    let cannot_start = |r: &Reply| !r.reached && matches!(&r.result, Err(Failure::Transient(m)) if m.starts_with("cannot start the backend ("));
    let rig = Rig::new(json!({}));
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    // Deny the loader access to a real PE; a text .exe opens Windows' 16-bit application dialog.
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(rig.bin.join("claude.exe")).unwrap();
    let r = rig.call();
    assert!(cannot_start(&r), "{r:?}");
    assert!(rig.launches().is_empty());
    drop(held);
    assert!(rig.call().result.is_ok(), "the executable runs after its handle closes");
    let t = TempDir::new("curlbad");
    let bad = fake_curl(t.path(), json!({}));
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&bad).unwrap();
    let r = curl_call(&bad, Duration::from_secs(30));
    assert!(cannot_start(&r), "{r:?}");
    assert!(fake_launches(t.path()).is_empty());
    drop(held);
    assert!(curl_call(&bad, Duration::from_secs(30)).result.is_ok(), "the executable runs after its handle closes");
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
    membaton::client::request(port, "POST", "/admin/summarizer/test", &headers, br#"{"backend":"claude","wait_ms":1830000}"#, wait).map(|r| r.json())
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
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which an older Cargo's test job refuses; run the test executable with --ignored"]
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


// ---- 0016 P3: the daemon's shutdown order and deadline ----

/// Size and modification time of the database and its WAL.
fn db_files(home: &Path) -> Vec<(u64, Option<std::time::SystemTime>)> {
    ["membaton.db", "membaton.db-wal"].iter().map(|n| std::fs::metadata(home.join(n)).map_or((0, None), |m| (m.len(), m.modified().ok()))).collect()
}

fn post_shutdown(port: u16) -> u16 {
    let auth = format!("Bearer {}", common::harness::TOKEN);
    membaton::client::request(port, "POST", "/admin/shutdown", &[("Authorization", &auth)], b"", Duration::from_secs(5)).unwrap().status
}

#[test]
fn shutdown_ends_a_test_call_and_a_hook_s_wait_and_frees_the_lock_after_the_last_write_within_5_s() {
    use std::time::Instant;
    let t = TempDir::new("shut");
    let bin = t.path().join("bin");
    let exe = install_fake(&bin);
    // the backend answers, then hangs with a grandchild holding its output: the call stays in flight
    std::fs::write(bin.join("fake_claude.json"), json!({"grandchild": true, "hang": true}).to_string()).unwrap();
    let repo = t.path().join("repo");
    new_repo(&repo);
    let mut env = Env::start_with(json!({"summarizer": {"backends": ["claude"], "claude_path": exe.to_string_lossy(), "timeout_seconds": 120}}));
    std::fs::write(env.dir.path().join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=tok\n").unwrap();
    let port = env.port;
    let call = std::thread::spawn(move || admin_claude_test(port, Duration::from_secs(60)));
    let until = Instant::now() + Duration::from_secs(20);
    let launch = loop {
        if let Some(l) = fake_launches(&bin).pop() {
            break l;
        }
        assert!(Instant::now() < until, "the daemon started no backend");
        std::thread::sleep(Duration::from_millis(100));
    };
    let (pid, gc) = pids(&launch);
    // a Stop hook: its delivery check waits 2 s after it
    env.hook_ok("session-start", &common::harness::hreq("claude", "session-start", "sd1", &repo));
    env.hook_ok("stop", &common::harness::hreq("claude", "stop", "sd1", &repo));
    let rows = common::harness::count(&env.db(), "SELECT count(*) FROM summary_log");
    let daemon = membaton::proc::Process::open(env.pid()).expect("the daemon process");
    let t0 = Instant::now();
    assert_eq!(post_shutdown(port), 200);
    let v = call.join().unwrap().expect("the test call answered");
    assert_eq!((&v["ok"], &v["error"]), (&json!(false), &json!("the daemon is stopping")), "{v}");
    while membaton::daemon::read_lock(env.dir.path()).unwrap() != membaton::daemon::LockState::Free {
        assert!(t0.elapsed() < Duration::from_secs(6), "daemon.lock still held");
        std::thread::sleep(Duration::from_millis(5));
    }
    let at_release = db_files(env.dir.path());
    assert!(daemon.wait(Duration::from_secs(5).saturating_sub(t0.elapsed())), "the process did not end within 5 s of the shutdown");
    env.wait_exit();
    assert!(ends(pid) && ends(gc), "the backend's tree ({pid}, {gc}) outlived the daemon");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(db_files(env.dir.path()), at_release, "a database write followed the lock's release");
    assert_eq!(common::harness::count(&env.db(), "SELECT count(*) FROM summary_log"), rows, "the ended test wrote no row");
    let log = std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap_or_default();
    assert!(!log.contains("did not end within"), "{log}");
}

#[test]
fn a_shutdown_step_past_the_deadline_ends_the_process_at_the_deadline() {
    let _timed = timed();
    use std::time::Instant;
    let mut env = Env::start();
    // debug builds: a blocking task that ignores the stop flag holds the runtime's shutdown
    std::fs::write(env.dir.path().join("test-shutdown-stall"), "").unwrap();
    let daemon = membaton::proc::Process::open(env.pid()).expect("the daemon process");
    let t0 = Instant::now();
    assert_eq!(post_shutdown(env.port), 200);
    assert!(daemon.wait(Duration::from_secs(10)), "the process did not end");
    let took = t0.elapsed();
    assert_eq!(env.wait_exit(), Some(1), "ended by the deadline thread");
    assert!(took >= Duration::from_millis(4950) && took < Duration::from_millis(5500), "{took:?}");
    // the line is best effort (0016 spec 4); its wording and write are tested in daemon.rs with controlled steps
    assert_eq!(membaton::daemon::read_lock(env.dir.path()).unwrap(), membaton::daemon::LockState::Free, "Windows released the lock with the process");
}


#[test]
fn a_stalled_log_open_does_not_hold_the_process_past_the_deadline() {
    let _timed = timed();
    use std::time::Instant;
    let mut env = Env::start();
    // a stalled step, and the log thread stalled before it opens the log file (debug builds, test home)
    std::fs::write(env.dir.path().join("test-shutdown-stall"), "").unwrap();
    std::fs::write(env.dir.path().join("test-log-stall"), "").unwrap();
    let daemon = membaton::proc::Process::open(env.pid()).expect("the daemon process");
    let t0 = Instant::now();
    assert_eq!(post_shutdown(env.port), 200);
    assert!(daemon.wait(Duration::from_secs(10)), "the process did not end");
    let took = t0.elapsed();
    assert_eq!(env.wait_exit(), Some(1), "ended by the deadline thread");
    assert!(took >= Duration::from_millis(4950) && took < Duration::from_millis(5500), "ended at the one deadline: {took:?}");
    assert_eq!(membaton::daemon::read_lock(env.dir.path()).unwrap(), membaton::daemon::LockState::Free);
    let log = std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap_or_default();
    assert!(!log.contains("did not end within"), "the stalled log thread wrote no line: {log}");
}

#[test]
fn a_stalled_log_write_does_not_hold_the_process_past_the_deadline() {
    let _timed = timed();
    use std::time::Instant;
    let mut env = Env::start();
    // a stalled step, and the log thread stalled with the log file open, in place of its write (debug builds, test home)
    std::fs::write(env.dir.path().join("test-shutdown-stall"), "").unwrap();
    std::fs::write(env.dir.path().join("test-log-write-stall"), "").unwrap();
    let daemon = membaton::proc::Process::open(env.pid()).expect("the daemon process");
    let t0 = Instant::now();
    assert_eq!(post_shutdown(env.port), 200);
    assert!(daemon.wait(Duration::from_secs(10)), "the process did not end");
    let took = t0.elapsed();
    assert_eq!(env.wait_exit(), Some(1), "ended by the deadline thread");
    assert!(took >= Duration::from_millis(4950) && took < Duration::from_millis(5500), "ended at the one deadline: {took:?}");
    assert_eq!(membaton::daemon::read_lock(env.dir.path()).unwrap(), membaton::daemon::LockState::Free);
    let log = std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap_or_default();
    assert!(!log.contains("did not end within"), "the stalled log thread wrote no line: {log}");
}

/// A daemon whose first tick is held in progress (debug builds: `MEMBATON_TEST_TICK_HOLD`) until `hold` is removed.
fn held_tick(hold: &Path) -> Env {
    std::fs::write(hold, "").unwrap();
    let env = Env::start_env(json!({}), &[("MEMBATON_TEST_TICK_HOLD", hold.as_os_str())]);
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while !hold.with_extension("entered").exists() {
        assert!(std::time::Instant::now() < until, "the tick did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    env
}

#[test]
fn shutdown_keeps_the_lock_until_a_tick_in_progress_ends_and_writes_nothing_after_it() {
    let _timed = timed();
    use std::time::Instant;
    let t = TempDir::new("tickhold");
    let hold = t.path().join("tick.hold");
    let mut env = held_tick(&hold);
    let daemon = membaton::proc::Process::open(env.pid()).expect("the daemon process");
    let t0 = Instant::now();
    assert_eq!(post_shutdown(env.port), 200);
    std::thread::sleep(Duration::from_millis(1500));
    assert_ne!(membaton::daemon::read_lock(env.dir.path()).unwrap(), membaton::daemon::LockState::Free, "the lock is kept while the tick runs");
    assert!(!daemon.wait(Duration::ZERO));
    std::fs::remove_file(&hold).unwrap();
    while membaton::daemon::read_lock(env.dir.path()).unwrap() != membaton::daemon::LockState::Free {
        assert!(t0.elapsed() < Duration::from_secs(6), "daemon.lock still held");
        std::thread::sleep(Duration::from_millis(5));
    }
    let at_release = db_files(env.dir.path());
    assert!(daemon.wait(Duration::from_secs(5).saturating_sub(t0.elapsed())), "the process did not end within 5 s of the shutdown");
    env.wait_exit();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(db_files(env.dir.path()), at_release, "a database write followed the lock's release");
    let log = std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap_or_default();
    assert!(!log.contains("did not end within"), "a normal end, not the watchdog's: {log}");
}

#[test]
fn a_tick_still_running_at_the_deadline_is_ended_by_the_watchdog() {
    let _timed = timed();
    use std::time::Instant;
    let t = TempDir::new("tickhold");
    let hold = t.path().join("tick.hold");
    let mut env = held_tick(&hold);
    let daemon = membaton::proc::Process::open(env.pid()).expect("the daemon process");
    let t0 = Instant::now();
    assert_eq!(post_shutdown(env.port), 200);
    assert!(daemon.wait(Duration::from_secs(10)), "the process did not end");
    let took = t0.elapsed();
    assert_eq!(env.wait_exit(), Some(1), "ended by the deadline thread");
    let _ = std::fs::remove_file(&hold);
    assert!(took >= Duration::from_millis(4950) && took < Duration::from_millis(5500), "{took:?}");
    // the line is best effort (0016 spec 4); its wording and write are tested in daemon.rs with controlled steps
    assert_eq!(membaton::daemon::read_lock(env.dir.path()).unwrap(), membaton::daemon::LockState::Free);
}


#[test]
fn a_shutdown_ending_after_4_75_s_but_before_5_s_ends_normally() {
    let _timed = timed();
    use std::time::Instant;
    let mut env = Env::start();
    // the last step ends 150 ms before the deadline, past 4.75 s (debug builds, test home)
    std::fs::write(env.dir.path().join("test-finish-late"), "").unwrap();
    let daemon = membaton::proc::Process::open(env.pid()).expect("the daemon process");
    let t0 = Instant::now();
    assert_eq!(post_shutdown(env.port), 200);
    assert!(daemon.wait(Duration::from_secs(10)), "the process did not end");
    let took = t0.elapsed();
    let code = env.wait_exit();
    assert!(took >= Duration::from_millis(4850), "{took:?}");
    assert_eq!(code, Some(0), "a normal exit, not the watchdog's ({took:?})");
    assert_eq!(membaton::daemon::read_lock(env.dir.path()).unwrap(), membaton::daemon::LockState::Free);
    let log = std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap_or_default();
    assert!(!log.contains("did not end within"), "{log}");
}

/// The shutdown-timing tests run one at a time: five daemons stopping at once in a debug build skew a 5-s deadline.
fn timed() -> std::sync::MutexGuard<'static, ()> {
    static TIMED: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TIMED.lock().unwrap_or_else(|e| e.into_inner())
}


#[test]
fn claude_structured_usage_limit_is_a_limit_even_with_a_null_status() {
    let err = |status: Value, api_error: Value| json!({"type": "result", "is_error": true, "api_error_status": status, "api_error": api_error, "result": "x", "subtype": "success"});
    let c = |v: Value| claude::classify(v.to_string().as_bytes()).0;
    assert_eq!(c(err(Value::Null, json!("usage_limit_reached"))), Err(Failure::Limit(None)));
    // a near miss, a message substring or an unknown value is no limit
    assert!(matches!(c(err(Value::Null, json!("usage_limit_reached_soon"))), Err(Failure::Transient(_))));
    assert!(matches!(c(err(Value::Null, json!("overloaded_error"))), Err(Failure::Transient(_))));
}

#[test]
fn an_api_rate_limit_without_a_spend_code_is_a_usage_limit() {
    let c = |api: Api, body: &str| api::classify(api, Some(429), body);
    assert_eq!(c(Api::OpenAi, r#"{"error":{"type":"requests","code":"rate_limit_exceeded"}}"#), Err(Failure::Limit(None)));
    assert_eq!(c(Api::Anthropic, r#"{"error":{"type":"rate_limit_error"}}"#), Err(Failure::Limit(None)));
    // a credit or spend limit is still a setup error, whatever its status
    assert_eq!(c(Api::OpenAi, r#"{"error":{"code":"credit_balance_exhausted"}}"#), Err(Failure::Setup(Api::OpenAi.spend())));
}


#[test]
fn http_dates_and_timestamps_are_read_strictly() {
    // RFC 9110's example: Sunday 6 November 1994
    assert_eq!(api::http_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777_000));
    assert_eq!(api::http_date("Thu, 01 Jan 2026 00:00:00 GMT"), Some(1_767_225_600_000));
    for bad in [
        "Fri, 01 Jan 2026 00:00:00 GMT",  // the day name disagrees with the date
        "Xyz, 01 Jan 2026 00:00:00 GMT",
        "Thu 01 Jan 2026 00:00:00 GMT",
        "Thursday, 01 Jan 2026 00:00:00 GMT",
        "Thu, 1 Jan 2026 00:00:00 GMT",
        "Thu, 01 Jan 2026 0:00:00 GMT",
        "Thu, 01 Jan 2026 +1:00:00 GMT",
        "Thu, 01 Jan 2026 -1:00:00 GMT",
        "Thu, 01 Jan 2026 24:00:00 GMT",
        "Thu, 01 Jan 2026 00:60:00 GMT",
        "Thu, 01 Jan 2026 00:00:60 GMT",
        "Thu, 01 Jan 2026 00:00:00 UTC",
        "Thu, 01 Jan 2026 00:00 GMT",
        "Thu, 01 Jan 2026 00:00:00:00 GMT",
        "Thu, 01 Jan 2026 -9223372036854775808:00:00 GMT",
        "Thu, 01 Jan 2026 99999999999999999999:00:00 GMT",
        "Thu, 01 Jan +026 00:00:00 GMT",
        "Thu, 30 Feb 2026 00:00:00 GMT",
        "Thu, 01 Foo 2026 00:00:00 GMT",
        "Thu,  01 Jan 2026 00:00:00 GMT",
        "Sat, 31 Dec 9999 23:59:59 GMT",
        "Thu, 01 Jan 1969 00:00:00 GMT",
        "",
    ] {
        assert_eq!(api::http_date(bad), None, "{bad:?}");
    }
    assert_eq!(api::http_date("Fri, 31 Dec 9999 23:59:59 GMT"), Some(253_402_300_799_000), "the last representable instant");
    // RFC 3339: the offset's digits, hour and minute, and the final bounds
    assert_eq!(api::rfc3339("2026-01-01T00:00:00Z"), Some(1_767_225_600_000));
    assert_eq!(api::rfc3339("2026-01-01T09:00:00+09:00"), Some(1_767_225_600_000));
    assert_eq!(api::rfc3339("2025-12-31T15:00:00-09:00"), Some(1_767_225_600_000));
    assert_eq!(api::rfc3339("2026-01-01T00:00:00.5Z"), Some(1_767_225_600_500));
    assert_eq!(api::rfc3339("2026-01-01T00:00:00.0004Z"), Some(1_767_225_600_001), "a fraction is rounded up, never down");
    assert_eq!(api::rfc3339("2026-01-01T00:00:00.000Z"), Some(1_767_225_600_000));
    for bad in [
        "2026-01-01T00:00:00",
        "2026-01-01T00:00:00+9:00",
        "2026-01-01T00:00:00+-5:00",
        "2026-01-01T00:00:00++5:00",
        "2026-01-01T00:00:00+24:00",
        "2026-01-01T00:00:00+09:60",
        "2026-01-01T00:00:00+09:0a",
        "2026-01-01T00:00:00+09-00",
        "2026-01-01T00:00:00 Z",
        "2026-01-01T00:00:00.Z",
        "2026-01-01T00:00:60Z",
        "2026-01-01T24:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-02-30T00:00:00Z",
        "+026-01-01T00:00:00Z",
        "2026-01-01T00:00:00Zx",
        "1970-01-01T00:00:00Z",
        "1969-12-31T23:59:59Z",
        "9999-12-31T23:59:59-23:59",
        "10000-01-01T00:00:00Z",
        "２０２６-01-01T00:00:00Z",
        "2026-01-01T00:00:00+０９:00",
        "",
    ] {
        assert_eq!(api::rfc3339(bad), None, "{bad:?}");
    }
    assert_eq!(api::rfc3339("9999-12-31T23:59:59Z"), Some(253_402_300_799_000));
    // OpenAI's relative durations, rounded up
    assert_eq!(api::go_duration("1s"), Some(1000));
    assert_eq!(api::go_duration("6m0s"), Some(360_000));
    assert_eq!(api::go_duration("20ms"), Some(20));
    assert_eq!(api::go_duration("1h2m3.5s"), Some(3_723_500));
    assert_eq!(api::go_duration("0.0001ms"), Some(1), "a fraction of a millisecond is not a zero wait");
    for bad in ["", "5", "s", "1x", "1.2.3s", "-1s", "+1s", "1e5s", "99999999999999999999s", "1s ", " 1s", "1s2"] {
        assert_eq!(api::go_duration(bad), None, "{bad:?}");
    }
}

/// The kept fields of a response head, the rules over them and the deadlines they give.
#[test]
fn rate_limit_fields_give_the_latest_applicable_future_deadline_and_nothing_invalid() {
    let now = 1_790_000_000_000_i64;
    let h = |v: &[(&str, &str)]| -> api::Headers { v.iter().map(|(n, x)| (n.to_string(), x.to_string())).collect() };
    let (an, oa) = (Api::Anthropic, Api::OpenAi);
    assert_eq!(api::limit_deadline(oa, &h(&[("retry-after", "30")]), now), Some(now + 30_000));
    // seconds or an HTTP date, the latest of the applicable fields; only an exhausted limit's reset applies
    let date = "Fri, 15 Jan 2027 08:00:00 GMT";
    let at = api::http_date(date).unwrap();
    assert!(at > now);
    assert_eq!(api::limit_deadline(oa, &h(&[("retry-after", date)]), now), Some(at));
    let both = h(&[("retry-after", "30"), ("x-ratelimit-remaining-requests", "0"), ("x-ratelimit-reset-requests", "6m0s"), ("x-ratelimit-remaining-tokens", "5"), ("x-ratelimit-reset-tokens", "1h")]);
    assert_eq!(api::limit_deadline(oa, &both, now), Some(now + 360_000), "the tokens limit is not exhausted, so its reset does not apply");
    let an_h = h(&[("anthropic-ratelimit-requests-remaining", "0"), ("anthropic-ratelimit-requests-reset", "2027-01-15T08:00:00Z"), ("anthropic-ratelimit-tokens-remaining", "0"), ("anthropic-ratelimit-tokens-reset", "2027-01-15T09:00:00+00:00"), ("retry-after", "10")]);
    assert_eq!(api::limit_deadline(an, &an_h, now), Some(at + 3_600_000));
    assert_eq!(api::limit_deadline(oa, &an_h, now), Some(now + 10_000), "each API reads its own fields");
    // invalid, conflicting, past and overflowing fields name no deadline (never an immediate retry)
    for bad in ["", "-5", "+5", "1.5", "abc", "99999999999999999999", "999999999999999999", "Thu, 01 Jan 2026 00:00:00 GMT", "Mon, 15 Jan 2027 08:00:00 GMT", "0"] {
        assert_eq!(api::limit_deadline(oa, &h(&[("retry-after", bad)]), now), None, "{bad:?}");
    }
    assert_eq!(api::limit_deadline(oa, &h(&[("retry-after", "30"), ("retry-after", "31")]), now), None, "conflicting repeats");
    assert_eq!(api::limit_deadline(oa, &h(&[("retry-after", "30"), ("retry-after", "30")]), now), Some(now + 30_000), "identical repeats are one value");
    assert_eq!(api::limit_deadline(an, &h(&[("anthropic-ratelimit-requests-remaining", "0"), ("anthropic-ratelimit-requests-reset", "2020-01-01T00:00:00Z")]), now), None, "past");
    assert_eq!(api::limit_deadline(oa, &h(&[("x-ratelimit-remaining-requests", "0"), ("x-ratelimit-reset-requests", "99999999999999999999s")]), now), None);
    // a remaining value that is not a finite number is no exhausted limit, so its valid reset does not apply; a valid Retry-After still does
    for bad in ["-inf", "inf", "NaN", "-1e999", "1e999", "x", ""] {
        let o = h(&[("x-ratelimit-remaining-requests", bad), ("x-ratelimit-reset-requests", "1h")]);
        let a = h(&[("anthropic-ratelimit-requests-remaining", bad), ("anthropic-ratelimit-requests-reset", "2027-01-15T08:00:00Z")]);
        assert_eq!(api::limit_deadline(oa, &o, now), None, "openai {bad:?}");
        assert_eq!(api::limit_deadline(an, &a, now), None, "anthropic {bad:?}");
        let (o, a) = ([o, h(&[("retry-after", "30")])].concat(), [a, h(&[("retry-after", "30")])].concat());
        assert_eq!(api::limit_deadline(oa, &o, now), Some(now + 30_000), "openai {bad:?} with Retry-After");
        assert_eq!(api::limit_deadline(an, &a, now), Some(now + 30_000), "anthropic {bad:?} with Retry-After");
    }
    // finite zero and negative values stay exhausted
    assert_eq!(api::limit_deadline(oa, &h(&[("x-ratelimit-remaining-requests", "-3"), ("x-ratelimit-reset-requests", "1h")]), now), Some(now + 3_600_000));
    assert_eq!(api::limit_deadline(an, &h(&[("anthropic-ratelimit-requests-remaining", "0.0"), ("anthropic-ratelimit-requests-reset", "2027-01-15T08:00:00Z")]), now), Some(at));
    // the head of the final response only, allowlisted, with interim heads passed over and nothing but the body left
    let out = "HTTP/1.1 200 Connection established\r\n\r\nHTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 429 Too Many\r\nRetry-After: 7\r\nSet-Cookie: CANARY-COOKIE\r\nX-RateLimit-Remaining-Requests: 0\r\nX-Long: ".to_string()
        + &"x".repeat(500)
        + "\r\nretry-after: 7\r\n\r\n{\"error\":{\"CANARY\":1}}\n429";
    let (kept, rest) = api::split_head(&out);
    assert_eq!(kept, h(&[("retry-after", "7"), ("x-ratelimit-remaining-requests", "0"), ("retry-after", "7")]));
    assert_eq!(rest, "{\"error\":{\"CANARY\":1}}\n429");
    assert_eq!(api::split_head("{\"a\":1}\n200").1, "{\"a\":1}\n200");
    // the status rules: a spend limit before any rate rule, 429 a usage limit, 503 and 529 a transient failure with a retry hint
    let c = |s: u16, hs: &[(&str, &str)], body: &str| api::classify_with(Api::OpenAi, Some(s), &h(hs), now, body);
    assert_eq!(c(429, &[("retry-after", "20")], "{}"), Err(Failure::Limit(Some(now + 20_000))));
    assert_eq!(c(429, &[("retry-after", "20")], r#"{"error":{"code":"credit_balance_exhausted"}}"#), Err(Failure::Setup(Api::OpenAi.spend())));
    assert_eq!(c(429, &[("retry-after", "x")], "{}"), Err(Failure::Limit(None)));
    assert_eq!(c(503, &[("retry-after", "20")], "{}"), Err(Failure::Delayed("HTTP 503".into(), now + 20_000)));
    assert_eq!(c(529, &[("retry-after", date)], "{}"), Err(Failure::Delayed("HTTP 529".into(), at)));
    assert_eq!(c(503, &[("retry-after", "0")], "{}"), Err(Failure::Transient("HTTP 503".into())));
    assert_eq!(c(503, &[("retry-after", "20"), ("retry-after", "21")], "{}"), Err(Failure::Transient("HTTP 503".into())));
    assert_eq!(c(500, &[("retry-after", "20")], "{}"), Err(Failure::Transient("HTTP 500".into())), "only 503 and 529 take the hint");
    assert_eq!(c(301, &[("retry-after", "20")], "{}"), Err(Failure::Transient("HTTP 301".into())), "a redirect is not followed");
}

/// Through the real curl against the local server: the head is read apart from the body, and no header or body text reaches
/// a failure, a log or the ledger.
#[test]
fn response_fields_are_kept_apart_from_the_body_and_never_reach_a_log() {
    let stub = Stub::start();
    let before = policy::wall_ms();
    stub.reply_with(429, &["Retry-After: 120", "Set-Cookie: CANARY-COOKIE-77", "X-Canary: CANARY-HEADER-77"], r#"{"error":{"message":"CANARY-BODY-77"}}"#);
    let r = call_api(Api::OpenAi, &stub.url, "x", "low");
    let Err(Failure::Limit(Some(until))) = r.result else { panic!("{r:?}") };
    assert!((before + 119_000..policy::wall_ms() + 121_000).contains(&until), "{until}");
    assert!(!format!("{r:?}").contains("CANARY"));
    stub.reply_with(503, &["retry-after: 90", "Retry-After: 90"], "CANARY-BODY-77");
    let r = call_api(Api::Anthropic, &stub.url, "x", "low");
    assert!(matches!(r.result, Err(Failure::Delayed(ref m, t)) if m == "HTTP 503" && t > before + 89_000), "{r:?}");
    stub.reply_with(503, &["Retry-After: 90", "retry-after: 91"], "{}");
    assert!(matches!(call_api(Api::Anthropic, &stub.url, "x", "low").result, Err(Failure::Transient(_))), "conflicting repeats");
    stub.reply_with(302, &["Location: http://127.0.0.1:9/CANARY-REDIRECT", "Retry-After: 5"], "");
    assert_eq!(call_api(Api::Anthropic, &stub.url, "x", "low").result, Err(Failure::Transient("HTTP 302".into())));
    assert_eq!(stub.got().len(), 4, "the redirect was not followed");
    // an HTTP 200 still carries its answer with the include option on
    stub.reply_with(200, &["Retry-After: 5"], anthropic_ok(ANSWER));
    assert_eq!(call_api(Api::Anthropic, &stub.url, "x", "low").result.map(|a| a.text), Ok(ANSWER.to_string()));
    // through the scheduler: a 429 pauses with the deadline, a 503 retries no earlier than its hint; nothing leaks
    let rig = Rig::api(Api::Anthropic, &stub);
    let t = rig.t;
    stub.reply_with(429, &["Retry-After: 7200", "X-Canary: CANARY-HEADER-77"], r#"{"error":{"message":"CANARY-BODY-77"}}"#);
    rig.pending("A", t);
    rig.check(t + 6 * MIN);
    assert_eq!(rig.outcomes(), ["limited"]);
    let until: i64 = rig.meta("summary_limit_until_anthropic").unwrap().parse().unwrap();
    assert!((before + 119 * MIN..=policy::wall_ms() + 121 * MIN).contains(&until), "the 2 hours of Retry-After, past the 60 minute default: {until}");
    rig.core.conn().execute("DELETE FROM meta WHERE k='summary_limit_until_anthropic'", []).unwrap();
    rig.core.conn().execute("UPDATE session SET pending_ms=NULL WHERE session_id='A'", []).unwrap();
    stub.reply_with(503, &["Retry-After: 7200", "X-Canary: CANARY-HEADER-77"], "CANARY-BODY-77");
    rig.pending("B", t + 10 * MIN);
    rig.check(t + 16 * MIN);
    let retry: i64 = rig.core.conn().query_row("SELECT retry_ms FROM session WHERE session_id='B'", [], |r| r.get(0)).unwrap();
    assert!(retry >= before + 7_200_000 - 1000, "the provider's time is a lower bound over the 5 minute backoff: {retry}");
    let dump: String = {
        let c = rig.core.conn();
        let mut st = c.prepare("SELECT k || '=' || v FROM meta UNION ALL SELECT outcome || backend || model FROM summary_log").unwrap();
        st.query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join("\n")
    };
    assert!(!dump.contains("CANARY") && !rig.hook_log().contains("CANARY"), "{}", rig.hook_log());
}


#[test]
fn claude_usage_limits_follow_authentication_and_spend_checks_and_a_warning_never_fails_a_success() {
    let c = |v: Value| claude::classify(v.to_string().as_bytes()).0;
    let err = |status: Value, api_error: Value, result: &str| json!({"type": "result", "is_error": true, "api_error_status": status, "api_error": api_error, "result": result, "subtype": "success"});
    let limit = json!("usage_limit_reached");
    // the login checks come first, whatever the structured value says
    assert_eq!(c(err(json!(401), limit.clone(), "x")), Err(Failure::Setup(claude::TOKEN_REJECTED)));
    assert_eq!(c(err(Value::Null, limit.clone(), "Not logged in · Please run /login")), Err(Failure::Setup(claude::TOKEN_REJECTED)));
    // HTTP 429, or the exact structured value with any status; a message substring alone and a null status alone are not a limit
    assert_eq!(c(err(json!(429), Value::Null, "x")), Err(Failure::Limit(None)));
    assert_eq!(c(err(Value::Null, limit.clone(), "x")), Err(Failure::Limit(None)));
    for other in [json!("Usage_Limit_Reached"), json!(" usage_limit_reached"), json!(["usage_limit_reached"]), json!({"type": "usage_limit_reached"}), json!(true), Value::Null] {
        assert!(matches!(c(err(Value::Null, other.clone(), "usage_limit_reached: you hit the usage limit")), Err(Failure::Transient(_))), "{other}");
    }
    // a success that carries the value (a warning) is an answer
    let ok = json!({"type": "result", "is_error": false, "api_error": "usage_limit_reached", "structured_output": {"work":-1,"_rules": [{"quote":"","state":"turn"}], "skip": true}, "usage": {"input_tokens": 1, "output_tokens": 2}});
    assert!(c(ok).is_ok());
    // the log line names the status, subtype and prefix only
    let (_, note) = claude::classify(err(Value::Null, limit, "CANARY-RESULT-TEXT").to_string().as_bytes());
    assert_eq!(note.as_deref(), Some("claude result is_error: api_error_status null, subtype success, prefix none"));
}

/// A `rate_limit_event` line with these windows.
fn windows(w: Value) -> String {
    json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "rateLimitType": "seven_day", "unifiedWindows": w}}).to_string() + "\n"
}

/// 0084 spec 7.2: what an output says of the quota, and the hold that follows.
#[test]
fn the_windows_of_claude_hold_from_the_share_until_the_latest_reset() {
    let (now, a, b) = (1_900_000_000_000, 1_900_001_000, 1_900_600_000);
    let held = |share: u32, out: &str| claude::quota(out.as_bytes(), share, now);
    let some = |t: i64| Some(Some(t * 1000));
    let both = |five: f64, seven: f64| windows(json!({"five_hour": {"utilization": five, "resetsAt": a}, "seven_day": {"utilization": seven, "resetsAt": b, "status": "allowed"}}));
    for (five, seven, want) in [(0.94, 0.94, None), (0.95, 0.94, some(a)), (0.94, 0.95, some(b)), (0.95, 1.0, some(b)), (1.0, 0.0, some(a)), (1.2, 0.0, some(a))] {
        assert_eq!(held(95, &both(five, seven)), want, "{five} {seven}");
    }
    // a fraction that is not exact in binary meets its own share
    for (share, used, below) in [(10, 0.1, 0.09), (29, 0.29, 0.28), (57, 0.57, 0.56), (100, 1.0, 0.99)] {
        assert_eq!((held(share, &both(0.0, used)), held(share, &both(0.0, below))), (some(b), None), "{share}");
    }
    let one = |used: Value, at: Value| held(95, &windows(json!({"seven_day": {"utilization": used, "resetsAt": at}})));
    assert_eq!(one(json!(1), json!(b)), some(b));
    assert_eq!(one(json!(0.96), json!(now / 1000)), None, "it has turned");
    for at in [json!(null), json!("1900600000"), json!(0), json!(-5), json!(i64::MAX)] {
        assert_eq!(one(json!(0.96), at.clone()), Some(None), "no valid time: {at}");
    }
    for used in [json!(null), json!("0.96"), json!([0.96])] {
        assert_eq!(one(used.clone(), json!(b)), None, "no number: {used}");
    }
    for w in [json!(null), json!([]), json!("x"), json!({"seven_day": null, "five_hour": 1}), json!({"seven_day_opus": {"utilization": 1, "resetsAt": b}})] {
        assert_eq!(held(95, &windows(w.clone())), None, "{w}");
    }
    // the value beside the windows is not read, and other lines are none of the event
    let alone = json!({"type": "rate_limit_event", "rate_limit_info": {"rateLimitType": "seven_day", "utilization": 1, "resetsAt": b}}).to_string();
    for out in ["", "x", alone.as_str(), r#"{"type":"rate_limit_event"}"#, r#"{"type":"result","is_error":false}"#] {
        assert_eq!(held(95, out), None, "{out}");
    }
    // the last event counts
    assert_eq!(held(95, &(both(0.0, 1.0) + &both(0.0, 0.1))), None);
    assert_eq!(held(95, &("Warning\n".to_string() + &both(0.0, 0.1) + &both(1.0, 0.1) + "{}\n")), some(a));
}

/// 0084 spec 7.4, 7.5: a run stores the hold beside its answer; an explicit test reads none and lifts it.
#[test]
fn a_run_with_claude_holds_at_the_share_and_an_explicit_test_does_not() {
    let rig = Rig::new(json!({"quota_hold_percent": 60}));
    rig.env_file("CLAUDE_CODE_OAUTH_TOKEN=tok\n");
    let end = rig.t / 1000 + 7200;
    let marks = || (rig.meta("summary_limit_until_claude").and_then(|v| v.parse::<i64>().ok()), rig.meta("summary_limit_reserve_claude"));
    let test = || assert_eq!(setup::admin_test(&rig.core, br#"{"backend": "claude", "wait_ms": 1830000}"#).unwrap()["ok"], json!(true));
    let used = |u: f64| json!({"limits": {"unifiedWindows": {"seven_day": {"utilization": u, "resetsAt": end}}}});
    rig.script(used(0.59));
    rig.pending("A", rig.t);
    rig.check(rig.t + 6 * MIN);
    assert_eq!((rig.outcomes(), marks()), (vec!["written".to_string()], (None, None)));
    rig.script(used(0.6));
    test();
    assert_eq!(marks(), (None, None), "a test reads nothing");
    rig.pending("B", rig.t + 10 * MIN);
    rig.check(rig.t + 16 * MIN);
    assert_eq!((rig.outcomes().last().map(String::as_str), marks()), (Some("written"), (Some(end * 1000), Some("60".to_string()))));
    test();
    assert_eq!(marks(), (None, None), "a test lifts the hold");
}
