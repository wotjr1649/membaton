//! The stdio MCP relay (0003 spec section 4, plan D5e): local lists, forwarded headers, proofs, errors.
use crate::common;

use common::harness::{Env, TOKEN, hreq};
use common::m2c::{self, Listener, Mode, TestHome};
use membaton::{auth, daemon, mcp, proc, relay};
use rmcp::model::ProtocolVersion;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ExitStatus, Stdio};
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
    /// What the host reads of standard output next; `Reading::All` from the start unless held.
    reads: mpsc::Sender<Reading>,
    bytes_read: mpsc::Receiver<u8>,
    /// Standard error kept open and never read, when asked.
    _stderr: Option<ChildStderr>,
}

/// How a held relay's host reads its standard output.
enum Reading {
    /// One byte, reported on `bytes_read`.
    Byte,
    /// The rest of one line, delivered as a line.
    Line,
    /// Every line from now on.
    All,
}

impl Relay {
    fn start(host: &str, home: &Path) -> Relay {
        let r = Relay::spawn(host, home, false);
        r.reads.send(Reading::All).unwrap();
        r
    }

    /// A relay whose host never reads its standard error.
    fn start_stderr_unread(host: &str, home: &Path) -> Relay {
        let r = Relay::spawn(host, home, true);
        r.reads.send(Reading::All).unwrap();
        r
    }

    /// A relay whose host reads its standard output only when told (`writing`, `line_held`, `resume`), so its writer
    /// blocks in an answer larger than the pipe.
    fn start_held(host: &str, home: &Path) -> Relay {
        Relay::spawn(host, home, false)
    }

    fn spawn(host: &str, home: &Path, stderr_unread: bool) -> Relay {
        Relay::spawn_under(None, host, home, stderr_unread)
    }

