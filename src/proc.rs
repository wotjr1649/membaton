//! Process creation time and liveness (spec section 4 "Session binding"), for the pid-reuse check.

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
