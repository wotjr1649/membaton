//! The `anthropic` and `openai` summarizer backends (spec section 16): one request per call through
//! `%SystemRoot%\System32\curl.exe`, with the whole request (URL, headers with the key, body and `write-out`)
//! written to curl's stdin as a curl config, so no key reaches a command line or a file.

use super::backend::{self, Answer, Backend, Failure, Reply, Request, Usage, deadline_after, MAX_DEADLINE_MS};
// a quoted curl config value escapes `\` and `"` as a TOML basic string does (the body is serialized JSON, so it
// holds no raw line break)
use super::codex::toml_basic as quote;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    /// The setup error of an effort that is no word the API could take.
    pub fn wrong_effort(self) -> &'static str {
        match self {
            Api::Anthropic => "summarizer.anthropic.effort is not a word of 1 to 16 small letters",
            Api::OpenAi => "summarizer.openai.effort is not a word of 1 to 16 small letters",
        }
    }
    /// The setup error of an HTTP 400 that names the effort or the output limit.
    pub fn refused_limits(self) -> &'static str {
        match self {
            Api::Anthropic => "the Anthropic API refused summarizer.anthropic.effort or summarizer.max_output_tokens for this model",
            Api::OpenAi => "the OpenAI API refused summarizer.openai.effort or summarizer.max_output_tokens for this model",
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

/// Whether `word` can be an effort: the API decides which ones a model takes.
pub fn effort_word(word: &str) -> bool {
    (1..=16).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_lowercase())
}

/// Whether the words of an HTTP 400 name the effort or the output limit.
pub(super) fn names_limits(message: &str) -> bool {
    ["effort", "thinking", "max_tokens"].iter().any(|w| message.contains(w))
}

/// Whether an OpenAI model takes a cache breakpoint: `gpt-` and a version of 5.6 or more, compared as two numbers.
fn takes_breakpoint(model: &str) -> bool {
    let Some(rest) = model.strip_prefix("gpt-") else { return false };
    let version = rest.split('-').next().unwrap_or_default();
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    let number = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u32>().ok()).flatten();
    matches!((number(major), number(minor)), (Some(a), Some(b)) if (a, b) >= (5, 6))
}