    /// `under`: a `cmd.exe`, or a copy of it, that stands between this test and the relay.
    fn spawn_under(under: Option<&Path>, host: &str, home: &Path, stderr_unread: bool) -> Relay {
        let mut c = m2c::membaton(home);
        if let Some(under) = under {
            let mut w = std::process::Command::new(under);
            w.args(["/d", "/c"]).arg(c.get_program());
            for (k, v) in c.get_envs() {
                match v {
                    Some(v) => w.env(k, v),
                    None => w.env_remove(k),
                };
            }
            c = w;
        }
        c.env_remove(daemon::TEST_HOME_VAR).args(["mcp-relay", "--host", host, "--home"]).arg(home);
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(if stderr_unread { Stdio::piped() } else { Stdio::null() }).spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let _stderr = child.stderr.take();
        let (tx, out) = mpsc::channel();
        let (byte_tx, bytes_read) = mpsc::channel();
        let (reads, orders) = mpsc::channel::<Reading>();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            let mut line = Vec::new();
            let one = |r: &mut BufReader<_>, line: &mut Vec<u8>| -> bool {
                match r.read_until(b'\n', line) {
                    Ok(0) if line.is_empty() => return false,
                    Err(_) => return false,
                    _ => {}
                }
                let ok = tx.send(String::from_utf8_lossy(line.trim_ascii_end()).into_owned()).is_ok();
                line.clear();
                ok
            };
            for order in orders {
                match order {
                    Reading::Byte => {
                        let mut b = [0u8];
                        if r.read_exact(&mut b).is_err() || byte_tx.send(b[0]).is_err() {
                            return;
                        }
                        line.push(b[0]);
                    }
                    Reading::Line => {
                        if !one(&mut r, &mut line) {
                            return;
                        }
                    }
                    Reading::All => while one(&mut r, &mut line) {},
                }
            }
        });
        Relay { stdin: child.stdin.take(), child, out, t0: Instant::now(), reads, bytes_read, _stderr }
    }

    /// A held relay has begun writing the big answer to `id`: the host read its start, up to its padding, and its
    /// writer stays blocked in the rest. Anything else (an error answer, which blocks nothing) fails the setup.
    fn writing(&self, id: i64) {
        let mut start = Vec::new();
        while !start.ends_with(b"\"pad\":\"x") {
            self.reads.send(Reading::Byte).unwrap();
            let b = self.bytes_read.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("setup failed: the answer to {id} stopped: {}", String::from_utf8_lossy(&start)));
            start.push(b);
            assert!(b != b'\n' && start.len() < 4096, "setup failed: not the big answer to {id}: {}", String::from_utf8_lossy(&start));
        }
        let start = String::from_utf8_lossy(&start);
        assert!(start.contains(&format!("\"id\":{id},")) && start.contains("\"result\":"), "setup failed: not the big answer to {id}: {start}");
    }

    /// The host of a held relay reads the rest of one answer, so that write ends.
    fn line_held(&self) -> Value {
        self.reads.send(Reading::Line).unwrap();
        self.next(Duration::from_secs(20))
    }

    /// The host reads the held relay's output again.
    fn resume(&mut self) {
        self.reads.send(Reading::All).unwrap();
    }

    fn alive(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// The relay must end on its own within 20 s.
    fn ended(&mut self) -> ExitStatus {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                return s;
            }
            assert!(Instant::now() < until, "the relay did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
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

    /// A setup step: a request the test needs answered with a result; anything else (a relay error on a starved
    /// machine, say) fails as a setup failure, not as the property under test.
    fn ok(&mut self, v: &Value) -> Value {
        let a = self.ask(v);
        assert!(a["id"] == v["id"] && a.get("result").is_some(), "setup failed: {a}");
        a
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
    /// Holds every POST (notifications too) until `release`; a connection the relay closes meanwhile is recorded as
    /// "EOF" and gets nothing.
    Hold,
}

struct Fake {
    seen: Arc<Mutex<Vec<(usize, String)>>>,
    stop: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
}

impl Fake {
    fn start(port: u16, version: &'static str, post: Post) -> Fake {
        Fake::start_with(port, version, post, false)
    }

    /// `one`: once a connection has carried a POST, no other is accepted; later ones wait unanswered in the backlog.
    /// (Connections before it may have been proven and dropped by a relay that ran out of its wait.)
    fn start_with(port: u16, version: &'static str, post: Post, one: bool) -> Fake {
        let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
        l.set_nonblocking(true).unwrap();
        let (seen, stop, release) = (Arc::new(Mutex::new(Vec::<(usize, String)>::new())), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (s2, st2, r2) = (seen.clone(), stop.clone(), release.clone());
        std::thread::spawn(move || {
            let mut n = 0;
            while !st2.load(Ordering::SeqCst) {
                let posted = || s2.lock().unwrap().iter().any(|(_, r)| r.starts_with("POST "));
                let accepted = if one && posted() { None } else { l.accept().ok() };
                let Some((s, _)) = accepted else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                n += 1;
                let (s2, r2) = (s2.clone(), r2.clone());
                std::thread::spawn(move || serve(s, n, version, post, &s2, &r2));
            }
        });
        Fake { seen, stop, release }
    }

    /// Held POSTs are answered.
    fn release(&self) {
        self.release.store(true, Ordering::SeqCst);
    }

    /// Later POSTs are held again.
    fn hold(&self) {
        self.release.store(false, Ordering::SeqCst);
    }

    /// The requests once `done` holds for them, within 20 s.
    fn wait(&self, what: &str, done: impl Fn(&[(usize, String)]) -> bool) -> Vec<(usize, String)> {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let q = self.requests();
            if done(&q) {
                return q;
            }
            assert!(Instant::now() < until, "{what}: {q:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_posts(&self, n: usize) {
        self.wait(&format!("{n} POSTs"), |q| q.iter().filter(|(_, r)| r.starts_with("POST /mcp ")).count() >= n);
    }

    /// The connection that carried the POST of request `id`, once it arrived.
    fn conn_of(&self, id: i64) -> usize {
        let q = self.wait(&format!("the POST of {id}"), |q| q.iter().any(|(_, r)| r.starts_with("POST /mcp ") && post_body(r)["id"] == id));
        q.iter().find(|(_, r)| r.starts_with("POST /mcp ") && post_body(r)["id"] == id).unwrap().0
    }

    /// The connections the relay closed (or left), in order.
    fn closed(&self) -> Vec<usize> {
        self.requests().into_iter().filter(|(_, r)| r == "EOF").map(|(c, _)| c).collect()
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
        self.release.store(true, Ordering::SeqCst);
    }
}

/// Holds a POST until `release`; false when the relay closed the connection meanwhile.
fn held(s: &TcpStream, release: &AtomicBool) -> bool {
    while !release.load(Ordering::SeqCst) {
        s.set_nonblocking(true).unwrap();
        let r = s.peek(&mut [0u8; 1]);
        s.set_nonblocking(false).unwrap();
        match r {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
            _ => return false,
        }
    }
    true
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

fn serve(s: TcpStream, n: usize, version: &str, post: Post, seen: &Mutex<Vec<(usize, String)>>, release: &AtomicBool) {
    s.set_nonblocking(false).unwrap();
    let mut w = s.try_clone().unwrap();
    let mut r = BufReader::new(s);
    while let Some(req) = read_one(&mut r) {
        seen.lock().unwrap().push((n, req.clone()));
        if post == Post::Hold && req.starts_with("POST ") && !held(r.get_ref(), release) {
            break;
        }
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
        // replies that carry no answer for the request's own id
        let notice = json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {}});
        let unanswered = match body["params"]["name"].as_str() {
            Some("empty") => Some((200, "application/json", "[]".to_string())),
            Some("sse-none") => Some((200, "text/event-stream", format!("data: not json\n\nevent: message\ndata: {notice}\n\n"))),
            Some("other-id") => Some((200, "application/json", json!([{"jsonrpc": "2.0", "id": 999, "result": {}}, notice]).to_string())),
            Some("accepted") => Some((202, "application/json", String::new())),
            Some("scalar") => Some((200, "application/json", "7".to_string())),
            _ => None,
        };
        if let Some((status, ctype, b)) = unanswered {
            reply(&mut w, status, ctype, &b);
            continue;
        }
        let result = if body["method"] == "initialize" {
            json!({"protocolVersion": asked.unwrap_or("2025-06-18")})
        } else if body["params"]["name"] == "big" {
            // larger than any pipe buffer: the relay's write of it blocks until its host reads
            json!({"method": body["method"], "pad": "x".repeat(BIG)})
        } else {
            json!({"method": body["method"]})
        };
        if body["params"]["name"] == "fail" {
            reply(&mut w, 500, "text/plain", "fail");
            continue;
        }
        let answer = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
        match post {
            Post::Json | Post::Hold => reply(&mut w, 200, "application/json", &answer),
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
        }
    }
    seen.lock().unwrap().push((n, "EOF".into()));
}

/// The one `_meta` version the fake answers with a JSON-RPC error.
const UNSERVED: &str = "2099-01-01";

/// The padding of a `big` answer.
const BIG: usize = 1 << 20;

fn post_body(r: &str) -> Value {
    serde_json::from_str(r.split("\r\n\r\n").nth(1).unwrap()).unwrap()
}

/// Each POST came on a connection proven first. Not an exact count: a starved relay may prove more connections
/// than it uses, dropping those whose proof came too late.
fn assert_proven_first(q: &[(usize, String)]) {
    for (i, (c, x)) in q.iter().enumerate().filter(|(_, (_, x))| x.starts_with("POST /mcp ")) {
        assert!(q[..i].iter().any(|(d, y)| d == c && y.starts_with("GET /health")), "a POST without a proof first: {x}\n{q:?}");
    }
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
    assert!(discover(&mut r).contains("Before stopping after edits, call handoff_edit"), "no backend: variant B");
    let port = home.port;
    std::fs::write(home.path().join("settings.json"), json!({"daemon": {"port": port}, "summarizer": {"backends": ["codex"]}}).to_string()).unwrap();
    let text = discover(&mut r);
    assert!(text.contains("Handoff is automatic") && text.contains("under agreed (handoff_edit)") && !text.contains("Before stopping"), "a listed backend: variant A");
    std::fs::write(home.path().join("settings.json"), "{").unwrap();
    assert!(discover(&mut r).contains("Before stopping after edits"), "an unreadable file: variant B");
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
    r.ok(&req(1, "initialize", json!({"protocolVersion": "2025-06-18"})));
    r.ok(&req(2, "tools/call", json!({"name": "memory_status"})));
    // modern: the request's _meta version, Mcp-Method and Mcp-Name (params.uri for resources/*)
    r.ok(&req(3, "tools/call", json!({"name": "memory_status", "_meta": meta(MODERN)})));
    r.ok(&req(4, "resources/read", json!({"uri": "membaton://x", "_meta": meta(MODERN)})));
    r.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1, "_meta": meta(MODERN)}}));
    fake.wait_posts(5);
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
    // a proof, then the same keep-alive connection
    assert_proven_first(&fake.requests());
    assert!(posts.iter().all(|(c, _)| *c == posts[0].0));
    r.close();
}

