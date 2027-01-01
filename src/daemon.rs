//! The daemon (spec sections 1 and 2): home, single-instance lock, port, and the HTTP server
//! with `/health`, `/admin/shutdown`, `/admin/summarizer/test`, the hooks and stateless MCP on `/mcp`.

use crate::core::Core;
use crate::hook::{self, HookRequest};
use crate::mcp::Mcp;
use crate::scope::Host;
use crate::{auth, git, port, settings, summarizer};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::json;
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The daemon API level reported by `/health`; `ensure` replaces a daemon whose `api` differs.
pub const API: u64 = 3;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const TEST_HOME_VAR: &str = "MEMBATON_TEST_HOME";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    pub dir: PathBuf,
    /// A test home (`--home` or `MEMBATON_TEST_HOME`, debug builds only).
    pub test: bool,
}

/// `--home` (a debug-only argument), else `MEMBATON_TEST_HOME` in debug builds, else
/// `<Known Folder Profile>\.membaton`.
pub fn resolve_home(arg: Option<PathBuf>) -> Result<Home, String> {
    if let Some(dir) = arg {
        return Ok(Home { dir, test: true });
    }
    if cfg!(debug_assertions)
        && let Some(dir) = std::env::var_os(TEST_HOME_VAR).filter(|v| !v.is_empty())
    {
        return Ok(Home { dir: dir.into(), test: true });
    }
    Ok(Home { dir: profile_dir()?.join(".membaton"), test: false })
}

/// The user profile folder through `SHGetKnownFolderPath(FOLDERID_Profile)`.
pub fn profile_dir() -> Result<PathBuf, String> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Profile, "Profile")
}

/// A Known Folder path (not taken from the environment).
pub fn known_folder(id: &windows_sys::core::GUID, name: &str) -> Result<PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: the returned string is read up to its terminator and freed with CoTaskMemFree.
    unsafe {
        let mut p = std::ptr::null_mut();
        let hr = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT as u32, std::ptr::null_mut(), &mut p);
        if hr < 0 {
            CoTaskMemFree(p as *const _);
            return Err(format!("SHGetKnownFolderPath({name}) failed: {hr:#x}"));
        }
        let n = (0..).take_while(|&i| *p.add(i) != 0).count();
        let path = std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, n));
        CoTaskMemFree(p as *const _);
        Ok(path.into())
    }
}

/// The stored `daemon.port`, else 43851 (U46); a test home without `daemon.port` is refused, because the default
/// port can be the real daemon's.
pub fn effective_port(home: &Home, s: &settings::Settings) -> Result<u16, String> {
    match s.daemon_port {
        Some(p) => Ok(p),
        None if home.test => Err(format!(
            "the test home {} has no daemon.port in settings.json; refusing to use the default port",
            home.dir.display()
        )),
        None => Ok(port::DEFAULT),
    }
}

// ---- single instance: daemon.lock ----

const LOCK_OFFSET: u32 = 4096;

pub fn lock_path(home: &Path) -> PathBuf {
    home.join("daemon.lock")
}

/// Exclusive lock on the one byte at offset 4096, failing at once when another handle holds it.
fn try_lock(f: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx};
    // SAFETY: a valid file handle and a zeroed OVERLAPPED carrying the offset.
    unsafe {
        let mut ov: windows_sys::Win32::System::IO::OVERLAPPED = std::mem::zeroed();
        ov.Anonymous.Anonymous.Offset = LOCK_OFFSET;
        LockFileEx(f.as_raw_handle(), LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, 0, 1, 0, &mut ov) != 0
    }
}

fn unlock(f: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
    // SAFETY: as in try_lock.
    unsafe {
        let mut ov: windows_sys::Win32::System::IO::OVERLAPPED = std::mem::zeroed();
        ov.Anonymous.Anonymous.Offset = LOCK_OFFSET;
        UnlockFileEx(f.as_raw_handle(), 0, 1, 0, &mut ov);
    }
}

/// Holds the lock byte of `path` (the file is created if absent, never truncated); `None` when another
/// handle holds it. The lock is released when the file is closed or the process ends.
pub fn hold(path: &Path) -> io::Result<Option<File>> {
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    Ok(try_lock(&f).then_some(f))
}

