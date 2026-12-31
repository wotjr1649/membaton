//! The `codex` summarizer backend, MemBaton's Codex home and `summarizer test` (M3s-c1, spec section 16) against
//! the fake app-server `examples/fake_codex.rs`, which `cargo test` builds. Every test copies it into a folder of its
//! own as `codex.exe`; no test starts the real Codex or touches the real `~/.membaton`, `~/.codex` or `~/.claude`.
// The test-home and in-process backend paths need a debug build.
#![cfg(debug_assertions)]
mod common;

use common::harness::{Env, TOKEN};
use common::*;
use membaton::core::Core;
use membaton::daemon::Home;
use membaton::hook::HookRequest;
use membaton::policy;
use membaton::scope::Host;
use membaton::summarizer::backend::{self, Failure, Keys, Reply, Request, Usage};
use membaton::summarizer::codex::{self, Login};
use membaton::summarizer::{self, setup};
use membaton::{git, settings};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// The summarizer instruction with English only.
fn instr() -> String {
    summarizer::instructions(&membaton::language::Language::english())
}

const MIN: i64 = 60_000;
/// The app-server's answer to an isolated `thread/start` where managed hooks exist (0053 spec 1.3).
const MANAGED_HOOKS: &str = "error creating thread: Fatal error: explicit isolation cannot disable managed hooks";
const OTHER_CATALOG: &str = r"C:\admin\models.json";
const DTOKEN: &str = "5f1c0e9a7b3d2c4e6f8a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f708192a3b4";
const ANSWER: &str = r#"{"work":-1,"_rules":[{"quote":"","state":"turn"}],"skip":false,"goal":"fake goal","goal_done":false,"add":{"changed":["c"],"agreed":[{"quote":"","step":"","text":"w"}],"tried":["v"],"open":["o"],"next":["n"]},"remove":[],"items":[],"conflicts":[]}"#;

/// `target/debug/examples/fake_codex.exe`, next to the `membaton` executable cargo built for the tests.
fn fake_exe() -> PathBuf {
    let p = Path::new(env!("CARGO_BIN_EXE_membaton")).with_file_name("examples").join("fake_codex.exe");
    assert!(p.is_file(), "{} is missing: run the whole `cargo test` (or `cargo build --examples`) first", p.display());
    p
}

/// A copy of the fake as `<dir>\codex.exe`.
fn install_fake(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let exe = dir.join("codex.exe");
    std::fs::copy(fake_exe(), &exe).unwrap();
    exe
}

/// `%SystemRoot%\System32`, as the daemon's minimal environment names it (no environment variable read).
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

/// A user Codex home with an unreadable `auth.json` and a fixture `models_cache.json`.
fn user_home(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("auth.json"), "not a credential").unwrap();
    deny_read(&dir.join("auth.json"));
    let cache = json!({"etag": "e", "models": [
        {"slug": "other-model", "apply_patch_tool_type": "freeform"},
        {"slug": "gpt-6-luna", "display_name": "GPT-6 Luna", "apply_patch_tool_type": "freeform", "priority": 3, "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}, {"effort": "high"}]},
    ]});
    std::fs::write(dir.join("models_cache.json"), cache.to_string()).unwrap();
    dir.to_path_buf()
}

fn set_mtime(p: &Path, t: SystemTime) {
    std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
}

/// Creating a symbolic link needs elevation or Developer Mode; without either the link cases are skipped.
fn linked(l: &Login, cause: Option<&str>) -> bool {
    match (l, cause) {
        (Login::Link(_), _) => true,
        (_, Some(c)) if c == codex::NO_PRIVILEGE => {
            eprintln!("SKIP link creation: this process may not create symbolic links (not elevated, Developer Mode off); fallback recorded instead");
            false
        }
        other => panic!("unexpected login {other:?}"),
    }
}

fn real_git() -> PathBuf {
    let reg = git::registry_install_path().expect("Git for Windows is registered");
    git::choose_git(Some(&reg), None).expect("cmd\\git.exe exists")
}

/// An in-process daemon core whose MemBaton home is under a folder with `'`, a space and Hangul, a user Codex
/// home, and the fake as `summarizer.codex_path`.
struct Rig {
    home: PathBuf,
    user: PathBuf,
    bin: PathBuf,
    repo: PathBuf,
    core: Arc<Core>,
    t: i64,
    /// Last: the core's database must be closed before the folder is removed.
    dir: TempDir,
}

impl Rig {
    fn new(sum: Value) -> Rig {
        let dir = TempDir::new("codex");
        let home = dir.path().join("o'brien x 한글").join(".membaton");
        std::fs::create_dir_all(&home).unwrap();
        let bin = dir.path().join("bin");
        let exe = install_fake(&bin);
        let user = user_home(&dir.path().join("user-codex"));
        let repo = dir.path().join("repo");
        new_repo(&repo);
        let mut s = json!({"backends": ["codex"], "codex_path": exe.to_string_lossy(), "timeout_seconds": 30});
        for (k, v) in sum.as_object().unwrap() {
            s[k] = v.clone();
        }
        std::fs::write(home.join("settings.json"), json!({"summarizer": s}).to_string()).unwrap();
        let st = settings::load(&home, &|_| None).settings;
        let core = Arc::new(Core::open(&home, DTOKEN.into(), st, common::loaded_git(real_git()), dir.path().join("profile")).unwrap());
        Rig { dir, home, user, bin, repo, core, t: policy::wall_ms() }
    }

    /// The link to the user's `auth.json` recorded as the daemon would; false when links cannot be made here.
    fn link(&self) -> bool {
        let (l, cause) = codex::link_login(&self.home, &self.user).unwrap();
        self.record(&l);
        linked(&l, cause)
    }

    fn record(&self, l: &Login) {
        self.core.conn().execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('summary_codex_home', ?1)", [l.meta()]).unwrap();
    }

    fn script(&self, v: Value) {
        std::fs::write(self.bin.join("fake_codex.json"), v.to_string()).unwrap();
    }

