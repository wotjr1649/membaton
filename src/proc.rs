//! Process creation time and liveness (spec section 4 "Session binding"), for the pid-reuse check,
//! the ancestor walk of spec section 3, and the one runner of every child process started with a deadline (0016 spec 3).

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
};
use std::time::Duration;

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful OpenProcess and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

fn open(pid: i64, access: u32) -> Option<Handle> {
    let pid = u32::try_from(pid).ok().filter(|&p| p != 0)?;
    // SAFETY: plain call; a null result means failure.
    let h = unsafe { OpenProcess(access, 0, pid) };
    (!h.is_null()).then_some(Handle(h))
}

/// The `lpCreationTime` FILETIME of `GetProcessTimes`: 100 ns ticks since 1601.
fn creation(h: &Handle) -> Option<i64> {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
    // SAFETY: a valid handle and four writable FILETIMEs.
    let ok = unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) } != 0;
    ok.then(|| (i64::from(c.dwHighDateTime) << 32) | i64::from(c.dwLowDateTime))
}

/// Creation time of the process, or None when it cannot be opened (ended, or access denied).
pub fn creation_time(pid: i64) -> Option<i64> {
    creation(&open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?)
}

/// The process runs and has this creation time. An open handle to an ended process is signaled,
/// so it does not count as alive; the creation time rules out a reused pid.
pub fn is_alive(pid: i64, ctime: i64) -> bool {
    let Some(h) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE) else { return false };
    // SAFETY: a valid handle with SYNCHRONIZE access; a zero timeout only polls.
    let running = unsafe { WaitForSingleObject(h.0, 0) } == WAIT_TIMEOUT;
    running && creation(&h) == Some(ctime)
}

/// The process has ended (section 16): its pid no longer exists, it has exited, or its creation time
/// differs. A process that cannot be opened for another reason (access denied) counts as live.
pub fn has_ended(pid: i64, ctime: i64) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, GetLastError};
    let Ok(id) = u32::try_from(pid) else { return true };
    // SAFETY: plain call; the error is read right after it, before anything else can reset it.
    let (h, err) = unsafe { (OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, id), GetLastError()) };
    if h.is_null() {
        return err == ERROR_INVALID_PARAMETER;
    }
    let h = Handle(h);
    // SAFETY: a valid handle with SYNCHRONIZE access; a zero timeout only polls.
    let exited = unsafe { WaitForSingleObject(h.0, 0) } != WAIT_TIMEOUT;
    exited || creation(&h).is_some_and(|c| c != ctime)
}

/// A process opened for `SYNCHRONIZE`, so its end can be waited for (0016 spec 4). While it is open its pid is not reused.
pub struct Process(Handle);

impl Process {
    pub fn open(pid: u32) -> Option<Process> {
        open(i64::from(pid), PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE).map(Process)
    }

    /// The process id.
    pub fn pid(&self) -> u32 {
        // SAFETY: a valid process handle.
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(self.0.0) }
    }

    /// The creation time (FILETIME ticks, as `creation_time`).
    pub fn ctime(&self) -> Option<i64> {
        creation(&self.0)
    }

    /// `open` with `PROCESS_TERMINATE` too, so `end` can end it through this handle.
    pub fn open_to_end(pid: u32) -> Option<Process> {
        use windows_sys::Win32::System::Threading::PROCESS_TERMINATE;
        open(i64::from(pid), PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE | PROCESS_TERMINATE).map(Process)
    }

    /// Ends the process through this handle; false when it was opened without `PROCESS_TERMINATE` or the end failed.
    pub fn end(&self) -> bool {
        // SAFETY: a valid process handle.
        unsafe { windows_sys::Win32::System::Threading::TerminateProcess(self.0.0, 1) != 0 }
    }

    /// True once the process has ended, waiting at most `d`.
    pub fn wait(&self, d: std::time::Duration) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        // SAFETY: a valid handle with SYNCHRONIZE access.
        unsafe { WaitForSingleObject(self.0.0, u32::try_from(d.as_millis()).unwrap_or(u32::MAX - 1)) == WAIT_OBJECT_0 }
    }
}

/// The current time in FILETIME ticks (100 ns since 1601), the unit of creation times.
pub fn now_ticks() -> i64 {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (unix.as_nanos() / 100) as i64 + 116_444_736_000_000_000
}