/// Whether another handle holds the lock byte of `path` (no file: free).
pub fn is_held(path: &Path) -> io::Result<bool> {
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if try_lock(&f) {
        unlock(&f);
        return Ok(false);
    }
    Ok(true)
}

/// The held lock; it is released when this is dropped or the process ends.
pub struct DaemonLock(File);

/// Takes the lock and truncates the file; `None` when another process holds it.
pub fn acquire(home: &Path) -> io::Result<Option<DaemonLock>> {
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lock_path(home))?;
    if !try_lock(&f) {
        return Ok(None);
    }
    f.set_len(0)?;
    Ok(Some(DaemonLock(f)))
}

impl DaemonLock {
    /// Writes `<pid>\n<port>\n` in ASCII from offset 0 in one write.
    pub fn publish(&self, pid: u32, port: u16) -> io::Result<()> {
        use std::os::windows::fs::FileExt;
        let text = format!("{pid}\n{port}\n");
        let n = self.0.seek_write(text.as_bytes(), 0)?;
        if n != text.len() {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "short write to daemon.lock"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockState {
    /// No daemon holds the lock; any content is stale.
    Free,
    /// The lock is held but the content is not complete yet.
    Starting,
    Running { pid: u32, port: u16 },
}

/// `<pid>\n<port>\n`; anything else (empty, no final newline, a missing port line) is `None`,
/// which a reader treats as a daemon still starting.
// reading: complete but malformed content also reads as starting; callers retry with a deadline.
pub fn parse_lock(content: &[u8]) -> Option<(u32, u16)> {
    let text = std::str::from_utf8(content).ok()?.strip_suffix('\n')?;
    let (pid, port) = text.split_once('\n')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (digits(pid) && digits(port)).then_some(())?;
    Some((pid.parse().ok()?, port.parse().ok()?))
}

/// Tests the lock byte; only while it is held are the pid and port trusted.
pub fn read_lock(home: &Path) -> io::Result<LockState> {
    use std::io::Read;
    let mut f = match File::open(lock_path(home)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(LockState::Free),
        Err(e) => return Err(e),
    };
    if try_lock(&f) {
        unlock(&f);
        return Ok(LockState::Free);
    }
    let mut buf = [0u8; 64]; // fewer than 4096 bytes, so the read never reaches the locked byte
    let mut len = 0;
    while len < buf.len() {
        match f.read(&mut buf[len..])? {
            0 => break,
            n => len += n,
        }
    }
    Ok(parse_lock(&buf[..len]).map_or(LockState::Starting, |(pid, port)| LockState::Running { pid, port }))
}

/// `read_lock`, retried while the daemon is starting, up to `wait`.
pub fn wait_lock(home: &Path, wait: Duration) -> Result<LockState, String> {
    let until = Instant::now() + wait;
    loop {
        match read_lock(home).map_err(|e| format!("cannot read {}: {e}", lock_path(home).display()))? {
            LockState::Starting if Instant::now() < until => std::thread::sleep(Duration::from_millis(100)),
            state => return Ok(state),
        }
    }
}

// ---- the server ----

/// The bind retry of a start; the upgrader's handoff passes 10 seconds (0003 spec section 7).
pub const BIND_RETRY: Duration = Duration::from_secs(1);
/// The exit code of a daemon whose bind was refused as in use (WSAEACCES 10013, WSAEADDRINUSE 10048).
pub const EXIT_BIND_REFUSED: i32 = 3;

/// Exclusive bind, retried for up to `retry`.
fn bind_with_retry(port: u16, retry: Duration) -> io::Result<std::net::TcpListener> {
    let until = Instant::now() + retry;
    loop {
        match port::bind_exclusive(port) {
            Ok(l) => return Ok(l),
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e),
        }
    }
}

/// The temporary copies of the token and `.env` (exactly `ensure::create_private`'s names) a writer that died mid-write left
/// in the home (0016 P0 row 10), once over 1 minute old, so a write in progress keeps its own.
fn sweep_private_copies(home: &Path) {
    let Ok(rd) = std::fs::read_dir(home) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let copy = crate::ensure::is_private_copy(&name);
        let old = || e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > Duration::from_secs(60)));
        if copy && old() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// `membaton daemon run`: blocks until `/admin/shutdown`. A bind refused as in use after `bind_retry` is
/// logged to `hook.log` and ends the process with `EXIT_BIND_REFUSED`.
pub fn run(home: &Home, bind_retry: Duration) -> Result<(), String> {
    summarizer::backend::keep_proxy();
    // the lock first (0016 spec 6): empty, read as starting, until the port is published; a failure below ends the process,
    // which frees it. A reader (read_lock, is_held) holds the lock byte for a moment: retry for 200 ms before giving up
    let until = std::time::Instant::now() + Duration::from_millis(200);
    let lock = loop {
        match acquire(&home.dir).map_err(|e| format!("cannot open {}: {e}", lock_path(&home.dir).display()))? {
            Some(l) => break l,
            None if std::time::Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            None => return Err(format!("another MemBaton daemon is running for {}", home.dir.display())),
        }
    };
    // a pure record by the daemon that holds the lock; it never stops a start (a handoff's or a rollback's)
    if let Err(e) = crate::upgrade::record_start(home, auth::now_ms()) {
        crate::hooklog::append(&home.dir, "daemon", "start", &format!("cannot record the start in state/starts: {e}"));
    }
    // what the daemon starts ends with it (0016 spec 3); per-call jobs still own each call when this fails
    if let Err(e) = crate::proc::join_own_job() {
        crate::hooklog::append(&home.dir, "daemon", "start", &format!("job: {e}"));
    }
    let token = auth::read_token(&home.dir).map_err(|e| format!("{e}; the daemon needs a valid token file"))?;
    let loaded = settings::load_from_env(&home.dir);
    let settings = loaded.settings.clone();
    let port = effective_port(home, &settings)?;
    // swept only while holding upgrade.lock, so an update cannot start in between
    if let Ok(Some(_held)) = hold(&crate::upgrade::lock_path(home)) {
        crate::upgrade::sweep(home);
        sweep_private_copies(&home.dir);
    }
    // reading: with neither the registry nor git.path, the daemon still starts and Git scopes are unavailable.
    let mut git = git::daemon_git(settings.git_path.as_deref());
    // debug builds, test home: `test-git-timeout-ms` sets git's limit for tests that do not exercise it, so a loaded machine
    // does not read as "git did not answer" (tests/common/harness.rs); the product limit stays
    if cfg!(debug_assertions)
        && home.test
        && let Some(ms) = std::fs::read_to_string(home.dir.join("test-git-timeout-ms")).ok().and_then(|s| s.trim().parse().ok())
    {
        git.timeout = Duration::from_millis(ms);
    }
    // the daemon's stderr goes nowhere when `ensure` or an update starts it: the cause stays in the log
    let mut core = Core::open(&home.dir, token.clone(), settings, git, profile_dir()?).inspect_err(|e| crate::hooklog::append(&home.dir, "daemon", "start", e))?;
    core.start_errors = loaded.errors;
    let listener = match bind_with_retry(port, bind_retry) {
        Ok(l) => l,
        Err(e) if matches!(e.raw_os_error(), Some(10013 | 10048)) => {
            crate::hooklog::append(&home.dir, "daemon", "start", &format!("bind refused: {}", e.raw_os_error().unwrap_or(0)));
            std::process::exit(EXIT_BIND_REFUSED);
        }
        Err(e) => return Err(format!("cannot bind 127.0.0.1:{port}: {e}")),
    };
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    lock.publish(std::process::id(), port).map_err(|e| format!("cannot write daemon.lock: {e}"))?;
    eprintln!("membaton daemon {VERSION} listening on 127.0.0.1:{port}");
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| e.to_string())?;
    let core = core.shared();
    let thread = summarizer::spawn(core.clone());
    // 2. the HTTP server drains (`serve` returns after /admin/shutdown began the shutdown, or on its own)
    let served = rt.block_on(serve(listener, token, port, core.clone(), home.clone()));
    begin_shutdown(&core, &home.dir, home.test);
    // 3. the runtime (its blocking tasks included) and the summarizer thread end; the watchdog holds the deadline
    shutdown_step(RUNTIME);
    drop(rt);
    shutdown_step(THREAD);
    // a start's catch-up runs on a thread of its own: its write under way ends before the lock is released, and it begins none after the stop flag
    summarizer::join(&core, thread);
    drop(core);
    // debug builds, test home: the last step ends 150 ms before the deadline, after the watchdog's earliest old wake (0016 plan, Tests)
    if cfg!(debug_assertions) && home.test && home.dir.join("test-finish-late").exists()
        && let Some(d) = DEADLINE.get()
    {
        std::thread::sleep(d.saturating_duration_since(Instant::now() + Duration::from_millis(150)));
    }
    // 4. released only when every step ended in time: a free lock means no thread of this daemon is left to write
    if STEP.try_update(SeqCst, SeqCst, |s| (s < DONE).then_some(DONE)).is_err() {
        // the watchdog is ending the process; the lock goes with it
        loop {
            std::thread::park();
        }
    }
    drop(lock);
    served
}

