mod common;
use common::TempDir;
use membaton::settings::*;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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
    assert_eq!(names, ["settings.json", "settings.json.lock"]);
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

/// 0017 spec 2 (U102): every new policy number is a file-only setting with a default and validation.
#[test]
fn the_0017_keys_have_defaults_validation_and_are_file_only() {
    let d = TempDir::new("set");
    let s = load(d.path(), &no_env).settings;
    assert_eq!((s.standing_per_project, s.standing_per_session), (30, 3));
    assert_eq!((s.retention_standing_grace, s.stale_standing_review_after, s.stale_handoff_before_expiry), (days(90), days(180), days(7)));
    assert_eq!((s.retention_backup, s.retention_codex_logs), (days(30), days(14)));
    put(&d, br#"{"limits": {"standing_per_project": 2, "standing_per_session": 1}, "retention": {"standing_grace": "10d", "backup": "48h", "codex_logs": "1d"},
        "inject": {"stale": {"standing_review_after": "200d", "handoff_before_expiry": "3d"}}}"#);
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.warnings.is_empty() && l.prune_allowed(), "{:?} {:?}", l.errors, l.warnings);
    let s = &l.settings;
    assert_eq!((s.standing_per_project, s.standing_per_session), (2, 1));
    assert_eq!((s.retention_standing_grace, s.stale_standing_review_after, s.stale_handoff_before_expiry), (days(10), days(200), days(3)));
    assert_eq!((s.retention_backup, s.retention_codex_logs), (days(2), days(1)));
    // a wrong value: an error that stops prune, and the key behaves as its default
    for (key, bad) in [
        ("limits.standing_per_project", "0"),
        ("limits.standing_per_session", "\"3\""),
        ("retention.standing_grace", "\"off\""),
        ("retention.backup", "\"0d\""),
        ("retention.codex_logs", "14"),
        ("inject.stale.standing_review_after", "\"366d\""),
        ("inject.stale.handoff_before_expiry", "\"7w\""),
    ] {
        put(&d, format!("{{\"{key}\": {bad}}}").as_bytes());
        let l = load(d.path(), &no_env);
        assert!(!l.prune_allowed() && l.errors.len() == 1 && l.errors[0].starts_with(key), "{key}: {:?}", l.errors);
        assert_eq!(l.settings, Settings::default(), "{key}");
    }
    // file only: their environment variables change nothing
    std::fs::remove_file(settings_path(d.path())).unwrap();
    let new = ["limits.standing_per_project", "limits.standing_per_session", "retention.standing_grace", "retention.backup", "retention.codex_logs", "inject.stale.standing_review_after", "inject.stale.handoff_before_expiry"];
    let env = |n: &str| new.iter().any(|k| env_name(k) == n).then(|| if n.contains("LIMITS") { "9" } else { "2d" }.to_string());
    let l = load(d.path(), &env);
    assert!(l.errors.is_empty());
    assert_eq!(l.settings, Settings::default());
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

// ---- 0014 spec 8: one writer at a time ----

const BUSY: &str = "settings.json is being changed by another MemBaton command; try again";

/// A child process of the tests below (this test executable run again): with SET_KEY it sets that key 50 times
/// (SET_UNIT after each number); with SET_HOLD it holds the lock, writes "held", sleeps that many ms and exits.
#[test]
#[ignore = "a child process of the settings lock tests"]
fn settings_child() {
    let Some(home) = std::env::var_os("SET_HOME").map(PathBuf::from) else { return };
    if let Ok(ms) = std::env::var("SET_HOLD") {
        let _held = membaton::daemon::hold(&home.join("settings.json.lock")).unwrap().unwrap();
        std::fs::write(home.join("held"), "").unwrap();
        std::thread::sleep(Duration::from_millis(ms.parse().unwrap()));
        std::process::exit(0);
    }
    let (key, unit) = (std::env::var("SET_KEY").unwrap(), std::env::var("SET_UNIT").unwrap());
    for n in 1..=50 {
        // the other writer may take the lock back before each of this one's 50-ms retries for the whole 5 s
        // (the busy answer, file unchanged); only that answer is tried again
        while let Err(e) = set(&home, &key, &format!("{n}{unit}")) {
            assert_eq!(e, BUSY, "set {key} {n}");
        }
    }
}

fn child(home: &Path, vars: &[(&str, &str)]) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "settings_child", "--ignored", "--test-threads=1"])
        .env("SET_HOME", home)
        .envs(vars.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn json_of(home: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(settings_path(home)).unwrap()).unwrap()
}

#[test]
fn two_processes_setting_keys_at_once_keep_every_last_value() {
    let d = TempDir::new("set");
    set(d.path(), "metrics.enabled", "false").unwrap();
    let kids = [child(d.path(), &[("SET_KEY", "retention.checkpoint"), ("SET_UNIT", "h")]), child(d.path(), &[("SET_KEY", "retention.decision"), ("SET_UNIT", "d")])];
    for k in kids {
        let out = k.wait_with_output().unwrap();
        assert!(out.status.success(), "a writer failed: {}", String::from_utf8_lossy(&out.stdout));
    }
    assert_eq!(json_of(d.path()), serde_json::json!({"metrics": {"enabled": false}, "retention": {"checkpoint": "50h", "decision": "50d"}}));
    let mut names: Vec<_> = std::fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["settings.json", "settings.json.lock"], "no temporary file left");
}

#[test]
fn a_lock_held_past_5_seconds_gives_the_fixed_error_and_leaves_the_file() {
    let d = TempDir::new("set");
    set(d.path(), "metrics.enabled", "false").unwrap();
    let before = std::fs::read(settings_path(d.path())).unwrap();
    let held = membaton::daemon::hold(&d.path().join("settings.json.lock")).unwrap().unwrap();
    let t0 = Instant::now();
    assert_eq!(set(d.path(), "retention.grace", "3d"), Err(BUSY.to_string()));
    assert!((Duration::from_secs(5)..Duration::from_secs(10)).contains(&t0.elapsed()), "about 5 seconds");
    assert_eq!(std::fs::read(settings_path(d.path())).unwrap(), before);
    drop(held);
    set(d.path(), "retention.grace", "3d").unwrap();
}

#[test]
fn after_a_lock_holder_exits_or_is_killed_the_next_writer_proceeds() {
    for kill in [false, true] {
        let d = TempDir::new("set");
        let mut k = child(d.path(), &[("SET_HOLD", if kill { "60000" } else { "1000" })]);
        let t0 = Instant::now();
        while !d.path().join("held").exists() {
            assert!(t0.elapsed() < Duration::from_secs(30), "the holder started");
            std::thread::sleep(Duration::from_millis(20));
        }
        if kill {
            k.kill().unwrap();
        }
        let t1 = Instant::now();
        set(d.path(), "retention.grace", "3d").unwrap();
        assert!(t1.elapsed() < Duration::from_secs(5), "kill {kill}: proceeds once the holder is gone");
        assert!(k.wait().unwrap().success() != kill, "kill {kill}: the holder's exit");
        assert_eq!(json_of(d.path()), serde_json::json!({"retention": {"grace": "3d"}}));
    }
}

