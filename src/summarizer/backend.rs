//! Summarizer backends (spec section 16 "Backends") and the keys of `~/.membaton/.env`.
//! A backend makes one call and reports how it ended; the scheduler owns every state change. `codex` and
//! `claude` are prepared from the daemon's state before each run (`codex::prepare`, `claude::prepare`); the API
//! backends are `api::backend`.

use crate::proc;
use serde_json::Value;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// The setup-error causes of the fixed sample (section 16: a fixed set of texts, never a value from `.env`).
pub const SAMPLE_INPUT_FAULT: &str = "the backend refused the fixed sample";
pub const SAMPLE_INPUT_FAULT_ANTHROPIC: &str = "the backend refused the fixed sample; for anthropic this can be a credit or spend limit";
pub const SAMPLE_UNUSABLE: &str = "the model's answers do not fit the schema";
pub const SAMPLE_CUT: &str = "the model's answer to the fixed sample reached summarizer.max_output_tokens";

/// The text of a call that its time limit ended.
pub const TIME_LIMIT: &str = "time limit";

/// The cause when the fixed sample has an input fault too: an Anthropic spend limit the user set answers HTTP 400.
pub fn sample_refused(backend: &str) -> &'static str {
    if backend == "anthropic" { SAMPLE_INPUT_FAULT_ANTHROPIC } else { SAMPLE_INPUT_FAULT }
}

/// One call's input.
pub struct Request<'a> {
    pub instructions: &'a str,
    pub input: &'a str,
    /// The output JSON Schema (no additional properties).
    pub schema: &'a Value,
    pub model: &'a str,
    /// The user's word for the model; one that the backend does not take is its setup error.
    pub effort: &'a str,
    /// The most output tokens, reasoning included (`summarizer.max_output_tokens`); codex takes no such limit.
    pub max_output: u32,
    /// `summarizer.timeout_seconds`: at the limit the child is killed and the call fails.
    pub timeout: Duration,
    pub keys: &'a Keys,
    /// A plan backend: the percentage of its quota at which summaries hold (0084). None, an explicit test: what is used is not read.
    pub hold_at: Option<u32>,
}

/// The tokens of one call as the backend reports them; None: it does not say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// The whole input, what was read from a cache and written to it included.
    pub input: Option<i64>,
    /// The whole output, reasoning included.
    pub output: Option<i64>,
    pub reasoning: Option<i64>,
    pub cached: Option<i64>,
    pub written: Option<i64>,
}

impl Usage {
    /// Anthropic's `usage`, of the API and of the `claude` CLI: its `input_tokens` leaves out what a cache gave or took.
    pub fn anthropic(u: &Value) -> Usage {
        let (cached, written) = (u["cache_read_input_tokens"].as_i64(), u["cache_creation_input_tokens"].as_i64());
        Usage {
            input: [u["input_tokens"].as_i64(), written, cached].into_iter().flatten().reduce(|a, b| a + b),
            output: u["output_tokens"].as_i64(),
            reasoning: u["output_tokens_details"]["thinking_tokens"].as_i64(),
            cached,
            written,
        }
    }
}

/// The model's answer: its JSON text (checked against the schema by the scheduler) and token counts.
#[derive(Clone, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub usage: Usage,
}

/// Debug output never carries the text: a conflict in it quotes what the user typed.
impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Answer {{ text: {} characters, usage: {:?} }}", self.text.chars().count(), self.usage)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// HTTP 400, or a codex file-change item: this input only, unless the fixed sample fails the same way.
    InputFault,
    /// An answer arrived but cannot be used (missing, not one JSON object, not matching the schema,
    /// a refusal). Handled as an input fault; never transient, since a retry could repeat paid calls.
    Unusable(Usage),
    /// The answer ended at the output limit. A run sends its input once more with twice the limit; anywhere else it is as `Unusable`.
    Cut(Usage),
    /// Stops this backend; the cause is one of the fixed texts.
    Setup(&'static str),
    /// A plan backend's usage limit: this backend pauses until the reset time (ms) it gave, if any.
    Limit(Option<i64>),
    /// The codex backend's quota is used up to the share that is left to the user's own work (0080): nothing was sent, and it holds until this time (ms),
    /// if the windows name one.
    Reserve(Option<i64>),
    /// Time limit, process exit, an HTTP status that is neither of the above. The text is for the log and
    /// holds no key value.
    Transient(String),
    /// An item in the answer that MemBaton does not allow (0042): transient for its call, and counted, since a tool that is offered again and
    /// again must stop the backend. The text names the item's kind and nothing else of it.
    Item(String),
    /// A transient failure whose provider named a retry time (HTTP 503 or 529 with a valid `Retry-After`), as Unix
    /// ms: a lower bound for the retry, never a reason to call another backend.
    Delayed(String, i64),
}

