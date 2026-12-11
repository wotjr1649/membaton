//! The `anthropic` and `openai` summarizer backends (spec section 16): one request per call through
//! `%SystemRoot%\System32\curl.exe`, with the whole request (URL, headers with the key, body and `write-out`)
//! written to curl's stdin as a curl config, so no key reaches a command line or a file.

use super::backend::{self, Answer, Backend, Failure, Reply, Request};
// a quoted curl config value escapes `\` and `"` as a TOML basic string does (the body is serialized JSON, so it
// holds no raw line break)
use super::codex::toml_basic as quote;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

pub const NO_CURL: &str = "curl.exe is missing from System32";
/// The `anthropic-version` header (0001 evidence, S1d).
pub const ANTHROPIC_VERSION: &str = "2026-10-21";
/// OpenAI's HTTP 429 `error.code` values of a credit or spend limit (0001 evidence, S1e-3).
const OPENAI_SPEND_CODES: [&str; 5] =
    ["credit_balance_exhausted", "organization_spend_limit_exceeded", "project_spend_limit_exceeded", "api_key_spend_limit_exceeded", "organization_usage_limit_exceeded"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Api {
    Anthropic,
    OpenAi,
}

impl Api {
    pub fn parse(name: &str) -> Option<Api> {
        match name {
            "anthropic" => Some(Api::Anthropic),
            "openai" => Some(Api::OpenAi),
            _ => None,
        }
    }
    fn key_name(self) -> &'static str {
        match self {
            Api::Anthropic => "ANTHROPIC_API_KEY",
            Api::OpenAi => "OPENAI_API_KEY",
        }
    }
    fn url(self, base: &str) -> String {
        let path = match self {
            Api::Anthropic => "/v1/messages",
            Api::OpenAi => "/v1/responses",
        };
        format!("{}{path}", base.trim_end_matches('/'))
    }
    /// The setup error of a missing key.
    pub fn no_key(self) -> &'static str {
        match self {
            Api::Anthropic => "ANTHROPIC_API_KEY is not set in .env",
            Api::OpenAi => "OPENAI_API_KEY is not set in .env",
        }
    }
    /// The setup error of a credit or spend limit.
    pub fn spend(self) -> &'static str {
        match self {
            Api::Anthropic => "the Anthropic account reached its credit or spend limit",
            Api::OpenAi => "the OpenAI account reached its credit or spend limit",
        }
    }
    /// The setup error of HTTP 401, 403 and 404.
    pub fn refused(self) -> &'static str {
        match self {
            Api::Anthropic => "the Anthropic API refused the key or the model (HTTP 401, 403 or 404)",
            Api::OpenAi => "the OpenAI API refused the key or the model (HTTP 401, 403 or 404)",
        }
    }
}

/// The backend for `anthropic` or `openai`. Debug builds only: `MEMBATON_TEST_SUMMARIZER_URL` replaces the API base URL.
pub fn backend(api: Api) -> Arc<dyn Backend> {
    #[cfg(debug_assertions)]
    if let Some(base) = std::env::var("MEMBATON_TEST_SUMMARIZER_URL").ok().filter(|u| !u.is_empty()) {
        return with_base(api, &base);
    }
    let base = match api {
        Api::Anthropic => "https://api.anthropic.com",
        Api::OpenAi => "https://api.openai.com",
    };
    Arc::new(Http { api, base: base.into(), curl: None })
}

/// Debug builds only: the backend against another base URL (tests against a local server).
#[cfg(debug_assertions)]
pub fn with_base(api: Api, base: &str) -> Arc<dyn Backend> {
    Arc::new(Http { api, base: base.into(), curl: None })
}

/// Debug builds only: `with_base` with a stand-in for `curl.exe` (tests of the child process).
#[cfg(debug_assertions)]
pub fn with_curl(api: Api, base: &str, curl: &std::path::Path) -> Arc<dyn Backend> {
    Arc::new(Http { api, base: base.into(), curl: Some(curl.into()) })
}

/// curl's arguments: `-q` first, so no user curl config file is read; the request comes on stdin.
pub fn curl_args(limit: Duration) -> Vec<String> {
    ["-q", "--silent", "--show-error", "--max-time", &limit.as_secs().to_string(), "--config", "-"].map(String::from).to_vec()
}

/// The request body (0001 evidence, S1d).
pub fn body(api: Api, req: &Request) -> Value {
    match api {
        Api::Anthropic => {
            let mut b = json!({
                "model": req.model, "max_tokens": 4000, "system": req.instructions,
                "messages": [{"role": "user", "content": req.input}],
                "output_config": {"format": {"type": "json_schema", "schema": req.schema}, "effort": "low"}
            });
            if req.effort == "none" {
                b["thinking"] = json!({"type": "disabled"});
            }
            b
        }
        Api::OpenAi => json!({
            "model": req.model, "instructions": req.instructions, "input": req.input, "reasoning": {"effort": req.effort},
            "text": {"format": {"type": "json_schema", "name": "checkpoint", "schema": req.schema, "strict": true}},
            "max_output_tokens": 4000, "store": false
        }),
    }
}

