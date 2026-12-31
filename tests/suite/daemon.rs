//! The daemon over real HTTP (M2a): each test starts `membaton daemon run` with
//! MEMBATON_TEST_HOME set to its own temporary home and a free `daemon.port`.
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
use crate::common;

use common::TempDir;
use membaton::daemon::{self, LockState};
use membaton::core::{self as mcore, Core};
use membaton::policy::{self, PruneOutcome};
use membaton::settings::Settings;
use membaton::{auth, client, upgrade};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

use common::harness::free_port;

struct Home {
    dir: TempDir,
    port: u16,
}

/// A test home with the token file and, if `with_port`, `daemon.port` in settings.json.
fn home(with_port: bool) -> Home {
    let dir = TempDir::new("daemon");
    std::fs::write(dir.path().join("token"), format!("{TOKEN}\r\n")).unwrap();
    let port = free_port();
    if with_port {
        std::fs::write(dir.path().join("settings.json"), json!({"daemon": {"port": port}}).to_string()).unwrap();
    }
    // the daemon's git gets 20 s, as `loaded_git` gives it in process; no test here exercises the product's 2 s over HTTP
    std::fs::write(dir.path().join("test-git-timeout-ms"), "20000").unwrap();
    Home { dir, port }
}

fn membaton(home: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_membaton"));
    c.args(args).env(daemon::TEST_HOME_VAR, home).stdin(Stdio::null());
    for k in membaton::upgrade::PROXY_VARS {
        c.env_remove(k); // no proxy of the machine running the tests
    }
    c
}

/// Runs a daemon-only command (`daemon run|status|stop`) that must end on its own within 20 seconds.
fn finish(c: Command) -> Output {
    finish_within(c, Duration::from_secs(20), None)
}

/// A memory command's outer limit: its 60 s exchange with the daemon (src/memcli.rs) plus 15 s for the process's start and end.
const MEMORY_CLI_LIMIT: Duration = Duration::from_secs(75);

/// Runs a command that must end on its own within `limit`, with `stdin` written to it when given.
fn finish_within(mut c: Command, limit: Duration, stdin: Option<&[u8]>) -> Output {
    if stdin.is_some() {
        c.stdin(Stdio::piped());
    }
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    if let Some(input) = stdin {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    // both pipes are read while the child runs: a command that prints more than a pipe holds would otherwise wait for a reader
    let drain = |mut p: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = p.read_to_end(&mut b);
            b
        })
    };
    let (out, err) = (drain(Box::new(child.stdout.take().unwrap())), drain(Box::new(child.stderr.take().unwrap())));
    let until = Instant::now() + limit;
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > until {
            let _ = child.kill();
            let _ = child.wait(); // the pipes close with the child, so the readers end
            let _ = (out.join(), err.join());
            panic!("command did not end");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Output { status, stdout: out.join().unwrap(), stderr: err.join().unwrap() }
}

fn cli(h: &Home, args: &[&str]) -> (bool, String, String) {
    let o = finish(membaton(h.dir.path(), args));
    (o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string(), String::from_utf8_lossy(&o.stderr).trim().to_string())
}

/// A daemon child; killed on drop, so none outlives a failing test.
struct Daemon(Child);

impl Daemon {
    fn start(h: &Home) -> Daemon {
        let child = membaton(h.dir.path(), &["daemon", "run"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let mut d = Daemon(child);
        let until = Instant::now() + Duration::from_secs(15);
        while client::health(h.port, TOKEN).is_err() {
            assert!(d.0.try_wait().unwrap().is_none(), "daemon exited during start");
            assert!(Instant::now() < until, "daemon did not answer /health");
            std::thread::sleep(Duration::from_millis(50));
        }
        d
    }
    fn pid(&self) -> u32 {
        self.0.id()
    }
    fn wait_exit(&mut self) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if self.0.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn req(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> client::Response {
    client::request(port, method, path, headers, body.as_bytes(), Duration::from_secs(10)).unwrap()
}

fn bearer(v: &str) -> String {
    format!("Bearer {v}")
}

fn cred() -> String {
    auth::derive(TOKEN, auth::now_ms() + auth::DERIVED_LIFETIME_MS)
}

/// A JSON-RPC POST to /mcp; `version` goes into MCP-Protocol-Version when given.
fn mcp(port: u16, cred: &str, version: Option<&str>, body: &Value, extra: &[(&str, &str)]) -> client::Response {
    let auth = bearer(cred);
    let mut headers = vec![("Authorization", auth.as_str()), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")];
    if let Some(v) = version {
        headers.push(("MCP-Protocol-Version", v));
    }
    headers.extend_from_slice(extra);
    req(port, "POST", "/mcp", &headers, &body.to_string())
}

fn initialize(version: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
           "params": {"protocolVersion": version, "capabilities": {}, "clientInfo": {"name": "contract-test", "version": "1"}}})
}

fn tools_list() -> Value {
    json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
}

fn tool_names(v: &Value) -> Vec<String> {
    let mut n: Vec<String> = v["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    n.sort();
    n
}

/// A stateless JSON response: 200, application/json, no session id.
fn assert_stateless_json(r: &client::Response) -> Value {
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.header("content-type").is_some_and(|v| v.starts_with("application/json")), "{:?}", r.headers);
    assert!(r.header("mcp-session-id").is_none(), "{:?}", r.headers);
    let v = r.json();
    assert!(v.get("error").is_none(), "{v}");
    v
}

#[test]
fn mcp_contract_server_discover_2026_07_28() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "contract-test", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {}}}});
    let r = mcp(h.port, &cred(), Some("2026-07-28"), &body, &[("Mcp-Method", "server/discover")]);
    let v = assert_stateless_json(&r);
    assert_eq!(v["result"]["supportedVersions"], json!(["2025-06-18", "2026-07-28"]), "{v}");
    assert_eq!(v["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "membaton");
}

/// 0013 spec section 4: `initialize` answers 2025-06-18, the one supported version with a handshake, whatever it offers.
#[test]
fn mcp_contract_initialize_answers_2025_06_18() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let c = cred();
    for version in ["2025-06-18", "2025-11-25", "2024-11-05", "2026-07-28", "2099-01-01"] {
        let v = assert_stateless_json(&mcp(h.port, &c, None, &initialize(version), &[]));
        assert_eq!(v["result"]["protocolVersion"], "2025-06-18", "{version}: {v}");
        assert_eq!(v["result"]["serverInfo"]["name"], "membaton");
    }
    let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    assert_eq!(mcp(h.port, &c, Some("2025-06-18"), &note, &[]).status, 202);
    // No session id and no per-request _meta (Codex's 2025-06-18 form): the plan's stateless
    // settings, including stateless_protocol_metadata_required = false.
    let v = assert_stateless_json(&mcp(h.port, &c, Some("2025-06-18"), &tools_list(), &[]));
    // M2b: the five tools of spec section 9 (M2a answered with an empty list); 0028 P2 replaced work_checkpoint by handoff_edit.
    assert_eq!(tool_names(&v), ["decision_upsert", "handoff_edit", "memory_forget", "memory_get", "memory_recall"], "{v}");
}

fn discover_at(version: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": {
        "io.modelcontextprotocol/protocolVersion": version,
        "io.modelcontextprotocol/clientInfo": {"name": "contract-test", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {}}}})
}

fn unsupported(requested: &str) -> Value {
    json!({"code": -32022, "message": "Unsupported protocol version", "data": {"requested": requested, "supported": ["2025-06-18", "2026-07-28"]}})
}

