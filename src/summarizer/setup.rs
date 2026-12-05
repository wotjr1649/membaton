//! `membaton summarizer test` (spec section 16): the CLI side in the user's terminal (the Codex or Claude login
//! link and `summarizer.codex_path` or `summarizer.claude_path` from `PATH`, then the daemon) and the daemon's `/admin/summarizer/test`, which
//! sends the fixed sample as a run would, past the daily cap and while runs are stopped.

use super::backend::{self, Failure, Request};
use super::codex::{self, Login};
use super::{INSTRUCTIONS, SAMPLE, backend_for, claude, end_pause, judge, meta_put, schema, set_pause, set_stop, utc};
use crate::core::Core;
use crate::daemon::Home;
use crate::ensure::{self, Outcome};
use crate::{client, policy, settings};
use rusqlite::{TransactionBehavior, params};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};

const ELEVATED: &str = "This terminal runs elevated, so MemBaton only created the login link. Run `membaton summarizer test` again from a normal terminal: no daemon or summarizer may run elevated.";
const ELEVATED_NO_LINK: &str = "This terminal runs elevated, but MemBaton created no login link (see above) and did nothing else. Run `membaton summarizer test` again from a normal terminal: no daemon or summarizer may run elevated.";

/// The one elevation check of the CLI: the process token is elevated. A token that cannot be read counts
/// as elevated, so the CLI then starts nothing.
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: the token handle is closed after one query into a TOKEN_ELEVATION of the size passed.
    unsafe {
        let mut h = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut h) == 0 {
            return true;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut n = 0u32;
        let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
        let ok = GetTokenInformation(h, TokenElevation, (&raw mut e).cast(), size, &mut n) != 0;
        CloseHandle(h);
        !ok || e.TokenIsElevated != 0
    }
}

/// The test output's line about the login.
fn describe(login: &Login, cause: Option<&str>) -> String {
    match (login, cause) {
        (Login::Link(t), _) => format!("Codex login: MemBaton's Codex home links to {}.", t.display()),
        (Login::Fallback(h), Some(c)) if c == codex::NO_PRIVILEGE => format!(
            "Codex login: no link ({c}; Windows allows it only from an elevated terminal or with Developer Mode on), so the summarizer runs Codex in {} instead. Rerun `membaton summarizer test` from such a terminal to replace this fallback with the link.",
            h.display()
        ),
        (Login::Fallback(h), c) => format!("Codex login: no link ({}), so the summarizer runs Codex in {} instead.", c.unwrap_or("fallback"), h.display()),
    }
}

/// The test output's line about the Claude login link.
fn describe_claude(target: Option<&Path>, cause: Option<&str>) -> String {
    match (target, cause) {
        (Some(t), _) => format!("Claude login: MemBaton's Claude folder links to {}.", t.display()),
        (None, Some(c)) if c == codex::NO_PRIVILEGE => format!(
            "Claude login: no link ({c}; Windows allows it only from an elevated terminal or with Developer Mode on). Set CLAUDE_CODE_OAUTH_TOKEN in .env, or rerun `membaton summarizer test` from such a terminal."
        ),
        (None, c) => format!("Claude login: no link ({}). Set CLAUDE_CODE_OAUTH_TOKEN in .env, or log in to Claude Code and rerun `membaton summarizer test`.", c.unwrap_or("none")),
    }
}

