//! The stdio MCP relay (0003 spec section 4, plan D5e): local lists, forwarded headers, proofs, errors.
mod common;

use common::harness::{Env, TOKEN, hreq};
use common::m2c::{self, Listener, Mode, TestHome};
use membaton::{auth, daemon, mcp, proc, relay};
use rmcp::model::ProtocolVersion;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const MODERN: &str = "2026-07-28";

/// A running relay: lines in, parsed lines out (every stdout line must be a JSON-RPC message).
struct Relay {
    child: Child,
    stdin: Option<ChildStdin>,
    out: mpsc::Receiver<String>,
    t0: Instant,
}

impl Relay {
    fn start(host: &str, home: &Path) -> Relay {
        let mut c = m2c::membaton(home);
        c.env_remove(daemon::TEST_HOME_VAR).args(["mcp-relay", "--host", host, "--home"]).arg(home);
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, out) = mpsc::channel();
        std::thread::spawn(move || {
            for l in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(l);
            }
        });
        Relay { stdin: child.stdin.take(), child, out, t0: Instant::now() }
    }

    fn send(&mut self, v: &Value) {
        self.line(&v.to_string());
    }

    fn line(&mut self, l: &str) {
        self.bytes(format!("{l}\n").as_bytes());
    }

    fn bytes(&mut self, b: &[u8]) {
        let s = self.stdin.as_mut().unwrap();
        s.write_all(b).unwrap();
        s.flush().unwrap();
    }

    fn next(&self, wait: Duration) -> Value {
        let l = self.out.recv_timeout(wait).unwrap_or_else(|e| panic!("no answer within {wait:?}: {e}"));
        let v: Value = serde_json::from_str(&l).unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {l}"));
        assert_eq!(v["jsonrpc"], "2.0", "{l}");
        v
    }

    /// One request and its answer.
    fn ask(&mut self, v: &Value) -> Value {
        self.send(v);
        self.next(Duration::from_secs(20))
    }

    fn silent(&self, wait: Duration) {
        if let Ok(l) = self.out.recv_timeout(wait) {
            panic!("unexpected output: {l}");
        }
    }

    /// Closes stdin; the relay must exit 0 soon. Returns how long it took.
    fn close(mut self) -> Duration {
        drop(self.stdin.take());
        let t0 = Instant::now();
        let until = t0 + Duration::from_secs(10);
        loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                assert!(s.success(), "{s}");
                return t0.elapsed();
            }
            assert!(Instant::now() < until, "the relay did not exit at stdin EOF");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn req(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn meta(version: &str) -> Value {
    json!({"io.modelcontextprotocol/protocolVersion": version, "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"}, "io.modelcontextprotocol/clientCapabilities": {}})
}

fn error_code(v: &Value) -> i64 {
    v["error"]["code"].as_i64().unwrap_or_else(|| panic!("not an error: {v}"))
}

// ---- a fake daemon that proves itself and records what it receives ----

#[derive(Clone, Copy, PartialEq)]
enum Post {
    /// Answers with JSON (initialize echoes the requested version, else 2025-06-18); a notification gets 202.
    Json,
    /// Answers as an event stream.
    Sse,
    /// Answers, then closes the connection without saying so.
    CloseAfter,
    /// Reads the POST and closes without an answer.
    Drop,
    /// Answers 500.
    Status500,
    /// Answers 400 with this body.
    Reject(&'static str),
    /// Waits a second, then answers.
    Slow,
}

struct Fake {
    seen: Arc<Mutex<Vec<(usize, String)>>>,
    stop: Arc<AtomicBool>,
}

impl Fake {
    fn start(port: u16, version: &'static str, post: Post) -> Fake {
        let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
        l.set_nonblocking(true).unwrap();
        let (seen, stop) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)));
        let (s2, st2) = (seen.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut n = 0;
            while !st2.load(Ordering::SeqCst) {
                let Ok((s, _)) = l.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                n += 1;
                let s2 = s2.clone();
                std::thread::spawn(move || serve(s, n, version, post, &s2));
            }
        });
        Fake { seen, stop }
    }

    fn requests(&self) -> Vec<(usize, String)> {
        self.seen.lock().unwrap().clone()
    }

    /// The POSTs to /mcp, each as (connection, head and body).
    fn posts(&self) -> Vec<(usize, String)> {
        self.requests().into_iter().filter(|(_, r)| r.starts_with("POST /mcp ")).collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn header<'a>(req: &'a str, name: &str) -> Option<&'a str> {
    req.split("\r\n\r\n").next()?.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn read_one(r: &mut BufReader<TcpStream>) -> Option<String> {
    let mut head = String::new();
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).ok()? == 0 {
            return None;
        }
        head.push_str(&l);
        if l == "\r\n" {
            break;
        }
    }
    let len: usize = header(&head, "content-length").map_or(0, |v| v.parse().unwrap());
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    Some(head + &String::from_utf8_lossy(&body))
}