#[test]
fn codex_gets_no_host_process_header_and_discover_sets_the_version() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Sse);
    let mut r = Relay::start("codex", home.path());
    r.ok(&req(1, "server/discover", json!({"_meta": meta(MODERN)})));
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
    r.ok(&req(1, "tools/call", json!({"name": "memory_status"})));
    std::thread::sleep(Duration::from_millis(5300));
    r.ok(&req(2, "tools/call", json!({"name": "memory_status"})));
    let posts = fake.posts();
    assert_ne!(posts[0].0, posts[1].0, "a new connection");
    assert_proven_first(&fake.requests());
    r.close();
}

#[test]
fn claude_s_host_process_header_is_the_relay_s_host_process() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("claude", home.path());
    r.ok(&req(1, "tools/call", json!({"name": "memory_status"})));
    // the relay names one process, its nearest ancestor that is no hook shell: this test process, the relay's parent (0046 spec 4)
    let me = i64::from(std::process::id());
    let want = [proc::Ancestor { pid: me, ctime: proc::creation_time(me).unwrap(), image: String::new() }];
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
    // closing hands the logger's lines over first
    r.close();
    let log = home.log();
    assert!(log.lines().any(|l| l.contains(" codex mcp-relay notification dropped: notifications/initialized")), "{log}");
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
    let posts = fake.posts();
    assert_ne!(posts[0].0, posts[1].0);
    assert_proven_first(&fake.requests());
    r.close();
}

/// Every request ends: a reply with no result or error for its id gets -32005 for that id, sent once; a later request is
/// answered, and a notification or a cancelled request still gets nothing.
#[test]
fn a_request_whose_reply_carries_no_answer_for_its_id_is_minus_32005() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("codex", home.path());
    let cases = ["empty", "sse-none", "other-id", "accepted", "scalar"];
    for (id, name) in (1..).zip(cases) {
        let e = r.ask(&call(id, name));
        assert_eq!((e["id"].as_i64(), error_code(&e)), (Some(id), relay::AFTER_SEND), "{name}: {e}");
        assert!(e["error"]["message"].as_str().unwrap().contains("no answer for this request"), "{name}: {e}");
    }
    let n = cases.len() as i64;
    assert_eq!(r.ask(&call(n + 1, "memory_status"))["result"]["method"], "tools/call", "a later request is answered");
    r.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    fake.wait_posts(cases.len() + 2);
    r.silent(Duration::from_millis(500));
    let ids: Vec<Value> = fake.posts().iter().map(|(_, p)| post_body(p)["id"].clone()).collect();
    assert_eq!(ids, (1..=n + 1).map(Value::from).chain([Value::Null]).collect::<Vec<_>>(), "one POST per message, none resent");
    r.close();

    // cancelled while its POST is held: the empty reply is discarded silently
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Hold);
    let mut r = Relay::start("codex", home.path());
    r.send(&call(1, "empty"));
    fake.wait_posts(1);
    r.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}}));
    // read in order: once this local answer comes, the cancellation was handled, before the fake answers
    assert!(r.ask(&req(3, "tools/list", json!({})))["result"]["tools"].is_array());
    fake.release();
    r.silent(Duration::from_millis(1000));
    r.ok(&call(2, "memory_status"));
    assert_eq!(fake.posts().len(), 2, "the cancellation was not forwarded, nothing resent");
    r.close();
}

#[test]
fn a_failure_after_sending_is_minus_32005_and_never_resent() {
    for (post, needle) in [(Post::Drop, "the request failed"), (Post::Status500, "HTTP 500")] {
        let home = TestHome::new(true);
        let fake = Fake::start(home.port, daemon::VERSION, post);
        let mut r = Relay::start("codex", home.path());
        let e = r.ask(&req(1, "tools/call", json!({"name": "memory_status"})));
        assert!(!fake.posts().is_empty(), "setup failed: not sent: {e}");
        assert_eq!(error_code(&e), relay::AFTER_SEND, "{e}");
        let m = e["error"]["message"].as_str().unwrap();
        assert!(m.contains(needle) && m.contains("try again"), "{m}");
        if post == Post::Status500 {
            assert!(m.contains(&"x".repeat(200)) && !m.contains(&"x".repeat(201)), "200 characters of the body: {m}");
        }
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(fake.posts().len(), 1, "not resent");
        r.close();
        m2c::assert_last_log(&home.log(), "codex", "mcp-relay", "tools/call");
    }
}

#[test]
fn calls_run_concurrently() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Hold);
    let mut r = Relay::start("codex", home.path());
    for id in 1..=5 {
        r.send(&req(id, "tools/call", json!({"name": "memory_status"})));
    }
    // all five are posted while none is answered: one at a time would stop at the first
    fake.wait_posts(5);
    fake.release();
    let mut ids: Vec<i64> = (0..5).map(|_| r.next(Duration::from_secs(20))).inspect(|a| assert!(a.get("result").is_some(), "{a}")).map(|a| a["id"].as_i64().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, [1, 2, 3, 4, 5]);
    assert_eq!(fake.posts().len(), 5);
    r.close();
}