    /// Every line the fake logged: its start records and the messages it received.
    fn log(&self) -> Vec<Value> {
        std::fs::read_to_string(self.bin.join("fake_codex.log")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    fn starts(&self) -> Vec<Value> {
        self.log().into_iter().filter(|v| v.get("launch").is_some()).collect()
    }

    fn received(&self) -> Vec<Value> {
        self.log().into_iter().filter_map(|v| v.get("recv").cloned()).collect()
    }

    fn sent(&self, method: &str) -> Value {
        self.received().into_iter().find(|m| m["method"] == method).unwrap_or_else(|| panic!("no {method} received"))
    }

    fn all_sent(&self, method: &str) -> Vec<Value> {
        self.received().into_iter().filter(|m| m["method"] == method).collect()
    }

    fn forget_log(&self) {
        std::fs::remove_file(self.bin.join("fake_codex.log")).unwrap();
    }

    fn turns(&self) -> usize {
        self.all_sent("turn/start").len()
    }

    fn catalog(&self) -> PathBuf {
        codex::codex_home(&self.home).join("models.json")
    }

    /// One backend call as a run makes it, prepared first.
    fn call(&self, timeout: Duration) -> Reply {
        self.call_input("INPUT", timeout)
    }

    fn call_input(&self, input: &str, timeout: Duration) -> Reply {
        self.call_as(input, timeout, None)
    }

    /// `hold_at`: with the reading of the quota, as every call of a run has it.
    fn call_as(&self, input: &str, timeout: Duration, hold_at: Option<u32>) -> Reply {
        self.core.summarizer.reload();
        let s = self.core.summarizer.settings();
        let schema = summarizer::schema();
        let keys = Keys::default();
        let req = Request { instructions: &instr(), input, schema: &schema, model: s.model("codex"), effort: s.effort("codex"), max_output: 8000, timeout, keys: &keys, hold_at };
        codex::prepare(&self.core, &s).call(&req)
    }

    /// The call ends with this setup error and without a turn: none of the causes tested with it comes after step 5.
    fn setup_error(&self, cause: &'static str, reached: bool) {
        let turns = self.turns();
        assert_eq!(self.call(Duration::from_secs(30)), Reply { result: Err(Failure::Setup(cause)), reached, quota: None });
        assert_eq!(self.turns(), turns, "a turn was started: {cause}");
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

    /// A Codex session with one turn's transcript, stopped and its branch read: pending.
    fn pending(&self, sid: &str, w: i64) -> PathBuf {
        let tp = self.dir.path().join(format!("{sid}.jsonl"));
        let mut f = std::fs::File::create(&tp).unwrap();
        let rec = json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": format!("work of {sid}")}]}}});
        writeln!(f, "{rec}").unwrap();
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

    /// The kind of hold a session waits in (0018 U106), if any.
    fn hold(&self, sid: &str) -> Option<String> {
        self.core.conn().query_row("SELECT hold_reason FROM session WHERE session_id=?1", [sid], |r| r.get(0)).unwrap()
    }

    fn outcomes(&self) -> Vec<String> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT outcome FROM summary_log ORDER BY rowid").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    fn meta(&self, k: &str) -> Option<String> {
        membaton::db::meta_get(&self.core.conn(), k).unwrap()
    }
}

/// The process has ended (exited, or its pid no longer opens) within 3 seconds.
fn gone(pid: i64) -> bool {
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        // ended, not only closed: a handle another process holds keeps an exited process's object, and its pid, alive
        match membaton::proc::creation_time(pid) {
            None => return true,
            Some(c) if membaton::proc::has_ended(pid, c) => return true,
            Some(_) => {}
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

// ---- pure parts ----

#[test]
fn toml_basic_string_of_a_catalog_path_with_quote_space_and_hangul() {
    let p = r#"C:\Users\o'brien x\한글 "q"\models.json"#;
    assert_eq!(codex::toml_basic(p), r#""C:\\Users\\o'brien x\\한글 \"q\"\\models.json""#);
    let a = codex::args(Path::new(p));
    assert_eq!(a[..8], ["app-server", "-c", "features.hooks=false", "-c", "features.plugins=false", "-c", "cli_auth_credentials_store=\"file\"", "-c"]);
    assert_eq!(a[8], format!("model_catalog_json={}", codex::toml_basic(p)));
}

#[test]
fn user_codex_home_is_codex_home_else_the_profile_folder() {
    let profile = Path::new(r"C:\Users\someone");
    assert_eq!(codex::user_home(None, profile), profile.join(".codex"));
    assert_eq!(codex::user_home(Some(OsString::new().as_os_str()), profile), profile.join(".codex"));
    assert_eq!(codex::user_home(Some(OsString::from(r"D:\ch").as_os_str()), profile), PathBuf::from(r"D:\ch"));
}

#[test]
fn codex_path_from_path_including_the_npm_shim_layout() {
    let d = TempDir::new("cxpath");
    let (empty, npm, plain) = (d.path().join("empty"), d.path().join("npm"), d.path().join("plain"));
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(&npm).unwrap();
    std::fs::write(npm.join("codex.cmd"), "@rem never run").unwrap();
    let pkg = npm.join(r"node_modules\@openai\codex");
    let triple = if cfg!(target_arch = "aarch64") { r"aarch64-pc-windows-msvc" } else { r"x86_64-pc-windows-msvc" };
    let plat = if cfg!(target_arch = "aarch64") { "codex-win32-arm64" } else { "codex-win32-x64" };
    let nested = install_fake(&pkg.join(r"node_modules\@openai").join(plat).join("vendor").join(triple).join("bin"));
    let own = install_fake(&pkg.join("vendor").join(triple).join("bin"));
    let direct = install_fake(&plain);
    let path = std::env::join_paths([&empty, &npm, &plain, &PathBuf::from(system32())]).unwrap();
    assert_eq!(codex::find_codex(Some(&path)), Some(nested.clone()), "the platform package's codex.exe");
    std::fs::remove_file(&nested).unwrap();
    assert_eq!(codex::find_codex(Some(&path)), Some(own.clone()), "the package's own vendor copy");
    std::fs::remove_file(&own).unwrap();
    assert_eq!(codex::find_codex(Some(&path)), Some(direct.clone()), "a shim without a bundled codex.exe is passed over");
    install_fake(&npm);
    assert_eq!(codex::find_codex(Some(&path)), Some(npm.join("codex.exe")), "codex.exe before codex.cmd in one folder");
    assert_eq!(codex::find_codex(None), None);
}

// ---- the login link (U30) ----

#[test]
fn summarizer_test_link_is_created_kept_replaced_or_falls_back_without_reading_the_target() {
    let d = TempDir::new("link");
    let home = d.path().join("home");
    let user = user_home(&d.path().join("user"));
    let target = user.join("auth.json");
    let link = codex::codex_home(&home).join("auth.json");
    // the named causes of fallback, whether or not this process may create links
    let none = d.path().join("keyring");
    std::fs::create_dir_all(&none).unwrap();
    assert_eq!(codex::link_login(&home, &none).unwrap(), (Login::Fallback(none.clone()), Some(codex::NO_AUTH)));
    let refused = |_: &Path, _: &Path| Err(std::io::Error::from_raw_os_error(1314));
    assert_eq!(codex::link_with(&home, &user, &refused).unwrap(), (Login::Fallback(user.clone()), Some(codex::NO_PRIVILEGE)));
    let other = |_: &Path, _: &Path| Err(std::io::Error::from_raw_os_error(5));
    assert!(codex::link_with(&home, &user, &other).is_err(), "only the two named causes fall back");
    let (l, cause) = codex::link_login(&home, &user).unwrap();
    if !linked(&l, cause) {
        return;
    }
    assert_eq!(l, Login::Link(target.clone()));
    assert!(codex::is_link_to(&link, &target));
    // a link to the same target is kept (an unelevated rerun after an elevated run)
    let never = |_: &Path, _: &Path| -> std::io::Result<()> { panic!("a same-target link was recreated") };
    assert_eq!(codex::link_with(&home, &user, &never).unwrap(), (Login::Link(target.clone()), None));
    // whatever else is at the path is deleted unread: a file the test user cannot read, another link, a folder
    std::fs::remove_file(&link).unwrap();
    std::fs::write(&link, "old").unwrap();
    deny_read(&link);
    assert_eq!(codex::link_login(&home, &user).unwrap().0, Login::Link(target.clone()));
    assert!(codex::is_link_to(&link, &target));
    let elsewhere = d.path().join("elsewhere.json");
    std::fs::write(&elsewhere, "x").unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::windows::fs::symlink_file(&elsewhere, &link).unwrap();
    assert_eq!(codex::link_login(&home, &user).unwrap().0, Login::Link(target.clone()));
    assert!(codex::is_link_to(&link, &target));
    std::fs::remove_file(&link).unwrap();
    std::fs::create_dir_all(link.join("sub")).unwrap();
    assert_eq!(codex::link_login(&home, &user).unwrap().0, Login::Link(target.clone()));
    assert!(std::fs::read(&target).is_err(), "the target is still unreadable, so nothing read it");
}

// ---- the backend against the fake app-server ----

#[test]
fn codex_backend_speaks_the_s1a_subset_turns_servers_off_and_declines_approvals() {
    let rig = Rig::new(json!({}));
    // without link privilege the rig records the fallback to the user's home, and every check still runs
    let mode_home = if rig.link() { codex::codex_home(&rig.home) } else { rig.user.clone() };
    rig.script(json!({
        "mcp_servers": {"srv": {"command": "x"}},
        "before": [
            {"id": 900, "method": "item/commandExecution/requestApproval", "params": {"threadId": "thread-1", "itemId": "i9"}},
            {"id": 901, "method": "item/permissions/requestApproval", "params": {"threadId": "thread-1"}},
        ],
    }));
    let r = rig.call(Duration::from_secs(30));
    assert_eq!(r, Reply { result: Ok(backend::Answer { text: ANSWER.into(), usage: backend::Usage { input: Some(321), output: Some(45), reasoning: Some(21), cached: Some(300), written: Some(0) } }), reached: true, quota: None });
    let start = &rig.starts()[0];
    let work = codex::work_dir(&rig.home);
    let argv: Vec<String> = serde_json::from_value(start["argv"].clone()).unwrap();
    assert_eq!(argv[1..], codex::args(&rig.catalog())[..]);
    assert!(argv[9].contains("o'brien x 한글") && argv[9].contains(r"\\"), "{}", argv[9]);
    assert_eq!(start["cwd"], json!(work.to_string_lossy()));
    assert_eq!(start["codex_home"], json!(mode_home.to_string_lossy()));
    assert_eq!(start["sqlite_home"], json!(codex::codex_home(&rig.home).to_string_lossy()), "the databases go to MemBaton's home, link or fallback (U230)");
    assert_eq!(start["path"], json!(system32()));
    let mut names: Vec<String> = serde_json::from_value::<Vec<String>>(start["env_names"].clone()).unwrap().iter().map(|n| n.to_uppercase()).collect();
    names.sort();
    assert_eq!(names, ["APPDATA", "CODEX_HOME", "CODEX_SQLITE_HOME", "LOCALAPPDATA", "PATH", "SYSTEMROOT", "TEMP", "USERPROFILE", "WINDIR"], "the minimal environment plus CODEX_HOME and CODEX_SQLITE_HOME");
    let got = rig.received();
    let pos = |m: &str| got.iter().position(|x| x["method"] == m).unwrap_or_else(|| panic!("{m} not sent"));
    assert!(pos("initialize") < pos("initialized") && pos("initialized") < pos("config/read"));
    assert!(got[pos("initialized")].get("id").is_none(), "initialized is a notification");
    let init = &got[pos("initialize")]["params"];
    assert_eq!((&init["clientInfo"]["name"], &init["capabilities"]["experimentalApi"]), (&json!("membaton"), &json!(true)));
    assert_eq!(got[pos("config/read")]["params"]["cwd"], json!(work.to_string_lossy()));
    let th = &rig.sent("thread/start")["params"];
    for (k, v) in [("ephemeral", json!(true)), ("sandbox", json!("read-only")), ("approvalPolicy", json!("on-request")), ("baseInstructions", json!("")), ("developerInstructions", json!(&instr()))] {
        assert_eq!(th[k], v, "{k}");
    }
    let cfg = &th["config"];
    assert_eq!(cfg["mcp_servers"], json!({"srv": {"enabled": false}}));
    for k in ["features.shell_tool", "features.unified_exec", "features.view_image", "features.plugins", "features.apps", "features.memories", "features.multi_agent", "features.hooks", "agents.enabled", "include_environment_context"] {
        assert_eq!(cfg[k], json!(false), "{k}");
    }
    assert_eq!((&th["isolatedDynamicTools"], &cfg["features.sleep_tool"]), (&json!(true), &json!(false)));
    assert_eq!((&cfg["project_doc_max_bytes"], &cfg["web_search"], &cfg["notify"]), (&json!(0), &json!("disabled"), &json!([])));
    assert_eq!(rig.sent("mcpServerStatus/list")["params"]["threadId"], json!("thread-1"));
    let turn = &rig.sent("turn/start")["params"];
    assert_eq!((&turn["model"], &turn["effort"], &turn["outputSchema"]), (&json!("gpt-6-luna"), &json!("high"), &summarizer::schema()));
    assert_eq!(turn["input"], json!([{"type": "text", "text": "INPUT"}]));
    let reply = |id: i64| got.iter().find(|m| m["id"] == id && m.get("method").is_none()).cloned().unwrap();
    assert_eq!(reply(900)["result"], json!({"decision": "decline"}));
    assert_eq!(reply(901)["result"], json!({"permissions": {}, "scope": "turn"}));
    assert!(gone(start["pid"].as_i64().unwrap()), "the app-server is ended after the answer");
}

#[test]
fn instruction_sources_mcp_servers_and_refusals_are_setup_errors() {
    let rig = Rig::new(json!({}));
    // a link, or without link privilege the recorded fallback: the checks hold in both
    rig.link();
    // allowed in neither mode (fallback allows only the home's AGENTS.md or AGENTS.override.md)
    let notes = rig.user.join("notes.md").to_string_lossy().into_owned();
    let failed = |info: &str| json!({"turn": [{"method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "failed", "items": [], "error": {"message": "m", "codexErrorInfo": info}}}}]});
    for (script, cause) in [
        (json!({"instruction_sources": [notes]}), codex::INSTRUCTIONS),
        (json!({"isolated": false, "mcp_servers": {"srv": {}}, "mcp_status": [{"name": "srv", "tools": {"t": {}}, "serverInfo": null}]}), codex::MCP),
        (json!({"isolated": false, "mcp_servers": {"srv": {}}, "mcp_status": [{"name": "srv", "tools": {}, "serverInfo": {"name": "s"}}]}), codex::MCP),
        (json!({"isolated": false, "mcp_servers": {"srv": {}}, "mcp_status": []}), codex::MCP),
        (json!({"store": "keyring"}), codex::STORE),
        (json!({"error": {"method": "thread/start"}}), codex::REFUSED),
        (json!({"error": {"method": "turn/start"}}), codex::TURN_REFUSED),
        (failed("unauthorized"), codex::LOGIN),
    ] {
        rig.script(script.clone());
        let before = rig.turns();
        assert_eq!(rig.call(Duration::from_secs(30)).result, Err(Failure::Setup(cause)), "{script}");
        // only the turn's own refusal and failure come after `turn/start`
        let sent = usize::from(cause == codex::TURN_REFUSED || cause == codex::LOGIN);
        assert_eq!(rig.turns() - before, sent, "{script}");
    }
    rig.script(failed("other"));
    assert!(matches!(rig.call(Duration::from_secs(30)).result, Err(Failure::Transient(_))));
    rig.script(json!({"turn": [{"method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "completed", "items": [{"type": "fileChange", "id": "f"}]}}}]}));
    assert_eq!(rig.call(Duration::from_secs(30)).result, Err(Failure::InputFault), "items listed in the completed turn are checked too");
}

/// 0053 spec 1.2: an isolated thread loads no instruction file and lists no server, in fallback too, and the catalog in
/// force does not matter to it.
#[test]
fn an_isolated_thread_allows_no_instruction_source_and_no_server() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    let srv = json!({"srv": {}});
    rig.script(json!({"mcp_servers": srv, "model_catalog_json": OTHER_CATALOG}));
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    rig.script(json!({"mcp_servers": srv, "mcp_status": [{"name": "srv", "tools": {}, "serverInfo": null}]}));
    rig.setup_error(codex::MCP, true);
    rig.script(json!({"instruction_sources": [rig.user.join("AGENTS.md").to_string_lossy()]}));
    rig.setup_error(codex::INSTRUCTIONS, true);
}

/// 0053 spec 1.3 and 1.5: without the confirmation the thread goes on as before, unless another catalog is in force.
#[test]
fn another_catalog_ends_a_thread_that_is_not_isolated_before_the_input_is_sent() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    for catalog in [Value::Null, json!(rig.catalog().to_string_lossy().to_uppercase())] {
        rig.script(json!({"isolated": false, "mcp_servers": {"srv": {}}, "model_catalog_json": catalog}));
        assert!(rig.call(Duration::from_secs(30)).result.is_ok(), "{catalog}");
    }
    rig.forget_log();
    rig.script(json!({"isolated": false, "model_catalog_json": OTHER_CATALOG}));
    rig.setup_error(codex::CATALOG, true);
    assert_eq!(rig.all_sent("thread/start").len(), 1);
}

/// 0053 spec 1.3: only the refusal over managed hooks starts the thread once more, without the field.
#[test]
fn only_the_refusal_over_managed_hooks_starts_the_thread_again_without_the_field() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    let refused = json!({"message": MANAGED_HOOKS});
    rig.script(json!({"first_start_error": refused, "mcp_servers": {"srv": {}}}));
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    let starts = rig.all_sent("thread/start");
    assert_eq!(starts.len(), 2);
    let mut without = starts[0]["params"].clone();
    assert_eq!(without.as_object_mut().unwrap().remove("isolatedDynamicTools"), Some(json!(true)));
    assert_eq!(starts[1]["params"], without);
    // the second thread is not isolated, so another catalog is its error
    rig.script(json!({"first_start_error": refused, "model_catalog_json": OTHER_CATALOG}));
    rig.setup_error(codex::CATALOG, true);
    for (script, sent) in [
        (json!({"first_start_error": refused, "error": {"method": "thread/start", "message": MANAGED_HOOKS}}), 2),
        (json!({"first_start_error": {"message": "explicit isolation is not supported here"}}), 1),
    ] {
        rig.forget_log();
        rig.script(script.clone());
        rig.setup_error(codex::REFUSED, true);
        assert_eq!(rig.all_sent("thread/start").len(), sent, "{script}");
    }
}

#[test]
fn one_time_limit_holds_over_both_thread_starts() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    // the second answer comes 8 s after the call began at the earliest: inside a deadline of its own, outside the call's
    rig.script(json!({"first_start_error": {"message": MANAGED_HOOKS, "delay_ms": 3000}, "second_start_delay_ms": 5000}));
    let t0 = Instant::now();
    let r = rig.call(Duration::from_secs(6));
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true, quota: None });
    assert!(t0.elapsed() < Duration::from_millis(7500), "{:?}", t0.elapsed());
    assert_eq!((rig.all_sent("thread/start").len(), rig.turns()), (2, 0));
}

/// 0053 spec 1.2 and 1.3: only the request that asked for isolation can be confirmed; a normal start cannot, whatever it says.
#[test]
fn a_confirmation_nobody_asked_for_does_not_pass_another_catalog() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    rig.script(json!({"first_start_error": {"message": MANAGED_HOOKS}, "isolated": true, "model_catalog_json": OTHER_CATALOG}));
    rig.setup_error(codex::CATALOG, true);
}

#[test]
fn a_thread_start_without_a_thread_id_is_refused() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    for id in [Value::Null, json!(""), json!(5)] {
        rig.script(json!({"thread_id": id}));
        rig.setup_error(codex::REFUSED, true);
    }
}

/// Without a limit Codex returns the whole list, so a further page is a list MemBaton has not seen.
#[test]
fn a_server_list_with_a_further_page_is_a_setup_error() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    for script in [json!({"next_cursor": "2"}), json!({"isolated": false, "mcp_servers": {"srv": {}}, "next_cursor": "2"})] {
        rig.script(script);
        rig.setup_error(codex::MCP, true);
    }
}

/// 0042: such an item ends the call as a failure of its own that names the item's kind and nothing else of it, wherever the item stands.
#[test]
fn an_item_that_is_not_allowed_fails_its_call_and_only_its_kind_is_named() {
    let rig = Rig::new(json!({}));
    rig.link();
    let long = "k".repeat(41);
    for (item, kind) in [
        (json!({"type": "commandExecution", "id": "x", "command": "SECRET"}), "commandExecution"),
        (json!({"type": "mcpToolCall", "id": "x"}), "mcpToolCall"),
        (json!({"type": "webSearch", "id": "x", "query": "SECRET"}), "webSearch"),
        (json!({"type": "somethingNew", "id": "x"}), "somethingNew"),
        (json!({"type": "SECRET text", "id": "x"}), "unknown"),
        (json!({"type": long, "id": "x"}), "unknown"),
        (json!({"type": "", "id": "x"}), "unknown"),
        (json!({"id": "x"}), "unknown"),
    ] {
        let said = |method: &str| json!({"before": [{"method": method, "params": {"threadId": "thread-1", "turnId": "turn-1", "item": item}}]});
        // listed after a whole answer in the ended turn: the answer is not used either
        let ended = json!({"turn": [{"method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "completed", "items": [{"type": "agentMessage", "id": "m", "phase": "final_answer", "text": ANSWER}, item]}}}]});
        for script in [said("item/started"), said("item/completed"), ended] {
            rig.script(script.clone());
            let want = Failure::Item(format!("Codex produced an item MemBaton does not allow: {kind}"));
            assert_eq!(rig.call(Duration::from_secs(30)), Reply { result: Err(want), reached: true, quota: None }, "{script}");
        }
    }
}

#[test]
fn the_app_server_is_killed_at_the_time_limit() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    rig.script(json!({"before": [{"hang": true}]}));
    let t0 = Instant::now();
    let r = rig.call(Duration::from_secs(2));
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true, quota: None });
    assert!(t0.elapsed() < Duration::from_secs(8), "{:?}", t0.elapsed());
    assert!(gone(rig.starts()[0]["pid"].as_i64().unwrap()), "the hanging app-server was killed");
}

#[test]
fn an_app_server_that_exits_before_initialize_is_a_setup_error() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    rig.script(json!({"exit_at_start": 3}));
    rig.setup_error(codex::REFUSED, true);
}

#[test]
fn a_child_that_stops_reading_stdin_is_killed_at_the_time_limit() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    // alive but no longer reading: the turn/start line (8 MB) fills the pipe
    rig.script(json!({"hang_after": "mcpServerStatus/list"}));
    let t0 = Instant::now();
    let r = rig.call_input(&"x".repeat(8 * 1024 * 1024), Duration::from_secs(2));
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true, quota: None });
    assert!(t0.elapsed() < Duration::from_secs(8), "{:?}", t0.elapsed());
    assert!(gone(rig.starts()[0]["pid"].as_i64().unwrap()), "the child was killed");
    assert!(rig.received().iter().all(|m| m["method"] != "turn/start"), "the fake never read turn/start");
}

#[test]
fn an_over_long_line_from_codex_is_transient() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    rig.script(json!({"long_line": 16 * 1024 * 1024 + 10}));
    assert_eq!(rig.call(Duration::from_secs(30)).result, Err(Failure::Transient("a line from Codex is too long".into())));
}

// ---- 0017 R4: the stdout queue ----

/// A synthetic app-server stdout: `small` notification lines, then `big` lines of 16 MiB less one byte (the longest line
/// allowed is 16 MiB). `done` is set when it is spent and `dropped` when the reader thread lets it go.
struct Flood {
    lines: Vec<(Vec<u8>, usize)>,
    pos: usize,
    done: Arc<std::sync::atomic::AtomicBool>,
    dropped: Arc<std::sync::atomic::AtomicBool>,
}

impl Flood {
    fn new(small_bytes: usize, big: usize) -> Flood {
        let small = br#"{"method":"thread/tokenUsage/updated","params":{"threadId":"thread-1","turnId":"turn-1","tokenUsage":{}}}"#.to_vec();
        let small = [small, b"\n".to_vec()].concat();
        let head = br#"{"method":"item/agentMessage/delta","params":{"delta":""#;
        let mut line = head.to_vec();
        line.resize(16 * 1024 * 1024 - 4, b'x');
        line.extend_from_slice(b"\"}}\n");
        let n = small_bytes / small.len();
        Flood { lines: vec![(small, n), (line, big)], pos: 0, done: Arc::default(), dropped: Arc::default() }
    }

    /// (lines, bytes) it holds.
    fn total(&self) -> (usize, usize) {
        self.lines.iter().fold((0, 0), |(n, b), (l, k)| (n + k, b + l.len() * k))
    }
}

impl std::io::Read for Flood {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let Some((line, left)) = self.lines.iter_mut().find(|(_, k)| *k > 0) else {
            self.done.store(true, std::sync::atomic::Ordering::SeqCst);
            return Ok(0);
        };
        let n = (line.len() - self.pos).min(out.len());
        out[..n].copy_from_slice(&line[self.pos..self.pos + n]);
        self.pos += n;
        if self.pos == line.len() {
            self.pos = 0;
            *left -= 1;
        }
        Ok(n)
    }
}

impl Drop for Flood {
    fn drop(&mut self) {
        self.dropped.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The slowed reader: takes nothing until the source is spent or the queue stopped growing for half a second (the reader
/// thread waits for room); then every line. Returns (lines, bytes) received.
fn slow_drain(q: &codex::Lines, done: &std::sync::atomic::AtomicBool) -> (usize, usize) {
    let mut last = (q.queued(), Instant::now());
    while !done.load(std::sync::atomic::Ordering::SeqCst) && last.1.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(50));
        if q.queued() != last.0 {
            last = (q.queued(), Instant::now());
        }
    }
    let (mut n, mut b) = (0, 0);
    loop {
        match q.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(l)) => (n, b) = (n + 1, b + l.len()),
            Ok(Err(e)) => panic!("{e}"),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return (n, b),
            Err(e) => panic!("{e:?}"),
        }
    }
}