fn serve(s: TcpStream, n: usize, version: &str, post: Post, seen: &Mutex<Vec<(usize, String)>>) {
    s.set_nonblocking(false).unwrap();
    let mut w = s.try_clone().unwrap();
    let mut r = BufReader::new(s);
    while let Some(req) = read_one(&mut r) {
        seen.lock().unwrap().push((n, req.clone()));
        let reply = |w: &mut TcpStream, status: u16, ctype: &str, body: &str| {
            let _ = write!(w, "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        };
        if req.starts_with("GET /health") {
            let c = req.split("c=").nth(1).and_then(|x| x.split(' ').next()).unwrap_or("");
            reply(&mut w, 200, "application/json", &json!({"ok": true, "version": version, "api": daemon::API, "proof": auth::health_proof(TOKEN, c)}).to_string());
            continue;
        }
        let body: Value = serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap_or("")).unwrap_or(Value::Null);
        let Some(id) = body.get("id") else {
            // a rejecting daemon refuses a notification too; otherwise 202
            match post {
                Post::Reject(b) => reply(&mut w, 400, "application/json", b),
                _ => reply(&mut w, 202, "application/json", ""),
            }
            continue;
        };
        // as rmcp: an initialize whose header names another version than its body is refused
        let asked = body["params"]["protocolVersion"].as_str();
        if body["method"] == "initialize" && header(&req, "mcp-protocol-version").is_some_and(|h| Some(h) != asked) {
            reply(&mut w, 400, "application/json", &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "header does not match initialize params.protocolVersion"}}).to_string());
            continue;
        }
        // a version this fake does not serve: a JSON-RPC error in a 200
        if body.pointer("/params/_meta/io.modelcontextprotocol~1protocolVersion").and_then(Value::as_str) == Some(UNSERVED) {
            reply(&mut w, 200, "application/json", &json!({"jsonrpc": "2.0", "id": id, "error": mcp::unsupported_error(UNSERVED)}).to_string());
            continue;
        }
        let result = if body["method"] == "initialize" {
            json!({"protocolVersion": asked.unwrap_or("2025-06-18")})
        } else {
            json!({"method": body["method"]})
        };
        let answer = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
        match post {
            Post::Json => reply(&mut w, 200, "application/json", &answer),
            Post::Sse => reply(&mut w, 200, "text/event-stream", &format!("event: message\ndata: {answer}\n\n")),
            Post::CloseAfter => {
                reply(&mut w, 200, "application/json", &answer);
                let _ = w.shutdown(std::net::Shutdown::Both);
                seen.lock().unwrap().push((n, "CLOSED".into()));
                return;
            }
            Post::Drop => return,
            Post::Status500 => reply(&mut w, 500, "text/plain", &"x".repeat(300)),
            Post::Reject(b) => reply(&mut w, 400, "application/json", b),
            Post::Slow => {
                std::thread::sleep(Duration::from_secs(1));
                reply(&mut w, 200, "application/json", &answer);
            }
        }
    }
}

/// The one `_meta` version the fake answers with a JSON-RPC error.
const UNSERVED: &str = "2099-01-01";

fn post_body(r: &str) -> Value {
    serde_json::from_str(r.split("\r\n\r\n").nth(1).unwrap()).unwrap()
}

// ---- the tests ----

/// The daemon's answer to one request at a protocol version: its result, or for a version outside the two the error
/// of its 400.
fn daemon_answer(env: &Env, method: &str, version: &str) -> Value {
    let cred = format!("Bearer {}", auth::derive(TOKEN, auth::now_ms() + auth::DERIVED_LIFETIME_MS));
    // discover is inline at every version; other requests only without `initialize`
    let inline = !mcp::protocol_version(version).has_initialize() || method == "server/discover";
    let params = if inline { json!({"_meta": meta(version)}) } else { json!({}) };
    let mut h = vec![("Authorization", cred.as_str()), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream"), ("MCP-Protocol-Version", version)];
    if inline {
        h.push(("Mcp-Method", method));
    }
    let r = env.raw("POST", "/mcp", &h, req(1, method, params).to_string().as_bytes());
    if !mcp::is_supported(version) {
        assert_eq!(r.status, 400, "{}", r.text());
        return r.json()["error"].clone();
    }
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()["result"].clone()
}

#[test]
fn local_lists_equal_the_daemons_answers_at_both_versions() {
    let env = Env::start();
    assert_eq!(mcp::discover_result(Some(MODERN), Some(env.dir.path())), daemon_answer(&env, "server/discover", MODERN));
    for v in [MODERN, "2025-06-18"] {
        assert_eq!(mcp::tools_list_result(Some(v)), daemon_answer(&env, "tools/list", v), "tools/list at {v}");
    }
    // an unsupported _meta version: the relay's local -32022 is the daemon's
    let mut r = Relay::start("codex", env.dir.path());
    for method in ["server/discover", "tools/list"] {
        let e = r.ask(&req(1, method, json!({"_meta": meta("2025-11-25")})));
        assert_eq!((&e["id"], &e["error"]), (&json!(1), &daemon_answer(&env, method, "2025-11-25")), "{method}: {e}");
    }
    r.close();
    // a cold start: no daemon on the port, the lists still come at once
    let home = TestHome::new(true);
    let mut r = Relay::start("codex", home.path());
    let d = r.ask(&req(1, "server/discover", json!({"_meta": meta(MODERN)})));
    assert_eq!(d["result"], mcp::discover_result(Some(MODERN), Some(home.path())));
    let t = r.ask(&req(2, "tools/list", json!({})));
    assert_eq!(t["result"], mcp::tools_list_result(Some(MODERN)), "tools/list after a local discover uses its version");
    assert!(r.t0.elapsed() < Duration::from_secs(5), "{:?}", r.t0.elapsed());
    r.close();
}

#[test]
fn the_local_discover_reads_the_instruction_variant_from_the_settings_file_at_each_answer() {
    let home = TestHome::new(true);
    let mut r = Relay::start("codex", home.path());
    let discover = |r: &mut Relay| r.ask(&req(1, "server/discover", json!({"_meta": meta(MODERN)}))).to_string();
    assert!(discover(&mut r).contains("Before you stop after changing the repository"), "no backend: variant B");
    let port = home.port;
    std::fs::write(home.path().join("settings.json"), json!({"daemon": {"port": port}, "summarizer": {"backends": ["codex"]}}).to_string()).unwrap();
    let text = discover(&mut r);
    assert!(text.contains("The summarizer records handoffs") && !text.contains("Before you stop"), "a listed backend: variant A");
    std::fs::write(home.path().join("settings.json"), "{").unwrap();
    assert!(discover(&mut r).contains("Before you stop after changing the repository"), "an unreadable file: variant B");
    r.close();
}

#[test]
fn a_call_through_the_relay_reaches_the_real_daemon() {
    let env = Env::start();
    for host in ["claude", "codex"] {
        let mut r = Relay::start(host, env.dir.path());
        let a = r.ask(&req(3, "tools/call", json!({"name": "memory_get", "arguments": {"id": 1}, "_meta": meta(MODERN)})));
        // unbound sessions are refused by the tool, not by the transport: the credential and headers were accepted
        assert!(a.get("result").is_some(), "{host}: {a}");
        let i = r.ask(&req(4, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})));
        assert_eq!(i["result"]["protocolVersion"], "2025-06-18", "{i}");
        let l = r.ask(&req(5, "tools/call", json!({"name": "memory_get", "arguments": {"id": 1}})));
        assert!(l.get("result").is_some(), "legacy call after initialize: {l}");
        r.close();
    }
}

