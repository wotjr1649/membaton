//! Ports (spec section 2; 0003 section 4): the default port, netsh parsing, the setup port choice and the
//! exclusive bind on 127.0.0.1.

use std::io;
use std::net::TcpListener;

/// The port when `daemon.port` is not set (U46), and where setup's search starts.
pub const DEFAULT: u16 = 43851;
/// The last port setup tries.
pub const SETUP_LAST: u16 = 43950;

/// The current user's SID string (process token, `TokenUser`, `ConvertSidToStringSidW`).
pub fn user_sid() -> io::Result<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: each call gets valid pointers and sizes; the token handle and the SID string are freed.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8)]; // u64 keeps TOKEN_USER aligned
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len);
        let err = io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(err);
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut s) == 0 {
            return Err(io::Error::last_os_error());
        }
        let n = (0..).take_while(|&i| *s.add(i) != 0).count();
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s.cast());
        Ok(out)
    }
}

/// `netsh int ipv4 show excludedportrange protocol=tcp`: every line holding exactly two numbers is
/// a (start, end) pair. Only numbers are read, so localized output parses.
pub fn parse_excluded(text: &str) -> Vec<(u16, u16)> {
    text.lines()
        .filter_map(|line| {
            let nums: Vec<u16> = line.split_whitespace().filter_map(|t| t.parse().ok()).collect();
            (nums.len() == 2).then(|| (nums[0], nums[1]))
        })
        .collect()
}

/// `netsh int ipv4 show dynamicport tcp`: the numbers after `:`, in order, are the start port and
/// the number of ports.
pub fn parse_dynamic(text: &str) -> Option<(u16, u32)> {
    let mut nums = text.lines().filter_map(|l| l.rsplit_once(':')?.1.trim().parse::<u32>().ok());
    let start = u16::try_from(nums.next()?).ok()?;
    Some((start, nums.next()?))
}

/// `netsh` from the Windows folder; its output, or nothing when it cannot run or takes over 3 seconds.
fn netsh(args: &[&str]) -> String {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let Ok(root) = crate::ensure::windows_dir() else { return String::new() };
    let Ok(mut child) = Command::new(root.join(r"System32\netsh.exe"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
    else {
        return String::new();
    };
    let mut out = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out.read_to_end(&mut b);
        b
    });
    let until = Instant::now() + Duration::from_secs(3);
    while child.try_wait().ok().flatten().is_none() {
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            return String::new();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    reader.join().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

/// Windows' excluded TCP port ranges; none when netsh cannot be read.
pub fn excluded_ranges() -> Vec<(u16, u16)> {
    parse_excluded(&netsh(&["int", "ipv4", "show", "excludedportrange", "protocol=tcp"]))
}

/// The TCP dynamic port range; the Windows default when netsh cannot be read.
pub fn dynamic_range() -> (u16, u32) {
    parse_dynamic(&netsh(&["int", "ipv4", "show", "dynamicport", "tcp"])).unwrap_or((49152, 16384))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub port: u16,
    /// Why the port moved, or a warning about a kept port.
    pub notes: Vec<String>,
}

/// setup's port choice (0003 spec section 4): a usable stored `daemon.port` is kept (with a warning inside a
/// reserved range); else the first port from 43851 to 43950 outside the excluded and dynamic ranges that is usable.
/// `test_bind` is the exclusive test bind, `daemon_holds` whether the running MemBaton daemon answers on the port
/// with a correct proof.
pub fn choose_port(
    stored: Option<u16>,
    excluded: &[(u16, u16)],
    dynamic: (u16, u32),
    test_bind: &dyn Fn(u16) -> bool,
    daemon_holds: &dyn Fn(u16) -> bool,
) -> Result<Choice, String> {
    let reserved = |p: u16| -> Option<String> {
        if let Some((a, b)) = excluded.iter().find(|(a, b)| (*a..=*b).contains(&p)) {
            return Some(format!("port {p} is in an excluded port range ({a}-{b})"));
        }
        let (start, count) = (dynamic.0 as u32, dynamic.1);
        ((start..start + count).contains(&(p as u32)))
            .then(|| format!("port {p} is in the dynamic port range ({start}-{})", start + count - 1))
    };
    let usable = |p: u16| test_bind(p) || daemon_holds(p);
    let mut notes = Vec::new();
    if let Some(p) = stored {
        if usable(p) {
            notes.extend(reserved(p).map(|r| format!("warning: the stored daemon.port is kept, but {r}")));
            return Ok(Choice { port: p, notes });
        }
        notes.push(format!("the stored daemon.port {p} is in use by another program"));
    }
    let mut first_reason = None;
    for p in DEFAULT..=SETUP_LAST {
        match reserved(p).or_else(|| (!usable(p)).then(|| format!("port {p} is in use by another program"))) {
            None => {
                if let Some(r) = first_reason {
                    notes.push(format!("port {DEFAULT} was not used: {r}; chose {p}"));
                }
                return Ok(Choice { port: p, notes });
            }
            Some(r) if p == DEFAULT => first_reason = Some(r),
            Some(_) => {}
        }
    }
    Err(format!("no port in {DEFAULT}-{SETUP_LAST} passes the checks; set daemon.port to a free port"))
}

/// A listening socket on `127.0.0.1:port` with `SO_EXCLUSIVEADDRUSE` set before bind.
pub fn bind_exclusive(port: u16) -> io::Result<TcpListener> {
    use std::os::windows::io::FromRawSocket;
    use windows_sys::Win32::Networking::WinSock::*;
    let last = || io::Error::from_raw_os_error(unsafe { WSAGetLastError() });
    // SAFETY: plain Winsock calls with valid pointers; the socket is owned by the TcpListener at once.
    unsafe {
        let mut data: WSADATA = std::mem::zeroed();
        WSAStartup(0x0202, &mut data); // reference counted; std would start Winsock lazily otherwise
        let s = WSASocketW(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP, std::ptr::null(), 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
        if s == INVALID_SOCKET {
            return Err(last());
        }
        let listener = TcpListener::from_raw_socket(s as _);
        let one: i32 = 1;
        if setsockopt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (&one as *const i32).cast(), 4) != 0 {
            return Err(last());
        }
        let mut addr: SOCKADDR_IN = std::mem::zeroed();
        addr.sin_family = AF_INET;
        addr.sin_port = port.to_be();
        addr.sin_addr.S_un.S_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        if bind(s, (&addr as *const SOCKADDR_IN).cast(), std::mem::size_of::<SOCKADDR_IN>() as i32) != 0 {
            return Err(last());
        }
        if listen(s, SOMAXCONN as i32) != 0 {
            return Err(last());
        }
        Ok(listener)
    }
}

/// The exclusive test bind; the socket is closed at once. The error carries the Winsock code.
pub fn test_bind(port: u16) -> io::Result<()> {
    bind_exclusive(port).map(drop)
}
