//! The header helper `mcp-headers` (spec sections 2 and 3): one JSON object of headers on standard
//! output, causes in `hook.log`. The Codex copy (an executable named `mcp-headers-codex-<port>.exe`)
//! acts as `mcp-headers --host codex --port <port>`.

use crate::client::{self, Probe};
use crate::daemon::{self, Home};
use crate::ensure::{self, Outcome};
use crate::scope::Host;
use crate::{auth, hooklog, proc, proxy, settings};
use serde_json::json;
use std::path::Path;
use std::time::{Duration, Instant};

pub const INVALID: &str = r#"{"Authorization": "Bearer invalid"}"#;
const COPY_PREFIX: &str = "mcp-headers-codex-";
/// The Codex copy's total wait; Codex stops the helper at 10 seconds.
const CODEX_WAIT: Duration = Duration::from_secs(8);

/// The port in a Codex copy's file name `mcp-headers-codex-<rest>.exe` (compared without case).
pub fn copy_port(exe: &Path) -> Option<String> {
    let name = exe.file_name()?.to_string_lossy().to_ascii_lowercase();
    name.strip_prefix(COPY_PREFIX)?.strip_suffix(".exe").map(String::from)
}

/// `--port env` (0003 spec section 4): the URL's port is `MEMBATON_PORT` when set (an empty or non-digit value
/// fails the check), else 43851; any other `--port` value is itself.
pub fn env_port(arg: &str, var: Option<String>) -> String {
    if arg != "env" {
        return arg.to_string();
    }
    var.unwrap_or_else(|| crate::port::DEFAULT.to_string())
}

/// `--port` (or the file-name port) must be all digits and equal the effective port.
pub fn port_matches(arg: &str, effective: &Result<u16, String>) -> Result<(), String> {
    if arg.is_empty() || !arg.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("the helper's port {arg:?} is not all digits"));
    }
    match effective {
        Ok(p) if p.to_string() == arg => Ok(()),
        Ok(p) => Err(format!("the helper's port {arg} differs from the effective port {p}")),
        Err(e) => Err(e.clone()),
    }
}

/// The parent's image name begins with `codex`.
// reading: ASCII case-insensitive, as the spec's "begins with codex" for `codex.exe`.
pub fn parent_is_codex(image: Option<&str>) -> bool {
    image.is_some_and(|n| n.len() >= 5 && n.as_bytes()[..5].eq_ignore_ascii_case(b"codex"))
}

/// A derived credential that expires one hour after `now_ms`.
pub fn credential(token: &str, now_ms: i64) -> String {
    auth::derive(token, now_ms + auth::DERIVED_LIFETIME_MS)
}

fn log(home: &Home, host: Host, cause: &str) {
    hooklog::append(&home.dir, host.as_str(), "mcp-headers", cause);
}

/// The Claude helper: standard output is always one JSON object, `Bearer invalid` on any failure.
pub fn claude(home: &Home, exe: &Path, port_arg: &str) -> String {
    let fail = |cause: &str| {
        log(home, Host::Claude, cause);
        INVALID.to_string()
    };
    let outcome = ensure::ensure(home, exe, Duration::from_secs(3));
    let effective = daemon::effective_port(home, &settings::load_from_env(&home.dir).settings);
    let port_arg = env_port(port_arg, std::env::var_os("MEMBATON_PORT").map(|v| v.to_string_lossy().into_owned()));
    if let Err(e) = port_matches(&port_arg, &effective) {
        return fail(&e);
    }
    if proxy::uncovered(Host::Claude) {
        return fail("a proxy variable is set and NO_PROXY does not list 127.0.0.1");
    }
    let Outcome::Ready(ready) = outcome else {
        return fail(outcome.cause().unwrap_or("not ready"));
    };
    let mut h = json!({"Authorization": format!("Bearer {}", credential(&ready.token, auth::now_ms()))});
    let walk = proc::ancestors(8);
    if walk.is_empty() {
        // reading: with no determinable ancestor the daemon cannot bind the call, so only Authorization is sent.
        log(home, Host::Claude, "the ancestor processes cannot be determined");
    } else {
        h["X-MemBaton-Host-Process"] = json!(proc::host_process_header(&walk));
    }
    h.to_string()
}

/// The Codex helper (also the copy): `Err` is a non-zero exit with no output. It never creates the token
/// and never stops or starts the daemon; everything ends within 9 seconds.
// reading (U25): it also waits, within the same 8 seconds, for a token file that the session-start hook has
// not written yet (C8, C9: the copy ran before the hook made the token and answered Bearer invalid).
pub fn codex(home: &Home, port_arg: &str) -> Result<String, String> {
    let t0 = Instant::now();
    let fail = |cause: String| {
        log(home, Host::Codex, &cause);
        Err(cause)
    };
    let invalid = |cause: String| -> Result<String, String> {
        log(home, Host::Codex, &cause);
        Ok(INVALID.to_string())
    };
    let parent = proc::ancestors(1).into_iter().next().map(|a| a.image);
    if !parent_is_codex(parent.as_deref()) {
        return fail(format!("the parent process {} is not Codex; no credential served", parent.as_deref().unwrap_or("(unknown)")));
    }
    if proxy::uncovered(Host::Codex) {
        return fail("a proxy variable is set and NO_PROXY does not list 127.0.0.1".into());
    }
    let effective = daemon::effective_port(home, &settings::load_from_env(&home.dir).settings);
    if let Err(e) = port_matches(port_arg, &effective) {
        return invalid(e);
    }
    let port = effective.unwrap_or_default();
    let until = t0 + CODEX_WAIT;
    let token = loop {
        match auth::read_token(&home.dir) {
            Ok(t) => break t,
            Err(_) if Instant::now() >= until => {
                return invalid(format!("the token file is missing or invalid; gave up after {} seconds", CODEX_WAIT.as_secs()));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100).min(until.saturating_duration_since(Instant::now()))),
        }
    };
    loop {
        match client::probe(port, Some(&token), (Instant::now() + Duration::from_secs(1)).min(until)) {
            Probe::Ok(h) if h.api == daemon::API => return Ok(json!({"Authorization": format!("Bearer {}", credential(&token, auth::now_ms()))}).to_string()),
            Probe::Ok(h) => return invalid(format!("the daemon reports api {}, expected {}", h.api, daemon::API)),
            Probe::WrongProof(c) => return invalid(c),
            Probe::NoAnswer(c) if Instant::now() >= until => return invalid(format!("{c}; gave up after {} seconds", CODEX_WAIT.as_secs())),
            Probe::NoAnswer(_) => std::thread::sleep(Duration::from_millis(100).min(until.saturating_duration_since(Instant::now()))),
        }
    }
}
