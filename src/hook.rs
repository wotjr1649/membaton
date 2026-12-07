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
}
