//! `ensure` (spec sections 1 and 2): make sure a daemon with a correct `/health` proof answers on
//! the effective port, creating the token and starting the daemon when nothing answers.

use crate::client::{self, Health, Probe};
use crate::daemon::{self, Home, LockState};
use crate::{auth, settings};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::JobObjects::{JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK};

/// A `/health` probe connects within 100 ms, then allows 1 s for the answer, both within the caller's deadline, as the relay
/// does (0016 spec 6): a refused port costs one connect window, a listener that never answers one second.
const CONNECT: Duration = Duration::from_millis(100);
const ANSWER: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(100);
/// The budget of a caller that does not wait for a started daemon (prompt and stop, under their 1.5-s watchdog).
const NO_WAIT_BUDGET: Duration = Duration::from_secs(1);
/// Row 2: after its own shutdown request, the longest wait for the old daemon's `daemon.lock` to be free.
const STOP_WAIT: Duration = Duration::from_secs(1);
/// The cause while `upgrade.lock` is held.
pub const UPDATING: &str = "an update is running";
pub(crate) const ERROR_ACCESS_DENIED: i32 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub port: u16,
    pub token: String,
    pub health: Health,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// A daemon of this `api` answered with a correct proof.
    Ready(Ready),
    /// Something answered with a wrong proof, or there is no token to check it with: nothing was started.
    WrongProof(String),
    /// No daemon answered within the wait (one may have been started and still be coming up).
    NoAnswer(String),
    /// Breakaway from the host's job was refused, so no daemon was started.
    BreakawayRefused(String),
    /// Five starts within 10 minutes: no start (0003 spec section 7).
    StartStorm(String),
    /// `upgrade.lock` is held: an update is running, so no daemon was started.
    Updating(String),
    Error(String),
}

impl Outcome {
    /// The one-line cause for `hook.log` (`None` when ready).
    pub fn cause(&self) -> Option<&str> {
        match self {
            Outcome::Ready(_) => None,
            Outcome::WrongProof(c) | Outcome::NoAnswer(c) | Outcome::BreakawayRefused(c) | Outcome::StartStorm(c) | Outcome::Updating(c) | Outcome::Error(c) => Some(c),
        }
    }
}

/// `ensure_with` starting the daemon through `spawn_detached`; `exe` is the daemon executable.
pub fn ensure(home: &Home, exe: &Path, wait: Duration) -> Outcome {
    ensure_with(home, exe, wait, &spawn_detached)
}

pub type Spawn<'a> = &'a dyn Fn(&Path, &[String], &[(String, String)]) -> io::Result<()>;

/// `/health` within the probe windows and the deadline `end`.
pub fn probe(port: u16, token: Option<&str>, end: Instant) -> Probe {
    match client::connect(port, (Instant::now() + CONNECT).min(end)) {
        Ok(s) => client::prove(&s, port, token, (Instant::now() + ANSWER).min(end)),
        Err(e) => Probe::NoAnswer(format!("no answer on port {port}: {e}")),
    }
}

