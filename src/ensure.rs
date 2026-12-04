//! `ensure` (spec sections 1 and 2): make sure a daemon with a correct `/health` proof answers on
//! the effective port, creating the token and starting the daemon when nothing answers.

use crate::client::{self, Health, Probe};
use crate::daemon::{self, Home, LockState};
use crate::{auth, settings};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// One `/health` request gets at most this long, so a listener that never answers costs little.
const PROBE: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(100);
const ERROR_ACCESS_DENIED: i32 = 5;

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
    Error(String),
}

impl Outcome {
    /// The one-line cause for `hook.log` (`None` when ready).
    pub fn cause(&self) -> Option<&str> {
        match self {
            Outcome::Ready(_) => None,
            Outcome::WrongProof(c) | Outcome::NoAnswer(c) | Outcome::BreakawayRefused(c) | Outcome::Error(c) => Some(c),
        }
    }
}

/// `ensure_with` starting the daemon through `spawn_detached`; `exe` is the daemon executable.
pub fn ensure(home: &Home, exe: &Path, wait: Duration) -> Outcome {
    ensure_with(home, exe, wait, &spawn_detached)
}

pub type Spawn<'a> = &'a dyn Fn(&Path, &[String], &[(String, String)]) -> io::Result<()>;

/// `wait` is how long to poll for a daemon that is being started; 0 polls nothing. Every request also
/// ends by `max(wait, PROBE)` after the call began.
pub fn ensure_with(home: &Home, exe: &Path, wait: Duration, spawn: Spawn) -> Outcome {
    let t0 = Instant::now();
    let poll_until = t0 + wait;
    let end = t0 + wait.max(PROBE);
    let settings = settings::load_from_env(&home.dir).settings;
    let port = match daemon::effective_port(home, &settings) {
        Ok(p) => p,
        Err(e) => return Outcome::Error(e),
    };
    let token = match read_existing(&home.dir, Duration::from_secs(1)) {
        Ok(t) => t,
        Err(e) => return Outcome::Error(e),
    };
    let probe = |token: Option<&str>| client::probe(port, token, (Instant::now() + PROBE).min(end));
    match probe(token.as_deref()) {
        Probe::Ok(health) if health.api == daemon::API => return Outcome::Ready(Ready { port, token: token.unwrap_or_default(), health }),
        Probe::Ok(health) => {
            // The proof was correct, so the token is known: replace the daemon of another api.
            let token = token.unwrap_or_default();
            let auth = format!("Bearer {token}");
            let until = (Instant::now() + Duration::from_secs(3)).min(end);
            match client::request_until(port, "POST", "/admin/shutdown", &[("Authorization", &auth)], b"", until) {
                Ok(r) if r.status == 200 => {}
                Ok(r) => return Outcome::Error(format!("shutdown of the daemon with api {} refused (HTTP {})", health.api, r.status)),
                Err(e) => return Outcome::Error(format!("shutdown request failed: {e}")),
            }
            loop {
                match daemon::read_lock(&home.dir) {
                    Ok(LockState::Free) => break,
                    Ok(_) if Instant::now() < poll_until => std::thread::sleep(POLL),
                    Ok(_) => return Outcome::NoAnswer(format!("the daemon with api {} was told to stop but still holds daemon.lock", health.api)),
                    Err(e) => return Outcome::Error(format!("cannot read daemon.lock: {e}")),
                }
            }
        }
        Probe::WrongProof(c) => return Outcome::WrongProof(c),
        Probe::NoAnswer(_) => {}
    }
    // No daemon: token, then start.
    let token = match ensure_token(&home.dir) {
        Ok(t) => t,
        Err(e) => return Outcome::Error(e),
    };
    // reading: a held daemon.lock means a daemon is starting or does not answer yet, so none is started on top of it.
    match daemon::read_lock(&home.dir) {
        Ok(LockState::Free) => {
            let env = match daemon_env() {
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
    let mut last = String::from("the daemon was started; not waiting for it");
    while Instant::now() < poll_until {
        match probe(Some(&token)) {
            Probe::Ok(health) if health.api == daemon::API => return Outcome::Ready(Ready { port, token, health }),
            Probe::Ok(health) => return Outcome::Error(format!("the started daemon reports api {}, expected {}", health.api, daemon::API)),
            Probe::WrongProof(c) => return Outcome::WrongProof(c),
            Probe::NoAnswer(c) => last = c,
        }
        std::thread::sleep(POLL);
    }
    Outcome::NoAnswer(last)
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

/// The daemon's whole environment (spec section 1 "Process environment"); nothing is inherited.
pub fn daemon_env() -> Result<Vec<(String, String)>, String> {
    use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
    use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_RoamingAppData};
    let s = |p: PathBuf| p.to_string_lossy().into_owned();
    let local = daemon::known_folder(&FOLDERID_LocalAppData, "LocalAppData")?;
    let mut buf = [0u16; 520];
    // SAFETY: a writable buffer of 520 UTF-16 units; the result is its used length.
    let n = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return Err("GetWindowsDirectoryW failed".into());
    }
    let root = String::from_utf16_lossy(&buf[..n]);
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
                    CloseHandle(pi.hProcess);
                    CloseHandle(pi.hThread);
                    Ok(())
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
/// that exists but is not complete yet (its creator is still writing) is retried for up to `retry`.
fn read_existing(home: &Path, retry: Duration) -> Result<Option<String>, String> {
    let until = Instant::now() + retry;
    loop {
        if !auth::token_path(home).exists() {
            return Ok(None);
        }
        match auth::read_token(home) {
            Ok(t) => return Ok(Some(t)),
            Err(e) if Instant::now() >= until => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// The master token, created when absent and `daemon.lock` is free (spec section 2): the file is made
/// with `CREATE_NEW` and a user-only ACL before any content is written; a process that loses the race
/// reads the winner's file.
pub fn ensure_token(home: &Path) -> Result<String, String> {
    if let Some(t) = read_existing(home, Duration::from_secs(2))? {
        return Ok(t);
    }
    if daemon::read_lock(home).map_err(|e| e.to_string())? != LockState::Free {
        return Err("daemon.lock is held but there is no token file; not creating a new one".into());
    }
    std::fs::create_dir_all(home).map_err(|e| format!("cannot create {}: {e}", home.display()))?;
    match create_token(&auth::token_path(home)) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => read_existing(home, Duration::from_secs(2))?.ok_or_else(|| "the token file vanished".into()),
        Err(e) => Err(format!("cannot create the token file: {e}")),
    }
}

/// A new token file readable and writable by the current user only: a protected DACL with one entry.
/// It is written whole under a temporary name and then hard-linked into place, which fails if the token
/// file exists, so no process ever sees an empty or partial token.
fn create_token(path: &Path) -> io::Result<String> {
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), auth::hex(&auth::random_bytes(4))));
    use std::io::Write;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ};
    let sid = crate::port::user_sid()?;
    // reading: the protected DACL `D:P(A;;FA;;;<user SID>)` grants the current user full access and nobody else.
    let sddl = wide(&format!("D:P(A;;FA;;;{sid})"));
    let token = auth::hex(&auth::random_bytes(32));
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
    let written = file.write_all(token.as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    let linked = written.and_then(|()| std::fs::hard_link(&tmp, path));
    let _ = std::fs::remove_file(&tmp);
    linked.map(|()| token)
}

/// `membaton ensure`: waits up to 3 seconds for the daemon.
pub fn ensure_cli(home: &Home, exe: &Path) -> Result<(), String> {
    match ensure(home, exe, Duration::from_secs(3)) {
        Outcome::Ready(_) => Ok(()),
        o => Err(o.cause().unwrap_or("not ready").to_string()),
    }
}
