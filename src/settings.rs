//! Settings (spec section 10): `settings.json` in the MemBaton home, nested by dotted key,
//! with environment variable overrides for the keys that allow them.

use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_DURATION_HOURS: u64 = 365 * 24;
/// The longest minutes setting: the same 365 days as a duration, so no minutes-to-milliseconds product can overflow.
const MAX_MINUTES: u32 = 365 * 24 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub retention_checkpoint: Duration,
    pub retention_decision: Duration,
    pub retention_grace: Duration,
    pub session_start_max_tokens: u32,
    pub session_start_decisions: u32,
    pub session_start_other_worktrees: u32,
    pub prompt_delta_max_items: u32,
    pub stale_reverify_after: Duration,
    pub stale_promote_before_expiry: Duration,
    /// 0017 spec 2 (U102), file only: the standing-decision policy. Nothing reads these before P4 except the ordinary-decision
    /// reads of P2 (grace and the handoff window). A wrong value behaves as its default and sets `standing_policy_invalid`.
    pub stale_standing_review_after: Duration,
    pub stale_handoff_before_expiry: Duration,
    pub retention_standing_grace: Duration,
    pub retention_backup: Duration,
    /// 0020 spec 8, file only: an open task nobody touched is closed by the tick when its head has had no successor for this long.
    pub retention_task_idle: Duration,
    /// Live standing decisions per project (at least 1; never unlimited) and per session (`Off` by default).
    pub standing_per_project: u32,
    pub standing_per_session: Cap,
    /// New standing entries (added and restored) per project within `standing_window` (at most 30 days).
    pub standing_per_project_window: u32,
    pub standing_window: Duration,
    /// The longest user input, in characters, that may promote.
    pub standing_quote_text_max: u32,
    /// Distinct interactive sessions (at least 2) at least `standing_repeat_gap` apart that promote by repetition.
    pub standing_repeat_sessions: u32,
    pub standing_repeat_gap: Duration,
    /// True when any admission key above, a parent object of one or the whole file is wrong. Every standing admission
    /// must refuse while it holds: a fallback default or an unlimited cap never admits.
    pub standing_policy_invalid: bool,
    pub decisions_per_project: Cap,
    pub checkpoints_per_worktree: Cap,
    /// 0018 spec 2: the capacity warnings of doctor (`limits.warn_*`); a warning never writes or deletes.
    pub warn_checkpoints_per_worktree: u32,
    pub warn_decisions_per_project: u32,
    pub warn_database_mib: u32,
    /// Optional here: the per-user default is computed in M2.
    pub daemon_port: Option<u16>,
    pub git_path: Option<String>,
    pub metrics_enabled: bool,
    /// The `summarizer.*` keys (section 16), which the daemon re-reads without a restart.
    pub summarizer: SummarizerSettings,
}

/// A count limit that can be off (0018 spec 2). `Invalid` is the state of a wrong value in the file: never unlimited and
/// never the default, so each caller fails safe (no automatic call, no count eviction, no increase).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cap {
    Off,
    Limit(u32),
    Invalid,
}

impl Cap {
    /// Whether one more may be added to `used`: always when off, below the number when limited, never when invalid
    /// (and never under `Limit(0)`, the pause of `summarizer.daily_calls`).
    pub fn allows(self, used: i64) -> bool {
        match self {
            Cap::Off => true,
            Cap::Limit(n) => used < i64::from(n),
            Cap::Invalid => false,
        }
    }
}

// The defaults of the three caps (0018 spec 2): all unlimited. The daily calls are guarded by the hourly and circuit gates and
// the open-turn share (P4), the storage limits by the bounded reads and the branch-protecting eviction (P5). An explicit number
// in the file, the old default written out included, stays a limit.
pub const DEFAULT_DAILY_CALLS: Cap = Cap::Off;
pub const DEFAULT_DECISIONS_PER_PROJECT: Cap = Cap::Off;
pub const DEFAULT_CHECKPOINTS_PER_WORKTREE: Cap = Cap::Off;

/// The four summarizer backends.
pub const BACKENDS: [&str; 4] = ["codex", "claude", "anthropic", "openai"];

/// A backend's vendor: `codex` and `openai` are OpenAI's, `claude` and `anthropic` Anthropic's.
pub fn vendor(backend: &str) -> &'static str {
    if matches!(backend, "codex" | "openai") { "OpenAI" } else { "Anthropic" }
}

// The reasons of the list error (a fixed set of texts: no value from the file is shown).
pub const LIST_FILE: &str = "settings.json cannot be read as a JSON object";
pub const LIST_PARENT: &str = "`summarizer` is not an object of settings";
pub const LIST_NOT_NAMES: &str = "`summarizer.backends` is not a list of backend names";
pub const LIST_UNKNOWN: &str = "`summarizer.backends` names an unknown backend";
pub const LIST_TWICE: &str = "`summarizer.backends` names a backend twice";
pub const LIST_VENDORS: &str = "`summarizer.backends` names backends of both vendors; set `summarizer.cross_vendor` to true to allow that";