/// `wait` is how long to poll for a daemon that is being started (0: none, as prompt and stop). Every wait inside one
/// call shares one deadline, `max(wait, 1 s)` after it began (0016 spec 6): nothing waits past it.
pub fn ensure_with(home: &Home, exe: &Path, wait: Duration, spawn: Spawn) -> Outcome {
    let t0 = Instant::now();
    let poll_until = t0 + wait;
    let end = t0 + wait.max(NO_WAIT_BUDGET);
    let settings = settings::load_from_env(&home.dir).settings;
    let port = match daemon::effective_port(home, &settings) {
        Ok(p) => p,
        Err(e) => return Outcome::Error(e),
    };
    let token = match read_existing(&home.dir, (Instant::now() + Duration::from_secs(1)).min(end)) {
        Ok(t) => t,
        Err(e) => return Outcome::Error(e),
    };
    match probe(port, token.as_deref(), end) {
        Probe::Ok(health) if health.api == daemon::API => return Outcome::Ready(Ready { port, token: token.unwrap_or_default(), health }),
        Probe::Ok(health) => {
            // The proof was correct, so the token is known; the daemon of another api is replaced only by the
            // exe itself and only when it is older (0003 spec section 7).
            let runs_as_exe = std::env::current_exe().is_ok_and(|c| crate::upgrade::same_file(&c, exe));
            if !replaces(&health.version, runs_as_exe) {
                return Outcome::Error(format!(
                    "the running daemon {} (api {}) differs from this MemBaton {} (api {}); not replacing it",
                    health.version,
                    health.api,
                    daemon::VERSION,
                    daemon::API
                ));
            }
            let token = token.unwrap_or_default();
            let auth = format!("Bearer {token}");
            let until = (Instant::now() + Duration::from_secs(3)).min(end);
            match client::request_until(port, "POST", "/admin/shutdown", &[("Authorization", &auth)], b"", until) {
                Ok(r) if r.status == 200 => {}
                Ok(r) => return Outcome::Error(format!("shutdown of the daemon with api {} refused (HTTP {})", health.api, r.status)),
                Err(e) => return Outcome::Error(format!("shutdown request failed: {e}")),
            }
            // row 2: at most 1 s for the old daemon's lock, then the start below, also for a caller that does not wait
            let until = (Instant::now() + STOP_WAIT).min(end);
            loop {
                match daemon::read_lock(&home.dir) {
                    Ok(LockState::Free) => break,
                    Ok(_) if Instant::now() < until => std::thread::sleep(POLL.min(until.saturating_duration_since(Instant::now()))),
                    Ok(_) => return Outcome::NoAnswer(format!("the daemon with api {} was told to stop but still holds daemon.lock", health.api)),
                    Err(e) => return Outcome::Error(format!("cannot read daemon.lock: {e}")),
                }
            }
        }
        Probe::WrongProof(c) => return Outcome::WrongProof(c),
        Probe::NoAnswer(_) => {}
    }
    // No daemon: token, then start.
    let token = match ensure_token_until(&home.dir, end) {
        Ok(t) => t,
        Err(e) => return Outcome::Error(e),
    };
    // row 1: during an update, whatever daemon.lock says (free, an update's daemon starting, an old one not answering), a
    // caller that waits keeps polling, as the update's new daemon may answer before the deadline; nothing is started
    if crate::upgrade::lock_held(home) {
        return match poll(port, token, poll_until, end, String::new()) {
            Outcome::NoAnswer(_) => Outcome::Updating(UPDATING.into()),
            o => o,
        };
    }
    // reading: a held daemon.lock means a daemon is starting or does not answer yet, so none is started on top of it.
    match daemon::read_lock(&home.dir) {
        Ok(LockState::Free) => {
            // only ensure refuses past the guard; the daemon that takes the lock records its own start (0016 spec 6)
            if crate::upgrade::start_storm(home, auth::now_ms()) {
                return Outcome::StartStorm(crate::upgrade::STORM_CAUSE.into());
            }
            let env = match daemon_start_env() {
                Ok(e) => e,
                Err(e) => return Outcome::Error(e),
            };
            if let Err(e) = spawn(exe, &daemon_args(home), &env) {
                let msg = format!("cannot start the daemon {}: {e}", exe.display());
                return if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) { Outcome::BreakawayRefused(msg) } else { Outcome::Error(msg) };
            }
        }
        Ok(_) => {}
        Err(e) => return Outcome::Error(format!("cannot read daemon.lock: {e}")),
    }
    poll(port, token, poll_until, end, "the daemon was started; not waiting for it".into())
}

