//! The hook CLI `membaton hook <claude|codex> <session-start|prompt|stop>` (spec section 3 "Common to
//! hook processes"). It never blocks the host: every failure is one line in `hook.log` and exit code 0.

use crate::client;
use crate::daemon::{self, Home};
use crate::ensure::{self, Outcome};
use crate::hook::{HookRequest, HookResponse, MAX_BODY};
use crate::scope::Host;
use crate::{auth, hooklog, proc, upgrade};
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

/// True once per marker: creates it, and then deletes `notice-*` markers (and 0.1.x's `proxy-*`) older than 7 days.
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

/// The session-start output: the notices as a JSON `systemMessage`, with a non-empty injection as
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

/// The image name begins with `codex`.
// reading: ASCII case-insensitive, as the spec's "begins with codex" for `codex.exe`.
pub fn parent_is_codex(image: Option<&str>) -> bool {
    image.is_some_and(|n| n.len() >= 5 && n.as_bytes()[..5].eq_ignore_ascii_case(b"codex"))
}

/// Codex's host process: the hook's nearest ancestor whose image name starts with `codex` (section 4).
pub fn codex_host(ancestors: &[proc::Ancestor]) -> Option<&proc::Ancestor> {
    ancestors.iter().find(|a| parent_is_codex(Some(&a.image)))
}

/// The full image path is Codex's shared app-server daemon, which runs every TUI session's hooks (0004 section 5).
pub fn app_server(image_path: &str) -> bool {
    image_path.to_lowercase().contains(r"\packages\app-server-daemon\")
}

/// Debug builds only (release builds ignore it): `<home>/test-drop` holds how many data-block outputs the hook
/// drops, one less each time (the delivery gate's forced loss, 0004 section 6).
pub fn take_drop(home: &Path, output: &str) -> bool {
    let p = home.join("test-drop");
    if !cfg!(debug_assertions) || !output.contains("<membaton-data nonce=") {
        return false;
    }
    match std::fs::read_to_string(&p).ok().and_then(|s| s.trim().parse::<u64>().ok()) {
        Some(n) if n > 0 => std::fs::write(&p, (n - 1).to_string()).is_ok(),
        _ => false,
    }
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
    // a Claude subagent's start (its compaction) or Stop/StopFailure carries the parent's session and main transcript
    // (0014 spec 6.3): nothing goes to the daemon, so no block is checked against, or sent again into, the main session
    if host == Host::Claude
        && matches!(event, "session-start" | "stop")
        && input["agent_id"].as_str().is_some_and(|a| !a.is_empty())
    {
        return log(&format!("subagent {event}: not handled"));
    }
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
        let found = codex_host(&proc::ancestors_until(proc::MAX_WALK, &|a| parent_is_codex(Some(&a.image)))).cloned();
        req.shared_host = found.as_ref().and_then(|a| proc::image_path(a.pid)).is_some_and(|p| app_server(&p));
        found.filter(|_| !req.shared_host)
    };
    if let Some(p) = host_process {
        (req.host_pid, req.host_ctime) = (Some(p.pid), Some(p.ctime));
    }
    let wait = if event == "session-start" { Duration::from_secs(3) } else { Duration::ZERO };
    let answer = exchange(&home, &req, wait, timed, t0);
    let mut start_notice = None;
    let (output, seq, conn, daemon_notice, running, lost) = match answer {
        Ok((r, port, token, health)) => {
            if let Some(l) = &r.log {
                log(l);
            }
            (r.output, r.seq, Some((port, token)), r.notice, Some(health), r.lost)
        }
        Err(e) => {
            log(&e.cause);
            // the start-failure notice, once per session (0001 section 1, 0003 section 8)
            if let Some(o) = &e.start
                && event == "session-start"
                && first_time(&home.dir.join("state"), &marker_name("notice-", host, session_id))
            {
                start_notice = Some(start_failure_notice(start_cause(&home, o).as_ref()));
            }
            (String::new(), None, None, None, None, Vec::new())
        }
    };
    let mut upgrade_with = None;
    let mut update_notice = None;
    let mut setup_notice = None;
    if event == "session-start" {
        if std::env::current_exe().is_ok_and(|exe| crate::setup::unfinished(&home, &exe)) {
            setup_notice = Some(crate::setup::not_finished(&home));
        }
        let var = if host == Host::Claude { "CLAUDE_PLUGIN_ROOT" } else { "PLUGIN_ROOT" };
        let root = std::env::var_os(var).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
        let check = upgrade::session_start_check(&home, root.as_deref(), running.as_ref().map(|h| h.version.as_str()), &log);
        (update_notice, upgrade_with) = (check.notice, check.start);
    }
    // the notices share one systemMessage, separated by a space (sections 2 and 16)
    let elevated = (event == "session-start" && running.as_ref().is_some_and(|h| h.elevated)).then_some(ELEVATED_NOTICE);
    let notices = [start_notice.as_deref(), daemon_notice.as_deref(), update_notice.as_deref(), setup_notice.as_deref(), elevated].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let notice = (!notices.is_empty()).then_some(notices.as_str());
    let text = if event == "session-start" { session_start_output(notice, &output) } else { output };
    let dropped = take_drop(&home.dir, &text);
    if dropped {
        log("test-drop: output dropped");
    } else if !text.is_empty() {
        emit(&text);
    }
    // a notice that was not written is not shown
    let lost = if dropped { Vec::new() } else { lost };
    // after the output: the upgrader for a newer plugin release (0003 section 7)
    if let Some(path) = upgrade_with
        && let Err(e) = upgrade::start_upgrader(&home, &path)
    {
        log(&e);
    }
    // the ack goes to the daemon whose proof `exchange` checked, with the same token; it also marks the lost rows
    // whose notice was just written (0004 section 3)
    if let Some((port, token)) = conn
        && (seq.is_some() || !lost.is_empty())
    {
        let ack = HookRequest { event: "ack".into(), seq, shown: lost, source: None, ..req };
        let r = post(port, &token, "ack", &ack, Instant::now() + ACK_LIMIT);
        if let Err(e) = r {
            log(&format!("ack failed: {}", e.cause));
        }
    }
}

