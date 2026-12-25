//! Install folder, update and handoff (0003 spec section 7): where the exe lives, the session-start check,
//! the upgrader (guard, download, swap, handoff, rollback), the sweep and the start storm guard.

use crate::client::{self, Probe};
use crate::daemon::{self, Home, LockState};
use crate::ensure::{self, Child};
use crate::release::{self, Release, Version};
use crate::{auth, hooklog, proc, settings};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const EXE: &str = "membaton.exe";
pub const HELPER_PREFIX: &str = "mcp-headers-codex-";
const HOUR: Duration = Duration::from_secs(3600);
const POLL: Duration = Duration::from_millis(50);

// ---- where the exe lives ----

/// `<LocalAppData Known Folder>\membaton\bin`, or `<test home>\install` with a test home.
pub fn install_dir(home: &Home) -> Result<PathBuf, String> {
    if home.test {
        return Ok(home.dir.join("install"));
    }
    use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;
    Ok(daemon::known_folder(&FOLDERID_LocalAppData, "LocalAppData")?.join("membaton").join("bin"))
}

/// The folder of 0.1.x's Codex helper copies, which the sweep deletes.
pub fn helper_dir(home: &Home) -> PathBuf {
    home.dir.join("bin")
}

/// The executable `ensure` starts: the installed exe, or this one with a test home or when none is installed.
pub fn start_exe(home: &Home) -> Result<PathBuf, String> {
    let current = std::env::current_exe().map_err(|e| format!("cannot find the executable: {e}"))?;
    if home.test {
        return Ok(current);
    }
    let exe = install_dir(home)?.join(EXE);
    Ok(if exe.is_file() { exe } else { current })
}

/// Both paths name the same existing file (resolved, compared case-insensitively).
pub fn same_file(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| dunce::canonicalize(p).ok().map(|p| p.to_string_lossy().to_lowercase());
    matches!((norm(a), norm(b)), (Some(x), Some(y)) if x == y)
}

// ---- upgrade.lock ----

pub fn lock_path(home: &Home) -> PathBuf {
    home.dir.join("upgrade.lock")
}

/// Holds `upgrade.lock`, retrying for up to `retry`; `None` when another process keeps it.
pub fn hold_lock(home: &Home, retry: Duration) -> io::Result<Option<File>> {
    std::fs::create_dir_all(&home.dir)?;
    let until = Instant::now() + retry;
    loop {
        if let Some(f) = daemon::hold(&lock_path(home))? {
            return Ok(Some(f));
        }
        if Instant::now() >= until {
            return Ok(None);
        }
        std::thread::sleep(ensure::pause(POLL, until));
    }
}

/// `upgrade.lock` is held by the upgrader, setup or uninstall (unreadable: not held).
pub fn lock_held(home: &Home) -> bool {
    daemon::is_held(&lock_path(home)).unwrap_or(false)
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

// ---- the start storm guard ----

const STORM_WINDOW_MS: i64 = 600_000;
const STORM_MAX: usize = 5;
const STARTS_KEPT: usize = 10;
pub const STORM_CAUSE: &str = "it was started 5 times in 10 minutes";

/// The start times in `state/starts`; a file that cannot be read whole reads as empty.
pub fn read_starts(path: &Path) -> Vec<i64> {
    std::fs::read_to_string(path).ok().and_then(|t| t.lines().map(|l| l.parse::<i64>().ok()).collect()).unwrap_or_default()
}

/// Whether 5 recorded starts fall within the 10 minutes before `now`: `ensure` then starts nothing (0016 spec 6).
pub fn start_storm(home: &Home, now: i64) -> bool {
    read_starts(&home.dir.join("state").join("starts")).iter().filter(|&&t| t <= now && now - t < STORM_WINDOW_MS).count() >= STORM_MAX
}

/// Records a daemon start; the daemon that took `daemon.lock` calls it, whatever the guard holds (0016 spec 6). The file
/// keeps the last 10 times and is replaced atomically under `state/starts.lock`; `Err` when it cannot be written.
pub fn record_start(home: &Home, now: i64) -> Result<(), String> {
    let state = home.dir.join("state");
    let _ = std::fs::create_dir_all(&state);
    let until = Instant::now() + Duration::from_secs(1);
    // reading: when the lock cannot be had within 1 second the start is still recorded, without it.
    let _lock = loop {
        match daemon::hold(&state.join("starts.lock")) {
            Ok(Some(f)) => break Some(f),
            Ok(None) if Instant::now() < until => std::thread::sleep(ensure::pause(POLL, until)),
            _ => break None,
        }
    };
    let path = state.join("starts");
    let mut times = read_starts(&path);
    times.push(now);
    let keep = times.len().saturating_sub(STARTS_KEPT);
    let text: String = times[keep..].iter().map(|t| format!("{t}\n")).collect();
    write_atomic(&path, text.as_bytes()).map_err(|e| e.to_string())
}

// ---- the guard ----

const GUARD_GAP_MS: i64 = 600_000;
const GUARD_MAX: usize = 3;

/// `state/upgrade.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guard {
    pub target: Option<String>,
    pub attempts: Vec<i64>,
    pub outcome: Option<String>,
    pub cause: Option<String>,
    pub backup: Option<String>,
}

pub fn guard_path(home: &Home) -> PathBuf {
    home.dir.join("state").join("upgrade.json")
}