/// The `summarizer.*` keys of sections 10 and 16 (0002 section 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummarizerSettings {
    /// `summarizer.backends` in order, or the list error's reason: unlike other keys the list does not fall back to
    /// its default `[]`.
    pub backends: Result<Vec<String>, &'static str>,
    pub cross_vendor: bool,
    /// `summarizer.<backend>.model` in `BACKENDS` order; None: that backend's default (`model()`).
    pub models: [Option<String>; 4],
    /// `summarizer.codex.effort`, paired with the Codex model. Empty: a wrong value, which the Codex setup check refuses.
    pub codex_effort: String,
    /// `summarizer.anthropic.effort` and `summarizer.openai.effort`: `low` or `none`.
    pub anthropic_effort: String,
    pub openai_effort: String,
    pub idle_minutes: u32,
    /// `Limit(0)` stops all runs; `Invalid` stops them until a valid reload.
    pub daily_calls: Cap,
    pub timeout_seconds: u32,
    pub codex_path: Option<String>,
    pub claude_path: Option<String>,
    /// 0018 spec 2 (U102), file only, in the units named: reached automatic calls of one session per hour.
    pub session_calls_per_hour: u32,
    /// Consecutive reached transient failures of a backend that open its circuit, then the three cooldowns.
    pub breaker_failures: u32,
    pub breaker_first_minutes: u32,
    pub breaker_second_minutes: u32,
    pub breaker_later_minutes: u32,
    /// The retry delay from the eighth failure, and the wait for a usage limit that gave no reset time.
    pub stuck_retry_minutes: u32,
    pub limit_retry_minutes: u32,
    /// The open-turn size trigger, the least gap between two open-turn calls and the share of a finite daily cap after
    /// which they stop (1 to 100).
    pub open_turn_chars: u32,
    pub open_turn_interval_minutes: u32,
    pub open_turn_cap_percent: u32,
    /// `summarizer.skip_after` (0020 spec 4), file only: a pending session whose latest activity is at least this old is skipped without a call.
    pub skip_after: Duration,
}

impl Default for SummarizerSettings {
    fn default() -> Self {
        SummarizerSettings {
            backends: Ok(vec![]),
            cross_vendor: false,
            models: Default::default(),
            codex_effort: "low".into(),
            anthropic_effort: "low".into(),
            openai_effort: "low".into(),
            idle_minutes: 5,
            daily_calls: DEFAULT_DAILY_CALLS,
            timeout_seconds: 120,
            codex_path: None,
            claude_path: None,
            session_calls_per_hour: 20,
            breaker_failures: 3,
            breaker_first_minutes: 5,
            breaker_second_minutes: 15,
            breaker_later_minutes: 60,
            stuck_retry_minutes: 360,
            limit_retry_minutes: 60,
            open_turn_chars: 10_000,
            open_turn_interval_minutes: 10,
            open_turn_cap_percent: 80,
            skip_after: Duration::from_secs(30 * 24 * 3600),
        }
    }
}

impl SummarizerSettings {
    /// `summarizer.<backend>.model`, else the backend's default.
    pub fn model(&self, backend: &str) -> &str {
        match (BACKENDS.iter().position(|b| *b == backend).and_then(|i| self.models[i].as_deref()), backend) {
            (Some(m), _) => m,
            (None, "codex" | "openai") => "gpt-6-luna",
            (None, "claude") => "haiku",
            (None, "anthropic") => "claude-haiku-5-5",
            (None, _) => "",
        }
    }

    /// The API backends' and codex's `summarizer.<backend>.effort`; claude always runs at `low` (its CLI offers nothing less).
    pub fn effort(&self, backend: &str) -> &str {
        match backend {
            "codex" => &self.codex_effort,
            "anthropic" => &self.anthropic_effort,
            "openai" => &self.openai_effort,
            _ => "low",
        }
    }

    /// A wrong value of the Codex pair, or a parent that is no object, is neither its default nor guessed: the pair becomes empty,
    /// which the Codex setup check refuses before any call (U163).
    fn hide_codex_pair(&mut self, key: &str) {
        if matches!(key, "summarizer" | "summarizer.codex" | "summarizer.codex.model") {
            self.models[0] = Some(String::new());
        }
        if matches!(key, "summarizer" | "summarizer.codex" | "summarizer.codex.effort") {
            self.codex_effort.clear();
        }
    }

    /// The valid list; empty while the list error holds.
    pub fn list(&self) -> &[String] {
        self.backends.as_deref().unwrap_or_default()
    }
}

/// An array of distinct backend names (the vendor rule needs `summarizer.cross_vendor` and is applied by `load`).
fn backend_list(v: &Value) -> Result<Vec<String>, &'static str> {
    let names: Vec<String> = v.as_array().and_then(|a| a.iter().map(|x| x.as_str().map(String::from)).collect()).ok_or(LIST_NOT_NAMES)?;
    if names.iter().any(|n| !BACKENDS.contains(&n.as_str())) {
        return Err(LIST_UNKNOWN);
    }
    if names.iter().enumerate().any(|(i, n)| names[..i].contains(n)) {
        return Err(LIST_TWICE);
    }
    Ok(names)
}

