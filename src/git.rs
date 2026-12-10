//! The git executable (spec section 1).

use crate::scope::Git;
use std::path::{Path, PathBuf};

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

/// git for the daemon. With neither source, reading: an empty path, which `Git::locate` reads as no git (so the
/// marker lookup still works) and every other git call as a failure; Git scopes are unavailable.
pub fn daemon_git(setting: Option<&str>) -> Git {
    Git::new(choose_git(registry_install_path().as_deref(), setting).unwrap_or_default())
}
