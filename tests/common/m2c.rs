//! Shared pieces of the M2c tests: one command builder, a daemon guard, a run helper with a time
//! limit and fake listeners.
use super::TempDir;
use membaton::daemon::{self, LockState};
use membaton::{auth, proc};
use serde_json::json;
use std::cell::Cell;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub use super::harness::{TOKEN, free_port};

pub const EXE: &str = env!("CARGO_BIN_EXE_membaton");

/// A temporary MemBaton home with a free `daemon.port` and, if asked, the test token.
pub struct TestHome {
    pub dir: TempDir,
    pub port: u16,
}

impl TestHome {
    pub fn new(token: bool) -> TestHome {
        TestHome::on_port(free_port(), token)
    }

    pub fn on_port(port: u16, token: bool) -> TestHome {
        let dir = TempDir::new("m2c");
        if token {
            std::fs::write(dir.path().join("token"), TOKEN).unwrap();
        }
        std::fs::write(dir.path().join("settings.json"), json!({"daemon": {"port": port}}).to_string()).unwrap();
        TestHome { dir, port }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn home(&self) -> daemon::Home {
        daemon::Home { dir: self.path().to_path_buf(), test: true }
    }

    pub fn lock(&self) -> LockState {
        daemon::read_lock(self.path()).unwrap()
    }

    /// The text of `logs/hook.log`, empty when there is none.
    pub fn log(&self) -> String {
        read_log(self.path())
    }
}

/// The test home's running daemon recorded for the breakaway script (0016 plan, Breakaway script): one the Secondary
/// Logon service started (an elevated test's unelevated start) is in none of the script's jobs.
pub fn record_daemon(h: &TestHome) {
    if let LockState::Running { pid, .. } = h.lock() {
        proc::record_left_job(pid);
    }
}

pub fn read_log(home: &Path) -> String {
    std::fs::read_to_string(home.join("logs").join("hook.log")).unwrap_or_default()
}

/// The last `hook.log` line must read `<UTC ISO time> <host> <what> <cause containing needle>`.
pub fn assert_last_log(log: &str, host: &str, what: &str, needle: &str) {
    let line = log.lines().last().unwrap_or_else(|| panic!("hook.log is empty"));
    let mut p = line.splitn(4, ' ');
    let (t, h, w, cause) = (p.next().unwrap(), p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
    let b = t.as_bytes();
    // fixed messages: a failing line may hold what the check forbids
    assert!(t.len() == 20 && b[4] == b'-' && b[10] == b'T' && b[13] == b':' && t.ends_with('Z'), "the last hook.log line starts with a UTC ISO time");
    assert!(h == host && w == what, "the last hook.log line names the expected host and event");
    assert!(cause.contains(needle), "the last hook.log line has the expected cause");
    assert!(!line.contains(TOKEN) && !line.contains("mcp1."), "no credential in the last hook.log line");
}

/// Environment variables every test command starts without.
pub const SCRUBBED: [&str; 9] = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "all_proxy", "no_proxy", "CLAUDE_PROJECT_DIR"];

/// The one command builder: MEMBATON_TEST_HOME set, proxy variables and CLAUDE_PROJECT_DIR removed.
pub fn command(program: impl AsRef<std::ffi::OsStr>, home: &Path) -> Command {
    let mut c = Command::new(program);
    for n in SCRUBBED {
        c.env_remove(n);
    }
    c.env(daemon::TEST_HOME_VAR, home);
    c
}

pub fn membaton(home: &Path) -> Command {
    command(EXE, home)
}

/// Close the only reader before supplying stdin, so no output can reach it.
pub fn closed_stdout(mut cmd: Command, input: &[u8]) {
    use std::io::Write;
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    drop(child.stdout.take().unwrap());
    child.stdin.take().unwrap().write_all(input).unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            return;
        }
        if start.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("hook did not exit after its output pipe closed");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub struct Out {
    pub pid: u32,
    /// The creation time read right after the spawn (None if the process was already gone).
    pub ctime: Option<i64>,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Until the process ended.
    pub elapsed: Duration,
}

/// Runs `c` with `stdin`, panics when it does not end within `limit` or when a pipe stays open after
/// it ended (a child that inherited the pipe).
pub fn run(mut c: Command, stdin: &[u8], limit: Duration) -> Out {
    let t0 = Instant::now();
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let pid = child.id();
    let ctime = proc::creation_time(i64::from(pid));
    let mut si = child.stdin.take().unwrap();
    let data = stdin.to_vec();
    std::thread::spawn(move || {
        let _ = si.write_all(&data);
    });
    let (tx, rx) = mpsc::channel();
    let mut pipes: Vec<Box<dyn Read + Send>> = vec![Box::new(child.stdout.take().unwrap()), Box::new(child.stderr.take().unwrap())];
    for (i, mut p) in pipes.drain(..).enumerate() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = p.read_to_end(&mut v);
            let _ = tx.send((i, v));
        });
    }
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if t0.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the command did not end within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let elapsed = t0.elapsed();
    let mut texts = [String::new(), String::new()];
    for _ in 0..2 {
        let (i, v) = rx.recv_timeout(Duration::from_secs(10)).expect("a pipe stayed open after the process ended (inherited by a child?)");
        texts[i] = String::from_utf8_lossy(&v).into_owned();
    }
    let [stdout, stderr] = texts;
    Out { pid, ctime, code: status.code(), stdout, stderr, elapsed }
}

