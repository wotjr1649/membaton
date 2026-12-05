mod common;
use common::TempDir;
use membaton::settings::*;
use std::time::Duration;

fn no_env(_: &str) -> Option<String> {
    None
}
fn days(d: u64) -> Duration {
    Duration::from_secs(d * 86_400)
}
fn put(dir: &TempDir, bytes: &[u8]) {
    std::fs::write(settings_path(dir.path()), bytes).unwrap();
}

#[test]
fn defaults_without_a_file() {
    let d = TempDir::new("set");
    let l = load(d.path(), &no_env);
    assert_eq!(l.settings, Settings::default());
    assert!(l.errors.is_empty() && l.prune_allowed());
    let s = l.settings;
    assert_eq!((s.retention_checkpoint, s.retention_decision, s.retention_grace), (days(30), days(90), days(7)));
    assert_eq!((s.session_start_max_tokens, s.session_start_decisions, s.session_start_other_worktrees), (1200, 15, 3));
    assert_eq!((s.prompt_delta_max_items, s.decisions_per_project, s.checkpoints_per_worktree), (3, 200, 300));
    assert_eq!((s.stale_reverify_after, s.stale_promote_before_expiry), (days(60), days(14)));
    assert_eq!((s.daemon_port, s.git_path, s.metrics_enabled), (None, None, true));
}

#[test]
fn sparse_storage_and_atomic_write() {
    let d = TempDir::new("set");
    set(d.path(), "retention.checkpoint", "12h").unwrap();
    let text = std::fs::read_to_string(settings_path(d.path())).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v, serde_json::json!({"retention": {"checkpoint": "12h"}}));
    set(d.path(), "daemon.port", "41234").unwrap();
    set(d.path(), "retention.checkpoint", "2d").unwrap(); // replaces the existing file
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(settings_path(d.path())).unwrap()).unwrap();
    assert_eq!(v, serde_json::json!({"retention": {"checkpoint": "2d"}, "daemon": {"port": 41234}}));
    // no temporary file is left behind
    let names: Vec<_> = std::fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(names, ["settings.json"]);
    let l = load(d.path(), &no_env);
    assert_eq!((l.settings.retention_checkpoint, l.settings.daemon_port), (days(2), Some(41234)));
    assert_eq!(l.settings.retention_decision, days(90)); // untouched keys keep their default
}

#[test]
fn set_rejects_bad_input_and_keeps_the_file() {
    let d = TempDir::new("set");
    set(d.path(), "metrics.enabled", "false").unwrap();
    let before = std::fs::read(settings_path(d.path())).unwrap();
    assert!(set(d.path(), "retention.grace", "off").is_err());
    assert!(set(d.path(), "no.such.key", "1").is_err());
    assert!(set(d.path(), "daemon.port", "70000").is_err());
    assert_eq!(std::fs::read(settings_path(d.path())).unwrap(), before);
    // a broken file is not overwritten
    put(&d, b"{ broken");
    assert!(set(d.path(), "retention.grace", "3d").is_err());
    assert_eq!(std::fs::read(settings_path(d.path())).unwrap(), b"{ broken");
}

#[test]
fn bom_is_allowed() {
    let d = TempDir::new("set");
    put(&d, b"\xEF\xBB\xBF{\"retention\": {\"decision\": \"10d\"}, \"$schema\": \"x\"}");
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.warnings.is_empty(), "{:?} {:?}", l.errors, l.warnings);
    assert_eq!(l.settings.retention_decision, days(10));
}

#[test]
fn duration_syntax() {
    assert_eq!(parse_duration("1h"), Some(Duration::from_secs(3600)));
    assert_eq!(parse_duration("24h"), Some(days(1)));
    assert_eq!(parse_duration("365d"), Some(days(365)));
    assert_eq!(parse_duration("8760h"), Some(days(365)));
    for bad in ["", "h", "d", "0h", "0d", "01h", "5", "5m", "5s", "1w", "-1d", "1.5d", " 1d", "1d ", "1D", "off", "10000h", "9999d", "366d", "8761h", "１d", "가d", "1가"] {
        assert_eq!(parse_duration(bad), None, "{bad:?}");
    }
}