/// 0013 spec section 4: on the local path an unsupported _meta version gets -32022 unsent, and is not kept.
#[test]
fn the_local_path_refuses_an_unsupported_version_without_sending_it() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("codex", home.path());
    r.ok(&req(1, "server/discover", json!({"_meta": meta(MODERN)})));
    let e = r.ask(&req(2, "tools/call", json!({"name": "memory_status", "_meta": meta("2025-11-25")})));
    assert_eq!((&e["id"], &e["error"]), (&json!(2), &mcp::unsupported_error("2025-11-25")), "{e}");
    let e = r.ask(&req(3, "server/discover", json!({"_meta": meta("2025-11-25")})));
    assert_eq!(error_code(&e), -32022, "{e}");
    let t = r.ask(&req(4, "tools/list", json!({})));
    assert_eq!(t["result"], mcp::tools_list_result(Some(MODERN)), "the earlier supported version stays");
    assert!(fake.requests().iter().any(|(_, q)| q.starts_with("GET /health")), "the call's connection was proven");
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
    r.ok(&req(1, "tools/call", json!({"name": "memory_status"})));
    let old = "2025-11-25";
    let i = r.ask(&req(2, "initialize", json!({"protocolVersion": old, "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})));
    assert_eq!(i, json!({"jsonrpc": "2.0", "id": 2, "result": {"protocolVersion": old}}));
    r.ok(&req(3, "tools/call", json!({"name": "memory_status"})));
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
    // every answer of this daemon is its 400's error: another one is a setup failure
    let rejected = |r: &mut Relay, id: i64| {
        let a = r.ask(&req(id, "tools/call", json!({"name": "memory_status"})));
        assert_eq!(a["error"], guard_error(), "setup failed: {a}");
    };
    rejected(&mut r, 1);
    let e = r.ask(&req(2, "server/discover", json!({"_meta": meta(old)})));
    assert_eq!(e, json!({"jsonrpc": "2.0", "id": 2, "error": guard_error()}), "{e}");
    rejected(&mut r, 3);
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
    r.ok(&req(1, "server/discover", json!({"_meta": meta(MODERN)})));
    let i = r.ask(&req(2, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})));
    assert_eq!(i["result"]["protocolVersion"], "2025-06-18", "{i}");
    let c = r.ask(&req(3, "tools/call", json!({"name": "memory_get", "arguments": {"id": 1}})));
    assert!(c.get("result").is_some(), "{c}");
    r.close();
    // the forwarding path
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, "0.0.0-other", Post::Json);
    let mut r = Relay::start("codex", home.path());
    r.ok(&req(1, "tools/call", json!({"name": "memory_status"})));
    r.ok(&req(2, "server/discover", json!({"_meta": meta(MODERN)})));
    let i = r.ask(&req(3, "initialize", json!({"protocolVersion": "2025-06-18"})));
    assert_eq!(i["result"]["protocolVersion"], "2025-06-18", "{i}");
    r.ok(&req(4, "tools/call", json!({"name": "memory_status"})));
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
    r.ok(&req(1, "tools/call", json!({"name": "memory_status"})));
    r.ok(&req(2, "initialize", json!({"protocolVersion": "2025-06-18"})));
    r.ok(&req(3, "server/discover", json!({"_meta": meta(MODERN)})));
    r.ok(&req(4, "tools/call", json!({"name": "memory_status"})));
    let e = r.ask(&req(5, "server/discover", json!({"_meta": meta(UNSERVED)})));
    assert_eq!(e, json!({"jsonrpc": "2.0", "id": 5, "error": mcp::unsupported_error(UNSERVED)}), "the daemon's error as it is");
    r.ok(&req(6, "tools/call", json!({"name": "memory_status"})));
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
    r.ok(&req(2, "tools/call", json!({"name": "memory_status"})));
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
        r.ok(&req(1, "tools/call", json!({"name": "memory_status", "_meta": meta(pv.as_str())})));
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
        assert_eq!(e, json!({"jsonrpc": "2.0", "id": 7, "error": guard_error()}), "{body}: {e}");
        // the writer finishes answer 7 before it writes the next one, so 7 is no longer in flight once answer 8 is
        // read; a cancellation sent before that could still find 7 in flight, and that one is not forwarded
        assert_eq!(r.ask(&req(8, "tools/list", json!({})))["id"], 8);
        r.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}}));
        fake.wait_posts(3);
        r.silent(Duration::from_millis(500));
        assert_eq!(fake.posts().len(), 3, "the notification reached the fake and got its 400");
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

// ---- 0016 spec section 8: bounds, output and cancellation ----

const BUSY_MESSAGE: &str = "MemBaton's relay is busy (16 requests in flight); try again.";
const PANICKED_MESSAGE: &str = "MemBaton's relay failed on this request; try again.";

fn call(id: i64, name: &str) -> Value {
    req(id, "tools/call", json!({"name": name}))
}

fn cancel(id: i64) -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id, "reason": "t"}})
}

/// Fills `n` slots with forwarded requests 101, 102, ... that a `Post::Hold` fake holds. Requests, not notifications: a
/// notification gets the relay's 500-ms wait for a proven connection (a product bound), and on a starved CPU it is then
/// dropped as with no daemon and never reaches the fake; a request waits up to 8 s.
fn fill_slots(r: &mut Relay, fake: &Fake, n: i64) {
    for id in 101..101 + n {
        r.send(&call(id, "memory_status"));
    }
    fake.wait_posts(n as usize);
}

/// Waits (20 s) until hook.log holds `n` lines containing `needle`.
fn wait_log(home: &TestHome, needle: &str, n: usize) {
    let until = Instant::now() + Duration::from_secs(20);
    while home.log().lines().filter(|l| l.contains(needle)).count() < n {
        assert!(Instant::now() < until, "{n} lines with {needle}: {}", home.log());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A held relay whose writer is blocked in a big answer (id 1) and whose output queue is full: 64 local answers.
fn blocked_with_full_queue(home: &TestHome) -> Relay {
    let mut r = Relay::start_held("codex", home.path());
    r.send(&call(1, "big"));
    r.writing(1);
    for id in 101..=164 {
        r.send(&req(id, "tools/list", json!({})));
    }
    r
}

#[test]
fn sixteen_slow_requests_then_a_seventeenth_gets_minus_32006() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Hold);
    let mut r = Relay::start("codex", home.path());
    for id in 1..=16 {
        r.send(&call(id, "memory_status"));
    }
    fake.wait_posts(16);
    let busy = r.ask(&call(17, "memory_status"));
    assert_eq!(busy, json!({"jsonrpc": "2.0", "id": 17, "error": {"code": -32006, "message": BUSY_MESSAGE}}));
    let local = r.ask(&req(18, "tools/list", json!({})));
    assert!(local["result"]["tools"].is_array(), "a local answer takes no slot: {local}");
    fake.release();
    let mut ids: Vec<i64> = (0..16).map(|_| r.next(Duration::from_secs(20))).inspect(|a| assert!(a.get("result").is_some(), "{a}")).map(|a| a["id"].as_i64().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, (1..=16).collect::<Vec<_>>());
    assert_eq!(fake.posts().len(), 16, "the 17th was not forwarded");
    r.close();
}

#[test]
fn notifications_alone_stay_within_16_slots() {
    let home = TestHome::new(true);
    // the workers wait right after taking their slots, before the 500-ms wait for a connection starts
    std::fs::write(home.path().join("test-relay-trace"), "").unwrap();
    let hold = home.path().join("test-relay-slot-hold");
    std::fs::write(&hold, "").unwrap();
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("codex", home.path());
    for _ in 0..40 {
        r.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }
    // read in order: once this local answer comes, all 40 were handled
    assert!(r.ask(&req(1, "tools/list", json!({})))["result"]["tools"].is_array());
    wait_log(&home, " codex mcp-relay-test slot notifications/initialized", 16);
    wait_log(&home, &format!(" codex mcp-relay notification dropped: notifications/initialized: {BUSY_MESSAGE}"), 24);
    let log = home.log();
    assert_eq!(log.lines().filter(|l| l.contains(" mcp-relay-test slot ")).count(), 16, "{log}");
    assert!(fake.posts().is_empty());
    // released: each ends, sent or dropped within its own wait, and gives its slot back
    std::fs::remove_file(&hold).unwrap();
    wait_log(&home, " codex mcp-relay-test done notifications/initialized", 16);
    for id in 2..=17 {
        r.send(&call(id, "memory_status"));
    }
    let mut ids: Vec<i64> = (0..16).map(|_| r.next(Duration::from_secs(20))).inspect(|a| assert_ne!(a["error"]["code"], relay::BUSY, "a slot was kept: {a}")).map(|a| a["id"].as_i64().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, (2..=17).collect::<Vec<_>>());
    r.close();
}