/// What the walk needs to know about one process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub parent: i64,
    pub ctime: i64,
    /// The file-name part of the image path.
    pub image: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ancestor {
    pub pid: i64,
    pub ctime: i64,
    pub image: String,
}

/// The ancestors of `start`, parent first, at most `max`. It continues only while a child's creation
/// time is later than its parent's, and stops at a process `lookup` cannot describe (not openable,
/// ended). A parent not created earlier than its child is a reused pid: it is "cannot be determined"
/// and not listed.
pub fn walk(start: i64, max: usize, lookup: &dyn Fn(i64) -> Option<Info>) -> Vec<Ancestor> {
    walk_until(start, max, lookup, &|_| false)
}

/// `walk`, ending after the first ancestor for which `stop` is true.
fn walk_until(start: i64, max: usize, lookup: &dyn Fn(i64) -> Option<Info>, stop: &dyn Fn(&Ancestor) -> bool) -> Vec<Ancestor> {
    let mut out = Vec::new();
    let Some(mut child) = lookup(start) else { return out };
    while out.len() < max {
        let pid = child.parent;
        let Some(p) = lookup(pid).filter(|p| p.ctime < child.ctime) else { break };
        let a = Ancestor { pid, ctime: p.ctime, image: p.image.clone() };
        let last = stop(&a);
        out.push(a);
        if last {
            break;
        }
        child = p;
    }
    out
}

/// The image name of `start`'s parent, None when the parent cannot be determined.
pub fn parent_image(start: i64, lookup: &dyn Fn(i64) -> Option<Info>) -> Option<String> {
    walk(start, 1, lookup).into_iter().next().map(|a| a.image)
}

fn image_name(pid: i64) -> Option<String> {
    image_path(pid).map(|p| p.rsplit('\\').next().unwrap_or("").to_string())
}

/// The Win32 image path (`QueryFullProcessImageNameW` flags 0), which names a renamed running exe by its new name.
pub fn image_path(pid: i64) -> Option<String> {
    use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: a valid handle and a buffer of `len` UTF-16 units; `len` receives the length written.
    let ok = unsafe { QueryFullProcessImageNameW(h.0, 0, buf.as_mut_ptr(), &mut len) } != 0;
    ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

/// The Win32 image path of every process, and how many images of this user's processes could not be read (0016 spec 7).
pub fn images() -> (Vec<String>, usize) {
    readable(user_processes().into_iter().map(|(pid, mine)| (mine, image_path(pid))))
}

/// The images read, and the count of this user's processes (`true`) whose image is `None`; another account's is not counted.
pub fn readable(list: impl IntoIterator<Item = (bool, Option<String>)>) -> (Vec<String>, usize) {
    let (mut paths, mut unread) = (Vec::new(), 0);
    for (mine, image) in list {
        match image {
            Some(p) => paths.push(p),
            None if mine => unread += 1,
            None => {}
        }
    }
    (paths, unread)
}

/// Every process (pid 0 left out) and whether it runs as this process's user, read from `WTSEnumerateProcessesW` without
/// opening it. When that list or this user's SID cannot be read, every process of a snapshot counts as this user's.
fn user_processes() -> Vec<(i64, bool)> {
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::System::RemoteDesktop::{WTS_CURRENT_SERVER_HANDLE, WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory};
    let all = || parents().into_keys().filter(|&p| p != 0).map(|p| (p, true)).collect();
    let Ok(me) = crate::port::user_sid() else { return all() };
    let (mut info, mut count): (*mut WTS_PROCESS_INFOW, u32) = (std::ptr::null_mut(), 0);
    // SAFETY: the list is freed once; each entry and its SID are read within `count`; each SID string is freed.
    unsafe {
        if WTSEnumerateProcessesW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut info, &mut count) == 0 {
            return all();
        }
        let out = std::slice::from_raw_parts(info, count as usize)
            .iter()
            .filter(|p| p.ProcessId != 0)
            .map(|p| {
                let mut s = std::ptr::null_mut();
                let mine = !p.pUserSid.is_null() && ConvertSidToStringSidW(p.pUserSid, &mut s) != 0 && {
                    let n = (0..).take_while(|&k| *s.add(k) != 0).count();
                    let same = String::from_utf16_lossy(std::slice::from_raw_parts(s, n)) == me;
                    windows_sys::Win32::Foundation::LocalFree(s.cast());
                    same
                };
                (i64::from(p.ProcessId), mine)
            })
            .collect();
        WTSFreeMemory(info.cast());
        out
    }
}