/// The request body (0001 evidence, S1d; the cached instruction: 0065 spec 5).
pub fn body(api: Api, req: &Request) -> Value {
    match api {
        Api::Anthropic => {
            let effort = if req.effort == "none" { "low" } else { req.effort };
            let mut b = json!({
                "model": req.model, "max_tokens": req.max_output,
                // an hour: the summaries of a working day often lie more than five minutes apart
                "system": [{"type": "text", "text": req.instructions, "cache_control": {"type": "ephemeral", "ttl": "1h"}}],
                "messages": [{"role": "user", "content": req.input}],
                "output_config": {"format": {"type": "json_schema", "schema": req.schema}, "effort": effort}
            });
            if req.effort == "none" {
                b["thinking"] = json!({"type": "disabled"});
            }
            b
        }
        Api::OpenAi => {
            let mut b = json!({
                "model": req.model, "reasoning": {"effort": req.effort},
                "text": {"format": {"type": "json_schema", "name": "checkpoint", "schema": req.schema, "strict": true}},
                "max_output_tokens": req.max_output, "store": false
            });
            if takes_breakpoint(req.model) {
                // explicit mode: the input, which differs each time, is not billed as a cache write
                let fixed = json!({"type": "input_text", "text": req.instructions, "prompt_cache_breakpoint": {"mode": "explicit"}});
                b["prompt_cache_options"] = json!({"mode": "explicit"});
                b["input"] = json!([{"role": "developer", "content": [fixed]}, {"role": "user", "content": req.input}]);
            } else {
                b["instructions"] = json!(req.instructions);
                b["input"] = json!(req.input);
            }
            b
        }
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
    // the response head comes before the body, so the retry and reset fields are read from the final response
    lines.push("include".into());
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
        let unreached = |f| Reply { result: Err(f), reached: false, quota: None };
        let Some(key) = req.keys.get(self.api.key_name()) else { return unreached(Failure::Setup(self.api.no_key())) };
        if !effort_word(req.effort) {
            return unreached(Failure::Setup(self.api.wrong_effort()));
        }
        let Ok(env) = backend::child_env() else {
            return unreached(Failure::Transient("cannot build the minimal environment".into()));
        };
        let curl = self.curl.clone().or_else(|| env.iter().find(|(k, _)| k == "SystemRoot").map(|(_, r)| PathBuf::from(r).join("System32").join("curl.exe")));
        let Some(curl) = curl.filter(|p| p.is_file()) else { return unreached(Failure::Setup(NO_CURL)) };
        let cfg = config(self.api, &self.api.url(&self.base), key, &body(self.api, req).to_string());
        let mut cmd = Command::new(curl);
        cmd.args(curl_args(req.timeout)).env_clear().envs(env);
        let t = Instant::now();
        let out = match backend::run_child(&mut cmd, cfg.into_bytes(), req.timeout, NO_CURL) {
            Ok(o) => o,
            Err(f) => return unreached(f),
        };
        let result = out.and_then(|out| {
            // the last line is the status from `write-out`; curl writes "000" when no response came
            let out = String::from_utf8_lossy(&out);
            let (headers, out) = split_head(&out);
            let (body, status) = out.rsplit_once('\n').unwrap_or(("", out));
            let status = status.trim().parse().ok().filter(|&s| s != 0);
            // curl has the same time limit and can end first
            if status.is_none() && t.elapsed() >= req.timeout {
                return Err(Failure::Transient(backend::TIME_LIMIT.into()));
            }
            classify_with(self.api, status, &headers, crate::policy::wall_ms(), body)
        });
        Reply { result, reached: true, quota: None }
    }
}

/// The status rules in their order (a credit or spend limit, 401/403/404, 400, anything else), and with HTTP 200
/// the answer.
pub fn classify(api: Api, status: Option<u16>, body: &str) -> Result<Answer, Failure> {
    classify_with(api, status, &Headers::new(), crate::policy::wall_ms(), body)
}

/// The response fields the rules read, by lower-case name: nothing else of a response head is kept, and none of it is
/// ever logged.
pub type Headers = Vec<(String, String)>;

const KEPT: [&str; 13] = [
    "retry-after", "x-ratelimit-remaining-requests", "x-ratelimit-remaining-tokens", "x-ratelimit-reset-requests", "x-ratelimit-reset-tokens",
    "anthropic-ratelimit-requests-remaining", "anthropic-ratelimit-requests-reset", "anthropic-ratelimit-tokens-remaining",
    "anthropic-ratelimit-tokens-reset", "anthropic-ratelimit-input-tokens-remaining", "anthropic-ratelimit-input-tokens-reset",
    "anthropic-ratelimit-output-tokens-remaining", "anthropic-ratelimit-output-tokens-reset",
];
/// A kept value longer than this is dropped as invalid.
const VALUE_MAX: usize = 64;
/// Kept fields per response, repeats included.
const KEPT_MAX: usize = 64;

/// Splits curl's `include` output into the kept fields of the final response head and the rest (body and status line).
/// Interim heads (`100 Continue`, a proxy tunnel) are passed over; text that is not a response head stays in the rest.
pub fn split_head(out: &str) -> (Headers, &str) {
    let (mut rest, mut kept) = (out, Headers::new());
    while rest.starts_with("HTTP/") {
        let Some(end) = rest.find("\r\n\r\n") else { break };
        kept = rest[..end]
            .split("\r\n")
            .skip(1)
            .filter_map(|l| {
                let (n, v) = l.split_once(':')?;
                let (n, v) = (n.trim().to_ascii_lowercase(), v.trim());
                (KEPT.contains(&n.as_str()) && v.len() <= VALUE_MAX).then(|| (n, v.to_string()))
            })
            .take(KEPT_MAX)
            .collect();
        rest = &rest[end + 4..];
    }
    (kept, rest)
}