/// 0013 spec 10.2, over every version in `mcp::supported()`: `initialize` answers a listed legacy version itself and a
/// modern one with 2025-06-18, and the guard passes the version.
#[test]
fn conformance_initialize_and_the_guard_at_every_supported_version() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let c = cred();
    for pv in membaton::mcp::supported() {
        let v = pv.as_str();
        let i = assert_stateless_json(&mcp(h.port, &c, None, &initialize(v), &[]));
        let want = if pv.has_initialize() { v } else { "2025-06-18" };
        assert_eq!(i["result"]["protocolVersion"], want, "initialize at {v}: {i}");
        let d = assert_stateless_json(&mcp(h.port, &c, Some(v), &discover_at(v), &[("Mcp-Method", "server/discover")]));
        assert!(d["result"]["supportedVersions"].as_array().unwrap().iter().any(|s| s == v), "the guard passed {v}: {d}");
    }
}

/// 0013 spec section 4: over HTTP, rmcp's transport refuses a `_meta` version without its header, and the guard any
/// header outside the two; the two pass.
#[test]
fn unsupported_versions_are_refused_by_rmcp_s_transport_or_the_guard() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let c = cred();
    let r = mcp(h.port, &c, None, &discover_at("2025-11-25"), &[]);
    assert_eq!((r.status, r.json()["error"]["code"].as_i64()), (400, Some(-32020)), "{}", r.text());
    let r = mcp(h.port, &c, Some("2025-11-25"), &discover_at("2025-11-25"), &[("Mcp-Method", "server/discover")]);
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(r.json(), json!({"jsonrpc": "2.0", "id": null, "error": unsupported("2025-11-25")}));
    for v in ["2024-11-05", "2025-03-26", "2099-01-01"] {
        let r = mcp(h.port, &c, Some(v), &tools_list(), &[]);
        assert_eq!((r.status, &r.json()["error"]), (400, &unsupported(v)), "{v}: {}", r.text());
    }
    assert_eq!(tool_names(&assert_stateless_json(&mcp(h.port, &c, Some("2025-06-18"), &tools_list(), &[]))).len(), 5);
    assert_stateless_json(&mcp(h.port, &c, Some("2026-07-28"), &discover_at("2026-07-28"), &[("Mcp-Method", "server/discover")]));
}

/// 0013 spec section 4: rmcp's handler itself refuses a full `_meta` outside the narrowed list with -32022 naming the
/// two (no HTTP, so neither rmcp's header check nor the guard runs).
#[test]
fn the_handler_refuses_a_version_outside_the_list_with_minus_32022() {
    use rmcp::ServiceExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let h = home(true);
    let core = std::sync::Arc::new(core_in(&h));
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let (client, server) = tokio::io::duplex(1 << 16);
        let svc = tokio::spawn(membaton::mcp::Mcp::new(core).serve(server));
        let (r, mut w) = tokio::io::split(client);
        let mut lines = BufReader::new(r).lines();
        let mut ask = async |v: &str| {
            w.write_all(format!("{}\n", discover_at(v)).as_bytes()).await.unwrap();
            serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()
        };
        let a = ask("2025-11-25").await;
        assert_eq!(a["error"], unsupported("2025-11-25"), "{a}");
        let a = ask("2026-07-28").await;
        assert_eq!(a["result"]["supportedVersions"], json!(["2025-06-18", "2026-07-28"]), "{a}");
        svc.abort();
    });
}

#[test]
fn authentication_origin_and_host() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let p = h.port;
    let list = tools_list().to_string();
    let post = |path: &str, auth: Option<&str>| {
        let a = auth.map(bearer);
        let mut hs = vec![("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")];
        if let Some(a) = &a {
            hs.push(("Authorization", a.as_str()));
        }
        req(p, "POST", path, &hs, &list).status
    };
    let now = auth::now_ms();
    assert_eq!(post("/mcp", Some(&cred())), 200);
    assert_eq!(post("/mcp", None), 401, "missing token");
    assert_eq!(post("/mcp", Some(&auth::derive(&TOKEN.replace('a', "b"), now + 600_000))), 401, "wrong token");
    assert_eq!(post("/mcp", Some(TOKEN)), 401, "/mcp rejects the master token");
    assert_eq!(post("/mcp", Some(&auth::derive(TOKEN, now - 1_000))), 401, "expired");
    assert_eq!(post("/mcp", Some(&auth::derive(TOKEN, now + 66 * 60_000))), 401, "beyond lifetime + 5 minutes");
    assert_eq!(post("/mcp", Some(&auth::derive(TOKEN, now + 64 * 60_000))), 200, "within lifetime + 5 minutes");
    assert_eq!(post("/admin/shutdown", None), 401, "missing token");
    assert_eq!(post("/admin/shutdown", Some(&TOKEN.replace('a', "b"))), 401, "wrong token");
    assert_eq!(post("/admin/shutdown", Some(&cred())), 401, "/admin rejects a derived credential");
    assert_eq!(post("/admin/other", Some(TOKEN)), 404, "the master token passes on /admin");
    // Origin: 403 for any value, also the daemon's own address, before authentication.
    let c = bearer(&cred());
    for origin in [format!("http://127.0.0.1:{p}"), "http://localhost".into(), "null".into(), "https://evil.example".into()] {
        assert_eq!(req(p, "POST", "/mcp", &[("Authorization", &c), ("Origin", &origin), ("Content-Type", "application/json")], &list).status, 403, "{origin}");
        assert_eq!(req(p, "GET", "/health?c=00112233445566778899aabbccddeeff", &[("Origin", &origin)], "").status, 403, "{origin}");
    }
    // Host: only 127.0.0.1:<port> or localhost:<port>.
    let mut ok_headers = vec![("Authorization", c.as_str()), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")];
    let local = format!("localhost:{p}");
    ok_headers.push(("Host", &local));
    assert_eq!(req(p, "POST", "/mcp", &ok_headers, &list).status, 200, "localhost:<port>");
    for host in [format!("evil.example:{p}"), format!("127.0.0.1:{}", p.wrapping_add(1)), "127.0.0.1".into(), "localhost".into(), format!("[::1]:{p}")] {
        let hs = [("Authorization", c.as_str()), ("Content-Type", "application/json"), ("Host", host.as_str())];
        assert_eq!(req(p, "POST", "/mcp", &hs, &list).status, 403, "{host}");
        assert_eq!(req(p, "GET", "/health?c=00112233445566778899aabbccddeeff", &[("Host", &host)], "").status, 403, "{host}");
    }
}

#[test]
fn health_proof_without_authentication() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let c = "00112233445566778899AABBCCDDEEFF";
    let r = req(h.port, "GET", &format!("/health?c={c}"), &[], "");
    assert_eq!(r.status, 200);
    let v = r.json();
    assert_eq!(v["ok"], true);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["api"], daemon::API);
    assert_eq!(v["proof"], auth::health_proof(TOKEN, c));
    assert_eq!(client::health(h.port, TOKEN).unwrap(), client::Health { version: env!("CARGO_PKG_VERSION").into(), api: daemon::API, elevated: false });
    assert!(client::health(h.port, &TOKEN.replace('a', "b")).is_err(), "a proof under another token fails");
    for bad in ["/health", "/health?c=", "/health?c=00112233445566778899aabbccddeef", "/health?c=00112233445566778899aabbccddeeff0", "/health?c=0011223344556677889zaabbccddeeff"] {
        assert_eq!(req(h.port, "GET", bad, &[], "").status, 400, "{bad}");
    }
}

/// 0010 section 10: a test home reads no token; `"elevated": true` only while `test-elevated` exists.
#[test]
fn health_reports_elevated_only_while_the_test_file_exists() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let get = || req(h.port, "GET", "/health?c=00112233445566778899aabbccddeeff", &[], "").json();
    assert!(get().get("elevated").is_none(), "absent, also from an elevated shell");
    assert!(!client::health(h.port, TOKEN).unwrap().elevated);
    std::fs::write(h.dir.path().join("test-elevated"), "").unwrap();
    assert_eq!(get()["elevated"], true);
    assert!(client::health(h.port, TOKEN).unwrap().elevated);
    std::fs::remove_file(h.dir.path().join("test-elevated")).unwrap();
    assert!(get().get("elevated").is_none());
}