/// 0017 R4 (spec 9): 64 MiB of small notifications, then 16 MiB lines, against a slowed reader. Without a bound the queue
/// peaks above the allowed 64 MiB, so it is bounded by bytes; bounded, it never passes 64 MiB and loses no line.
#[test]
fn the_stdout_queue_is_bounded_by_bytes_and_loses_no_line() {
    let mib = 1024 * 1024;
    let f = Flood::new(64 * mib, 4);
    let (want, done) = (f.total(), f.done.clone());
    let q = codex::Lines::start(f, usize::MAX);
    assert_eq!(slow_drain(&q, &done), want);
    let unbounded = q.peak();
    let f = Flood::new(64 * mib, 4);
    let done = f.done.clone();
    let q = codex::Lines::start(f, codex::QUEUE_BYTES);
    assert_eq!(slow_drain(&q, &done), want, "every line, in full");
    let bounded = q.peak();
    eprintln!("R4 peak queued bytes: unbounded {unbounded}, bounded {bounded}, allowed {}", codex::QUEUE_BYTES);
    assert!(unbounded > codex::QUEUE_BYTES, "the measurement that bounds the queue: {unbounded}");
    assert!(bounded <= codex::QUEUE_BYTES, "{bounded}");
}

/// 0017 R4: a reader thread waiting on a full queue ends when the receiver drops (the call's end, its time limit or the
/// daemon's stop all drop it).
#[test]
fn a_reader_waiting_on_a_full_queue_ends_when_the_receiver_drops() {
    let f = Flood::new(64 * 1024 * 1024, 4);
    let (done, dropped) = (f.done.clone(), f.dropped.clone());
    let q = codex::Lines::start(f, codex::QUEUE_BYTES);
    let mut last = (0, Instant::now());
    while last.1.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(50));
        if q.queued() != last.0 {
            last = (q.queued(), Instant::now());
        }
    }
    assert!(!done.load(std::sync::atomic::Ordering::SeqCst) && q.queued() <= codex::QUEUE_BYTES, "the queue is full and the reader waits");
    drop(q);
    let t0 = Instant::now();
    while !dropped.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(t0.elapsed() < Duration::from_secs(5), "the reader thread still runs");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 0017 R4: an app-server that floods stdout with 16 MiB lines still ends at the call's time limit, its tree ended.
