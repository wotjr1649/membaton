//! A real daemon over HTTP for the M2b tests: a temporary `MEMBATON_TEST_HOME` with a free
//! `daemon.port`, the master token, hook and MCP helpers, and fake "Claude" processes.
use super::TempDir;
use membaton::{auth, client, daemon, port, proc};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A port the product's exclusive bind takes now, not the default port, below Windows' dynamic range (49152 up, where
/// outgoing connections get theirs) and never handed out twice in this process. Starts at a per-process offset, so test
/// binaries run one after another rarely meet a port a former one's daemon still holds.
pub fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    const LOW: u32 = 20_000;
    const SPAN: u32 = 49_152 - LOW;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let base = std::process::id().wrapping_mul(7919) % SPAN;
    loop {
        let p = (LOW + (base + NEXT.fetch_add(1, Ordering::Relaxed)) % SPAN) as u16;
        if p != port::DEFAULT && port::bind_exclusive(p).is_ok() {
            return p;
        }
    }
}

/// A daemon child in its own home; it is killed and the home removed when this drops.
pub struct Env {
    pub dir: TempDir,
    pub port: u16,
    child: Child,
    vars: Vec<(String, std::ffi::OsString)>,
}

impl Env {
    pub fn start() -> Env {
        Env::start_with(json!({}))
    }

    /// `settings` is merged under the `daemon.port` the harness chooses.
    pub fn start_with(settings: Value) -> Env {
        Env::start_env(settings, &[])
    }

    /// `start_with`, with these variables set in the daemon's environment.
    pub fn start_env(settings: Value, vars: &[(&str, &std::ffi::OsStr)]) -> Env {
        let dir = TempDir::new("m2b");
        std::fs::write(dir.path().join("token"), format!("{TOKEN}\r\n")).unwrap();
        let port = free_port();
        let mut s = settings;
        s["daemon"] = json!({"port": port});
        std::fs::write(dir.path().join("settings.json"), s.to_string()).unwrap();
        // no harness test exercises git's limit: give its git 20 s, as `loaded_git` does in process
        std::fs::write(dir.path().join("test-git-timeout-ms"), "20000").unwrap();
        let vars: Vec<_> = vars.iter().map(|(k, v)| (k.to_string(), v.to_os_string())).collect();
        let child = spawn_daemon(dir.path(), &vars);
        let mut env = Env { dir, port, child, vars };
        env.wait_health().unwrap();
        env
    }