/// Ends the process; false when it cannot be opened or ended.
pub fn terminate(pid: i64) -> bool {
    use windows_sys::Win32::System::Threading::{PROCESS_TERMINATE, TerminateProcess};
    // SAFETY: a valid handle with PROCESS_TERMINATE.
    open(pid, PROCESS_TERMINATE).is_some_and(|h| unsafe { TerminateProcess(h.0, 1) } != 0)
}

/// pid to parent pid for every process, from one Toolhelp snapshot.
fn parents() -> std::collections::HashMap<i64, i64> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let mut map = std::collections::HashMap::new();
    // SAFETY: the entry is zeroed with its size set; the snapshot handle is closed.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap as isize == -1 {
            return map;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            map.insert(i64::from(e.th32ProcessID), i64::from(e.th32ParentProcessID));
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    map
}

/// The longest ancestor walk (the host-process header's 8 pairs).
pub const MAX_WALK: usize = 8;

/// The ancestors of this process (spec section 3), parent first.
pub fn ancestors(max: usize) -> Vec<Ancestor> {
    ancestors_until(max, &|_| false)
}

/// `ancestors`, ending after the first ancestor for which `stop` is true.
pub fn ancestors_until(max: usize, stop: &dyn Fn(&Ancestor) -> bool) -> Vec<Ancestor> {
    let parents = parents();
    let lookup = |pid: i64| {
        Some(Info { parent: *parents.get(&pid)?, ctime: creation_time(pid)?, image: image_name(pid).unwrap_or_default() })
    };
    walk_until(i64::from(std::process::id()), max, &lookup, stop)
}

/// The header value `<pid>.<ctime>;…` that `scope::parse_host_process` reads.
pub fn host_process_header(a: &[Ancestor]) -> String {
    a.iter().map(|x| format!("{}.{}", x.pid, x.ctime)).collect::<Vec<_>>().join(";")
}


/// Debug builds: `<pid> <creation time>` appended to `procs.txt` in the temporary folder, the breakaway script's record of
/// a process started outside its job (0016 plan, Breakaway script). Callers use it only under a test home.
pub fn record_left_job(pid: u32) {
    use std::io::Write;
    if !cfg!(debug_assertions) {
        return;
    }
    let Some(ctime) = creation_time(i64::from(pid)) else { return };
    let line = format!("{pid} {ctime}\n");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("procs.txt")) {
        let _ = f.write_all(line.as_bytes()); // one write, so concurrent appends do not interleave
    }
}

// ---- the runner (0016 spec 3): every child process MemBaton starts with a deadline ----

/// What happens to a call's process tree. Both kinds are ended at the deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Kill-on-close; the job is ended once the direct child exits, so no descendant outlives the call.
    Owned,
    /// Setup's and `update`'s host and `gh` commands: after a normal exit the job handle is only closed, so a host's
    /// long-lived helper survives.
    Host,
}

/// One standard output stream of the child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pipe {
    Null,
    /// This process's own (curl's progress bar on the console).
    Inherit,
    /// Read, keeping at most this many bytes; the rest is read and dropped, so the child never blocks on a full pipe.
    Read(usize),
}

pub struct Opts {
    pub kind: Kind,
    /// The call's one deadline, from the start.
    pub limit: Duration,
    /// Fed from its own writer thread; None: stdin is NUL.
    pub stdin: Option<Vec<u8>>,
    pub stdout: Pipe,
    pub stderr: Pipe,
    /// Tests only: the job step (`create`, `limits`, `assign`, `resume`) that fails.
    #[doc(hidden)]
    pub fail_step: Option<&'static str>,
    /// A summarizer child: the daemon's shutdown (`stop_children`) ends its tree as the deadline would.
    pub stoppable: bool,
}

impl Opts {
    /// No stdin, both outputs dropped.
    pub fn new(kind: Kind, limit: Duration) -> Opts {
        Opts { kind, limit, stdin: None, stdout: Pipe::Null, stderr: Pipe::Null, fail_step: None, stoppable: false }
    }
}

#[derive(Debug)]
pub struct Output {
    /// None: the deadline ended the call (its tree was terminated).
    pub status: Option<std::process::ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// End-of-file reached on every read pipe, no read error and no cap hit.
    pub complete: bool,
}