#[test]
fn forwarded_messages_carry_the_spec_headers() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("claude", home.path());
    // legacy: initialize negotiates, later requests carry that version and no Mcp-Method
    assert!(r.ask(&req(1, "initialize", json!({"protocolVersion": "2025-06-18"}))).get("result").is_some());
    r.ask(&req(2, "tools/call", json!({"name": "memory_status"})));
    // modern: the request's _meta version, Mcp-Method and Mcp-Name (params.uri for resources/*)
    r.ask(&req(3, "tools/call", json!({"name": "memory_status", "_meta": meta(MODERN)})));
    r.ask(&req(4, "resources/read", json!({"uri": "membaton://x", "_meta": meta(MODERN)})));
    r.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1, "_meta": meta(MODERN)}}));
    r.silent(Duration::from_millis(500));
    let posts = fake.posts();
    assert_eq!(posts.len(), 5, "{posts:?}");
    let h = |i: usize, n: &str| header(&posts[i].1, n).map(String::from);
    for (i, (_, p)) in posts.iter().enumerate() {
        let cred = header(p, "authorization").and_then(|v| v.strip_prefix("Bearer ")).unwrap_or_else(|| panic!("no credential: {p}"));
        assert!(auth::check_derived(TOKEN, cred, auth::now_ms()), "{cred}");
        assert!(!p.contains(TOKEN));
        let walk = h(i, "x-membaton-host-process").unwrap_or_else(|| panic!("Claude's ancestors: {p}"));
        assert!(walk.split(';').all(|pair| pair.split_once('.').is_some_and(|(a, b)| a.parse::<u32>().is_ok() && b.parse::<i64>().is_ok())), "{walk}");
    }
    assert_eq!(h(0, "mcp-protocol-version"), None, "initialize has no negotiated version yet");
    assert_eq!((h(1, "mcp-protocol-version").as_deref(), h(1, "mcp-method")), (Some("2025-06-18"), None));
    assert_eq!((h(2, "mcp-protocol-version").as_deref(), h(2, "mcp-method").as_deref(), h(2, "mcp-name").as_deref()), (Some(MODERN), Some("tools/call"), Some("memory_status")));
    assert_eq!((h(3, "mcp-method").as_deref(), h(3, "mcp-name").as_deref()), (Some("resources/read"), Some("membaton://x")));
    assert_eq!((h(4, "mcp-protocol-version").as_deref(), h(4, "mcp-method")), (Some(MODERN), None), "a notification gets no Mcp-Method");
    assert_eq!(post_body(&posts[2].1)["id"], 3);
    // one proof, then the same keep-alive connection
    assert_eq!(fake.requests().iter().filter(|(_, r)| r.starts_with("GET /health")).count(), 1);
    assert!(posts.iter().all(|(c, _)| *c == posts[0].0));
    r.close();
}