impl Failure {
    /// The log text and the provider's retry time of a transient failure; None for any other failure.
    pub fn transient(&self) -> Option<(&str, Option<i64>)> {
        match self {
            Failure::Transient(m) | Failure::Item(m) => Some((m, None)),
            Failure::Delayed(m, t) => Some((m, Some(*t))),
            _ => None,
        }
    }
}

/// The latest deadline (Unix ms) a provider may name: the end of year 9999, so every accepted deadline can be stored and
/// printed. Anything later, and any overflow on the way, is invalid data and never a wait.
pub const MAX_DEADLINE_MS: i64 = 253_402_300_799_000;

/// `base` plus `delay` (both ms), or None on overflow or past `MAX_DEADLINE_MS`.
pub fn deadline_after(base: i64, delay: i64) -> Option<i64> {
    base.checked_add(delay).filter(|d| (1..=MAX_DEADLINE_MS).contains(d))
}

/// The hold that windows of a quota ask for at `share` percent, each with the fraction used and its reset (Unix seconds): its end (ms) when one of
/// them names one, the latest. A window that has turned asks for none.
pub fn quota_hold(windows: impl Iterator<Item = (Option<f64>, Option<i64>)>, share: u32, now: i64) -> Option<Option<i64>> {
    windows
        .filter(|(used, _)| used.is_some_and(|u| u >= f64::from(share) / 100.0))
        .map(|(_, reset)| reset.and_then(deadline_at_secs))
        .filter(|end| end.is_none_or(|t| t > now))
        .max()
}

/// Unix seconds as a deadline in ms, with the same checks.
pub fn deadline_at_secs(secs: i64) -> Option<i64> {
    secs.checked_mul(1000).filter(|d| (1..=MAX_DEADLINE_MS).contains(d))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub result: Result<Answer, Failure>,
    /// A process was started or a request sent: the call is a reached one and its
    /// `summary_log` row has a latency. A hold of codex at the share of its quota is none.
    pub reached: bool,
    /// claude: the hold that the quota read with this call asks for, with its end (ms) when a window names one.
    pub quota: Option<Option<i64>>,
}

impl Reply {
    /// The tokens of the call, of a cut or an unusable answer too.
    pub fn usage(&self) -> Usage {
        match &self.result {
            Ok(a) => a.usage,
            Err(Failure::Cut(u) | Failure::Unusable(u)) => *u,
            Err(_) => Usage::default(),
        }
    }
}

pub trait Backend: Send + Sync {
    fn call(&self, req: &Request) -> Reply;
}

/// A backend that fails before reaching anything (no process started, no request sent).
pub fn unreached(f: Failure) -> Arc<dyn Backend> {
    Arc::new(Unreached(f))
}

struct Unreached(Failure);

impl Backend for Unreached {
    fn call(&self, _: &Request) -> Reply {
        Reply { result: Err(self.0.clone()), reached: false, quota: None }
    }
}

/// The most a backend child may write to stdout.
const MAX_OUT: usize = 16 * 1024 * 1024;

/// One backend child on the runner (0016 spec 3): `input` on stdin, stdout kept up to `MAX_OUT`, stderr dropped, its
/// whole tree in a kill-on-close job, ended also by the daemon's shutdown. Err: it did not start (`not_started`; nothing was reached). Ok(Err): the limit
/// ended its tree. The output read is used even when a descendant still held the pipe after the child exited.
pub fn run_child(cmd: &mut Command, input: Vec<u8>, limit: Duration, missing: &'static str) -> Result<Result<Vec<u8>, Failure>, Failure> {
    let o = proc::Opts { stdin: Some(input), stdout: proc::Pipe::Read(MAX_OUT), stoppable: true, ..proc::Opts::new(proc::Kind::Owned, limit) };
    let out = proc::run(cmd, o).map_err(|e| not_started(e, missing))?;
    Ok(if out.status.is_some() { Ok(out.stdout) } else { Err(Failure::Transient(TIME_LIMIT.into())) })
}

/// A backend child that did not start (0016 spec 5): only a missing program is the setup error `missing`; any other
/// spawn error and a failed job step are transient. The text names only the error kind or the job step.
pub fn not_started(e: proc::Error, missing: &'static str) -> Failure {
    match e {
        proc::Error::Spawn(e) if e.kind() == std::io::ErrorKind::NotFound => Failure::Setup(missing),
        proc::Error::Spawn(e) => Failure::Transient(format!("cannot start the backend ({})", e.kind())),
        proc::Error::Job { step, .. } => Failure::Transient(format!("job: {}", step.split(':').next().unwrap_or_default())),
    }
}

