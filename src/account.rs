//! The account check of setup, `update`, uninstall, autostart and `summarizer test` (0010 spec section 2): they
//! refuse a process whose account is not the desktop session's, or is a service account, since that account's
//! profile and HKCU are not the user's. Elevation alone is never refused. SIDs are compared; names only fill the message.

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    GetTokenInformation, LookupAccountNameW, LookupAccountSidW, PSID, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenElevationType,
    TokenElevationTypeFull, TokenUser,
};
use windows_sys::Win32::System::RemoteDesktop::{WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_INFO_CLASS, WTSDomainName, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub const SERVICE: &str = "refused: this process runs as a service account; run it from your own terminal";
/// SYSTEM, LocalService, NetworkService.
const SERVICE_SIDS: [&str; 3] = ["S-1-5-18", "S-1-5-19", "S-1-5-20"];

/// The refusal for this process, or `None` when it may proceed. A read that fails, an empty session user or a session
/// name that does not resolve passes: nothing then shows a different account (spec section 9).
pub fn other_account() -> Option<String> {
    let (sid, name) = process_account()?;
    verdict(&sid, &name, session_account().as_ref().map(|(n, s)| (n.as_str(), s.as_str())))
}

/// The decision on the process's SID and name and the session's name and SID, when both are known.
pub fn verdict(sid: &str, name: &str, session: Option<(&str, &str)>) -> Option<String> {
    if SERVICE_SIDS.contains(&sid) {
        return Some(SERVICE.into());
    }
    let (sname, ssid) = session?;
    (!ssid.eq_ignore_ascii_case(sid)).then(|| format!("refused: this terminal runs as {name}, but {sname} is signed in; run it from {sname}'s own terminal"))
}

/// A NUL-terminated wide string.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// # Safety
/// `p` is null or a NUL-terminated wide string.
unsafe fn from_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: the caller passes a NUL-terminated string.
    unsafe {
        let n = (0..).take_while(|&i| *p.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

/// # Safety
/// `sid` is a valid SID.
unsafe fn sid_string(sid: PSID) -> Option<String> {
    let mut s = std::ptr::null_mut();
    // SAFETY: the string is freed once after it is copied.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut s) == 0 {
            return None;
        }
        let out = from_wide(s);
        LocalFree(s.cast());
        Some(out)
    }
}

/// Whether a token's `TokenElevationType` marks the process as elevated for 0010 section 10: only
/// `TokenElevationTypeFull` (Limited and Default are not).
pub fn is_full(t: TOKEN_ELEVATION_TYPE) -> bool {
    t == TokenElevationTypeFull
}

/// The `TokenElevationType` of this process; `None` when it cannot be read.
pub fn elevation_type() -> Option<TOKEN_ELEVATION_TYPE> {
    // SAFETY: the token handle is closed after one query into a value of the size passed.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let r = token_elevation_type(token);
        CloseHandle(token);
        r
    }
}

/// # Safety
/// `token` is a token handle opened with `TOKEN_QUERY`.
pub unsafe fn token_elevation_type(token: HANDLE) -> Option<TOKEN_ELEVATION_TYPE> {
    let (mut t, mut n): (TOKEN_ELEVATION_TYPE, u32) = (0, 0);
    // SAFETY: one query into a value of the size passed.
    (unsafe { GetTokenInformation(token, TokenElevationType, (&raw mut t).cast(), size_of::<TOKEN_ELEVATION_TYPE>() as u32, &mut n) } != 0).then_some(t)
}

/// # Safety
/// `token` is a token handle opened with `TOKEN_QUERY`.
pub unsafe fn token_elevated(token: HANDLE) -> Option<bool> {
    let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut n = 0u32;
    // SAFETY: one query into a TOKEN_ELEVATION of the size passed.
    (unsafe { GetTokenInformation(token, TokenElevation, (&raw mut e).cast(), size_of::<TOKEN_ELEVATION>() as u32, &mut n) } != 0).then_some(e.TokenIsElevated != 0)
}

