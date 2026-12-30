//! The `claude` summarizer backend (spec section 16; 0002 section 9, U38): one `claude -p` per call in MemBaton's own
//! Claude folder `~/.membaton/state/claude-home` (`CLAUDE_CONFIG_DIR`), so the user's `~/.claude.json`, settings and
//! plugin store are not written. The only login is `CLAUDE_CODE_OAUTH_TOKEN` from `.env`; that folder holds no
//! `.credentials.json` (`delete_cred`), since a stale one can take precedence over the token.

use super::backend::{self, Answer, Backend, Failure, Reply, Request, Usage};
use super::codex;
use crate::core::Core;
use crate::settings::SummarizerSettings;
use serde_json::Value;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

// The setup-error causes of this backend (a fixed set of texts).
pub const NO_EXE: &str = "the Claude executable is missing";
pub const NO_TOKEN: &str = "Claude needs CLAUDE_CODE_OAUTH_TOKEN in .env: run `claude setup-token` and add the token";
pub const TOKEN_REJECTED: &str = "Claude rejected CLAUDE_CODE_OAUTH_TOKEN in .env; run `claude setup-token` and replace it";
pub const WRONG_EFFORT: &str = "summarizer.claude.effort is not low, medium, high, xhigh or max";
pub const REFUSED_LIMITS: &str = "Claude refused summarizer.claude.effort or summarizer.max_output_tokens for this model";
pub const CANNOT_DELETE: &str = "cannot delete .credentials.json in MemBaton's Claude folder";

/// Shown once per host at session start, and by the `summarizer test` that deleted it, after a regular
/// `.credentials.json` was deleted from MemBaton's Claude folder.
pub const LOGIN_DELETED: &str = "MemBaton deleted a separate Claude login in its folder; if Claude Code reports a login error, log in again.";

const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const CRED: &str = ".credentials.json";
/// The `result` prefixes of a rejected login; only which one matched is logged, never the text.
const LOGIN_PREFIXES: [&str; 2] = ["Failed to authenticate", "Not logged in"];
/// The exact structured `api_error` value of a plan usage limit.
const USAGE_LIMIT: &str = "usage_limit_reached";
/// And that of an answer whose text ended at the output limit.
const OUTPUT_LIMIT: &str = "max_output_tokens";
/// The words the CLI takes for `--effort`; it runs another word at its default and says so on stderr alone.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// `~/.membaton/state/claude-home`.
pub fn claude_home(home: &Path) -> PathBuf {
    home.join("state").join("claude-home")
}

/// Deletes `.credentials.json` in MemBaton's Claude folder (0002 section 9) as the login link code deletes what is in
/// its way, without following or opening a link: `symlink_metadata`, then `remove_file` (or `remove_dir` for a
/// directory link). Ok(true): it was a regular file (a login Claude saved there). A real directory of that name is
/// not deleted; it and a failed delete are `CANNOT_DELETE`.
pub fn delete_cred(home: &Path) -> Result<bool, &'static str> {
    use std::os::windows::fs::FileTypeExt;
    let p = claude_home(home).join(CRED);
    let ft = match std::fs::symlink_metadata(&p) {
        Ok(m) => m.file_type(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(CANNOT_DELETE),
    };
    let removed = if ft.is_symlink_dir() {
        std::fs::remove_dir(&p)
    } else if ft.is_dir() {
        return Err(CANNOT_DELETE);
    } else {
        std::fs::remove_file(&p)
    };
    removed.map(|()| !ft.is_symlink()).map_err(|_| CANNOT_DELETE)
}

/// The first `claude.exe` on `PATH`.
pub fn find_claude(path_var: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path_var?).filter(|d| d.is_absolute()).map(|d| d.join("claude.exe")).find(|p| p.is_file())
}

/// The arguments after the executable.
pub fn args(req: &Request) -> Vec<String> {
    let schema = req.schema.to_string();
    [
        "-p", "--model", req.model, "--effort", req.effort, "--tools", "", "--setting-sources", "", "--strict-mcp-config", "--mcp-config",
        r#"{"mcpServers":{}}"#, "--no-session-persistence", "--output-format", "stream-json", "--verbose", "--json-schema", &schema, "--system-prompt", req.instructions,
    ]
    .map(String::from)
    .to_vec()
}

/// The backend for one run: the executable. The token is checked at the call, where the keys of `.env` are known.
pub fn prepare(core: &Core, s: &SummarizerSettings) -> Arc<dyn Backend> {
    let Some(exe) = s.claude_path.as_deref().map(PathBuf::from).filter(|p| p.is_file()) else {
        return backend::unreached(Failure::Setup(NO_EXE));
    };
    let home = &core.summarizer.home;
    Arc::new(Claude { exe, dir: claude_home(home), work: codex::work_dir(home), home: home.clone() })
}

pub struct Claude {
    exe: PathBuf,
    /// MemBaton's Claude folder, `CLAUDE_CONFIG_DIR` of every call.
    dir: PathBuf,
    work: PathBuf,
    /// MemBaton's home, for the log.
    home: PathBuf,
}

