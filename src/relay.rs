//! The stdio MCP relay `membaton mcp-relay --host <claude|codex>` (0003 spec section 4, U53): newline-delimited
//! JSON-RPC on standard input and output, requests handled concurrently. `server/discover` and `tools/list` are
//! answered from the tool definitions compiled into this exe; every other message is one POST to the daemon's `/mcp`
//! on a keep-alive connection that first carried a `/health` proof. Nothing is ever resent, and the relay never
//! starts the daemon. Standard output carries only MCP messages; causes go to standard error and `hook.log`.

use crate::client::{self, Probe};
use crate::daemon::{self, Home};
use crate::scope::Host;
use crate::{auth, hooklog, mcp, proc, settings};
use rmcp::model::ProtocolVersion;
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const NO_DAEMON: i64 = -32001;
pub const NOT_PROVEN: i64 = -32002;
pub const OTHER_API: i64 = -32003;
pub const NO_HOME: i64 = -32004;
pub const AFTER_SEND: i64 = -32005;

/// How long a request waits for a daemon to answer; a notification waits `NOTIFICATION_WAIT`, then is dropped.
pub const REQUEST_WAIT: Duration = Duration::from_secs(8);
pub const NOTIFICATION_WAIT: Duration = Duration::from_millis(500);
/// How often a connection is tried while no daemon answers; also each connect's limit, because Windows reports a
/// refused loopback connect only after about 2 s.
const POLL: Duration = Duration::from_millis(100);
/// The longest input line; a longer one gets -32600 and is skipped to its newline.
pub const MAX_LINE: usize = 16 << 20;
/// An idle connection this old is not reused.
const IDLE: Duration = Duration::from_secs(5);
/// One forwarded message, from the send to the end of its answer.
const EXCHANGE: Duration = Duration::from_secs(60);
const META_VERSION: &str = "/params/_meta/io.modelcontextprotocol~1protocolVersion";

/// Why a message was not answered by the daemon; each names its cause and the next action (spec 4).
#[derive(Debug)]
enum Fail {
    NoDaemon,
    NotProven(u16),
    OtherApi,
    NoHome(String),
    AfterSend(String),
}

impl Fail {
    fn code(&self) -> i64 {
        match self {
            Fail::NoDaemon => NO_DAEMON,
            Fail::NotProven(_) => NOT_PROVEN,
            Fail::OtherApi => OTHER_API,
            Fail::NoHome(_) => NO_HOME,
            Fail::AfterSend(_) => AFTER_SEND,
        }
    }

    fn message(&self) -> String {
        match self {
            Fail::NoDaemon => "MemBaton is not running yet; its hooks start it (Codex: after /hooks approval). Try again, or run `membaton doctor`.".into(),
            Fail::NotProven(p) => format!("The process on port {p} did not prove it is MemBaton; nothing was sent. Run `membaton doctor`."),
            Fail::OtherApi => "MemBaton was updated; start a new session.".into(),
            Fail::NoHome(c) => format!("MemBaton has no usable home or port ({c}); run `membaton setup`."),
            Fail::AfterSend(c) => format!("MemBaton's daemon did not complete this request ({c}); try again; run `membaton doctor` if it repeats."),
        }
    }
}

/// A connection whose `/health` proof checked out under `token`.
struct Conn {
    s: TcpStream,
    port: u16,
    token: String,
    used: Instant,
}