    /// Waits up to 15 seconds for `/health`; the time it took.
    fn wait_health(&mut self) -> Result<Duration, String> {
        let t0 = Instant::now();
        while client::health(self.port, TOKEN).is_err() {
            if let Some(s) = self.child.try_wait().unwrap() {
                return Err(format!("daemon exited during start: {s} after {:?}", t0.elapsed()));
            }
            if t0.elapsed() > Duration::from_secs(15) {
                return Err("daemon did not answer /health".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(t0.elapsed())
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Reaps the daemon child after it was killed from outside; its exit code.
    pub fn wait_exit(&mut self) -> Option<i32> {
        self.child.wait().ok().and_then(|s| s.code())
    }

    /// Starts a new daemon on the same home and port in place of the (ended) child; the start time,
    /// or the error with its timing when it did not come up.
    pub fn restart(&mut self) -> Result<Duration, String> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.child = spawn_daemon(self.dir.path(), &self.vars);
        self.wait_health()
    }

    /// Stops the daemon child (killed and reaped), so a test can change the database with no daemon running.
    pub fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// The daemon's extra environment for the next `restart`.
    pub fn set_vars(&mut self, vars: &[(&str, &str)]) {
        self.vars = vars.iter().map(|(k, v)| (k.to_string(), v.into())).collect();
    }

    pub fn db_path(&self) -> PathBuf {
        self.dir.path().join("membaton.db")
    }

    pub fn db(&self) -> Connection {
        Connection::open(self.db_path()).unwrap()
    }

    pub fn raw(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> client::Response {
        client::request(self.port, method, path, headers, body, Duration::from_secs(20)).unwrap()
    }

    /// POST to `/hook/<route>` with the master token; (status, JSON body).
    pub fn hook(&self, route: &str, body: &Value) -> (u16, Value) {
        let auth = format!("Bearer {TOKEN}");
        let r = self.raw("POST", &format!("/hook/{route}"), &[("Authorization", &auth), ("Content-Type", "application/json")], body.to_string().as_bytes());
        (r.status, r.json())
    }

    /// A 200 hook answer.
    pub fn hook_ok(&self, route: &str, body: &Value) -> Value {
        let (s, v) = self.hook(route, body);
        assert_eq!(s, 200, "{v}");
        v
    }

    /// A tools/call; (is_error, first text content). A JSON-RPC error counts as an error result.
    pub fn call(&self, era: Era, tool: &str, args: Value, header: Option<&str>, session: Option<&str>) -> (bool, String) {
        let r = self.mcp_post(Duration::from_secs(20), era, tool, args, header, session).unwrap();
        assert_eq!(r.status, 200, "{}", r.text());
        parse_call(&r)
    }

    /// A tools/call that reports a transport error (or a status other than 200) instead of panicking.
    pub fn try_call(&self, timeout: Duration, era: Era, tool: &str, args: Value, session: &str) -> Result<(bool, String), String> {
        let r = self.mcp_post(timeout, era, tool, args, None, Some(session)).map_err(|e| e.to_string())?;
        if r.status != 200 {
            return Err(format!("status {}: {}", r.status, r.text()));
        }
        Ok(parse_call(&r))
    }

    fn mcp_post(&self, timeout: Duration, era: Era, tool: &str, args: Value, header: Option<&str>, session: Option<&str>) -> std::io::Result<client::Response> {
        let mut meta = serde_json::Map::new();
        if let Some(s) = session {
            meta.insert("sessionId".into(), json!(s));
        }
        let version = match era {
            Era::Init => "2025-06-18",
            Era::Discover => {
                meta.insert("io.modelcontextprotocol/protocolVersion".into(), json!("2026-07-28"));
                meta.insert("io.modelcontextprotocol/clientInfo".into(), json!({"name": "m2b-test", "version": "1"}));
                meta.insert("io.modelcontextprotocol/clientCapabilities".into(), json!({}));
                "2026-07-28"
            }
        };
        let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": tool, "arguments": args, "_meta": meta}});
        let cred = format!("Bearer {}", auth::derive(TOKEN, auth::now_ms() + auth::DERIVED_LIFETIME_MS));
        let mut headers = vec![
            ("Authorization", cred.as_str()),
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("MCP-Protocol-Version", version),
        ];
        if era == Era::Discover {
            headers.push(("Mcp-Method", "tools/call"));
            headers.push(("Mcp-Name", tool));
        }
        if let Some(h) = header {
            headers.push(("X-MemBaton-Host-Process", h));
        }
        client::request(self.port, "POST", "/mcp", &headers, body.to_string().as_bytes(), timeout)
    }

    /// A tool call that must succeed; the text parsed as JSON.
    pub fn call_ok(&self, era: Era, tool: &str, args: Value, header: Option<&str>, session: Option<&str>) -> Value {
        let (err, text) = self.call(era, tool, args, header, session);
        assert!(!err, "{tool}: {text}");
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    }

    /// A JSON-RPC request without tool binding (initialize, tools/list).
    pub fn rpc(&self, body: &Value) -> Value {
        let cred = format!("Bearer {}", auth::derive(TOKEN, auth::now_ms() + auth::DERIVED_LIFETIME_MS));
        let headers = [("Authorization", cred.as_str()), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream"), ("MCP-Protocol-Version", "2025-06-18")];
        self.raw("POST", "/mcp", &headers, body.to_string().as_bytes()).json()
    }
}

fn parse_call(r: &client::Response) -> (bool, String) {
    let v = r.json();
    if v.get("error").is_some() {
        return (true, v["error"].to_string());
    }
    let text = v["result"]["content"][0]["text"].as_str().unwrap_or("").to_string();
    (v["result"]["isError"].as_bool().unwrap_or(false), text)
}

/// Set among a test's variables, the daemon's stderr goes to `daemon.stderr` in its home.
pub const STDERR_VAR: &str = "MEMBATON_HARNESS_STDERR";

fn spawn_daemon(home: &Path, vars: &[(String, std::ffi::OsString)]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_membaton"))
        .args(["daemon", "run"])
        .env(daemon::TEST_HOME_VAR, home)
        // the language rule as on a Korean system, whatever this machine's locale; a test may set another
        .env("MEMBATON_TEST_LOCALE", "ko-KR")
        // no proxy of the machine running the tests; a proxy test sets its markers in `vars`
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("NO_PROXY")
        .envs(vars.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // a test that keeps a failed run's evidence asks for the daemon's panics: a file in its home
        .stderr(match vars.iter().any(|(k, _)| k == STDERR_VAR) {
            true => Stdio::from(std::fs::OpenOptions::new().create(true).append(true).open(home.join("daemon.stderr")).unwrap()),
            false => Stdio::null(),
        })
        .spawn()
        .unwrap()
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Era {
    /// `initialize` era (2025-06-18, Codex's fallback).
    Init,
    /// `server/discover` era (2026-07-28).
    Discover,
}

/// A hook request body with the required fields.
pub fn hreq(host: &str, event: &str, session_id: &str, cwd: &Path) -> Value {
    json!({"host": host, "event": event, "session_id": session_id, "cwd": cwd.to_string_lossy()})
}

/// A child process standing in for a Claude process; killed (and reaped) on drop.
pub struct Fake(pub Child);

impl Fake {
    pub fn start() -> Fake {
        let c = Command::new("ping").args(["-n", "120", "127.0.0.1"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        Fake(c)
    }
    pub fn pid(&self) -> i64 {
        i64::from(self.0.id())
    }
    pub fn ctime(&self) -> i64 {
        proc::creation_time(self.pid()).expect("creation time of a live child")
    }
    /// The `<pid>.<creation time>` pair of the helper header.
    pub fn pair(&self) -> String {
        format!("{}.{}", self.pid(), self.ctime())
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A Claude session-start body for `project` with the fake process as the hook's parent.
pub fn claude_start(sid: &str, project: &Path, p: &Fake) -> Value {
    let mut b = hreq("claude", "session-start", sid, project);
    b["claude_project_dir"] = json!(project.to_string_lossy());
    b["host_pid"] = json!(p.pid());
    b["host_ctime"] = json!(p.ctime());
    b
}

pub fn count(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}
