//! `membaton summarizer test` (spec section 16): the CLI side in the user's terminal (the Codex login link and
//! `summarizer.codex_path` or `summarizer.claude_path` from `PATH`, then the daemon; no Claude link, U38) and the
//! daemon's `/admin/summarizer/test`, which sends the fixed sample as a run would, past the daily cap and while runs are stopped.

use super::backend::{self, Failure, Request};
use super::codex::{self, Login};
use super::{SAMPLE, breaker_reset, instructions, backend_for, claude, clear_claude, end_pause, judge, lift_stop, meta_put, prompt_sha, schema, set_pause, set_stop};
use crate::core::Core;
use crate::daemon::Home;
use crate::ensure::{self, Outcome};
use crate::{client, policy, settings};
use rusqlite::{TransactionBehavior, params};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// `summarizer test`'s answers when no call is made or a call is ended (0016 P0 row 6, spec 4).
pub const STOPPING: &str = "the daemon is stopping";
pub const BUSY: &str = "busy, try again";
/// The 400 answer to a request without `wait_ms` (an older CLI).
pub const OLD_CLI: &str = "run `membaton summarizer test` again with the installed MemBaton";
/// The CLI's stop before any request when the running daemon is older than it.
pub const OLDER_DAEMON: &str = "the running daemon is older than this command; run `membaton daemon stop`, then try again";
/// `wait_ms`, the milliseconds the CLI waits for the answer: 3 times the longest limit plus 30 s at most.
pub const WAIT_MS: std::ops::RangeInclusive<u64> = 5_001..=1_830_000;
/// The daemon answers this long before the CLI stops waiting.
const MARGIN: Duration = Duration::from_secs(5);

/// Whether the process token is elevated, for `summarizer detect`'s symbolic-link line only (0010: no command
/// refuses elevation). A token that cannot be read counts as not elevated, so detect claims no link ability.
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: the token handle is closed after one query into a TOKEN_ELEVATION of the size passed.
    unsafe {
        let mut h = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut h) == 0 {
            return false;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut n = 0u32;
        let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
        let ok = GetTokenInformation(h, TokenElevation, (&raw mut e).cast(), size, &mut n) != 0;
        CloseHandle(h);
        ok && e.TokenIsElevated != 0
    }
}

/// Said in both fallback messages, without checking for the file (0011 spec section 9).
const FALLBACK_NOTE: &str = "That folder's AGENTS.md, if it exists, then loads as the summarizer's instructions; the link avoids that.";

/// The test output's line about the login.
pub fn describe(login: &Login, cause: Option<&str>) -> String {
    match (login, cause) {
        (Login::Link(t), _) => format!("Codex login: MemBaton's Codex home links to {}.", t.display()),
        (Login::Fallback(h), Some(c)) if c == codex::NO_PRIVILEGE => format!(
            "Codex login: no link ({c}; Windows allows it only from an elevated terminal or with Developer Mode on), so the summarizer runs Codex in {} instead. Rerun `membaton summarizer test` from such a terminal to replace this fallback with the link. {FALLBACK_NOTE}",
            h.display()
        ),
        (Login::Fallback(h), c) => format!("Codex login: no link ({}), so the summarizer runs Codex in {} instead. {FALLBACK_NOTE}", c.unwrap_or("fallback"), h.display()),
    }
}

/// `membaton summarizer test` (0002 section 5): each listed backend in list order, or only `only`, listed or not.
/// `main` passes the user's Codex home (its `CODEX_HOME`, otherwise `%USERPROFILE%\.codex`) and its `PATH` after the
/// account check; `exe` starts the daemon when none answers. It makes no Claude link and deletes nothing (U38).
/// Elevated or not it runs the same way (0010). Ok when every tested backend succeeded; the text is the same either way.
pub fn cli_test(home: &Home, exe: &Path, only: Option<&str>, user_codex_home: &Path, path_var: Option<&OsStr>) -> Result<String, String> {
    let s = settings::load(&home.dir, &|_| None).settings.summarizer;
    let tested: Vec<String> = match (only, &s.backends) {
        (Some(b), _) if settings::BACKENDS.contains(&b) => vec![b.to_string()],
        (Some(b), _) => return Err(format!("{b} is not a backend; expected codex, claude, anthropic or openai")),
        (None, Err(reason)) => return Err(format!("the summarizer is stopped: {reason}")),
        (None, Ok(l)) if l.is_empty() => {
            return Err("no summarizer is set; set `summarizer.backends` in ~/.membaton/settings.json (`membaton summarizer detect` suggests a value), or test one backend with --backend".into());
        }
        (None, Ok(l)) => l.clone(),
    };
    let mut out = Vec::new();
    let mut all = true;
    let mut daemon = None;
    for b in &tested {
        out.push(format!("[{b}]"));
        let ok = test_one(home, exe, &s, b, user_codex_home, path_var, &mut daemon, &mut out);
        all &= ok;
    }
    let text = out.join("\n");
    if all { Ok(text) } else { Err(text) }
}