#[test]
fn at_most_4_idle_connections_stay_open() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Hold);
    let mut r = Relay::start("codex", home.path());
    // six requests at once, six connections; held until all six are posted
    let round = |r: &mut Relay, ids: std::ops::RangeInclusive<i64>| {
        for id in ids.clone() {
            r.send(&call(id, "memory_status"));
        }
        fake.wait_posts(*ids.end() as usize);
    };
    let answers = |r: &mut Relay| {
        fake.release();
        for _ in 0..6 {
            assert!(r.next(Duration::from_secs(20)).get("result").is_some());
        }
    };
    round(&mut r, 1..=6);
    answers(&mut r);
    // six connections went back: four stay idle, the two pushed last are closed
    fake.wait("two closed", |q| q.iter().filter(|(_, x)| x == "EOF").count() >= 2);
    fake.hold();
    let first: Vec<usize> = fake.posts().iter().map(|(c, _)| *c).collect();
    round(&mut r, 7..=12);
    let q = fake.requests();
    let reused = fake.posts()[6..].iter().filter(|(c, _)| first.contains(c)).count();
    assert!(reused <= 4, "at most four stayed idle: {q:?}");
    assert_proven_first(&q);
    answers(&mut r);
    r.close();
}

#[test]
fn a_cancelled_request_writes_no_answer_and_its_socket_closes_while_the_others_stay() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Hold);
    let mut r = Relay::start("codex", home.path());
    for id in 1..=3 {
        r.send(&call(id, "memory_status"));
    }
    fake.wait_posts(3);
    let (c1, c2, c3) = (fake.conn_of(1), fake.conn_of(2), fake.conn_of(3));
    r.send(&cancel(2));
    fake.wait("the cancelled request's connection closed", |q| q.iter().any(|(c, x)| *c == c2 && x == "EOF"));
    assert!(!fake.closed().iter().any(|c| *c == c1 || *c == c3), "the others stay open");
    fake.release();
    let mut ids: Vec<i64> = (0..2).map(|_| r.next(Duration::from_secs(20))["id"].as_i64().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, [1, 3]);
    r.silent(Duration::from_millis(500));
    assert_eq!(fake.posts().len(), 3, "the cancellation was not forwarded");
    r.close();
}

#[test]
fn a_cancellation_before_the_connection_sends_nothing() {
    let home = TestHome::new(true);
    let mut r = Relay::start("codex", home.path());
    // no daemon yet: the request waits for a connection
    r.send(&call(1, "memory_status"));
    r.send(&cancel(1));
    // read in order: once this answer comes, the cancellation was read
    assert!(r.ask(&req(2, "tools/list", json!({})))["result"]["tools"].is_array());
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    // the worker proves a connection and drops it unused
    let q = fake.wait("a proven connection dropped", |q| q.iter().any(|(_, x)| x == "EOF"));
    assert!(q.iter().any(|(_, x)| x.starts_with("GET /health")), "{q:?}");
    assert!(fake.posts().is_empty(), "nothing sent: {:?}", fake.posts());
    r.silent(Duration::from_millis(500));
    r.close();
}

/// A cancelled answer that was read and queued is not written, and its socket, back in the idle list, keeps serving:
/// the fake takes one connection only, so every later request needs it. An answer whose write began before its
/// cancellation was read is written in full.
#[test]
fn a_cancelled_answer_already_queued_is_not_written_and_its_socket_stays_in_use() {
    let home = TestHome::new(true);
    std::fs::write(home.path().join("test-relay-trace"), "").unwrap();
    let fake = Fake::start_with(home.port, daemon::VERSION, Post::Json, true);
    let mut r = Relay::start_held("codex", home.path());
    r.send(&call(1, "big"));
    r.writing(1);
    let c = fake.conn_of(1);
    r.send(&call(2, "memory_status"));
    assert_eq!(fake.conn_of(2), c);
    // answer 2 read, its socket back in the idle list, the answer queued
    wait_log(&home, " codex mcp-relay-test queued 2", 1);
    r.send(&call(3, "memory_status"));
    assert_eq!(fake.conn_of(3), c);
    wait_log(&home, " codex mcp-relay-test queued 3", 1);
    r.send(&cancel(2));
    r.send(&cancel(1));
    r.send(&call(4, "memory_status"));
    assert_eq!(fake.conn_of(4), c, "the cancellation did not close the idle socket");
    r.resume();
    let a = r.next(Duration::from_secs(20));
    assert_eq!((&a["id"], a["result"]["pad"].as_str().map(str::len)), (&json!(1), Some(BIG)), "written in full");
    let rest: Vec<Value> = (0..2).map(|_| r.next(Duration::from_secs(20))).collect();
    let mut ids: Vec<i64> = rest.iter().inspect(|a| assert!(a.get("result").is_some(), "{a}")).map(|a| a["id"].as_i64().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, [3, 4], "no answer for 2");
    r.silent(Duration::from_millis(500));
    assert_eq!(fake.posts().len(), 4, "no cancellation forwarded");
    assert!(fake.closed().is_empty());
    r.close();
}

#[test]
fn a_writer_blocked_past_its_limit_ends_the_relay_through_the_watchdog() {
    let home = TestHome::new(true);
    // debug builds, test home: the watchdog's 60-s limit made 1 s
    std::fs::write(home.path().join("test-relay-write-limit-ms"), "1000").unwrap();
    // the watchdog says when it saw a write past its limit and waits for the test before it decides
    std::fs::write(home.path().join("test-relay-watchdog-hold"), "").unwrap();
    let _fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start_held("codex", home.path());
    r.send(&call(1, "big"));
    r.writing(1);
    wait_file(&home, "test-relay-watchdog-saw-1");
    assert!(r.alive(), "nothing ends the relay before the watchdog decides");
    std::fs::write(home.path().join("test-relay-watchdog-go-1"), "").unwrap();
    let s = r.ended();
    assert!(!s.success(), "{s}");
    m2c::assert_last_log(&home.log(), "codex", "mcp-relay", "output blocked for 60 s; ending relay");
}

