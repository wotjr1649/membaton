//! Process creation time and liveness (spec section 4 "Session binding"), for the pid-reuse check,
//! and the ancestor walk of spec section 3.

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
};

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