/// The proxy variables the daemon started with (`upgrade::PROXY_VARS`, empty values left out), kept by `keep_proxy` on
/// the daemon's start path only; any other process (the CLI, tests) passes none.
static PROXY: OnceLock<Vec<(String, String)>> = OnceLock::new();

/// The daemon at start, before it starts any thread (0016 spec 5): keeps its proxy variables for the summarizer children
/// and removes them from its own environment, so git and every other child runs without them.
pub fn keep_proxy() {
    let _ = PROXY.set(crate::upgrade::upgrader_env(Vec::new(), &|k| std::env::var(k).ok()));
    for k in crate::upgrade::PROXY_VARS {
        // SAFETY: called once at daemon start, while no other thread of this process exists to read the environment.
        unsafe { std::env::remove_var(k) };
    }
}

/// A summarizer child's whole environment: the daemon's minimal one plus the proxy variables `keep_proxy` kept.
pub fn child_env() -> Result<Vec<(String, String)>, String> {
    let mut env = crate::ensure::daemon_env()?;
    env.extend_from_slice(PROXY.get().map_or(&[], Vec::as_slice));
    Ok(env)
}

// ---- keys ----

/// The names read from `.env`; any other name is ignored (doctor lists it).
pub const KEY_NAMES: [&str; 3] = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"];

/// The keys of `~/.membaton/.env`. Debug output names only which keys are present.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Keys {
    values: [Option<String>; 3],
    /// Other names found in the file (never their values).
    pub ignored: Vec<String>,
}

impl Keys {
    /// The value of one of `KEY_NAMES`.
    pub fn get(&self, name: &str) -> Option<&str> {
        KEY_NAMES.iter().position(|n| *n == name).and_then(|i| self.values[i].as_deref())
    }
    /// The names present, for doctor.
    pub fn present(&self) -> Vec<&'static str> {
        KEY_NAMES.iter().zip(&self.values).filter(|(_, v)| v.is_some()).map(|(n, _)| *n).collect()
    }
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keys").field("present", &self.present()).field("ignored", &self.ignored).finish()
    }
}

/// `NAME=value` lines; blank lines and lines starting with `#` are skipped, and one pair of
/// surrounding quotes is removed. A value that is then empty or blank counts as absent (0014 spec 9).
pub fn parse_env(text: &str) -> Keys {
    let mut k = Keys::default();
    for line in text.strip_prefix('\u{feff}').unwrap_or(text).lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else { continue };
        let name = name.trim();
        let v = value.trim();
        let v = [('"', '"'), ('\'', '\'')]
            .iter()
            .find_map(|(a, b)| v.strip_prefix(*a).and_then(|x| x.strip_suffix(*b)).filter(|_| v.len() >= 2))
            .unwrap_or(v);
        match KEY_NAMES.iter().position(|n| *n == name) {
            Some(i) => k.values[i] = (!v.trim().is_empty()).then(|| v.to_string()),
            None if !k.ignored.iter().any(|n| n == name) => k.ignored.push(name.to_string()),
            None => {}
        }
    }
    k
}

/// `<home>/.env`, read at each run (a change needs no restart); no file means no keys.
pub fn read_env(home: &Path) -> Keys {
    std::fs::read_to_string(home.join(".env")).map(|t| parse_env(&t)).unwrap_or_default()
}

