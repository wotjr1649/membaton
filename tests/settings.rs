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
    // 0002 section 1: except `summarizer.backends`, which holds the list error instead of its default
    let want = Settings { summarizer: SummarizerSettings { backends: Err(LIST_FILE), ..Default::default() }, ..Settings::default() };
    assert_eq!(l.settings, want);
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
fn a_null_value_is_the_key_s_default_without_an_error() {
    let d = TempDir::new("set");
    put(&d, br#"{"daemon": {"port": null}, "git": {"path": null}, "summarizer": {"codex_path": null, "claude_path": null}, "retention": {"checkpoint": "5d"}}"#);
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.warnings.is_empty() && l.prune_allowed(), "{:?} {:?}", l.errors, l.warnings);
    let def = Settings::default();
    assert_eq!((l.settings.daemon_port, &l.settings.git_path, &l.settings.summarizer.codex_path, &l.settings.summarizer.claude_path), (def.daemon_port, &def.git_path, &def.summarizer.codex_path, &def.summarizer.claude_path));
    assert_eq!(l.settings.retention_checkpoint, days(5), "other keys still load");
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
fn summarizer_keys_defaults_ranges_and_the_per_backend_model_and_effort() {
    let d = TempDir::new("set");
    let s = load(d.path(), &no_env).settings.summarizer;
    assert_eq!((s.backends.clone(), s.cross_vendor, s.idle_minutes, s.daily_calls, s.timeout_seconds), (Ok(vec![]), false, 5, 200, 120));
    let defaults: Vec<(&str, &str)> = BACKENDS.iter().map(|b| (s.model(b), s.effort(b))).collect();
    assert_eq!(defaults, [("gpt-6-luna", "low"), ("haiku", "low"), ("claude-haiku-5-5", "low"), ("gpt-6-luna", "low")]);
    assert_eq!((&s.codex_path, &s.claude_path), (&None, &None));
    for (k, v) in [
        ("summarizer.backends", r#"["ollama"]"#),
        ("summarizer.backends", "codex"),
        ("summarizer.anthropic.effort", "high"),
        ("summarizer.idle_minutes", "0"),
        ("summarizer.idle_minutes", "1441"),
        ("summarizer.timeout_seconds", "9"),
        ("summarizer.timeout_seconds", "601"),
        ("summarizer.codex_path", "C:\\x\\codex.cmd"),
    ] {
        assert!(set(d.path(), k, v).is_err(), "{k}={v}");
    }
    for (k, v) in [
        ("summarizer.backends", r#"["claude"]"#),
        ("summarizer.idle_minutes", "1440"),
        ("summarizer.daily_calls", "0"),
        ("summarizer.timeout_seconds", "10"),
        ("summarizer.claude_path", "C:\\x\\claude.exe"),
        ("summarizer.claude.model", "sonnet"),
    ] {
        set(d.path(), k, v).unwrap_or_else(|e| panic!("{k}={v}: {e}"));
    }
    let s = load(d.path(), &no_env).settings.summarizer;
    assert_eq!((s.list(), s.model("claude"), s.model("codex")), (&["claude".to_string()][..], "sonnet", "gpt-6-luna"));
    assert_eq!((s.idle_minutes, s.daily_calls, s.timeout_seconds), (1440, 0, 10));
    // each backend's own model; effort none only for the API backends, which have the key; the plan backends run at low
    put(&d, br#"{"summarizer": {"codex": {"model": "m1"}, "openai": {"model": "m4", "effort": "none"}, "anthropic.effort": "none", "codex.effort": "none"}}"#);
    let l = load(d.path(), &no_env);
    let s = &l.settings.summarizer;
    assert_eq!((s.model("codex"), s.model("openai"), s.model("anthropic")), ("m1", "m4", "claude-haiku-5-5"));
    assert_eq!((s.effort("codex"), s.effort("claude"), s.effort("anthropic"), s.effort("openai")), ("low", "low", "none", "none"));
    assert!(l.errors.is_empty(), "{:?}", l.errors);
    assert_eq!(l.warnings, ["unknown key summarizer.codex.effort"]);
}

#[test]
fn the_removed_summarizer_keys_only_warn() {
    let d = TempDir::new("set");
    put(&d, br#"{"summarizer": {"backend": "codex", "model": "x", "effort": "none"}}"#);
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.prune_allowed(), "{:?}", l.errors);
    assert_eq!(l.warnings, ["unknown key summarizer.backend", "unknown key summarizer.effort", "unknown key summarizer.model"]);
    assert_eq!(l.settings.summarizer.backends, Ok(vec![]), "no alias: the list stays empty");
}

#[test]
fn every_list_error_reason_and_the_vendor_rule() {
    let d = TempDir::new("set");
    let list = |bytes: &[u8]| {
        put(&d, bytes);
        let l = load(d.path(), &no_env);
        assert_eq!(l.prune_allowed(), l.settings.summarizer.backends.is_ok(), "the list error stops prune");
        l.settings.summarizer.backends
    };
    // a missing file, or a file without the key: []
    assert_eq!(load(d.path(), &no_env).settings.summarizer.backends, Ok(vec![]));
    assert_eq!(list(br#"{"daemon": {"port": 41234}}"#), Ok(vec![]));
    // the file itself: not JSON, or not an object at the top
    assert_eq!(list(b"{ broken"), Err(LIST_FILE));
    assert_eq!(list(br#"["codex"]"#), Err(LIST_FILE));
    for bad in [&br#"{"summarizer": {"backends": "codex"}}"#[..], br#"{"summarizer": {"backends": [1]}}"#, br#"{"summarizer": {"backends": {"codex": 1}}}"#] {
        assert_eq!(list(bad), Err(LIST_NOT_NAMES), "{}", String::from_utf8_lossy(bad));
    }
    assert_eq!(list(br#"{"summarizer": {"backends": ["codex", "ollama"]}}"#), Err(LIST_UNKNOWN));
    assert_eq!(list(br#"{"summarizer": {"backends": ["claude", "anthropic", "claude"]}}"#), Err(LIST_TWICE));
    // one vendor needs no consent; both vendors need cross_vendor true, and a wrong cross_vendor counts as false
    let one = br#"{"summarizer": {"backends": ["claude", "anthropic"]}}"#;
    assert_eq!(list(one), Ok(vec!["claude".to_string(), "anthropic".to_string()]));
    assert_eq!(list(br#"{"summarizer": {"backends": ["codex", "openai"]}}"#), Ok(vec!["codex".to_string(), "openai".to_string()]));
    assert_eq!(list(br#"{"summarizer": {"backends": ["claude", "codex"]}}"#), Err(LIST_VENDORS));
    assert_eq!(list(br#"{"summarizer": {"backends": ["claude", "codex"], "cross_vendor": false}}"#), Err(LIST_VENDORS));
    assert_eq!(list(br#"{"summarizer": {"backends": ["claude", "codex"], "cross_vendor": "yes"}}"#), Err(LIST_VENDORS));
    assert_eq!(list(br#"{"summarizer": {"backends": ["claude", "codex"], "cross_vendor": true}}"#), Ok(vec!["claude".to_string(), "codex".to_string()]));
    assert_eq!((vendor("codex"), vendor("openai"), vendor("claude"), vendor("anthropic")), ("OpenAI", "OpenAI", "Anthropic", "Anthropic"));
    // a later valid value in the file wins over an earlier wrong one, as for any key
    assert_eq!(list(br#"{"summarizer": {"backends": ["x"]}, "summarizer.backends": ["openai"]}"#), Ok(vec!["openai".to_string()]));
    // the reasons are fixed texts: no value from the file
    for r in [LIST_FILE, LIST_NOT_NAMES, LIST_UNKNOWN, LIST_TWICE, LIST_VENDORS] {
        assert!(!r.contains("ollama") && !r.contains("yes"));
    }
}
