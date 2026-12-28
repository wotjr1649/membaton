//! The hook CLI `membaton hook <claude|codex> <session-start|prompt|stop|answer>` (spec section 3 "Common to
//! hook processes"). Errors are logged when possible. A timed-out hook exits without waiting for I/O.

use crate::client;
use crate::daemon::{self, Home};
use crate::ensure::{self, Outcome};
use crate::{evidence, exclusion};
use crate::hook::{ENV_FIELD_MAX, HookRequest, HookResponse, HookText, MAX_BODY};
use crate::scope::Host;
use crate::summarizer::transcript;
use crate::{auth, hooklog, inject, proc, redact, sanitize, upgrade};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// Leave room for the host's shell around the 10-second session-start hook.
const START_DEADLINE: Duration = Duration::from_secs(9);
const DEADLINE: Duration = Duration::from_millis(1500);
/// The ack's own limit, reserved inside prompt's 1.5 seconds (spec section 8).
const ACK_LIMIT: Duration = Duration::from_millis(300);
const MARKER_MAX_AGE: Duration = Duration::from_secs(7 * 86_400);

fn emit(mut out: impl Write, text: &str) -> std::io::Result<()> {
    out.write_all(text.as_bytes())?;
    out.flush()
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

const ANSWER_SHAPE: &str = "the question tool's input has another shape; nothing sent";

/// The text an answer of Claude's question tool is captured as (0039 spec 3.2): each answered question in the input's order, once, with its
/// answer; a single-choice answer that is exactly a label carries that option's description. Each of the three is one line, so no part
/// can show another part's label. Empty when nothing was answered; an input of another shape gives a fixed line for hook.log.
pub fn answer_text(input: &Value) -> Result<String, &'static str> {
    let (Some(questions), Some(answers)) = (input["tool_input"]["questions"].as_array(), input["tool_response"]["answers"].as_object()) else {
        return Err(ANSWER_SHAPE);
    };
    // each part is cleaned and redacted as a text of its own, while what began a line still does, and then is one line (0044 spec 1.3)
    let part = |x: &str| {
        // without the injected blocks first, as the daemon takes them: a part that is only one is empty
        let lines = transcript::without_blocks(x).replace("\r\n", "\n").replace('\r', "\n");
        sanitize::one_line(&redact::redact(&sanitize::sanitize(&lines, true), &redact::Opts::TEXT))
    };
    let mut sent = HashSet::new();
    let mut pairs = Vec::new();
    for q in questions {
        let question = q["question"].as_str().ok_or(ANSWER_SHAPE)?;
        let Some(answer) = answers.get(question) else { continue };
        let answer = answer.as_str().ok_or(ANSWER_SHAPE)?;
        let shown = part(answer);
        if shown.trim().is_empty() || !sent.insert(question) {
            continue;
        }
        // several choices come as one joined string, which names no one option
        let chosen = q["options"].as_array().filter(|_| q["multiSelect"] != true).and_then(|o| o.iter().find(|o| o["label"] == answer));
        let note = chosen.and_then(|o| o["description"].as_str()).map(part).filter(|d| !d.trim().is_empty()).map_or_else(String::new, |d| format!("\nOption: {d}"));
        pairs.push(format!("Question: {}\nAnswer: {shown}{note}", part(question)));
    }
    Ok(pairs.join("\n"))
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

/// An empty file, durable before it is relied on: the marker of a switched-off session (U120) and the record of its acknowledgement.
fn seed(path: &Path) -> bool {
    if !path.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) {
        return false;
    }
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(f) => f.sync_all().is_ok(),
        // what is already there is never touched: only a valid, content-free marker counts
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => exclusion::local(path) == exclusion::Local::Present,
        Err(_) => false,
    }
}