/// A scripted backend for tests (debug builds only). It is injected in process, per backend name, with
/// `State::set_test_backend`; no setting, environment variable or request selects it.
#[cfg(debug_assertions)]
pub mod fake {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[derive(Debug, Clone)]
    pub enum Step {
        /// An answer with this JSON text (a document edit, or anything else to fail the schema check).
        Answer(String),
        /// `{"_rules": [{"quote":"","state":"turn"}], "skip": true, …}`
        Skip,
        /// An answer that fails the schema check.
        BadSchema,
        /// HTTP 400.
        InputFault,
        /// An answer that arrived but cannot be used (a refusal, cut off).
        Unusable,
        /// An answer that ended at the output limit.
        Cut,
        /// The same from a backend that does not say what it cost.
        CutUncounted,
        /// A usage limit with this reset time (ms).
        Limit(Option<i64>),
        /// A hold of codex at the share of its quota: nothing is sent, `latency_ms` NULL.
        Reserve(Option<i64>),
        /// A failure before the backend is reached (no process, no request): `latency_ms` NULL.
        Unreached,
        TimeLimit,
        Other,
        /// HTTP 503 with a retry time (ms).
        Delayed(i64),
        /// An item that is not allowed, with the failure's text.
        Item(&'static str),
        Setup(&'static str),
        /// Another step whose reply comes with the hold of claude at the share of its quota.
        Held(Box<Step>, Option<i64>),
    }

    /// An edit answer with this goal and one added item in each section.
    pub fn checkpoint(goal: &str) -> Step {
        Step::Answer(serde_json::json!({"work": -1, "_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": goal, "goal_done": false, "add": {"changed": ["c"], "agreed": [{"quote": "", "step": "", "text": "w"}], "tried": ["v"], "open": ["o"], "next": ["n"]}, "remove": [], "conflicts": [], "items": []}).to_string())
    }

    /// Answers from its script, then with `checkpoint("fake")`; records each input. A check call (its schema asks for `changes`) has a script
    /// of its own, then an empty list, and its own records.
    #[derive(Default)]
    pub struct Fake {
        script: Mutex<VecDeque<Step>>,
        inputs: Mutex<Vec<String>>,
        instructions: Mutex<Vec<String>>,
        limits: Mutex<Vec<u32>>,
        checks: Mutex<VecDeque<Step>>,
        check_inputs: Mutex<Vec<String>>,
    }

    impl Fake {
        pub fn new(steps: impl IntoIterator<Item = Step>) -> Arc<Fake> {
            Arc::new(Fake { script: Mutex::new(steps.into_iter().collect()), ..Fake::default() })
        }
        pub fn push(&self, s: Step) {
            self.script.lock().unwrap().push_back(s);
        }
        /// The inputs of the calls so far.
        pub fn inputs(&self) -> Vec<String> {
            self.inputs.lock().unwrap().clone()
        }
        /// The instructions of the calls so far.
        pub fn instructions(&self) -> Vec<String> {
            self.instructions.lock().unwrap().clone()
        }
        /// The output limits of the calls so far.
        pub fn limits(&self) -> Vec<u32> {
            self.limits.lock().unwrap().clone()
        }
        pub fn push_check(&self, s: Step) {
            self.checks.lock().unwrap().push_back(s);
        }
        /// The inputs of the check calls so far.
        pub fn check_inputs(&self) -> Vec<String> {
            self.check_inputs.lock().unwrap().clone()
        }
    }

    impl Backend for Fake {
        fn call(&self, req: &Request) -> Reply {
            let check = req.schema["properties"].get("changes").is_some();
            let step = if check {
                self.checks.lock().unwrap().pop_front().unwrap_or_else(|| Step::Answer(r#"{"changes":[]}"#.into()))
            } else {
                self.script.lock().unwrap().pop_front().unwrap_or_else(|| checkpoint("fake"))
            };
            if !matches!(step, Step::Unreached | Step::Reserve(_)) {
                if check {
                    self.check_inputs.lock().unwrap().push(req.input.to_string());
                } else {
                    self.inputs.lock().unwrap().push(req.input.to_string());
                    self.instructions.lock().unwrap().push(req.instructions.to_string());
                    self.limits.lock().unwrap().push(req.max_output);
                }
            }
            let (step, quota) = if let Step::Held(s, end) = step { (*s, req.hold_at.map(|_| end)) } else { (step, None) };
            let usage = Usage { input: Some(10), output: Some(5), reasoning: Some(3), cached: Some(2), written: Some(1) };
            let answer = |text: String| Reply { result: Ok(Answer { text, usage }), reached: true, quota: None };
            let fail = |f: Failure, reached: bool| Reply { result: Err(f), reached, quota: None };
            let r = match step {
                Step::Answer(t) => answer(t),
                Step::Skip => answer(r#"{"work":-1,"_rules":[{"quote":"","state":"turn"}],"skip":true,"goal":"","goal_done":false,"add":{"changed":[],"agreed":[],"tried":[],"open":[],"next":[]},"remove":[],"conflicts":[],"items":[]}"#.into()),
                Step::BadSchema => answer(r#"{"_rules":[{"quote":"","state":"turn"}],"skip":false,"conflicts":[],"goal":"g"}"#.into()),
                Step::InputFault => fail(Failure::InputFault, true),
                Step::Unusable => fail(Failure::Unusable(usage), true),
                Step::Cut => fail(Failure::Cut(usage), true),
                Step::CutUncounted => fail(Failure::Cut(Usage::default()), true),
                Step::Limit(r) => fail(Failure::Limit(r), true),
                Step::Reserve(r) => fail(Failure::Reserve(r), false),
                Step::Unreached => fail(Failure::Transient("not reached".into()), false),
                Step::TimeLimit => fail(Failure::Transient(TIME_LIMIT.into()), true),
                Step::Other => fail(Failure::Transient("HTTP 500".into()), true),
                Step::Delayed(t) => fail(Failure::Delayed("HTTP 503".into(), t), true),
                Step::Item(m) => fail(Failure::Item(m.into()), true),
                Step::Setup(c) => fail(Failure::Setup(c), true),
                Step::Held(..) => unreachable!("one reading for each reply"),
            };
            Reply { quota, ..r }
        }
    }
}
