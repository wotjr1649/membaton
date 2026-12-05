//! The `claude` summarizer backend (spec section 16, U33 and U34): one `claude -p` per call in MemBaton's own
//! Claude folder `~/.membaton/state/claude-home` (`CLAUDE_CONFIG_DIR`), so the user's `~/.claude.json`, settings and
//! plugin store are not written. The login is `CLAUDE_CODE_OAUTH_TOKEN` from `.env`, else a `.credentials.json`
//! symbolic link to the user's login, which MemBaton never opens, reads or copies.

use super::backend::{self, Answer, Backend, Failure, Reply, Request};
use super::codex;
use crate::core::Core;
use crate::settings::SummarizerSettings;
use serde_json::Value;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// The setup-error causes of this backend (a fixed set of texts).
pub const NO_EXE: &str = "the Claude executable is missing";
pub const NO_LOGIN: &str = "Claude has no login for MemBaton: set CLAUDE_CODE_OAUTH_TOKEN in .env, or run `membaton summarizer test` from an elevated terminal or with Developer Mode on";
pub const LINK: &str = "the Claude login link is missing or changed";
pub const REPLACED: &str = "the Claude login link was replaced; log in to Claude Code again, then run `membaton summarizer test`";
pub const TOKEN_REJECTED: &str = "Claude rejected CLAUDE_CODE_OAUTH_TOKEN in .env; run `claude setup-token` and replace it";
pub const LINK_REJECTED: &str = "Claude rejected the linked login; log in to Claude Code again";

/// Why `summarizer test` made no link besides `codex::NO_PRIVILEGE`.
pub const NO_CRED: &str = "there is no .credentials.json in the Claude folder";

const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const CRED: &str = ".credentials.json";
/// The `result` prefixes of a rejected login; only which one matched is logged, never the text.
const LOGIN_PREFIXES: [&str; 2] = ["Failed to authenticate", "Not logged in"];

/// `~/.membaton/state/claude-home`.
pub fn claude_home(home: &Path) -> PathBuf {
    home.join("state").join("claude-home")
}

/// The user's Claude folder: `CLAUDE_CONFIG_DIR` of the terminal that runs `summarizer test`, otherwise `<profile>\.claude`.
pub fn user_dir(config_dir_var: Option<&OsStr>, profile: &Path) -> PathBuf {
    codex::user_dir(config_dir_var, profile.join(".claude"))
}

/// What `meta.summary_claude_cred` records and `/admin/summarizer/test` carries: the link target, or `none`.
pub fn cred_meta(target: Option<&Path>) -> String {
    target.map_or_else(|| "none".into(), |t| t.to_string_lossy().into_owned())
}

/// `cred_meta` read back: Some(None) for `none`, Some(target) for an absolute path, None otherwise.
pub fn parse_cred(v: &str) -> Option<Option<PathBuf>> {
    if v == "none" { Some(None) } else { Some(PathBuf::from(v)).filter(|p| p.is_absolute()).map(Some) }
}

/// The CLI side of the link login: `.credentials.json` in MemBaton's Claude folder linked to the one in `user`, made
/// as the codex `auth.json` link is (`codex::link_file`). Ok((Some(target), None)) when linked; Ok((None, cause)) when
/// the user's file is missing or links cannot be made here (there is no fallback folder).
pub fn link_login(home: &Path, user: &Path) -> Result<(Option<PathBuf>, Option<&'static str>), String> {
    link_with(home, user, &|t, l| std::os::windows::fs::symlink_file(t, l))
}

/// `link_login` with the link creation passed in (tests stand in a refused privilege).
pub fn link_with(home: &Path, user: &Path, create: &dyn Fn(&Path, &Path) -> io::Result<()>) -> Result<(Option<PathBuf>, Option<&'static str>), String> {
    let target = user.join(CRED);
    Ok(match codex::link_file(&target, &claude_home(home).join(CRED), NO_CRED, create)? {
        None => (Some(target), None),
        Some(cause) => (None, Some(cause)),
    })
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
        r#"{"mcpServers":{}}"#, "--no-session-persistence", "--output-format", "json", "--json-schema", &schema, "--system-prompt", req.instructions,
    ]
    .map(String::from)
    .to_vec()
}