/// The watchdog sees write 1 past its limit; before it decides, write 1 ends and write 2 begins: it ends nothing, and
/// ends the relay only once write 2 itself is past the limit.
#[test]
fn the_watchdog_ends_only_the_write_it_saw_begin_still_running() {
    let home = TestHome::new(true);
    std::fs::write(home.path().join("test-relay-write-limit-ms"), "1000").unwrap();
    std::fs::write(home.path().join("test-relay-watchdog-hold"), "").unwrap();
    std::fs::write(home.path().join("test-relay-trace"), "").unwrap();
    let _fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start_held("codex", home.path());
    r.send(&call(1, "big"));
    r.writing(1);
    wait_file(&home, "test-relay-watchdog-saw-1");
    r.send(&call(2, "big"));
    wait_log(&home, " codex mcp-relay-test queued 2", 1);
    assert_eq!(r.line_held()["id"], 1, "write 1 ended");
    r.writing(2);
    std::fs::write(home.path().join("test-relay-watchdog-go-1"), "").unwrap();
    wait_file(&home, "test-relay-watchdog-saw-2");
    assert!(r.alive(), "write 1's decision ended nothing");
    assert!(!home.log().contains("ending relay"), "{}", home.log());
    std::fs::write(home.path().join("test-relay-watchdog-go-2"), "").unwrap();
    assert!(!r.ended().success());
    m2c::assert_last_log(&home.log(), "codex", "mcp-relay", "output blocked for 60 s; ending relay");
}

/// The reader writes no standard error itself: a host that never reads it does not stop input. 3,000 dropped
/// notifications log far more than any pipe holds; input goes on and EOF still ends the relay.
#[test]
fn a_host_that_never_reads_stderr_does_not_stop_the_reader() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Hold);
    let mut r = Relay::start_stderr_unread("codex", home.path());
    let n = json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string() + "\n";
    fill_slots(&mut r, &fake, 16);
    // written from another thread: a blocked reader must fail this test, not hang it
    let mut stdin = r.stdin.take().unwrap();
    let buf = n.repeat(3000);
    let (back, written) = mpsc::channel();
    std::thread::spawn(move || {
        stdin.write_all(buf.as_bytes()).unwrap();
        let _ = back.send(stdin);
    });
    r.stdin = Some(written.recv_timeout(Duration::from_secs(20)).expect("the reader stopped reading"));
    let t = r.ask(&req(1, "tools/list", json!({})));
    assert!(t["result"]["tools"].is_array(), "{t}");
    let took = r.close();
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert!(home.log().contains(&format!(" codex mcp-relay notification dropped: notifications/initialized: {BUSY_MESSAGE}")));
    fake.release();
}

#[test]
fn more_than_64_queued_answers_then_a_cancellation_and_eof_are_read() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = blocked_with_full_queue(&home);
    // sixteen forwarded answers wait for room, keeping all slots
    for id in 2..=17 {
        r.send(&call(id, "memory_status"));
    }
    fake.wait_posts(17);
    r.send(&cancel(5));
    let took = r.close();
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert_eq!(fake.posts().len(), 17, "the cancellation took no slot and was not forwarded");
    let log = home.log();
    assert!(!log.contains("notification dropped") && !log.contains("output queue is full"), "{log}");
}

#[test]
fn a_reader_answer_meeting_a_full_queue_ends_the_relay() {
    let home = TestHome::new(true);
    let _fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = blocked_with_full_queue(&home);
    r.line("not json");
    let s = r.ended();
    assert!(!s.success(), "{s}");
    m2c::assert_last_log(&home.log(), "codex", "mcp-relay", "output queue is full; ending relay");
}

#[test]
fn a_host_that_resumes_reading_within_60_s_gets_every_answer() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = blocked_with_full_queue(&home);
    for id in 2..=17 {
        r.send(&call(id, "memory_status"));
    }
    fake.wait_posts(17);
    r.resume();
    let mut ids: Vec<i64> = (0..81).map(|_| r.next(Duration::from_secs(20))).inspect(|a| assert!(a.get("result").is_some(), "{a}")).map(|a| a["id"].as_i64().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, (1..=17).chain(101..=164).collect::<Vec<_>>());
    r.close();
}