/// Polls `/health` every 100 ms until `until`, each probe within `end`; `NoAnswer(last)` when nothing proved itself.
fn poll(port: u16, token: String, until: Instant, end: Instant, mut last: String) -> Outcome {
    loop {
        let start = Instant::now();
        if start >= until {
            return Outcome::NoAnswer(last);
        }
        match probe(port, Some(&token), end) {
            Probe::Ok(health) if health.api == daemon::API => return Outcome::Ready(Ready { port, token, health }),
            Probe::Ok(health) => return Outcome::Error(format!("the started daemon reports api {}, expected {}", health.api, daemon::API)),
            Probe::WrongProof(c) => return Outcome::WrongProof(c),
            Probe::NoAnswer(c) => last = c,
        }
        let now = Instant::now();
        std::thread::sleep((start + POLL).min(until).saturating_duration_since(now));
    }
}

/// Whether a daemon of another `api` reporting `daemon_version` is replaced: only by the exe itself and only
/// when the daemon is older, so the exe never goes down a version.
pub fn replaces(daemon_version: &str, runs_as_exe: bool) -> bool {
    runs_as_exe && crate::release::Version::parse(daemon_version).is_some_and(|v| v < crate::release::Version::current())
}

/// The arguments of `<exe> daemon run`, with `--home` for a test home.
pub fn daemon_args(home: &Home) -> Vec<String> {
    let mut a = vec!["daemon".to_string(), "run".to_string()];
    if home.test {
        a.push("--home".into());
        a.push(home.dir.to_string_lossy().into_owned());
    }
    a
}

/// The Windows folder from `GetWindowsDirectoryW`, never from the environment (a hook's `SystemRoot` may be set by anyone).
pub fn windows_dir() -> Result<PathBuf, String> {
    use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
    let mut buf = [0u16; 520];
    // SAFETY: a writable buffer of 520 UTF-16 units; the result is its used length.
    let n = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return Err("GetWindowsDirectoryW failed".into());
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}

/// The daemon's whole environment (spec section 1 "Process environment"); nothing is inherited.
pub fn daemon_env() -> Result<Vec<(String, String)>, String> {
    use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_RoamingAppData};
    let s = |p: PathBuf| p.to_string_lossy().into_owned();
    let local = daemon::known_folder(&FOLDERID_LocalAppData, "LocalAppData")?;
    let root = s(windows_dir()?);
    Ok(vec![
        ("USERPROFILE".into(), s(daemon::profile_dir()?)),
        ("LOCALAPPDATA".into(), s(local.clone())),
        ("APPDATA".into(), s(daemon::known_folder(&FOLDERID_RoamingAppData, "RoamingAppData")?)),
        // reading: TEMP is <LocalAppData>\Temp, as Windows sets it by default.
        ("TEMP".into(), s(local.join("Temp"))),
        ("SystemRoot".into(), root.clone()),
        ("windir".into(), root.clone()),
        ("PATH".into(), format!("{root}\\System32")),
    ])
}

/// The environment a daemon is started with: `daemon_env` plus this process's proxy variables, which the daemon passes
/// only to its summarizer children (0016 spec 5).
pub fn daemon_start_env() -> Result<Vec<(String, String)>, String> {
    Ok(crate::upgrade::upgrader_env(daemon_env()?, &|k| std::env::var(k).ok()))
}

/// A `CREATE_UNICODE_ENVIRONMENT` block: `NAME=value\0` sorted by name, then an extra `\0`.
pub fn env_block(env: &[(String, String)]) -> Vec<u16> {
    let mut v: Vec<_> = env.iter().collect();
    v.sort_by_key(|(n, _)| n.to_uppercase());
    let mut out: Vec<u16> = v.iter().flat_map(|(n, val)| format!("{n}={val}\0").encode_utf16().collect::<Vec<_>>()).collect();
    out.push(0);
    out
}

