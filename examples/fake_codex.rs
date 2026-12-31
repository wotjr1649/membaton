//! A fake `codex app-server` for the summarizer tests (spec section 16; plan "M3s tests", Backends): it speaks
//! the JSON-RPC subset plan check S1a recorded, one message per line on stdio. Tests copy it into a folder
//! of their own as `codex.exe` and script it with `fake_codex.json` there: one object for every launch, or an
//! array with one object per launch (the last repeats). Keys, all optional:
//! - `mcp_servers`: the effective `mcp_servers` object `config/read` reports; `store`: its
//!   `cli_auth_credentials_store` (default `file`);
//! - `instruction_sources`: what `thread/start` reports; `mcp_status`: the `mcpServerStatus/list` data (default: each
//!   configured server, with no tools and no server info, and none for an isolated thread);
//! - `isolated`: `false` leaves `isolatedDynamicTools` unconfirmed, as an older Codex does, `true` confirms it also
//!   unasked (default: confirmed when sent); `model_catalog_json`: the catalog path `config/read` names (default: none);
//! - `thread_id`: the id `thread/start` answers (default `thread-1`); `next_cursor`: the `nextCursor` of
//!   `mcpServerStatus/list` (default null);
//! - `first_start_error`: `{"message", "delay_ms"}`, a JSON-RPC error for the first `thread/start` only;
//!   `second_start_delay_ms`: the answer of the second one waits this long;
//! - `error`: a method answered with a JSON-RPC error (`message` optional); `exit_at_start`: exit with this code before reading anything;
//!   `hang_after`: stop reading stdin (while alive) after answering this method; `long_line`: write a line of this many
//!   bytes before answering `initialize`; `grandchild`: at start, start a copy of itself that inherits stdout and
//!   sleeps 120 s (its pid recorded); `flood`: after the `turn/start` answer, write notification lines of this many bytes
//!   until stdout breaks;
//! - `rate_limits_read`: the result of `account/rateLimits/read` (unsupported without it), after `rate_limits_read_delay_ms`;
//! - `before`: messages sent after the `turn/start` answer and before the default turn; `turn`: messages that
//!   replace the default turn (an agent message with `answer`, token usage, `turn/completed`). A message with `id`
//!   and `method` is a server request whose answer is read before going on; `{"hang": true}` waits until killed.
//!
//! It records its command line, folder, pid, environment variable names (values only of `CODEX_HOME`, `CODEX_SQLITE_HOME` and `PATH`)
//! and every message it receives in `fake_codex.log` there. It reads no other file, `auth.json` included.

use serde_json::{Value, json};
use std::io::{BufRead, Write};

const ANSWER: &str = r#"{"work":-1,"_rules":[{"quote":"","state":"turn"}],"skip":false,"goal":"fake goal","goal_done":false,"add":{"changed":["c"],"agreed":[{"quote":"","step":"","text":"w"}],"tried":["v"],"open":["o"],"next":["n"]},"remove":[],"items":[],"conflicts":[]}"#;