#[test]
fn second_daemon_is_rejected_and_lock_holds_pid_and_port() {
    let h = home(true);
    let d = Daemon::start(&h);
    assert_eq!(std::fs::read_to_string(daemon::lock_path(h.dir.path())).unwrap(), format!("{}\n{}\n", d.pid(), h.port));
    assert_eq!(daemon::read_lock(h.dir.path()).unwrap(), LockState::Running { pid: d.pid(), port: h.port });
    let (ok, _, err) = cli(&h, &["daemon", "run"]);
    assert!(!ok && err.contains("another MemBaton daemon is running"), "{err}");
    assert!(client::health(h.port, TOKEN).is_ok(), "the first daemon still answers");
}

#[test]
fn start_is_rejected_without_daemon_port_in_a_test_home() {
    let h = home(false);
    let (ok, _, err) = cli(&h, &["daemon", "run"]);
    assert!(!ok && err.contains("no daemon.port"), "{err}");
    assert_eq!(daemon::read_lock(h.dir.path()).unwrap(), LockState::Free);
}

#[test]
fn a_refused_migration_leaves_its_cause_in_hook_log_and_no_text_of_a_row() {
    let h = home(true);
    let c = membaton::db::open(&h.dir.path().join("membaton.db")).unwrap();
    common::to_schema_15(&c);
    c.execute_batch("PRAGMA foreign_keys=OFF; INSERT INTO memory_source(memory_id, source_id, source_title) VALUES (999999, 1, 'words of a row')").unwrap();
    drop(c);
    let (ok, _, err) = cli(&h, &["daemon", "run"]);
    assert!(!ok && err.contains("schema 16 would lose or orphan rows"), "{err}");
    let log = log_text(&h);
    let line = " daemon start cannot open the database: schema 16 would lose or orphan rows: [0,0,0,0] became [0,0,0,0], 1 dangling keys";
    assert!(log.contains(line) && !log.contains("words of a row"), "{log}");
}

#[test]
fn start_is_rejected_without_a_valid_token() {
    let h = home(true);
    std::fs::write(h.dir.path().join("token"), &TOKEN[..60]).unwrap();
    let (ok, _, err) = cli(&h, &["daemon", "run"]);
    assert!(!ok && err.contains("token"), "{err}");
    std::fs::remove_file(h.dir.path().join("token")).unwrap();
    let (ok, _, err) = cli(&h, &["daemon", "run"]);
    assert!(!ok && err.contains("token"), "{err}");
}

#[test]
fn request_succeeds_after_a_daemon_restart() {
    let h = home(true);
    let c = cred();
    let mut d = Daemon::start(&h);
    assert_stateless_json(&mcp(h.port, &c, None, &initialize("2025-06-18"), &[]));
    let (ok, out, err) = cli(&h, &["daemon", "stop"]);
    assert!(ok && out.starts_with("stopped"), "{out} {err}");
    assert!(d.wait_exit());
    let _d2 = Daemon::start(&h);
    // Same credential, no session id, a new connection: no session error.
    let v = assert_stateless_json(&mcp(h.port, &c, Some("2025-06-18"), &tools_list(), &[]));
    assert_eq!(tool_names(&v).len(), 5, "{v}");
}

#[test]
fn daemon_status_and_stop() {
    let h = home(true);
    let mut d = Daemon::start(&h);
    let (ok, out, _) = cli(&h, &["daemon", "status"]);
    assert!(ok);
    assert_eq!(out, format!("running pid={} port={} version={} api={}", d.pid(), h.port, env!("CARGO_PKG_VERSION"), daemon::API));
    // The debug-only --home argument selects the same home without the variable.
    let mut by_arg = Command::new(env!("CARGO_BIN_EXE_membaton"));
    by_arg.args(["daemon", "status", "--home"]).arg(h.dir.path()).env_remove(daemon::TEST_HOME_VAR).stdin(Stdio::null());
    assert_eq!(String::from_utf8_lossy(&finish(by_arg).stdout).trim(), out);
    let (ok, out, err) = cli(&h, &["daemon", "stop"]);
    assert!(ok && out == format!("stopped pid={}", d.pid()), "{out} {err}");
    assert!(d.wait_exit(), "the daemon ended");
    assert_eq!(cli(&h, &["daemon", "status"]).1, "not running");
    assert_eq!(cli(&h, &["daemon", "stop"]).1, "not running");
}

// ---- 0005 L2: the admin memory routes and the tick ----

/// A folder with a `.membaton` marker file: a non-Git MemBaton project.
fn project() -> TempDir {
    let d = TempDir::new("proj");
    std::fs::write(d.path().join(".membaton"), "").unwrap();
    d
}

fn admin(h: &Home, op: &str, auth: &str, body: &Value) -> (u16, Value) {
    let a = bearer(auth);
    // the 60 s exchange budget of `membaton`'s memory commands (src/memcli.rs), not `req`'s 10 s: the daemon's git has 20 s here
    let headers = [("Authorization", a.as_str()), ("Content-Type", "application/json")];
    let r = client::request(h.port, "POST", &format!("/admin/memory/{op}"), &headers, body.to_string().as_bytes(), Duration::from_secs(60)).unwrap();
    (r.status, r.json())
}

fn ok(h: &Home, op: &str, body: Value) -> Value {
    let (s, v) = admin(h, op, TOKEN, &body);
    assert_eq!(s, 200, "{op}: {v}");
    v
}

