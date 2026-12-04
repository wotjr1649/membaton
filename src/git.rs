//! The git executable (spec section 1) and the merge-base cache (spec section 8).

use crate::scope::Git;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// `InstallPath` of `HKLM\SOFTWARE\GitForWindows`, read in the 64-bit registry view (read only).
pub fn registry_install_path() -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, name) = (wide("SOFTWARE\\GitForWindows"), wide("InstallPath"));
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
    let mut bytes = 0u32;
    // SAFETY: the first call only asks for the size; the second reads into a buffer of that size.
    unsafe {
        let null = std::ptr::null_mut();
        if RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), flags, null, std::ptr::null_mut(), &mut bytes) != 0 || bytes == 0 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        if RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), flags, null, buf.as_mut_ptr().cast(), &mut bytes) != 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]);
        (!s.is_empty()).then_some(s)
    }
}

/// The section 1 order: `cmd\git.exe` under the registry install path (used only if that file
/// exists), otherwise the `git.path` setting (a file). The registry value is a parameter so a test
/// can give none.
pub fn choose_git(registry: Option<&str>, setting: Option<&str>) -> Option<PathBuf> {
    registry
        .map(|r| Path::new(r).join("cmd").join("git.exe"))
        .filter(|p| p.is_file())
        .or_else(|| setting.map(PathBuf::from).filter(|p| p.is_file()))
}

/// git for the daemon. With neither source, reading: an empty path that never starts, so every
/// git call fails like a timeout and Git scopes are unavailable (the marker lookup still works).
pub fn daemon_git(setting: Option<&str>) -> Git {
    Git::new(choose_git(registry_install_path().as_deref(), setting).unwrap_or_default())
}

/// `git merge-base --is-ancestor` answers per (sha, current HEAD) pair, kept in daemon memory.
// shortcut: the map is cleared when it passes 4096 pairs; use an LRU if a long-running daemon shows churn.
#[derive(Default)]
pub struct MergeBaseCache {
    map: Mutex<HashMap<(String, String), bool>>,
    calls: AtomicUsize,
}

impl MergeBaseCache {
    /// Any exit code is an answer (128 for a sha not in the repository included) and is cached; only
    /// a start failure or timeout (`None`) goes uncached, and counts as not an ancestor.
    // reading: an unanswered call shows [reverify], the cautious label.
    /// The cached answer for a pair, without running git.
    pub fn cached(&self, sha: &str, head: &str) -> Option<bool> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).get(&(sha.to_string(), head.to_string())).copied()
    }

    pub fn is_ancestor(&self, git: &Git, worktree: &Path, sha: &str, head: &str) -> bool {
        let key = (sha.to_string(), head.to_string());
        if let Some(&v) = self.map.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return v;
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        let Some(v) = git.is_ancestor(worktree, sha, head) else { return false };
        let mut m = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() >= 4096 {
            m.clear();
        }
        m.insert(key, v);
        v
    }

    /// How many times git was asked (a test can see reuse).
    pub fn git_calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}
