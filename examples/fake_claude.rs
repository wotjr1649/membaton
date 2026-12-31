//! A fake `claude -p` for the summarizer tests (spec section 16; plan "M3s tests", Backends). Tests copy it into a
//! folder of their own as `claude.exe` and script it with `fake_claude.json` there: one object for every launch, or an
//! array with one object per launch (the last repeats). Keys, all optional:
//! - `result`: the object written to stdout (default: a success whose `structured_output` is a checkpoint);
//!   `print`: a text written instead;
//! - `limits`: the `rate_limit_info` of an event line before the result, as `--output-format stream-json` prints it;
//! - `write_cred`: before answering, write a regular `.credentials.json` in `CLAUDE_CONFIG_DIR`, as Claude saving a
//!   login there would;
//! - `grandchild`: before answering, start a copy of itself that inherits stdout and sleeps 120 s (its pid recorded);
//!   `hang`: after answering, stay alive until killed.
//!
//! It records its command line, folder, environment variable names, the values of `CLAUDE_CONFIG_DIR`, `PATH`, `CLAUDE_CODE_MAX_OUTPUT_TOKENS` and the
//! test's `CLAUDE_CODE_OAUTH_TOKEN`, for each proxy variable whether it is the tests' marker (never its value), whether `.credentials.json` was in `CLAUDE_CONFIG_DIR` at launch (by
//! `symlink_metadata`, never opened), and its stdin in `fake_claude.log` there. It reads no other file.

use serde_json::{Value, json};
use std::io::{Read, Write};

fn main() {
    if std::env::var_os("FAKE_SLEEPER").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(120));
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().to_path_buf();
    let counter = dir.join("fake_claude.n");
    let launch: usize = std::fs::read_to_string(&counter).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0) + 1;
    std::fs::write(&counter, launch.to_string()).unwrap();
    let all: Value = std::fs::read(dir.join("fake_claude.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(json!({}));
    let script = match all.as_array() {
        Some(a) if !a.is_empty() => a[(launch - 1).min(a.len() - 1)].clone(),
        _ => all,
    };
    let mut stdin = String::new();
    std::io::stdin().read_to_string(&mut stdin).unwrap();
    let grandchild = (script["grandchild"] == true).then(|| std::process::Command::new(&exe).env("FAKE_SLEEPER", "1").spawn().unwrap().id());
    let cred = std::path::Path::new(&std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_default()).join(".credentials.json");
    let mut names: Vec<String> = std::env::vars_os().map(|(k, _)| k.to_string_lossy().into_owned()).collect();
    names.sort();
    let rec = json!({
        "launch": launch, "pid": std::process::id(), "grandchild": grandchild,
        "proxy": (["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"].map(|k| std::env::var(k).ok().map(|v| v == "http://proxy-marker.invalid:9" || v == "marker.invalid"))),
        "argv": std::env::args().collect::<Vec<_>>(),
        "cwd": std::env::current_dir().unwrap().to_string_lossy(),
        "env_names": names,
        "config_dir": std::env::var("CLAUDE_CONFIG_DIR").ok(),
        "path": std::env::var("PATH").ok(),
        "token": std::env::var("CLAUDE_CODE_OAUTH_TOKEN").ok(),
        "max_output": std::env::var("CLAUDE_CODE_MAX_OUTPUT_TOKENS").ok(),
        "cred_present": std::fs::symlink_metadata(&cred).is_ok(),
        "stdin": stdin,
    });
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("fake_claude.log")).unwrap();
    writeln!(log, "{rec}").unwrap();
    if script["write_cred"] == true {
        std::fs::write(&cred, "a separate login").unwrap();
    }
    let answer = json!({"work": -1, "_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": "fake goal", "goal_done": false, "add": {"changed": ["c"], "agreed": [{"quote": "", "step": "", "text": "w"}], "tried": ["v"], "open": ["o"], "next": ["n"]}, "remove": [], "items": [], "conflicts": []});
    // the check call asks for `changes` by its schema
    let check = std::env::args().skip_while(|a| a != "--json-schema").nth(1).is_some_and(|s| serde_json::from_str::<Value>(&s).is_ok_and(|s| s["properties"].get("changes").is_some()));
    let answer = if check { json!({"changes": []}) } else { answer };
    let ok = json!({"type": "result", "subtype": "success", "is_error": false, "structured_output": answer,
        "usage": {"input_tokens": 2, "cache_creation_input_tokens": 1764, "cache_read_input_tokens": 0, "output_tokens": 737}});
    let out = match (script["print"].as_str(), script.get("result")) {
        (Some(p), _) => p.to_string(),
        (None, Some(r)) => r.to_string(),
        (None, None) => ok.to_string(),
    };
    // the lines around the result in stream mode
    if std::env::args().any(|a| a == "stream-json") && script["print"].is_null() {
        println!("{}", json!({"type": "system", "subtype": "init"}));
        println!("{}", json!({"type": "assistant", "message": {"content": []}}));
        if let Some(info) = script.get("limits") {
            println!("{}", json!({"type": "rate_limit_event", "rate_limit_info": info}));
        }
        println!("{out}");
    } else {
        print!("{out}");
    }
    if script["hang"] == true {
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
}
