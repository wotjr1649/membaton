//! The stdio MCP relay `membaton mcp-relay --host <claude|codex>` (0003 spec section 4, U53): newline-delimited
//! JSON-RPC on standard input and output, requests handled concurrently. `server/discover` and `tools/list` are
//! answered from the tool definitions compiled into this exe; every other message is one POST to the daemon's `/mcp`
//! on a keep-alive connection that first carried a `/health` proof. Nothing is ever resent, and the relay never
//! starts the daemon. Standard output carries only MCP messages; causes go to standard error and `hook.log`.
//! Bounds, the output queue and cancellation: 0016 spec section 8.

use crate::client::{self, Probe};
use crate::daemon::{self, Home};
use crate::scope::Host;
use crate::{auth, hookcli, hooklog, mcp, proc, settings};
use rmcp::model::ProtocolVersion;
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const NO_DAEMON: i64 = -32001;
pub const NOT_PROVEN: i64 = -32002;
pub const OTHER_API: i64 = -32003;
pub const NO_HOME: i64 = -32004;
pub const AFTER_SEND: i64 = -32005;
pub const BUSY: i64 = -32006;
const BUSY_MESSAGE: &str = "MemBaton's relay is busy (16 requests in flight); try again.";
/// A worker panicked: whether its request was sent is unknown.
pub const PANICKED: i64 = -32007;
const PANICKED_MESSAGE: &str = "MemBaton's relay failed on this request; try again.";
/// Forwarded messages in flight, requests and notifications.
const SLOTS: usize = 16;
/// Idle proven connections kept for reuse.
const MAX_IDLE: usize = 4;
/// Answers waiting for the writer.
const QUEUE: usize = 64;
/// One write to standard output blocked this long ends the relay.
const WRITE_LIMIT: Duration = Duration::from_secs(60);
const FULL: &str = "output queue is full; ending relay";
const BLOCKED: &str = "output blocked for 60 s; ending relay";
/// Log lines waiting for the logger thread; more are dropped and counted.
const LOG_QUEUE: usize = 256;
/// `server/discover` requests waiting for the local thread.
const LOCAL_QUEUE: usize = 16;
/// How long ending the relay gives the logger to write its line.
const LAST_LOG: Duration = Duration::from_secs(1);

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
    s: Arc<TcpStream>,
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

/// A forwarded request from its input line until its answer is written or discarded.
struct Flight {
    seq: u64,
    /// The request's id as JSON text.
    id: String,
    cancelled: bool,
    /// The writer began writing its answer: a cancellation no longer applies.
    writing: bool,
    /// The request's socket, only until its answer is read.
    socket: Option<Arc<TcpStream>>,
}

/// What the reader does with one input line.
enum Line {
    /// Answered by the relay itself.
    Answer(Vec<Value>),
    /// A local `server/discover` (it reads the settings): its id and `_meta` version, for the local thread.
    Discover(Value, Option<String>),
    /// Forwarded: the message, its line and its id (none for a notification).
    Forward(Value, String, Option<Value>),
}

/// An answer for the writer: `Some` names the forwarded request it belongs to; its failure line, if any, is logged
/// only when the writer begins writing it.
type Out = (Option<u64>, Vec<Value>, Option<String>);

/// One line for the logger thread: `hook.log`'s `what` and cause, also to standard error when `stderr`; `done` hears
/// when it was written. An empty cause writes nothing (a flush).
struct LogLine {
    what: &'static str,
    cause: String,
    stderr: bool,
    done: Option<mpsc::Sender<()>>,
}

/// Returns its worker's slot and, after a panic, answers its request with an error (the writer drops it when the
/// request was cancelled) or logs its dropped notification.
struct Worker {
    relay: Arc<Relay>,
    tx: mpsc::SyncSender<Out>,
    seq: Option<u64>,
    id: Option<Value>,
    method: String,
    done: bool,
}

