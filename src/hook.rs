//! The `/hook/*` request and response types (spec section 3), shared by the daemon and the hook CLI.

use serde::{Deserialize, Serialize};

/// The hook process reads at most this much standard input (1 MB) and the daemon answers 413 for any other body over it.
pub const MAX_BODY: usize = 1024 * 1024;

/// The daemon's body limit for `/hook/<event>`: the standard-input limit plus the room for what the request adds to it (its own
/// field names, the digest, the control and the environment's project path, each bounded), so every accepted input reaches the daemon whole.
pub const HOOK_BODY_MAX: usize = MAX_BODY + 128 * 1024;

/// The longest environment field a hook sends (bytes).
pub const ENV_FIELD_MAX: usize = 32 * 1024;

/// Text the host gave a hook (a prompt, a final answer): carried as a plain string, but shown by no `Debug` output.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HookText(pub String);

impl std::fmt::Debug for HookText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HookText(<{} bytes withheld>)", self.0.len())
    }
}

impl From<&str> for HookText {
    fn from(s: &str) -> HookText {
        HookText(s.to_string())
    }
}

impl From<String> for HookText {
    fn from(s: String) -> HookText {
        HookText(s)
    }
}

/// The route events: `/hook/<event>`.
pub const EVENTS: [&str; 5] = ["session-start", "prompt", "stop", "ack", "answer"];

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
    /// ack only: the revision of the handoff document the answer served (0028 spec 4); the daemon applies it only when it equals the session's `doc_served`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<i64>,
    /// The digest of the host's own identity of a main prompt and of its closing event (`prompt_id` or `turn_id`); never the id itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rid: Option<String>,
    /// prompt and answer, main session only: the raw text of the prompt, or of the question tool's answered questions, which the daemon cuts,
    /// filters and redacts before anything is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<HookText>,
    /// stop only, main session only, Stop alone (never StopFailure or Interrupt): the host's final answer when it is a string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<HookText>,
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
    /// The revision of the handoff document this answer carried (a start or a prompt), for `/hook/ack`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<i64>,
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