fn quote(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.into();
    }
    let mut s = String::from('"');
    let mut backslashes = 0;
    for c in a.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                s += &"\\".repeat(backslashes * 2 + 1);
                s.push('"');
                backslashes = 0;
            }
            _ => {
                s += &"\\".repeat(backslashes);
                s.push(c);
                backslashes = 0;
            }
        }
    }
    s += &"\\".repeat(backslashes * 2);
    s.push('"');
    s
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Starts `exe args` detached from the caller's console, job and handles (spec section 1): flags
/// `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB | CREATE_NO_WINDOW`, standard
/// handles on NUL, and a handle list that names only the NUL handle, so the caller's own standard-output
/// pipe is not inherited (the host would wait for it to close). The process runs in the Windows folder.
pub fn spawn_detached(exe: &Path, args: &[String], env: &[(String, String)]) -> io::Result<()> {
    spawn_with(exe, args, env, true)
}

/// `spawn_detached`; `breakaway` false leaves out `CREATE_BREAKAWAY_FROM_JOB`, for tests that run in a job
/// that refuses it (cargo test's).
pub fn spawn_with(exe: &Path, args: &[String], env: &[(String, String)], breakaway: bool) -> io::Result<()> {
    spawn_child(exe, args, env, breakaway).map(drop)
}