impl Conn {
    /// Idle under 5 seconds, not closed and with nothing unasked waiting to be read.
    fn reusable(&self) -> bool {
        if self.used.elapsed() >= IDLE || self.s.set_nonblocking(true).is_err() {
            return false;
        }
        let r = self.s.peek(&mut [0u8; 1]);
        self.s.set_nonblocking(false).is_ok() && matches!(r, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
    }
}

pub struct Relay {
    host: Host,
    home: Result<Home, String>,
    /// `X-MemBaton-Host-Process`, only for Claude (U56).
    header: Option<String>,
    /// The version the relay answered `server/discover` with, or a forwarded `initialize` negotiated.
    protocol: Mutex<Option<String>>,
    /// A proof showed a daemon of another version: `server/discover` and `tools/list` are forwarded.
    forward_lists: AtomicBool,
    idle: Mutex<Vec<Conn>>,
}

/// Header values travel in the HTTP head as they are: only visible ASCII and spaces.
fn header_safe(v: &str) -> bool {
    v.bytes().all(|b| (0x20..0x7f).contains(&b))
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// The `error` of a body that is one JSON-RPC error response (spec 10.4): `jsonrpc` "2.0", an `error` with an integer
/// `code`, a string `message` and optional `data`, no top-level `result` or `method`; any `id`.
fn rpc_error_body(text: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(text).ok()?;
    let e = v.get("error")?;
    let ok = v["jsonrpc"] == "2.0" && v.get("result").is_none() && v.get("method").is_none() && e["code"].as_i64().is_some() && e["message"].is_string();
    if !ok {
        return None;
    }
    let mut out = json!({"code": e["code"], "message": e["message"]});
    if let Some(d) = e.get("data") {
        out["data"] = d.clone();
    }
    Some(out)
}

/// The local path's -32022 for a `_meta` version outside `mcp::supported()` (0013 spec section 4).
fn unsupported(id: Value, requested: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": mcp::unsupported_error(requested)})
}

impl Relay {
    pub fn new(host: Host, home: Result<Home, String>) -> Relay {
        let walk = if host == Host::Claude { proc::ancestors(proc::MAX_WALK) } else { Vec::new() };
        let header = (!walk.is_empty()).then(|| proc::host_process_header(&walk));
        let r = Relay { host, home, header, protocol: Mutex::new(None), forward_lists: AtomicBool::new(false), idle: Mutex::new(Vec::new()) };
        if host == Host::Claude && r.header.is_none() {
            // the daemon cannot bind the calls then (scope-session.md); they fail as session_not_registered
            r.log("the ancestor processes cannot be determined");
        }
        r
    }

    fn log(&self, cause: &str) {
        eprintln!("membaton mcp-relay: {cause}");
        if let Ok(h) = &self.home {
            hooklog::append(&h.dir, self.host.as_str(), "mcp-relay", cause);
        }
    }

    /// The answers to one input line, in order.
    pub fn handle(&self, line: &[u8]) -> Vec<Value> {
        let parsed = std::str::from_utf8(line).map_err(|e| e.to_string()).and_then(|t| Ok((t, serde_json::from_str::<Value>(t).map_err(|e| e.to_string())?)));
        let (line, msg) = match parsed {
            Ok(v) => v,
            Err(e) => return vec![rpc_error(Value::Null, -32700, &format!("Parse error: {e}"))],
        };
        if !msg.is_object() {
            return vec![rpc_error(Value::Null, -32600, "Invalid Request: not a JSON object")];
        }
        let id = msg.get("id").filter(|_| msg.get("method").is_some()).cloned();
        let method = msg["method"].as_str().unwrap_or("");
        let meta = msg.pointer(META_VERSION).and_then(Value::as_str);
        if !self.forward_lists.load(Ordering::SeqCst) {
            // the local path keeps no unsupported version; the forwarding path leaves the choice to the daemon
            if matches!(method, "server/discover" | "tools/list")
                && let (Some(p), Some(id)) = (meta, &id)
                && !mcp::is_supported(p)
            {
                return vec![self.refuse(id.clone(), p)];
            }
            let local = match method {
                "server/discover" => {
                    if let Some(p) = meta.filter(|p| mcp::is_supported(p)) {
                        *self.protocol.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.to_string());
                    }
                    Some(mcp::discover_result(meta, self.home.as_ref().ok().map(|h| h.dir.as_path())))
                }
                "tools/list" => Some(mcp::tools_list_result(meta.map(String::from).or_else(|| self.protocol()).as_deref())),
                _ => None,
            };
            if let (Some(result), Some(id)) = (local, &id) {
                return vec![json!({"jsonrpc": "2.0", "id": id, "result": result})];
            }
        }
        match self.forward(&msg, line, id.is_some()) {
            Ok(out) => {
                let kept = match method {
                    "initialize" => out.iter().find_map(|o| o.pointer("/result/protocolVersion")).and_then(Value::as_str),
                    // a forwarded discover: the request's version, once the daemon answered it with a result
                    "server/discover" => meta.filter(|_| out.iter().any(|o| o.get("result").is_some())),
                    _ => None,
                };
                if let Some(p) = kept {
                    *self.protocol.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.to_string());
                }
                out
            }
            Err(f) => {
                let what = if id.is_some() { "" } else { "notification dropped: " };
                self.log(&format!("{what}{method}: {}", f.message()));
                id.map(|i| vec![rpc_error(i, f.code(), &f.message())]).unwrap_or_default()
            }
        }
    }

