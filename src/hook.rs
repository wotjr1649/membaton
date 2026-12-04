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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_hook_active: Option<bool>,
    /// Claude only: the hook process's `CLAUDE_PROJECT_DIR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_project_dir: Option<String>,
    /// Claude only: the hook's parent process (the Claude process); both or neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_pid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_ctime: Option<i64>,
    /// ack only: the `seq` the prompt response reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
}

/// What the hook process does with the answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookResponse {
    /// The exact text for standard output: a plain-text injection, the Stop block JSON, or "".
    pub output: String,
    /// prompt only: the last seq shown, for `/hook/ack`.
    pub seq: Option<i64>,
    /// A one-line cause for `hook.log`.
    pub log: Option<String>,
}