#[test]
fn codex_gets_no_host_process_header_and_discover_sets_the_version() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Sse);
    let mut r = Relay::start("codex", home.path());
    r.ask(&req(1, "server/discover", json!({"_meta": meta(MODERN)})));
    let a = r.ask(&req(2, "tools/call", json!({"name": "memory_status"})));
    assert_eq!(a["result"]["method"], "tools/call", "the event-stream data line: {a}");
    let posts = fake.posts();
    assert_eq!(posts.len(), 1, "discover is answered locally: {posts:?}");
    assert_eq!(header(&posts[0].1, "x-membaton-host-process"), None);
    assert_eq!(header(&posts[0].1, "mcp-protocol-version"), Some(MODERN));
    assert_eq!(header(&posts[0].1, "mcp-method"), Some("tools/call"));
    r.close();
}

#[test]
fn stdout_carries_only_messages_and_a_bad_line_gets_a_parse_error() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("codex", home.path());
    r.line("not json");
    let e = r.next(Duration::from_secs(5));
    assert_eq!((error_code(&e), &e["id"]), (-32700, &Value::Null));
    // invalid UTF-8 is a parse error too
    r.bytes(b"{\"jsonrpc\": \"2.0\", \"id\": 1, \"method\": \"tools/call\", \"params\": {\"name\": \"\xff\"}}\n");
    let e = r.next(Duration::from_secs(5));
    assert_eq!((error_code(&e), &e["id"]), (-32700, &Value::Null), "{e}");
    // JSON that is not an object is an invalid request, never forwarded
    for l in ["[1, 2]", "5", "\"tools/call\"", "null"] {
        r.line(l);
        let e = r.next(Duration::from_secs(5));
        assert_eq!((error_code(&e), &e["id"]), (-32600, &Value::Null), "{l}: {e}");
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(fake.requests().is_empty(), "{:?}", fake.requests());
    r.close();
}

#[test]
fn a_line_over_16_mib_is_an_invalid_request_and_the_next_line_is_read() {
    let home = TestHome::new(true);
    let mut r = Relay::start("codex", home.path());
    let mut big = vec![b'x'; relay::MAX_LINE + 10];
    big.extend_from_slice(b"\n");
    r.bytes(&big);
    let e = r.next(Duration::from_secs(10));
    assert_eq!((error_code(&e), &e["id"]), (-32600, &Value::Null), "{e}");
    let t = r.ask(&req(2, "tools/list", json!({})));
    assert!(t["result"]["tools"].is_array(), "{t}");
    r.close();
}

#[test]
fn the_relay_exits_at_eof_without_waiting_for_requests_in_flight() {
    let home = TestHome::new(true);
    let mut r = Relay::start("codex", home.path());
    // no daemon: this request would poll for 8 s
    r.send(&req(1, "tools/call", json!({"name": "memory_status"})));
    std::thread::sleep(Duration::from_millis(300));
    let took = r.close();
    assert!(took < Duration::from_secs(3), "{took:?}");
}

#[test]
fn a_connection_idle_5_seconds_is_replaced_by_a_new_proven_one() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("codex", home.path());
    assert!(r.ask(&req(1, "tools/call", json!({"name": "memory_status"}))).get("result").is_some());
    std::thread::sleep(Duration::from_millis(5300));
    assert!(r.ask(&req(2, "tools/call", json!({"name": "memory_status"}))).get("result").is_some());
    let q = fake.requests();
    assert_eq!(q.iter().filter(|(_, r)| r.starts_with("GET /health")).count(), 2, "{q:?}");
    let posts = fake.posts();
    assert_ne!(posts[0].0, posts[1].0, "a new connection");
    assert!(q.iter().any(|(c, r)| *c == posts[1].0 && r.starts_with("GET /health")), "the new one proved first");
    r.close();
}

#[test]
fn claude_s_host_process_header_is_the_relay_s_real_ancestor_chain() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("claude", home.path());
    r.ask(&req(1, "tools/call", json!({"name": "memory_status"})));
    // the relay's parent is this test process, then this process's own ancestors: nearest first, at most 8
    let me = i64::from(std::process::id());
    let mut want = vec![proc::Ancestor { pid: me, ctime: proc::creation_time(me).unwrap(), image: String::new() }];
    want.extend(proc::ancestors(proc::MAX_WALK - 1));
    let posts = fake.posts();
    assert_eq!(header(&posts[0].1, "x-membaton-host-process"), Some(proc::host_process_header(&want).as_str()));
    r.close();
}

#[test]
fn no_daemon_is_minus_32001_after_8_seconds_and_a_notification_is_dropped() {
    let home = TestHome::new(true);
    let mut r = Relay::start("codex", home.path());
    let t0 = Instant::now();
    r.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    r.send(&req(1, "tools/call", json!({"name": "memory_status"})));
    let e = r.next(Duration::from_secs(15));
    assert_eq!(error_code(&e), relay::NO_DAEMON, "{e}");
    assert!(e["error"]["message"].as_str().unwrap().contains("membaton doctor"));
    let took = t0.elapsed();
    assert!(took >= Duration::from_secs(8) && took < Duration::from_secs(11), "{took:?}");
    r.silent(Duration::from_millis(300));
    let log = home.log();
    assert!(log.lines().any(|l| l.contains(" codex mcp-relay notification dropped: notifications/initialized")), "{log}");
    r.close();
}