/// The value of one field: absent, or repeated with different values (conflicting), is None.
fn one<'a>(h: &'a Headers, name: &str) -> Option<&'a str> {
    let mut v = h.iter().filter(|(n, _)| n == name).map(|(_, v)| v.as_str());
    let first = v.next()?;
    v.all(|x| x == first).then_some(first)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Exactly `n` ASCII digits, as a number: no sign, no blank, no other character.
fn digits(s: &str, n: usize) -> Option<i64> {
    if s.len() == n && s.bytes().all(|c| c.is_ascii_digit()) { s.parse().ok() } else { None }
}

/// Unix ms of a valid civil date and time (UTC), None for an impossible one. Every field is range-checked before any
/// arithmetic, so no input can overflow.
fn civil_ms(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64, frac_ms: i64) -> Option<i64> {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let len = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31].get(usize::try_from(mo.checked_sub(1)?).ok()?).copied()?;
    if !(1970..=9999).contains(&y) || !(1..=len).contains(&d) || !(0..=23).contains(&h) || !(0..=59).contains(&mi) || !(0..=59).contains(&s) || !(0..=1000).contains(&frac_ms) {
        return None;
    }
    Some((days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s) * 1000 + frac_ms).filter(|&t| t <= MAX_DEADLINE_MS)
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// `Sun, 06 Nov 1994 08:49:37 GMT` (the preferred HTTP date form of RFC 9110; the obsolete forms are not read): a known day
/// name that agrees with the date, and fixed-width unsigned digit fields.
pub fn http_date(s: &str) -> Option<i64> {
    let p: Vec<&str> = s.split(' ').collect();
    let [wd, d, mon, y, t, gmt] = p[..] else { return None };
    let wd = WEEKDAYS.iter().position(|x| Some(*x) == wd.strip_suffix(','))? as i64;
    let mo = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|m| *m == mon)? as i64 + 1;
    let mut t = t.split(':');
    let (h, mi, sec) = (digits(t.next()?, 2)?, digits(t.next()?, 2)?, digits(t.next()?, 2)?);
    if t.next().is_some() || gmt != "GMT" {
        return None;
    }
    let ms = civil_ms(digits(y, 4)?, mo, digits(d, 2)?, h, mi, sec, 0)?;
    // 1970-01-01 was a Thursday
    ((ms.div_euclid(86_400_000) + 4).rem_euclid(7) == wd).then_some(ms)
}

/// RFC 3339 `2026-01-01T00:00:00Z`, with an optional fraction and a `+hh:mm` offset (Anthropic's reset fields). ASCII only,
/// fixed-width unsigned digit fields, offset hour 0-23 and minute 0-59; the result must be a representable future-capable
/// time (positive, at most `MAX_DEADLINE_MS`). A fraction is read to the millisecond and rounded up, never down.
pub fn rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if !s.is_ascii() || b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (mut i, mut frac) = (19, 0);
    if b[19] == b'.' {
        let n = b[20..].iter().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 {
            return None;
        }
        let kept = n.min(3);
        frac = s[20..20 + kept].parse::<i64>().ok()? * 10_i64.pow(3 - kept as u32);
        if b[20 + kept..20 + n].iter().any(|&c| c != b'0') {
            frac += 1;
        }
        i = 20 + n;
    }
    let rest = &s[i..];
    let off = match rest {
        "Z" | "z" => 0,
        _ if rest.len() == 6 && matches!(rest.as_bytes()[0], b'+' | b'-') && rest.as_bytes()[3] == b':' => {
            let (h, m) = (digits(&rest[1..3], 2)?, digits(&rest[4..6], 2)?);
            if h > 23 || m > 59 {
                return None;
            }
            let o = h * 60 + m;
            if rest.starts_with('+') { o } else { -o }
        }
        _ => return None,
    };
    let t = civil_ms(digits(&s[0..4], 4)?, digits(&s[5..7], 2)?, digits(&s[8..10], 2)?, digits(&s[11..13], 2)?, digits(&s[14..16], 2)?, digits(&s[17..19], 2)?, frac)?;
    t.checked_sub(off * 60_000).filter(|t| (1..=MAX_DEADLINE_MS).contains(t))
}