fn main() {
    if std::env::var_os("FAKE_SLEEPER").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(120));
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().to_path_buf();
    let counter = dir.join("fake_codex.n");
    let launch: usize = std::fs::read_to_string(&counter).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0) + 1;
    std::fs::write(&counter, launch.to_string()).unwrap();
    let all: Value = std::fs::read(dir.join("fake_codex.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(json!({}));
    let script = match all.as_array() {
        Some(a) if !a.is_empty() => a[(launch - 1).min(a.len() - 1)].clone(),
        _ => all,
    };
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("fake_codex.log")).unwrap();
    let mut names: Vec<String> = std::env::vars_os().map(|(k, _)| k.to_string_lossy().into_owned()).collect();
    names.sort();
    let grandchild = (script["grandchild"] == true).then(|| std::process::Command::new(&exe).env("FAKE_SLEEPER", "1").spawn().unwrap().id());
    let start = json!({
        "launch": launch, "pid": std::process::id(), "grandchild": grandchild,
        "argv": std::env::args().collect::<Vec<_>>(),
        "cwd": std::env::current_dir().unwrap().to_string_lossy(),
        "env_names": names,
        "codex_home": std::env::var("CODEX_HOME").ok(),
        "sqlite_home": std::env::var("CODEX_SQLITE_HOME").ok(),
        "path": std::env::var("PATH").ok(),
    });
    writeln!(log, "{start}").unwrap();
    if let Some(code) = script["exit_at_start"].as_i64() {
        std::process::exit(code as i32);
    }
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut out = std::io::stdout();
    let mut send = |v: &Value| {
        writeln!(out, "{v}").unwrap();
        out.flush().unwrap();
    };
    let (mut thread_starts, mut isolated) = (0, false);
    while let Some(Ok(line)) = lines.next() {
        let m: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        writeln!(log, "{}", json!({"recv": m})).unwrap();
        let (Some(method), Some(id)) = (m["method"].as_str(), m.get("id")) else { continue };
        if method == "thread/start" {
            thread_starts += 1;
            if let (1, Some(e)) = (thread_starts, script.get("first_start_error")) {
                std::thread::sleep(std::time::Duration::from_millis(e["delay_ms"].as_u64().unwrap_or(0)));
                send(&json!({"id": id, "error": {"code": -32603, "message": e["message"]}}));
                continue;
            }
            if thread_starts == 2 {
                std::thread::sleep(std::time::Duration::from_millis(script["second_start_delay_ms"].as_u64().unwrap_or(0)));
            }
            isolated = script["isolated"].as_bool().unwrap_or(m["params"]["isolatedDynamicTools"] == true);
        }
        if script["error"]["method"] == method {
            let message = script["error"]["message"].as_str().unwrap_or("scripted error");
            send(&json!({"id": id, "error": {"code": -32600, "message": message}}));
            continue;
        }
        let servers = script["mcp_servers"].as_object().cloned().unwrap_or_default();
        if let (Some(n), "initialize") = (script["long_line"].as_u64(), method) {
            send(&json!("x".repeat(n as usize)));
        }
        let result = match method {
            "initialize" => json!({"userAgent": "fake_codex/0"}),
            "config/read" => {
                let mut config = json!({"mcp_servers": servers, "cli_auth_credentials_store": script.get("store").cloned().unwrap_or(json!("file"))});
                if let Some(c) = script.get("model_catalog_json") {
                    config["model_catalog_json"] = c.clone();
                }
                json!({"config": config})
            }
            "thread/start" => {
                let id = script.get("thread_id").cloned().unwrap_or(json!("thread-1"));
                let mut r = json!({"thread": {"id": id}, "instructionSources": script.get("instruction_sources").cloned().unwrap_or(json!([]))});
                if isolated {
                    r["isolatedDynamicTools"] = json!(true);
                }
                r
            }
            "mcpServerStatus/list" => {
                let derived: Vec<Value> = servers.keys().filter(|_| !isolated).map(|n| json!({"name": n, "tools": {}, "serverInfo": null})).collect();
                json!({"data": script.get("mcp_status").cloned().unwrap_or(json!(derived)), "nextCursor": script["next_cursor"]})
            }
            "turn/start" => json!({"turn": {"id": "turn-1", "status": "inProgress", "items": []}}),
            // `rate_limits_read`: the result of the optional rate-limit read; without it the method is unsupported
            "account/rateLimits/read" if script.get("rate_limits_read").is_some() => {
                if let Some(ms) = script["rate_limits_read_delay_ms"].as_u64() {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
                script["rate_limits_read"].clone()
            }
            _ => {
                send(&json!({"id": id, "error": {"code": -32601, "message": "not supported"}}));
                continue;
            }
        };
        send(&json!({"id": id, "result": result}));
        if script["hang_after"] == method {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }
        if method != "turn/start" {
            continue;
        }
        if let Some(n) = script["flood"].as_u64() {
            let head = r#"{"method":"item/agentMessage/delta","params":{"delta":""#;
            let line = format!("{head}{}\"}}}}", "x".repeat(n as usize - head.len() - 4));
            let mut o = std::io::stdout();
            while writeln!(o, "{line}").is_ok() {}
            return;
        }
        // the check call asks for `changes` by its schema
        let check = m["params"]["outputSchema"]["properties"].get("changes").is_some();
        let answer = script["answer"].as_str().unwrap_or(if check { r#"{"changes":[]}"# } else { ANSWER });
        let params = |item: Value| json!({"threadId": "thread-1", "turnId": "turn-1", "item": item});
        let default = vec![
            json!({"method": "item/started", "params": params(json!({"type": "userMessage", "id": "i0", "content": []}))}),
            json!({"method": "item/completed", "params": params(json!({"type": "agentMessage", "id": "i1", "text": answer, "phase": "final_answer"}))}),
            json!({"method": "thread/tokenUsage/updated", "params": {"threadId": "thread-1", "turnId": "turn-1",
                "tokenUsage": {"total": {"inputTokens": 321, "cachedInputTokens": 300, "cacheWriteInputTokens": 0, "outputTokens": 45, "reasoningOutputTokens": 21}, "last": {"inputTokens": 321, "outputTokens": 45}}}}),
            json!({"method": "turn/completed", "params": {"threadId": "thread-1", "turn": {"id": "turn-1", "status": "completed", "items": []}}}),
        ];
        let before = script["before"].as_array().cloned().unwrap_or_default();
        let turn = script["turn"].as_array().cloned().unwrap_or(default);
        for msg in before.into_iter().chain(turn) {
            if msg["hang"] == true {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                }
            }
            send(&msg);
            if msg.get("id").is_some() && msg.get("method").is_some() {
                let reply = lines.next().and_then(Result::ok).and_then(|l| serde_json::from_str::<Value>(&l).ok()).unwrap_or(Value::Null);
                writeln!(log, "{}", json!({"recv": reply})).unwrap();
            }
        }
    }
}