pub fn run(host: Host, event: &str) {
    let t0 = Instant::now();
    let limit = if event == "session-start" { START_DEADLINE } else { DEADLINE };
    // This process handles exactly one hook. Never wait on the writer: a host
    // may leave its pipe open without reading. A partial write gets no ack.
    if std::thread::Builder::new().spawn(move || {
        std::thread::sleep(limit.saturating_sub(t0.elapsed()));
        std::process::exit(0);
    }).is_err() {
        return;
    }
    // No home, nowhere to log: end quietly.
    let Ok(home) = daemon::resolve_home(None) else { return };
    let log = |cause: &str| hooklog::append(&home.dir, host.as_str(), event, cause);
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
    // a Claude subagent's start (its compaction), Stop/StopFailure or answer carries the parent's session and main transcript
    // (0014 spec 6.3): nothing goes to the daemon, so no block is checked against, or sent again into, the main session
    if host == Host::Claude
        && matches!(event, "session-start" | "stop" | "answer")
        && input["agent_id"].as_str().is_some_and(|a| !a.is_empty())
    {
        return log(&format!("subagent {event}: not handled"));
    }
    let (Some(session_id), Some(cwd)) = (input["session_id"].as_str(), input["cwd"].as_str()) else {
        return log("standard input lacks session_id or cwd");
    };
    // U120, U317: a prompt whose first line, behind Codex's editor context, is exactly a command switches the session off, on either host and only from the main
    // thread of the conversation: any agent_id (a subagent signal) other than an absent, null or empty one is never a command.
    // The marker is written before the daemon is contacted and carried by every later hook until the daemon confirms.
    let subagent = !(input["agent_id"].is_null() || input["agent_id"].as_str() == Some(""));
    let marker = exclusion::marker_path(&home.dir, host, session_id);
    let command = event == "prompt" && !subagent && input["prompt"].as_str().is_some_and(|p| exclusion::is_command(evidence::control_text(host, p)));
    if command {
        seed(&marker);
    }
    // a marker whose state cannot be told (a lookup error is not "absent"): the hook serves nothing and contacts no daemon, and
    // nothing is recorded anywhere on a guess
    let marked = match exclusion::local(&marker) {
        exclusion::Local::Present => true,
        exclusion::Local::Absent => false,
        // a command in hand still asks the daemon, which holds the durable record
        exclusion::Local::Unknown if command => false,
        exclusion::Local::Unknown => {
            log("memory off: the local marker cannot be read; nothing is injected");
            if matches!(event, "prompt" | "session-start") {
                let text = if event == "prompt" { inject::prompt_output(Some(exclusion::UNCONFIRMED), "") } else { session_start_output(Some(exclusion::UNCONFIRMED), "") };
                let _ = emit(std::io::stdout(), &text);
            }
            return;
        }
    };
    if command && !marked {
        log("memory off: the local marker could not be written; the daemon is asked all the same");
    }
    let off = command || marked;
    // 0022: a main session's prompt and closing event carry the host's identity of the turn, the prompt its raw text and a Stop its final answer
    // (never StopFailure's error string or an interrupt); nothing of a subagent, and nothing of a session that is switched off or marked
    let main = !subagent && !off;
    let text = |key: &str| input[key].as_str().map(HookText::from);
    // 0039: an answer of the question tool is only a capture, so where nothing would be captured nothing is sent
    let answered = match event {
        "answer" if !main || input["tool_name"] != "AskUserQuestion" => return,
        "answer" => match answer_text(&input) {
            Ok(t) if t.is_empty() => return,
            Ok(t) => Some(HookText(t)),
            Err(cause) => return log(cause),
        },
        _ => None,
    };
    let mut req = HookRequest {
        host: host.as_str().into(),
        event: event.into(),
        session_id: session_id.into(),
        cwd: cwd.into(),
        source: input["source"].as_str().map(String::from),
        transcript_path: input["transcript_path"].as_str().filter(|p| !p.is_empty()).map(String::from),
        off,
        rid: if main && event != "session-start" { request_digest(host, &input) } else { None },
        prompt: if main && event == "prompt" { text("prompt") } else { answered },
        answer: if main && event == "stop" && input["hook_event_name"].as_str() == Some("Stop") { text("last_assistant_message") } else { None },
        sub: event == "prompt" && subagent,
        ..Default::default()
    };
    let asked = req.off;
    let host_process = if host == Host::Claude {
        req.claude_project_dir = std::env::var("CLAUDE_PROJECT_DIR").ok().filter(|v| !v.is_empty());
        // an environment field is bounded as it is written into the request (an escaped control character takes six bytes), so the daemon's
        // body limit holds for every accepted input
        if req.claude_project_dir.as_ref().is_some_and(|v| serde_json::to_string(v).map_or(true, |j| j.len() > ENV_FIELD_MAX + 2)) {
            req.claude_project_dir = None;
            log("CLAUDE_PROJECT_DIR is over 32 KiB; left out");
        }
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
    let answer = exchange(&home, &req, wait, t0);
    let mut start_notice = None;
    let mut answer_excluded = false;
    let (output, seq, conn, mut daemon_notice, running, lost, doc) = match answer {
        Ok((r, port, token, health)) => {
            if let Some(l) = &r.log {
                log(l);
            }
            answer_excluded = r.excluded;
            (r.output, r.seq, Some((port, token)), r.notice, Some(health), r.lost, r.doc)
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
            (String::new(), None, None, None, None, Vec::new(), None)
        }
    };
    // U120: only the daemon's own word confirms a switch (an older daemon never sends it); an answer to a request that carried the
    // switch, or to a session the daemon holds off, is never served whatever it holds, with its notice, and nothing of it is
    // acknowledged back. The acknowledgement is this hook's: shown while its record is absent, recorded only after it was written.
    let confirmed = answer_excluded;
    let (mut output, mut seq, mut lost, mut doc) = (output, seq, lost, doc);
    let mut off_notice = None;
    let ack = exclusion::ack_path(&home.dir, host, session_id);
    if asked || confirmed {
        (output, seq, lost, daemon_notice, doc) = (String::new(), None, Vec::new(), None, None);
        if confirmed {
            if !asked {
                // a default the daemon applied: the later hooks carry it too
                seed(&marker);
            }
            if matches!(event, "prompt" | "session-start") && exclusion::local(&ack) != exclusion::Local::Present {
                off_notice = Some(exclusion::ACK);
            }
        } else {
            log("memory off: not confirmed by the daemon; nothing is injected");
            if matches!(event, "prompt" | "session-start") {
                off_notice = Some(exclusion::UNCONFIRMED);
            }
        }
    }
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
    // as late as possible, after everything else the hook did: an answer that was in flight when another hook of this session wrote
    // the marker (or when the marker became unreadable) is dropped with its notice, never printed or acknowledged
    if !asked && !confirmed && exclusion::local(&marker) != exclusion::Local::Absent {
        log("memory off: the marker appeared while the daemon answered; the answer is dropped");
        (output, seq, lost, daemon_notice, doc) = (String::new(), None, Vec::new(), None, None);
    }
    // the notices share one systemMessage, separated by a space (sections 2 and 16)
    let elevated = (event == "session-start" && running.as_ref().is_some_and(|h| h.elevated)).then_some(ELEVATED_NOTICE);
    let notices = [off_notice, start_notice.as_deref(), daemon_notice.as_deref(), update_notice.as_deref(), setup_notice.as_deref(), elevated].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let notice = (!notices.is_empty()).then_some(notices.as_str());
    let text = match (event, off_notice) {
        ("session-start", _) => session_start_output(notice, &output),
        // a prompt prints its answer, or only the user-only notice of the switch (an empty answer is never injected)
        ("prompt", Some(n)) if output.is_empty() => inject::prompt_output(Some(n), ""),
        _ => output,
    };
    let dropped = take_drop(&home.dir, &text);
    let output_failed = !dropped && !text.is_empty() && emit(std::io::stdout(), &text).is_err();
    if dropped {
        log("test-drop: output dropped");
    } else if output_failed {
        log("cannot write standard output");
    } else if off_notice == Some(exclusion::ACK) {
        // the user was shown it: not again
        seed(&ack);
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
    if !output_failed
        && let Some((port, token)) = conn
        && (seq.is_some() || doc.is_some() || !lost.is_empty())
    {
        let ack = HookRequest { event: "ack".into(), seq, doc, shown: lost, source: None, rid: None, prompt: None, answer: None, ..req };
        let r = post(port, &token, "ack", &ack, Instant::now() + ACK_LIMIT);
        if let Err(e) = r {
            log(&format!("ack failed: {}", e.cause));
        }
    }
}

#[test]
fn emit_requires_every_byte_and_a_successful_flush() {
    use std::io::{ErrorKind, Result};
    struct Pipe(usize);
    impl Write for Pipe {
        fn write(&mut self, bytes: &[u8]) -> Result<usize> {
            if self.0 == 0 {
                return Err(ErrorKind::BrokenPipe.into());
            }
            let n = bytes.len().min(self.0);
            self.0 -= n;
            Ok(n)
        }
        fn flush(&mut self) -> Result<()> {
            Err(ErrorKind::WriteZero.into())
        }
    }
    assert_eq!(emit(Pipe(0), "abc").unwrap_err().kind(), ErrorKind::BrokenPipe);
    assert_eq!(emit(Pipe(1), "abc").unwrap_err().kind(), ErrorKind::BrokenPipe);
    assert_eq!(emit(Pipe(3), "abc").unwrap_err().kind(), ErrorKind::WriteZero);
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
fn exchange(home: &Home, req: &HookRequest, wait: Duration, t0: Instant) -> Result<(HookResponse, u16, String, client::Health), Failure> {
    let exe = upgrade::start_exe(home)?;
    let ready = match ensure::ensure(home, &exe, wait) {
        Outcome::Ready(r) => r,
        o => return Err(Failure { cause: o.cause().unwrap_or("not ready").to_string(), start: Some(o) }),
    };
    let reserve = if req.event == "prompt" { ACK_LIMIT } else { Duration::ZERO };
    let until = if req.event == "session-start" { Instant::now() + Duration::from_secs(5) } else { t0 + DEADLINE - reserve };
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

/// The host's own identity of a prompt, as a digest (never the id itself): Claude's `prompt_id` or Codex's `turn_id`, each under its own
/// domain so one host's value never stands for the other's. None when the host gave none or a malformed one.
pub fn request_digest(host: Host, input: &serde_json::Value) -> Option<String> {
    let (field, domain) = match host {
        Host::Claude => ("prompt_id", "claude-prompt"),
        Host::Codex => ("turn_id", "codex-turn"),
    };
    let id = input[field].as_str().filter(|s| (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b)))?;
    Some(crate::scope::sha256_hex(format!("membaton-request-v1\0{domain}\0{id}").as_bytes())[..32].to_string())
}