/// OpenAI's relative reset durations: `1s`, `6m0s`, `20ms`, `1h2m3.5s` (units ms, s, m, h, d), as ms.
pub fn go_duration(s: &str) -> Option<i64> {
    let (mut rest, mut total) = (s, 0.0_f64);
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let n = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        let (num, tail) = rest.split_at(n);
        let u = tail.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(tail.len());
        let unit = match &tail[..u] {
            "ms" => 1.0,
            "s" => 1e3,
            "m" => 6e4,
            "h" => 3.6e6,
            "d" => 8.64e7,
            _ => return None,
        };
        if num.is_empty() || num.len() > 16 {
            return None;
        }
        total += num.parse::<f64>().ok()? * unit;
        rest = &tail[u..];
    }
    // rounded up: a fraction of a millisecond is never a zero wait
    (total.is_finite() && total < 1e15).then_some(total.ceil() as i64)
}

/// `Retry-After`: whole seconds or an HTTP date, as a Unix-ms deadline judged against `now`.
fn retry_after(v: &str, now: i64) -> Option<i64> {
    if v.bytes().all(|c| c.is_ascii_digit()) && !v.is_empty() && v.len() <= 18 {
        return deadline_after(now, i64::try_from(v.parse::<u64>().ok()?).ok()?.checked_mul(1000)?);
    }
    http_date(v)
}

/// The latest future deadline a rate-limited response names: `Retry-After`, and the reset field of each exhausted limit
/// (OpenAI relative durations, Anthropic absolute timestamps). Invalid, conflicting, past or overflowing fields name none.
pub fn limit_deadline(api: Api, h: &Headers, now: i64) -> Option<i64> {
    let exhausted = |name: String| one(h, &name).and_then(|v| v.parse::<f64>().ok()).is_some_and(|n| n.is_finite() && n <= 0.0);
    let mut c = vec![one(h, "retry-after").and_then(|v| retry_after(v, now))];
    match api {
        Api::OpenAi => {
            for k in ["requests", "tokens"] {
                if exhausted(format!("x-ratelimit-remaining-{k}")) {
                    c.push(one(h, &format!("x-ratelimit-reset-{k}")).and_then(go_duration).and_then(|d| deadline_after(now, d)));
                }
            }
        }
        Api::Anthropic => {
            for k in ["requests", "tokens", "input-tokens", "output-tokens"] {
                if exhausted(format!("anthropic-ratelimit-{k}-remaining")) {
                    c.push(one(h, &format!("anthropic-ratelimit-{k}-reset")).and_then(rfc3339));
                }
            }
        }
    }
    c.into_iter().flatten().filter(|&d| d > now).max()
}