const fn days(d: u64) -> Duration {
    Duration::from_secs(d * 86_400)
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            retention_checkpoint: days(30),
            retention_decision: days(90),
            retention_grace: days(7),
            session_start_max_tokens: 1200,
            session_start_decisions: 15,
            session_start_other_worktrees: 3,
            prompt_delta_max_items: 3,
            stale_reverify_after: days(60),
            stale_promote_before_expiry: days(14),
            stale_standing_review_after: days(180),
            stale_handoff_before_expiry: days(7),
            retention_standing_grace: days(90),
            retention_backup: days(30),
            retention_task_idle: days(7),
            standing_per_project: 30,
            standing_per_session: Cap::Off,
            standing_per_project_window: 30,
            standing_window: days(1),
            standing_quote_text_max: 2000,
            standing_repeat_sessions: 2,
            standing_repeat_gap: days(1),
            standing_policy_invalid: false,
            decisions_per_project: DEFAULT_DECISIONS_PER_PROJECT,
            checkpoints_per_worktree: DEFAULT_CHECKPOINTS_PER_WORKTREE,
            warn_checkpoints_per_worktree: 10_000,
            warn_decisions_per_project: 1000,
            warn_database_mib: 512,
            daemon_port: None,
            git_path: None,
            metrics_enabled: true,
            summarizer: SummarizerSettings::default(),
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Duration,
    /// A duration of at most `hours`.
    DurationUpTo { hours: u64 },
    Count { min: u32 },
    /// A count of at least `min`, or the exact string `"off"` (0018 spec 2): becomes a `Cap`.
    Cap { min: u32 },
    Port,
    Bool,
    Str,
    /// An integer from min to max.
    Between { min: u32, max: u32 },
    OneOf(&'static [&'static str]),
    /// A path naming an `.exe` (section 16: an npm `.cmd` shim would need `cmd.exe`).
    Exe,
    /// `summarizer.backends`.
    Backends,
}

/// (dotted key, kind, environment variable allowed)
const KEYS: &[(&str, Kind, bool)] = &[
    ("retention.checkpoint", Kind::Duration, false),
    ("retention.decision", Kind::Duration, false),
    ("retention.grace", Kind::Duration, false),
    ("retention.standing_grace", Kind::Duration, false),
    ("retention.backup", Kind::Duration, false),
    ("retention.task_idle", Kind::Duration, false),
    ("inject.session_start.max_tokens", Kind::Count { min: 1 }, true),
    ("inject.session_start.decisions", Kind::Count { min: 0 }, true),
    ("inject.session_start.other_worktrees", Kind::Count { min: 0 }, true),
    ("inject.prompt_delta.max_items", Kind::Count { min: 0 }, true), // 0 turns the delta off
    ("inject.stale.reverify_after", Kind::Duration, true),
    ("inject.stale.promote_before_expiry", Kind::Duration, true),
    ("inject.stale.standing_review_after", Kind::Duration, false),
    ("inject.stale.handoff_before_expiry", Kind::Duration, false),
    ("limits.decisions_per_project", Kind::Cap { min: 1 }, false),
    ("limits.checkpoints_per_worktree", Kind::Cap { min: 1 }, false),
    ("limits.standing_per_project", Kind::Count { min: 1 }, false),
    ("limits.standing_per_session", Kind::Cap { min: 1 }, false),
    ("limits.standing_per_project_window", Kind::Count { min: 1 }, false),
    ("limits.standing_window", Kind::DurationUpTo { hours: STANDING_WINDOW_MAX_HOURS }, false),
    ("limits.standing_quote_text_max", Kind::Count { min: 1 }, false),
    ("limits.standing_repeat_sessions", Kind::Count { min: 2 }, false),
    ("limits.standing_repeat_gap", Kind::Duration, false),
    ("limits.warn_checkpoints_per_worktree", Kind::Count { min: 1 }, false),
    ("limits.warn_decisions_per_project", Kind::Count { min: 1 }, false),
    ("limits.warn_database_mib", Kind::Count { min: 1 }, false),
    ("daemon.port", Kind::Port, false),
    ("git.path", Kind::Str, false),
    ("metrics.enabled", Kind::Bool, true),
    ("summarizer.backends", Kind::Backends, false),
    ("summarizer.cross_vendor", Kind::Bool, false),
    ("summarizer.codex.model", Kind::Str, false),
    ("summarizer.codex.effort", Kind::Str, false),
    ("summarizer.claude.model", Kind::Str, false),
    ("summarizer.anthropic.model", Kind::Str, false),
    ("summarizer.openai.model", Kind::Str, false),
    ("summarizer.anthropic.effort", Kind::OneOf(&["low", "none"]), false),
    ("summarizer.openai.effort", Kind::OneOf(&["low", "none"]), false),
    ("summarizer.idle_minutes", Kind::Between { min: 1, max: 1440 }, false),
    ("summarizer.daily_calls", Kind::Cap { min: 0 }, false),
    ("summarizer.timeout_seconds", Kind::Between { min: 10, max: 600 }, false),
    ("summarizer.session_calls_per_hour", Kind::Count { min: 1 }, false),
    ("summarizer.breaker_failures", Kind::Count { min: 1 }, false),
    ("summarizer.breaker_first_minutes", Kind::Between { min: 1, max: MAX_MINUTES }, false),
    ("summarizer.breaker_second_minutes", Kind::Between { min: 1, max: MAX_MINUTES }, false),
    ("summarizer.breaker_later_minutes", Kind::Between { min: 1, max: MAX_MINUTES }, false),
    ("summarizer.stuck_retry_minutes", Kind::Between { min: 1, max: MAX_MINUTES }, false),
    ("summarizer.limit_retry_minutes", Kind::Between { min: 1, max: MAX_MINUTES }, false),
    ("summarizer.open_turn_chars", Kind::Count { min: 1 }, false),
    ("summarizer.open_turn_interval_minutes", Kind::Between { min: 1, max: MAX_MINUTES }, false),
    ("summarizer.open_turn_cap_percent", Kind::Between { min: 1, max: 100 }, false),
    ("summarizer.skip_after", Kind::Duration, false),
    ("summarizer.codex_path", Kind::Exe, false),
    ("summarizer.claude_path", Kind::Exe, false),
];