/// A started process; its handle is closed when this is dropped.
pub struct Child(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: a process handle may be used and closed from any thread.
unsafe impl Send for Child {}

impl Child {
    /// The exit code once the process has ended within `wait`, `None` while it runs.
    pub fn wait(&self, wait: Duration) -> Option<u32> {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        // SAFETY: a valid process handle.
        unsafe {
            if WaitForSingleObject(self.0, wait.as_millis().min(u32::MAX as u128 - 1) as u32) != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0u32;
            (GetExitCodeProcess(self.0, &mut code) != 0).then_some(code)
        }
    }

    /// The process id.
    pub fn pid(&self) -> u32 {
        // SAFETY: a valid process handle.
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(self.0) }
    }

    pub fn kill(&self) {
        // SAFETY: a valid process handle.
        unsafe { windows_sys::Win32::System::Threading::TerminateProcess(self.0, 1) };
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Whether this process is in a job that neither allows breakaway nor kills on close (0010 section 10, Jobs): such a
/// job, as the unelevated start's, cannot end the child and refuses `CREATE_BREAKAWAY_FROM_JOB`.
fn in_job_without_breakaway() -> bool {
    job_limit_flags().is_some_and(|f| f & (JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE) == 0)
}

/// Whether this process is in a job that ends what it holds when it closes and lets nothing break away: a daemon started
/// here could not outlive it.
pub fn job_refuses_breakaway() -> bool {
    job_limit_flags().is_some_and(refuses_breakaway)
}

fn refuses_breakaway(flags: u32) -> bool {
    flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0 && flags & (JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK) == 0
}

/// The limit flags of this process's job; `None` outside a job or when they cannot be read. Only the immediate job is read.
fn job_limit_flags() -> Option<u32> {
    use windows_sys::Win32::System::JobObjects::{IsProcessInJob, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, QueryInformationJobObject};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a BOOL and a JOBOBJECT_EXTENDED_LIMIT_INFORMATION of the size passed.
    unsafe {
        let mut in_job = 0;
        if IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut in_job) == 0 || in_job == 0 {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        let size = std::mem::size_of_val(&info) as u32;
        if QueryInformationJobObject(std::ptr::null_mut(), JobObjectExtendedLimitInformation, (&raw mut info).cast(), size, std::ptr::null_mut()) == 0 {
            return None;
        }
        Some(info.BasicLimitInformation.LimitFlags)
    }
}

/// Starts the process with the desktop shell's unelevated token (0010 section 10, How); the error names the failed step.
fn spawn_unelevated(exe_w: &[u16], cmd: &mut [u16], block: &[u16], cwd: *const u16) -> Result<Child, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY, TokenPrimary,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessWithTokenW, OpenProcess, OpenProcessToken, PROCESS_INFORMATION,
        PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
    struct Owned(HANDLE);
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: an owned handle, closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
    let os = |step: &str| format!("{step}: {}", io::Error::last_os_error());
    // SAFETY: every pointer passed lives through its call; each opened handle is closed by its Owned.
    unsafe {
        let shell = GetShellWindow();
        if shell.is_null() {
            return Err("GetShellWindow: no shell window".into());
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(shell, &mut pid);
        if pid == 0 {
            return Err(os("GetWindowThreadProcessId"));
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return Err(os("OpenProcess"));
        }
        let process = Owned(process);
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(process.0, TOKEN_DUPLICATE | TOKEN_QUERY, &mut token) == 0 {
            return Err(os("OpenProcessToken"));
        }
        let token = Owned(token);
        let me = crate::port::user_sid().map_err(|e| format!("the caller's SID: {e}"))?;
        if crate::account::token_sid(token.0).is_none_or(|s| !s.eq_ignore_ascii_case(&me)) {
            return Err("TokenUser: the shell runs as another account".into());
        }
        if crate::account::token_elevated(token.0) != Some(false) {
            return Err("TokenElevation: the shell's token is elevated or unreadable".into());
        }
        let mut primary = std::ptr::null_mut();
        let access = TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID;
        if DuplicateTokenEx(token.0, access, std::ptr::null(), SecurityImpersonation, TokenPrimary, &mut primary) == 0 {
            return Err(os("DuplicateTokenEx"));
        }
        let primary = Owned(primary);
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let flags = CREATE_UNICODE_ENVIRONMENT | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
        if CreateProcessWithTokenW(primary.0, 0, exe_w.as_ptr(), cmd.as_mut_ptr(), flags, block.as_ptr().cast(), cwd, &si, &mut pi) == 0 {
            return Err(os("CreateProcessWithTokenW"));
        }
        CloseHandle(pi.hThread);
        Ok(Child(pi.hProcess))
    }
}

/// The `hook.log` home of a start: the child's `--home`, else this process's home.
fn log_home(args: &[String]) -> Option<PathBuf> {
    match args.iter().position(|a| a == "--home") {
        Some(i) => args.get(i + 1).map(PathBuf::from),
        None => daemon::resolve_home(None).ok().map(|h| h.dir),
    }
}

/// `spawn_with`, keeping the process handle (the upgrader's handoff reads the exit code through it). With `breakaway` an
/// elevated caller (`TokenElevationTypeFull`) starts the process unelevated, falling back to the start below (0010 section 10).
pub fn spawn_child(exe: &Path, args: &[String], env: &[(String, String)], breakaway: bool) -> io::Result<Child> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
    };
    let exe_w = wide(&exe.to_string_lossy());
    let mut cmd = wide(&std::iter::once(exe.to_string_lossy().into_owned()).chain(args.iter().cloned()).map(|a| quote(&a)).collect::<Vec<_>>().join(" "));
    let block = env_block(env);
    let windir = env.iter().find(|(n, _)| n == "SystemRoot").map(|(_, v)| wide(v));
    if breakaway && crate::account::elevation_type().is_some_and(crate::account::is_full) {
        let cwd = windir.as_ref().map_or(std::ptr::null(), |w| w.as_ptr());
        match spawn_unelevated(&exe_w, &mut cmd.clone(), &block, cwd) {
            Ok(c) => return Ok(c),
            Err(e) => {
                if let Some(home) = log_home(args) {
                    crate::hooklog::append(&home, "membaton", "start", &format!("unelevated start failed: {e}; starting elevated"));
                }
            }
        }
    }
    let breakaway = breakaway && !in_job_without_breakaway();
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: 1 };
    // SAFETY: every pointer passed lives through its call; handles are closed on every path.
    unsafe {
        let nul = CreateFileW(wide("NUL").as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, std::ptr::null_mut());
        if nul == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut size = 0usize;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size); // fails and reports the size
        let mut storage = vec![0u64; size.div_ceil(8)]; // u64 keeps the list aligned
        let list = storage.as_mut_ptr().cast::<c_void>();
        let handles = [nul];
        let result = if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
            Err(io::Error::last_os_error())
        } else {
            let r = if UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, handles.as_ptr().cast(), std::mem::size_of_val(&handles), std::ptr::null_mut(), std::ptr::null()) == 0 {
                Err(io::Error::last_os_error())
            } else {
                let mut si: STARTUPINFOEXW = std::mem::zeroed();
                si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                si.StartupInfo.hStdInput = nul;
                si.StartupInfo.hStdOutput = nul;
                si.StartupInfo.hStdError = nul;
                si.lpAttributeList = list;
                let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
                let mut flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
                if breakaway {
                    flags |= CREATE_BREAKAWAY_FROM_JOB;
                }
                let cwd = windir.as_ref().map_or(std::ptr::null(), |w| w.as_ptr());
                if CreateProcessW(exe_w.as_ptr(), cmd.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 1, flags, block.as_ptr().cast(), cwd, &si.StartupInfo, &mut pi) == 0 {
                    Err(io::Error::last_os_error())
                } else {
                    CloseHandle(pi.hThread);
                    Ok(Child(pi.hProcess))
                }
            };
            DeleteProcThreadAttributeList(list);
            r
        };
        CloseHandle(nul);
        result
    }
}