/// One backend of `cli_test`: its login link and executable path, then one sample through the daemon.
/// Lines go to `out`; true when it succeeded.
#[allow(clippy::too_many_arguments)]
fn test_one(
    home: &Home,
    exe: &Path,
    s: &settings::SummarizerSettings,
    b: &str,
    user_codex_home: &Path,
    path_var: Option<&OsStr>,
    daemon: &mut Option<Result<ensure::Ready, String>>,
    out: &mut Vec<String>,
) -> bool {
    fn fail(out: &mut Vec<String>, e: String) -> bool {
        out.push(e);
        false
    }
    let mut body = json!({"backend": b});
    match b {
        "codex" => {
            let (login, cause) = match codex::link_login(&home.dir, user_codex_home) {
                Ok(l) => l,
                Err(e) => return fail(out, e),
            };
            out.push(describe(&login, cause));
            body["codex_home"] = login.to_json();
            if s.codex_path.is_none() {
                let Some(p) = codex::find_codex(path_var) else {
                    return fail(out, "No codex.exe, nor a codex.cmd with its bundled codex.exe, on PATH; set summarizer.codex_path to codex.exe.".into());
                };
                let p = p.to_string_lossy();
                if let Err(e) = settings::set(&home.dir, "summarizer.codex_path", &p) {
                    return fail(out, e);
                }
                out.push(format!("summarizer.codex_path set to {p}"));
            }
        }
        // the token in .env is the only Claude login, so there is no link to make (U38)
        "claude" if s.claude_path.is_none() => {
            let Some(p) = claude::find_claude(path_var) else {
                return fail(out, "No claude.exe on PATH; set summarizer.claude_path to claude.exe.".into());
            };
            let p = p.to_string_lossy();
            if let Err(e) = settings::set(&home.dir, "summarizer.claude_path", &p) {
                return fail(out, e);
            }
            out.push(format!("summarizer.claude_path set to {p}"));
        }
        _ => {}
    }
    let ready = match daemon.get_or_insert_with(|| match ensure::ensure(home, exe, Duration::from_secs(3)) {
        Outcome::Ready(r) => Ok(r),
        o => Err(format!("the daemon is not available: {}", o.cause().unwrap_or("not ready"))),
    }) {
        Ok(r) => r,
        Err(e) => return fail(out, e.clone()),
    };
    // only a daemon of this release or newer knows `wait_ms`; an older one would call with no reader (0016 P0 row 6)
    if !crate::release::Version::parse(&ready.health.version).is_some_and(|v| v >= crate::release::Version::current()) {
        return fail(out, OLDER_DAEMON.into());
    }
    let auth = format!("Bearer {}", ready.token);
    // a run in flight (with its input-fault sample) finishes first, then the test takes up to the time limit
    let wait = Duration::from_secs(3 * u64::from(s.timeout_seconds) + 30);
    body["wait_ms"] = json!(wait.as_millis() as u64);
    let headers = [("Authorization", auth.as_str()), ("Content-Type", "application/json")];
    let r = match client::request(ready.port, "POST", "/admin/summarizer/test", &headers, body.to_string().as_bytes(), wait) {
        Ok(r) => r,
        Err(e) => return fail(out, format!("the summarizer test request failed: {e}")),
    };
    let v = r.json();
    if v["login_deleted"] == true {
        out.push(claude::LOGIN_DELETED.into());
    }
    if r.status != 200 || v["ok"] != true {
        let why = v["error"].as_str().map_or_else(|| format!("HTTP {}", r.status), String::from);
        return fail(out, format!("summarizer test failed: {why}"));
    }
    let n = |k: &str| v[k].as_i64().map_or("-".to_string(), |n| n.to_string());
    out.push(format!("answer: {}", v["answer"].as_str().unwrap_or("")));
    out.push(format!("tokens: {} in, {} out", n("in_tokens"), n("out_tokens")));
    out.push(format!("time: {} ms", n("latency_ms")));
    true
}