pub fn run_short(c: Command) -> Out {
    run(c, b"", Duration::from_secs(30))
}

/// Ensures a daemon a test may have caused does not outlive it. Declare it after the temporary home
/// so it drops first; call `mark` when a start may have happened.
pub struct Guard {
    home: PathBuf,
    marked: Cell<bool>,
}

impl Guard {
    pub fn new(home: &Path) -> Guard {
        Guard { home: home.to_path_buf(), marked: Cell::new(false) }
    }

    pub fn mark(&self) {
        self.marked.set(true);
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.marked.get() {
            return;
        }
        let state = || daemon::read_lock(&self.home).unwrap_or(LockState::Free);
        // a started daemon takes the lock first, once its process runs
        let until = Instant::now() + Duration::from_secs(10);
        while state() == LockState::Free && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        while state() == LockState::Starting && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        // the lock holder, identified (no newer than the first read, the lock still naming it) and held open to its end, so
        // the end below cannot hit a reused pid
        let before = proc::now_ticks();
        let read = || daemon::read_lock(&self.home);
        let held = match membaton::upgrade::identify(before, &read, &proc::Process::open_to_end, &proc::Process::ctime) {
            membaton::upgrade::Daemon::Held(p) => Some(p),
            _ => None,
        };
        let stopped = membaton(&self.home).args(["daemon", "stop"]).output().is_ok_and(|o| o.status.success());
        if let Some(p) = held.as_ref().filter(|p| !stopped && !p.wait(Duration::ZERO)) {
            p.end();
        }
        // the lock is released before the process ends: wait for the process, so its files can be removed
        let until = Instant::now() + Duration::from_secs(5);
        while (state() != LockState::Free || held.as_ref().is_some_and(|p| !p.wait(Duration::ZERO))) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Every running process as (pid, parent pid), from one Toolhelp snapshot.
fn snapshot() -> Vec<(u32, u32)> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    let mut all = Vec::new();
    // SAFETY: the entry is zeroed with its size set; the snapshot handle is closed.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        assert!(!snap.is_null() && snap as isize != -1, "CreateToolhelp32Snapshot");
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            all.push((e.th32ProcessID, e.th32ParentProcessID));
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    all
}

/// The pids of running processes whose parent is one of `parents` and whose image is `image` (one Toolhelp snapshot).
pub fn children_running(parents: &[u32], image: &Path) -> Vec<u32> {
    let mut found: Vec<u32> = snapshot().into_iter().filter(|(_, parent)| parents.contains(parent)).map(|(pid, _)| pid).collect();
    found.retain(|&p| proc::image_path(i64::from(p)).is_some_and(|i| membaton::upgrade::same_file(Path::new(&i), image)));
    found
}

/// The descendants of `root` (pid and creation time; its handle held by the caller so the pid is not reused), each held
/// open so it can be ended through that handle, and the pids that could not be confirmed (to report, never to end).
pub fn descendants(root: u32, root_ctime: i64) -> (Vec<(u32, proc::Process)>, Vec<u32>) {
    confirmed_descendants(root, root_ctime, snapshot, |pid| {
        let h = proc::Process::open_to_end(pid)?;
        let c = h.ctime()?;
        Some((h, c))
    })
}

/// `descendants` over any process listing and opener. Each candidate of a first snapshot is pinned (opened, its creation
/// time read) before a second snapshot, so that snapshot's entry for a pinned pid is the pinned process's own; a candidate
/// is confirmed only when that entry names a held parent (the root or a confirmed one, parents first) created no later
/// than it. A pid reused between the first snapshot and its pin is then caught by its other parent or age.
pub fn confirmed_descendants<H>(root: u32, root_ctime: i64, snapshot: impl Fn() -> Vec<(u32, u32)>, pin: impl Fn(u32) -> Option<(H, i64)>) -> (Vec<(u32, H)>, Vec<u32>) {
    let first = snapshot();
    let (mut pinned, mut unpinned, mut next) = (Vec::new(), Vec::new(), vec![root]);
    while let Some(parent) = next.pop() {
        // one parent per pid in a snapshot: each is reached once
        for &(pid, _) in first.iter().filter(|(pid, p)| *p == parent && *pid != root) {
            next.push(pid);
            match pin(pid) {
                Some((h, c)) => pinned.push((pid, h, c)),
                None => unpinned.push(pid),
            }
        }
    }
    let parents: std::collections::HashMap<u32, u32> = snapshot().into_iter().collect();
    pinned.sort_by_key(|(_, _, c)| *c);
    // not pinned and still running: whose it is cannot be proven
    let (mut owned, mut out, mut unconfirmed) = (vec![(root, root_ctime)], Vec::new(), unpinned.into_iter().filter(|p| parents.contains_key(p)).collect::<Vec<_>>());
    for (pid, h, c) in pinned {
        // ended since its pin: nothing to end
        let Some(pp) = parents.get(&pid) else { continue };
        if owned.iter().any(|&(p, pc)| p == *pp && pc <= c) {
            owned.push((pid, c));
            out.push((pid, h));
        } else {
            unconfirmed.push(pid);
        }
    }
    (out, unconfirmed)
}

// ---- the elevated tests (0010 section 10) ----

/// Whether this test process runs elevated (`TokenElevationTypeFull`); otherwise prints that `test` skipped.
pub fn elevated_or_skip(test: &str) -> bool {
    let full = membaton::account::elevation_type().is_some_and(membaton::account::is_full);
    if !full {
        println!("{test}: skipped, this process is not elevated (TokenElevationTypeFull)");
    }
    full
}

/// Whether the process `pid` runs with an elevated token (`TokenElevation`).
pub fn process_elevated(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::TOKEN_QUERY;
    use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: both handles are checked and closed once.
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        assert!(!p.is_null(), "OpenProcess({pid}): {}", std::io::Error::last_os_error());
        let mut t = std::ptr::null_mut();
        let opened = OpenProcessToken(p, TOKEN_QUERY, &mut t) != 0;
        CloseHandle(p);
        assert!(opened, "OpenProcessToken({pid}): {}", std::io::Error::last_os_error());
        let e = membaton::account::token_elevated(t);
        CloseHandle(t);
        e.expect("TokenElevation")
    }
}