/// # Safety
/// `token` is a token handle opened with `TOKEN_QUERY`.
pub unsafe fn token_sid(token: HANDLE) -> Option<String> {
    // SAFETY: valid pointers and sizes; the buffer outlives every use of the SID in it.
    unsafe {
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8)]; // u64 keeps TOKEN_USER aligned
        if GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) == 0 {
            return None;
        }
        sid_string((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid)
    }
}

/// The process token's user: its SID string and `DOMAIN\\user` (the SID string when the name cannot be read).
fn process_account() -> Option<(String, String)> {
    // SAFETY: valid pointers and sizes; the token handle is closed; the buffer outlives every use of the SID in it.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8)]; // u64 keeps TOKEN_USER aligned
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) != 0;
        CloseHandle(token);
        if !ok {
            return None;
        }
        let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
        let s = sid_string(sid)?;
        let (mut name, mut domain) = ([0u16; 256], [0u16; 256]);
        let (mut nn, mut nd, mut kind) = (256u32, 256u32, 0);
        let label = if LookupAccountSidW(std::ptr::null(), sid, name.as_mut_ptr(), &mut nn, domain.as_mut_ptr(), &mut nd, &mut kind) != 0 {
            format!("{}\\{}", from_wide(domain.as_ptr()), from_wide(name.as_ptr()))
        } else {
            s.clone()
        };
        Some((s, label))
    }
}

/// The desktop session's `DOMAIN\\user` and its SID string; `None` when either name cannot be read, the user is
/// empty or the name does not resolve.
fn session_account() -> Option<(String, String)> {
    let read = |class: WTS_INFO_CLASS| {
        let (mut p, mut n) = (std::ptr::null_mut(), 0u32);
        // SAFETY: the buffer the call allocates is copied and freed once.
        unsafe {
            if WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, class, &mut p, &mut n) == 0 {
                return None;
            }
            let s = from_wide(p);
            WTSFreeMemory(p.cast());
            Some(s)
        }
    };
    let user = read(WTSUserName)?;
    if user.is_empty() {
        return None;
    }
    let name = format!("{}\\{}", read(WTSDomainName)?, user);
    let w = wide(&name);
    let mut sid = vec![0u64; 16]; // 128 bytes, more than SECURITY_MAX_SID_SIZE (68)
    let (mut cb, mut domain, mut nd, mut kind) = (128u32, [0u16; 256], 256u32, 0);
    // SAFETY: the SID buffer and the domain buffer are as large as the sizes passed.
    unsafe {
        if LookupAccountNameW(std::ptr::null(), w.as_ptr(), sid.as_mut_ptr().cast(), &mut cb, domain.as_mut_ptr(), &mut nd, &mut kind) == 0 {
            return None;
        }
        Some((name, sid_string(sid.as_mut_ptr().cast())?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_compares_sids_and_refuses_service_accounts() {
        let me = "S-1-5-21-1-2-3-1001";
        assert_eq!(verdict(me, "PC\\js", Some(("PC\\js", me))), None);
        assert_eq!(verdict(me, "PC\\js", Some(("MicrosoftAccount\\x", me))), None, "names may differ; the SID decides");
        let other = verdict(me, "PC\\admin", Some(("PC\\js", "S-1-5-21-1-2-3-1002"))).unwrap();
        assert_eq!(other, "refused: this terminal runs as PC\\admin, but PC\\js is signed in; run it from PC\\js's own terminal");
        assert_eq!(verdict(me, "PC\\js", None), None, "an unknown session passes");
        for s in SERVICE_SIDS {
            assert_eq!(verdict(s, "NT AUTHORITY\\SYSTEM", None).as_deref(), Some(SERVICE));
        }
    }

    #[test]
    fn only_a_full_token_counts_as_elevated() {
        use windows_sys::Win32::Security::{TokenElevationTypeDefault, TokenElevationTypeLimited};
        assert!(is_full(TokenElevationTypeFull));
        assert!(!is_full(TokenElevationTypeLimited));
        assert!(!is_full(TokenElevationTypeDefault));
    }

    #[test]
    fn this_process_passes() {
        assert_eq!(other_account(), None);
    }
}