// ---- the token file ----

/// The token when the file exists and holds 64 hex characters, `None` when it does not exist. A file
/// that exists but is not complete yet (its creator is still writing) is retried until `until`.
fn read_existing(home: &Path, until: Instant) -> Result<Option<String>, String> {
    loop {
        if !auth::token_path(home).exists() {
            return Ok(None);
        }
        match auth::read_token(home) {
            Ok(t) => return Ok(Some(t)),
            Err(e) if Instant::now() >= until => return Err(e),
            Err(_) => std::thread::sleep(pause(Duration::from_millis(20), until)),
        }
    }
}

/// A polling pause of `step`, never past `until`: zero once it has passed, so no wait starts past a deadline.
pub fn pause(step: Duration, until: Instant) -> Duration {
    step.min(until.saturating_duration_since(Instant::now()))
}

/// The master token, created when absent and `daemon.lock` is free (spec section 2): the file is made
/// with `CREATE_NEW` and a user-only ACL before any content is written; a process that loses the race
/// reads the winner's file.
pub fn ensure_token(home: &Path) -> Result<String, String> {
    ensure_token_until(home, Instant::now() + Duration::from_secs(2))
}

/// `ensure_token`, its waits for a file being written ending at `until`.
fn ensure_token_until(home: &Path, until: Instant) -> Result<String, String> {
    if let Some(t) = read_existing(home, until)? {
        return Ok(t);
    }
    if daemon::read_lock(home).map_err(|e| e.to_string())? != LockState::Free {
        return Err("daemon.lock is held but there is no token file; not creating a new one".into());
    }
    std::fs::create_dir_all(home).map_err(|e| format!("cannot create {}: {e}", home.display()))?;
    match create_token(&auth::token_path(home)) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => read_existing(home, until)?.ok_or_else(|| "the token file vanished".into()),
        Err(e) => Err(format!("cannot create the token file: {e}")),
    }
}

/// A new token file (see `create_private`).
fn create_token(path: &Path) -> io::Result<String> {
    let token = auth::hex(&auth::random_bytes(32));
    create_private(path, token.as_bytes()).map(|()| token)
}

/// `create_private`'s temporary copy of `path`: `<name>.<decimal pid>.<8 hex digits>.tmp` (`token` and `.env` keep their
/// whole name, having no extension).
#[doc(hidden)]
pub fn copy_path(path: &Path) -> PathBuf {
    path.with_extension(format!("{}.{}.tmp", std::process::id(), auth::hex(&auth::random_bytes(4))))
}