#[test]
fn an_impostor_gets_no_credential() {
    let home = TestHome::new(true);
    let l = Listener::start_on(home.port, Mode::WrongProof);
    let mut r = Relay::start("claude", home.path());
    let t0 = Instant::now();
    let e = r.ask(&req(1, "tools/call", json!({"name": "memory_status"})));
    assert_eq!(error_code(&e), relay::NOT_PROVEN, "{e}");
    assert!(e["error"]["message"].as_str().unwrap().contains(&format!("port {}", home.port)));
    assert!(t0.elapsed() < Duration::from_secs(5));
    l.assert_no_token_sent();
    assert!(l.requests().iter().all(|q| q.starts_with("GET /health")), "nothing forwarded");
    r.close();
}

#[test]
fn another_api_is_minus_32003() {
    let home = TestHome::new(true);
    let _l = Listener::start_on(home.port, Mode::Knows { api: daemon::API + 1 });
    let mut r = Relay::start("codex", home.path());
    let e = r.ask(&req(1, "tools/call", json!({"name": "memory_status"})));
    assert_eq!(error_code(&e), relay::OTHER_API, "{e}");
    r.close();
}

#[test]
fn no_port_is_minus_32004() {
    let t = common::TempDir::new("relay-noport");
    let mut r = Relay::start("codex", t.path());
    let e = r.ask(&req(1, "tools/call", json!({"name": "memory_status"})));
    assert_eq!(error_code(&e), relay::NO_HOME, "{e}");
    assert!(e["error"]["message"].as_str().unwrap().contains("membaton setup"));
    r.close();
}

#[test]
fn a_connection_the_daemon_closed_is_replaced_by_a_new_proven_one() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::CloseAfter);
    let mut r = Relay::start("codex", home.path());
    for id in 1..=2 {
        let a = r.ask(&req(id, "tools/call", json!({"name": "memory_status"})));
        assert!(a.get("result").is_some(), "{a}");
        // the next request after the daemon's close, however late a loaded test machine runs it
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while fake.requests().iter().filter(|(_, q)| q == "CLOSED").count() < id as usize {
            assert!(std::time::Instant::now() < until, "the fake did not close");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let q = fake.requests();
    assert_eq!(q.iter().filter(|(_, r)| r.starts_with("GET /health")).count(), 2, "{q:?}");
    let posts = fake.posts();
    assert_ne!(posts[0].0, posts[1].0);
    for (c, _) in &posts {
        assert_eq!(q.iter().find(|(n, _)| n == c).unwrap().1.split(' ').next(), Some("GET"), "each connection proved first");
    }
    r.close();
}

#[test]
fn a_failure_after_sending_is_minus_32005_and_never_resent() {
    for (post, needle) in [(Post::Drop, "the request failed"), (Post::Status500, "HTTP 500")] {
        let home = TestHome::new(true);
        let fake = Fake::start(home.port, daemon::VERSION, post);
        let mut r = Relay::start("codex", home.path());
        let e = r.ask(&req(1, "tools/call", json!({"name": "memory_status"})));
        assert_eq!(error_code(&e), relay::AFTER_SEND, "{e}");
        let m = e["error"]["message"].as_str().unwrap();
        assert!(m.contains(needle) && m.contains("try again"), "{m}");
        if post == Post::Status500 {
            assert!(m.contains(&"x".repeat(200)) && !m.contains(&"x".repeat(201)), "200 characters of the body: {m}");
        }
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(fake.posts().len(), 1, "not resent");
        m2c::assert_last_log(&home.log(), "codex", "mcp-relay", "tools/call");
        r.close();
    }
}

#[test]
fn calls_run_concurrently() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Slow);
    let mut r = Relay::start("codex", home.path());
    let t0 = Instant::now();
    for id in 1..=5 {
        r.send(&req(id, "tools/call", json!({"name": "memory_status"})));
    }
    let mut ids: Vec<i64> = (0..5).map(|_| r.next(Duration::from_secs(10))["id"].as_i64().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, [1, 2, 3, 4, 5]);
    assert!(t0.elapsed() < Duration::from_secs(4), "{:?}", t0.elapsed());
    assert_eq!(fake.posts().len(), 5);
    r.close();
}

/// 0013 spec section 4: on the local path an unsupported _meta version gets -32022 unsent, and is not kept.
#[test]
fn the_local_path_refuses_an_unsupported_version_without_sending_it() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("codex", home.path());
    r.ask(&req(1, "server/discover", json!({"_meta": meta(MODERN)})));
    let e = r.ask(&req(2, "tools/call", json!({"name": "memory_status", "_meta": meta("2025-11-25")})));
    assert_eq!((&e["id"], &e["error"]), (&json!(2), &mcp::unsupported_error("2025-11-25")), "{e}");
    let e = r.ask(&req(3, "server/discover", json!({"_meta": meta("2025-11-25")})));
    assert_eq!(error_code(&e), -32022, "{e}");
    let t = r.ask(&req(4, "tools/list", json!({})));
    assert_eq!(t["result"], mcp::tools_list_result(Some(MODERN)), "the earlier supported version stays");
    assert_eq!(fake.requests().iter().filter(|(_, q)| q.starts_with("GET /health")).count(), 1, "the call's connection was proven");
    assert!(fake.posts().is_empty(), "{:?}", fake.posts());
    // a notification at an unsupported version gets no answer and leaves the version alone
    r.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1, "_meta": meta("2025-11-25")}}));
    r.silent(Duration::from_millis(500));
    let t = r.ask(&req(5, "tools/list", json!({})));
    assert_eq!(t["result"], mcp::tools_list_result(Some(MODERN)));
    r.close();
}