/// `membaton summarizer test`. `main` passes the elevation check, the user's Codex home (its `CODEX_HOME`,
/// otherwise `%USERPROFILE%\.codex`), the user's Claude folder (its `CLAUDE_CONFIG_DIR`, otherwise
/// `%USERPROFILE%\.claude`) and its `PATH`; `exe` starts the daemon when none answers. Elevated, it only creates
/// the login link and neither starts nor calls the daemon.
pub fn cli_test(home: &Home, exe: &Path, elevated: bool, user_codex_home: &Path, user_claude: &Path, path_var: Option<&OsStr>) -> Result<String, String> {
    let s = settings::load(&home.dir, &|_| None).settings.summarizer;
    let mut out = Vec::new();
    let mut body = json!({});
    match s.backend.as_str() {
        "none" => return Err("no summarizer is set; run `membaton config set summarizer.backend <codex|claude|anthropic|openai>` first".into()),
        "codex" => {
            let (login, cause) = codex::link_login(&home.dir, user_codex_home)?;
            out.push(describe(&login, cause));
            if elevated {
                out.push(if matches!(login, Login::Link(_)) { ELEVATED } else { ELEVATED_NO_LINK }.into());
                return Ok(out.join("\n"));
            }
            body = json!({"codex_home": login.to_json()});
            if s.codex_path.is_none() {
                let Some(p) = codex::find_codex(path_var) else {
                    out.push("No codex.exe, nor a codex.cmd with its bundled codex.exe, on PATH; set summarizer.codex_path to codex.exe.".into());
                    return Err(out.join("\n"));
                };
                let p = p.to_string_lossy();
                settings::set(&home.dir, "summarizer.codex_path", &p)?;
                out.push(format!("summarizer.codex_path set to {p}"));
            }
        }
        "claude" => {
            let (target, cause) = claude::link_login(&home.dir, user_claude)?;
            out.push(describe_claude(target.as_deref(), cause));
            if elevated {
                out.push(if target.is_some() { ELEVATED } else { ELEVATED_NO_LINK }.into());
                return Ok(out.join("\n"));
            }
            body = json!({"claude_cred": claude::cred_meta(target.as_deref())});
            if s.claude_path.is_none() {
                let Some(p) = claude::find_claude(path_var) else {
                    out.push("No claude.exe on PATH; set summarizer.claude_path to claude.exe.".into());
                    return Err(out.join("\n"));
                };
                let p = p.to_string_lossy();
                settings::set(&home.dir, "summarizer.claude_path", &p)?;
                out.push(format!("summarizer.claude_path set to {p}"));
            }
        }
        _ if elevated => return Err("run `membaton summarizer test` from a normal terminal, not an elevated one".into()),
        _ => {}
    }
    let fail = |mut out: Vec<String>, e: String| {
        out.push(e);
        Err(out.join("\n"))
    };
    let ready = match ensure::ensure(home, exe, Duration::from_secs(3)) {
        Outcome::Ready(r) => r,
        o => return fail(out, format!("the daemon is not available: {}", o.cause().unwrap_or("not ready"))),
    };
    let auth = format!("Bearer {}", ready.token);
    // a run in flight (with its input-fault sample) finishes first, then the test takes up to the time limit
    let wait = Duration::from_secs(3 * u64::from(s.timeout_seconds) + 30);
    let headers = [("Authorization", auth.as_str()), ("Content-Type", "application/json")];
    let r = match client::request(ready.port, "POST", "/admin/summarizer/test", &headers, body.to_string().as_bytes(), wait) {
        Ok(r) => r,
        Err(e) => return fail(out, format!("the summarizer test request failed: {e}")),
    };
    let v = r.json();
    if r.status != 200 || v["ok"] != true {
        let why = v["error"].as_str().map_or_else(|| format!("HTTP {}", r.status), String::from);
        return fail(out, format!("summarizer test failed: {why}"));
    }
    let n = |k: &str| v[k].as_i64().map_or("-".to_string(), |n| n.to_string());
    out.push(format!("answer: {}", v["answer"].as_str().unwrap_or("")));
    out.push(format!("tokens: {} in, {} out", n("in_tokens"), n("out_tokens")));
    out.push(format!("time: {} ms", n("latency_ms")));
    Ok(out.join("\n"))
}