fn count(h: &Home, sql: &str) -> i64 {
    rusqlite::Connection::open(h.dir.path().join("membaton.db")).unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Git's no answer is told apart from no project (0016 row 20): a marker folder under a git past its limit, then a
/// folder with no scope under a git that answers.
#[test]
fn a_memory_command_tells_git_not_answering_from_no_project() {
    let h = home(false);
    let mut core = core_in(&h);
    let p = project();
    let body = json!({"cwd": p.path()});
    assert_eq!(core.admin_memory("list", &body, policy::wall_ms()).map(drop), Ok(()), "git answers for a marker folder");
    core.scoper.git = membaton::scope::Git { path: "git".into(), timeout: Duration::ZERO };
    assert_eq!(core.admin_memory("list", &body, policy::wall_ms()).unwrap_err(), mcore::GIT_NO_ANSWER);
    core.scoper.git = common::loaded_git("git");
    let none = TempDir::new("noscope");
    assert_eq!(core.admin_memory("list", &json!({"cwd": none.path()}), policy::wall_ms()).unwrap_err(), mcore::NO_PROJECT);
}

#[test]
fn admin_memory_routes() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let p = project();
    let cwd = p.path().to_string_lossy().to_string();
    let body = json!({"cwd": cwd});
    assert_eq!(req(h.port, "POST", "/admin/memory/list", &[("Content-Type", "application/json")], &body.to_string()).status, 401, "no token");
    assert_eq!(admin(&h, "list", &TOKEN.replace('a', "b"), &body).0, 401, "wrong token");
    assert_eq!(admin(&h, "list", &cred(), &body).0, 401, "a derived MCP credential is refused");
    let (s, v) = admin(&h, "nope", TOKEN, &body);
    assert!(s == 400 && v["error"].as_str().unwrap().contains("unknown"), "{s} {v}");
    let none = TempDir::new("noscope");
    let (s, v) = admin(&h, "list", TOKEN, &json!({"cwd": none.path()}));
    assert_eq!((s, v["error"].as_str()), (400, Some(mcore::NO_PROJECT)));
    // each route with the token
    let a = ok(&h, "decision-add", json!({"cwd": cwd, "topic": "Auth Rule", "title": "use tokens", "body": "b"}));
    assert_eq!((a["topic"].as_str(), a["revision"].as_i64()), (Some("auth-rule"), Some(1)));
    assert_eq!(count(&h, "SELECT count(*) FROM scope"), 2, "the scope rows are recorded without a session");
    assert_eq!(count(&h, "SELECT count(*) FROM memory WHERE trust='user' AND host='cli' AND session_id IS NULL"), 1);
    let id = a["id"].as_i64().unwrap();
    assert_eq!(ok(&h, "list", json!({"cwd": cwd}))["rows"][0]["id"], id);
    let f = ok(&h, "forget", json!({"cwd": cwd, "id": id}));
    assert!(f["root_id"] == id && f["restore_until"].is_i64(), "{f}");
    assert_eq!(ok(&h, "list", json!({"cwd": cwd}))["rows"], json!([]));
    let all = ok(&h, "list", json!({"cwd": cwd, "all": true}));
    assert!(all["rows"][0]["forget_root_id"] == id && all["rows"][0]["restorable_until"].is_i64(), "{all}");
    assert_eq!(ok(&h, "restore", json!({"cwd": cwd, "root_id": id}))["restored"], json!([id]));
    let plan = ok(&h, "purge-plan", json!({"cwd": cwd, "topic": "auth rule"}));
    assert!(plan["rows"][0]["id"] == id && plan["tombstone_until"].is_i64(), "{plan}");
    assert_eq!(count(&h, "SELECT count(*) FROM memory"), 1, "the plan deletes nothing");
    let (s, v) = admin(&h, "purge", TOKEN, &json!({"cwd": cwd, "topic": "auth rule", "planned": [id, id + 1]}));
    assert_eq!((s, v["error"].as_str()), (400, Some(mcore::CHANGED)));
    assert_eq!(ok(&h, "purge", json!({"cwd": cwd, "topic": "auth rule", "planned": [id]}))["deleted"], json!([id]));
    assert_eq!(count(&h, "SELECT count(*) FROM memory"), 0);
    assert_eq!(ok(&h, "prune", json!({}))["complete"], true);
    let plan = ok(&h, "retention-plan", json!({}));
    assert_eq!(ok(&h, "retention-apply", json!({"plan": plan})), plan);
}

/// 0089 spec 7.8: the admin forget takes one step, also with the `confirm` of an older command line, and the purge plan holds the chain alone.
#[test]
fn admin_forget_is_one_step_and_the_purge_plan_holds_the_chain_alone() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let p = project();
    let cwd = p.path().to_string_lossy().to_string();
    let add = |topic: &str, title: &str| ok(&h, "decision-add", json!({"cwd": cwd, "topic": topic, "title": title, "body": "b"}))["id"].as_i64().unwrap();
    let (v1, v2) = (add("chain", "v1"), add("chain", "v2"));
    add("other", "another decision");
    let f = ok(&h, "forget", json!({"cwd": cwd, "topic": "chain", "confirm": "0123456789abcdef"}));
    assert_eq!(f["forgotten"], json!([v1, v2]), "{f}");
    assert!(f.get("cascade").is_none() && f.get("superseded").is_none() && f.get("confirm").is_none(), "{f}");
    let plan = ok(&h, "purge-plan", json!({"cwd": cwd, "topic": "chain"}));
    let mut ids: Vec<i64> = plan["rows"].as_array().unwrap().iter().map(|r| r["id"].as_i64().unwrap()).collect();
    ids.sort_unstable();
    assert_eq!(ids, [v1, v2], "{plan}");
}

#[test]
fn admin_show_route() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let (p, other) = (project(), project());
    let (cwd, ocwd) = (p.path().to_string_lossy().to_string(), other.path().to_string_lossy().to_string());
    let a = ok(&h, "decision-add", json!({"cwd": cwd, "topic": "Auth Rule", "title": "use tokens", "body": "the whole body, not cut"}));
    let id = a["id"].as_i64().unwrap();
    let body = json!({"cwd": cwd, "id": id});
    assert_eq!(req(h.port, "POST", "/admin/memory/show", &[("Content-Type", "application/json")], &body.to_string()).status, 401, "no token");
    assert_eq!(admin(&h, "show", &cred(), &body).0, 401, "a derived MCP credential is refused");
    let v = ok(&h, "show", body.clone());
    assert_eq!((v["kind"].as_str(), v["state"].as_str(), v["trust"].as_str(), v["topic"].as_str()), (Some("decision"), Some("active"), Some("user"), Some("auth-rule")));
    assert_eq!(v["text"], "use tokens\nthe whole body, not cut");
    // a forgotten row is still shown; an unknown id and another project's id are the same answer
    ok(&h, "forget", json!({"cwd": cwd, "id": id}));
    assert_eq!(ok(&h, "show", body.clone())["state"], "forgotten");
    let want = (400, Some(mcore::NOT_FOUND_ID));
    let (s, v) = admin(&h, "show", TOKEN, &json!({"cwd": cwd, "id": id + 99}));
    assert_eq!((s, v["error"].as_str()), want);
    let (s, v) = admin(&h, "show", TOKEN, &json!({"cwd": ocwd, "id": id}));
    assert_eq!((s, v["error"].as_str()), want, "another project's id");
    let (s, v) = admin(&h, "show", TOKEN, &json!({"cwd": cwd}));
    assert_eq!((s, v["error"].as_str()), (400, Some("give an id")));
}

/// 0017 P1: a daemon test home gives the daemon's git the 20 s that `loaded_git` gives it in process (`test-git-timeout-ms`,
/// settings.md; the product's 2 s stays), so a run beside other builds does not read as "git did not answer" (the limit
/// itself is covered by `a_memory_command_tells_git_not_answering_from_no_project`).
#[test]
fn a_daemon_test_home_gives_git_the_loaded_machine_limit() {
    assert_eq!(std::fs::read_to_string(home(true).dir.path().join("test-git-timeout-ms")).unwrap(), "20000");
}

/// 0089 spec 3: `show` gives the title, the body and the evidence, and no field of a row's sources.
#[test]
fn show_gives_an_items_title_body_and_evidence_and_no_sources() {
    let h = home(false);
    let core = core_in(&h);
    let p = project();
    let cwd = p.path().to_string_lossy().to_string();
    let id = core.admin_memory("decision-add", &json!({"cwd": cwd, "topic": "shown", "title": "the title", "body": "the body"}), policy::wall_ms()).unwrap()["id"].as_i64().unwrap();
    core.conn().execute("UPDATE memory SET evidence='{\"k\": 1}' WHERE id=?1", [id]).unwrap();
    let v = core.admin_memory("show", &json!({"cwd": cwd, "id": id}), policy::wall_ms()).unwrap();
    assert_eq!((v["text"].as_str(), v["evidence"].as_str()), (Some("the title\nthe body"), Some("{\"k\":1}")));
    assert!(v.get("sources").is_none() && v.get("sources_more").is_none(), "{v}");
}