/// Missing or unreadable: an empty guard.
pub fn read_guard(home: &Home) -> Guard {
    std::fs::read(guard_path(home)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn write_guard(home: &Home, g: &Guard) -> io::Result<()> {
    std::fs::create_dir_all(home.dir.join("state"))?;
    write_atomic(&guard_path(home), &serde_json::to_vec(g).unwrap_or_default())
}

/// `membaton update` and `setup` start the guard over.
pub fn reset_guard(home: &Home) {
    let _ = std::fs::remove_file(guard_path(home));
}

/// A target newer than the guard's starts over; the guard's own target is tried at most once per 10 minutes
/// and 3 times in all; an older one waits for a reset.
pub fn guard_allows(g: &Guard, target: Version, now: i64) -> bool {
    match g.target.as_deref().and_then(Version::parse) {
        None => true,
        Some(t) if target > t => true,
        Some(t) if target == t => g.attempts.len() < GUARD_MAX && g.attempts.iter().all(|&a| now - a >= GUARD_GAP_MS),
        Some(_) => false,
    }
}

pub fn record_attempt(g: &mut Guard, target: Version, now: i64) {
    if g.target.as_deref().and_then(Version::parse) != Some(target) {
        *g = Guard { target: Some(target.to_string()), ..Guard::default() };
    }
    g.attempts.push(now);
    (g.outcome, g.cause, g.backup) = (None, None, None);
}

// ---- the session-start check ----

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Check {
    /// The update failure and old-plugin notices for the `systemMessage`.
    pub notice: Option<String>,
    /// The `release.json` to start the upgrader with.
    pub start: Option<PathBuf>,
}

/// Reads the plugin root's `release.json` (invalid or absent: logged) against this exe; `running` is the
/// version of the daemon that answered, which ends the update failure notice when it is the target.
pub fn session_start_check(home: &Home, plugin_root: Option<&Path>, running: Option<&str>, log: &dyn Fn(&str)) -> Check {
    let mut notices = Vec::new();
    let g = read_guard(home);
    if let (Some(target), Some(outcome)) = (&g.target, &g.outcome)
        && outcome != "updated"
        && running != Some(target.as_str())
    {
        notices.push(format!("MemBaton could not update to {target}: {}. Run `membaton doctor`.", g.cause.as_deref().unwrap_or(outcome)));
    }
    let mut start = None;
    if let Some(root) = plugin_root {
        let path = root.join("release.json");
        match release::read(&path) {
            Err(e) => log(&e),
            Ok(rel) => match rel.version.cmp(&Version::current()) {
                std::cmp::Ordering::Greater if guard_allows(&g, rel.version, auth::now_ms()) => start = Some(path),
                std::cmp::Ordering::Greater => log(&format!("the update guard holds back {}", rel.version)),
                std::cmp::Ordering::Equal => {}
                // a 0.1.x plugin's MCP entry (no relay) fails with this exe
                std::cmp::Ordering::Less if rel.api != daemon::API || !has_relay(root) => notices.push(format!(
                    "The MemBaton plugin {} is older than MemBaton {}; run `membaton update`.",
                    rel.version,
                    daemon::VERSION
                )),
                std::cmp::Ordering::Less => {}
            },
        }
    }
    Check { notice: (!notices.is_empty()).then(|| notices.join(" ")), start }
}

/// The plugin root's `.mcp.json` starts the relay (`mcp-relay`, 0003 spec section 4).
pub fn has_relay(plugin_root: &Path) -> bool {
    std::fs::read_to_string(plugin_root.join(".mcp.json")).is_ok_and(|t| t.contains("mcp-relay"))
}

pub const PROXY_VARS: [&str; 4] = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"];

/// The upgrader's environment: the daemon's, plus the session-start's own proxy variables for `curl.exe`.
pub fn upgrader_env(base: Vec<(String, String)>, get: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let mut env = base;
    env.extend(PROXY_VARS.iter().filter_map(|k| get(k).filter(|v| !v.is_empty()).map(|v| (k.to_string(), v))));
    env
}

pub fn upgrader_args(home: &Home, release_path: &Path) -> Vec<String> {
    let mut a = vec!["upgrade".to_string(), release_path.to_string_lossy().into_owned()];
    if home.test {
        a.push("--home".into());
        a.push(home.dir.to_string_lossy().into_owned());
    }
    a
}

/// Starts `<exe> upgrade <release.json>` detached like the daemon.
pub fn start_upgrader(home: &Home, release_path: &Path) -> Result<(), String> {
    let exe = start_exe(home)?;
    let env = ensure::daemon_start_env()?;
    ensure::spawn_detached(&exe, &upgrader_args(home, release_path), &env).map_err(|e| {
        let what = if e.raw_os_error() == Some(5) { "breakaway refused: " } else { "" };
        format!("{what}cannot start the upgrader {}: {e}", exe.display())
    })
}

// ---- the upgrader ----

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The wait while `daemon.lock` is held and empty (migrating or binding).
    pub migrate: Duration,
    /// The wait for a stopped daemon to free `daemon.lock`.
    pub stop: Duration,
    /// The wait for a new daemon to take `daemon.lock`, and for a process that freed it to end.
    pub start: Duration,
    /// The wait for `/health` with a correct proof: from the new daemon, and from an old one holding the lock with its port.
    pub health: Duration,
    /// Retries of a refused open or rename.
    pub retry: Duration,
    pub bind_retry: Duration,
    /// `false` only in tests (an older Cargo's test job refuses breakaway).
    pub breakaway: bool,
}

impl Default for Limits {
    fn default() -> Limits {
        let s = Duration::from_secs;
        Limits { migrate: s(600), stop: s(10), start: s(10), health: s(10), retry: s(20), bind_retry: s(10), breakaway: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    /// Nothing was tried (lock held, release not newer or invalid, guard).
    Skipped(String),
    Done { outcome: String, cause: Option<String> },
}

type Outcome = (&'static str, Option<String>, Option<String>);

/// `membaton upgrade <release.json>`. `source` (tests) replaces the download.
pub fn run(home: &Home, release_path: &Path, source: Option<&Path>, l: &Limits) -> Run {
    let log = |c: &str| hooklog::append(&home.dir, "membaton", "upgrade", c);
    let skip = |c: String| {
        log(&c);
        Run::Skipped(c)
    };
    let _lock = match hold_lock(home, Duration::from_secs(1)) {
        Ok(Some(f)) => f,
        Ok(None) => return skip("upgrade.lock is held: another update runs".into()),
        Err(e) => return skip(format!("cannot open upgrade.lock: {e}")),
    };
    let rel = match release::read(release_path) {
        Ok(r) => r,
        Err(e) => return skip(e),
    };
    if rel.version <= Version::current() {
        return skip(format!("release {} is not newer than {}", rel.version, Version::current()));
    }
    let mut g = read_guard(home);
    let now = auth::now_ms();
    if !guard_allows(&g, rel.version, now) {
        return skip(format!("the update guard holds back {}", rel.version));
    }
    record_attempt(&mut g, rel.version, now);
    let _ = write_guard(home, &g);
    let (outcome, cause, backup) = upgrade(home, &rel, now, source, l);
    (g.outcome, g.cause, g.backup) = (Some(outcome.into()), cause.clone(), backup);
    let _ = write_guard(home, &g);
    log(&format!("{} {outcome}{}", rel.version, cause.as_deref().map(|c| format!(": {c}")).unwrap_or_default()));
    sweep(home);
    Run::Done { outcome: outcome.into(), cause }
}

fn upgrade(home: &Home, rel: &Release, ms: i64, source: Option<&Path>, l: &Limits) -> Outcome {
    let failed = |c: String| ("failed", Some(c), None);
    let dir = match install_dir(home) {
        Ok(d) => d,
        Err(e) => return failed(e),
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return failed(format!("cannot create {}: {e}", dir.display()));
    }
    let dl = dir.join(format!("membaton.{ms}.download"));
    if let Err(c) = download(rel, &dl, source).and_then(|()| verify(rel, &dl, version_limit(home))) {
        // a --version run ended at its limit may still map the file for a moment: deleting it is refused until then
        let _ = retry_io(l.retry, || std::fs::remove_file(&dl));
        return failed(c);
    }
    let before = before_swap(home, &dir.join(EXE), l);
    let swap = match swap(&dir, &dl, l.retry) {
        Ok(s) => s,
        Err(c) => {
            let _ = std::fs::remove_file(&dl);
            return failed(c);
        }
    };
    handoff(home, rel.version, &dir.join(EXE), &swap, l, before)
}

/// setup's install (0003 spec section 5): copies `src` (the running file) beside the exe, then swaps and hands
/// over as the upgrader does. The caller holds `upgrade.lock`.
pub fn install_copy(home: &Home, src: &Path, l: &Limits) -> (String, Option<String>) {
    let (outcome, cause, _) = (|| {
        let dir = install_dir(home).map_err(|e| ("failed", Some(e), None))?;
        std::fs::create_dir_all(&dir).map_err(|e| ("failed", Some(format!("cannot create {}: {e}", dir.display())), None))?;
        let dl = dir.join(format!("membaton.{}.download", auth::now_ms()));
        download_copy(src, &dl).map_err(|e| ("failed", Some(e), None))?;
        let before = before_swap(home, &dir.join(EXE), l);
        let swap = swap(&dir, &dl, l.retry).map_err(|e| {
            let _ = std::fs::remove_file(&dl);
            ("failed", Some(e), None)
        })?;
        Ok::<Outcome, Outcome>(handoff(home, Version::current(), &dir.join(EXE), &swap, l, before))
    })()
    .unwrap_or_else(|o| o);
    (outcome.to_string(), cause)
}

/// `update`'s install of a verified download `dl` in the install folder (0003 spec section 7): the swap and the
/// handoff to `target`, as the upgrader does. The caller holds `upgrade.lock`.
pub fn install_download(home: &Home, dl: &Path, target: Version, l: &Limits) -> (String, Option<String>) {
    let swapped = install_dir(home).and_then(|dir| {
        let before = before_swap(home, &dir.join(EXE), l);
        swap(&dir, dl, l.retry).map(|s| (dir, s, before))
    });
    let (outcome, cause, _) = match swapped {
        Ok((dir, s, before)) => handoff(home, target, &dir.join(EXE), &s, l, before),
        Err(e) => {
            let _ = std::fs::remove_file(dl);
            ("failed", Some(e), None)
        }
    };
    (outcome.to_string(), cause)
}

fn download_copy(s: &Path, dest: &Path) -> Result<(), String> {
    std::fs::copy(s, dest).map(drop).map_err(|e| format!("cannot copy {}: {e}", s.display()))
}

fn download(rel: &Release, dest: &Path, source: Option<&Path>) -> Result<(), String> {
    if let Some(s) = source {
        return download_copy(s, dest);
    }
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut cmd = Command::new(Path::new(&root).join(r"System32\curl.exe"));
    cmd.args(["-s", "-S", "-fL", "--proto", "=https", "--proto-redir", "=https", "--max-filesize", "64M", "--max-time", "300", "-o"]).arg(dest).arg(&rel.url);
    // the deadline: curl's own --max-time plus 30 s (0016 spec 3)
    let out = proc::run(&mut cmd, proc::Opts { stderr: proc::Pipe::Read(4096), ..proc::Opts::new(proc::Kind::Owned, Duration::from_secs(330)) })
        .map_err(|e| format!("cannot run curl.exe: {e}"))?;
    match out.status {
        None => Err("the download did not end within 330 s and was stopped".into()),
        Some(st) if !st.success() => {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(format!("the download failed (curl exit code {}: {})", st.code().unwrap_or(-1), err.trim()))
        }
        Some(_) => Ok(()),
    }
}

/// The SHA-256 of `release.json` and `--version` naming the target.
pub fn verify(rel: &Release, path: &Path, version_limit: Duration) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read the download: {e}"))?;
    let hash: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    if hash != rel.sha256 {
        return Err("the download does not match the SHA-256 in release.json".into());
    }
    drop(bytes);
    let text = exe_version(path, version_limit)?;
    if text != format!("membaton {}", rel.version) {
        return Err(format!("the download reports {text:?}, not membaton {}", rel.version));
    }
    Ok(())
}

/// `--version`'s limit: 10 s. Debug builds, test home: `test-version-timeout-ms` sets it for tests that do not exercise
/// it, so a loaded machine does not read as an exe that does not run (tests/upgrade.rs); the product limit stays.
pub fn version_limit(home: &Home) -> Duration {
    let ms = cfg!(debug_assertions).then_some(home).filter(|h| h.test).and_then(|h| std::fs::read_to_string(h.dir.join("test-version-timeout-ms")).ok());
    ms.and_then(|s| s.trim().parse().ok()).map_or(Duration::from_secs(10), Duration::from_millis)
}

/// The trimmed `--version` output of an executable, within `limit` (`version_limit`).
pub fn exe_version(path: &Path, limit: Duration) -> Result<String, String> {
    let o = proc::Opts { stdout: proc::Pipe::Read(4096), ..proc::Opts::new(proc::Kind::Owned, limit) };
    let out = proc::run(Command::new(path).arg("--version"), o).map_err(|e| format!("cannot run {}: {e}", path.display()))?;
    if out.status.is_none() {
        return Err(format!("{} did not answer --version within {} s", path.display(), limit.as_secs()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// ---- the swap ----

fn retry_io<T>(limit: Duration, mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let until = Instant::now() + limit;
    loop {
        match f() {
            // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                // no wait past the deadline, and no retry started at or after it: the last error
                std::thread::sleep(ensure::pause(Duration::from_millis(500), until));
                if Instant::now() >= until {
                    return Err(e);
                }
            }
            r => return r,
        }
    }
}

fn open_exclusive(p: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).share_mode(0).open(p)
}

/// A rename that never replaces an existing file.
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let w = |p: &Path| p.as_os_str().encode_wide_z();
    // SAFETY: two NUL-terminated wide strings that live through the call.
    if unsafe { MoveFileExW(w(from).as_ptr(), w(to).as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

trait WideZ {
    fn encode_wide_z(&self) -> Vec<u16>;
}

impl WideZ for std::ffi::OsStr {
    fn encode_wide_z(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain([0]).collect()
    }
}

/// 0.1.x's helper copies `mcp-headers-codex-*.exe` in `dir` (renamed old ones too).
pub fn helper_copies(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(HELPER_PREFIX) && n.ends_with(".exe")))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The renames a swap made, so that it can be undone.
#[derive(Debug, Default)]
pub struct Swap {
    done: Vec<(PathBuf, PathBuf)>,
    /// New files to delete once a restore has moved them back.
    new_files: Vec<PathBuf>,
}

/// Opens the new file once exclusively, renames `membaton.exe` to `membaton.old-<ms>.exe` and the new file
/// in. A refused open or rename is retried every 500 ms up to `retry`; a failure restores everything renamed so far.
pub fn swap(dir: &Path, new_file: &Path, retry: Duration) -> Result<Swap, String> {
    let mut s = Swap::default();
    match s.apply(dir, new_file, auth::now_ms(), retry) {
        Ok(()) => Ok(s),
        Err(e) => Err(match s.restore(retry) {
            Ok(()) => e,
            Err(b) => format!("{e}; {b}"),
        }),
    }
}

impl Swap {
    fn rename(&mut self, from: &Path, to: &Path, retry: Duration) -> Result<(), String> {
        retry_io(retry, || move_file(from, to)).map_err(|e| format!("cannot rename {} to {}: {e}", from.display(), to.display()))?;
        self.done.push((from.to_path_buf(), to.to_path_buf()));
        Ok(())
    }

    fn apply(&mut self, dir: &Path, new_file: &Path, ms: i64, retry: Duration) -> Result<(), String> {
        let exclusive = |p: &Path| retry_io(retry, || open_exclusive(p)).map(drop).map_err(|e| format!("cannot open {} exclusively: {e}", p.display()));
        exclusive(new_file)?;
        self.new_files.push(new_file.to_path_buf());
        let live = dir.join(EXE);
        if live.exists() {
            self.rename(&live, &dir.join(format!("membaton.old-{ms}.exe")), retry)?;
        }
        self.rename(new_file, &live, retry)
    }

    /// Undoes every rename in reverse order and deletes the new files.
    pub fn restore(&self, retry: Duration) -> Result<(), String> {
        let mut errors = Vec::new();
        for (from, to) in self.done.iter().rev() {
            if let Err(e) = retry_io(retry, || move_file(to, from)) {
                errors.push(format!("cannot rename {} back to {}: {e}", to.display(), from.display()));
            }
        }
        for f in &self.new_files {
            let _ = std::fs::remove_file(f);
        }
        if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
    }
}

/// Deletes `*.old-*.exe` in the install folder, downloads and temporary copies older than 1 hour, and 0.1.x's
/// helper copies with their folder once it is empty; files in use are skipped.
pub fn sweep(home: &Home) {
    for dir in [install_dir(home).ok(), Some(helper_dir(home))].into_iter().flatten() {
        // after a cut-off swap an old exe can be the only copy: keep the old exes until membaton.exe is back
        let keep_old = Some(&dir) == install_dir(home).ok().as_ref() && !dir.join(EXE).is_file();
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("membaton.") || name.starts_with(HELPER_PREFIX)) {
                continue;
            }
            let old_exe = name.ends_with(".exe") && (name.starts_with(HELPER_PREFIX) || (name.contains(".old-") && !keep_old));
            let partial = name.ends_with(".download") || name.ends_with(".tmp");
            let aged = || e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > HOUR));
            if old_exe || (partial && aged()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    // never recursive: only once 0.1.x's helper folder is empty
    let _ = std::fs::remove_dir(helper_dir(home));
}

// ---- the handoff ----

/// `meta.schema_version`, read only; `None` without a database.
pub fn schema_version(db: &Path) -> Option<String> {
    use rusqlite::OpenFlags;
    if !db.is_file() {
        return None;
    }
    let conn = rusqlite::Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    conn.query_row("SELECT v FROM meta WHERE k='schema_version'", [], |r| r.get(0)).ok()
}

/// The newest migration backup `<db>.v<n>-<ms>.bak` beside the database.
fn newest_backup(db: &Path) -> Option<String> {
    let name = db.file_name()?.to_string_lossy().into_owned();
    std::fs::read_dir(db.parent()?)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().strip_prefix(&format!("{name}.v")).is_some_and(|r| r.ends_with(".bak")))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path().to_string_lossy().into_owned())
}

/// Waits while `daemon.lock` is held and empty; false when it still is at `until`.
fn wait_while_starting(home: &Home, until: Instant) -> bool {
    while matches!(daemon::read_lock(&home.dir), Ok(LockState::Starting)) {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(ensure::pause(POLL, until));
    }
    true
}

/// Waits until `daemon.lock` is free; false at `cap`.
pub fn wait_free(home: &Home, cap: Duration) -> bool {
    let until = Instant::now() + cap;
    loop {
        if matches!(daemon::read_lock(&home.dir), Ok(LockState::Free)) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(ensure::pause(POLL, until));
    }
}

/// The daemon a stop waits for (0016 spec 4).
pub enum Daemon<P = proc::Process> {
    /// No daemon was observed.
    Absent,
    /// The lock holder's process, opened for `SYNCHRONIZE` and identified.
    Held(P),
    /// A daemon was observed, but its process could not be opened or identified: its end cannot be confirmed.
    Unconfirmed,
}

/// The cause when the daemon's end cannot be confirmed.
pub const UNCONFIRMED: &str = "the running daemon's process cannot be opened, so its end cannot be confirmed";

/// Identifies the lock holder of a daemon the caller already observed (its `/health` answered or its lock read
/// Running), so a lock found free since then is not "no daemon": its process may still run. `before` is taken before
/// the first read: the process opened under the pid read must not be newer (a newer one holds a reused pid), and once
/// its handle is held the lock must still name that running pid.
pub fn identify<P>(before: i64, read: &dyn Fn() -> io::Result<LockState>, open: &dyn Fn(u32) -> Option<P>, ctime: &dyn Fn(&P) -> Option<i64>) -> Daemon<P> {
    let Ok(LockState::Running { pid, .. }) = read() else { return Daemon::Unconfirmed };
    let Some(p) = open(pid).filter(|p| ctime(p).is_some_and(|c| c <= before)) else { return Daemon::Unconfirmed };
    match read() {
        Ok(LockState::Running { pid: q, .. }) if q == pid => Daemon::Held(p),
        _ => Daemon::Unconfirmed,
    }
}

/// The daemon the caller observed, identified by `daemon.lock` before it is asked to stop. Debug builds, test home:
/// `test-refuse-open` makes the open fail, and `test-free-first` has a fake daemon free its lock first, its process
/// still running (0016 plan, Tests).
pub fn daemon_process(home: &Home) -> Daemon {
    let before = proc::now_ticks();
    test_free(home, "test-free-first");
    let refused = test_file(home, "test-refuse-open");
    identify(before, &|| daemon::read_lock(&home.dir), &|pid| if refused { None } else { proc::Process::open(pid) }, &proc::Process::ctime)
}

/// Debug builds, test home: the test file `name` exists.
fn test_file(home: &Home, name: &str) -> bool {
    cfg!(debug_assertions) && home.test && home.dir.join(name).exists()
}

/// Debug builds, test home: with the test file `name`, a fake daemon frees `daemon.lock` (`fake-free`), its process still
/// running, and this waits until the lock is free, at most 5 s (0016 plan, Tests).
fn test_free(home: &Home, name: &str) {
    if test_file(home, name) {
        let _ = std::fs::write(home.dir.join("fake-free"), "");
        let until = Instant::now() + Duration::from_secs(5);
        while !matches!(daemon::read_lock(&home.dir), Ok(LockState::Free)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Within `cap`: the daemon `d` has ended and `daemon.lock` is free. A free lock alone is not a stopped daemon, so an
/// unconfirmed one never counts as stopped.
pub fn wait_stopped(home: &Home, d: &Daemon, cap: Duration) -> bool {
    let until = Instant::now() + cap;
    match d {
        Daemon::Absent => wait_free(home, cap),
        Daemon::Held(p) => p.wait(cap) && wait_free(home, until.saturating_duration_since(Instant::now())),
        Daemon::Unconfirmed => false,
    }
}

/// What the handoff learns before the swap (0016 spec 7).
struct Before {
    /// The lock holder found running the installed exe (`installed_holder`), held open.
    installed: Option<proc::Process>,
    /// The end of the migration limit, shared by this wait and the handoff's, so both together wait at most `l.migrate`.
    until: Instant,
    /// The lock was still held and empty at that limit: the handoff ends at once with `failed_after_migration`, whatever
    /// the lock says after the swap.
    timed_out: bool,
}

/// Waits while `daemon.lock` is held and empty (within the migration limit, never ending that process), so a daemon that
/// publishes is identified with its image before the swap renames it; at the limit nothing is identified and the handoff's
/// own wait, already at its end, answers `failed_after_migration`. One helper for the upgrader, setup and `update`.
fn before_swap(home: &Home, live: &Path, l: &Limits) -> Before {
    let until = Instant::now() + l.migrate;
    if matches!(daemon::read_lock(&home.dir), Ok(LockState::Starting)) {
        stage(home, Instant::now(), "pre-swap wait for a starting daemon");
    }
    let timed_out = !wait_while_starting(home, until);
    let installed = if timed_out { None } else { installed_holder(home, live) };
    Before { installed, until, timed_out }
}

/// Before the swap (0016 spec 7): the identified `daemon.lock` holder when its Win32 image is the installed exe `live`, held
/// open so its pid is not reused; a handoff may end it when it gives no `/health` proof.
fn installed_holder(home: &Home, live: &Path) -> Option<proc::Process> {
    let read = || daemon::read_lock(&home.dir);
    let Daemon::Held(p) = identify(proc::now_ticks(), &read, &proc::Process::open, &proc::Process::ctime) else { return None };
    proc::image_path(i64::from(p.pid())).is_some_and(|i| same_file(Path::new(&i), live)).then_some(p)
}

/// When a swap renamed the file this process runs from (0016 spec 7), `setup::delete_after_exit` deletes it once this
/// process has ended; a failure is logged under `what` and the sweep stays the fallback.
pub fn delete_own_image_after_exit(home: &Home, what: &str) {
    let Some(image) = proc::image_path(i64::from(std::process::id())).map(PathBuf::from) else { return };
    let name = image.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let in_install = install_dir(home).is_ok_and(|d| image.parent().is_some_and(|p| same_file(p, &d)));
    if !(name.starts_with("membaton.old-") && name.ends_with(".exe") && in_install) {
        return;
    }
    if let Err(e) = crate::setup::delete_after_exit(std::process::id(), &image, home) {
        hooklog::append(&home.dir, "membaton", what, &format!("{e}; the sweep removes it later"));
    }
}

/// An authenticated `/admin/shutdown` answered 200.
pub fn shutdown(port: u16, token: &str) -> bool {
    let auth = format!("Bearer {token}");
    client::request_until(port, "POST", "/admin/shutdown", &[("Authorization", &auth)], b"", Instant::now() + Duration::from_secs(3)).is_ok_and(|r| r.status == 200)
}

/// Starts `exe daemon run` as `ensure` does, keeping its handle; `bind_retry` only for the new exe.
fn start_daemon(home: &Home, exe: &Path, l: &Limits, bind_retry: Option<Duration>) -> Result<Child, String> {
    let mut args = ensure::daemon_args(home);
    if let Some(r) = bind_retry {
        args.push("--bind-retry-ms".into());
        args.push(r.as_millis().to_string());
    }
    ensure::spawn_child(exe, &args, &ensure::daemon_start_env()?, l.breakaway).map_err(|e| start_failure(exe, &e, l.breakaway && ensure::job_refuses_breakaway()))
}

/// The cause of a start of `exe` that failed. `refusing`: the start asked for breakaway from a job that lets nothing outlive it, where a refused
/// start is that job's doing and a terminal of the user's own is the way out; a bare "access is denied" names neither.
fn start_failure(exe: &Path, e: &io::Error, refusing: bool) -> String {
    let exe = exe.display();
    if refusing && e.raw_os_error() == Some(ensure::ERROR_ACCESS_DENIED) {
        format!("cannot start {exe}: the job this process runs in refuses breakaway ({e}), so the daemon could not outlive it; run `membaton update` (or `membaton setup`) from a terminal window you opened yourself")
    } else {
        format!("cannot start {exe}: {e}")
    }
}

enum Started {
    Port,
    Migrating,
    Exited(u32),
    NoStart,
}

fn wait_started(home: &Home, child: &Child, l: &Limits) -> Started {
    let t0 = Instant::now();
    let mut held = false;
    loop {
        let until = match daemon::read_lock(&home.dir) {
            // only the started child's lock is the new daemon (0016 spec 7)
            Ok(LockState::Running { pid, .. }) if pid == child.pid() => return Started::Port,
            Ok(LockState::Starting) => {
                held = true;
                if t0.elapsed() >= l.migrate {
                    return Started::Migrating;
                }
                t0 + l.migrate
            }
            _ => {
                if let Some(code) = child.wait(Duration::ZERO) {
                    return Started::Exited(code);
                }
                if held {
                    // freed without a port: the process ends, and its exit code says why
                    return child.wait(l.start).map_or(Started::NoStart, Started::Exited);
                }
                if t0.elapsed() >= l.start {
                    return Started::NoStart;
                }
                t0 + l.start
            }
        };
        std::thread::sleep(ensure::pause(POLL, until));
    }
}

fn migrating() -> Outcome {
    ("failed_after_migration", Some("the migration still runs".into()), None)
}

fn swapped_back(swap: &Swap, l: &Limits, cause: String) -> Outcome {
    match swap.restore(l.retry) {
        Ok(()) => ("failed", Some(cause), None),
        Err(e) => ("failed", Some(format!("{cause}; {e}")), None),
    }
}

/// Debug builds, test home: a handoff or rollback stage and the ms since `t0`, appended to `test-stages`, so a failed
/// test names where its time went (0016 plan, Tests).
fn stage(home: &Home, t0: Instant, name: &str) {
    if cfg!(debug_assertions) && home.test {
        use std::io::Write;
        let line = format!("{name} {} ms\n", t0.elapsed().as_millis());
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(home.dir.join("test-stages")).and_then(|mut f| f.write_all(line.as_bytes()));
    }
}

/// `before`: what `before_swap` found.
fn handoff(home: &Home, target: Version, live: &Path, swap: &Swap, l: &Limits, before: Before) -> Outcome {
    let t0 = Instant::now();
    let db = home.dir.join("membaton.db");
    // debug builds, test home: `test-hold-handoff` holds the handoff here, right after the swap, until `test-go-handoff`
    // exists (at most 30 s), so a test can change the lock between the swap and the handoff (0016 plan, Tests)
    if cfg!(debug_assertions) && home.test && home.dir.join("test-hold-handoff").exists() {
        stage(home, t0, "handoff held");
        let until = Instant::now() + Duration::from_secs(30);
        while !home.dir.join("test-go-handoff").exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if before.timed_out || !wait_while_starting(home, before.until) {
        return migrating();
    }
    let schema = schema_version(&db);
    let port = match daemon::effective_port(home, &settings::load_from_env(&home.dir).settings) {
        Ok(p) => p,
        Err(e) => return swapped_back(swap, l, e),
    };
    let token = auth::read_token(&home.dir).ok();
    let answers = |until: Instant| match &token {
        Some(t) => match client::probe(port, Some(t), until) {
            Probe::Ok(h) => Some(h),
            _ => None,
        },
        None => None,
    };
    stage(home, t0, "handoff waited for a starting daemon");
    let holder = || match daemon::read_lock(&home.dir) {
        Ok(LockState::Running { pid, .. }) => Some(pid),
        _ => None,
    };
    // a daemon holding the lock with its port gets `l.health` to give a correct proof (0016 spec 7)
    let first = if holder().is_some() {
        let until = Instant::now() + l.health;
        loop {
            if let Some(h) = answers((Instant::now() + Duration::from_secs(1)).min(until)) {
                break Some(h);
            }
            if Instant::now() >= until || holder().is_none() {
                break None;
            }
            std::thread::sleep(ensure::pause(Duration::from_millis(100), until));
        }
    } else {
        answers(Instant::now() + Duration::from_secs(1))
    };
    stage(home, t0, if first.is_some() { "handoff health: answered" } else { "handoff health: no answer" });
    test_free(home, "test-free-after-health");
    // the daemon seen before the swap is waited for to its end, whatever the lock says since (0016 spec 4)
    let installed = before.installed;
    if let Some(h) = first {
        if Version::parse(&h.version).is_some_and(|v| v > target) {
            return swapped_back(swap, l, format!("a newer daemon {} runs", h.version));
        }
        let old = daemon_process(home);
        stage(home, t0, if matches!(old, Daemon::Unconfirmed) { "handoff identify: unconfirmed" } else { "handoff identify: held" });
        if matches!(old, Daemon::Unconfirmed) {
            return swapped_back(swap, l, UNCONFIRMED.into());
        }
        stage(home, t0, "handoff shutdown request sent");
        let asked = shutdown(port, token.as_deref().unwrap_or_default());
        stage(home, t0, &format!("handoff shutdown answer: {asked}"));
        let until = Instant::now() + l.stop;
        let stopped = wait_stopped(home, &old, l.stop) && installed.as_ref().is_none_or(|p| p.wait(until.saturating_duration_since(Instant::now())));
        stage(home, t0, &format!("handoff handle wait: {stopped}"));
        if !stopped {
            return swapped_back(swap, l, "the running daemon did not stop".into());
        }
    } else if let Some(pid) = holder() {
        // no proof: only the process that ran the installed exe before the swap is ended
        let Some(p) = installed.filter(|p| p.pid() == pid) else {
            return swapped_back(swap, l, format!("the running daemon (pid {pid}) does not answer; end it with `taskkill /PID {pid}`, then start a new session"));
        };
        proc::terminate(i64::from(pid));
        let stopped = wait_stopped(home, &Daemon::Held(p), l.stop);
        stage(home, t0, &format!("handoff old daemon ended: {stopped}"));
        if !stopped {
            return swapped_back(swap, l, "the running daemon did not stop".into());
        }
    } else if let Some(p) = installed {
        // its lock is free but a free lock is not a stopped daemon: never ended, only waited for
        let stopped = p.wait(l.stop);
        stage(home, t0, &format!("handoff old daemon ended: {stopped}"));
        if !stopped {
            return swapped_back(swap, l, "the running daemon did not stop".into());
        }
    }
    let child = match start_daemon(home, live, l, Some(l.bind_retry)) {
        Ok(c) => c,
        Err(e) => return rollback(home, live, swap, &schema, l, e, None, None),
    };
    stage(home, t0, "handoff new start");
    let started = wait_started(home, &child, l);
    stage(home, t0, "handoff new daemon took its lock or ended");
    let cause = match started {
        Started::Port => {
            let until = Instant::now() + l.health;
            loop {
                if answers((Instant::now() + Duration::from_secs(1)).min(until)).is_some_and(|h| h.version == target.to_string()) {
                    stage(home, t0, "handoff new daemon answered");
                    return ("updated", None, None);
                }
                if Instant::now() >= until {
                    break;
                }
                std::thread::sleep(ensure::pause(Duration::from_millis(100), until));
            }
            format!("the new daemon did not answer /health as {target} within {} s", l.health.as_secs())
        }
        Started::Migrating => return migrating(),
        Started::Exited(code) if code == daemon::EXIT_BIND_REFUSED as u32 => {
            return rollback(home, live, swap, &schema, l, String::new(), Some(port), Some(&child));
        }
        Started::Exited(code) => format!("the new daemon ended with exit code {code}"),
        Started::NoStart => {
            // debug builds, test home: `test-kill-unsent` sends no kill, so rollback finds the child's handle not yet
            // signalled, as after a kill that has not taken effect (0016 plan, Tests)
            if !test_file(home, "test-kill-unsent") {
                child.kill();
            }
            "the new daemon did not take daemon.lock".into()
        }
    };
    rollback(home, live, swap, &schema, l, cause, None, Some(&child))
}

/// Stops the new daemon, then keeps the new exe when the schema moved on, else swaps back and starts the old
/// daemon (none after a bind refused as in use, whose port is `refused_port`). `child`: the new daemon the handoff
/// started, waited for to its end even when its lock is free.
#[allow(clippy::too_many_arguments)]
fn rollback(home: &Home, live: &Path, swap: &Swap, schema: &Option<String>, l: &Limits, cause: String, refused_port: Option<u16>, child: Option<&Child>) -> Outcome {
    let t0 = Instant::now();
    test_free(home, "test-free-before-rollback");
    let mut new = Daemon::Absent;
    if let Ok(LockState::Running { pid, port }) = daemon::read_lock(&home.dir) {
        new = daemon_process(home);
        stage(home, t0, if matches!(new, Daemon::Unconfirmed) { "rollback identify: unconfirmed" } else { "rollback identify: held" });
        stage(home, t0, "rollback shutdown request sent");
        let asked = auth::read_token(&home.dir).ok().is_some_and(|t| shutdown(port, &t));
        stage(home, t0, &format!("rollback shutdown answer: {asked}"));
        // only a process running the current membaton.exe is ended; a renamed old exe never matches
        if !asked && proc::image_path(i64::from(pid)).is_some_and(|i| same_file(Path::new(&i), live)) {
            proc::terminate(i64::from(pid));
        }
    }
    let until = Instant::now() + l.stop;
    let stopped = wait_stopped(home, &new, l.stop) && child.is_none_or(|c| c.wait(until.saturating_duration_since(Instant::now())).is_some());
    stage(home, t0, &format!("rollback handle wait: {stopped}"));
    if !stopped {
        // restoring under a daemon that still runs would leave it running from the renamed file
        return ("failed", Some(format!("{cause}; the new daemon did not stop, so the update was not undone; run `membaton daemon stop`, then `membaton setup`")), None);
    }
    let cause = match refused_port {
        Some(p) => format!("port {p} is in use (connections still closing, or another program); the next session start retries; run `membaton setup` if it stays in use"),
        None => cause,
    };
    let db = home.dir.join("membaton.db");
    if schema_version(&db) != *schema {
        let backup = newest_backup(&db);
        let note = backup.as_deref().map(|b| format!(" (backup {b})")).unwrap_or_default();
        return ("failed", Some(format!("{cause}; the database schema changed, so the new version stays{note}")), backup);
    }
    if let Err(e) = swap.restore(l.retry) {
        return ("failed", Some(format!("{cause}; {e}")), None);
    }
    if refused_port.is_some() {
        return ("failed", Some(cause), None);
    }
    let started = start_daemon(home, live, l, None);
    stage(home, t0, "rollback old start");
    match started {
        Ok(_) => ("rolled_back", Some(cause), None),
        // the job that refused the new daemon refuses the old one too: its cause is told once
        Err(e) if e == cause && e == start_failure(live, &io::Error::from_raw_os_error(ensure::ERROR_ACCESS_DENIED), true) => {
            ("rolled_back", Some(format!("{cause}; the previous version is back, and the next session start tries its daemon again")), None)
        }
        Err(e) => ("rolled_back", Some(format!("{cause}; {e}")), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sharing() -> io::Result<usize> {
        Err(io::Error::from_raw_os_error(32))
    }

    /// The job's own cause is given only for a start refused as denied by a job that lets nothing break away; any other failure keeps its text.
    #[test]
    fn a_start_failure_names_the_job_only_when_that_job_refused_it() {
        let exe = Path::new("membaton.exe");
        for (code, refusing, named) in [(5, true, true), (5, false, false), (2, true, false), (2, false, false)] {
            let e = io::Error::from_raw_os_error(code);
            let cause = start_failure(exe, &e, refusing);
            assert_eq!(cause.contains("refuses breakaway"), named, "{cause}");
            assert_eq!(cause == format!("cannot start membaton.exe: {e}"), !named, "{cause}");
        }
    }

    /// A retry budget is a deadline: one already passed, or shorter than a pause, starts no retry and returns the last
    /// error; a retry within the budget still runs.
    #[test]
    fn retry_io_starts_no_retry_past_its_deadline() {
        for limit in [Duration::ZERO, Duration::from_millis(50)] {
            let mut calls = 0;
            let r = retry_io(limit, || {
                calls += 1;
                sharing()
            });
            assert_eq!((calls, r.map_err(|e| e.raw_os_error())), (1, Err(Some(32))), "{limit:?}");
        }
        let mut calls = 0;
        let r = retry_io(Duration::from_secs(60), || {
            calls += 1;
            if calls == 1 { sharing() } else { Ok(calls) }
        });
        assert_eq!(r.ok(), Some(2));
    }
}