    /// The local path's -32022, recorded as one `mcp-refused` hook.log line (spec 10.3).
    fn refuse(&self, id: Value, requested: &str) -> Value {
        if let Ok(h) = &self.home {
            hooklog::append(&h.dir, self.host.as_str(), "mcp-refused", mcp::refusal_cause(requested));
        }
        unsupported(id, requested)
    }

    fn protocol(&self) -> Option<String> {
        self.protocol.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// One POST of the message on a proven connection.
    fn forward(&self, msg: &Value, body: &str, request: bool) -> Result<Vec<Value>, Fail> {
        let home = self.home.as_ref().map_err(|e| Fail::NoHome(e.clone()))?;
        let mut conn = self.connection(home, if request { REQUEST_WAIT } else { NOTIFICATION_WAIT })?;
        // the local path, proven to a daemon of this version: an unsupported _meta version is refused unsent
        if request
            && !self.forward_lists.load(Ordering::SeqCst)
            && let Some(p) = msg.pointer(META_VERSION).and_then(Value::as_str).filter(|p| !mcp::is_supported(p))
        {
            self.idle.lock().unwrap_or_else(|e| e.into_inner()).push(conn);
            return Ok(vec![self.refuse(msg["id"].clone(), p)]);
        }
        let cred = format!("Bearer {}", auth::derive(&conn.token, auth::now_ms() + auth::DERIVED_LIFETIME_MS));
        let mut h: Vec<(&str, &str)> = vec![("Authorization", &cred), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")];
        let method = msg["method"].as_str().unwrap_or("");
        // initialize negotiates from its body: a remembered version in the header would contradict it, and rmcp refuses that
        let protocol = msg.pointer(META_VERSION).and_then(Value::as_str).map(String::from).or_else(|| self.protocol()).filter(|p| header_safe(p) && method != "initialize");
        if let Some(p) = &protocol {
            h.push(("MCP-Protocol-Version", p));
        }
        let key = if method.starts_with("resources/") { "/params/uri" } else { "/params/name" };
        let name = msg.pointer(key).and_then(Value::as_str).filter(|n| header_safe(n));
        if request && protocol.as_deref().is_some_and(|p| p >= ProtocolVersion::STANDARD_HEADERS.as_str()) && header_safe(method) {
            h.push(("Mcp-Method", method));
            if let Some(n) = name {
                h.push(("Mcp-Name", n));
            }
        }
        if let Some(v) = &self.header {
            h.push(("X-MemBaton-Host-Process", v));
        }
        let r = client::exchange(&conn.s, conn.port, "POST", "/mcp", &h, body.as_bytes(), Instant::now() + EXCHANGE).map_err(|e| Fail::AfterSend(format!("the request failed: {e}")))?;
        if !r.header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close")) {
            conn.used = Instant::now();
            self.idle.lock().unwrap_or_else(|e| e.into_inner()).push(conn);
        }
        let text = r.text();
        match r.status {
            202 => Ok(Vec::new()),
            200 if r.header("content-type").is_some_and(|c| c.starts_with("text/event-stream")) => {
                Ok(text.lines().filter_map(|l| l.strip_prefix("data:")).filter_map(|d| serde_json::from_str(d.trim()).ok()).collect())
            }
            200 => match serde_json::from_str(&text) {
                Ok(Value::Array(a)) => Ok(a),
                Ok(v) => Ok(vec![v]),
                Err(e) => Err(Fail::AfterSend(format!("the answer is not JSON: {e}"))),
            },
            s if !(200..300).contains(&s) && let Some(error) = rpc_error_body(&text) => {
                // spec 10.4: the daemon's own JSON-RPC error, under the host's id; a notification gets nothing
                Ok(if request { vec![json!({"jsonrpc": "2.0", "id": msg["id"], "error": error})] } else { Vec::new() })
            }
            s => Err(Fail::AfterSend(format!("HTTP {s}: {}", text.chars().take(200).collect::<String>()))),
        }
    }

    /// An idle proven connection, else a new one proven within `wait` (`/health` every 100 ms while nothing answers).
    fn connection(&self, home: &Home, wait: Duration) -> Result<Conn, Fail> {
        let port = daemon::effective_port(home, &settings::load_from_env(&home.dir).settings).map_err(Fail::NoHome)?;
        let until = Instant::now() + wait;
        let mut unproven = false;
        loop {
            let token = auth::read_token(&home.dir).ok();
            if let Some(t) = &token {
                let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
                while let Some(c) = idle.pop() {
                    if c.port == port && c.token == *t && c.reusable() {
                        return Ok(c);
                    }
                }
            }
            let start = Instant::now();
            if let Ok(s) = client::connect(port, start + POLL) {
                match client::prove(&s, port, token.as_deref(), (start + Duration::from_secs(1)).min(until.max(start + POLL))) {
                    Probe::Ok(h) if h.api != daemon::API => return Err(Fail::OtherApi),
                    Probe::Ok(h) => {
                        if h.version != daemon::VERSION {
                            self.forward_lists.store(true, Ordering::SeqCst);
                        }
                        return Ok(Conn { s, port, token: token.unwrap_or_default(), used: Instant::now() });
                    }
                    Probe::WrongProof(_) if token.is_some() => return Err(Fail::NotProven(port)),
                    // no token yet: the session-start hook may still be writing it
                    Probe::WrongProof(_) => unproven = true,
                    Probe::NoAnswer(_) => {}
                }
            }
            let now = Instant::now();
            if now >= until {
                return Err(if unproven { Fail::NotProven(port) } else { Fail::NoDaemon });
            }
            std::thread::sleep((start + POLL).saturating_duration_since(now).min(until - now));
        }
    }
}

/// Reads standard input until its end; each line is handled on its own thread and its answers written as lines.
/// At the end it returns at once: requests still in flight end with the process (their host is gone).
pub fn run(host: Host, home: Result<Home, String>) {
    let relay = Arc::new(Relay::new(host, home));
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let emit = |out: &Mutex<std::io::Stdout>, v: &Value| {
        let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(o, "{v}");
        let _ = o.flush();
    };
    let mut input = std::io::stdin().lock();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if !matches!((&mut input).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf), Ok(n) if n > 0) {
            return;
        }
        if buf.len() > MAX_LINE && buf.last() != Some(&b'\n') {
            emit(&out, &rpc_error(Value::Null, -32600, "Invalid Request: the line is longer than 16 MiB"));
            loop {
                buf.clear();
                match (&mut input).take(1 << 20).read_until(b'\n', &mut buf) {
                    Ok(n) if n > 0 && buf.last() == Some(&b'\n') => break,
                    Ok(n) if n > 0 => {}
                    _ => return,
                }
            }
            continue;
        }
        let line = buf.trim_ascii().to_vec();
        if line.is_empty() {
            continue;
        }
        let (relay, out) = (relay.clone(), out.clone());
        std::thread::spawn(move || {
            for v in relay.handle(&line) {
                emit(&out, &v);
            }
        });
    }
}