/// Whether `name` is exactly a `copy_path` name of the token or `.env` (the daemon's start sweep, 0016 P0 row 10).
pub fn is_private_copy(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("token.").or_else(|| name.strip_prefix(".env.")) else { return false };
    let Some((pid, hex)) = rest.strip_suffix(".tmp").and_then(|r| r.split_once('.')) else { return false };
    let lower_hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    pid.bytes().all(|b| b.is_ascii_digit()) && pid.parse::<u32>().is_ok() && hex.len() == 8 && hex.bytes().all(lower_hex)
}

/// A new file readable and writable by the current user only: a protected DACL with one entry, set at creation.
/// It is written whole under a temporary name and then hard-linked into place, which fails (`AlreadyExists`) if
/// the file exists, so no process ever sees an empty or partial file and an existing one is never touched.
pub fn create_private(path: &Path, content: &[u8]) -> io::Result<()> {
    let tmp = copy_path(path);
    use std::io::Write;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ};
    let sid = crate::port::user_sid()?;
    // reading: the protected DACL `D:P(A;;FA;;;<user SID>)` grants the current user full access and nobody else.
    let sddl = wide(&format!("D:P(A;;FA;;;{sid})"));
    // SAFETY: the descriptor is freed after the call; the file handle moves into a File that closes it.
    let file = unsafe {
        let mut sd = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
            return Err(io::Error::last_os_error());
        }
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        let h = CreateFileW(wide(&tmp.to_string_lossy()).as_ptr(), GENERIC_WRITE, FILE_SHARE_READ, &sa, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, std::ptr::null_mut());
        let err = io::Error::last_os_error();
        LocalFree(sd.cast());
        if h == INVALID_HANDLE_VALUE {
            return Err(err);
        }
        std::fs::File::from_raw_handle(h)
    };
    let mut file = file;
    let written = file.write_all(content).and_then(|()| file.sync_all());
    drop(file);
    let linked = written.and_then(|()| std::fs::hard_link(&tmp, path));
    let _ = std::fs::remove_file(&tmp);
    linked
}

/// `membaton ensure`: waits up to 3 seconds for the daemon.
pub fn ensure_cli(home: &Home, exe: &Path) -> Result<(), String> {
    match ensure(home, exe, Duration::from_secs(3)) {
        Outcome::Ready(_) => Ok(()),
        o => Err(o.cause().unwrap_or("not ready").to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a job that kills on close and lets nothing break away refuses a daemon that must outlive it.
    #[test]
    fn a_job_refuses_breakaway_when_it_kills_on_close_and_lets_nothing_break_away() {
        const KILL: u32 = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        const OK: u32 = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        const SILENT: u32 = JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        for (flags, refuses) in [(0, false), (KILL, true), (OK, false), (SILENT, false), (KILL | OK, false), (KILL | SILENT, false), (KILL | OK | SILENT, false)] {
            assert_eq!(refuses_breakaway(flags), refuses, "{flags:#x}");
        }
    }

    /// A polling pause (the token retry, the handoff's waits, the Codex grace) never sleeps past its deadline, and none
    /// starts once it has passed (0016 spec 6: nothing waits past it).
    #[test]
    fn a_polling_pause_ends_by_its_deadline() {
        for step in [Duration::from_millis(20), Duration::from_millis(50), Duration::from_millis(100)] {
            assert_eq!(pause(step, Instant::now() + Duration::from_secs(1)), step);
            assert!(pause(step, Instant::now() + Duration::from_millis(1)) <= Duration::from_millis(1));
            assert_eq!(pause(step, Instant::now()), Duration::ZERO);
            let past = Instant::now().checked_sub(Duration::from_millis(10)).unwrap();
            assert_eq!(pause(step, past), Duration::ZERO);
        }
    }
}