/// Waits (20 s) until the test home holds the file `name`.
fn wait_file(home: &TestHome, name: &str) {
    let until = Instant::now() + Duration::from_secs(20);
    while !home.path().join(name).exists() {
        assert!(Instant::now() < until, "no {name}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Ending the relay never waits for its log line: with the logger held, a full queue and the watchdog still end it.
#[test]
fn ending_the_relay_never_waits_for_a_held_log() {
    for watchdog in [false, true] {
        let home = TestHome::new(true);
        std::fs::write(home.path().join("test-relay-log-hold"), "").unwrap();
        if watchdog {
            std::fs::write(home.path().join("test-relay-write-limit-ms"), "1000").unwrap();
        }
        let _fake = Fake::start(home.port, daemon::VERSION, Post::Json);
        let mut r = blocked_with_full_queue(&home);
        if !watchdog {
            r.line("not json");
        }
        assert!(!r.ended().success(), "watchdog {watchdog}");
        assert!(!home.log().contains("ending relay"), "the held line was best effort: {}", home.log());
    }
}

/// With the logger held, the reader still reads: dropped notifications, a cancellation (its socket closes), a local
/// request and EOF.
#[test]
fn the_reader_keeps_reading_while_the_log_is_held() {
    let home = TestHome::new(true);
    std::fs::write(home.path().join("test-relay-log-hold"), "").unwrap();
    let fake = Fake::start(home.port, daemon::VERSION, Post::Hold);
    let mut r = Relay::start("codex", home.path());
    let n = json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string() + "\n";
    fill_slots(&mut r, &fake, 15);
    r.send(&call(1, "memory_status"));
    fake.wait_posts(16);
    let c1 = fake.conn_of(1);
    r.bytes(n.repeat(300).as_bytes());
    r.send(&cancel(1));
    fake.wait("the cancelled request's connection closed", |q| q.iter().any(|(c, x)| *c == c1 && x == "EOF"));
    assert!(r.ask(&req(2, "tools/list", json!({})))["result"]["tools"].is_array());
    let took = r.close();
    assert!(took < Duration::from_secs(5), "{took:?}");
    fake.release();
}

/// Lines the logger's queue had no room for are counted on the next line it writes.
#[test]
fn dropped_log_lines_are_counted_on_the_next_line() {
    let home = TestHome::new(true);
    let hold = home.path().join("test-relay-log-hold");
    std::fs::write(&hold, "").unwrap();
    let fake = Fake::start(home.port, daemon::VERSION, Post::Hold);
    let mut r = Relay::start("codex", home.path());
    let n = json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string() + "\n";
    fill_slots(&mut r, &fake, 16);
    r.bytes(n.repeat(300).as_bytes());
    // read in order: all 300 were handled
    assert!(r.ask(&req(1, "tools/list", json!({})))["result"]["tools"].is_array());
    std::fs::remove_file(&hold).unwrap();
    let count = |log: &str| -> Option<(usize, usize)> {
        let dropped = log.lines().find_map(|l| l.strip_suffix(" log lines dropped")?.rsplit(' ').next()?.parse().ok())?;
        Some((dropped, log.lines().filter(|l| l.contains(" notification dropped: notifications/initialized")).count()))
    };
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some((dropped, written)) = count(&home.log())
            && dropped + written == 300
        {
            assert!(dropped >= 300 - 257, "{dropped}");
            break;
        }
        assert!(Instant::now() < until, "{}", home.log());
        std::thread::sleep(Duration::from_millis(10));
    }
    fake.release();
    r.close();
}

/// `server/discover` reads the settings on one local thread with a queue of 16: past that, the busy answer; the
/// reader keeps reading while the read is held, EOF included. The thread holds id 1 before the rest are sent, so the
/// queue takes exactly 2..=17 and ids 18..=20 are busy.
#[test]
fn discovers_wait_on_one_local_thread_with_a_queue_of_16() {
    let home = TestHome::new(true);
    std::fs::write(home.path().join("test-relay-trace"), "").unwrap();
    let hold = home.path().join("test-relay-settings-hold");
    std::fs::write(&hold, "").unwrap();
    let mut r = Relay::start("codex", home.path());
    r.send(&req(1, "server/discover", json!({"_meta": meta(MODERN)})));
    wait_log(&home, " codex mcp-relay-test discover 1", 1);
    for id in 2..=20 {
        r.send(&req(id, "server/discover", json!({"_meta": meta(MODERN)})));
    }
    r.send(&req(99, "tools/list", json!({})));
    let mut busy = Vec::new();
    loop {
        let a = r.next(Duration::from_secs(20));
        if a["id"] == 99 {
            break;
        }
        assert_eq!(a["error"], json!({"code": -32006, "message": BUSY_MESSAGE}), "{a}");
        busy.push(a["id"].as_i64().unwrap());
    }
    // the one the local thread holds, then sixteen queued
    assert_eq!(busy, (18..=20).collect::<Vec<_>>());
    std::fs::remove_file(&hold).unwrap();
    let mut ids: Vec<i64> = (0..20 - busy.len()).map(|_| r.next(Duration::from_secs(20))).inspect(|a| assert!(a["result"]["instructions"].is_string(), "{a}")).map(|a| a["id"].as_i64().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, (1..=17).collect::<Vec<_>>());
    std::fs::write(&hold, "").unwrap();
    r.send(&req(50, "server/discover", json!({"_meta": meta(MODERN)})));
    let took = r.close();
    assert!(took < Duration::from_secs(5), "{took:?}");
}

/// A worker that panics answers its request with -32007 and returns its slot: twenty in a row never get busy, and a
/// later cancellation finds no entry in flight, so it is forwarded (its worker's panic logged); the panic reports go
/// to hook.log through the logger.
#[test]
fn a_worker_panic_answers_its_request_and_frees_its_slot() {
    let home = TestHome::new(true);
    std::fs::write(home.path().join("test-relay-trace"), "").unwrap();
    let panic = home.path().join("test-relay-panic");
    std::fs::write(&panic, "").unwrap();
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("codex", home.path());
    for id in 1..=20 {
        let e = r.ask(&call(id, "memory_status"));
        assert_eq!(e, json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32007, "message": PANICKED_MESSAGE}}));
    }
    r.send(&cancel(1));
    // that notification's worker ended (it panicked too) before the switch goes
    wait_log(&home, " codex mcp-relay-test done notifications/cancelled", 1);
    std::fs::remove_file(&panic).unwrap();
    let a = r.ask(&call(22, "memory_status"));
    assert!(a.get("result").is_some(), "{a}");
    r.close();
    let log = home.log();
    assert!(log.contains(&format!(" codex mcp-relay notification dropped: notifications/cancelled: {PANICKED_MESSAGE}")), "{log}");
    assert!(log.lines().filter(|l| l.contains(" codex mcp-relay panic: ") && l.contains("test-relay-panic")).count() >= 21, "{log}");
    assert_eq!(fake.posts().len(), 1);
}

