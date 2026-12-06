//! The hook CLI `membaton hook <claude|codex> <session-start|prompt|stop>` (spec section 3 "Common to
//! hook processes"). It never blocks the host: every failure is one line in `hook.log` and exit code 0.

use crate::client;
use crate::daemon::{self, Home};
use crate::ensure::{self, Outcome};
use crate::hook::{HookRequest, HookResponse, MAX_BODY};
use crate::scope::Host;
use crate::{auth, helper, hooklog, proc, proxy};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// prompt and stop end with no output when they have not finished in this time.
const DEADLINE: Duration = Duration::from_millis(1500);
/// The ack's own limit, reserved inside prompt's 1.5 seconds (spec section 8).
const ACK_LIMIT: Duration = Duration::from_millis(300);
const MARKER_MAX_AGE: Duration = Duration::from_secs(7 * 86_400);

/// Held while standard output is written, so the watchdog never cuts an output in half.
static GATE: Mutex<()> = Mutex::new(());

fn emit(text: &str) {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut o = std::io::stdout();
    let _ = o.write_all(text.as_bytes());
    let _ = o.flush();
}

/// The `state` marker of a notice: `<prefix><first 16 hex characters of SHA-256(host|session_id)>`.
pub fn marker_name(prefix: &str, host: Host, session_id: &str) -> String {
    format!("{prefix}{}", auth::hex(&Sha256::digest(format!("{}|{session_id}", host.as_str()))[..8]))
}

/// True once per marker: creates it, and then deletes `notice-*` and `proxy-*` markers older than 7 days.
pub fn first_time(state: &Path, name: &str) -> bool {
    if std::fs::create_dir_all(state).is_err() {
        return false;
    }
    if std::fs::OpenOptions::new().write(true).create_new(true).open(state.join(name)).is_err() {
        return false;
    }
    if let Ok(rd) = std::fs::read_dir(state) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            // reading: the marker age is its modification time.
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > MARKER_MAX_AGE);
            if old && (n.starts_with("notice-") || n.starts_with("proxy-")) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    true
}

/// The session-start output: the proxy notice as a JSON `systemMessage`, with a non-empty injection as
/// `additionalContext`; with no notice, the daemon's output exactly.
pub fn session_start_output(notice: Option<&str>, injection: &str) -> String {
    match notice {
        None => injection.to_string(),
        // reading: Codex's command hooks were seen injecting plain text only; M4's real-host check covers this form there.
        Some(n) if injection.is_empty() => json!({"systemMessage": n}).to_string(),
        Some(n) => json!({"systemMessage": n, "hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": injection}}).to_string(),
    }
}

/// The shells a Claude hook line passes through (0003 spec section 3).
pub const HOOK_SHELLS: [&str; 5] = ["bash.exe", "sh.exe", "cmd.exe", "powershell.exe", "pwsh.exe"];

fn is_hook_shell(image: &str) -> bool {
    HOOK_SHELLS.iter().any(|s| image.eq_ignore_ascii_case(s))
}

/// Claude's host process: the hook's nearest ancestor that is not a hook shell (0003 spec section 3).
pub fn claude_host(ancestors: &[proc::Ancestor]) -> Option<&proc::Ancestor> {
    ancestors.iter().find(|a| !is_hook_shell(&a.image))
}

/// Codex's host process: the hook's nearest ancestor whose image name starts with `codex` (section 4).
pub fn codex_host(ancestors: &[proc::Ancestor]) -> Option<&proc::Ancestor> {
    ancestors.iter().find(|a| helper::parent_is_codex(Some(&a.image)))
}