/// `/admin/summarizer/test`: records the Codex or Claude login the CLI sends (`meta.summary_codex_home`,
/// `meta.summary_claude_cred`), then sends the fixed sample through the configured backend as a run would, after any
/// run in flight, even past the daily cap, while runs are stopped and during a usage-limit pause. Its `summary_log`
/// row has outcome `test` when the answer fits the schema, which lifts a setup stop and a pause; a setup error stops
/// runs and a usage limit pauses them as a run's would. Err: a malformed request.
pub fn admin_test(core: &Core, body: &[u8]) -> Result<Value, String> {
    let v: Value = if body.is_empty() { json!({}) } else { serde_json::from_slice(body).map_err(|e| e.to_string())? };
    let login = match v.get("codex_home") {
        None => None,
        Some(h) => Some(Login::from_json(h).ok_or(r#"codex_home must be {"link": <absolute path>} or {"fallback": <absolute path>}"#)?),
    };
    let cred = match v.get("claude_cred") {
        None => None,
        Some(c) => Some(c.as_str().and_then(claude::parse_cred).ok_or(r#"claude_cred must be an absolute path or "none""#)?),
    };
    let db = |e: rusqlite::Error| format!("database error: {e}");
    let _one = core.summarizer.pass.lock().unwrap_or_else(|e| e.into_inner());
    core.summarizer.reload();
    let s = core.summarizer.settings();
    if let Some(l) = &login {
        meta_put(&core.conn(), "summary_codex_home", &l.meta()).map_err(db)?;
    }
    if let Some(c) = &cred {
        meta_put(&core.conn(), "summary_claude_cred", &claude::cred_meta(c.as_deref())).map_err(db)?;
    }
    let Some(b) = backend_for(core, &s) else { return Ok(json!({"ok": false, "error": "no summarizer is set"})) };
    let keys = backend::read_env(&core.summarizer.home);
    let schema = schema();
    let req = Request {
        instructions: INSTRUCTIONS,
        input: SAMPLE,
        schema: &schema,
        model: s.model(),
        effort: &s.effort,
        timeout: Duration::from_secs(u64::from(s.timeout_seconds)),
        keys: &keys,
    };
    let t = Instant::now();
    let r = b.call(&req);
    let latency = r.reached.then(|| t.elapsed().as_millis() as i64);
    let a = r.result.as_ref().ok();
    let judged = judge(&r);
    // spec: the fixed sample with an input fault or an unusable answer is a setup error for a run's sample; the test
    // sends the same sample, so it gets the same setup error
    let (outcome, stop, mut error) = match &judged {
        Ok(_) => ("test", None, None),
        Err(Failure::InputFault) => ("setup_error", Some(backend::sample_refused(&s.backend)), None),
        Err(Failure::Unusable) => ("setup_error", Some(backend::SAMPLE_UNUSABLE), None),
        Err(Failure::Setup(c)) => ("setup_error", Some(*c), None),
        Err(Failure::Limit(_)) => ("limited", None, None),
        Err(Failure::Transient(m)) => ("failed", None, Some(m.clone())),
    };
    let w = policy::wall_ms();
    {
        let mut conn = core.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db)?;
        match (stop, &judged) {
            (Some(c), _) => set_stop(core, &tx, "-", c, w).map_err(db)?,
            (None, Ok(_)) => {
                tx.execute("DELETE FROM meta WHERE k IN ('summary_stop_cause', 'summary_stop_ms')", []).map_err(db)?;
                end_pause(&tx).map_err(db)?;
            }
            (None, Err(Failure::Limit(reset))) => {
                let until = set_pause(core, &tx, "-", &s.backend, *reset, w).map_err(db)?;
                error = Some(format!("the {} usage limit was reached; summaries wait until {} UTC", s.backend, utc(until)));
            }
            _ => {}
        }
        // e.g. the claude login link replaced during the call: the test's outcome stands, then runs stop
        if let Some(c) = b.after() {
            set_stop(core, &tx, "-", c, w).map_err(db)?;
        }
        tx.execute(
            "INSERT INTO summary_log(at_ms, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![w, s.backend, s.model(), outcome, SAMPLE.chars().count() as i64, a.and_then(|a| a.in_tokens), a.and_then(|a| a.out_tokens), latency],
        )
        .map_err(db)?;
        tx.commit().map_err(db)?;
    }
    if outcome == "test" {
        core.summarizer.wake();
    }
    Ok(json!({
        "ok": outcome == "test", "outcome": outcome, "error": stop.map(String::from).or(error),
        "answer": a.map(|a| a.text.as_str()), "in_tokens": a.and_then(|a| a.in_tokens), "out_tokens": a.and_then(|a| a.out_tokens),
        "latency_ms": latency
    }))
}