#[test]
fn admin_decision_add_redacts_and_rejects() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let p = project();
    let cwd = p.path().to_string_lossy().to_string();
    let a = ok(&h, "decision-add", json!({"cwd": cwd, "topic": "db", "title": "credentials", "body": "password: Zq8vN3kLp0Xw7Ty"}));
    let body: String = rusqlite::Connection::open(h.dir.path().join("membaton.db"))
        .unwrap()
        .query_row("SELECT body FROM memory WHERE id=?1", [a["id"].as_i64().unwrap()], |r| r.get(0))
        .unwrap();
    assert!(body.contains("[REDACTED]") && !body.contains("Zq8vN3kLp0Xw7Ty"), "{body}");
    let (s, v) = admin(&h, "decision-add", TOKEN, &json!({"cwd": cwd, "topic": "-bad!", "title": "t", "body": "b"}));
    assert_eq!((s, v["error"].as_str()), (400, Some("invalid topic_key")));
    for (title, body) in [("x".repeat(81), "b".to_string()), ("t".to_string(), "b".repeat(2001))] {
        let (s, v) = admin(&h, "decision-add", TOKEN, &json!({"cwd": cwd, "topic": "ok", "title": title, "body": body}));
        assert!(s == 400 && v["error"].as_str().unwrap().starts_with("too long"), "{v}");
    }
}

#[test]
fn retention_apply_is_refused_when_the_files_retention_differs() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let want = "settings.json changed since the daemon started; run `membaton daemon stop`, then try again";
    // 0017 P2: the standing grace and the backup age are retention as well
    for key in ["checkpoint", "decision", "grace", "standing_grace", "backup"] {
        std::fs::write(h.dir.path().join("settings.json"), json!({"daemon": {"port": h.port}, "retention": {key: "5d"}}).to_string()).unwrap();
        for (op, body) in [("retention-plan", json!({})), ("retention-apply", json!({"plan": policy::RetentionPlan::default()}))] {
            let (s, v) = admin(&h, op, TOKEN, &body);
            assert_eq!((s, v["error"].as_str()), (400, Some(want)), "{key} {op}");
        }
    }
    // 0018 spec 1: the deferred key is an unknown key, not retention: it neither stops nor changes prune
    std::fs::write(h.dir.path().join("settings.json"), json!({"daemon": {"port": h.port}, "retention": {"codex_logs": "5d"}}).to_string()).unwrap();
    let (_, v) = admin(&h, "retention-plan", TOKEN, &json!({}));
    assert_ne!(v["error"].as_str(), Some(want), "codex_logs");
}

// ---- 0013 P3: the MCP era record ----

fn era_of(db: &rusqlite::Connection, host: &str) -> Option<String> {
    db.query_row("SELECT v FROM meta WHERE k=?1", [format!("mcp_era_{host}")], |r| r.get(0)).ok()
}