#[test]
fn a_flooding_app_server_ends_at_the_time_limit() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    rig.script(json!({"flood": 16 * 1024 * 1024 - 1}));
    let t0 = Instant::now();
    let r = rig.call(Duration::from_secs(3));
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true, quota: None });
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert!(gone(rig.starts()[0]["pid"].as_i64().unwrap()), "the flooding app-server was killed");
}

/// A child process of the test below (this test executable run again): the daemon's stop, which only the daemon sets and
/// which stays set, during a flooding call.
#[test]
#[ignore = "a child process of a_flooding_app_server_ends_at_the_daemon_stop"]
fn flood_stop_child() {
    if std::env::var_os("FLOOD_STOP_CHILD").is_none() {
        return;
    }
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    rig.script(json!({"flood": 16 * 1024 * 1024 - 1}));
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(1500));
        membaton::proc::stop_children();
    });
    let t0 = Instant::now();
    let r = rig.call(Duration::from_secs(60));
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true, quota: None });
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert!(gone(rig.starts()[0]["pid"].as_i64().unwrap()), "the flooding app-server was killed");
}

/// 0017 R4: the daemon's stop ends a call whose app-server floods stdout.
#[test]
fn a_flooding_app_server_ends_at_the_daemon_stop() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "flood_stop_child", "--ignored", "--test-threads=1", "--nocapture"])
        .env("FLOOD_STOP_CHILD", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn the_link_is_checked_before_each_run_and_no_record_is_a_setup_error() {
    let rig = Rig::new(json!({}));
    rig.setup_error(codex::LINK, false);
    assert!(rig.starts().is_empty(), "no process before the checks pass");
    if !rig.link() {
        return;
    }
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    let link = codex::codex_home(&rig.home).join("auth.json");
    std::fs::remove_file(&link).unwrap();
    rig.setup_error(codex::LINK, false);
    std::fs::write(&link, "a regular file").unwrap();
    rig.setup_error(codex::LINK, false);
    std::fs::remove_file(&link).unwrap();
    let elsewhere = rig.dir.path().join("auth.json");
    std::fs::write(&elsewhere, "x").unwrap();
    std::os::windows::fs::symlink_file(&elsewhere, &link).unwrap();
    rig.setup_error(codex::LINK, false);
    assert_eq!(rig.starts().len(), 1);
    assert!(std::fs::read(rig.user.join("auth.json")).is_err());
}

#[test]
fn fallback_runs_in_the_recorded_home_with_models_json_under_membaton() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    // the user's default home may load only its own user instruction file
    rig.script(json!({"isolated": false, "instruction_sources": [rig.user.join("AGENTS.md").to_string_lossy()]}));
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    let start = &rig.starts()[0];
    assert_eq!(start["codex_home"], json!(rig.user.to_string_lossy()));
    assert_eq!(start["sqlite_home"], json!(codex::codex_home(&rig.home).to_string_lossy()), "forced fallback: the databases still go to MemBaton's home (U230)");
    assert!(start["argv"][9].as_str().unwrap().contains("membaton\\\\state\\\\codex-home\\\\models.json"), "{}", start["argv"][9]);
    assert!(rig.catalog().is_file());
    rig.script(json!({"isolated": false, "instruction_sources": [rig.user.join("AGENTS.override.md").to_string_lossy()]}));
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    rig.script(json!({"isolated": false, "instruction_sources": [rig.user.join("notes.md").to_string_lossy()]}));
    rig.setup_error(codex::INSTRUCTIONS, true);
}

#[test]
fn a_catalog_written_for_an_earlier_version_is_written_anew_once() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    let now = rig.meta("summary_catalog_src").unwrap();
    // the six parts of the earlier source, then the mark
    assert_eq!(now.split('|').count(), 7, "{now}");
    let old = now.rsplit_once('|').unwrap().0.to_string();
    rig.core.conn().execute("UPDATE meta SET v=?1 WHERE k='summary_catalog_src'", [&old]).unwrap();
    std::fs::write(rig.catalog(), "{}").unwrap();
    // a write that fails: a folder stands where the temporary file goes
    let tmp = rig.catalog().with_extension("json.tmp");
    std::fs::create_dir(&tmp).unwrap();
    assert!(matches!(rig.call(Duration::from_secs(30)).result, Err(Failure::Transient(_))));
    assert_eq!(rig.meta("summary_catalog_src"), Some(old));
    std::fs::remove_dir(&tmp).unwrap();
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    assert_ne!(std::fs::read_to_string(rig.catalog()).unwrap(), "{}");
    assert_eq!(rig.meta("summary_catalog_src"), Some(now));
    std::fs::write(rig.catalog(), "{}").unwrap();
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    assert_eq!(std::fs::read_to_string(rig.catalog()).unwrap(), "{}", "written once");
}

#[test]
fn models_json_is_written_from_the_cache_and_rewritten_when_cache_model_or_executable_change() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    let cat: Value = serde_json::from_slice(&std::fs::read(rig.catalog()).unwrap()).unwrap();
    let entry = json!({"slug": "gpt-6-luna", "display_name": "GPT-6 Luna", "apply_patch_tool_type": null, "priority": 3, "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}, {"effort": "high"}],
        "tool_mode": "direct", "experimental_supported_tools": []});
    assert_eq!(cat, json!({"models": [entry]}));
    let mark = || std::fs::write(rig.catalog(), "{}").unwrap();
    let rewritten = || std::fs::read_to_string(rig.catalog()).unwrap() != "{}";
    mark();
    rig.call(Duration::from_secs(30));
    assert!(!rewritten(), "nothing changed, so the catalog is kept");
    let later = SystemTime::now() + Duration::from_secs(60);
    set_mtime(&rig.user.join("models_cache.json"), later);
    rig.call(Duration::from_secs(30));
    assert!(rewritten(), "the cache changed");
    mark();
    set_mtime(&rig.bin.join("codex.exe"), later);
    rig.call(Duration::from_secs(30));
    assert!(rewritten(), "the executable changed");
    // another model: in the cache, then missing from it
    let set = |model: &str| {
        let p = rig.home.join("settings.json");
        let mut v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        v["summarizer"]["codex"] = json!({"model": model, "effort": "low"});
        std::fs::write(&p, v.to_string()).unwrap();
        set_mtime(&p, SystemTime::now() + Duration::from_secs(if model == "other-model" { 120 } else { 180 }));
    };
    mark();
    set("other-model");
    rig.call(Duration::from_secs(30));
    assert!(rewritten(), "the model changed");
    assert!(rig.meta("summary_catalog_src").is_some_and(|s| s.contains("|other-model|")), "summarizer.codex.model is the catalog's model");
    set("no-such-model");
    rig.setup_error(codex::NO_MODEL, false);
}

/// `summarizer.codex.<key>` in settings.json set to `v` (null: the default), its time `n` hours ahead so the reload sees it.
fn put_codex(rig: &Rig, key: &str, v: Value, n: u64) {
    let p = rig.home.join("settings.json");
    let mut j: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    j["summarizer"]["codex"][key] = v;
    std::fs::write(&p, j.to_string()).unwrap();
    set_mtime(&p, SystemTime::now() + Duration::from_secs(n * 3600));
}

/// The cache's `gpt-6-luna` entry advertising `levels` (null: no effort metadata, a legacy entry), its time `n` hours ahead.
fn advertise(rig: &Rig, levels: Value, n: u64) {
    let p = rig.user.join("models_cache.json");
    let mut j: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    j["models"][1]["supported_reasoning_levels"] = levels;
    std::fs::write(&p, j.to_string()).unwrap();
    set_mtime(&p, SystemTime::now() + Duration::from_secs(n * 3600));
}

/// The `effort` of every `turn/start` the fake received, in order.
fn efforts(rig: &Rig) -> Vec<Value> {
    rig.received().into_iter().filter(|m| m["method"] == "turn/start").map(|m| m["params"]["effort"].clone()).collect()
}

#[test]
fn the_codex_effort_pairs_with_the_model_and_only_an_advertised_pair_runs() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    let hours = std::cell::Cell::new(0u64);
    let at = || {
        hours.set(hours.get() + 1);
        hours.get()
    };
    // the default is medium: an entry that does not advertise it, by its list or by having none (a legacy one), starts no Codex until low is set
    for levels in [json!([{"effort": "low"}]), Value::Null] {
        advertise(&rig, levels, at());
        put_codex(&rig, "effort", Value::Null, at());
        let (before, ran) = (rig.starts().len(), efforts(&rig).len());
        rig.setup_error(codex::NO_EFFORT, false);
        assert_eq!(rig.starts().len(), before);
        put_codex(&rig, "effort", json!("low"), at());
        assert!(rig.call(Duration::from_secs(30)).result.is_ok());
        assert_eq!(efforts(&rig)[ran..], [json!("low")]);
    }
    let started = rig.starts().len();
    // without metadata only low runs; a wrong value or model is refused too; each refusal is a setup error that never reached Codex
    for (key, v, cause) in [
        ("effort", json!("none"), codex::NO_EFFORT),
        ("effort", json!("high"), codex::NO_EFFORT),
        ("effort", json!(5), codex::NO_EFFORT),
        ("effort", json!(""), codex::NO_EFFORT),
        ("model", json!(5), codex::NO_MODEL),
        ("model", json!("no-such-model"), codex::NO_MODEL),
    ] {
        put_codex(&rig, key, v.clone(), at());
        rig.setup_error(cause, false);
        put_codex(&rig, key, if key == "effort" { json!("low") } else { Value::Null }, at());
        assert!(rig.meta("summary_catalog_src").is_some_and(|s| s.contains("|gpt-6-luna|low|")), "{key}={v}: the catalog is untouched");
    }
    assert_eq!(rig.starts().len(), started, "no process was started for a refused pair");
    // an advertised effort runs from the next call; the earlier one used its own pair
    advertise(&rig, json!([{"effort": "low"}, {"effort": "none"}]), at());
    put_codex(&rig, "effort", json!("none"), at());
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    assert_eq!(efforts(&rig)[1..], [json!("low"), json!("none")]);
    assert!(rig.meta("summary_catalog_src").is_some_and(|s| s.contains("|gpt-6-luna|none|")));
    put_codex(&rig, "effort", json!("high"), at());
    rig.setup_error(codex::NO_EFFORT, false);
    // the advertised list decides: nothing is swapped in for the default when only none is advertised
    advertise(&rig, json!(["none"]), at());
    put_codex(&rig, "effort", Value::Null, at());
    rig.setup_error(codex::NO_EFFORT, false);
    put_codex(&rig, "effort", json!("none"), at());
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    advertise(&rig, json!([]), at());
    rig.setup_error(codex::NO_EFFORT, false);
    // the pair belongs to one model: another model's entry has its own advertisement (here none)
    put_codex(&rig, "model", json!("other-model"), at());
    rig.setup_error(codex::NO_EFFORT, false);
    put_codex(&rig, "effort", json!("low"), at());
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    assert_eq!(efforts(&rig)[1..], [json!("low"), json!("none"), json!("none"), json!("low")]);
    assert_eq!(rig.starts().len(), started + 3, "only the three valid calls started Codex");
    // a call whose pair is not the one the catalog was checked for never starts
    rig.core.summarizer.reload();
    let s = rig.core.summarizer.settings();
    let (schema, keys) = (summarizer::schema(), Keys::default());
    let req = Request { instructions: &instr(), input: "INPUT", schema: &schema, model: "other-model", effort: "none", max_output: 8000, timeout: Duration::from_secs(30), keys: &keys, hold_at: None };
    assert_eq!(codex::prepare(&rig.core, &s).call(&req), Reply { result: Err(Failure::Setup(codex::PAIR)), reached: false, quota: None });
    assert_eq!(rig.starts().len(), started + 3);
}

