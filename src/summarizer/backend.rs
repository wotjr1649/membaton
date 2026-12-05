//! Summarizer backends (spec section 16 "Backends") and the keys of `~/.membaton/.env`.
//! A backend makes one call and reports how it ended; the scheduler owns every state change, so the
//! `codex` (`codex::prepare`), `claude` and API backends (M3s-c) plug in without touching it.

use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The setup-error causes (section 16: a fixed set of texts, never a value from `.env`).
pub const NOT_BUILT: &str = "backend not built";
pub const SAMPLE_INPUT_FAULT: &str = "the fixed sample was refused as input too";

/// One call's input.
pub struct Request<'a> {
    pub instructions: &'a str,
    pub input: &'a str,
    /// The output JSON Schema (no additional properties).
    pub schema: &'a Value,
    pub model: &'a str,
    /// `low` or `none`.
    pub effort: &'a str,
    /// `summarizer.timeout_seconds`: at the limit the child is killed and the call fails.
    pub timeout: Duration,
    pub keys: &'a Keys,
}

/// The model's answer: its JSON text (checked against the schema by the scheduler) and token counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub in_tokens: Option<i64>,
    pub out_tokens: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// HTTP 400, or a codex file-change item: this input only, unless the fixed sample fails the same way.
    InputFault,
    /// Stops all runs; the cause is one of the fixed texts.
    Setup(&'static str),
    /// Time limit, process exit, an HTTP status that is neither of the above, no answer. The text is
    /// for the log and holds no key value.
    Transient(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub result: Result<Answer, Failure>,
    /// A process was started or a request sent: the call counts toward the daily cap and its
    /// `summary_log` row has a latency.
    pub reached: bool,
}

pub trait Backend: Send + Sync {
    fn call(&self, req: &Request) -> Reply;
}

/// The backend `summarizer.backend` names, for the backends that need no daemon state; None for `none`
/// (no runs). `codex` is prepared from the daemon's state by `codex::prepare`.
pub fn select(name: &str) -> Option<Arc<dyn Backend>> {
    match name {
        "none" => None,
        // M3s-c2 and M3s-c3 build claude, anthropic and openai; until then each is a setup error
        _ => Some(unreached(Failure::Setup(NOT_BUILT))),
    }
}

/// A backend that fails before reaching anything (no process started, no request sent).
pub fn unreached(f: Failure) -> Arc<dyn Backend> {
    Arc::new(Unreached(f))
}

struct Unreached(Failure);

impl Backend for Unreached {
    fn call(&self, _: &Request) -> Reply {
        Reply { result: Err(self.0.clone()), reached: false }
    }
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
/// surrounding quotes is removed.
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
            Some(i) => k.values[i] = Some(v.to_string()),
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

/// A scripted backend for tests (debug builds only). It is injected in process with
/// `State::set_test_backend`; no setting, environment variable or request selects it.
#[cfg(debug_assertions)]
pub mod fake {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[derive(Debug, Clone)]
    pub enum Step {
        /// An answer with this JSON text (a checkpoint, or anything else to fail the schema check).
        Answer(String),
        /// `{"skip": true, …}`
        Skip,
        /// An answer that fails the schema check.
        BadSchema,
        /// HTTP 400.
        InputFault,
        /// A failure before the backend is reached (no process, no request): `latency_ms` NULL.
        Unreached,
        TimeLimit,
        Other,
        Setup(&'static str),
    }

    /// A checkpoint answer with this goal and one item in each list.
    pub fn checkpoint(goal: &str) -> Step {
        Step::Answer(serde_json::json!({"skip": false, "goal": goal, "changed": ["c"], "why": "w", "verified": ["v"], "open": ["o"], "next": ["n"]}).to_string())
    }

    /// Answers from its script, then with `checkpoint("fake")`; records each input.
    #[derive(Default)]
    pub struct Fake {
        script: Mutex<VecDeque<Step>>,
        inputs: Mutex<Vec<String>>,
    }

    impl Fake {
        pub fn new(steps: impl IntoIterator<Item = Step>) -> Arc<Fake> {
            Arc::new(Fake { script: Mutex::new(steps.into_iter().collect()), inputs: Mutex::default() })
        }
        pub fn push(&self, s: Step) {
            self.script.lock().unwrap().push_back(s);
        }
        /// The inputs of the calls so far.
        pub fn inputs(&self) -> Vec<String> {
            self.inputs.lock().unwrap().clone()
        }
    }

    impl Backend for Fake {
        fn call(&self, req: &Request) -> Reply {
            let step = self.script.lock().unwrap().pop_front().unwrap_or_else(|| checkpoint("fake"));
            if !matches!(step, Step::Unreached) {
                self.inputs.lock().unwrap().push(req.input.to_string());
            }
            let answer = |text: String| Reply { result: Ok(Answer { text, in_tokens: Some(10), out_tokens: Some(5) }), reached: true };
            let fail = |f: Failure, reached: bool| Reply { result: Err(f), reached };
            match step {
                Step::Answer(t) => answer(t),
                Step::Skip => answer(r#"{"skip":true,"goal":"","changed":[],"why":"","verified":[],"open":[],"next":[]}"#.into()),
                Step::BadSchema => answer(r#"{"skip":false,"goal":"g"}"#.into()),
                Step::InputFault => fail(Failure::InputFault, true),
                Step::Unreached => fail(Failure::Transient("not reached".into()), false),
                Step::TimeLimit => fail(Failure::Transient("time limit".into()), true),
                Step::Other => fail(Failure::Transient("HTTP 500".into()), true),
                Step::Setup(c) => fail(Failure::Setup(c), true),
            }
        }
    }
}