/// How many visible top-level windows belong to the process `pid`.
pub fn visible_windows(pid: u32) -> usize {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};
    unsafe extern "system" fn each(w: HWND, l: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: `l` points to the (pid, count) pair below, which outlives EnumWindows.
        unsafe {
            let s = &mut *(l as *mut (u32, usize));
            let mut p = 0u32;
            GetWindowThreadProcessId(w, &mut p);
            if p == s.0 && IsWindowVisible(w) != 0 {
                s.1 += 1;
            }
        }
        1
    }
    let mut s = (pid, 0usize);
    // SAFETY: the callback only reads its window and writes the pair.
    unsafe { EnumWindows(Some(each), (&raw mut s) as LPARAM) };
    s.1
}

// ---- fake listeners ----

pub enum Mode {
    /// Answers `/health` with a proof under another token.
    WrongProof,
    /// Answers `/health` with a recorded body whatever `c` is.
    Replay(String),
    /// Accepts and never answers.
    Stall,
    /// Knows the token and reports `api`; an authenticated `/admin/shutdown` is answered 200 and the
    /// listener closes.
    Knows { api: u64 },
    /// Knows the token like `Knows`; a hook POST is answered 200 with `body` after `delay_ms` (a slow daemon).
    Hook { api: u64, delay_ms: u64, body: String },
    /// Knows the token like `Knows`; a hook POST is answered 404 (a daemon without the route).
    NoRoute { api: u64 },
}