/// The longest `limits.standing_window`: the 30-day lifetime of the standing events it counts.
const STANDING_WINDOW_MAX_HOURS: u64 = 30 * 24;

/// The keys whose error or hidden state makes the standing policy invalid (`Settings::standing_policy_invalid`).
const STANDING_POLICY: [&str; 7] = [
    "limits.standing_per_project",
    "limits.standing_per_session",
    "limits.standing_per_project_window",
    "limits.standing_window",
    "limits.standing_quote_text_max",
    "limits.standing_repeat_sessions",
    "limits.standing_repeat_gap",
];

/// Every key settings.md's table names, dotted.
pub fn keys() -> impl Iterator<Item = &'static str> {
    KEYS.iter().map(|k| k.0)
}

fn spec(key: &str) -> Option<(Kind, bool)> {
    KEYS.iter().find(|k| k.0 == key).map(|k| (k.1, k.2))
}

/// `MEMBATON_` plus the key in uppercase with `.` replaced by `__`.
pub fn env_name(key: &str) -> String {
    format!("MEMBATON_{}", key.to_uppercase().replace('.', "__"))
}

/// `^[1-9][0-9]{0,3}(h|d)$`, from 1 hour to 365 days.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let unit = s.chars().last()?;
    let num = &s[..s.len() - unit.len_utf8()];
    let b = num.as_bytes();
    if b.is_empty() || b.len() > 4 || b[0] == b'0' || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let n: u64 = num.parse().ok()?;
    let hours = match unit {
        'h' => n,
        'd' => n * 24,
        _ => return None,
    };
    (hours <= MAX_DURATION_HOURS).then(|| Duration::from_secs(hours * 3600))
}

/// A validated value, kept as JSON so a file value and an environment value share one path.
fn check(kind: Kind, v: &Value) -> Result<(), String> {
    match (kind, v) {
        (Kind::Duration, Value::String(s)) if parse_duration(s).is_some() => Ok(()),
        (Kind::DurationUpTo { hours }, Value::String(s)) if parse_duration(s).is_some_and(|d| d <= Duration::from_secs(hours * 3600)) => Ok(()),
        (Kind::DurationUpTo { hours }, _) => Err(format!("expected a duration such as \"24h\" or \"2d\" (1h to {hours}h)")),
        (Kind::Duration, _) => Err("expected a duration such as \"30d\" or \"12h\" (1h to 365d)".into()),
        (Kind::Count { min }, Value::Number(n)) if n.as_u64().is_some_and(|x| x >= min as u64 && x <= u32::MAX as u64) => Ok(()),
        (Kind::Count { min }, _) => Err(format!("expected an integer of at least {min}")),
        (Kind::Cap { .. }, Value::String(s)) if s == "off" => Ok(()),
        (Kind::Cap { min }, Value::Number(n)) if n.as_u64().is_some_and(|x| x >= min as u64 && x <= u32::MAX as u64) => Ok(()),
        (Kind::Cap { min }, _) => Err(format!("expected an integer of at least {min} or \"off\"")),
        (Kind::Port, Value::Number(n)) if n.as_u64().is_some_and(|x| (1..=65535).contains(&x)) => Ok(()),
        (Kind::Port, _) => Err("expected a port from 1 to 65535".into()),
        (Kind::Bool, Value::Bool(_)) => Ok(()),
        (Kind::Bool, _) => Err("expected true or false".into()),
        (Kind::Str, Value::String(s)) if !s.is_empty() => Ok(()),
        (Kind::Str, _) => Err("expected a non-empty string".into()),
        (Kind::Between { min, max }, Value::Number(n)) if n.as_u64().is_some_and(|x| x >= min as u64 && x <= max as u64) => Ok(()),
        (Kind::Between { min, max }, _) => Err(format!("expected an integer from {min} to {max}")),
        (Kind::OneOf(set), Value::String(s)) if set.contains(&s.as_str()) => Ok(()),
        (Kind::OneOf(set), _) => Err(format!("expected one of {}", set.join(", "))),
        (Kind::Exe, Value::String(s)) if s.len() > 4 && s.to_ascii_lowercase().ends_with(".exe") => Ok(()),
        (Kind::Exe, _) => Err("expected the path of an .exe".into()),
        (Kind::Backends, v) => backend_list(v).map(|_| ()).map_err(String::from),
    }
}