impl Worker {
    fn complete(&mut self) {
        self.done = true;
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let key = self.seq.and(self.id.as_ref()).map_or_else(|| self.method.clone(), Value::to_string);
        if !self.done {
            match self.id.take() {
                Some(id) => {
                    let _ = self.tx.send((self.seq, vec![rpc_error(id, PANICKED, PANICKED_MESSAGE)], None));
                }
                None => self.relay.log(&format!("notification dropped: {}: {PANICKED_MESSAGE}", self.method)),
            }
        }
        self.relay.slots.fetch_sub(1, Ordering::SeqCst);
        self.relay.trace(&format!("done {key}"));
    }
}

pub struct Relay {
    home: Result<Home, String>,
    /// `X-MemBaton-Host-Process`, only for Claude (U56).
    header: Option<String>,
    /// The version the relay answered `server/discover` with, or a forwarded `initialize` negotiated.
    protocol: Mutex<Option<String>>,
    /// A proof showed a daemon of another version: `server/discover` and `tools/list` are forwarded.
    forward_lists: AtomicBool,
    idle: Mutex<Vec<Conn>>,
    /// Forwarded messages in flight, at most `SLOTS`.
    slots: AtomicUsize,
    /// Forwarded requests in input order; its own lock, never held while writing.
    flights: Mutex<Vec<Flight>>,
    seq: AtomicU64,
    /// Lines for the logger thread, the one writer of `hook.log` and standard error.
    log_tx: mpsc::SyncSender<LogLine>,
    /// Log lines dropped since the logger last wrote one.
    dropped: Arc<AtomicUsize>,
    /// Debug builds, test home: the home, for the test switches.
    test: Option<PathBuf>,
    /// Debug builds, test home with `test-relay-trace`: steps logged as `mcp-relay-test`.
    traced: bool,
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
        // only the process that the hook registers by, so that a Claude inside a Claude that registered nothing binds no outer session
        // (0046 spec 4); without one, the nearest ancestor, so that Claude's rule still decides
        let header = hookcli::claude_host(&walk).or(walk.first()).map(|a| proc::host_process_header(std::slice::from_ref(a)));
        let test = home.as_ref().ok().filter(|h| cfg!(debug_assertions) && h.test).map(|h| h.dir.clone());
        let (log_tx, lines) = mpsc::sync_channel::<LogLine>(LOG_QUEUE);
        let dropped = Arc::new(AtomicUsize::new(0));
        {
            let (dir, dropped, test) = (home.as_ref().ok().map(|h| h.dir.clone()), dropped.clone(), test.clone());
            std::thread::spawn(move || {
                for l in lines {
                    hold(&test, "test-relay-log-hold");
                    if let Some(dir) = &dir {
                        let n = dropped.swap(0, Ordering::SeqCst);
                        if n > 0 {
                            hooklog::append(dir, host.as_str(), "mcp-relay", &format!("{n} log lines dropped"));
                        }
                        if !l.cause.is_empty() {
                            hooklog::append(dir, host.as_str(), l.what, &l.cause);
                        }
                    }
                    if l.stderr && !l.cause.is_empty() {
                        let _ = writeln!(std::io::stderr(), "membaton mcp-relay: {}", l.cause);
                    }
                    if let Some(d) = l.done {
                        let _ = d.send(());
                    }
                }
            });
        }
        let traced = test.as_ref().is_some_and(|d| d.join("test-relay-trace").exists());
        let r = Relay {
            log_tx,
            dropped,
            test,
            traced,
            home,
            header,
            protocol: Mutex::new(None),
            forward_lists: AtomicBool::new(false),
            idle: Mutex::new(Vec::new()),
            slots: AtomicUsize::new(0),
            flights: Mutex::new(Vec::new()),
            seq: AtomicU64::new(0),
        };
        if host == Host::Claude && r.header.is_none() {
            // the daemon cannot bind the calls then (scope-session.md); they fail as session_not_registered
            r.log("the ancestor processes cannot be determined");
        }
        r
    }

    /// `hook.log` and standard error through the logger thread, never waiting: a line its queue has no room for is
    /// dropped and counted.
    fn log(&self, cause: &str) {
        self.send_log(LogLine { what: "mcp-relay", cause: cause.to_string(), stderr: true, done: None });
    }

    fn send_log(&self, l: LogLine) {
        if self.log_tx.try_send(l).is_err() {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Debug builds, test home with `test-relay-trace`: one step for a test to wait on.
    fn trace(&self, step: &str) {
        if self.traced {
            self.send_log(LogLine { what: "mcp-relay-test", cause: step.to_string(), stderr: false, done: None });
        }
    }

    /// Hands `l` to the logger and gives it at most `LAST_LOG` to write it.
    fn last_log(&self, cause: &str) {
        let (done, written) = mpsc::channel();
        self.send_log(LogLine { what: "mcp-relay", cause: cause.to_string(), stderr: true, done: Some(done) });
        let _ = written.recv_timeout(LAST_LOG);
    }

    /// One input line: the relay's own answers, or a message to forward.
    fn read_line(&self, line: &[u8]) -> Line {
        let parsed = std::str::from_utf8(line).map_err(|e| e.to_string()).and_then(|t| Ok((t, serde_json::from_str::<Value>(t).map_err(|e| e.to_string())?)));
        let (line, msg) = match parsed {
            Ok(v) => v,
            Err(e) => return Line::Answer(vec![rpc_error(Value::Null, -32700, &format!("Parse error: {e}"))]),
        };
        if !msg.is_object() {
            return Line::Answer(vec![rpc_error(Value::Null, -32600, "Invalid Request: not a JSON object")]);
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
                return Line::Answer(vec![self.refuse(id.clone(), p)]);
            }
            let local = match method {
                // its version is kept by the local thread once it has made the answer, before it waits for output room:
                // a busy refusal keeps nothing
                "server/discover" if let Some(id) = &id => return Line::Discover(id.clone(), meta.map(String::from)),
                "tools/list" => Some(mcp::tools_list_result(meta.map(String::from).or_else(|| self.protocol()).as_deref())),
                _ => None,
            };
            if let (Some(result), Some(id)) = (local, &id) {
                return Line::Answer(vec![json!({"jsonrpc": "2.0", "id": id, "result": result})]);
            }
        }
        Line::Forward(msg, line.to_string(), id)
    }

    /// The local thread's answer to `server/discover`.
    fn discover(&self, id: Value, meta: Option<&str>) -> Value {
        self.trace(&format!("discover {id}"));
        hold(&self.test, "test-relay-settings-hold");
        json!({"jsonrpc": "2.0", "id": id, "result": mcp::discover_result(meta, self.home.as_ref().ok().map(|h| h.dir.as_path()))})
    }

    fn cancelled(&self, seq: u64) -> bool {
        self.flights().iter().any(|f| f.seq == seq && f.cancelled)
    }

    /// The answers to a forwarded message, in order, and a request's failure line; none for a cancelled request.
    fn forwarded(&self, msg: &Value, line: &str, id: Option<Value>, seq: Option<u64>) -> (Vec<Value>, Option<String>) {
        if self.test.as_ref().is_some_and(|d| d.join("test-relay-panic").exists()) {
            panic!("test-relay-panic");
        }
        let method = msg["method"].as_str().unwrap_or("");
        let meta = msg.pointer(META_VERSION).and_then(Value::as_str);
        let r = self.forward(msg, line, seq, id.is_some());
        if seq.is_some_and(|q| self.cancelled(q)) {
            return (Vec::new(), None);
        }
        match r {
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
                (out, None)
            }
            Err(f) => match id {
                // held with the answer: a cancelled request logs no failure
                Some(i) => (vec![rpc_error(i, f.code(), &f.message())], Some(format!("{method}: {}", f.message()))),
                None => {
                    self.log(&format!("notification dropped: {method}: {}", f.message()));
                    (Vec::new(), None)
                }
            },
        }
    }

    /// The local path's -32022, recorded as one `mcp-refused` hook.log line (spec 10.3).
    fn refuse(&self, id: Value, requested: &str) -> Value {
        self.send_log(LogLine { what: "mcp-refused", cause: mcp::refusal_cause(requested).to_string(), stderr: false, done: None });
        unsupported(id, requested)
    }

    fn protocol(&self) -> Option<String> {
        self.protocol.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// One POST of the message on a proven connection; `seq` names a request in flight, which owns the socket until
    /// its answer is read. A request cancelled before its send sends nothing, and a cancelled one gets no answer.
    fn forward(&self, msg: &Value, body: &str, seq: Option<u64>, request: bool) -> Result<Vec<Value>, Fail> {
        let home = self.home.as_ref().map_err(|e| Fail::NoHome(e.clone()))?;
        let mut conn = self.connection(home, if request { REQUEST_WAIT } else { NOTIFICATION_WAIT })?;
        if let Some(q) = seq
            && !self.attach(q, &conn.s)
        {
            // cancelled: the connection is dropped unused
            return Ok(Vec::new());
        }
        // the local path, proven to a daemon of this version: an unsupported _meta version is refused unsent
        if request
            && !self.forward_lists.load(Ordering::SeqCst)
            && let Some(p) = msg.pointer(META_VERSION).and_then(Value::as_str).filter(|p| !mcp::is_supported(p))
        {
            if seq.is_none_or(|q| self.detach(q)) {
                self.park(conn);
            }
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
        let r = client::exchange(&conn.s, conn.port, "POST", "/mcp", &h, body.as_bytes(), Instant::now() + EXCHANGE);
        if !seq.is_none_or(|q| self.detach(q)) {
            // cancelled meanwhile: its socket may be shut down; no answer
            return Ok(Vec::new());
        }
        let r = r.map_err(|e| Fail::AfterSend(format!("the request failed: {e}")))?;
        if !r.header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close")) {
            conn.used = Instant::now();
            self.park(conn);
        }
        let text = r.text();
        let out = match r.status {
            202 => Vec::new(),
            200 if r.header("content-type").is_some_and(|c| c.starts_with("text/event-stream")) => {
                text.lines().filter_map(|l| l.strip_prefix("data:")).filter_map(|d| serde_json::from_str(d.trim()).ok()).collect()
            }
            200 => match serde_json::from_str(&text) {
                Ok(Value::Array(a)) => a,
                Ok(v) => vec![v],
                Err(e) => return Err(Fail::AfterSend(format!("the answer is not JSON: {e}"))),
            },
            s if !(200..300).contains(&s) && let Some(error) = rpc_error_body(&text) => {
                // spec 10.4: the daemon's own JSON-RPC error, under the host's id; a notification gets nothing
                if request { vec![json!({"jsonrpc": "2.0", "id": msg["id"], "error": error})] } else { Vec::new() }
            }
            s => return Err(Fail::AfterSend(format!("HTTP {s}: {}", text.chars().take(200).collect::<String>()))),
        };
        // every request ends: a reply that carried no result or error for its id is a failure after the send
        if request && !out.iter().any(|o| o.get("id") == msg.get("id") && (o.get("result").is_some() || o.get("error").is_some())) {
            return Err(Fail::AfterSend(format!("HTTP {}: no answer for this request", r.status)));
        }
        Ok(out)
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
                        return Ok(Conn { s: Arc::new(s), port, token: token.unwrap_or_default(), used: Instant::now() });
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

impl Relay {
    /// Back to the idle list: expired connections are dropped first, and this one when `MAX_IDLE` remain.
    fn park(&self, conn: Conn) {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        idle.retain(|c| c.used.elapsed() < IDLE);
        if idle.len() < MAX_IDLE {
            idle.push(conn);
        }
    }

    /// A slot for one forwarded message; false when `SLOTS` are in flight.
    fn take_slot(&self) -> bool {
        self.slots.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < SLOTS).then_some(n + 1)).is_ok()
    }

    fn flights(&self) -> MutexGuard<'_, Vec<Flight>> {
        self.flights.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Registers a forwarded request before its worker starts.
    fn register(&self, id: &Value) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        self.flights().push(Flight { seq, id: id.to_string(), cancelled: false, writing: false, socket: None });
        seq
    }

    /// `notifications/cancelled` for `id`: each request with that id in flight is marked and its socket shut down,
    /// unless its answer is being written. False when no such request is in flight.
    fn cancel(&self, id: &Value) -> bool {
        let id = id.to_string();
        let mut found = false;
        for f in self.flights().iter_mut().filter(|f| f.id == id) {
            found = true;
            if !f.writing {
                f.cancelled = true;
                if let Some(s) = f.socket.take() {
                    let _ = s.shutdown(Shutdown::Both);
                }
            }
        }
        found
    }

    /// The worker got its connection: false when its request was cancelled; else the request owns the socket.
    fn attach(&self, seq: u64, s: &Arc<TcpStream>) -> bool {
        let mut flights = self.flights();
        let Some(f) = flights.iter_mut().find(|f| f.seq == seq) else { return true };
        if !f.cancelled {
            f.socket = Some(s.clone());
        }
        !f.cancelled
    }

    /// The answer was read: the request gives up its socket. False when it was cancelled.
    fn detach(&self, seq: u64) -> bool {
        let mut flights = self.flights();
        let Some(f) = flights.iter_mut().find(|f| f.seq == seq) else { return true };
        f.socket = None;
        !f.cancelled
    }

    /// The writer, right before writing a request's answer: false (the answer discarded) when it was cancelled.
    fn begin_write(&self, seq: u64) -> bool {
        let mut flights = self.flights();
        let Some(i) = flights.iter().position(|f| f.seq == seq) else { return true };
        if flights[i].cancelled {
            flights.remove(i);
            return false;
        }
        flights[i].writing = true;
        true
    }

    fn finish(&self, seq: u64) {
        self.flights().retain(|f| f.seq != seq);
    }

    /// The watchdog's limit; debug builds, test home: `test-relay-write-limit-ms` sets it for its test.
    fn write_limit(&self) -> Duration {
        let ms = self.test.as_ref().and_then(|d| std::fs::read_to_string(d.join("test-relay-write-limit-ms")).ok()).and_then(|s| s.trim().parse().ok());
        ms.map_or(WRITE_LIMIT, Duration::from_millis)
    }

    /// Debug builds, test home with `test-relay-watchdog-hold`: the watchdog, having seen write `generation` past its
    /// limit, says so in `test-relay-watchdog-saw-<generation>` and waits for `test-relay-watchdog-go-<generation>`
    /// before it decides.
    fn watchdog_pause(&self, generation: u64) {
        let Some(d) = self.test.as_ref().filter(|d| d.join("test-relay-watchdog-hold").exists()) else { return };
        let _ = std::fs::write(d.join(format!("test-relay-watchdog-saw-{generation}")), "");
        while !d.join(format!("test-relay-watchdog-go-{generation}")).exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Ends the relay and so its transport, never waiting for its log line past `LAST_LOG` (best effort).
    fn end(&self, cause: &str) -> ! {
        self.last_log(cause);
        std::process::exit(1)
    }
}

