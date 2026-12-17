//! The `/hook/*` request and response types (spec section 3), shared by the daemon and the hook CLI.

use serde::{Deserialize, Serialize};

/// The daemon answers 413 for a request body over this size (1 MB).
pub const MAX_BODY: usize = 1024 * 1024;

/// The route events: `/hook/<event>`.
pub const EVENTS: [&str; 4] = ["session-start", "prompt", "stop", "ack"];

/// What the hook process knows. Required: `host` ("claude" or "codex"), `event` (the route's),
/// `session_id`, `cwd`, and `seq` for ack; the rest is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookRequest {
    pub host: String,
    pub event: String,
    pub session_id: String,
    /// The `cwd` of the host's standard input.
    pub cwd: String,
    /// `startup`, `resume`, `clear` or `compact` (session-start).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Claude only: the hook process's `CLAUDE_PROJECT_DIR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_project_dir: Option<String>,
    /// The host process (section 4): Claude's parent, or Codex's nearest `codex` ancestor; both or neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_pid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_ctime: Option<i64>,
    /// The `transcript_path` of the host's standard input (section 16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    /// ack only: the `seq` the prompt response reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    /// ack only: the `lost` rows whose notice the hook wrote (0004 section 3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shown: Vec<String>,
    /// Codex: the nearest `codex` ancestor is the shared app-server daemon, so the session records no host
    /// process and clears a stored one (0004 section 5).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared_host: bool,
    /// The hook's marker or first-line command asks to switch this session's memory off (U120). Never prompt text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    /// prompt only: the typed task control of the prompt's first line (U122); never prompt text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctl: Option<crate::control::Control>,
    /// The host's own identity of this prompt (`prompt_id` or `turn_id`), sent with a control only; never the prompt's text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rid: Option<String>,
    /// prompt only: the prompt is a subagent's (an `agent_id` is present), never the main thread's next prompt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sub: bool,
}

/// What the hook process does with the answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookResponse {
    /// The exact text for standard output: a plain-text injection, or "" (always for Stop).
    pub output: String,
    /// prompt only: the last seq shown, for `/hook/ack`.
    pub seq: Option<i64>,
    /// A one-line cause for `hook.log`.
    pub log: Option<String>,
    /// session-start only: the summarizer notices (section 16), shown as a `systemMessage`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    /// The `lost` rows whose notice this answer carries; the hook sends them in its ack after writing its output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lost: Vec<String>,
    /// The daemon durably holds this session's exclusion. Absent from an older daemon, which is never a confirmation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub excluded: bool,
}