// ---- shutdown (0016 spec 4) ----

/// Debug builds, test home: while the file `MEMBATON_TEST_TICK_HOLD` names exists, the tick waits there (stop flag
/// ignored) after writing `<file>.entered`, so a test holds a tick in progress (0016 plan, Tests).
#[cfg(debug_assertions)]
pub fn test_tick_hold(home: &Home) {
    let Some(p) = std::env::var_os("MEMBATON_TEST_TICK_HOLD").filter(|_| home.test).map(PathBuf::from) else { return };
    if p.exists() {
        let _ = std::fs::write(p.with_extension("entered"), "");
        while p.exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// One deadline for the whole shutdown, from `/admin/shutdown` or any orderly end of `daemon run`.
pub const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(5);
/// The log thread opens the log file this long before the deadline.
const LOG_BUDGET: Duration = Duration::from_millis(250);
/// The steps the watchdog names, by index; `DONE`: the lock may be released; `ENDING`: the watchdog ends the process.
const STEPS: [&str; 3] = ["the HTTP drain", "the runtime shutdown", "the summarizer thread"];
const DRAIN: u8 = 0;
const RUNTIME: u8 = 1;
const THREAD: u8 = 2;
const DONE: u8 = 100;
const ENDING: u8 = 101;
static STEP: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(DRAIN);
/// The step that was running when the deadline thread chose to end the process.
static ENDING_STEP: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(DRAIN);
/// The shutdown's deadline, once it began.
static DEADLINE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static BEGUN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
use std::sync::atomic::Ordering::SeqCst;

/// The log thread's end (best effort, 0016 spec 4): waits for the deadline thread's choice; when it chose to end, writes
/// the line of the step then running (stamped `at_ms`, made before the choice, so only the write is left). Whether the
/// write lands before the process ends is a race the end never waits for. True when it wrote.
fn log_on_ending(step: &std::sync::atomic::AtomicU8, ending: &std::sync::atomic::AtomicU8, at_ms: i64, before_write: &dyn Fn(), f: &mut dyn std::io::Write) -> bool {
    let lines = STEPS.map(|name| crate::hooklog::line(at_ms, "daemon", "run", &format!("shutdown: {name} did not end within 5 s; exiting")));
    let s = loop {
        match step.load(SeqCst) {
            ENDING => break ending.load(SeqCst),
            DONE => return false,
            _ => std::hint::spin_loop(),
        }
    };
    before_write();
    lines.get(usize::from(s)).is_some_and(|line| f.write_all(line.as_bytes()).is_ok())
}

fn shutdown_step(step: u8) {
    let _ = STEP.try_update(SeqCst, SeqCst, |s| (s < DONE).then_some(step));
}

/// Step 1, once: the stop flag (the summarizer starts no new run, call or test, its children end through their jobs, waits
/// return), and the watchdog: a step still running at the deadline is logged and the process ends at once, without
/// releasing the lock in code (Windows releases it, the daemon's job ends its children).
fn begin_shutdown(core: &Core, home: &Path, test: bool) {
    if BEGUN.swap(true, SeqCst) {
        return;
    }
    let dir = home.to_path_buf();
    let deadline = Instant::now() + SHUTDOWN_DEADLINE;
    let _ = DEADLINE.set(deadline);
    // debug builds, test home: the log thread stalls before its open or after it, in place of its write (0016 plan, Tests)
    let stall = |name: &str| cfg!(debug_assertions) && test && dir.join(name).exists();
    let (stall_open, stall_write) = (stall("test-log-stall"), stall("test-log-write-stall"));
    // the log thread: opens the file before the deadline and writes the line once the deadline thread chose to end; it
    // never holds the end, which comes with the deadline whatever its file I/O does
    std::thread::spawn(move || {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now() + LOG_BUDGET));
        if stall_open {
            std::thread::sleep(Duration::from_secs(60));
        }
        let Some(mut f) = crate::hooklog::open(&dir) else { return };
        let at = crate::auth::now_ms() + i64::try_from(deadline.saturating_duration_since(Instant::now()).as_millis()).unwrap_or(0);
        // spins from just before the deadline, so the line is written while the process ends
        std::thread::sleep(deadline.saturating_duration_since(Instant::now() + Duration::from_millis(20)));
        let stall = || {
            if stall_write {
                std::thread::sleep(Duration::from_secs(60));
            }
        };
        log_on_ending(&STEP, &ENDING_STEP, at, &stall, &mut f);
    });
    // the deadline thread: no file I/O; normal completion stays possible until the deadline itself
    std::thread::spawn(move || {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        let ending = |s| {
            ENDING_STEP.store(s, SeqCst);
            ENDING
        };
        if STEP.try_update(SeqCst, SeqCst, |s| (s < DONE).then(|| ending(s))).is_err() {
            return;
        }
        // SAFETY: ends this process; nothing runs after it.
        unsafe { windows_sys::Win32::System::Threading::TerminateProcess(windows_sys::Win32::System::Threading::GetCurrentProcess(), 1) };
    });
    core.summarizer.stop();
    crate::proc::stop_children();
}