pub fn run(host: Host, event: &str) {
    let t0 = Instant::now();
    // No home, nowhere to log: end quietly.
    let Ok(home) = daemon::resolve_home(None) else { return };
    let log = |cause: &str| hooklog::append(&home.dir, host.as_str(), event, cause);
    let timed = event != "session-start";
    if timed {
        std::thread::spawn(move || {
            std::thread::sleep(DEADLINE.saturating_sub(t0.elapsed()));
            let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
            std::process::exit(0);
        });
    }
    let mut raw = Vec::new();
    if std::io::stdin().take(MAX_BODY as u64 + 1).read_to_end(&mut raw).is_err() {
        return log("cannot read standard input");
    }
    if raw.len() > MAX_BODY {
        return log("standard input is over 1 MB");
    }
    let input: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(e) => return log(&format!("standard input is not JSON: {e}")),
    };
    let (Some(session_id), Some(cwd)) = (input["session_id"].as_str(), input["cwd"].as_str()) else {
        return log("standard input lacks session_id or cwd");
    };
    let mut req = HookRequest {
        host: host.as_str().into(),
        event: event.into(),
        session_id: session_id.into(),
        cwd: cwd.into(),
        source: input["source"].as_str().map(String::from),
        transcript_path: input["transcript_path"].as_str().filter(|p| !p.is_empty()).map(String::from),
        ..Default::default()
    };
    let host_process = if host == Host::Claude {
        req.claude_project_dir = std::env::var("CLAUDE_PROJECT_DIR").ok().filter(|v| !v.is_empty());
        let found = claude_host(&proc::ancestors_until(proc::MAX_WALK, &|a| !is_hook_shell(&a.image))).cloned();
        if found.is_none() {
            log("no Claude host process within the ancestor walk");
        }
        found
    } else {
        codex_host(&proc::ancestors_until(proc::MAX_WALK, &|a| helper::parent_is_codex(Some(&a.image)))).cloned()
    };
    if let Some(p) = host_process {
        (req.host_pid, req.host_ctime) = (Some(p.pid), Some(p.ctime));
    }
    let notice = (event == "session-start" && proxy::uncovered(host) && first_time(&home.dir.join("state"), &marker_name("proxy-", host, session_id))).then_some(proxy::NOTICE);
    let wait = if event == "session-start" { Duration::from_secs(3) } else { Duration::ZERO };
    let answer = exchange(&home, &req, wait, timed, t0);
    let (output, seq, conn, daemon_notice) = match answer {
        Ok((r, port, token)) => {
            if let Some(l) = &r.log {
                log(l);
            }
            (r.output, r.seq, Some((port, token)), r.notice)
        }
        Err(e) => {
            log(&e.0);
            (String::new(), None, None, None)
        }
    };
    // the notices share one systemMessage, separated by a space (sections 2 and 16)
    let notices = [notice, daemon_notice.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let notice = (!notices.is_empty()).then_some(notices.as_str());
    let text = if event == "session-start" { session_start_output(notice, &output) } else { output };
    if !text.is_empty() {
        emit(&text);
    }
    // the ack goes to the daemon whose proof `exchange` checked, with the same token
    if let (Some(seq), "prompt", Some((port, token))) = (seq, event, conn) {
        let ack = HookRequest { event: "ack".into(), seq: Some(seq), source: None, ..req };
        let r = post(port, &token, "ack", &ack, Instant::now() + ACK_LIMIT);
        if let Err(e) = r {
            log(&format!("ack failed: {}", e.0));
        }
    }
}

struct Failure(String);

/// `ensure`, then the POST with the master token.
fn exchange(home: &Home, req: &HookRequest, wait: Duration, timed: bool, t0: Instant) -> Result<(HookResponse, u16, String), Failure> {
    let exe = std::env::current_exe().map_err(|e| Failure(format!("cannot find the executable: {e}")))?;
    let ready = match ensure::ensure(home, &exe, wait) {
        Outcome::Ready(r) => r,
        o => return Err(Failure(o.cause().unwrap_or("not ready").to_string())),
    };
    let reserve = if req.event == "prompt" { ACK_LIMIT } else { Duration::ZERO };
    let until = if timed { t0 + DEADLINE - reserve } else { Instant::now() + Duration::from_secs(5) };
    let r = post(ready.port, &ready.token, &req.event, req, until)?;
    Ok((r, ready.port, ready.token))
}

fn post(port: u16, token: &str, route: &str, req: &HookRequest, until: Instant) -> Result<HookResponse, Failure> {
    let auth = format!("Bearer {token}");
    let body = serde_json::to_vec(req).map_err(|e| Failure(e.to_string()))?;
    let r = client::request_until(port, "POST", &format!("/hook/{route}"), &[("Authorization", &auth), ("Content-Type", "application/json")], &body, until)
        .map_err(|e| Failure(format!("/hook/{route} failed: {e}")))?;
    if r.status != 200 {
        return Err(Failure(format!("/hook/{route} answered HTTP {}", r.status)));
    }
    serde_json::from_slice(&r.body).map_err(|e| Failure(format!("/hook/{route} answered unreadable JSON: {e}")))
}