/// The backend for one run: the executable and the recorded link target (`meta.summary_claude_cred`). The login is
/// checked at the call, where the keys of `.env` are known.
pub fn prepare(core: &Core, s: &SummarizerSettings) -> Arc<dyn Backend> {
    let Some(exe) = s.claude_path.as_deref().map(PathBuf::from).filter(|p| p.is_file()) else {
        return backend::unreached(Failure::Setup(NO_EXE));
    };
    let cred = match crate::db::meta_get(&core.conn(), "summary_claude_cred") {
        Ok(v) => v.as_deref().and_then(parse_cred).flatten(),
        Err(e) => return backend::unreached(Failure::Transient(format!("database error: {e}"))),
    };
    let home = &core.summarizer.home;
    Arc::new(Claude { exe, dir: claude_home(home), work: codex::work_dir(home), home: home.clone(), cred, linked: AtomicBool::new(false) })
}

pub struct Claude {
    exe: PathBuf,
    /// MemBaton's Claude folder, `CLAUDE_CONFIG_DIR` of every call.
    dir: PathBuf,
    work: PathBuf,
    /// MemBaton's home, for the log.
    home: PathBuf,
    /// The recorded link target; None for `none` or no record.
    cred: Option<PathBuf>,
    /// A call ran through the link, so `after` checks it.
    linked: AtomicBool,
}

impl Backend for Claude {
    fn call(&self, req: &Request) -> Reply {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        let unreached = |f| Reply { result: Err(f), reached: false };
        // login order: the token, else the link, else none; the user's own Claude folder is never used
        let token = req.keys.get(TOKEN);
        if token.is_none() {
            match &self.cred {
                None => return unreached(Failure::Setup(NO_LOGIN)),
                Some(t) if !codex::is_link_to(&self.dir.join(CRED), t) => return unreached(Failure::Setup(LINK)),
                Some(_) => self.linked.store(true, Ordering::Relaxed),
            }
        }
        let Ok(env) = crate::ensure::daemon_env() else {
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
            .current_dir(&self.work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if let Some(t) = token {
            cmd.env(TOKEN, t);
        }
        let Ok(mut child) = cmd.spawn() else { return unreached(Failure::Setup(NO_EXE)) };
        let result = backend::run_child(&mut child, req.input.as_bytes().to_vec(), req.timeout).and_then(|(out, _)| {
            let (r, note) = classify(&out, token.is_some());
            if let Some(n) = note {
                crate::hooklog::append(&self.home, "-", "summarizer", &n);
            }
            r
        });
        Reply { result, reached: true }
    }

    /// The link checked again after a call that used it: another kind of file there means Claude saved a separate
    /// login in MemBaton's folder, and the user's login may no longer work.
    fn after(&self) -> Option<&'static str> {
        let replaced = || std::fs::symlink_metadata(self.dir.join(CRED)).is_ok_and(|m| !m.file_type().is_symlink());
        (self.linked.load(Ordering::Relaxed) && replaced()).then_some(REPLACED)
    }
}

/// Claude's result object. The second value is the log line of an `is_error` result: `api_error_status`, the
/// subtype and which fixed prefix matched, never the `result` text.
pub fn classify(out: &[u8], token: bool) -> (Result<Answer, Failure>, Option<String>) {
    let v: Value = serde_json::from_slice(out).unwrap_or(Value::Null);
    match v["is_error"].as_bool() {
        Some(false) => {
            let so = &v["structured_output"];
            if so.is_null() {
                return (Err(Failure::Unusable), None);
            }
            let u = &v["usage"];
            // spec: the input token count includes cache writes and reads (S1b: 2 input and 1,764 cache-write tokens)
            let input = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"].iter().filter_map(|k| u[k].as_i64()).reduce(|a, b| a + b);
            (Ok(Answer { text: so.to_string(), in_tokens: input, out_tokens: u["output_tokens"].as_i64() }), None)
        }
        Some(true) => {
            let status = v["api_error_status"].as_i64();
            let prefix = v["result"].as_str().and_then(|r| LOGIN_PREFIXES.into_iter().find(|p| r.starts_with(p)));
            let subtype = v["subtype"].as_str().filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')).unwrap_or("-");
            let shown = status.map_or_else(|| "null".to_string(), |n| n.to_string());
            let note = format!("claude result is_error: api_error_status {shown}, subtype {subtype}, prefix {}", prefix.unwrap_or("none"));
            let f = match status {
                _ if matches!(status, Some(401 | 403)) || prefix.is_some() => Failure::Setup(if token { TOKEN_REJECTED } else { LINK_REJECTED }),
                Some(429) => Failure::Limit(None),
                Some(400) => Failure::InputFault,
                _ if subtype == "error_max_structured_output_retries" => Failure::Unusable,
                // a plan usage limit that comes with api_error_status null stays here
                _ => Failure::Transient(format!("Claude reported an error (api_error_status {shown}, subtype {subtype})")),
            };
            (Err(f), Some(note))
        }
        _ => (Err(Failure::Transient("Claude's output is not one JSON result object".into())), None),
    }
}