struct Failure {
    cause: String,
    /// The daemon was not confirmed: `ensure`'s outcome.
    start: Option<Outcome>,
}

impl From<String> for Failure {
    fn from(cause: String) -> Failure {
        Failure { cause, start: None }
    }
}

/// `ensure`, then the POST with the master token; also the answering daemon's `/health`.
fn exchange(home: &Home, req: &HookRequest, wait: Duration, timed: bool, t0: Instant) -> Result<(HookResponse, u16, String, client::Health), Failure> {
    let exe = upgrade::start_exe(home)?;
    let ready = match ensure::ensure(home, &exe, wait) {
        Outcome::Ready(r) => r,
        o => return Err(Failure { cause: o.cause().unwrap_or("not ready").to_string(), start: Some(o) }),
    };
    let reserve = if req.event == "prompt" { ACK_LIMIT } else { Duration::ZERO };
    let until = if timed { t0 + DEADLINE - reserve } else { Instant::now() + Duration::from_secs(5) };
    let r = post(ready.port, &ready.token, &req.event, req, until)?;
    Ok((r, ready.port, ready.token, ready.health))
}

/// Session-start's notice while the daemon reports `"elevated": true` (0010 section 10).
pub const ELEVATED_NOTICE: &str = "The MemBaton daemon runs as administrator. Run `membaton daemon stop`; the next hook starts it unelevated (hook.log names a cause if that fails).";

/// Why the daemon could not start, as the start-failure notice names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartCause {
    Storm,
    /// `upgrade.lock` stayed held to the deadline (0016 spec 9 row 1).
    Updating,
    Reserved(u16),
    InUse(u16),
    Denied(u16),
    Other(u16, i32),
}

/// The start-failure notice (0001 section 1; the start storm, 0003 section 8).
pub fn start_failure_notice(cause: Option<&StartCause>) -> String {
    let base = "MemBaton could not start its daemon";
    let setup = "Run `membaton setup` to choose another port.";
    match cause {
        None => format!("{base}. Run `membaton doctor`."),
        Some(StartCause::Storm) => format!("{base}: {}. Run `membaton doctor`.", upgrade::STORM_CAUSE),
        Some(StartCause::Updating) => format!("{base}: {}. Run `membaton doctor`.", ensure::UPDATING),
        Some(StartCause::Reserved(p)) => format!("{base}: port {p} is reserved by Windows. {setup}"),
        Some(StartCause::InUse(p)) => format!("{base}: port {p} is in use by another program. {setup}"),
        Some(StartCause::Denied(p)) => format!("{base}: port {p} is held or denied by another program (error 10013). {setup}"),
        Some(StartCause::Other(p, c)) => format!("{base}: port {p} cannot be used (error {c}). {setup}"),
    }
}

/// The port's cause, only while `daemon.lock` shows no daemon and nothing answered: an excluded range, else
/// one exclusive test bind, closed at once (a WSAEADDRINUSE retried once 200 ms later).
pub fn port_cause(port: u16, lock_free: bool, answered: bool, excluded: &[(u16, u16)], test_bind: &dyn Fn(u16) -> std::io::Result<()>) -> Option<StartCause> {
    if !lock_free || answered {
        return None;
    }
    if excluded.iter().any(|(a, b)| (*a..=*b).contains(&port)) {
        return Some(StartCause::Reserved(port));
    }
    let mut r = test_bind(port);
    if r.as_ref().err().and_then(|e| e.raw_os_error()) == Some(10048) {
        std::thread::sleep(Duration::from_millis(200));
        r = test_bind(port);
    }
    match r.err()?.raw_os_error() {
        Some(10048) => Some(StartCause::InUse(port)),
        Some(10013) => Some(StartCause::Denied(port)),
        code => Some(StartCause::Other(port, code.unwrap_or(0))),
    }
}

fn start_cause(home: &Home, o: &Outcome) -> Option<StartCause> {
    match o {
        Outcome::StartStorm(_) => Some(StartCause::Storm),
        Outcome::Updating(_) => Some(StartCause::Updating),
        Outcome::NoAnswer(_) => {
            let port = daemon::effective_port(home, &crate::settings::load_from_env(&home.dir).settings).ok()?;
            let free = matches!(daemon::read_lock(&home.dir), Ok(daemon::LockState::Free));
            port_cause(port, free, false, &crate::port::excluded_ranges(), &crate::port::test_bind)
        }
        _ => None,
    }
}

fn post(port: u16, token: &str, route: &str, req: &HookRequest, until: Instant) -> Result<HookResponse, Failure> {
    let auth = format!("Bearer {token}");
    let body = serde_json::to_vec(req).map_err(|e| Failure::from(e.to_string()))?;
    let r = client::request_until(port, "POST", &format!("/hook/{route}"), &[("Authorization", &auth), ("Content-Type", "application/json")], &body, until)
        .map_err(|e| Failure::from(format!("/hook/{route} failed: {e}")))?;
    if r.status != 200 {
        return Err(Failure::from(format!("/hook/{route} answered HTTP {}", r.status)));
    }
    serde_json::from_slice(&r.body).map_err(|e| Failure::from(format!("/hook/{route} answered unreadable JSON: {e}")))
}