/// `/admin/summarizer/test`: records the Codex login the CLI sends (`meta.summary_codex_home`), then sends the fixed sample through the named backend (`backend`, listed or not) as a
/// run would, after any run in flight, even past the daily cap, while that backend is stopped or paused and while the
/// list error holds (which it leaves in place). Its `summary_log` row has outcome `test` when the answer fits the
/// schema, which lifts that backend's stop and pause; a setup error stops it and a usage limit pauses it as a run's
/// would. For claude, a `.credentials.json` in MemBaton's Claude folder is deleted before and after the call as in a
/// run; `login_deleted` says a regular one was. Err: a malformed request, or one without `wait_ms` (an older CLI).
///
/// `wait_ms` (0016 P0 row 6) sets one deadline 5 s before the CLI stops waiting: the test waits for the pass lock only
/// while the backend's limit still fits before it (else "busy, try again", no call), and its call gets the time left.
/// The daemon's shutdown ends a waiting test, or its call, with "the daemon is stopping" and no row, stop or pause.
pub fn admin_test(core: &Core, body: &[u8]) -> Result<Value, String> {
    let t0 = Instant::now();
    let v: Value = if body.is_empty() { json!({}) } else { serde_json::from_slice(body).map_err(|e| e.to_string())? };
    let b = v["backend"].as_str().filter(|b| settings::BACKENDS.contains(b)).ok_or("backend must be codex, claude, anthropic or openai")?;
    let login = match v.get("codex_home") {
        None => None,
        Some(h) => Some(Login::from_json(h).ok_or(r#"codex_home must be {"link": <absolute path>} or {"fallback": <absolute path>}"#)?),
    };
    let wait = match v.get("wait_ms") {
        None => return Err(OLD_CLI.into()),
        Some(w) => w.as_u64().filter(|w| WAIT_MS.contains(w)).ok_or("wait_ms must be a whole number from 5001 to 1830000")?,
    };
    let deadline = t0 + Duration::from_millis(wait) - MARGIN;
    let no_call = |error: &str| -> Result<Value, String> { Ok(json!({"ok": false, "backend": b, "error": error})) };
    let db = |e: rusqlite::Error| format!("database error: {e}");
    // counted from here, so the pass returns between runs; the next check is woken once the test is done
    struct Waiting<'a>(&'a Core);
    impl Drop for Waiting<'_> {
        fn drop(&mut self) {
            self.0.summarizer.tests.fetch_sub(1, Ordering::SeqCst);
            self.0.summarizer.wake();
        }
    }
    core.summarizer.tests.fetch_add(1, Ordering::SeqCst);
    let _waiting = Waiting(core);
    let _one = {
        core.summarizer.reload();
        let limit = Duration::from_secs(u64::from(core.summarizer.settings().timeout_seconds));
        loop {
            if core.summarizer.stopping() {
                return no_call(STOPPING);
            }
            match core.summarizer.pass.try_lock() {
                Ok(g) => break g,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {}
            }
            if Instant::now() + limit > deadline {
                return no_call(BUSY);
            }
            core.summarizer.sleep(Duration::from_millis(50));
        }
    };
    core.summarizer.reload();
    let s = core.summarizer.settings();
    // checked after the lock and before the call
    if core.summarizer.stopping() {
        return no_call(STOPPING);
    }
    if let Some(l) = &login {
        meta_put(&core.conn(), "summary_codex_home", &l.meta()).map_err(db)?;
    }
    let Some(bk) = backend_for(core, &s, b) else { return Ok(json!({"ok": false, "error": "no such backend"})) };
    let keys = backend::read_env(&core.summarizer.home);
    let schema = schema();
    let instructions = instructions(&core.language);
    // claude: no `.credentials.json` in MemBaton's Claude folder before and after the call (U38)
    let clear = || if b == "claude" { clear_claude(core, "-") } else { Ok(false) };
    let before = clear();
    // the preparation above takes time: the stop flag and the time left are read again right before the call
    if core.summarizer.stopping() {
        return no_call(STOPPING);
    }
    let left = deadline.saturating_duration_since(Instant::now());
    if before.is_ok() && left.is_zero() {
        return no_call(BUSY);
    }
    let req = Request {
        instructions: &instructions,
        input: SAMPLE,
        schema: &schema,
        model: s.model(b),
        effort: s.effort(b),
        timeout: Duration::from_secs(u64::from(s.timeout_seconds)).min(left),
        keys: &keys,
    };
    // the row carries the attempt's own start time: the daily count belongs to the window the call was sent in
    let (at, t) = (policy::wall_ms(), Instant::now());
    let r = match before {
        Err(c) => backend::Reply { result: Err(Failure::Setup(c)), reached: false },
        Ok(_) => bk.call(&req),
    };
    let latency = r.reached.then(|| t.elapsed().as_millis() as i64);
    let after = if before.is_ok() { clear() } else { Ok(false) };
    let login_deleted = before == Ok(true) || after == Ok(true);
    // a call the daemon's shutdown ended: no row, stop or pause
    if core.summarizer.stopping() {
        return no_call(STOPPING);
    }
    let a = r.result.as_ref().ok();
    let judged = judge(&r);
    // spec: the fixed sample with an input fault or an unusable answer is a setup error for a run's sample; the test
    // sends the same sample, so it gets the same setup error
    let (outcome, stop, mut error) = match &judged {
        Ok(_) => ("test", None, None),
        Err(Failure::InputFault) => ("setup_error", Some(backend::sample_refused(b)), None),
        Err(Failure::Unusable) => ("setup_error", Some(backend::SAMPLE_UNUSABLE), None),
        Err(Failure::Setup(c)) => ("setup_error", Some(*c), None),
        Err(Failure::Limit(_)) => ("limited", None, None),
        Err(f) => ("failed", None, f.transient().map(|t| t.0.to_string())),
    };
    let w = policy::wall_ms();
    let zone = crate::localtime::Zone::detect();
    {
        let mut conn = core.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db)?;
        // the first reached call of a store without a daily period (a clean install tested before any hook) starts the current one
        // here, before its row, so the next read does not take this call for legacy UTC usage. Only a missing period, never a gate
        // for the test and never a move of an existing one.
        if latency.is_some() {
            crate::localtime::start_missing(&tx, &zone, at).map_err(db)?;
        }
        match (stop, &judged) {
            (Some(c), _) => set_stop(core, &tx, "-", b, c, w).map_err(db)?,
            (None, Ok(_)) => {
                lift_stop(&tx, b).map_err(db)?;
                end_pause(&tx, b).map_err(db)?;
                breaker_reset(&tx, b).map_err(db)?;
                // a successful explicit test of the affected backend releases an input hold (0018 spec 3, U106)
                tx.execute(&format!("UPDATE session SET {} , fault_backend=NULL WHERE hold_reason='input' AND fault_backend=?1", super::RESET_HOLD), [b]).map_err(db)?;
            }
            (None, Err(Failure::Limit(reset))) => {
                let until = set_pause(core, &tx, "-", b, *reset, &s, w).map_err(db)?;
                error = Some(format!("the {b} usage limit was reached; {b} is used again after {}", zone.at(until)));
            }
            _ => {}
        }
        // a .credentials.json that cannot be deleted after the call: the test's outcome stands, then claude stops
        if let (None, Err(c)) = (stop, after) {
            set_stop(core, &tx, "-", b, c, w).map_err(db)?;
        }
        tx.execute(
            "INSERT INTO summary_log(at_ms, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms, prompt_sha) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![at, b, s.model(b), outcome, SAMPLE.chars().count() as i64, a.and_then(|a| a.in_tokens), a.and_then(|a| a.out_tokens), latency, prompt_sha(&instructions, &schema)],
        )
        .map_err(db)?;
        tx.commit().map_err(db)?;
    }
    Ok(json!({
        "ok": outcome == "test", "backend": b, "outcome": outcome, "error": stop.map(String::from).or(error),
        "answer": a.filter(|_| judged.is_ok()).map(|a| super::shown_answer(&a.text)), "in_tokens": a.and_then(|a| a.in_tokens), "out_tokens": a.and_then(|a| a.out_tokens),
        "latency_ms": latency, "login_deleted": login_deleted
    }))
}