/// With standard error unread and full (its logger stuck), a panicking worker still answers -32007 and returns its
/// slot: the panic hook writes nothing itself.
#[test]
fn a_worker_panic_with_stderr_full_still_answers_and_frees_its_slot() {
    let home = TestHome::new(true);
    let fake = Fake::start(home.port, daemon::VERSION, Post::Hold);
    let mut r = Relay::start_stderr_unread("codex", home.path());
    let n = json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string() + "\n";
    fill_slots(&mut r, &fake, 16);
    // far more than any pipe holds: the logger blocks on standard error, its queue fills
    let mut stdin = r.stdin.take().unwrap();
    let buf = n.repeat(3000);
    let (back, written) = mpsc::channel();
    std::thread::spawn(move || {
        stdin.write_all(buf.as_bytes()).unwrap();
        let _ = back.send(stdin);
    });
    r.stdin = Some(written.recv_timeout(Duration::from_secs(20)).expect("the reader stopped reading"));
    assert!(r.ask(&req(1, "tools/list", json!({})))["result"]["tools"].is_array());
    fake.release();
    let mut ids: Vec<i64> = (0..16).map(|_| r.next(Duration::from_secs(20))).inspect(|a| assert!(a.get("result").is_some(), "{a}")).map(|a| a["id"].as_i64().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, (101..=116).collect::<Vec<_>>(), "the released requests' answers");
    std::fs::write(home.path().join("test-relay-panic"), "").unwrap();
    // a busy answer is asked again, and twenty panics in a row must each get -32007 (a slot they kept would leave
    // every later request busy)
    let until = Instant::now() + Duration::from_secs(20);
    let mut id = 2;
    let mut panicked = 0;
    while panicked < 20 {
        let e = r.ask(&call(id, "memory_status"));
        id += 1;
        if error_code(&e) == -32006 {
            assert!(Instant::now() < until, "slots never came back");
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        assert_eq!((error_code(&e), e["error"]["message"].as_str()), (-32007, Some(PANICKED_MESSAGE)), "{e}");
        panicked += 1;
    }
    let took = r.close();
    assert!(took < Duration::from_secs(5), "{took:?}");
}

/// A local discover refused as busy keeps no version: `tools/list` and forwarded headers stay on the version of the
/// discover the relay answered.
#[test]
fn a_busy_discover_keeps_no_version() {
    let home = TestHome::new(true);
    std::fs::write(home.path().join("test-relay-trace"), "").unwrap();
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start("codex", home.path());
    let other = mcp::supported().iter().map(|v| v.as_str()).find(|v| *v != MODERN).unwrap();
    assert!(r.ask(&req(1, "server/discover", json!({"_meta": meta(MODERN)})))["result"].is_object());
    let hold = home.path().join("test-relay-settings-hold");
    std::fs::write(&hold, "").unwrap();
    // one held by the local thread, then sixteen queued: the queue is full
    r.send(&req(10, "server/discover", json!({"_meta": meta(MODERN)})));
    wait_log(&home, " codex mcp-relay-test discover 10", 1);
    for id in 11..=26 {
        r.send(&req(id, "server/discover", json!({"_meta": meta(MODERN)})));
    }
    let busy = r.ask(&req(30, "server/discover", json!({"_meta": meta(other)})));
    assert_eq!(busy, json!({"jsonrpc": "2.0", "id": 30, "error": {"code": -32006, "message": BUSY_MESSAGE}}));
    let t = r.ask(&req(31, "tools/list", json!({})));
    assert_eq!(t["result"], mcp::tools_list_result(Some(MODERN)), "the kept version's shape");
    r.ok(&call(32, "memory_status"));
    assert_eq!(header(&fake.posts()[0].1, "mcp-protocol-version"), Some(MODERN));
    std::fs::remove_file(&hold).unwrap();
    r.close();
}

/// A request's failure line is held with its answer: the answer queued behind a blocked write, then cancelled, is
/// neither written nor logged.
#[test]
fn a_failure_cancelled_before_its_answer_is_written_is_not_logged() {
    let home = TestHome::new(true);
    std::fs::write(home.path().join("test-relay-trace"), "").unwrap();
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    let mut r = Relay::start_held("codex", home.path());
    r.send(&call(1, "big"));
    r.writing(1);
    r.send(&call(2, "fail"));
    wait_log(&home, " codex mcp-relay-test queued 2", 1);
    r.send(&cancel(2));
    // the reader handles input in order: once request 3's POST arrives, the cancellation was read
    r.send(&call(3, "memory_status"));
    fake.conn_of(3);
    r.resume();
    assert_eq!(r.next(Duration::from_secs(20))["id"], 1);
    let a = r.next(Duration::from_secs(20));
    assert_eq!((&a["id"], a.get("result").is_some()), (&json!(3), true), "no answer for 2: {a}");
    let t = r.ask(&req(4, "tools/list", json!({})));
    assert_eq!(t["id"], 4, "no answer for 2: {t}");
    r.close();
    assert_eq!(fake.posts().len(), 3);
    assert!(!home.log().contains(" codex mcp-relay tools/call"), "{}", home.log());
}

/// A request cancelled while no daemon answers gets no answer and logs no relay failure when its wait ends.
#[test]
fn a_request_cancelled_while_no_daemon_answers_logs_no_failure() {
    let home = TestHome::new(true);
    std::fs::write(home.path().join("test-relay-trace"), "").unwrap();
    let mut r = Relay::start("codex", home.path());
    r.send(&call(1, "memory_status"));
    r.send(&cancel(1));
    assert!(r.ask(&req(2, "tools/list", json!({})))["result"]["tools"].is_array());
    // the worker gives up after its 8-s wait
    wait_log(&home, " codex mcp-relay-test done 1", 1);
    r.silent(Duration::from_millis(300));
    r.close();
    assert!(!home.log().contains(" codex mcp-relay tools/call"), "{}", home.log());
}

/// A connection got after the cancellation is dropped unused, also for a request the local path would refuse for its
/// version: no POST, no answer, no `mcp-refused` line.
#[test]
fn a_connection_got_after_a_cancellation_is_dropped_unused_even_for_an_unsupported_version() {
    let home = TestHome::new(true);
    std::fs::write(home.path().join("test-relay-trace"), "").unwrap();
    let mut r = Relay::start("codex", home.path());
    r.send(&req(1, "tools/call", json!({"name": "memory_status", "_meta": meta("2025-11-25")})));
    r.send(&cancel(1));
    assert!(r.ask(&req(2, "tools/list", json!({})))["result"]["tools"].is_array());
    let fake = Fake::start(home.port, daemon::VERSION, Post::Json);
    wait_log(&home, " codex mcp-relay-test done 1", 1);
    fake.wait("the proven connection dropped", |q| q.iter().any(|(_, x)| x == "EOF"));
    assert!(fake.posts().is_empty(), "{:?}", fake.posts());
    r.silent(Duration::from_millis(300));
    r.close();
    assert!(!home.log().contains("mcp-refused"), "{}", home.log());
}

// ---- 0046 spec 4: a nested Claude session ----

/// The daemon with one Claude session registered by this test process, and what a relay under `under` is answered for an edit.
fn edit_under(under: impl Fn(&Path) -> PathBuf) -> (Value, Env) {
    let env = Env::start();
    let repo = env.dir.path().join("repo");
    common::new_repo(&repo);
    let me = i64::from(std::process::id());
    let mut start = hreq("claude", "session-start", "outer", &repo);
    start["claude_project_dir"] = json!(repo.to_string_lossy());
    start["host_pid"] = json!(me);
    start["host_ctime"] = json!(proc::creation_time(me).unwrap());
    env.hook_ok("session-start", &start);
    let r = Relay::spawn_under(Some(&under(env.dir.path())), "claude", env.dir.path(), false);
    r.reads.send(Reading::All).unwrap();
    let mut r = r;
    let answer = r.ask(&req(1, "tools/call", json!({"name": "handoff_edit", "arguments": {"goal": "written through the relay"}})));
    r.close();
    (answer, env)
}

fn system_cmd() -> PathBuf {
    Path::new(&std::env::var("SystemRoot").unwrap()).join("System32").join("cmd.exe")
}

#[test]
fn a_relay_under_a_process_no_hook_registered_binds_no_outer_session() {
    // a process that is no hook shell, as a nested Claude that registered nothing is
    let (answer, env) = edit_under(|dir| {
        let inner = dir.join("claude-inner.exe");
        std::fs::copy(system_cmd(), &inner).unwrap();
        inner
    });
    assert!(answer.to_string().contains("session_not_registered"), "{answer}");
    assert_eq!(env.db().query_row("SELECT count(*) FROM handoff_rev", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn a_relay_started_through_cmd_exe_still_binds_its_session() {
    let (answer, env) = edit_under(|_| system_cmd());
    assert!(!answer.to_string().contains("session_not_registered"), "{answer}");
    assert_eq!(env.db().query_row("SELECT session_id FROM handoff_rev", [], |r| r.get::<_, String>(0)).unwrap(), "outer");
}