#[derive(Debug)]
pub enum Error {
    /// The process did not start.
    Spawn(std::io::Error),
    /// A job step failed; the suspended child `pid` was terminated before it ran.
    Job { step: String, pid: u32 },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Spawn(e) => write!(f, "{e}"),
            Error::Job { step, .. } => write!(f, "job: {step}"),
        }
    }
}

/// After the direct child exits, the readers get at most this long to reach end-of-file.
const EOF_WAIT: Duration = Duration::from_millis(250);
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// One job step; an injected failure is checked before the call, so the call never runs; the OS error is read right
/// after it.
fn step(fail: Option<&str>, name: &str, call: &dyn Fn() -> bool) -> Result<(), String> {
    if fail == Some(name) {
        return Err(format!("{name}: failed (test)"));
    }
    if call() { Ok(()) } else { Err(format!("{name}: {}", std::io::Error::last_os_error())) }
}

/// A job holding a call's child and every process it starts.
struct Job(HANDLE);

impl Job {
    /// A new job, kill-on-close for `Kind::Owned`.
    fn new(kind: Kind, fail: Option<&str>) -> Result<Job, String> {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        step(fail, "create", &|| true)?;
        // SAFETY: a new unnamed job; Job's Drop closes it on every path.
        let job = Job(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) });
        if job.0.is_null() {
            return Err(format!("create: {}", std::io::Error::last_os_error()));
        }
        if kind == Kind::Owned {
            // SAFETY: a zeroed plain-data struct, then the job this value owns and a struct of the size passed.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = std::mem::size_of_val(&info) as u32;
            step(fail, "limits", &|| unsafe { SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const info).cast(), size) } != 0)?;
        }
        Ok(job)
    }

    /// A new job holding `child`, created suspended, which is then resumed: no code of the child runs outside the job.
    fn start(child: &std::process::Child, kind: Kind, fail: Option<&str>) -> Result<Job, String> {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::ChildExt;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        use windows_sys::Win32::System::Threading::ResumeThread;
        let job = Job::new(kind, fail)?;
        // SAFETY: the job this value owns and the child's own process handle.
        step(fail, "assign", &|| unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } != 0)?;
        // SAFETY: the child's main-thread handle, which the standard library keeps open.
        step(fail, "resume", &|| unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) } != u32::MAX)?;
        Ok(job)
    }

    fn terminate(&self) {
        // SAFETY: the job handle this value owns.
        unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: closed once; a kill-on-close job ends what is left in it, a Host job leaves it running.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// The daemon's own job (0016 spec 3), kept for the process's life and never closed by code: only the process's end closes
/// it, which ends every process still in it.
static OWN_JOB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// Places this process in a new kill-on-close job; Err names the failed step.
pub fn join_own_job() -> Result<(), String> {
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let job = Job::new(Kind::Owned, None)?;
    // SAFETY: the job this value owns and this process's pseudo handle.
    step(None, "assign", &|| unsafe { AssignProcessToJobObject(job.0, GetCurrentProcess()) } != 0)?;
    let _ = OWN_JOB.set(job.0 as usize);
    std::mem::forget(job); // never closed: Job's Drop would end this process
    Ok(())
}

/// Set once by the daemon's shutdown (0016 spec 4); only the daemon sets it.
static STOPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The daemon's shutdown: every summarizer child in flight (`Opts::stoppable`, the app-server) is ended through its job.
pub fn stop_children() {
    STOPPING.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// `stop_children` was called in this process.
pub fn stopping() -> bool {
    STOPPING.load(std::sync::atomic::Ordering::SeqCst)
}

/// Spawns `cmd` suspended with these creation flags and places it in a new job before it runs (0016 spec 3); a failed job
/// step terminates the suspended child.
fn start(cmd: &mut std::process::Command, flags: u32, kind: Kind, fail: Option<&str>) -> Result<(std::process::Child, Job), Error> {
    use std::os::windows::process::CommandExt;
    let mut child = cmd.creation_flags(CREATE_SUSPENDED | flags).spawn().map_err(Error::Spawn)?;
    match Job::start(&child, kind, fail) {
        Ok(job) => Ok((child, job)),
        Err(step) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(Error::Job { step, pid: child.id() })
        }
    }
}

/// A long-lived child the caller speaks to over its own pipes (the codex app-server), in its own kill-on-close job like
/// `run`'s children. The caller keeps the deadline; dropping this ends the whole tree.
pub struct Spawned {
    pub child: std::process::Child,
    job: Job,
}

impl Drop for Spawned {
    fn drop(&mut self) {
        self.job.terminate();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts `cmd` (standard handles set by the caller) without a window, as a `Kind::Owned` child.
pub fn spawn(cmd: &mut std::process::Command) -> Result<Spawned, Error> {
    // a summarizer child: none starts once the daemon stops (0016 spec 4)
    if stopping() {
        return Err(Error::Spawn(std::io::Error::other("the daemon is stopping")));
    }
    let (child, job) = start(cmd, CREATE_NO_WINDOW, Kind::Owned, None)?;
    Ok(Spawned { child, job })
}

enum Msg {
    Data(usize, Vec<u8>),
    /// End of one pipe: true when end-of-file came with no read error and no cap hit.
    End(bool),
}

/// What the readers sent so far.
struct Got {
    out: [Vec<u8>; 2],
    ended: usize,
    whole: bool,
}

impl Got {
    fn take(&mut self, m: Msg) {
        match m {
            Msg::Data(i, b) => self.out[i].extend_from_slice(&b),
            Msg::End(w) => {
                self.ended += 1;
                self.whole &= w;
            }
        }
    }
}

/// Runs `cmd` under `o` (0016 spec 3): started suspended, placed in a new job, then resumed; one deadline for the
/// whole call. The caller sets the program, arguments, environment and folder; this sets the standard handles and
/// the creation flags.
pub fn run(cmd: &mut std::process::Command, o: Opts) -> Result<Output, Error> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Instant;
    let stdio = |p: Pipe| match p {
        Pipe::Null => Stdio::null(),
        Pipe::Inherit => Stdio::inherit(),
        Pipe::Read(_) => Stdio::piped(),
    };
    // a child writing to this console keeps it; any other runs without a window
    let console = o.stdout == Pipe::Inherit || o.stderr == Pipe::Inherit;
    cmd.stdin(if o.stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(stdio(o.stdout)).stderr(stdio(o.stderr));
    if o.stoppable && stopping() {
        return Err(Error::Spawn(std::io::Error::other("the daemon is stopping")));
    }
    let deadline = Instant::now() + o.limit;
    let (mut child, job) = start(cmd, if console { 0 } else { CREATE_NO_WINDOW }, o.kind, o.fail_step)?;
    if let (Some(input), Some(mut w)) = (o.stdin, child.stdin.take()) {
        // dropped after the write: end-of-file for the child
        std::thread::spawn(move || {
            let _ = w.write_all(&input);
        });
    }
    let (tx, rx) = mpsc::channel();
    let pipes: [(Option<Box<dyn Read + Send>>, Pipe); 2] =
        [(child.stdout.take().map(|p| Box::new(p) as _), o.stdout), (child.stderr.take().map(|p| Box::new(p) as _), o.stderr)];
    let mut readers = 0;
    for (i, (p, how)) in pipes.into_iter().enumerate() {
        let (Some(mut p), Pipe::Read(cap)) = (p, how) else { continue };
        readers += 1;
        let tx = tx.clone();
        std::thread::spawn(move || {
            let (mut buf, mut kept, mut whole) = ([0u8; 8192], 0usize, true);
            loop {
                match p.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let take = n.min(cap - kept);
                        whole &= take == n;
                        if take > 0 {
                            kept += take;
                            let _ = tx.send(Msg::Data(i, buf[..take].to_vec()));
                        }
                    }
                    Err(_) => {
                        whole = false;
                        break;
                    }
                }
            }
            let _ = tx.send(Msg::End(whole));
        });
    }
    let mut got = Got { out: [Vec::new(), Vec::new()], ended: 0, whole: true };
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(_) => break None,
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || (o.stoppable && stopping()) {
            break None;
        }
        if let Ok(m) = rx.recv_timeout(left.min(Duration::from_millis(5))) {
            got.take(m);
        }
    };
    if status.is_some() {
        // a descendant may hold a pipe: end-of-file gets what is left of the deadline, at most 250 ms
        let until = deadline.min(Instant::now() + EOF_WAIT);
        while got.ended < readers {
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(m) => got.take(m),
                Err(_) => break,
            }
        }
    }
    while let Ok(m) = rx.try_recv() {
        got.take(m);
    }
    if status.is_none() || o.kind == Kind::Owned {
        job.terminate();
    }
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    drop(job);
    let complete = status.is_some() && got.ended == readers && got.whole;
    let [stdout, stderr] = got.out;
    Ok(Output { status, stdout, stderr, complete })
}