/// Text from the environment or the CLI to a JSON value of the key's kind.
fn from_text(kind: Kind, s: &str) -> Value {
    match kind {
        Kind::Duration | Kind::DurationUpTo { .. } | Kind::Str | Kind::OneOf(_) | Kind::Exe => Value::String(s.to_string()),
        Kind::Cap { .. } if s == "off" => Value::String(s.to_string()),
        Kind::Count { .. } | Kind::Cap { .. } | Kind::Port | Kind::Between { .. } => s.parse::<u64>().map_or(Value::Null, Value::from),
        Kind::Backends => serde_json::from_str(s).unwrap_or(Value::Null),
        Kind::Bool => match s.to_ascii_lowercase().as_str() {
            "true" | "1" => Value::Bool(true),
            "false" | "0" => Value::Bool(false),
            _ => Value::Null,
        },
    }
}

impl Settings {
    /// `warn_database_mib` in bytes, widened before the multiplication.
    pub fn warn_database_bytes(&self) -> u64 {
        u64::from(self.warn_database_mib) * 1024 * 1024
    }

    fn set_cap(&mut self, key: &str, cap: Cap) {
        match key {
            "limits.decisions_per_project" => self.decisions_per_project = cap,
            "limits.checkpoints_per_worktree" => self.checkpoints_per_worktree = cap,
            "summarizer.daily_calls" => self.summarizer.daily_calls = cap,
            "limits.standing_per_session" => self.standing_per_session = cap,
            _ => {}
        }
    }

    /// `v` has passed `check`.
    fn apply(&mut self, key: &str, v: &Value) {
        let dur = || parse_duration(v.as_str().unwrap_or("")).unwrap_or_default();
        let num = || v.as_u64().unwrap_or(0) as u32;
        let cap = || v.as_u64().map_or(Cap::Off, |n| Cap::Limit(n as u32));
        match key {
            "retention.checkpoint" => self.retention_checkpoint = dur(),
            "retention.decision" => self.retention_decision = dur(),
            "retention.grace" => self.retention_grace = dur(),
            "inject.session_start.max_tokens" => self.session_start_max_tokens = num(),
            "inject.session_start.decisions" => self.session_start_decisions = num(),
            "inject.session_start.other_worktrees" => self.session_start_other_worktrees = num(),
            "inject.prompt_delta.max_items" => self.prompt_delta_max_items = num(),
            "inject.stale.reverify_after" => self.stale_reverify_after = dur(),
            "inject.stale.promote_before_expiry" => self.stale_promote_before_expiry = dur(),
            "inject.stale.standing_review_after" => self.stale_standing_review_after = dur(),
            "inject.stale.handoff_before_expiry" => self.stale_handoff_before_expiry = dur(),
            "retention.standing_grace" => self.retention_standing_grace = dur(),
            "retention.backup" => self.retention_backup = dur(),
            "retention.task_idle" => self.retention_task_idle = dur(),
            "limits.standing_per_project" => self.standing_per_project = num(),
            "limits.standing_per_session" => self.standing_per_session = cap(),
            "limits.standing_per_project_window" => self.standing_per_project_window = num(),
            "limits.standing_window" => self.standing_window = dur(),
            "limits.standing_quote_text_max" => self.standing_quote_text_max = num(),
            "limits.standing_repeat_sessions" => self.standing_repeat_sessions = num(),
            "limits.standing_repeat_gap" => self.standing_repeat_gap = dur(),
            "limits.decisions_per_project" => self.decisions_per_project = cap(),
            "limits.checkpoints_per_worktree" => self.checkpoints_per_worktree = cap(),
            "limits.warn_checkpoints_per_worktree" => self.warn_checkpoints_per_worktree = num(),
            "limits.warn_decisions_per_project" => self.warn_decisions_per_project = num(),
            "limits.warn_database_mib" => self.warn_database_mib = num(),
            "daemon.port" => self.daemon_port = Some(num() as u16),
            "git.path" => self.git_path = v.as_str().map(String::from),
            "metrics.enabled" => self.metrics_enabled = v.as_bool().unwrap_or(true),
            "summarizer.backends" => self.summarizer.backends = backend_list(v),
            "summarizer.cross_vendor" => self.summarizer.cross_vendor = v.as_bool().unwrap_or(false),
            "summarizer.codex.model" => self.summarizer.models[0] = v.as_str().map(String::from),
            "summarizer.codex.effort" => self.summarizer.codex_effort = v.as_str().unwrap_or("low").into(),
            "summarizer.claude.model" => self.summarizer.models[1] = v.as_str().map(String::from),
            "summarizer.anthropic.model" => self.summarizer.models[2] = v.as_str().map(String::from),
            "summarizer.openai.model" => self.summarizer.models[3] = v.as_str().map(String::from),
            "summarizer.anthropic.effort" => self.summarizer.anthropic_effort = v.as_str().unwrap_or("low").into(),
            "summarizer.openai.effort" => self.summarizer.openai_effort = v.as_str().unwrap_or("low").into(),
            "summarizer.idle_minutes" => self.summarizer.idle_minutes = num(),
            "summarizer.daily_calls" => self.summarizer.daily_calls = cap(),
            "summarizer.timeout_seconds" => self.summarizer.timeout_seconds = num(),
            "summarizer.session_calls_per_hour" => self.summarizer.session_calls_per_hour = num(),
            "summarizer.breaker_failures" => self.summarizer.breaker_failures = num(),
            "summarizer.breaker_first_minutes" => self.summarizer.breaker_first_minutes = num(),
            "summarizer.breaker_second_minutes" => self.summarizer.breaker_second_minutes = num(),
            "summarizer.breaker_later_minutes" => self.summarizer.breaker_later_minutes = num(),
            "summarizer.stuck_retry_minutes" => self.summarizer.stuck_retry_minutes = num(),
            "summarizer.limit_retry_minutes" => self.summarizer.limit_retry_minutes = num(),
            "summarizer.open_turn_chars" => self.summarizer.open_turn_chars = num(),
            "summarizer.open_turn_interval_minutes" => self.summarizer.open_turn_interval_minutes = num(),
            "summarizer.open_turn_cap_percent" => self.summarizer.open_turn_cap_percent = num(),
            "summarizer.skip_after" => self.summarizer.skip_after = dur(),
            "summarizer.codex_path" => self.summarizer.codex_path = v.as_str().map(String::from),
            "summarizer.claude_path" => self.summarizer.claude_path = v.as_str().map(String::from),
            _ => {}
        }
    }
}