#[test]
fn a_refused_codex_pair_stops_before_any_call_keeps_the_input_and_a_valid_change_resumes_it() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    // none is not advertised by the entry
    put_codex(&rig, "effort", json!("none"), 1);
    rig.pending("A", rig.t);
    summarizer::check(&rig.core, &|| rig.t + 6 * MIN);
    assert_eq!(rig.meta("summary_stop_cause_codex").as_deref(), Some(codex::NO_EFFORT));
    assert!(rig.starts().is_empty(), "no Codex process, so no paid call");
    let row = || -> (i64, Option<i64>, i64) {
        rig.core
            .conn()
            .query_row("SELECT (SELECT count(*) FROM turn WHERE session_id='A'), pending_ms, fails FROM session WHERE session_id='A'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
    };
    let (rows, pending, fails) = row();
    assert_eq!((rows, pending.is_some(), fails), (1, true, 0), "the input stays pending and unconsumed");
    // a valid pair, without a restart: the next check runs it
    advertise(&rig, json!([{"effort": "none"}]), 2);
    put_codex(&rig, "effort", json!("none"), 3);
    summarizer::check(&rig.core, &|| rig.t + 13 * MIN);
    assert_eq!(efforts(&rig), [json!("none")]);
    assert_eq!(rig.meta("summary_stop_cause_codex"), None);
    assert_eq!(row().1, None, "the input was summarized");
}

#[test]
fn a_file_change_item_is_a_malformed_answer_retried_once_on_the_same_turns_and_then_skipped() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    let change = json!({"before": [{"method": "item/started", "params": {"threadId": "thread-1", "turnId": "turn-1", "item": {"type": "fileChange", "id": "f1", "changes": []}}}]});
    // this input only: no sample and no hold (0022); the snapshot becomes a retry unit and stays
    rig.script(change.clone());
    let tp = rig.pending("A", rig.t);
    summarizer::check(&rig.core, &|| rig.t + 6 * MIN);
    assert_eq!(rig.outcomes(), ["malformed"]);
    let state = || -> (i64, bool) {
        rig.core
            .conn()
            .query_row("SELECT (SELECT count(*) FROM turn WHERE session_id='A'), pending_ms IS NOT NULL FROM session WHERE session_id='A'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
    };
    assert_eq!((state(), rig.hold("A").as_deref()), ((1, true), None));
    assert!(tp.exists());
    assert_eq!(rig.meta("summary_stop_cause_codex"), None);
    // the same item again: the unit is consumed with the fixed outcome, and nothing stops the backend
    rig.script(change);
    summarizer::check(&rig.core, &|| rig.t + 20 * MIN);
    assert_eq!(rig.outcomes(), ["malformed", "skipped_malformed"]);
    assert_eq!(state(), (0, false));
    assert_eq!(rig.meta("summary_stop_cause_codex"), None);
}

// ---- membaton summarizer test ----

#[test]
fn summarizer_test_makes_the_codex_link_then_calls_the_daemon_whatever_the_elevation() {
    eprintln!("this test process is elevated: {}", setup::is_elevated());
    let d = TempDir::new("link-call");
    let user = user_home(&d.path().join("user"));
    let npm = d.path().join("bin");
    let exe = install_fake(&npm);
    let path = std::env::join_paths([&npm, &PathBuf::from(system32())]).unwrap();
    let env = Env::start_env(json!({"summarizer": {"backends": ["codex"]}}), &[("PATH", path.as_os_str())]);
    let home = Home { dir: env.dir.path().to_path_buf(), test: true };
    let cli = Path::new(env!("CARGO_BIN_EXE_membaton"));
    let out = setup::cli_test(&home, cli, None, &user, Some(&path)).unwrap();
    assert!(out.contains("[codex]") && out.contains("tokens: 321 in, 45 out"), "{out}");
    // the no-privilege fallback names an elevated terminal as one way to get the link; that is not a message about this process's elevation
    assert!(!out.contains("normal terminal") && (out.contains(codex::NO_PRIVILEGE) || !out.contains("elevated")), "no message about elevation: {out}");
    let starts = || fake_log(&exe).into_iter().filter(|v| v.get("launch").is_some()).count();
    assert_eq!(starts(), 1, "the daemon called the backend");
    let link = codex::codex_home(&home.dir).join("auth.json");
    if out.contains(codex::NO_PRIVILEGE) {
        eprintln!("SKIP link creation: this process may not create symbolic links");
    } else {
        assert!(codex::is_link_to(&link, &user.join("auth.json")), "{out}");
    }
    // a user Codex home without a login: the cause is said and the daemon is called all the same
    let keyring = d.path().join("keyring");
    std::fs::create_dir_all(&keyring).unwrap();
    std::fs::copy(user.join("models_cache.json"), keyring.join("models_cache.json")).unwrap();
    let out = setup::cli_test(&home, cli, None, &keyring, Some(&path)).unwrap();
    assert!(out.contains(codex::NO_AUTH) && out.contains("tokens: 321 in, 45 out"), "{out}");
    assert_eq!(starts(), 2);
}

#[test]
fn summarizer_test_without_codex_in_the_list_makes_no_codex_link_and_still_calls_the_daemon() {
    let d = TempDir::new("no-codex-link");
    let user = user_home(&d.path().join("user"));
    let env = Env::start_with(json!({"summarizer": {"backends": ["anthropic"]}}));
    let home = Home { dir: env.dir.path().to_path_buf(), test: true };
    let cli = Path::new(env!("CARGO_BIN_EXE_membaton"));
    for only in [None, Some("openai")] {
        let out = setup::cli_test(&home, cli, only, &user, None).unwrap_err();
        assert!(out.contains("summarizer test failed") && !out.contains("nothing was tested") && !out.contains("normal terminal"), "{only:?}: {out}");
    }
    assert!(std::fs::symlink_metadata(codex::codex_home(&home.dir).join("auth.json")).is_err(), "no link");
    assert!(env.db().query_row("SELECT count(*) FROM summary_log", [], |r| r.get::<_, i64>(0)).unwrap() >= 1, "the daemon was called");
}

/// A test folder with a user Codex home and an npm folder whose `codex.cmd` shim bundles the fake.
fn shim_tree(d: &Path) -> (PathBuf, PathBuf, OsString) {
    let user = user_home(&d.join("user-codex"));
    let npm = d.join("npm");
    std::fs::create_dir_all(&npm).unwrap();
    std::fs::write(npm.join("codex.cmd"), "@rem never run").unwrap();
    let triple = if cfg!(target_arch = "aarch64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" };
    let plat = if cfg!(target_arch = "aarch64") { "codex-win32-arm64" } else { "codex-win32-x64" };
    let exe = install_fake(&npm.join(r"node_modules\@openai\codex\node_modules\@openai").join(plat).join("vendor").join(triple).join("bin"));
    let path = std::env::join_paths([&npm, &PathBuf::from(system32())]).unwrap();
    (user, exe, path)
}

fn fake_log(exe: &Path) -> Vec<Value> {
    std::fs::read_to_string(exe.with_file_name("fake_codex.log")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn summarizer_test_fills_codex_path_from_a_shim_links_and_runs_one_sample_through_the_daemon() {
    let t = TempDir::new("cli");
    let (user, exe, path) = shim_tree(t.path());
    let env = Env::start_env(json!({"summarizer": {"backends": ["codex"]}}), &[("CODEX_HOME", user.as_os_str()), ("PATH", path.as_os_str())]);
    let home = Home { dir: env.dir.path().to_path_buf(), test: true };
    let out = setup::cli_test(&home, Path::new(env!("CARGO_BIN_EXE_membaton")), None, &user, Some(&path)).unwrap();
    assert!(out.contains(&format!("summarizer.codex_path set to {}", exe.display())), "{out}");
    assert!(out.contains("tokens: 321 in, 45 out") && out.contains("\"goal\":\"fake goal\""), "{out}");
    assert_eq!(settings::load(&home.dir, &|_| None).settings.summarizer.codex_path.as_deref(), Some(&*exe.to_string_lossy()));
    let db = env.db();
    let recorded: String = db.query_row("SELECT v FROM meta WHERE k='summary_codex_home'", [], |r| r.get(0)).unwrap();
    let log: Vec<(String, Option<i64>, Option<String>)> =
        db.prepare("SELECT outcome, latency_ms, host FROM summary_log").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].0.as_str(), log[0].1.is_some(), &log[0].2), ("test", true, &None), "one row that counts toward the cap");
    let starts: Vec<Value> = fake_log(&exe).into_iter().filter(|v| v.get("launch").is_some()).collect();
    assert_eq!(starts.len(), 1);
    if out.contains(codex::NO_PRIVILEGE) {
        eprintln!("SKIP link creation: this process may not create symbolic links");
        assert_eq!(recorded, Login::Fallback(user.clone()).meta());
        assert_eq!(starts[0]["codex_home"], json!(user.to_string_lossy()));
    } else {
        assert_eq!(recorded, user.join("auth.json").to_string_lossy());
        assert_eq!(starts[0]["codex_home"], json!(codex::codex_home(&home.dir).to_string_lossy()));
    }
    assert!(std::fs::read(user.join("auth.json")).is_err(), "the target is still unreadable, so nothing read it");
    let all = std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap_or_default() + &fake_log(&exe).iter().map(Value::to_string).collect::<String>();
    assert!(!all.contains(TOKEN), "no token in the logs");
}