pub struct Listener {
    pub port: u16,
    seen: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Listener {
    pub fn start(mode: Mode) -> Listener {
        Listener::start_on(free_port(), mode)
    }

    pub fn start_on(port: u16, mode: Mode) -> Listener {
        let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
        l.set_nonblocking(true).unwrap();
        let (seen, stop) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)));
        let (s2, st2) = (seen.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut held = Vec::new(); // stalled connections stay open
            while !st2.load(Ordering::SeqCst) {
                let Ok((mut s, _)) = l.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                s.set_nonblocking(false).unwrap();
                let Some(req) = read_request(&mut s) else { continue };
                s2.lock().unwrap().push(req.clone());
                let first = req.lines().next().unwrap_or("").to_string();
                let c = first.split("c=").nth(1).and_then(|r| r.split(' ').next()).unwrap_or("").to_string();
                let (status, body) = match &mode {
                    Mode::Stall => {
                        held.push(s);
                        continue;
                    }
                    Mode::WrongProof if first.starts_with("GET /health") => (200, json!({"ok": true, "version": "0", "api": 1, "proof": "0".repeat(64)}).to_string()),
                    Mode::Replay(b) if first.starts_with("GET /health") => (200, b.clone()),
                    Mode::Hook { delay_ms, body, .. } if first.starts_with("POST /hook/") => {
                        std::thread::sleep(Duration::from_millis(*delay_ms));
                        (200, body.clone())
                    }
                    Mode::NoRoute { .. } if first.starts_with("POST /hook/") => (404, String::new()),
                    Mode::Hook { api, .. } | Mode::Knows { api } | Mode::NoRoute { api } if first.starts_with("GET /health") => (200, json!({"ok": true, "version": "0.0.1", "api": api, "proof": auth::health_proof(TOKEN, &c)}).to_string()),
                    Mode::Knows { .. } if first.starts_with("POST /admin/shutdown") && req.contains(&format!("Bearer {TOKEN}")) => {
                        write_response(&mut s, 200, "{\"ok\":true}");
                        return; // the listener closes
                    }
                    _ => (401, String::new()),
                };
                write_response(&mut s, status, &body);
            }
        });
        Listener { port, seen, stop, thread: Some(thread) }
    }

    /// The raw head and body of every request so far.
    pub fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    /// No request carried an Authorization header or the token's text.
    pub fn assert_no_token_sent(&self) {
        for r in self.requests() {
            assert!(!r.to_ascii_lowercase().contains("authorization") && !r.contains(TOKEN), "the listener received a credential");
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn read_request(s: &mut TcpStream) -> Option<String> {
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let len: usize = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))).unwrap_or(0);
            while buf.len() < end + 4 + len {
                let n = s.read(&mut chunk).ok()?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            return Some(String::from_utf8_lossy(&buf).into_owned());
        }
    }
}

fn write_response(s: &mut TcpStream, status: u16, body: &str) {
    let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}