#[derive(Debug)]
pub struct Loaded {
    pub settings: Settings,
    /// A broken file or a wrong value (file or environment). The key behaves as its default.
    pub errors: Vec<String>,
    /// Unknown keys: reported, but they do not stop prune.
    pub warnings: Vec<String>,
}

impl Loaded {
    /// Prune stops while there is any error, so a default shorter than the user's value
    /// cannot delete memory.
    pub fn prune_allowed(&self) -> bool {
        self.errors.is_empty()
    }
}

pub fn settings_path(home: &Path) -> PathBuf {
    home.join("settings.json")
}

/// A JSON document that keeps object members in file order (serde_json's map sorts them, which loses which of a nested and a
/// dotted spelling comes last). A repeated name in one object keeps only its last member, at its last position (0017 U114).
enum Node {
    Leaf(Value),
    Arr(Vec<Node>),
    Obj(Vec<(String, Node)>),
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Node, E> {
        Ok(Node::Leaf(v.into()))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Node, E> {
        Ok(Node::Leaf(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Node, E> {
        Ok(Node::Leaf(v.into()))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Node, E> {
        Ok(Node::Leaf(v.into()))
    }
    fn visit_str<E>(self, v: &str) -> Result<Node, E> {
        Ok(Node::Leaf(v.into()))
    }
    fn visit_unit<E>(self) -> Result<Node, E> {
        Ok(Node::Leaf(Value::Null))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Node, A::Error> {
        let mut items = Vec::new();
        while let Some(n) = a.next_element()? {
            items.push(n);
        }
        Ok(Node::Arr(items))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Node, A::Error> {
        let mut all: Vec<(String, Node)> = Vec::new();
        while let Some(e) = a.next_entry()? {
            all.push(e);
        }
        let mut seen = HashSet::new();
        let mut kept: Vec<_> = all.into_iter().rev().filter(|(k, _)| seen.insert(k.clone())).collect();
        kept.reverse();
        Ok(Node::Obj(kept))
    }
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Node, D::Error> {
        d.deserialize_any(NodeVisitor)
    }
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Node::Leaf(v) => v.serialize(s),
            Node::Arr(a) => a.serialize(s),
            Node::Obj(m) => {
                let mut o = s.serialize_map(Some(m.len()))?;
                for (k, v) in m {
                    o.serialize_entry(k, v)?;
                }
                o.end()
            }
        }
    }
}

impl Node {
    fn value(&self) -> Value {
        match self {
            Node::Leaf(v) => v.clone(),
            Node::Arr(a) => Value::Array(a.iter().map(Node::value).collect()),
            Node::Obj(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), v.value())).collect()),
        }
    }
}

/// `settings.json` text (a leading BOM allowed) in file order.
fn parse(text: &str) -> Result<Node, serde_json::Error> {
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text))
}