/// The whole request as a curl config, key included.
pub fn config(api: Api, url: &str, key: &str, body: &str) -> String {
    let auth = match api {
        Api::Anthropic => vec![format!("x-api-key: {key}"), format!("anthropic-version: {ANTHROPIC_VERSION}")],
        Api::OpenAi => vec![format!("Authorization: Bearer {key}")],
    };
    let mut lines = vec![format!("url = {}", quote(url)), "request = \"POST\"".into(), "header = \"content-type: application/json\"".into()];
    lines.extend(auth.iter().map(|h| format!("header = {}", quote(h))));
    lines.push(format!("data-binary = {}", quote(body)));
    lines.push("write-out = \"\\n%{http_code}\"".into());
    lines.join("\n") + "\n"
}

struct Http {
    api: Api,
    base: String,
    /// Tests only: in place of System32's `curl.exe`.
    curl: Option<PathBuf>,
}

impl Backend for Http {
    fn call(&self, req: &Request) -> Reply {
        let unreached = |f| Reply { result: Err(f), reached: false };
        let Some(key) = req.keys.get(self.api.key_name()) else { return unreached(Failure::Setup(self.api.no_key())) };
        let Ok(env) = backend::child_env() else {
            return unreached(Failure::Transient("cannot build the minimal environment".into()));
        };
        let curl = self.curl.clone().or_else(|| env.iter().find(|(k, _)| k == "SystemRoot").map(|(_, r)| PathBuf::from(r).join("System32").join("curl.exe")));
        let Some(curl) = curl.filter(|p| p.is_file()) else { return unreached(Failure::Setup(NO_CURL)) };
        let cfg = config(self.api, &self.api.url(&self.base), key, &body(self.api, req).to_string());
        let mut cmd = Command::new(curl);
        cmd.args(curl_args(req.timeout)).env_clear().envs(env);
        let out = match backend::run_child(&mut cmd, cfg.into_bytes(), req.timeout, NO_CURL) {
            Ok(o) => o,
            Err(f) => return unreached(f),
        };
        let result = out.and_then(|out| {
            // the last line is the status from `write-out`; curl writes "000" when no response came
            let out = String::from_utf8_lossy(&out);
            let (body, status) = out.rsplit_once('\n').unwrap_or(("", &out));
            classify(self.api, status.trim().parse().ok().filter(|&s| s != 0), body)
        });
        Reply { result, reached: true }
    }
}

/// The status rules in their order (a credit or spend limit, 401/403/404, 400, anything else), and with HTTP 200
/// the answer.
pub fn classify(api: Api, status: Option<u16>, body: &str) -> Result<Answer, Failure> {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let e = &v["error"];
    let spend = match api {
        Api::Anthropic => status == Some(402) || (status == Some(429) && e["details"]["error_code"] == "enforced_spend_limit_reached"),
        Api::OpenAi => status == Some(429) && (e["code"].as_str().is_some_and(|c| OPENAI_SPEND_CODES.contains(&c)) || e["type"] == "insufficient_quota"),
    };
    match status {
        _ if spend => Err(Failure::Setup(api.spend())),
        Some(401 | 403 | 404) => Err(Failure::Setup(api.refused())),
        Some(400) => Err(Failure::InputFault),
        Some(200) => answer(api, &v),
        Some(s) => Err(Failure::Transient(format!("HTTP {s}"))),
        None => Err(Failure::Transient("no HTTP status".into())),
    }
}

/// The answer of an HTTP 200 body; anything else in it is an unusable answer (missing, cut off or refused).
// spec: a 200 body that is not JSON, and an OpenAI `status` other than `completed` or `incomplete`, are read as a
// missing answer (unusable), not as transient, so the same paid input is not resent
fn answer(api: Api, v: &Value) -> Result<Answer, Failure> {
    let u = &v["usage"];
    let tokens = |text: &str| Answer { text: text.into(), in_tokens: u["input_tokens"].as_i64(), out_tokens: u["output_tokens"].as_i64() };
    match api {
        Api::Anthropic => {
            if v["stop_reason"] != "end_turn" {
                return Err(Failure::Unusable);
            }
            let text = v["content"].as_array().and_then(|c| c.iter().find(|b| b["type"] == "text")).and_then(|b| b["text"].as_str());
            text.map(tokens).ok_or(Failure::Unusable)
        }
        Api::OpenAi => {
            let output = v["output"].as_array().map(Vec::as_slice).unwrap_or_default();
            let refused = output.iter().filter_map(|o| o["content"].as_array()).flatten().any(|c| c["type"] == "refusal");
            if v["status"] != "completed" || refused {
                return Err(Failure::Unusable);
            }
            let message = output.iter().find(|o| o["type"] == "message").and_then(|m| m["content"].as_array());
            let text = message.and_then(|c| c.iter().find(|x| x["type"] == "output_text")).and_then(|x| x["text"].as_str());
            text.map(tokens).ok_or(Failure::Unusable)
        }
    }
}