#[test]
fn admin_summarizer_test_runs_past_a_stop_and_lifts_it_and_records_setup_errors() {
    let t = TempDir::new("adm");
    let (user, exe, path) = shim_tree(t.path());
    let sum = json!({"backends": ["codex"], "codex_path": exe.to_string_lossy()});
    let env = Env::start_env(json!({"summarizer": sum}), &[("CODEX_HOME", user.as_os_str()), ("PATH", path.as_os_str())]);
    let (login, cause) = codex::link_login(env.dir.path(), &user).unwrap();
    let body = json!({"backend": "codex", "codex_home": login.to_json(), "wait_ms": 1_830_000}).to_string();
    // runs stopped (a stop later than any settings change)
    let now = policy::wall_ms();
    let db = env.db();
    db.execute_batch(&format!("INSERT INTO meta(k, v) VALUES ('summary_stop_cause_codex', 'backend not built'), ('summary_stop_ms_codex', '{}')", now + 3_600_000)).unwrap();
    let auth = format!("Bearer {TOKEN}");
    let post = |b: &str| env.raw("POST", "/admin/summarizer/test", &[("Authorization", &auth), ("Content-Type", "application/json")], b.as_bytes());
    let r = post(&body);
    assert_eq!(r.status, 200, "{}", r.text());
    let v = r.json();
    assert_eq!((&v["ok"], &v["outcome"], &v["in_tokens"], &v["out_tokens"]), (&json!(true), &json!("test"), &json!(321), &json!(45)), "{v}");
    assert!(v["latency_ms"].as_i64().is_some());
    let stop: i64 = db.query_row("SELECT count(*) FROM meta WHERE k LIKE 'summary_stop_%'", [], |r| r.get(0)).unwrap();
    assert_eq!(stop, 0, "a successful test lifts the stop");
    let recorded: String = db.query_row("SELECT v FROM meta WHERE k='summary_codex_home'", [], |r| r.get(0)).unwrap();
    assert_eq!(recorded, login.meta());
    if !linked(&login, cause) {
        assert_eq!(recorded, Login::Fallback(user.clone()).meta());
    }
    // a setup error from the test stops runs with its cause
    std::fs::write(exe.with_file_name("fake_codex.json"), json!({"store": "keyring"}).to_string()).unwrap();
    let v = post(&body).json();
    assert_eq!((&v["ok"], &v["outcome"], &v["error"]), (&json!(false), &json!("setup_error"), &json!(codex::STORE)), "{v}");
    let cause: String = db.query_row("SELECT v FROM meta WHERE k='summary_stop_cause_codex'", [], |r| r.get(0)).unwrap();
    assert_eq!(cause, codex::STORE);
    let rows: Vec<(String, bool)> =
        db.prepare("SELECT outcome, latency_ms IS NOT NULL FROM summary_log ORDER BY rowid").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    assert_eq!(rows, [("test".to_string(), true), ("setup_error".to_string(), true)]);
    // malformed requests, and the master token only
    assert_eq!(post(r#"{"backend": "codex", "codex_home": {"link": "relative\\auth.json"}}"#).status, 400);
    assert_eq!(post("not json").status, 400);
    let derived = format!("Bearer {}", membaton::auth::derive(TOKEN, membaton::auth::now_ms() + 60_000));
    assert_eq!(env.raw("POST", "/admin/summarizer/test", &[("Authorization", &derived)], body.as_bytes()).status, 401);
}

// ---- revision 17: failed turns, usage limits, unusable answers ----

/// A failed turn with this `codexErrorInfo`, after these `account/rateLimits/updated` snapshots.
fn failed_turn(info: Value, snapshots: &[Value]) -> Value {
    let mut turn: Vec<Value> = snapshots.iter().map(|s| json!({"method": "account/rateLimits/updated", "params": {"rateLimits": s}})).collect();
    turn.push(json!({"method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "failed", "items": [], "error": {"message": "m", "codexErrorInfo": info}}}}));
    json!({"turn": turn})
}

fn window(used: f64, resets_at: i64) -> Value {
    json!({"usedPercent": used, "windowDurationMins": 300, "resetsAt": resets_at})
}

#[test]
fn a_failed_turn_is_classified_by_codex_error_info_and_the_runs_rate_limit_windows() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    let result = |script: Value| {
        rig.script(script);
        rig.call(Duration::from_secs(30)).result
    };
    for info in ["apiKeySpendLimitExceeded", "projectSpendLimitExceeded", "organizationSpendLimitExceeded"] {
        assert_eq!(result(failed_turn(json!(info), &[])), Err(Failure::Setup(codex::SPEND)), "{info}");
    }
    assert_eq!(result(failed_turn(json!("unauthorized"), &[])), Err(Failure::Setup(codex::LOGIN)));
    assert!(matches!(result(failed_turn(json!({"httpConnectionFailed": {"httpStatusCode": 502}}), &[])), Err(Failure::Transient(_))), "an object value is transient");
    assert!(matches!(result(failed_turn(json!("rateLimitExceeded"), &[])), Err(Failure::Transient(_))));
    let limit = |snapshots: &[Value]| result(failed_turn(json!("usageLimitExceeded"), snapshots));
    // the latest resetsAt (seconds) among the windows at 100% or more (usedPercent can exceed 100)
    assert_eq!(limit(&[json!({"primary": window(100.0, 2_000_000_000), "secondary": window(104.5, 2_000_003_600)})]), Err(Failure::Limit(Some(2_000_003_600_000))));
    assert_eq!(limit(&[json!({"primary": window(100.0, 2_000_000_000), "secondary": window(40.0, 2_000_003_600)})]), Err(Failure::Limit(Some(2_000_000_000_000))));
    // each window from the last notification carrying it: a later one without windows keeps the earlier reset time,
    // a later one with the window below 100% replaces it
    assert_eq!(limit(&[json!({"primary": window(100.0, 2_000_000_000)}), json!({"credits": null})]), Err(Failure::Limit(Some(2_000_000_000_000))));
    assert_eq!(limit(&[json!({"primary": window(100.0, 2_000_000_000)}), json!({"primary": window(20.0, 2_000_000_000)})]), Err(Failure::Limit(None)));
    assert_eq!(limit(&[json!({"primary": window(99.0, 2_000_000_000)})]), Err(Failure::Limit(None)), "no window at 100%");
    assert_eq!(limit(&[]), Err(Failure::Limit(None)), "no notification");
    // a turn with no final message is an unusable answer
    let silent = json!({"turn": [{"method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "completed", "items": []}}}]});
    assert_eq!(result(silent), Err(Failure::Unusable(Usage::default())));
    // and one that said what it cost keeps that
    let silent = json!({"turn": [
        {"method": "thread/tokenUsage/updated", "params": {"threadId": "thread-1", "turnId": "turn-1", "tokenUsage": {"total": {"inputTokens": 321, "outputTokens": 45}}}},
        {"method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "completed", "items": []}}}]});
    assert_eq!(result(silent), Err(Failure::Unusable(Usage { input: Some(321), output: Some(45), ..Usage::default() })));
}

#[test]
fn a_codex_usage_limit_pauses_runs_with_its_bounds_and_a_summarizer_test_meeting_it_sets_the_pause() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    let t = rig.t;
    let until = || rig.meta("summary_limit_until_codex").map(|v| v.parse::<i64>().unwrap());
    let unpause = || rig.core.conn().execute("DELETE FROM meta WHERE k LIKE 'summary_limit_%'", []).unwrap();
    let fails = || -> (i64, bool) { rig.core.conn().query_row("SELECT fails, pending_ms IS NOT NULL FROM session WHERE session_id='A'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap() };
    rig.pending("A", t);
    // a reset time within 8 days: runs pause until it, fails unchanged, the session still pending
    let at = |w: i64| w / 1000 + 2 * 3600;
    rig.script(failed_turn(json!("usageLimitExceeded"), &[json!({"primary": window(100.0, at(t))})]));
    summarizer::check(&rig.core, &|| t + 6 * MIN);
    assert_eq!(rig.outcomes(), ["limited"]);
    assert_eq!(until(), Some(at(t) * 1000), "the pause is codex's");
    assert_eq!(fails(), (0, true));
    // 60 minutes after the call: a millisecond-sized value (more than 8 days ahead), a past value
    for (n, resets_at) in [(1, t + 3 * 3_600_000), (2, t / 1000 - 600)] {
        unpause();
        let w = t + (10 + n) * MIN;
        rig.script(failed_turn(json!("usageLimitExceeded"), &[json!({"secondary": window(100.0, resets_at)})]));
        summarizer::check(&rig.core, &|| w);
        assert_eq!(until(), Some(w + 60 * MIN), "case {n}");
    }
    assert_eq!(fails(), (0, true));
    // `summarizer test` runs during the pause; one that meets the limit prints it and sets the pause
    unpause();
    rig.script(failed_turn(json!("usageLimitExceeded"), &[]));
    let v = setup::admin_test(&rig.core, br#"{"backend": "codex", "wait_ms": 1830000}"#).unwrap();
    assert_eq!((&v["ok"], &v["outcome"]), (&json!(false), &json!("limited")), "{v}");
    assert!(v["error"].as_str().unwrap().starts_with("the codex usage limit was reached; codex is used again after "), "{v}");
    assert!(until().is_some_and(|u| u > policy::wall_ms() + 59 * MIN));
    // a successful test lifts it
    rig.script(json!({}));
    assert_eq!(setup::admin_test(&rig.core, br#"{"backend": "codex", "wait_ms": 1830000}"#).unwrap()["ok"], json!(true));
    assert_eq!(until(), None);
}

#[test]
fn a_codex_answer_that_does_not_fit_the_schema_is_a_malformed_answer() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    // the answer does not fit: the first one only marks the retry unit; no sample, no hold
    rig.script(json!({"answer": "{\"skip\": false}"}));
    rig.pending("A", rig.t);
    summarizer::check(&rig.core, &|| rig.t + 6 * MIN);
    assert_eq!(rig.outcomes(), ["malformed"]);
    assert_eq!(rig.hold("A"), None);
    // not JSON at all: the second one on the same turns consumes them
    rig.script(json!({"answer": "not json"}));
    summarizer::check(&rig.core, &|| rig.t + 20 * MIN);
    assert_eq!(rig.outcomes(), ["malformed", "skipped_malformed"]);
    assert_eq!(rig.meta("summary_stop_cause_codex"), None);
}

/// 0011 spec section 9: both fallback messages say that the user's home AGENTS.md loads; the link message does not.
#[test]
fn both_fallback_messages_name_the_home_instructions_and_the_link_message_does_not() {
    let home = PathBuf::from(r"C:\user-codex");
    let fb = Login::Fallback(home.clone());
    for out in [setup::describe(&fb, Some(codex::NO_PRIVILEGE)), setup::describe(&fb, Some(codex::NO_AUTH))] {
        assert!(out.contains("That folder's AGENTS.md, if it exists, may then load as the summarizer's instructions; the link avoids that."), "{out}");
    }
    assert!(!setup::describe(&Login::Link(home), None).contains("AGENTS.md"));
}

// ---- 0016: the app-server on the runner's job ----

#[test]
fn the_app_server_tree_ends_after_the_call_and_at_the_time_limit() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    rig.script(json!({"grandchild": true}));
    let r = rig.call(Duration::from_secs(30));
    assert!(r.reached && r.result.is_ok(), "{r:?}");
    let gc = rig.starts()[0]["grandchild"].as_i64().unwrap();
    assert!(gone(gc), "the app-server's grandchild {gc} outlived the call");
    rig.script(json!({"grandchild": true, "before": [{"hang": true}]}));
    let r = rig.call(Duration::from_secs(2));
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true, quota: None });
    let s = &rig.starts()[1];
    let (pid, gc) = (s["pid"].as_i64().unwrap(), s["grandchild"].as_i64().unwrap());
    assert!(gone(pid) && gone(gc), "the tree ({pid}, {gc}) outlived the limit");
}

#[test]
fn an_app_server_that_cannot_run_is_transient_and_reaches_nothing() {
    use std::os::windows::fs::OpenOptionsExt;
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    // Deny the loader access to a real PE; a text .exe opens Windows' 16-bit application dialog.
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(rig.bin.join("codex.exe")).unwrap();
    let r = rig.call(Duration::from_secs(30));
    assert!(!r.reached && matches!(&r.result, Err(Failure::Transient(m)) if m.starts_with("cannot start the backend (")), "{r:?}");
    assert!(rig.starts().is_empty());
    drop(held);
    assert!(rig.call(Duration::from_secs(30)).result.is_ok(), "the executable runs after its handle closes");
}

#[test]
fn an_app_server_exiting_before_initialize_while_a_descendant_holds_its_pipe_is_a_setup_error_at_once() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    rig.script(json!({"grandchild": true, "exit_at_start": 3}));
    let t0 = Instant::now();
    let r = rig.call(Duration::from_secs(30));
    assert_eq!(r, Reply { result: Err(Failure::Setup(codex::REFUSED)), reached: true, quota: None });
    assert!(t0.elapsed() < Duration::from_secs(10), "not the whole limit: {:?}", t0.elapsed());
    let gc = rig.starts()[0]["grandchild"].as_i64().unwrap();
    assert!(gone(gc), "the grandchild {gc} outlived the call");
}

#[test]
fn a_hanging_app_server_ends_at_the_limit_without_a_further_grace() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    rig.script(json!({"hang_after": "initialize"}));
    let t0 = Instant::now();
    let r = rig.call(Duration::from_secs(3));
    let took = t0.elapsed();
    assert_eq!(r, Reply { result: Err(Failure::Transient("time limit".into())), reached: true, quota: None });
    // the deadline covers the start and the end: no 1 s grace after the limit
    assert!(took < Duration::from_millis(3800), "{took:?}");
    let pid = rig.starts()[0]["pid"].as_i64().unwrap();
    assert!(membaton::proc::creation_time(pid).is_none_or(|c| membaton::proc::has_ended(pid, c)), "the app-server {pid} still ran when the call returned");
}


// ---- 0018 P3: rate-limit buckets and the optional read ----

/// A failed turn with this `codexErrorInfo` and these extra `error` fields, after these `account/rateLimits/updated` params.
fn limit_turn(extra: Value, updates: &[Value]) -> Value {
    let mut turn: Vec<Value> = updates.iter().map(|p| json!({"method": "account/rateLimits/updated", "params": p})).collect();
    let mut error = json!({"message": "m", "codexErrorInfo": "usageLimitExceeded"});
    for (k, v) in extra.as_object().into_iter().flatten() {
        error[k] = v.clone();
    }
    turn.push(json!({"method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "failed", "items": [], "error": error}}}));
    json!({"turn": turn})
}

/// One bucket's snapshot; `windows` are (name, used percent, resetsAt).
fn bucket(id: Option<&str>, windows: &[(&str, Value, Value)]) -> Value {
    let mut b = json!({"limitName": null, "rateLimitReachedType": null});
    if let Some(id) = id {
        b["limitId"] = json!(id);
    }
    for (k, used, resets) in windows {
        b[k] = json!({"usedPercent": used, "windowDurationMins": 300, "resetsAt": resets});
    }
    b
}

const A: i64 = 2_000_000_000;
const B: i64 = 2_000_007_200;

#[test]
fn a_usage_limit_reads_the_failed_limits_bucket_by_exact_id_and_ignores_the_rest() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    let run = |extra: Value, updates: &[Value]| {
        rig.script(limit_turn(extra, updates));
        rig.call(Duration::from_secs(30)).result
    };
    let full = |id: &str, at: i64| bucket(Some(id), &[("primary", json!(100), json!(at))]);
    let two = json!({"rateLimits": full("codex", A), "rateLimitsByLimitId": {"codex": full("codex", A), "other": full("other", B)}});
    // the failed turn's own id picks its bucket; another bucket's full window is unrelated
    assert_eq!(run(json!({"limitId": "codex"}), std::slice::from_ref(&two)), Err(Failure::Limit(Some(A * 1000))));
    assert_eq!(run(json!({"limitId": "other"}), std::slice::from_ref(&two)), Err(Failure::Limit(Some(B * 1000))));
    assert_eq!(run(json!({"limitId": "none"}), std::slice::from_ref(&two)), Err(Failure::Limit(None)), "no bucket of that id, never by position or name");
    // without an id only an unambiguous legacy view counts: a competing bucket makes it ambiguous
    assert_eq!(run(json!({}), std::slice::from_ref(&two)), Err(Failure::Limit(None)));
    let alone = json!({"rateLimits": full("codex", A), "rateLimitsByLimitId": {"codex": full("codex", B)}});
    assert_eq!(run(json!({}), &[alone]), Err(Failure::Limit(Some(B * 1000))), "the matching rateLimitsByLimitId data comes before the legacy view");
    assert_eq!(run(json!({}), &[json!({"rateLimits": full("codex", A)})]), Err(Failure::Limit(Some(A * 1000))), "an unambiguous legacy view");
    assert_eq!(run(json!({}), &[json!({"rateLimits": bucket(None, &[("primary", json!(100), json!(A))])})]), Err(Failure::Limit(Some(A * 1000))), "legacy without an identity");
    // an unrelated bucket's full window is no reason for a wait; neither is a legacy view that is not full
    let unrelated = json!({"rateLimits": bucket(Some("codex"), &[("primary", json!(20), json!(A))]), "rateLimitsByLimitId": {"other": full("other", B)}});
    assert_eq!(run(json!({"limitId": "codex"}), &[unrelated]), Err(Failure::Limit(None)));
    // a map key that differs from the snapshot's own id is a conflicting identity: ignored
    let conflict = json!({"rateLimitsByLimitId": {"codex": full("other", B)}});
    assert_eq!(run(json!({"limitId": "codex"}), &[conflict]), Err(Failure::Limit(None)));
    // two legacy identities: that view is dropped, a named bucket still counts
    let legacy2 = [json!({"rateLimits": full("a", A)}), json!({"rateLimits": full("b", A)}), json!({"rateLimitsByLimitId": {"b": full("b", B)}})];
    assert_eq!(run(json!({}), &legacy2), Err(Failure::Limit(None)));
    assert_eq!(run(json!({"limitId": "b"}), &legacy2), Err(Failure::Limit(Some(B * 1000))));
    // sparse updates: each window of each bucket keeps its own last update
    let sparse = [
        json!({"rateLimitsByLimitId": {"codex": bucket(Some("codex"), &[("primary", json!(100), json!(A)), ("secondary", json!(100), json!(B))])}}),
        json!({"rateLimitsByLimitId": {"codex": bucket(Some("codex"), &[("primary", json!(10), json!(A))])}}),
        json!({"rateLimitsByLimitId": {"other": full("other", B + 99)}}),
    ];
    assert_eq!(run(json!({"limitId": "codex"}), &sparse), Err(Failure::Limit(Some(B * 1000))), "the primary window was replaced, the secondary kept");
    // malformed, past-the-range and overflowing values name no reset
    for (used, at) in [(json!("100"), json!(A)), (json!(100), json!("2000000000")), (json!(100), json!(2.5e9)), (json!(100), json!(i64::MAX)), (json!(100), json!(-5)), (json!(100), json!(0)), (json!(null), json!(A)), (json!(100), json!(300_000_000_000_i64))] {
        assert_eq!(run(json!({}), &[json!({"rateLimits": bucket(Some("codex"), &[("primary", used.clone(), at.clone())])})]), Err(Failure::Limit(None)), "{used} {at}");
    }
    // a successful turn is never failed by a full window it reports
    rig.script(json!({"before": [{"method": "account/rateLimits/updated", "params": {"rateLimits": full("codex", A)}}]}));
    assert!(rig.call(Duration::from_secs(30)).result.is_ok());
    // spend and login errors come before any rate classification
    let mut spend = limit_turn(json!({}), &[json!({"rateLimits": full("codex", A)})]);
    spend["turn"][1]["params"]["turn"]["error"]["codexErrorInfo"] = json!("organizationSpendLimitExceeded");
    rig.script(spend);
    assert_eq!(rig.call(Duration::from_secs(30)).result, Err(Failure::Setup(codex::SPEND)));
}

#[test]
fn the_optional_rate_limit_read_never_masks_the_original_usage_limit() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    let reads = || std::fs::read_to_string(rig.bin.join("fake_codex.log")).unwrap_or_default().matches("account/rateLimits/read").count();
    let full = |id: &str, at: i64| bucket(Some(id), &[("primary", json!(100), json!(at))]);
    let go = |script: Value| {
        let _ = std::fs::remove_file(rig.bin.join("fake_codex.log"));
        rig.script(script);
        let t = Instant::now();
        (rig.call(Duration::from_secs(30)).result, t.elapsed())
    };
    let mut s = limit_turn(json!({"limitId": "codex"}), &[]);
    // no reset from the notifications: one read on the same connection gives it
    s["rate_limits_read"] = json!({"rateLimits": full("codex", A), "rateLimitsByLimitId": {"codex": full("codex", A)}});
    assert_eq!(go(s.clone()).0, Err(Failure::Limit(Some(A * 1000))));
    assert_eq!(reads(), 1);
    // the read's bucket must match the failed turn's id
    let mut other = s.clone();
    other["turn"][0]["params"]["turn"]["error"]["limitId"] = json!("other");
    assert_eq!(go(other).0, Err(Failure::Limit(None)));
    // a reset the notifications gave needs no read
    let mut known = limit_turn(json!({}), &[json!({"rateLimits": full("codex", B)})]);
    known["rate_limits_read"] = json!({"rateLimits": full("codex", A)});
    assert_eq!(go(known).0, Err(Failure::Limit(Some(B * 1000))));
    assert_eq!(reads(), 0);
    // unsupported, an error answer, a malformed answer and an answer without a full window leave the outcome as it was
    let base = limit_turn(json!({}), &[]);
    assert_eq!(go(base.clone()).0, Err(Failure::Limit(None)), "unsupported");
    assert_eq!(reads(), 1);
    let mut err = base.clone();
    err["rate_limits_read"] = json!({});
    err["error"] = json!({"method": "account/rateLimits/read"});
    assert_eq!(go(err).0, Err(Failure::Limit(None)), "an error answer");
    for bad in [json!("x"), json!(null), json!({"rateLimits": "x"}), json!({"rateLimits": bucket(Some("codex"), &[("primary", json!(30), json!(A))])})] {
        let mut m = base.clone();
        m["rate_limits_read"] = bad.clone();
        assert_eq!(go(m).0, Err(Failure::Limit(None)), "{bad}");
    }
    // a late answer: the usage limit is reported within the short wait, far inside the call's deadline
    let mut late = base;
    late["rate_limits_read"] = json!({"rateLimits": full("codex", A)});
    late["rate_limits_read_delay_ms"] = json!(15_000);
    let (r, took) = go(late);
    assert_eq!(r, Err(Failure::Limit(None)));
    assert!(took < Duration::from_secs(25), "{took:?}");
}

/// 0017 P6 review corrections (p6r, F6-I01): at the daemon's admin endpoint and at the CLI, a sample answer the schema check rejected is never
/// returned or printed, whatever its shape, and a usable one shows only integer references and withheld conflicts. SYNTHETIC: the codex shim
/// answers with the inert marker where a conflict's words would be.
#[test]
fn p6r_the_admin_endpoint_and_the_cli_never_return_or_print_a_rejected_sample_answer() {
    const M: &str = "zqxmark-7781-private-words";
    let t = TempDir::new("p6r");
    let (user, exe, path) = shim_tree(t.path());
    let env = Env::start_env(json!({"summarizer": {"backends": ["codex"], "codex_path": exe.to_string_lossy()}}), &[("CODEX_HOME", user.as_os_str()), ("PATH", path.as_os_str())]);
    let home = Home { dir: env.dir.path().to_path_buf(), test: true };
    let (login, _) = codex::link_login(env.dir.path(), &user).unwrap();
    let body = json!({"backend": "codex", "codex_home": login.to_json(), "wait_ms": 1_830_000}).to_string();
    let auth = format!("Bearer {TOKEN}");
    let post = |b: &str| env.raw("POST", "/admin/summarizer/test", &[("Authorization", &auth), ("Content-Type", "application/json")], b.as_bytes());
    // an answer in the shape of the document edit (0028): the removal ids are integers by the schema check itself
    let answer = |conflicts: &str, extra: &str, remove: &str| {
        format!(r#"{{"work":-1,"_rules":[{{"quote":"","state":"turn"}}],"skip":false,"goal":"g","goal_done":false,"add":{{"changed":["c"],"agreed":[{{"quote":"","step":"","text":"w"}}],"tried":["v"],"open":["o"],"next":["n"]}},"remove":{remove},"items":[],"conflicts":{conflicts}{extra}}}"#)
    };
    let script = |text: &str| std::fs::write(exe.with_file_name("fake_codex.json"), json!({"answer": text}).to_string()).unwrap();
    let rejected = [
        answer(&format!(r#"{{"id":1,"quote":"{M}"}}"#), "", "[]"),
        answer("[]", &format!(r#","extra":"{M}""#), "[]"),
        format!(r#"{{"work":-1,"_rules":[{{"quote":"","state":"turn"}}],"skip":false,"goal":"g","goal_done":false,"items":[],"conflicts":[{{"id":1,"quote":"{M} and the rest is cl"#),
        format!(r#"{},"conflicts":[]}}"#, answer(&format!(r#"[{{"id":1,"quote":"{M}"}}]"#), "", "[]").trim_end_matches('}')),
        format!("the user wrote {M} here"),
        format!(r#"[false,"g",{{"changed":["c"],"agreed":[],"tried":[],"open":[],"next":[]}},[1],[{{"id":1,"quote":"{M}"}}]]"#),
    ];
    for (n, text) in rejected.iter().enumerate() {
        script(text);
        let r = post(&body);
        assert_eq!(r.status, 200, "{n}");
        let v = r.json();
        assert_eq!((&v["ok"], &v["outcome"]), (&json!(false), &json!("setup_error")), "{n}: {}", v["outcome"]);
        assert!(v["answer"].is_null() && !r.text().contains(M), "case {n}: the endpoint returns nothing of a rejected answer");
        script(text);
        let out = setup::cli_test(&home, Path::new(env!("CARGO_BIN_EXE_membaton")), None, &user, Some(&path)).unwrap_err();
        assert!(out.contains("summarizer test failed") && !out.contains(M), "case {n}: the CLI prints nothing of it");
    }
    // a usable answer with malformed entries: integers and withheld words only
    script(&answer(&format!(r#"[{{"id":1,"quote":"{M}"}},"stray {M}"]"#), "", "[2]"));
    let r = post(&body);
    let v = r.json();
    assert_eq!(v["ok"], json!(true), "{v}");
    assert!(!r.text().contains(M));
    let shown: Value = serde_json::from_str(v["answer"].as_str().unwrap()).unwrap();
    assert_eq!((&shown["remove"], &shown["conflicts"]), (&json!([2]), &json!([{"id": 1, "quote": "[withheld]"}])));
    script(&answer(&format!(r#"[{{"id":1,"quote":"{M}"}},"stray {M}"]"#), "", "[2]"));
    let out = setup::cli_test(&home, Path::new(env!("CARGO_BIN_EXE_membaton")), None, &user, Some(&path)).unwrap();
    assert!(out.contains("answer: ") && !out.contains(M), "{out}");
    let all = std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap_or_default();
    assert!(!all.contains(M), "no marker in the log");
}

// ---- 0080, 0084: summaries hold at a share of the quota ----

#[test]
fn the_windows_of_the_plans_own_quota_hold_from_the_share_until_the_latest_reset() {
    let now = 1_900_000_000_000;
    // every share is met by itself and missed by one less
    for share in [10, 29, 57, 95, 100] {
        let used = |u: u32| codex::reserve(&json!({"rateLimits": bucket(None, &[("primary", json!(u), json!(A))])}), share, now);
        assert_eq!((used(share), used(share - 1)), (Some(Some(A * 1000)), None), "{share}");
    }
    let (some, both) = (|t: i64| Some(Some(t * 1000)), |p: i64, s: i64| json!({"rateLimits": bucket(Some("codex"), &[("primary", json!(p), json!(A)), ("secondary", json!(s), json!(B))])}));
    for (p, s, want) in [(94, 94, None), (95, 94, some(A)), (94, 95, some(B)), (95, 100, some(B)), (100, 0, some(A))] {
        assert_eq!(codex::reserve(&both(p, s), 95, now), want, "{p} {s}");
    }
    let one = |used: Value, at: Value| codex::reserve(&json!({"rateLimits": bucket(None, &[("primary", used, at)])}), 95, now);
    assert_eq!(one(json!(96), json!(A)), some(A), "a view without an id");
    assert_eq!(one(json!(96), json!(now / 1000)), None, "it has turned");
    for at in [json!(null), json!("2000000000"), json!(0), json!(-5), json!(i64::MAX)] {
        assert_eq!(one(json!(96), at.clone()), Some(None), "no valid time: {at}");
    }
    for used in [json!(null), json!("96"), json!([96])] {
        assert_eq!(one(used.clone(), json!(A)), None, "no number: {used}");
    }
    // the entry of the view's id comes first, window by window; every other entry is a quota of its own
    let with = |entry: Value, key: &str| {
        let mut v = both(96, 96);
        v["rateLimitsByLimitId"] = json!({key: entry});
        codex::reserve(&v, 95, now)
    };
    assert_eq!(with(bucket(Some("codex"), &[("primary", json!(10), json!(A)), ("secondary", json!(10), json!(B))]), "codex"), None);
    assert_eq!(with(bucket(Some("codex"), &[("secondary", json!(10), json!(B))]), "codex"), some(A), "the view fills the missing window");
    assert_eq!(with(bucket(Some("other"), &[("primary", json!(10), json!(A)), ("secondary", json!(10), json!(B))]), "codex"), some(B), "a conflicting identity is ignored");
    let mut other = both(10, 10);
    other["rateLimitsByLimitId"] = json!({"other": bucket(Some("other"), &[("primary", json!(100), json!(A))])});
    assert_eq!(codex::reserve(&other, 95, now), None, "another quota");
    for bad in [json!(null), json!("x"), json!({}), json!({"rateLimits": null, "rateLimitsByLimitId": null}), json!({"rateLimits": {"primary": null, "secondary": null}})] {
        assert_eq!(codex::reserve(&bad, 95, now), None, "{bad}");
    }
}

#[test]
fn a_run_call_reads_the_quota_before_its_input_and_a_failed_reading_holds_nothing() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    let used = |p: i64| json!({"rateLimits": bucket(Some("codex"), &[("primary", json!(p), json!(A))])});
    let go = |script: Value, hold_at: Option<u32>| {
        let _ = std::fs::remove_file(rig.bin.join("fake_codex.log"));
        rig.script(script);
        let t = Instant::now();
        (rig.call_as("INPUT", Duration::from_secs(30), hold_at), t.elapsed())
    };
    let methods = || rig.received().iter().filter_map(|m| m["method"].as_str().map(String::from)).collect::<Vec<_>>();
    // held: nothing after the reading, and nothing was reached
    assert_eq!(go(json!({"rate_limits_read": used(95)}), Some(95)).0, Reply { result: Err(Failure::Reserve(Some(A * 1000))), reached: false, quota: None });
    assert_eq!(methods(), ["initialize", "initialized", "config/read", "account/rateLimits/read"]);
    assert_eq!(rig.sent("account/rateLimits/read")["params"], json!({"excludeResetCreditDetails": true}));
    // below the share the call goes on; a call that does not ask (the explicit test) sends whatever is used
    assert!(go(json!({"rate_limits_read": used(94)}), Some(95)).0.result.is_ok());
    assert_eq!(rig.all_sent("account/rateLimits/read").len(), 1);
    assert!(go(json!({"rate_limits_read": used(100)}), None).0.result.is_ok());
    assert_eq!(rig.all_sent("account/rateLimits/read").len(), 0);
    // unsupported, an error, malformed: the call goes on
    for script in [json!({}), json!({"rate_limits_read": {}, "error": {"method": "account/rateLimits/read"}}), json!({"rate_limits_read": "x"}), json!({"rate_limits_read": null})] {
        assert!(go(script.clone(), Some(95)).0.result.is_ok(), "{script}");
    }
    // a late answer: the call goes on after the short wait, with the rest of its own time
    let (r, took) = go(json!({"rate_limits_read": used(100), "rate_limits_read_delay_ms": 12_000}), Some(95));
    assert!(r.result.is_ok() && took >= Duration::from_secs(10), "{r:?} {took:?}");
}

#[test]
fn a_held_run_keeps_its_input_until_the_time_and_a_test_or_a_real_limit_ends_the_hold() {
    let rig = Rig::new(json!({}));
    rig.record(&Login::Fallback(rig.user.clone()));
    let t = rig.t;
    let end = t / 1000 + 7200;
    let marks = || (rig.meta("summary_limit_until_codex").and_then(|v| v.parse::<i64>().ok()), rig.meta("summary_limit_reserve_codex").is_some());
    let full = json!({"rate_limits_read": {"rateLimits": bucket(Some("codex"), &[("primary", json!(95), json!(end))])}});
    rig.pending("A", t);
    rig.script(full.clone());
    summarizer::check(&rig.core, &|| t + 6 * MIN);
    assert_eq!((rig.outcomes(), rig.turns(), marks()), (vec!["limited".to_string()], 0, (Some(end * 1000), true)));
    let row: (Option<i64>, Option<i64>) = rig.core.conn().query_row("SELECT latency_ms, in_tokens FROM summary_log", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(row, (None, None), "nothing was reached");
    // the explicit test sends its sample at the full quota and lifts the hold; the next run reads again
    assert_eq!(setup::admin_test(&rig.core, br#"{"backend": "codex", "wait_ms": 1830000}"#).unwrap()["ok"], json!(true));
    assert_eq!(marks(), (None, false));
    summarizer::check(&rig.core, &|| t + 8 * MIN);
    assert_eq!((rig.outcomes().last().map(String::as_str), marks()), (Some("limited"), (Some(end * 1000), true)));
    // a real limit takes the hold's place
    rig.script(failed_turn(json!("usageLimitExceeded"), &[json!({"primary": window(100.0, end + 3600)})]));
    summarizer::check(&rig.core, &|| end * 1000 + MIN);
    assert_eq!(marks(), (Some((end + 3600) * 1000), false));
    // after it the same input is summarized, and nothing is left of the pause
    rig.script(json!({"rate_limits_read": {"rateLimits": bucket(Some("codex"), &[("primary", json!(3), json!(end + 9000))])}}));
    summarizer::check(&rig.core, &|| (end + 3600) * 1000 + MIN);
    assert_eq!((rig.outcomes().last().map(String::as_str), marks()), (Some("written"), (None, false)));
}