/// Debug builds, test home: waits while the switch file `name` exists.
fn hold(test: &Option<PathBuf>, name: &str) {
    if let Some(d) = test {
        while d.join(name).exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Reads standard input until its end; each forwarded line is handled on its own thread, at most `SLOTS` at once, and
/// one writer thread writes the answers as lines. The reader never waits for output: an answer of its own that finds
/// the queue full ends the relay, as a write blocked for `WRITE_LIMIT` does through the watchdog. At the end it
/// returns at once: requests still in flight end with the process (their host is gone).
pub fn run(host: Host, home: Result<Home, String>) {
    let relay = Arc::new(Relay::new(host, home));
    let (tx, rx) = mpsc::sync_channel::<Out>(QUEUE);
    // a panic's report goes to the logger, never straight to standard error, which the host may not read
    {
        let relay = relay.clone();
        std::panic::set_hook(Box::new(move |info| relay.log(&format!("panic: {info}"))));
    }
    // the write in progress: its generation and start; the lock is never held over stdout I/O
    let writing = Arc::new(Mutex::new(None::<(u64, Instant)>));
    let lock = |w: &Mutex<Option<(u64, Instant)>>| *w.lock().unwrap_or_else(|e| e.into_inner());
    {
        let (relay, writing) = (relay.clone(), writing.clone());
        std::thread::spawn(move || {
            let mut o = std::io::stdout().lock();
            let mut generation = 0;
            for (seq, lines, failure) in rx {
                if seq.is_some_and(|q| !relay.begin_write(q)) {
                    continue;
                }
                if let Some(l) = failure {
                    relay.log(&l);
                }
                generation += 1;
                *writing.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, Instant::now()));
                for v in &lines {
                    let _ = writeln!(o, "{v}");
                }
                let _ = o.flush();
                *writing.lock().unwrap_or_else(|e| e.into_inner()) = None;
                if let Some(q) = seq {
                    relay.finish(q);
                }
            }
        });
    }
    {
        let (relay, writing) = (relay.clone(), writing.clone());
        let limit = relay.write_limit();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep((limit / 10).min(Duration::from_secs(1)));
                let seen = lock(&writing);
                if let Some((generation, began)) = seen
                    && began.elapsed() >= limit
                {
                    relay.watchdog_pause(generation);
                    // only the write it saw begin, still running
                    if lock(&writing) == seen {
                        relay.end(BLOCKED);
                    }
                }
            }
        });
    }
    let (local_tx, local_rx) = mpsc::sync_channel::<(Value, Option<String>)>(LOCAL_QUEUE);
    {
        let (relay, tx) = (relay.clone(), tx.clone());
        std::thread::spawn(move || {
            for (id, meta) in local_rx {
                let answer = relay.discover(id, meta.as_deref());
                if let Some(p) = meta.filter(|p| mcp::is_supported(p)) {
                    *relay.protocol.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
                }
                let _ = tx.send((None, vec![answer], None));
            }
        });
    }
    let queue = |v: Vec<Value>| {
        if let Err(TrySendError::Full(_)) = tx.try_send((None, v, None)) {
            relay.end(FULL);
        }
    };
    let mut input = std::io::stdin().lock();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if !matches!((&mut input).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf), Ok(n) if n > 0) {
            // the log lines already handed over, at most `LAST_LOG`
            relay.last_log("");
            return;
        }
        if buf.len() > MAX_LINE && buf.last() != Some(&b'\n') {
            queue(vec![rpc_error(Value::Null, -32600, "Invalid Request: the line is longer than 16 MiB")]);
            loop {
                buf.clear();
                match (&mut input).take(1 << 20).read_until(b'\n', &mut buf) {
                    Ok(n) if n > 0 && buf.last() == Some(&b'\n') => break,
                    Ok(n) if n > 0 => {}
                    _ => {
                        relay.last_log("");
                        return;
                    }
                }
            }
            continue;
        }
        let line = buf.trim_ascii().to_vec();
        if line.is_empty() {
            continue;
        }
        let (msg, line, id) = match relay.read_line(&line) {
            Line::Answer(a) => {
                queue(a);
                continue;
            }
            Line::Discover(id, meta) => {
                if let Err(TrySendError::Full((id, _))) = local_tx.try_send((id, meta)) {
                    queue(vec![rpc_error(id, BUSY, BUSY_MESSAGE)]);
                }
                continue;
            }
            Line::Forward(msg, line, id) => (msg, line, id),
        };
        let method = msg["method"].as_str().unwrap_or("");
        // for a request in flight: not forwarded; an unknown or finished id goes on as any notification
        if method == "notifications/cancelled" && msg.pointer("/params/requestId").is_some_and(|r| relay.cancel(r)) {
            continue;
        }
        if !relay.take_slot() {
            match id {
                Some(id) => queue(vec![rpc_error(id, BUSY, BUSY_MESSAGE)]),
                None => relay.log(&format!("notification dropped: {method}: {BUSY_MESSAGE}")),
            }
            continue;
        }
        let seq = id.as_ref().map(|id| relay.register(id));
        let mut w = Worker { relay: relay.clone(), tx: tx.clone(), seq, id, method: method.to_string(), done: false };
        std::thread::spawn(move || {
            // debug builds, test home: a slot taken, before the wait for a connection starts
            w.relay.trace(&format!("slot {method}", method = w.method));
            hold(&w.relay.test, "test-relay-slot-hold");
            let (out, failure) = w.relay.forwarded(&msg, &line, w.id.clone(), seq);
            if out.is_empty() {
                if let Some(q) = seq {
                    w.relay.finish(q);
                }
            } else {
                // waits for room, keeping the slot
                let _ = w.tx.send((seq, out, failure));
                if let Some(id) = &w.id {
                    w.relay.trace(&format!("queued {id}"));
                }
            }
            w.complete();
        });
    }
}