/// 0013 spec section 5, over real HTTP: a bound call writes its host's era; the same version in another request writes
/// nothing new, a changed one rewrites, and a restarted daemon writes at its first call; an unbound call or one without
/// the header writes nothing.
#[test]
fn bound_tool_calls_record_each_host_s_mcp_era() {
    use common::harness::{Env, Era, Fake, claude_start, hreq};
    let mut env = Env::start();
    let proj = project();
    env.hook_ok("session-start", &hreq("codex", "session-start", "cx", proj.path()));
    let p = Fake::start();
    env.hook_ok("session-start", &claude_start("cl", proj.path(), &p));
    let (err, _) = env.call(Era::Discover, "memory_recall", json!({}), None, Some("nobody"));
    assert!(err, "unbound");
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "memory_recall", "arguments": {}, "_meta": {"sessionId": "cx"}}});
    let c = bearer(&cred());
    let r = env.raw("POST", "/mcp", &[("Authorization", &c), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")], body.to_string().as_bytes());
    assert!(r.status == 200 && r.json()["result"]["isError"] != true, "bound, no header: {}", r.text());
    assert_eq!((era_of(&env.db(), "claude"), era_of(&env.db(), "codex")), (None, None));
    let recall = |env: &Env, era: Era, header: Option<&str>, session: Option<&str>| env.call_ok(era, "memory_recall", json!({}), header, session);
    recall(&env, Era::Discover, Some(&p.pair()), None);
    recall(&env, Era::Init, None, Some("cx"));
    let (claude, codex) = (era_of(&env.db(), "claude").unwrap(), era_of(&env.db(), "codex").unwrap());
    assert!(claude.starts_with("2026-07-28 ") && codex.starts_with("2025-06-18 "), "{claude} {codex}");
    std::thread::sleep(Duration::from_millis(5));
    recall(&env, Era::Discover, Some(&p.pair()), None);
    recall(&env, Era::Init, None, Some("cx"));
    assert_eq!((era_of(&env.db(), "claude"), era_of(&env.db(), "codex")), (Some(claude), Some(codex)), "same version: no write");
    recall(&env, Era::Discover, None, Some("cx"));
    let codex = era_of(&env.db(), "codex").unwrap();
    assert!(codex.starts_with("2026-07-28 "), "{codex}");
    std::thread::sleep(Duration::from_millis(5));
    env.restart().unwrap();
    recall(&env, Era::Discover, None, Some("cx"));
    let after = era_of(&env.db(), "codex").unwrap();
    assert!(after.starts_with("2026-07-28 ") && after != codex, "the first call after a restart writes: {codex} {after}");
}

/// 0013 spec section 5: a failed era write leaves the tool's answer as it is, and the next call writes.
#[test]
fn a_failed_era_write_changes_no_answer_and_the_next_call_writes() {
    use common::harness::{Env, Era, hreq};
    let env = Env::start();
    let proj = project();
    env.hook_ok("session-start", &hreq("codex", "session-start", "cx", proj.path()));
    let block = "CREATE TRIGGER no_era BEFORE INSERT ON meta WHEN NEW.k LIKE 'mcp_era_%' BEGIN SELECT RAISE(ABORT, 'blocked'); END;";
    env.db().execute_batch(block).unwrap();
    let a = env.call(Era::Init, "memory_recall", json!({}), None, Some("cx"));
    assert_eq!(era_of(&env.db(), "codex"), None);
    env.db().execute_batch("DROP TRIGGER no_era;").unwrap();
    let b = env.call(Era::Init, "memory_recall", json!({}), None, Some("cx"));
    assert_eq!((a, b.0), (b.clone(), false), "the same answer, not an error");
    assert!(era_of(&env.db(), "codex").unwrap().starts_with("2025-06-18 "));
}

/// 0013 spec section 5, `Core` with the wall clock injected: no write just under 24 hours, a write at 24 hours, hosts
/// apart, and a failed write retried by the next call of the same version.
#[test]
fn the_era_is_rewritten_after_24_hours_and_after_a_failed_write() {
    use membaton::scope::Host;
    let h = home(true);
    let core = core_in(&h);
    let w0 = 1_800_000_000_000;
    let era = |host: &str| era_of(&core.conn(), host);
    core.record_mcp_era(Host::Codex, "2025-06-18", w0);
    assert_eq!(era("codex"), Some(format!("2025-06-18 {w0}")));
    core.record_mcp_era(Host::Codex, "2025-06-18", w0 + policy::DAY - 1);
    assert_eq!(era("codex"), Some(format!("2025-06-18 {w0}")), "just under 24 hours");
    core.record_mcp_era(Host::Codex, "2025-06-18", w0 + policy::DAY);
    assert_eq!(era("codex"), Some(format!("2025-06-18 {}", w0 + policy::DAY)), "at 24 hours");
    core.record_mcp_era(Host::Claude, "2026-07-28", w0 + 1);
    assert_eq!((era("claude"), era("codex")), (Some(format!("2026-07-28 {}", w0 + 1)), Some(format!("2025-06-18 {}", w0 + policy::DAY))));
    core.conn().execute_batch("CREATE TRIGGER no_era BEFORE INSERT ON meta WHEN NEW.k LIKE 'mcp_era_%' BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();
    core.record_mcp_era(Host::Claude, "2025-06-18", w0 + 2);
    assert_eq!(era("claude"), Some(format!("2026-07-28 {}", w0 + 1)), "the write failed");
    core.conn().execute_batch("DROP TRIGGER no_era;").unwrap();
    core.record_mcp_era(Host::Claude, "2025-06-18", w0 + 3);
    assert_eq!(era("claude"), Some(format!("2025-06-18 {}", w0 + 3)), "retried by the next call");
}

fn core_in(h: &Home) -> Core {
    Core::open(h.dir.path(), TOKEN.into(), Settings::default(), common::loaded_git("git"), h.dir.path().join("user")).unwrap()
}

fn mhome(h: &Home) -> daemon::Home {
    daemon::Home { dir: h.dir.path().to_path_buf(), test: true }
}

fn log_text(h: &Home) -> String {
    std::fs::read_to_string(h.dir.path().join("logs").join("hook.log")).unwrap_or_default()
}

/// An old checkpoint row written at `at` (the retired writer gave it the 30 days of `retention.checkpoint`), then the clock moved to `to`: the
/// row is what prune still deletes.
fn old_checkpoint(core: &Core, at: i64, to: i64) {
    use common::{Legacy, walk};
    let c = core.conn();
    walk(&c, at);
    Legacy { expires_ms: Some(at + 30 * common::D), ..Legacy::new("s1", "old", &[]) }.seed(&c, at);
    walk(&c, to);
}

#[test]
fn tick_prunes_and_logs_each_condition_once() {
    use common::{D, H, T0, walk};
    let h = home(true);
    let core = core_in(&h);
    let mh = mhome(&h);
    policy::clock(&core.conn(), T0).unwrap();
    old_checkpoint(&core, T0, T0 + 38 * D);
    let t = core.tick(&mh, T0 + 38 * D);
    assert!(matches!(t.prune, Some(PruneOutcome::Done { deleted: 1, complete: true })) && t.swept, "{t:?}");
    assert!(matches!(core.tick(&mh, T0 + 38 * D).prune, Some(PruneOutcome::Done { deleted: 0, .. })), "a second tick deletes nothing");
    assert_eq!(log_text(&h).matches("prune: deleted 1 rows").count(), 1);
    // a broken file, then a changed retention.*, stop it
    let sp = h.dir.path().join("settings.json");
    let good = std::fs::read_to_string(&sp).unwrap();
    for bad in ["{".to_string(), json!({"daemon": {"port": h.port}, "retention": {"grace": "1d"}}).to_string()] {
        std::fs::write(&sp, &bad).unwrap();
        for _ in 0..2 {
            assert!(matches!(core.tick(&mh, T0 + 38 * D).prune, Some(PruneOutcome::Stopped { .. })));
        }
        std::fs::write(&sp, &good).unwrap();
        assert!(matches!(core.tick(&mh, T0 + 38 * D).prune, Some(PruneOutcome::Done { .. })));
    }
    let log = log_text(&h);
    assert_eq!(log.matches("tick prune: stopped: settings error").count(), 1, "{log}");
    assert_eq!(log.matches("tick prune: ended: stopped: settings error").count(), 1, "{log}");
    assert_eq!(log.matches("tick prune: stopped: settings.json changed since the daemon started").count(), 1, "{log}");
    // a clock more than a day off skips prune without recording a jump
    let off = T0 + 40 * D;
    for _ in 0..2 {
        assert!(core.tick(&mh, off).prune.is_none());
    }
    assert!(membaton::db::meta_get(&core.conn(), "jump_since_ms").unwrap().is_none());
    assert_eq!(log_text(&h).matches("prune: skipped: the clock is more than a day").count(), 1);
    // an accepted jump: two identical held ticks log one line, and its end one more
    policy::accept_jump(&core.conn(), off).unwrap();
    for w in [off + H, off + 2 * H] {
        assert!(matches!(core.tick(&mh, w).prune, Some(PruneOutcome::Held { .. })));
    }
    walk(&core.conn(), off + D + H);
    core.tick(&mh, off + D + H);
    let log = log_text(&h);
    assert_eq!(log.matches("tick prune: held until").count(), 1, "{log}");
    assert_eq!(log.matches("tick prune: ended: held until").count(), 1, "{log}");
    // a cleanup blocked by a reader in another program
    old_checkpoint(&core, off + D + H, off + 40 * D);
    let reader = rusqlite::Connection::open(h.dir.path().join("membaton.db")).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
    assert!(matches!(core.tick(&mh, off + 40 * D).prune, Some(PruneOutcome::Done { deleted: 1, complete: false })));
    drop(reader);
    assert_eq!(log_text(&h).matches("prune: file cleanup incomplete").count(), 1);
    // a database error
    core.conn().execute_batch("DROP TABLE summary_log").unwrap();
    assert!(core.tick(&mh, off + 40 * D).prune.is_none());
    assert_eq!(log_text(&h).matches("prune: failed: database error").count(), 1);
}

/// 0017 P2: the two new retention keys are retention for the prune guard (a change needs a restart); the standing limits are not.
#[test]
fn the_new_retention_keys_stop_prune_when_changed_and_the_standing_limits_do_not() {
    let h = home(true);
    let core = core_in(&h);
    let write = |body: serde_json::Value| {
        let mut v = json!({"daemon": {"port": h.port}});
        v.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        std::fs::write(h.dir.path().join("settings.json"), v.to_string()).unwrap();
    };
    let changed = "settings.json changed since the daemon started; run `membaton daemon stop`";
    write(json!({"limits": {"standing_per_project": 12, "standing_per_session": 3, "standing_window": "2d"}, "inject": {"stale": {"standing_review_after": "200d"}}}));
    assert_eq!(core.settings_stop(), None);
    for retention in [json!({"standing_grace": "30d"}), json!({"backup": "10d"})] {
        write(json!({"retention": retention}));
        assert_eq!(core.settings_stop().as_deref(), Some(changed));
    }
    // the value the daemon started with is no change
    write(json!({"retention": {"standing_grace": "90d", "backup": "7d"}}));
    assert_eq!(core.settings_stop(), None);
}

#[test]
fn tick_stops_after_a_start_load_with_errors() {
    let h = home(true);
    let mut core = core_in(&h);
    core.start_errors = vec!["retention.grace: expected a duration".into()];
    assert!(matches!(core.tick(&mhome(&h), common::T0).prune, Some(PruneOutcome::Stopped { .. })));
    assert!(log_text(&h).contains("prune: stopped: settings error; fix it, then run `membaton daemon stop`"));
}

/// 0018 spec 2: the daemon reads `limits.*` once at start (a change needs `membaton daemon stop`) and a change of them is
/// not a retention change, so it never stops prune; a wrong cap does stop prune as any settings error does, and the
/// started core keeps the values it loaded.
#[test]
fn limits_are_read_at_start_and_a_wrong_cap_stops_prune_like_any_settings_error() {
    let h = home(true);
    let core = core_in(&h);
    let started = core.settings.clone();
    let write = |limits: serde_json::Value| std::fs::write(h.dir.path().join("settings.json"), json!({"daemon": {"port": h.port}, "limits": limits}).to_string()).unwrap();
    write(json!({"decisions_per_project": 7, "warn_database_mib": 1}));
    assert_eq!(core.settings_stop(), None, "limits are not retention");
    assert_eq!(core.settings, started, "no hot reload of the daemon's settings");
    write(json!({"decisions_per_project": "OFF"}));
    assert_eq!(core.settings_stop().as_deref(), Some("settings error"), "an invalid cap is a settings error");
    // a start with a wrong cap keeps its stop and never treats the cap as unlimited
    let loaded = membaton::settings::load(h.dir.path(), &|_| None);
    assert_eq!(loaded.settings.decisions_per_project, membaton::settings::Cap::Invalid);
    assert!(!loaded.prune_allowed());
}

#[test]
fn tick_sweeps_only_while_upgrade_lock_is_free() {
    let h = home(true);
    let core = core_in(&h);
    let mh = mhome(&h);
    let inst = upgrade::install_dir(&mh).unwrap();
    std::fs::create_dir_all(&inst).unwrap();
    std::fs::write(inst.join(upgrade::EXE), "").unwrap();
    let old = inst.join("membaton.old-1.exe");
    std::fs::write(&old, "").unwrap();
    let held = daemon::hold(&upgrade::lock_path(&mh)).unwrap().unwrap();
    assert!(!core.tick(&mh, common::T0).swept && old.exists(), "held: no sweep");
    drop(held);
    assert!(core.tick(&mh, common::T0).swept && !old.exists(), "free: swept");
}

/// 0016 P0 row 10: the daemon's start sweep deletes the temporary copies of the token and `.env` a writer that died
/// mid-write left in the home, once over 1 minute old; a younger copy (a write in progress) and other files stay.
#[test]
fn the_start_sweep_deletes_old_temporary_copies_of_the_token_and_env_only() {
    let h = home(true);
    let file = |name: &str, old: bool| {
        let p = h.dir.path().join(name);
        std::fs::write(&p, "x").unwrap();
        if old {
            let t = std::time::SystemTime::now() - Duration::from_secs(120);
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        }
        p
    };
    let gone = [file("token.4242.0a1b2c3d.tmp", true), file(".env.4242.0a1b2c3d.tmp", true)];
    // the names create_private makes are the ones the sweep selects
    for name in ["token", ".env"] {
        let made = membaton::ensure::copy_path(&h.dir.path().join(name));
        assert!(membaton::ensure::is_private_copy(&made.file_name().unwrap().to_string_lossy()), "{}", made.display());
    }
    // same prefix, another form: not a copy MemBaton made
    let mismatches = [
        "token.backup.tmp",
        ".env.backup.tmp",
        "token.notes.2026.tmp",
        "token.4242.0a1b2c3.tmp",
        "token.4242.0a1b2c3d4.tmp",
        "token.4244.0A1B2C3D.tmp", // not 4242: Windows names ignore case
        "token.+4242.0a1b2c3d.tmp",
        "token.99999999999.0a1b2c3d.tmp",
        ".env.4242.0a1b2c3d.tmp.tmp",
        "token..0a1b2c3d.tmp",
    ]
    .map(|n| file(n, true));
    // young: the daemon answers within Daemon::start's 15 s, so they are under a minute old when it sweeps
    let kept = [
        file("token.4243.0a1b2c3e.tmp", false),
        file(".env.4243.0a1b2c3e.tmp", false),
        file("settings.json.4242.tmp", true),
        file("other.tmp", true),
    ];
    let _d = Daemon::start(&h);
    for p in &gone {
        assert!(!p.exists(), "{} was left", p.display());
    }
    for p in kept.iter().chain(&mismatches) {
        assert!(p.exists(), "{} was deleted", p.display());
    }
    assert_eq!(std::fs::read_to_string(h.dir.path().join("token")).unwrap(), format!("{TOKEN}\r\n"), "the token itself stays");
}

// ---- 0005 L3: the memory commands through the debug exe ----

fn in_dir(h: &Home, dir: &Path, args: &[&str], vars: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let mut c = membaton(h.dir.path(), args);
    c.current_dir(dir).envs(vars.iter().copied());
    let o = finish_within(c, MEMORY_CLI_LIMIT, None);
    (o.status.code(), String::from_utf8_lossy(&o.stdout).trim().to_string(), String::from_utf8_lossy(&o.stderr).trim().to_string())
}

#[test]
fn memory_commands_outputs_and_exit_codes() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let p = project();
    let run = |args: &[&str]| in_dir(&h, p.path(), args, &[]);
    let (code, out, err) = run(&["decision", "add", "Auth Rule", "use tokens", "the body"]);
    assert!(code == Some(0) && out.ends_with("topic auth-rule revision 1"), "{out} {err}");
    let id: i64 = out.split_whitespace().nth(1).unwrap().parse().unwrap();
    // the body from standard input
    let mut c = membaton(h.dir.path(), &["decision", "add", "db", "from stdin", "-"]);
    c.current_dir(p.path());
    let o = finish_within(c, MEMORY_CLI_LIMIT, Some(b"read from stdin\n"));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(count(&h, "SELECT count(*) FROM memory WHERE body='read from stdin'"), 1);
    let (code, out, _) = run(&["list"]);
    assert!(code == Some(0) && out.lines().any(|l| l.starts_with(&format!("{id} decision active user r1 expires ")) && l.ends_with("use tokens")), "{out}");
    // 0089 spec 3: a forget takes one step, so `--confirm` belongs to nothing
    let (code, _, err) = run(&["forget", &id.to_string(), "--confirm", "0123456789abcdef"]);
    assert!(code == Some(2) && err.contains("--confirm does not apply to a forget"), "{code:?} {err}");
    assert_eq!(count(&h, &format!("SELECT count(*) FROM memory WHERE id={id} AND state='active'")), 1, "nothing forgotten");
    let (code, out, _) = run(&["forget", &id.to_string()]);
    assert!(code == Some(0) && out.contains(&format!("forgot: {id} (root {id})")) && out.contains(&format!("restore with `membaton restore {id}` until ")), "{out}");
    let (_, out, _) = run(&["list", "--all"]);
    assert!(out.contains(&format!("{id} decision forgotten user r1 expires ")) && out.contains(&format!("root {id} restorable until ")), "{out}");
    let (code, out, _) = run(&["show", &id.to_string()]);
    assert!(code == Some(0) && out.starts_with(&format!("{id} decision forgotten user r1 expires ")) && out.contains("use tokens\nthe body\nVerification: confirmed; recorded by cli at "), "{out}");
    let (code, _, err) = run(&["show", "999999"]);
    assert!(code == Some(1) && err.contains("not found: no such id in this project"), "{err}");
    assert_eq!(run(&["restore", &id.to_string()]).1, format!("restored: {id}"));
    let (code, _, err) = run(&["restore", "999999"]);
    assert!(code == Some(1) && err.contains("not found"), "{err}");
    let (code, out, _) = run(&["prune"]);
    assert!(code == Some(0) && out.contains("deleted 0 rows") && out.ends_with("file cleanup complete"), "{out}");
    let (code, out, _) = run(&["retention", "apply", "--dry-run"]);
    assert!(code == Some(0) && out.contains("decision: 0 earlier, 0 later, 0 hidden at once"), "{out}");
    // purge: --yes is no answer (not an option of forget), nor is MEMBATON_YES; without a console nothing is deleted
    let (code, _, _) = run(&["forget", "--purge", &id.to_string(), "--yes"]);
    assert_ne!(code, Some(0));
    let (code, out, _) = in_dir(&h, p.path(), &["forget", "--purge", &id.to_string()], &[("MEMBATON_YES", "1")]);
    assert!(code == Some(1) && out.contains("No console") && out.contains(&format!("{id} decision active")) && !out.contains("use tokens"), "{out}");
    assert_eq!(count(&h, &format!("SELECT count(*) FROM memory WHERE id={id}")), 1, "nothing deleted");
    // no project in the folder
    let none = TempDir::new("noscope");
    let (code, _, err) = in_dir(&h, none.path(), &["list"], &[]);
    assert!(code == Some(1) && err.contains(mcore::NO_PROJECT), "{err}");
}

/// 0012 spec 4 and 5 through the admin routes: `list --all`, `forget`, `restore <id>` (0028 P2: the retire route is gone,
/// and a forget says whether a document may hold a copy of what it forgot).
#[test]
fn admin_list_restore_and_forget_routes_and_no_retire_route() {
    let h = home(false);
    let core = core_in(&h);
    let p = project();
    let cwd = p.path().to_string_lossy().to_string();
    let sc = core.scoper.identify(&cwd).unwrap();
    let am = |op: &str, body: Value| core.admin_memory(op, &body, policy::wall_ms());
    let dec = am("decision-add", json!({"cwd": cwd, "topic": "t", "title": "source decision", "body": "b"})).unwrap()["id"].as_i64().unwrap();
    let (project_id, worktree_id) = (sc.project_id.as_str(), sc.worktree_id.as_str());
    assert_eq!(am("retire", json!({"cwd": cwd, "id": dec})), Err("unknown memory operation retire".to_string()), "the retire route is gone");
    let done = am("forget", json!({"cwd": cwd, "id": dec})).unwrap();
    assert_eq!(done["root_id"], dec, "{done}");
    assert_eq!(done["documents_may_hold_copies"], json!(false), "no project document, nothing to warn about: {done}");
    let all = am("list", json!({"cwd": cwd, "all": true})).unwrap();
    let row = all["rows"].as_array().unwrap().iter().find(|r| r["id"] == dec).unwrap().clone();
    assert_eq!((row["state"].as_str(), row["forget_root_id"].clone(), row["restorable_until"].is_i64(), row["retired"].clone()), (Some("forgotten"), json!(dec), true, json!(null)));
    let back = am("restore", json!({"cwd": cwd, "root_id": dec})).unwrap();
    assert_eq!(back["restored"].as_array().unwrap().len(), 1, "{back}");
    // once a project holds a document the answer says so
    let who = membaton::handoff::Who { actor: membaton::handoff::Actor::Agent, host: "codex", session: Some("s1") };
    let ctx = membaton::handoff::Ctx { token: None, language: None, retention_ms: 30 * common::D };
    membaton::handoff::edit(&mut core.conn(), project_id, worktree_id, &who, &membaton::handoff::Edit { goal: Some("a goal"), add: vec![], remove: vec![], event_id: None }, &ctx, policy::wall_ms()).unwrap();
    let done = am("forget", json!({"cwd": cwd, "id": dec})).unwrap();
    assert_eq!(done["documents_may_hold_copies"], json!(true), "{done}");
}

/// Stops a background writer however its scope ends, unwinding included.
struct StopOnDrop<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// 0018 spec 6 through the real debug exe: checkpoints with titles of the longest size in Korean, so that each mode prints over
/// 4 MiB of real stdout, listed while another connection inserts a bounded number of rows. The output is the database's own
/// order, whole and once; no page nears the client's body cap; a client that does not page is told to update instead of being
/// given part of the list.
#[test]
fn list_prints_over_4_mib_in_both_modes_and_tells_an_unpaging_client_to_update() {
    let h = home(true);
    let _d = Daemon::start(&h);
    let p = project();
    let (code, out, err) = in_dir(&h, p.path(), &["decision", "add", "seed", "a decision", "body"], &[]);
    assert_eq!(code, Some(0), "{out} {err}");
    let db_path = h.dir.path().join("membaton.db");
    let conn = membaton::db::open(&db_path).unwrap();
    let scope = |kind: &str| -> String { conn.query_row("SELECT id FROM scope WHERE kind=?1", [kind], |r| r.get(0)).unwrap() };
    let project_id = scope("project");
    let now = policy::wall_ms();
    let insert = |c: &rusqlite::Connection, n: usize, expires: i64, state: &str| {
        let goal = format!("{n:06}{}", "가".repeat(114));
        let seq = policy::next_seq(c).unwrap();
        let (norm, fts) = membaton::search::index_row(&goal, "");
        c.execute(
            "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id,
               branch, head_sha, occurred_ms, verified_ms, created_ms, expires_ms, state)
             VALUES (?1, ?2, NULL, 'reference', ?3, '{}', ?4, ?5, 'agent', 1, ?6, 'codex', 's', 'main', ?7, ?6, ?6, ?6, ?8, ?9)",
            rusqlite::params![seq, project_id, goal, norm, fts, now, "a".repeat(40), expires, state],
        )
        .unwrap();
    };
    // a title is cut in a listing, so a line is about 160 bytes: 27,200 live rows are over the 4 MiB of stdout in the default mode
    const ROWS: usize = 32_000;
    let tx = conn.unchecked_transaction().unwrap();
    for n in 0..ROWS {
        match n % 20 {
            1 => insert(&tx, n, 1, "active"), // expired
            2 => insert(&tx, n, now + 30 * 86_400_000, "superseded"),
            3 => insert(&tx, n, now + 30 * 86_400_000, "forgotten"),
            _ => insert(&tx, n, now + 30 * 86_400_000, "active"),
        }
    }
    tx.commit().unwrap();
    membaton::db::refresh_stats(&conn).unwrap();
    let ids = |sql: &str| -> Vec<i64> {
        conn.prepare(sql).unwrap().query_map(rusqlite::params![project_id, now], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    let live = ids("SELECT id FROM memory WHERE project_id=?1 AND state='active' AND expires_ms > ?2 ORDER BY seq DESC");
    let every = ids("SELECT id FROM memory WHERE project_id=?1 AND ?2 > 0 ORDER BY seq DESC");
    assert_eq!((live.len(), every.len()), (ROWS * 17 / 20 + 1, ROWS + 1));
    let stop = std::sync::atomic::AtomicBool::new(false);
    for (args, want, all) in [(&["list"][..], &live, false), (&["list", "--all"][..], &every, true)] {
        let (code, out, err) = std::thread::scope(|sc| {
            // another connection inserts while the CLI walks its pages: bounded in count and time, and stopped by the guard
            // on every way out of this scope
            let _stop = StopOnDrop(&stop);
            let w = sc.spawn(|| {
                let c = membaton::db::open(&db_path).unwrap();
                let end = Instant::now() + Duration::from_secs(60);
                for n in 0..400 {
                    if stop.load(std::sync::atomic::Ordering::Relaxed) || Instant::now() > end {
                        break;
                    }
                    insert(&c, 900_000 + n, now + 86_400_000, "active");
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let r = in_dir(&h, p.path(), args, &[]);
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            w.join().unwrap();
            r
        });
        stop.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(code, Some(0), "{err}");
        assert!(out.len() > 4 * 1024 * 1024, "all={all}: {} bytes of stdout", out.len());
        let got: Vec<i64> = out.lines().map(|l| l.split(' ').next().unwrap().parse().unwrap()).collect();
        assert!(got.windows(2).all(|w| w[0] > w[1]), "descending and no id twice (all={all})");
        // the rows that existed before the walk, in the database's own order; later inserts may or may not appear, never twice
        let late: Vec<i64> = got.iter().copied().filter(|g| !want.contains(g)).collect();
        assert!(late.iter().all(|g| *g > want[0]), "only newer rows are extra (all={all})");
        assert_eq!(got.iter().copied().filter(|g| want.contains(g)).collect::<Vec<_>>(), *want, "all={all}");
    }
    // a client that does not page: the whole list is far over the body cap, so an explicit error, never a short success
    let cwd = p.path().to_string_lossy().to_string();
    let (status, v) = admin(&h, "list", TOKEN, &json!({"cwd": cwd, "all": true}));
    assert_ne!(status, 200, "{}", v.to_string().chars().take(200).collect::<String>());
    assert!(v.to_string().contains("update membaton"), "{v}");
    // a page sent to a paging client is far under the cap and names its next page
    let (status, v) = admin(&h, "list", TOKEN, &json!({"cwd": cwd, "all": true, "paged": true}));
    assert_eq!(status, 200);
    assert!(v.to_string().len() < 2 * 1024 * 1024 + 4096 && v["rows"].as_array().unwrap().len() == 500 && v["next"]["before"].is_i64(), "{}", v.to_string().len());
}