/// 0013 spec section 4: on the forwarding path a daemon of another version decides; its answers reach the host as
/// they are and a forwarded initialize sets the version of later requests.
#[test]
fn the_forwarding_path_applies_no_list_of_its_own() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, "0.0.0-other", Post::Json);
    let mut r = Relay::start("codex", home.path());
    r.ask(&req(1, "tools/call", json!({"name": "memory_status"})));
    let old = "2025-11-25";
    let i = r.ask(&req(2, "initialize", json!({"protocolVersion": old, "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})));
    assert_eq!(i, json!({"jsonrpc": "2.0", "id": 2, "result": {"protocolVersion": old}}));
    r.ask(&req(3, "tools/call", json!({"name": "memory_status"})));
    for (id, method) in [(4, "server/discover"), (5, "tools/list"), (6, "tools/call")] {
        let a = r.ask(&req(id, method, json!({"name": "memory_status", "_meta": meta(old)})));
        assert_eq!(a, json!({"jsonrpc": "2.0", "id": id, "result": {"method": method}}));
    }
    let posts = fake.posts();
    let methods: Vec<Value> = posts.iter().map(|(_, p)| post_body(p)["method"].clone()).collect();
    assert_eq!(methods, ["tools/call", "initialize", "tools/call", "server/discover", "tools/list", "tools/call"]);
    for (_, p) in &posts[2..] {
        assert_eq!(header(p, "mcp-protocol-version"), Some(old), "{p}");
    }
    r.close();
    // its 400 with a JSON-RPC error passes through under the host's id (spec 10.4)
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, "0.0.0-other", Post::Reject(GUARD_400));
    let mut r = Relay::start("codex", home.path());
    r.ask(&req(1, "tools/call", json!({"name": "memory_status"})));
    let e = r.ask(&req(2, "server/discover", json!({"_meta": meta(old)})));
    assert_eq!(e, json!({"jsonrpc": "2.0", "id": 2, "error": guard_error()}), "{e}");
    r.ask(&req(3, "tools/call", json!({"name": "memory_status"})));
    let posts = fake.posts();
    assert_eq!(posts.len(), 3);
    assert_eq!(header(&posts[2].1, "mcp-protocol-version"), None, "the refused discover kept no version");
    r.close();
}

/// Review finding 1: a version a discover left behind never goes into a later initialize's header, which rmcp would
/// refuse as a mismatch with its body; the daemon negotiates from the body, on both paths.
#[test]
fn an_initialize_after_a_discover_negotiates_from_its_body() {
    // the local path, against the real daemon
    let env = Env::start();
    let mut r = Relay::start("codex", env.dir.path());
    r.ask(&req(1, "server/discover", json!({"_meta": meta(MODERN)})));
    let i = r.ask(&req(2, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})));
    assert_eq!(i["result"]["protocolVersion"], "2025-06-18", "{i}");
    let c = r.ask(&req(3, "tools/call", json!({"name": "memory_get", "arguments": {"id": 1}})));
    assert!(c.get("result").is_some(), "{c}");
    r.close();
    // the forwarding path
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, "0.0.0-other", Post::Json);
    let mut r = Relay::start("codex", home.path());
    r.ask(&req(1, "tools/call", json!({"name": "memory_status"})));
    r.ask(&req(2, "server/discover", json!({"_meta": meta(MODERN)})));
    let i = r.ask(&req(3, "initialize", json!({"protocolVersion": "2025-06-18"})));
    assert_eq!(i["result"]["protocolVersion"], "2025-06-18", "{i}");
    r.ask(&req(4, "tools/call", json!({"name": "memory_status"})));
    let posts = fake.posts();
    assert_eq!(header(&posts[2].1, "mcp-protocol-version"), None, "initialize: {}", posts[2].1);
    assert_eq!(header(&posts[3].1, "mcp-protocol-version"), Some("2025-06-18"));
    r.close();
}

/// Review finding 2: on the forwarding path a discover the daemon answers with a result sets the version of later
/// requests; one it answers with a JSON-RPC error leaves it as it was.
#[test]
fn a_forwarded_discover_keeps_its_version_only_with_a_result() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, "0.0.0-other", Post::Json);
    let mut r = Relay::start("codex", home.path());
    r.ask(&req(1, "tools/call", json!({"name": "memory_status"})));
    r.ask(&req(2, "initialize", json!({"protocolVersion": "2025-06-18"})));
    assert!(r.ask(&req(3, "server/discover", json!({"_meta": meta(MODERN)}))).get("result").is_some());
    r.ask(&req(4, "tools/call", json!({"name": "memory_status"})));
    let e = r.ask(&req(5, "server/discover", json!({"_meta": meta(UNSERVED)})));
    assert_eq!(e, json!({"jsonrpc": "2.0", "id": 5, "error": mcp::unsupported_error(UNSERVED)}), "the daemon's error as it is");
    r.ask(&req(6, "tools/call", json!({"name": "memory_status"})));
    let posts = fake.posts();
    let version = |i: usize| header(&posts[i].1, "mcp-protocol-version");
    assert_eq!((version(3), version(5)), (Some(MODERN), Some(MODERN)), "after the result, and still after the error");
    r.close();
}