#[test]
fn a_corrupt_file_stops_prune_and_keys_fall_back_to_defaults() {
    let d = TempDir::new("set");
    put(&d, b"{ not json");
    let l = load(d.path(), &no_env);
    assert_eq!(l.settings, Settings::default());
    assert!(!l.prune_allowed());
    assert!(l.errors[0].contains("invalid JSON"));

    // one wrong value: only that key is the default, prune stops, the others still apply
    put(&d, br#"{"retention": {"checkpoint": "soon", "decision": "120d"}, "inject": {"session_start": {"decisions": 4}}}"#);
    let l = load(d.path(), &no_env);
    assert!(!l.prune_allowed());
    assert_eq!(l.errors.len(), 1);
    assert!(l.errors[0].starts_with("retention.checkpoint"));
    assert_eq!(l.settings.retention_checkpoint, days(30));
    assert_eq!(l.settings.retention_decision, days(120));
    assert_eq!(l.settings.session_start_decisions, 4);

    put(&d, b"[1,2]");
    assert!(!load(d.path(), &no_env).prune_allowed());
    put(&d, br#"{"retention": 5}"#);
    assert!(!load(d.path(), &no_env).prune_allowed());
    put(&d, br#"{"git": {"path": 5}, "metrics": {"enabled": "yes"}}"#);
    assert_eq!(load(d.path(), &no_env).errors.len(), 2);
}

#[test]
fn unknown_keys_warn_without_stopping_prune() {
    let d = TempDir::new("set");
    put(&d, br#"{"retention": {"chekpoint": "5d"}}"#);
    let l = load(d.path(), &no_env);
    assert!(l.prune_allowed());
    assert_eq!(l.warnings, ["unknown key retention.chekpoint"]);
}

#[test]
fn environment_variable_name_rule() {
    assert_eq!(env_name("inject.prompt_delta.max_items"), "MEMBATON_INJECT__PROMPT_DELTA__MAX_ITEMS");
    assert_eq!(env_name("metrics.enabled"), "MEMBATON_METRICS__ENABLED");
}

#[test]
fn environment_overrides_the_file_for_yes_keys() {
    let d = TempDir::new("set");
    put(&d, br#"{"inject": {"prompt_delta": {"max_items": 5}}, "metrics": {"enabled": true}}"#);
    let env = |n: &str| match n {
        "MEMBATON_INJECT__PROMPT_DELTA__MAX_ITEMS" => Some("7".to_string()),
        "MEMBATON_METRICS__ENABLED" => Some("false".to_string()),
        "MEMBATON_INJECT__STALE__REVERIFY_AFTER" => Some("20d".to_string()),
        _ => None,
    };
    let l = load(d.path(), &env);
    assert!(l.errors.is_empty());
    assert_eq!(l.settings.prompt_delta_max_items, 7);
    assert!(!l.settings.metrics_enabled);
    assert_eq!(l.settings.stale_reverify_after, days(20));
}

#[test]
fn wrong_environment_value_is_an_error() {
    let d = TempDir::new("set");
    let env = |n: &str| (n == "MEMBATON_INJECT__SESSION_START__MAX_TOKENS").then(|| "lots".to_string());
    let l = load(d.path(), &env);
    assert!(!l.prune_allowed());
    assert_eq!(l.settings.session_start_max_tokens, 1200);
}

#[test]
fn environment_is_ignored_for_keys_marked_no() {
    let d = TempDir::new("set");
    put(&d, br#"{"retention": {"checkpoint": "40d"}}"#);
    // every key's variable is set; only the "Yes" keys may change
    let env = |n: &str| Some(if n.ends_with("ENABLED") { "false" } else if n.contains("PORT") || n.contains("MAX") || n.contains("DECISIONS") || n.contains("WORKTREES") || n.contains("ITEMS") { "9" } else { "1h" }.to_string());
    let l = load(d.path(), &env);
    assert_eq!(l.settings.retention_checkpoint, days(40));
    assert_eq!(l.settings.retention_decision, days(90));
    assert_eq!(l.settings.retention_grace, days(7));
    assert_eq!((l.settings.decisions_per_project, l.settings.checkpoints_per_worktree), (200, 300));
    assert_eq!((l.settings.daemon_port, l.settings.git_path.clone()), (None, None));
    // the Yes keys did change
    assert_eq!(l.settings.session_start_max_tokens, 9);
    assert_eq!(l.settings.stale_reverify_after, Duration::from_secs(3600));
    assert!(!l.settings.metrics_enabled);
}

#[test]
fn summarizer_keys_defaults_ranges_and_the_effort_rule() {
    let d = TempDir::new("set");
    let s = load(d.path(), &no_env).settings.summarizer;
    assert_eq!((s.backend.as_str(), s.effort.as_str(), s.idle_minutes, s.daily_calls, s.timeout_seconds), ("none", "low", 5, 200, 120));
    assert_eq!((s.model(), &s.codex_path, &s.claude_path), ("", &None, &None));
    for (k, v) in [("summarizer.backend", "ollama"), ("summarizer.effort", "high"), ("summarizer.idle_minutes", "0"), ("summarizer.idle_minutes", "1441"), ("summarizer.timeout_seconds", "9"), ("summarizer.timeout_seconds", "601"), ("summarizer.codex_path", "C:\\x\\codex.cmd")] {
        assert!(set(d.path(), k, v).is_err(), "{k}={v}");
    }
    for (k, v) in [("summarizer.backend", "claude"), ("summarizer.idle_minutes", "1440"), ("summarizer.daily_calls", "0"), ("summarizer.timeout_seconds", "10"), ("summarizer.claude_path", "C:\\x\\claude.exe")] {
        set(d.path(), k, v).unwrap_or_else(|e| panic!("{k}={v}: {e}"));
    }
    let s = load(d.path(), &no_env).settings.summarizer;
    assert_eq!((s.model(), s.idle_minutes, s.daily_calls, s.timeout_seconds), ("haiku", 1440, 0, 10));
    // effort none is for the API backends only: with a plan backend it is an error and low is used
    put(&d, br#"{"summarizer": {"backend": "codex", "effort": "none"}}"#);
    let l = load(d.path(), &no_env);
    assert_eq!(l.settings.summarizer.effort, "low");
    assert!(l.errors.iter().any(|e| e.contains("summarizer.effort")), "{:?}", l.errors);
    put(&d, br#"{"summarizer": {"backend": "openai", "effort": "none"}}"#);
    let l = load(d.path(), &no_env);
    assert_eq!((l.settings.summarizer.effort.as_str(), l.settings.summarizer.model()), ("none", "gpt-6-luna"));
    assert!(l.errors.is_empty(), "{:?}", l.errors);
}