/// `classify` with the kept response fields and the clock: a non-spend 429 is a usage limit with the deadline the fields
/// name, a 503 or 529 with a valid `Retry-After` a transient failure with that lower bound.
pub fn classify_with(api: Api, status: Option<u16>, h: &Headers, now: i64, body: &str) -> Result<Answer, Failure> {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let e = &v["error"];
    let spend = match api {
        Api::Anthropic => status == Some(402) || (status == Some(429) && e["details"]["error_code"] == "enforced_spend_limit_reached") || (status == Some(400) && own_limit(e)),
        Api::OpenAi => status == Some(429) && (e["code"].as_str().is_some_and(|c| OPENAI_SPEND_CODES.contains(&c)) || e["type"] == "insufficient_quota"),
    };
    match status {
        _ if spend => Err(Failure::Setup(api.spend())),
        Some(401 | 403 | 404) => Err(Failure::Setup(api.refused())),
        Some(400) if refused_limits(api, e) => Err(Failure::Setup(api.refused_limits())),
        Some(400) => Err(Failure::InputFault),
        Some(429) => Err(Failure::Limit(limit_deadline(api, h, now))),
        Some(s @ (503 | 529)) => Err(match one(h, "retry-after").and_then(|r| retry_after(r, now)).filter(|&d| d > now) {
            Some(d) => Failure::Delayed(format!("HTTP {s}"), d),
            None => Failure::Transient(format!("HTTP {s}")),
        }),
        Some(200) => answer(api, &v),
        Some(s) => Err(Failure::Transient(format!("HTTP {s}"))),
        None => Err(Failure::Transient("no HTTP status".into())),
    }
}

/// Whether an Anthropic HTTP 400 is the monthly limit that the user set for the organization or the workspace: only its message says so.
fn own_limit(e: &Value) -> bool {
    e["type"] == "invalid_request_error" && e["message"].as_str().is_some_and(|m| m.starts_with("You have reached your specified") && m.contains("usage limits"))
}

/// Whether an HTTP 400 is about the effort or the output limit: OpenAI names the parameter, Anthropic has it in its message.
fn refused_limits(api: Api, e: &Value) -> bool {
    match api {
        Api::Anthropic => e["message"].as_str().is_some_and(names_limits),
        Api::OpenAi => matches!(e["param"].as_str(), Some("reasoning" | "reasoning.effort" | "max_output_tokens")),
    }
}

/// The answer of an HTTP 200 body; anything else in it is an unusable answer (missing or refused), or one cut at the output limit.
// spec: a 200 body that is not JSON, and an OpenAI `status` other than `completed` or `incomplete`, are read as a
// missing answer (unusable), not as transient, so the same paid input is not resent
fn answer(api: Api, v: &Value) -> Result<Answer, Failure> {
    let u = &v["usage"];
    let usage = match api {
        Api::Anthropic => Usage::anthropic(u),
        Api::OpenAi => Usage {
            input: u["input_tokens"].as_i64(),
            output: u["output_tokens"].as_i64(),
            reasoning: u["output_tokens_details"]["reasoning_tokens"].as_i64(),
            cached: u["input_tokens_details"]["cached_tokens"].as_i64(),
            written: u["input_tokens_details"]["cache_write_tokens"].as_i64(),
        },
    };
    let tokens = |text: &str| Answer { text: text.into(), usage };
    match api {
        Api::Anthropic => {
            if v["stop_reason"] == "max_tokens" {
                return Err(Failure::Cut(usage));
            }
            if v["stop_reason"] != "end_turn" {
                return Err(Failure::Unusable(usage));
            }
            let text = v["content"].as_array().and_then(|c| c.iter().find(|b| b["type"] == "text")).and_then(|b| b["text"].as_str());
            text.map(tokens).ok_or(Failure::Unusable(usage))
        }
        Api::OpenAi => {
            let output = v["output"].as_array().map(Vec::as_slice).unwrap_or_default();
            let refused = output.iter().filter_map(|o| o["content"].as_array()).flatten().any(|c| c["type"] == "refusal");
            if !refused && v["status"] == "incomplete" && v["incomplete_details"]["reason"] == "max_output_tokens" {
                return Err(Failure::Cut(usage));
            }
            if v["status"] != "completed" || refused {
                return Err(Failure::Unusable(usage));
            }
            let message = output.iter().find(|o| o["type"] == "message").and_then(|m| m["content"].as_array());
            let text = message.and_then(|c| c.iter().find(|x| x["type"] == "output_text")).and_then(|x| x["text"].as_str());
            text.map(tokens).ok_or(Failure::Unusable(usage))
        }
    }
}