#[test]
fn another_daemon_version_gets_the_lists_forwarded() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, "0.0.0-other", Post::Json);
    let mut r = Relay::start("codex", home.path());
    let local = r.ask(&req(1, "tools/list", json!({})));
    assert!(local["result"]["tools"].is_array(), "before any proof: local {local}");
    r.ask(&req(2, "tools/call", json!({"name": "memory_status"})));
    let fwd = r.ask(&req(3, "tools/list", json!({})));
    assert_eq!(fwd["result"]["method"], "tools/list", "{fwd}");
    let d = r.ask(&req(4, "server/discover", json!({"_meta": meta(MODERN)})));
    assert_eq!(d["result"]["method"], "server/discover", "{d}");
    assert_eq!(fake.posts().len(), 3);
    r.close();
}

#[test]
fn mcp_headers_is_a_stub_printing_bearer_invalid() {
    let home = TestHome::new(false);
    for args in [&["mcp-headers"][..], &["mcp-headers", "--host", "claude", "--port", "env"], &["mcp-headers", "--host", "codex", "--port", "1"]] {
        let mut c = m2c::membaton(home.path());
        c.args(args);
        let o = m2c::run_short(c);
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), r#"{"Authorization": "Bearer invalid"}"#), "{args:?}: {}", o.stderr);
    }
}

// ---- 0013 spec section 10 ----

/// A guard-like 400 body from a daemon that serves another list.
const GUARD_400: &str = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"requested":"2025-11-25","supported":["2099-01-01"]}}}"#;

fn guard_error() -> Value {
    serde_json::from_str::<Value>(GUARD_400).unwrap()["error"].clone()
}

fn has_hints(v: &Value) -> bool {
    v.get("ttlMs").is_some() || v.get("cacheScope").is_some()
}

/// 10.2: for every version in `mcp::supported()`, the relay's local lists equal the daemon's, `tools/list` carries cache
/// hints exactly without `initialize` (`server/discover` always), and a tools/call through the relay reaches the real daemon bound at that version.
#[test]
fn conformance_every_supported_version_through_the_relay() {
    let env = Env::start();
    let proj = common::TempDir::new("conf");
    std::fs::write(proj.path().join(".membaton"), "").unwrap();
    env.hook_ok("session-start", &hreq("codex", "session-start", "cx", proj.path()));
    let mut r = Relay::start("codex", env.dir.path());
    assert!(!mcp::supported().is_empty());
    for pv in mcp::supported() {
        let v = pv.as_str();
        let d = r.ask(&req(1, "server/discover", json!({"_meta": meta(v)})));
        assert_eq!(d["result"], daemon_answer(&env, "server/discover", v), "discover at {v}");
        let l = r.ask(&req(2, "tools/list", json!({"_meta": meta(v)})));
        assert_eq!(l["result"], daemon_answer(&env, "tools/list", v), "tools/list at {v}");
        // tools/list carries cache hints exactly without initialize; discover always (rmcp's required fields)
        assert_eq!((has_hints(&d["result"]), has_hints(&l["result"])), (true, !pv.has_initialize()), "cache hints at {v}: {d} {l}");
        let mut m = meta(v);
        m["sessionId"] = json!("cx");
        let c = r.ask(&req(3, "tools/call", json!({"name": "memory_recall", "arguments": {}, "_meta": m})));
        assert_eq!(c["result"]["isError"], json!(false), "bound at {v}: {c}");
        let era: String = env.db().query_row("SELECT v FROM meta WHERE k='mcp_era_codex'", [], |row| row.get(0)).unwrap();
        assert!(era.starts_with(&format!("{v} ")), "the header was {v}: {era}");
    }
    r.close();
}

/// 10.2: `Mcp-Method` and `Mcp-Name` go with a forwarded request exactly from `STANDARD_HEADERS` on.
#[test]
fn standard_headers_go_exactly_from_their_version_on() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("codex", home.path());
    for pv in mcp::supported() {
        r.ask(&req(1, "tools/call", json!({"name": "memory_status", "_meta": meta(pv.as_str())})));
    }
    let posts = fake.posts();
    assert_eq!(posts.len(), mcp::supported().len());
    for (pv, (_, p)) in mcp::supported().iter().zip(&posts) {
        let standard = pv.as_str() >= ProtocolVersion::STANDARD_HEADERS.as_str();
        assert_eq!(header(p, "mcp-protocol-version"), Some(pv.as_str()));
        assert_eq!((header(p, "mcp-method"), header(p, "mcp-name")), if standard { (Some("tools/call"), Some("memory_status")) } else { (None, None) }, "{p}");
    }
    r.close();
}