struct App {
    token: String,
    port: u16,
    /// The daemon's own elevation, read at start (0010 section 10); `None` in a test home, where `test-elevated` decides.
    elevated: Option<bool>,
    home: PathBuf,
    /// A test home (debug builds read its stall file).
    test: bool,
    stop: tokio::sync::Notify,
    core: Arc<Core>,
}

async fn serve(listener: std::net::TcpListener, token: String, port: u16, core: Arc<Core>, home: Home) -> Result<(), String> {
    let listener = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
    let elevated = (!home.test).then(|| crate::account::elevation_type().is_some_and(crate::account::is_full));
    let (dir, test) = (home.dir.clone(), home.test);
    // the tick: once right after the listener serves, then hourly (0005 spec section 3); none starts once stopping
    let tick_core = core.clone();
    tokio::spawn(async move {
        while !tick_core.summarizer.stopping() {
            let (c, h) = (tick_core.clone(), home.clone());
            let _ = tokio::task::spawn_blocking(move || c.tick(&h, crate::policy::wall_ms())).await;
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_stateless_protocol_metadata_required(false);
    let mcp_stop = config.cancellation_token.clone();
    let mcp_core = core.clone();
    let mcp = StreamableHttpService::new(move || Ok(Mcp::new(mcp_core.clone())), Arc::new(LocalSessionManager::default()), config);
    let app = Arc::new(App { token, port, elevated, home: dir, test, stop: tokio::sync::Notify::new(), core });
    // a hook request carries the host's prompt or answer and what the hook process adds to it: its own limit (0022)
    let hooks = axum::Router::new()
        .route("/hook/session-start", post(|s: State<Arc<App>>, b: Bytes| hook(s.0, "session-start", b)))
        .route("/hook/prompt", post(|s: State<Arc<App>>, b: Bytes| hook(s.0, "prompt", b)))
        .route("/hook/stop", post(|s: State<Arc<App>>, b: Bytes| hook(s.0, "stop", b)))
        .route("/hook/ack", post(|s: State<Arc<App>>, b: Bytes| hook(s.0, "ack", b)))
        .route("/hook/answer", post(|s: State<Arc<App>>, b: Bytes| hook(s.0, "answer", b)))
        .layer(DefaultBodyLimit::max(hook::HOOK_BODY_MAX));
    let router = axum::Router::new()
        .route("/health", get(health))
        .route("/admin/shutdown", post(shutdown))
        .route("/admin/summarizer/test", post(summarizer_test))
        .route("/admin/memory/{op}", post(admin_memory))
        .layer(DefaultBodyLimit::max(hook::MAX_BODY))
        .merge(hooks)
        .route_service("/mcp", mcp)
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app.clone());
    let served = axum::serve(listener, router)
        .with_graceful_shutdown(async move { app.stop.notified().await })
        .await
        .map_err(|e| e.to_string());
    mcp_stop.cancel();
    served
}

fn host_ok(host: &str, port: u16) -> bool {
    // reading: the host name part is compared without regard to ASCII case.
    [format!("127.0.0.1:{port}"), format!("localhost:{port}")].iter().any(|h| host.eq_ignore_ascii_case(h))
}

/// Origin, Host and authentication, checked before any route (spec section 2).
async fn guard(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let h = req.headers();
    if h.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !h.get(header::HOST).and_then(|v| v.to_str().ok()).is_some_and(|v| host_ok(v, app.port)) {
        // reading: a wrong or missing Host is rejected with 403, like Origin.
        return StatusCode::FORBIDDEN.into_response();
    }
    let path = req.uri().path();
    if path != "/health" {
        let bearer = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        let ok = match bearer {
            None => false,
            // /mcp accepts only the derived credential, every other path only the master token.
            Some(b) if path == "/mcp" => auth::check_derived(&app.token, b, auth::now_ms()),
            Some(b) => auth::check_master(&app.token, b),
        };
        if !ok {
            return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Bearer")]).into_response();
        }
    }
    // rmcp alone accepts a header naming any version it knows; this backstop holds clients to mcp::supported() (0013 spec 4)
    if path == "/mcp"
        && let Some(v) = h.get("mcp-protocol-version").map(|v| v.to_str().unwrap_or(""))
        && !crate::mcp::is_supported(v)
    {
        // the host by scope-session.md's rule (spec 10.3)
        let host = if h.contains_key(crate::mcp::HOST_PROCESS_HEADER) { "claude" } else { "codex" };
        crate::hooklog::append(&app.home, host, "mcp-refused", crate::mcp::refusal_cause(v));
        return (StatusCode::BAD_REQUEST, Json(json!({"jsonrpc": "2.0", "id": null, "error": crate::mcp::unsupported_error(v)}))).into_response();
    }
    next.run(req).await
}

async fn health(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> Response {
    match q.get("c") {
        Some(c) if auth::is_hex(c, 32) => {
            let mut v = json!({"ok": true, "version": VERSION, "api": API, "proof": auth::health_proof(&app.token, c)});
            if app.elevated.unwrap_or_else(|| app.home.join("test-elevated").exists()) {
                v["elevated"] = json!(true);
            }
            Json(v).into_response()
        }
        _ => (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": "c must be 32 hex characters"}))).into_response(),
    }
}

fn bad_request(msg: impl std::fmt::Display) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": msg.to_string()}))).into_response()
}

/// `/hook/<event>`: 400 for malformed JSON, a missing required field, an unknown host or event, or
/// an event that is not the route's; 413 comes from the body limit; everything else is 200.
async fn hook(app: Arc<App>, event: &'static str, body: Bytes) -> Response {
    let req: HookRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return bad_request(e),
    };
    if !hook::EVENTS.contains(&req.event.as_str()) || req.event != event {
        return bad_request(format!("event must be {event}"));
    }
    let Some(host) = Host::parse(&req.host) else { return bad_request("unknown host") };
    if event == "ack" && req.seq.is_none() && req.shown.is_empty() && req.doc.is_none() {
        return bad_request("ack needs seq, shown or doc");
    }
    let core = app.core.clone();
    let replaces = event == "session-start" && req.source.as_deref() == Some("clear");
    match tokio::task::spawn_blocking(move || {
        let resp = core.hook(host, &req);
        // the scheduler checks after every hook; after a Stop the branch is read off the hook's path
        core.summarizer.wake();
        // the branch and HEAD of each turn this hook closed, read off the hook's path (0022)
        if matches!(event, "prompt" | "stop" | "answer") {
            let c = core.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = summarizer::turn::attribute(&c) {
                    crate::hooklog::append(&c.summarizer.home, host.as_str(), "summarizer", &format!("branch read for a turn failed: database error: {e}"));
                }
            });
        }
        // the session that a start after `/clear` replaced may have been given its Stop: both of its reads
        if replaces {
            let c = core.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = summarizer::restart_reads(&c) {
                    crate::hooklog::append(&c.summarizer.home, host.as_str(), "summarizer", &format!("branch read after /clear failed: database error: {e}"));
                }
                c.summarizer.wake();
            });
        }
        if event == "stop" {
            let (at, sid) = (crate::policy::wall_ms(), req.session_id);
            let (c, s) = (core.clone(), sid.clone());
            tokio::task::spawn_blocking(move || {
                if let Err(e) = summarizer::stop_read(&core, host, &sid) {
                    crate::hooklog::append(&core.summarizer.home, host.as_str(), "summarizer", &format!("branch read after Stop failed: database error: {e}"));
                }
            });
            // the delivery check, once the host has written the turn's records (0004 section 3); the shutdown ends the wait
            tokio::task::spawn_blocking(move || {
                if !c.summarizer.sleep(crate::delivery::AFTER_STOP) {
                    return;
                }
                if let Err(e) = crate::delivery::check_session(&c, host, &s, at, crate::policy::wall_ms()) {
                    crate::hooklog::append(&c.summarizer.home, host.as_str(), "delivery", &format!("check after Stop failed: database error: {e}"));
                }
                // the source judgment of the recent turns, once the host has written them (0026 item 4)
                if let Err(e) = summarizer::judge_session(&c, host, &s) {
                    crate::hooklog::append(&c.summarizer.home, host.as_str(), "summarizer", &format!("source judgment after Stop failed: database error: {e}"));
                }
            });
        }
        resp
    })
    .await
    {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

/// `/admin/summarizer/test` (section 16), master token only like every `/admin` path.
async fn summarizer_test(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let core = app.core.clone();
    match tokio::task::spawn_blocking(move || summarizer::setup::admin_test(&core, &body)).await {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => bad_request(e),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

/// `/admin/memory/<op>` (0005 spec section 2), master token only like every `/admin` path; 400 for an unknown op,
/// a malformed body or a refusal, with the cause in `error`.
async fn admin_memory(State(app): State<Arc<App>>, UrlPath(op): UrlPath<String>, body: Bytes) -> Response {
    let v: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return bad_request(e),
    };
    let core = app.core.clone();
    match tokio::task::spawn_blocking(move || core.admin_memory(&op, &v, crate::policy::wall_ms())).await {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => bad_request(e),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

/// Begins the shutdown (0016 spec 4): its deadline starts here.
async fn shutdown(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    begin_shutdown(&app.core, &app.home, app.test);
    // debug builds, test home: a blocking task that ignores the stop flag, so a step outlives the deadline (0016 plan, Tests)
    if cfg!(debug_assertions) && app.test && app.home.join("test-shutdown-stall").exists() {
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(60)));
    }
    app.stop.notify_one();
    Json(json!({"ok": true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU8;

    /// The log thread under controlled steps: it writes nothing until the deadline thread's choice, then the line of
    /// the step that was running, and nothing when the shutdown completed.
    #[test]
    fn the_shutdown_log_line_is_written_once_the_deadline_thread_chose_to_end() {
        for (end, want) in [(Some(RUNTIME), Some("daemon run shutdown: the runtime shutdown did not end within 5 s; exiting")), (None, None)] {
            let (step, ending) = (AtomicU8::new(DRAIN), AtomicU8::new(DRAIN));
            let mut out = Vec::new();
            let wrote = std::thread::scope(|sc| {
                let w = sc.spawn(|| log_on_ending(&step, &ending, 0, &|| {}, &mut out));
                std::thread::sleep(Duration::from_millis(100));
                assert!(!w.is_finished(), "it waits while a step runs");
                step.store(RUNTIME, SeqCst);
                std::thread::sleep(Duration::from_millis(50));
                assert!(!w.is_finished());
                match end {
                    Some(s) => {
                        ending.store(s, SeqCst);
                        step.store(ENDING, SeqCst);
                    }
                    None => step.store(DONE, SeqCst),
                }
                w.join().unwrap()
            });
            let text = String::from_utf8(out).unwrap();
            assert_eq!(wrote, want.is_some());
            match want {
                Some(w) => assert!(text.trim_end().ends_with(w) && text.lines().count() == 1, "{text:?}"),
                None => assert_eq!(text, ""),
            }
        }
    }
}