impl Backend for Claude {
    fn call(&self, req: &Request) -> Reply {
        let unreached = |f| Reply { result: Err(f), reached: false, quota: None };
        // the token is the only login; the user's own Claude folder is never used
        let Some(token) = req.keys.get(TOKEN) else { return unreached(Failure::Setup(NO_TOKEN)) };
        if !EFFORTS.contains(&req.effort) {
            return unreached(Failure::Setup(WRONG_EFFORT));
        }
        let Ok(env) = backend::child_env() else {
            return unreached(Failure::Transient("cannot build the minimal environment".into()));
        };
        if let Err(e) = std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::create_dir_all(&self.work)) {
            return unreached(Failure::Transient(format!("cannot prepare MemBaton's Claude folder ({})", e.kind())));
        }
        let mut cmd = Command::new(&self.exe);
        cmd.args(args(req))
            .env_clear()
            .envs(env)
            .env("CLAUDE_CONFIG_DIR", &self.dir)
            .env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", req.max_output.to_string())
            .current_dir(&self.work)
            .env(TOKEN, token);
        let out = match backend::run_child(&mut cmd, req.input.as_bytes().to_vec(), req.timeout, NO_EXE) {
            Ok(o) => o,
            Err(f) => return unreached(f),
        };
        let quota = req.hold_at.zip(out.as_ref().ok()).and_then(|(share, out)| quota(out, share, crate::policy::wall_ms()));
        let result = out.and_then(|out| {
            let (r, note) = classify(&out);
            if let Some(n) = note {
                crate::hooklog::append(&self.home, "-", "summarizer", &n);
            }
            r
        });
        Reply { result, reached: true, quota }
    }

}

/// The last line of the output that is a JSON object of this type; what else stands there is passed over.
fn last(out: &[u8], kind: &str) -> Option<Value> {
    out.split(|&b| b == b'\n').rev().filter_map(|l| serde_json::from_slice::<Value>(l).ok()).find(|v| v["type"] == kind)
}

/// The hold that the reading of the plan's quota in the output asks for (0084), as `codex::reserve`.
pub fn quota(out: &[u8], share: u32, now: i64) -> Option<Option<i64>> {
    let w = &last(out, "rate_limit_event")?["rate_limit_info"]["unifiedWindows"];
    backend::quota_hold(["five_hour", "seven_day"].iter().map(|k| (w[k]["utilization"].as_f64(), w[k]["resetsAt"].as_i64())), share, now)
}

/// Claude's result object. The second value is the log line of an `is_error` result: `api_error_status`, the
/// subtype and which fixed prefix matched, never the `result` text.
pub fn classify(out: &[u8]) -> (Result<Answer, Failure>, Option<String>) {
    let v = last(out, "result").unwrap_or(Value::Null);
    match v["is_error"].as_bool() {
        Some(false) => {
            let so = &v["structured_output"];
            if so.is_null() {
                return (Err(Failure::Unusable(Usage::anthropic(&v["usage"]))), None);
            }
            // spec: the input token count includes cache writes and reads (S1b: 2 input and 1,764 cache-write tokens)
            (Ok(Answer { text: so.to_string(), usage: Usage::anthropic(&v["usage"]) }), None)
        }
        Some(true) => {
            let status = v["api_error_status"].as_i64();
            let prefix = v["result"].as_str().and_then(|r| LOGIN_PREFIXES.into_iter().find(|p| r.starts_with(p)));
            let subtype = v["subtype"].as_str().filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')).unwrap_or("-");
            let shown = status.map_or_else(|| "null".to_string(), |n| n.to_string());
            let note = format!("claude result is_error: api_error_status {shown}, subtype {subtype}, prefix {}", prefix.unwrap_or("none"));
            // the structured value alone names a limit when the status is null (a synthetic compatibility case, 0018 spec 5); a
            // null status, a message substring or any other value does not
            let structured = v["api_error"].as_str() == Some(USAGE_LIMIT);
            let f = match status {
                _ if matches!(status, Some(401 | 403)) || prefix.is_some() => Failure::Setup(TOKEN_REJECTED),
                Some(429) => Failure::Limit(None),
                _ if structured => Failure::Limit(None),
                Some(400) if v["result"].as_str().is_some_and(super::api::names_limits) => Failure::Setup(REFUSED_LIMITS),
                Some(400) => Failure::InputFault,
                // the text ended at the limit, or the answer's tool call did, in each of the CLI's own attempts
                _ if v["api_error"].as_str() == Some(OUTPUT_LIMIT) || (subtype == "error_max_structured_output_retries" && v["stop_reason"] == "max_tokens") => {
                    Failure::Cut(Usage::anthropic(&v["usage"]))
                }
                _ if subtype == "error_max_structured_output_retries" => Failure::Unusable(Usage::anthropic(&v["usage"])),
                // a plan usage limit that comes with api_error_status null stays here
                _ => Failure::Transient(format!("Claude reported an error (api_error_status {shown}, subtype {subtype})")),
            };
            (Err(f), Some(note))
        }
        _ => (Err(Failure::Transient("Claude's output has no result line".into())), None),
    }
}