/// 10.2 tripwire: the list holds rmcp's LATEST, every known version without `initialize` and exactly one with it,
/// 2025-06-18; every other known version is refused by the relay's local path and the guard. A failure means: read
/// rmcp's notes, review the relay and change the spec first; never relax this test.
#[test]
fn tripwire_the_supported_list_follows_rmcp() {
    let list = mcp::supported();
    assert!(list.contains(&ProtocolVersion::LATEST));
    for v in ProtocolVersion::KNOWN_VERSIONS.iter().filter(|v| !v.has_initialize()) {
        assert!(list.contains(v), "{v}");
    }
    let legacy: Vec<&ProtocolVersion> = list.iter().filter(|v| v.has_initialize()).collect();
    assert_eq!(legacy, [&ProtocolVersion::V_2025_06_18]);
    let env = Env::start();
    let mut r = Relay::start("codex", env.dir.path());
    let cred = format!("Bearer {}", auth::derive(TOKEN, auth::now_ms() + auth::DERIVED_LIFETIME_MS));
    for v in ProtocolVersion::KNOWN_VERSIONS.iter().filter(|v| !list.contains(v)).map(|v| v.as_str()) {
        let e = r.ask(&req(1, "server/discover", json!({"_meta": meta(v)})));
        assert_eq!(error_code(&e), -32022, "relay at {v}: {e}");
        let h = [("Authorization", cred.as_str()), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream"), ("MCP-Protocol-Version", v)];
        let g = env.raw("POST", "/mcp", &h, req(2, "tools/list", json!({})).to_string().as_bytes());
        assert_eq!((g.status, g.json()["error"]["code"].as_i64()), (400, Some(-32022)), "guard at {v}");
    }
    r.close();
}

fn refused_lines(log: &str) -> Vec<String> {
    log.lines().filter(|l| l.contains(" mcp-refused ")).map(|l| l.split_once(' ').unwrap().1.to_string()).collect()
}

/// 10.3: a local refusal leaves one `mcp-refused` line with the relay's host and a validated cause.
#[test]
fn a_local_refusal_leaves_one_mcp_refused_line() {
    let home = TestHome::new(true);
    let mut r = Relay::start("claude", home.path());
    assert_eq!(error_code(&r.ask(&req(1, "server/discover", json!({"_meta": meta("2025-11-25")})))), -32022);
    assert_eq!(error_code(&r.ask(&req(2, "tools/list", json!({"_meta": meta("v<1>")})))), -32022);
    r.close();
    assert_eq!(refused_lines(&home.log()), ["claude mcp-refused 2025-11-25", "claude mcp-refused not-a-date"]);
}

/// 10.3: a guard refusal leaves one `mcp-refused` line, Claude Code with `X-MemBaton-Host-Process`, else Codex.
#[test]
fn a_guard_refusal_leaves_one_mcp_refused_line() {
    let env = Env::start();
    let cred = format!("Bearer {}", auth::derive(TOKEN, auth::now_ms() + auth::DERIVED_LIFETIME_MS));
    let base = [("Authorization", cred.as_str()), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")];
    let body = req(1, "tools/list", json!({})).to_string();
    let mut h = base.to_vec();
    h.extend([("MCP-Protocol-Version", "2025-11-25"), ("X-MemBaton-Host-Process", "1.2")]);
    assert_eq!(env.raw("POST", "/mcp", &h, body.as_bytes()).status, 400);
    let mut h = base.to_vec();
    h.push(("MCP-Protocol-Version", "2025-11-25x"));
    assert_eq!(env.raw("POST", "/mcp", &h, body.as_bytes()).status, 400);
    let log = std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap();
    assert_eq!(refused_lines(&log), ["claude mcp-refused 2025-11-25", "codex mcp-refused not-a-date"]);
}

/// 10.4: a non-2xx answer passes through only as one JSON-RPC error response, under the host's id and unlogged; a
/// notification gets nothing; other bodies still give -32005.
#[test]
fn a_forwarded_json_rpc_error_passes_through_under_the_hosts_id() {
    let with_id = r#"{"jsonrpc":"2.0","id":99,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"requested":"2025-11-25","supported":["2099-01-01"]}}}"#;
    for body in [GUARD_400, with_id] {
        let home = TestHome::new(true);
        let fake = Fake::start(home.port, "0.0.0-other", Post::Reject(body));
        let mut r = Relay::start("codex", home.path());
        let e = r.ask(&req(7, "tools/call", json!({"name": "memory_status"})));
        assert_eq!(e, json!({"jsonrpc": "2.0", "id": 7, "error": guard_error()}), "{body}");
        r.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}}));
        r.silent(Duration::from_millis(500));
        assert_eq!(fake.posts().len(), 2, "the notification reached the fake and got its 400");
        r.close();
        assert!(!home.log().contains(" mcp-relay "), "not a relay failure: {}", home.log());
    }
    for body in [
        "not json",
        r#"{"error":"x"}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{},"error":{"code":-32022,"message":"m"}}"#,
        r#"{"jsonrpc":"2.0","method":"x","error":{"code":-32022,"message":"m"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":"-32022","message":"m"}}"#,
    ] {
        let home = TestHome::new(true);
        let _fake = Fake::start(home.port, "0.0.0-other", Post::Reject(body));
        let mut r = Relay::start("codex", home.path());
        let e = r.ask(&req(7, "tools/call", json!({"name": "memory_status"})));
        assert_eq!(error_code(&e), relay::AFTER_SEND, "{body}: {e}");
        assert!(e["error"]["message"].as_str().unwrap().contains("HTTP 400"), "{e}");
        r.close();
    }
}