/// The dotted key of member `k` under `prefix`; a top-level member, and one of a group with an empty name, has no prefix.
/// `flatten` and `last_at` both use this, so they never disagree on where a key is.
fn join(prefix: &str, k: &str) -> String {
    if prefix.is_empty() { k.to_string() } else { format!("{prefix}.{k}") }
}

/// Flattens nested objects into dotted keys in file order; a known key is a leaf even if its value is an object.
fn flatten(prefix: &str, n: &Node, out: &mut Vec<(String, Value)>) {
    match n {
        Node::Obj(m) if spec(prefix).is_none() => {
            for (k, n) in m {
                flatten(&join(prefix, k), n, out);
            }
        }
        _ => out.push((prefix.to_string(), n.value())),
    }
}

/// A key that names a group of known keys, not one of them.
fn is_group(key: &str) -> bool {
    spec(key).is_none() && KEYS.iter().any(|k| k.0.starts_with(&format!("{key}.")))
}

/// Loads `<home>/settings.json`, then applies the environment (`env` returns a variable's value).
/// A missing file is not an error.
pub fn load(home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Loaded {
    let mut l = Loaded { settings: Settings::default(), errors: vec![], warnings: vec![] };
    match std::fs::read_to_string(settings_path(home)) {
        Ok(text) => match parse(&text) {
            Ok(root @ Node::Obj(_)) => {
                let mut leaves = Vec::new();
                flatten("", &root, &mut leaves);
                // the last occurrence of a key, nested or dotted, is the only one that counts; a null there is the default
                let mut seen = HashSet::new();
                leaves = leaves.into_iter().rev().filter(|(k, _)| seen.insert(k.clone())).collect();
                leaves.reverse();
                // a malformed group first, so an explicit child keeps its value wherever the group stands in the file; then by key,
                // so the diagnostics keep their order (what is left no longer depends on the order)
                leaves.sort_by_cached_key(|(k, _)| (!is_group(k), k.clone()));
                for (key, v) in leaves {
                    if key == "$schema" {
                        continue;
                    }
                    match spec(&key) {
                        Some(_) if v.is_null() => {} // a null value is the key's default (settings.md)
                        Some((kind, _)) => match check(kind, &v) {
                            Ok(()) => l.settings.apply(&key, &v),
                            // the list does not behave as its default: the list error holds (reported below)
                            Err(_) if matches!(kind, Kind::Backends) => l.settings.summarizer.backends = backend_list(&v),
                            // a wrong cap is neither its default nor unlimited: callers fail safe on `Cap::Invalid`
                            Err(e) => {
                                if matches!(kind, Kind::Cap { .. }) {
                                    l.settings.set_cap(&key, Cap::Invalid);
                                }
                                l.settings.summarizer.hide_codex_pair(&key);
                                l.errors.push(format!("{key}: {e}"))
                            }
                        },
                        None if is_group(&key) => {
                            // a parent that is not an object hides its caps: they are unknown, so none of them is unlimited
                            for (k, kind, _) in KEYS {
                                if matches!(kind, Kind::Cap { .. }) && k.starts_with(&format!("{key}.")) {
                                    l.settings.set_cap(k, Cap::Invalid);
                                }
                            }
                            l.settings.summarizer.hide_codex_pair(&key);
                            // and a `summarizer` that is no object hides the list: an explicit opt-out must not be guessed from it
                            if key == "summarizer" {
                                l.settings.summarizer.backends = Err(LIST_PARENT);
                            }
                            l.errors.push(format!("{key}: expected an object of settings"))
                        }
                        None => l.warnings.push(format!("unknown key {key}")),
                    }
                }
            }
            Ok(_) => l.errors.push("settings.json: the top level must be an object".into()),
            Err(e) => l.errors.push(format!("settings.json: invalid JSON ({e})")),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => l.errors.push(format!("settings.json: unreadable ({e})")),
    }
    if l.errors.last().is_some_and(|e| e.starts_with("settings.json: ")) {
        l.settings.summarizer.backends = Err(LIST_FILE);
        // a file that cannot be read as an object hides every cap: the user's "off" or number is unknown, so each fails safe
        for k in ["limits.decisions_per_project", "limits.checkpoints_per_worktree", "limits.standing_per_session", "summarizer.daily_calls"] {
            l.settings.set_cap(k, Cap::Invalid);
        }
    }
    for (key, kind, env_ok) in KEYS {
        if !env_ok {
            continue; // keys marked "No" are read only from the file
        }
        let name = env_name(key);
        if let Some(text) = env(&name) {
            let v = from_text(*kind, &text);
            match check(*kind, &v) {
                Ok(()) => l.settings.apply(key, &v),
                Err(e) => l.errors.push(format!("{name}: {e}")),
            }
        }
    }
    // the cooldowns never decrease; a wrong sequence is reported on the later key and all three are the defaults
    let sum = &mut l.settings.summarizer;
    let (a, b, c) = (sum.breaker_first_minutes, sum.breaker_second_minutes, sum.breaker_later_minutes);
    if a > b || b > c {
        let (key, then) = if a > b { ("breaker_second_minutes", "breaker_first_minutes") } else { ("breaker_later_minutes", "breaker_second_minutes") };
        l.errors.push(format!("summarizer.{key}: must not be less than summarizer.{then}"));
        let d = SummarizerSettings::default();
        (sum.breaker_first_minutes, sum.breaker_second_minutes, sum.breaker_later_minutes) = (d.breaker_first_minutes, d.breaker_second_minutes, d.breaker_later_minutes);
    }
    // a wrong `cross_vendor` behaves as false, so a two-vendor list is then invalid
    if let Ok(list) = &sum.backends
        && !sum.cross_vendor
        && list.iter().any(|b| vendor(b) != vendor(&list[0]))
    {
        sum.backends = Err(LIST_VENDORS);
    }
    if let Err(reason) = sum.backends
        && reason != LIST_FILE
        && reason != LIST_PARENT
    {
        l.errors.push(format!("summarizer.backends: {reason}"));
    }
    // a wrong admission key, a `limits` that is no object or a file that cannot be read: no default or unlimited cap may admit
    l.settings.standing_policy_invalid =
        l.errors.iter().any(|e| e.starts_with("settings.json: ") || e.starts_with("limits:") || STANDING_POLICY.iter().any(|k| e.starts_with(&format!("{k}:"))));
    l
}

/// `load` with the process environment.
pub fn load_from_env(home: &Path) -> Loaded {
    load(home, &|n| std::env::var(n).ok())
}

/// Used by `summarizer test` to store an executable path: validates `text` for `key`, merges it into the file (only the changed
/// keys are stored) and replaces the file atomically (temporary file, then rename), all under `settings.json.lock` (0014 spec 8).
/// A broken existing file is never overwritten.
pub fn set(home: &Path, key: &str, text: &str) -> Result<(), String> {
    let (kind, _) = spec(key).ok_or_else(|| format!("unknown key {key}"))?;
    let v = from_text(kind, text);
    check(kind, &v).map_err(|e| format!("{key}: {e}"))?;
    std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let _lock = lock(home)?;
    let path = settings_path(home);
    let mut root = match std::fs::read_to_string(&path) {
        Ok(t) => match parse(&t) {
            Ok(Node::Obj(m)) => m,
            _ => return Err("settings.json is broken; fix or remove it first".into()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("settings.json: {e}")),
    };
    store(&mut root, key, Node::Leaf(v))?;
    let body = serde_json::to_string_pretty(&Node::Obj(root)).map_err(|e| e.to_string())?;
    let tmp = home.join(format!("settings.json.{}.tmp", std::process::id()));
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path) // replaces an existing file on Windows
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/// The position (member indexes from the root) of the last occurrence of `key`, nested or dotted: the one `load` honors.
fn last_at(m: &[(String, Node)], prefix: &str, key: &str, path: &mut Vec<usize>, best: &mut Option<Vec<usize>>) {
    for (i, (k, n)) in m.iter().enumerate() {
        let full = join(prefix, k);
        path.push(i);
        if full == key {
            *best = Some(path.clone());
        } else if let Node::Obj(c) = n
            && (full.is_empty() || key.starts_with(&format!("{full}.")))
        {
            last_at(c, &full, key, path, best);
        }
        path.pop();
    }
}

/// Replaces the effective occurrence of `key` in place, so an unrelated member keeps its place; a key with none is added under
/// its nested groups at the end. A group that is no object is never replaced: that would turn a hidden `summarizer` or `limits`
/// into a valid empty one (an opt-out, a default cap), so the write is refused and the file stays.
fn store(root: &mut Vec<(String, Node)>, key: &str, v: Node) -> Result<(), String> {
    let (mut path, mut best) = (Vec::new(), None);
    last_at(root, "", key, &mut path, &mut best);
    if let Some(p) = best {
        let mut node = &mut root[p[0]].1;
        for &i in &p[1..] {
            node = match node {
                Node::Obj(m) => &mut m[i].1,
                _ => unreachable!("last_at only descends into objects"),
            };
        }
        *node = v;
        return Ok(());
    }
    let parts: Vec<&str> = key.split('.').collect();
    let mut m = root;
    for (n, part) in parts[..parts.len() - 1].iter().enumerate() {
        let i = m.iter().position(|(k, _)| k == part).unwrap_or_else(|| {
            m.push((part.to_string(), Node::Obj(Vec::new())));
            m.len() - 1
        });
        let Node::Obj(c) = &mut m[i].1 else {
            return Err(format!("`{}` in settings.json is not an object of settings; fix it first", parts[..=n].join(".")));
        };
        m = c;
    }
    m.push((parts[parts.len() - 1].to_string(), v));
    Ok(())
}

/// The exclusive lock on `settings.json.lock` (kept, never deleted), retried every 50 ms up to 5 seconds; released when dropped.
fn lock(home: &Path) -> Result<std::fs::File, String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(f) = crate::daemon::hold(&home.join("settings.json.lock")).map_err(|e| format!("settings.json.lock: {e}"))? {
            return Ok(f);
        }
        if std::time::Instant::now() >= deadline {
            return Err("settings.json is being changed by another MemBaton command; try again".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
