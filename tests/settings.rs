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
    assert_eq!((s.prompt_delta_max_items, s.decisions_per_project, s.checkpoints_per_worktree), (3, Cap::Off, Cap::Off));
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
    // 0018 spec 2: a file that cannot be read hides the caps, so none of them is unlimited or its default (they are `Invalid`)
    // 0017 spec 2: and the standing policy is invalid with its session cap, so no admission can fall back to a default
    let want = Settings {
        decisions_per_project: Cap::Invalid,
        checkpoints_per_worktree: Cap::Invalid,
        standing_per_session: Cap::Invalid,
        standing_policy_invalid: true,
        summarizer: SummarizerSettings { backends: Err(LIST_FILE), daily_calls: Cap::Invalid, ..Default::default() },
        ..Settings::default()
    };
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
    assert_eq!((l.settings.decisions_per_project, l.settings.checkpoints_per_worktree), (Cap::Off, Cap::Off));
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
    assert_eq!((s.backends.clone(), s.cross_vendor, s.idle_minutes, s.daily_calls, s.timeout_seconds), (Ok(vec![]), false, 5, Cap::Off, 120));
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
    assert_eq!((s.idle_minutes, s.daily_calls, s.timeout_seconds), (1440, Cap::Limit(0), 10));
    // each backend's own model; effort none for the API backends and codex (the catalog decides what codex may run); claude runs at low
    put(&d, br#"{"summarizer": {"codex": {"model": "m1"}, "openai": {"model": "m4", "effort": "none"}, "anthropic.effort": "none", "codex.effort": "none"}}"#);
    let l = load(d.path(), &no_env);
    let s = &l.settings.summarizer;
    assert_eq!((s.model("codex"), s.model("openai"), s.model("anthropic")), ("m1", "m4", "claude-haiku-5-5"));
    assert_eq!((s.effort("codex"), s.effort("claude"), s.effort("anthropic"), s.effort("openai")), ("none", "low", "none", "none"));
    assert!(l.errors.is_empty() && l.warnings.is_empty(), "{:?} {:?}", l.errors, l.warnings);
    set(d.path(), "summarizer.codex.effort", "xhigh").unwrap();
    assert!(set(d.path(), "summarizer.codex.effort", "").is_err());
    assert!(set(d.path(), "summarizer.codex.effort", "5").is_ok(), "the writer cannot know the catalog: any non-empty word is stored");
}

/// A wrong Codex model or effort, or a parent that is no object, is neither its default nor guessed: the value turns empty, so the
/// Codex setup check refuses it before any call (U163); null is the default.
#[test]
fn a_wrong_codex_pair_never_falls_back_to_its_defaults() {
    let d = TempDir::new("set");
    let pair = |body: &str| {
        put(&d, body.as_bytes());
        let l = load(d.path(), &no_env);
        let s = l.settings.summarizer;
        (s.model("codex").to_string(), s.effort("codex").to_string(), l.errors.len())
    };
    let g = |m: &str, e: &str, n| (m.to_string(), e.to_string(), n);
    assert_eq!(pair(r#"{"summarizer": {"codex": {"effort": null, "model": null}}}"#), g("gpt-6-luna", "low", 0));
    assert_eq!(pair(r#"{"summarizer": {"codex": {"effort": 5}}}"#), g("gpt-6-luna", "", 1));
    assert_eq!(pair(r#"{"summarizer.codex.effort": ""}"#), g("gpt-6-luna", "", 1));
    assert_eq!(pair(r#"{"summarizer": {"codex": {"model": 5, "effort": "none"}}}"#), g("", "none", 1));
    assert_eq!(pair(r#"{"summarizer": {"codex": 5}}"#), g("", "", 1));
    // an explicit child wins over a malformed parent wherever the parent stands in the file
    assert_eq!(pair(r#"{"summarizer": {"codex": 5}, "summarizer.codex.effort": "none"}"#), g("", "none", 1));
}

/// Only the Codex log age stays deferred: 0017 P2 activates the other ten keys of the seven-key regression, and
/// `retention.codex_logs` waits for the P7 source check (Codex caps its own logs, so no unconditional key).
const DEFERRED: [&str; 1] = ["retention.codex_logs"];

/// The eleven keys 0017 P2 turned into typed, file-only settings.
const STANDING: [&str; 11] = [
    "limits.standing_per_project",
    "limits.standing_per_session",
    "limits.standing_per_project_window",
    "limits.standing_window",
    "limits.standing_quote_text_max",
    "limits.standing_repeat_sessions",
    "limits.standing_repeat_gap",
    "retention.standing_grace",
    "retention.backup",
    "inject.stale.standing_review_after",
    "inject.stale.handoff_before_expiry",
];

/// 0018 spec 1 as 0017 P2 amends it: a deferred key is an unknown key (a warning, never an error, no typed value, kept by
/// unrelated edits) and every previously released stale key stays. The audited keys are no longer unknown.
#[test]
fn the_deferred_key_is_an_unknown_key_that_the_file_keeps_and_the_audited_keys_are_typed() {
    let d = TempDir::new("set");
    assert!(keys().all(|k| !DEFERRED.contains(&k)), "no validation entry");
    for k in STANDING.iter().chain(&["inject.stale.reverify_after", "inject.stale.promote_before_expiry", "retention.grace"]) {
        assert!(keys().any(|x| x == *k), "{k} is typed");
    }
    // any value, even one the old validation rejected, only warns; the typed settings are the defaults
    let body = br#"{"retention": {"codex_logs": 14}, "inject": {"stale": {"reverify_after": "20d"}}, "extra": {"note": [1, 2]}}"#;
    put(&d, body);
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.prune_allowed(), "{:?}", l.errors);
    let mut got = l.warnings.clone();
    got.sort();
    assert_eq!(got, ["unknown key extra.note", "unknown key retention.codex_logs"]);
    assert_eq!(l.settings, Settings { stale_reverify_after: days(20), ..Settings::default() });
    // file only: its variable changes nothing
    let env = |n: &str| (n == env_name("retention.codex_logs")).then(|| "2d".to_string());
    assert_eq!(load(d.path(), &env).settings, l.settings);
    // an edit of another key round trips the whole file, unknown keys included
    set(d.path(), "daemon.port", "41234").unwrap();
    let mut v: serde_json::Value = serde_json::from_slice(body).unwrap();
    v["daemon"] = serde_json::json!({"port": 41234});
    assert_eq!(json_of(d.path()), v);
    // the deferred key cannot be set through the settings writer
    for k in DEFERRED {
        assert!(set(d.path(), k, "1d").is_err(), "{k}");
    }
    assert_eq!(json_of(d.path()), v);
}

fn one(d: &TempDir, key: &str, value: &str) -> Loaded {
    let (a, b) = key.rsplit_once('.').unwrap();
    let (head, mid) = a.split_once('.').map_or((a, None), |(h, m)| (h, Some(m)));
    let leaf = format!("{{\"{b}\": {value}}}");
    let body = match mid {
        Some(m) => format!("{{\"{head}\": {{\"{m}\": {leaf}}}}}"),
        None => format!("{{\"{head}\": {leaf}}}"),
    };
    put(d, body.as_bytes());
    load(d.path(), &no_env)
}

/// 0017 spec 2: defaults, units and both edges of every new threshold; a wrong value is an error that stops prune, behaves as
/// the default for its key and, for an admission key, marks the standing policy invalid (never a fallback that admits).
#[test]
fn the_standing_keys_have_defaults_and_both_edges_of_every_bound() {
    let d = TempDir::new("set");
    let s = load(d.path(), &no_env).settings;
    assert_eq!((s.standing_per_project, s.standing_per_session, s.standing_per_project_window), (30, Cap::Off, 30));
    assert_eq!((s.standing_window, s.standing_quote_text_max, s.standing_repeat_sessions, s.standing_repeat_gap), (days(1), 2000, 2, days(1)));
    assert_eq!((s.retention_standing_grace, s.stale_standing_review_after, s.stale_handoff_before_expiry, s.retention_backup), (days(90), days(180), days(7), days(30)));
    assert!(!s.standing_policy_invalid);
    let hours = |h: u64| Duration::from_secs(h * 3600);
    // (key, accepted values with their typed result, rejected values); each rejected one is an error naming the key
    type Check = Box<dyn Fn(&Settings) -> bool>;
    let ok: Vec<(&str, &str, Check)> = vec![
        ("limits.standing_per_project", "1", Box::new(|s| s.standing_per_project == 1)),
        ("limits.standing_per_project", "4294967295", Box::new(|s| s.standing_per_project == u32::MAX)),
        ("limits.standing_per_session", "\"off\"", Box::new(|s| s.standing_per_session == Cap::Off)),
        ("limits.standing_per_session", "1", Box::new(|s| s.standing_per_session == Cap::Limit(1))),
        ("limits.standing_per_session", "4294967295", Box::new(|s| s.standing_per_session == Cap::Limit(u32::MAX))),
        ("limits.standing_per_project_window", "1", Box::new(|s| s.standing_per_project_window == 1)),
        ("limits.standing_per_project_window", "4294967295", Box::new(|s| s.standing_per_project_window == u32::MAX)),
        ("limits.standing_window", "\"1h\"", Box::new(move |s| s.standing_window == hours(1))),
        ("limits.standing_window", "\"720h\"", Box::new(move |s| s.standing_window == hours(720))),
        ("limits.standing_window", "\"30d\"", Box::new(move |s| s.standing_window == hours(720))),
        ("limits.standing_quote_text_max", "1", Box::new(|s| s.standing_quote_text_max == 1)),
        ("limits.standing_quote_text_max", "4294967295", Box::new(|s| s.standing_quote_text_max == u32::MAX)),
        ("limits.standing_repeat_sessions", "2", Box::new(|s| s.standing_repeat_sessions == 2)),
        ("limits.standing_repeat_sessions", "4294967295", Box::new(|s| s.standing_repeat_sessions == u32::MAX)),
        ("limits.standing_repeat_gap", "\"1h\"", Box::new(move |s| s.standing_repeat_gap == hours(1))),
        ("limits.standing_repeat_gap", "\"365d\"", Box::new(|s| s.standing_repeat_gap == days(365))),
        ("retention.standing_grace", "\"1h\"", Box::new(move |s| s.retention_standing_grace == hours(1))),
        ("retention.standing_grace", "\"365d\"", Box::new(|s| s.retention_standing_grace == days(365))),
        ("retention.backup", "\"1h\"", Box::new(move |s| s.retention_backup == hours(1))),
        ("retention.backup", "\"365d\"", Box::new(|s| s.retention_backup == days(365))),
        ("inject.stale.standing_review_after", "\"1h\"", Box::new(move |s| s.stale_standing_review_after == hours(1))),
        ("inject.stale.standing_review_after", "\"365d\"", Box::new(|s| s.stale_standing_review_after == days(365))),
        ("inject.stale.handoff_before_expiry", "\"1h\"", Box::new(move |s| s.stale_handoff_before_expiry == hours(1))),
        ("inject.stale.handoff_before_expiry", "\"365d\"", Box::new(|s| s.stale_handoff_before_expiry == days(365))),
    ];
    for (key, v, test) in &ok {
        let l = one(&d, key, v);
        assert!(l.errors.is_empty() && l.warnings.is_empty() && l.prune_allowed() && !l.settings.standing_policy_invalid, "{key}={v}: {:?} {:?}", l.errors, l.warnings);
        assert!(test(&l.settings), "{key}={v}");
    }
    let counts = ["limits.standing_per_project", "limits.standing_per_project_window", "limits.standing_quote_text_max"];
    let durations = ["retention.standing_grace", "retention.backup", "inject.stale.standing_review_after", "inject.stale.handoff_before_expiry", "limits.standing_repeat_gap"];
    let mut bad: Vec<(&str, &str)> = vec![
        ("limits.standing_per_project", "\"off\""),
        ("limits.standing_per_session", "0"),
        ("limits.standing_per_session", "\"OFF\""),
        ("limits.standing_per_session", "4294967296"),
        ("limits.standing_window", "\"721h\""),
        ("limits.standing_window", "\"31d\""),
        ("limits.standing_window", "\"0h\""),
        ("limits.standing_window", "\"off\""),
        ("limits.standing_window", "30"),
        ("limits.standing_repeat_sessions", "1"),
        ("limits.standing_repeat_sessions", "0"),
        ("limits.standing_repeat_sessions", "4294967296"),
        ("limits.standing_repeat_sessions", "\"2\""),
    ];
    for k in counts {
        bad.extend([(k, "0"), (k, "4294967296"), (k, "-1"), (k, "1.5"), (k, "\"3\"")]);
    }
    for k in durations {
        bad.extend([(k, "\"0d\""), (k, "\"366d\""), (k, "\"8761h\""), (k, "\"off\""), (k, "\"7w\""), (k, "7")]);
    }
    for (key, v) in bad {
        let l = one(&d, key, v);
        assert!(!l.prune_allowed() && l.errors.len() == 1 && l.errors[0].starts_with(key), "{key}={v}: {:?}", l.errors);
        let admission = key.starts_with("limits.");
        assert_eq!(l.settings.standing_policy_invalid, admission, "{key}={v}");
        // the key behaves as its default (a session cap that is wrong is Invalid, never Off), everything else is untouched
        let want = Settings { standing_policy_invalid: admission, standing_per_session: if key == "limits.standing_per_session" { Cap::Invalid } else { Cap::Off }, ..Settings::default() };
        assert_eq!(l.settings, want, "{key}={v}");
    }
}

/// A missing or null key is its default; a parent that is no object, a file that cannot be read and a top level that is no object
/// invalidate the standing policy and the session cap; a limit written before 0017 stays as the user wrote it.
#[test]
fn a_hidden_standing_policy_is_invalid_and_null_or_missing_is_the_default() {
    let d = TempDir::new("set");
    put(&d, br#"{"limits": {"standing_per_session": null, "standing_per_project": null, "standing_window": null}, "retention": {"backup": null}}"#);
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.warnings.is_empty(), "{:?}", l.errors);
    assert_eq!(l.settings, Settings::default());
    for body in [&br#"{"limits": 5}"#[..], br#"{"limits": "x"}"#, b"{broken", b"[1]"] {
        put(&d, body);
        let l = load(d.path(), &no_env);
        assert!(!l.prune_allowed() && l.settings.standing_policy_invalid && l.settings.standing_per_session == Cap::Invalid, "{}", String::from_utf8_lossy(body));
        assert!(!l.settings.standing_per_session.allows(0));
    }
    // a wrong retention or inject parent stops prune but only the admission keys invalidate the policy
    put(&d, br#"{"retention": 5}"#);
    let l = load(d.path(), &no_env);
    assert!(!l.prune_allowed() && !l.settings.standing_policy_invalid);
    // numbers written before 0017 stay limits
    put(&d, br#"{"limits": {"decisions_per_project": 200, "checkpoints_per_worktree": 300}, "inject": {"stale": {"reverify_after": "60d"}}}"#);
    let l = load(d.path(), &no_env);
    assert_eq!((l.settings.decisions_per_project, l.settings.checkpoints_per_worktree, l.settings.stale_reverify_after), (Cap::Limit(200), Cap::Limit(300), days(60)));
    assert!(l.errors.is_empty() && !l.settings.standing_policy_invalid);
}

/// The example file written by setup names every newly activated key at its default (a key missing there would still pass a
/// default-equality check), has no `retention.codex_logs`, and loaded as settings gives exactly the defaults.
#[test]
fn the_example_file_names_each_activated_key_at_its_default_and_leaves_the_deferred_key_out() {
    let ex = membaton::homefiles::example();
    let at = |key: &str| key.split('.').try_fold(&ex, |v, part| v.get(part)).cloned();
    let want = [
        ("limits.standing_per_project", serde_json::json!(30)),
        ("limits.standing_per_session", serde_json::Value::Null),
        ("limits.standing_per_project_window", serde_json::json!(30)),
        ("limits.standing_window", serde_json::json!("24h")),
        ("limits.standing_quote_text_max", serde_json::json!(2000)),
        ("limits.standing_repeat_sessions", serde_json::json!(2)),
        ("limits.standing_repeat_gap", serde_json::json!("24h")),
        ("retention.standing_grace", serde_json::json!("90d")),
        ("retention.backup", serde_json::json!("30d")),
        ("inject.stale.standing_review_after", serde_json::json!("180d")),
        ("inject.stale.handoff_before_expiry", serde_json::json!("7d")),
    ];
    assert_eq!(want.len(), STANDING.len());
    for (key, value) in want {
        assert!(STANDING.contains(&key), "{key} is one of the activated keys");
        assert_eq!(at(key), Some(value), "{key} in settings.example.json");
    }
    for key in DEFERRED {
        assert_eq!(at(key), None, "{key} is deferred and stays out of the example");
        assert!(!keys().any(|k| k == key));
    }
    let d = TempDir::new("set");
    std::fs::write(settings_path(d.path()), serde_json::to_string_pretty(&ex).unwrap()).unwrap();
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.warnings.is_empty(), "{:?} {:?}", l.errors, l.warnings);
    assert_eq!(l.settings.standing_per_session, Cap::Off);
    let mut s = l.settings;
    s.summarizer.models = Default::default();
    assert_eq!(s, Settings::default());
}

/// The new keys are file only: every variable is ignored, whatever its value, and the writer accepts each through its own check.
#[test]
fn the_standing_keys_ignore_the_environment_and_the_writer_validates_them() {
    let d = TempDir::new("set");
    let env = |n: &str| STANDING.iter().any(|k| env_name(k) == n).then(|| if n.contains("LIMITS") { "9" } else { "2d" }.to_string());
    let l = load(d.path(), &env);
    assert!(l.errors.is_empty());
    assert_eq!(l.settings, Settings::default());
    set(d.path(), "limits.standing_window", "30d").unwrap();
    set(d.path(), "limits.standing_per_session", "off").unwrap();
    assert!(set(d.path(), "limits.standing_window", "31d").is_err());
    assert!(set(d.path(), "limits.standing_repeat_sessions", "1").is_err());
    let l = load(d.path(), &no_env);
    assert_eq!((l.settings.standing_window, l.settings.standing_per_session), (days(30), Cap::Off));
}

/// 0018 spec 2 and 6: an explicit "off" is unlimited, a number is a cap, and the key omitted or null is the default, which is
/// off for all three caps since P5 (storage) joined P4 (daily calls).
#[test]
fn the_three_caps_take_off_or_a_number_and_default_to_off() {
    let d = TempDir::new("set");
    let l = load(d.path(), &no_env);
    assert_eq!((l.settings.summarizer.daily_calls, l.settings.decisions_per_project, l.settings.checkpoints_per_worktree), (Cap::Off, Cap::Off, Cap::Off));
    assert_eq!((DEFAULT_DAILY_CALLS, DEFAULT_DECISIONS_PER_PROJECT, DEFAULT_CHECKPOINTS_PER_WORKTREE), (Cap::Off, Cap::Off, Cap::Off));
    let caps = |s: &Settings| [s.summarizer.daily_calls, s.decisions_per_project, s.checkpoints_per_worktree];
    let keys3 = ["summarizer.daily_calls", "limits.decisions_per_project", "limits.checkpoints_per_worktree"];
    put(&d, br#"{"summarizer": {"daily_calls": "off"}, "limits": {"decisions_per_project": "off", "checkpoints_per_worktree": "off"}}"#);
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.warnings.is_empty() && l.prune_allowed(), "{:?}", l.errors);
    assert_eq!(caps(&l.settings), [Cap::Off; 3]);
    put(&d, br#"{"summarizer": {"daily_calls": 7}, "limits": {"decisions_per_project": 1, "checkpoints_per_worktree": 4294967295}}"#);
    assert_eq!(caps(&load(d.path(), &no_env).settings), [Cap::Limit(7), Cap::Limit(1), Cap::Limit(u32::MAX)]);
    // only the daily count permits zero (a pause)
    put(&d, br#"{"summarizer": {"daily_calls": 0}}"#);
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty());
    assert_eq!(l.settings.summarizer.daily_calls, Cap::Limit(0));
    // null is the key's default (settings.md): the default, no error
    put(&d, br#"{"summarizer": {"daily_calls": null}, "limits": {"decisions_per_project": null, "checkpoints_per_worktree": null}}"#);
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.warnings.is_empty());
    assert_eq!(l.settings, Settings::default());
    // an explicit old value is kept as it is
    put(&d, br#"{"summarizer": {"daily_calls": 200}, "limits": {"decisions_per_project": 200, "checkpoints_per_worktree": 300}}"#);
    assert_eq!(caps(&load(d.path(), &no_env).settings), [Cap::Limit(200), Cap::Limit(200), Cap::Limit(300)], "the old default written out stays a limit");
    // the settings writer stores "off" as the exact string and a number as a number, and keeps the rest of the file
    std::fs::remove_file(settings_path(d.path())).unwrap();
    set(d.path(), "metrics.enabled", "false").unwrap();
    for k in keys3 {
        set(d.path(), k, "off").unwrap();
    }
    assert_eq!(json_of(d.path()), serde_json::json!({"metrics": {"enabled": false}, "summarizer": {"daily_calls": "off"}, "limits": {"decisions_per_project": "off", "checkpoints_per_worktree": "off"}}));
    set(d.path(), "limits.checkpoints_per_worktree", "12").unwrap();
    assert_eq!(json_of(d.path())["limits"]["checkpoints_per_worktree"], serde_json::json!(12));
    set(d.path(), "summarizer.daily_calls", "0").unwrap();
    assert_eq!(caps(&load(d.path(), &no_env).settings), [Cap::Limit(0), Cap::Off, Cap::Limit(12)]);
    let before = std::fs::read(settings_path(d.path())).unwrap();
    for (k, v) in [("summarizer.daily_calls", "OFF"), ("limits.decisions_per_project", "0"), ("limits.checkpoints_per_worktree", "-1"), ("limits.decisions_per_project", "none")] {
        assert!(set(d.path(), k, v).is_err(), "{k}={v}");
    }
    assert_eq!(std::fs::read(settings_path(d.path())).unwrap(), before);
}

/// An invalid cap is never unlimited and never the default: it is its own state, and every caller fails safe.
#[test]
fn an_invalid_cap_is_reported_and_never_becomes_unlimited() {
    let d = TempDir::new("set");
    let bad: [&str; 14] = ["\"OFF\"", "\"Off\"", "\" off\"", "\"none\"", "\"5\"", "\"\"", "true", "-1", "1.5", "4294967296", "1e3", "[]", "{}", "[\"off\"]"];
    for (key, min0) in [("summarizer.daily_calls", false), ("limits.decisions_per_project", true), ("limits.checkpoints_per_worktree", true)] {
        let (a, b) = key.split_once('.').unwrap();
        let field = |s: &Settings| match key {
            "summarizer.daily_calls" => s.summarizer.daily_calls,
            "limits.decisions_per_project" => s.decisions_per_project,
            _ => s.checkpoints_per_worktree,
        };
        let mut values: Vec<&str> = bad.to_vec();
        if min0 {
            values.push("0");
        }
        for v in values {
            put(&d, format!("{{\"{a}\": {{\"{b}\": {v}}}}}").as_bytes());
            let l = load(d.path(), &no_env);
            assert_eq!(field(&l.settings), Cap::Invalid, "{key}={v}");
            assert!(!l.prune_allowed() && l.errors.len() == 1 && l.errors[0].starts_with(key), "{key}={v}: {:?}", l.errors);
        }
        // a dotted top-level key reads the same way
        put(&d, format!("{{\"{key}\": \"soon\"}}").as_bytes());
        assert_eq!(field(&load(d.path(), &no_env).settings), Cap::Invalid);
    }
    // the file itself malformed, whatever the malformation: every cap is invalid and the list error stops automatic calls
    let all = |s: &Settings| [s.summarizer.daily_calls, s.decisions_per_project, s.checkpoints_per_worktree];
    for root in [&b"{ not json"[..], b"", b"[1]", b"\"off\"", b"null", b"{\"limits\": {\"decisions_per_project\": \"off\"}"] {
        put(&d, root);
        let l = load(d.path(), &no_env);
        assert_eq!(all(&l.settings), [Cap::Invalid; 3], "{}", String::from_utf8_lossy(root));
        assert_eq!(l.settings.summarizer.backends, Err(LIST_FILE));
        assert!(!l.prune_allowed());
    }
    // a `summarizer` that is no object also holds the list error (never a guessed `[]`, which would drop pending work)
    for body in [r#"{"summarizer": 5}"#, r#"{"summarizer": null}"#, r#"{"summarizer": [1]}"#, r#"{"summarizer": "codex"}"#] {
        put(&d, body.as_bytes());
        let l = load(d.path(), &no_env);
        assert_eq!(l.settings.summarizer.backends, Err(LIST_PARENT), "{body}");
        assert_eq!(l.errors.len(), 1, "one error, not two: {:?}", l.errors);
    }
    put(&d, br#"{"summarizer": 5, "summarizer.backends": ["codex"]}"#);
    assert_eq!(load(d.path(), &no_env).settings.summarizer.backends, Ok(vec!["codex".to_string()]), "a later dotted list wins");
    // a parent that is not an object hides only its own caps; an object parent with a valid sibling is untouched
    for (body, want) in [
        (r#"{"limits": 5}"#, [Cap::Off, Cap::Invalid, Cap::Invalid]),
        (r#"{"limits": null}"#, [Cap::Off, Cap::Invalid, Cap::Invalid]),
        (r#"{"limits": "off"}"#, [Cap::Off, Cap::Invalid, Cap::Invalid]),
        (r#"{"summarizer": [1]}"#, [Cap::Invalid, Cap::Off, Cap::Off]),
        (r#"{"summarizer": null}"#, [Cap::Invalid, Cap::Off, Cap::Off]),
        (r#"{"summarizer": {"daily_calls": "off"}, "limits": {"decisions_per_project": "off", "checkpoints_per_worktree": "off"}}"#, [Cap::Off; 3]),
        // an explicit valid child keeps its value wherever the malformed group stands in the file (U114 keeps this protection)
        (r#"{"limits": 5, "limits.decisions_per_project": 7}"#, [Cap::Off, Cap::Limit(7), Cap::Invalid]),
    ] {
        put(&d, body.as_bytes());
        let l = load(d.path(), &no_env);
        assert_eq!(all(&l.settings), want, "{body}");
        assert_eq!(l.prune_allowed(), want == [Cap::Off; 3], "{body}");
    }
    // Cap::allows is the one comparison every caller uses
    for (cap, used, ok) in [(Cap::Off, i64::MAX, true), (Cap::Limit(3), 2, true), (Cap::Limit(3), 3, false), (Cap::Limit(0), 0, false), (Cap::Invalid, 0, false)] {
        assert_eq!(cap.allows(used), ok, "{cap:?} {used}");
    }
}

/// 0018 spec 2 (U102): every new policy number is a file-only setting with a default and validation.
#[test]
fn the_0018_policy_keys_have_defaults_ranges_and_are_file_only() {
    let d = TempDir::new("set");
    let l = load(d.path(), &no_env);
    let (s, z) = (&l.settings.summarizer, &l.settings);
    assert_eq!((s.session_calls_per_hour, s.breaker_failures), (20, 3));
    assert_eq!((s.breaker_first_minutes, s.breaker_second_minutes, s.breaker_later_minutes), (5, 15, 60));
    assert_eq!((s.stuck_retry_minutes, s.limit_retry_minutes), (360, 60));
    assert_eq!((s.open_turn_chars, s.open_turn_interval_minutes, s.open_turn_cap_percent), (10_000, 10, 80));
    assert_eq!((z.warn_checkpoints_per_worktree, z.warn_decisions_per_project, z.warn_database_mib), (10_000, 1000, 512));
    assert_eq!(z.warn_database_bytes(), 512 * 1024 * 1024);
    put(&d, br#"{"summarizer": {"session_calls_per_hour": 1, "breaker_failures": 9, "breaker_first_minutes": 1, "breaker_second_minutes": 1, "breaker_later_minutes": 525600,
        "stuck_retry_minutes": 2, "limit_retry_minutes": 3, "open_turn_chars": 4294967295, "open_turn_interval_minutes": 4, "open_turn_cap_percent": 100},
        "limits": {"warn_checkpoints_per_worktree": 5, "warn_decisions_per_project": 6, "warn_database_mib": 4294967295}}"#);
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.warnings.is_empty() && l.prune_allowed(), "{:?} {:?}", l.errors, l.warnings);
    let (s, z) = (&l.settings.summarizer, &l.settings);
    assert_eq!((s.session_calls_per_hour, s.breaker_failures, s.stuck_retry_minutes, s.limit_retry_minutes), (1, 9, 2, 3));
    assert_eq!((s.breaker_first_minutes, s.breaker_second_minutes, s.breaker_later_minutes), (1, 1, 525_600), "equal steps are allowed");
    assert_eq!((s.open_turn_chars, s.open_turn_interval_minutes, s.open_turn_cap_percent), (u32::MAX, 4, 100));
    assert_eq!((z.warn_checkpoints_per_worktree, z.warn_decisions_per_project, z.warn_database_mib), (5, 6, u32::MAX));
    assert_eq!(z.warn_database_bytes(), u64::from(u32::MAX) * 1024 * 1024, "widened before the multiplication");
    // each wrong value: an error that stops prune, and the key behaves as its default
    let keys: [(&str, &[&str]); 13] = [
        ("summarizer.session_calls_per_hour", &["0", "-1", "\"20\"", "1.5", "4294967296", "\"off\""]),
        ("summarizer.breaker_failures", &["0", "\"3\""]),
        ("summarizer.breaker_first_minutes", &["0", "525601", "\"5m\""]),
        ("summarizer.breaker_second_minutes", &["0", "525601", "true"]),
        ("summarizer.breaker_later_minutes", &["0", "525601", "-60"]),
        ("summarizer.stuck_retry_minutes", &["0", "525601", "1e2"]),
        ("summarizer.limit_retry_minutes", &["0", "525601", "[]"]),
        ("summarizer.open_turn_chars", &["0", "4294967296", "\"10000\""]),
        ("summarizer.open_turn_interval_minutes", &["0", "525601", "\"10\""]),
        ("summarizer.open_turn_cap_percent", &["0", "101", "80.5", "\"80%\""]),
        ("limits.warn_checkpoints_per_worktree", &["0", "4294967296", "\"off\""]),
        ("limits.warn_decisions_per_project", &["0", "-5", "\"off\""]),
        ("limits.warn_database_mib", &["0", "4294967296", "\"512\""]),
    ];
    for (key, values) in keys {
        for v in values {
            put(&d, format!("{{\"{key}\": {v}}}").as_bytes());
            let l = load(d.path(), &no_env);
            assert!(!l.prune_allowed() && l.errors.len() == 1 && l.errors[0].starts_with(key), "{key}={v}: {:?}", l.errors);
            assert_eq!(l.settings, Settings::default(), "{key}={v}");
        }
    }
    // the cooldown sequence may not decrease: an error on the later key, and the whole sequence is the defaults
    for (body, key) in [
        (r#"{"summarizer": {"breaker_first_minutes": 30}}"#, "summarizer.breaker_second_minutes"),
        (r#"{"summarizer": {"breaker_second_minutes": 61}}"#, "summarizer.breaker_later_minutes"),
        (r#"{"summarizer": {"breaker_first_minutes": 20, "breaker_second_minutes": 10, "breaker_later_minutes": 5}}"#, "summarizer.breaker_second_minutes"),
    ] {
        put(&d, body.as_bytes());
        let l = load(d.path(), &no_env);
        assert!(!l.prune_allowed() && l.errors.len() == 1 && l.errors[0].starts_with(key), "{body}: {:?}", l.errors);
        let s = &l.settings.summarizer;
        assert_eq!((s.breaker_first_minutes, s.breaker_second_minutes, s.breaker_later_minutes), (5, 15, 60), "{body}");
    }
    // file only: their environment variables change nothing
    std::fs::remove_file(settings_path(d.path())).unwrap();
    let all = ["summarizer.session_calls_per_hour", "summarizer.breaker_failures", "summarizer.breaker_first_minutes", "summarizer.breaker_second_minutes", "summarizer.breaker_later_minutes",
        "summarizer.stuck_retry_minutes", "summarizer.limit_retry_minutes", "summarizer.open_turn_chars", "summarizer.open_turn_interval_minutes", "summarizer.open_turn_cap_percent",
        "limits.warn_checkpoints_per_worktree", "limits.warn_decisions_per_project", "limits.warn_database_mib", "summarizer.daily_calls", "limits.decisions_per_project", "limits.checkpoints_per_worktree"];
    let env = |n: &str| all.iter().any(|k| env_name(k) == n).then(|| "9".to_string());
    let l = load(d.path(), &env);
    assert!(l.errors.is_empty());
    assert_eq!(l.settings, Settings::default());
    // the writer validates them like the loader
    set(d.path(), "summarizer.open_turn_cap_percent", "55").unwrap();
    assert!(set(d.path(), "summarizer.open_turn_cap_percent", "101").is_err());
    assert_eq!(load(d.path(), &no_env).settings.summarizer.open_turn_cap_percent, 55);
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

/// 0017 P3a (U114): the last occurrence in file order wins, whether it is nested or dotted.
fn limit(d: &TempDir) -> Cap {
    load(d.path(), &no_env).settings.decisions_per_project
}

#[test]
fn p3a_a_dotted_key_before_its_nested_equivalent_loses_to_it() {
    let d = TempDir::new("set");
    put(&d, br#"{"limits.decisions_per_project": 5, "limits": {"decisions_per_project": 3}}"#);
    assert_eq!(limit(&d), Cap::Limit(3));
}

#[test]
fn p3a_a_nested_key_before_its_dotted_equivalent_loses_to_it() {
    let d = TempDir::new("set");
    put(&d, br#"{"limits": {"decisions_per_project": 3}, "limits.decisions_per_project": 5}"#);
    assert_eq!(limit(&d), Cap::Limit(5));
}

#[test]
fn p3a_a_final_null_restores_the_default_not_the_earlier_value() {
    let d = TempDir::new("set");
    put(&d, br#"{"limits": {"decisions_per_project": 3}, "limits.decisions_per_project": null}"#);
    let l = load(d.path(), &no_env);
    assert_eq!(l.settings.decisions_per_project, Cap::Off);
    assert!(l.errors.is_empty(), "{:?}", l.errors);
}

#[test]
fn p3a_a_write_to_the_winning_nested_key_updates_it_and_keeps_the_order() {
    let d = TempDir::new("set");
    put(&d, br#"{"zeta": 1, "limits.decisions_per_project": 5, "limits": {"decisions_per_project": 3}, "alpha": 2}"#);
    set(d.path(), "limits.decisions_per_project", "7").unwrap();
    assert_eq!(limit(&d), Cap::Limit(7));
    let text = std::fs::read_to_string(settings_path(d.path())).unwrap();
    assert!(text.find("zeta").unwrap() < text.find("alpha").unwrap(), "{text}");
}

#[test]
fn p3a_an_unrelated_set_round_trips_a_mixed_order_file_without_changing_any_effective_value() {
    let d = TempDir::new("set");
    put(&d, br#"{"zeta": 1, "limits.decisions_per_project": 5, "limits": {"decisions_per_project": 3}, "alpha": [{"b": 1, "a": 2}]}"#);
    assert_eq!(limit(&d), Cap::Limit(3));
    set(d.path(), "daemon.port", "41234").unwrap();
    set(d.path(), "git.path", "C:\\git\\git.exe").unwrap();
    let l = load(d.path(), &no_env);
    assert_eq!((l.settings.decisions_per_project, l.settings.daemon_port), (Cap::Limit(3), Some(41234)), "{:?}", l.errors);
    let text = std::fs::read_to_string(settings_path(d.path())).unwrap();
    let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} missing in {text}"));
    assert!(at("\"zeta\"") < at("\"limits.decisions_per_project\"") && at("\"limits.decisions_per_project\"") < at("\"limits\":") && at("\"limits\":") < at("\"alpha\""), "{text}");
    assert!(at("\"b\": 1") < at("\"a\": 2"), "nested order inside unknown data: {text}");
    assert!(text.contains("5") && text.contains("3"), "both limit spellings are kept: {text}");
}

#[test]
fn p3a_a_write_to_the_winning_dotted_key_with_the_nested_one_first_takes_effect_after_a_restart() {
    for (body, want) in [
        (r#"{"limits": {"decisions_per_project": 3}, "limits.decisions_per_project": 5}"#, "7"),
        (r#"{"limits": {"decisions_per_project": 3}, "limits.decisions_per_project": null}"#, "off"),
    ] {
        let d = TempDir::new("set");
        put(&d, body.as_bytes());
        set(d.path(), "limits.decisions_per_project", want).unwrap();
        let expect = if want == "off" { Cap::Off } else { Cap::Limit(7) };
        assert_eq!(limit(&d), expect, "{body}");
        let text = std::fs::read_to_string(settings_path(d.path())).unwrap();
        assert!(text.find("\"limits\":").unwrap() < text.find("\"limits.decisions_per_project\"").unwrap(), "{text}");
        assert!(load(d.path(), &no_env).errors.is_empty());
    }
}

fn raw(d: &TempDir) -> String {
    std::fs::read_to_string(settings_path(d.path())).unwrap()
}

#[test]
fn p3a_a_malformed_group_keeps_hiding_its_other_keys_with_a_null_or_valid_dotted_child_in_either_order() {
    let caps = ["limits.decisions_per_project", "limits.checkpoints_per_worktree"];
    for body in [r#"{"limits": 5, "limits.decisions_per_project": null}"#, r#"{"limits.decisions_per_project": null, "limits": 5}"#] {
        let d = TempDir::new("set");
        put(&d, body.as_bytes());
        let l = load(d.path(), &no_env);
        assert_eq!((l.settings.decisions_per_project, l.settings.checkpoints_per_worktree), (Cap::Invalid, Cap::Invalid), "{body}");
        assert!(l.errors.iter().any(|e| e.starts_with("limits:")) && l.settings.standing_policy_invalid && !l.prune_allowed(), "{body}");
    }
    for body in [r#"{"limits": 5, "limits.decisions_per_project": 7}"#, r#"{"limits.decisions_per_project": 7, "limits": 5}"#] {
        let d = TempDir::new("set");
        put(&d, body.as_bytes());
        let l = load(d.path(), &no_env);
        assert_eq!((l.settings.decisions_per_project, l.settings.checkpoints_per_worktree), (Cap::Limit(7), Cap::Invalid), "{body} {caps:?}");
        assert!(l.errors.iter().any(|e| e.starts_with("limits:")) && l.settings.standing_policy_invalid, "{body}");
    }
    for body in [r#"{"summarizer": 5, "summarizer.backends": null}"#, r#"{"summarizer.backends": null, "summarizer": 5}"#] {
        let d = TempDir::new("set");
        put(&d, body.as_bytes());
        let s = load(d.path(), &no_env).settings.summarizer;
        assert_eq!((s.backends, s.daily_calls), (Err(LIST_PARENT), Cap::Invalid), "{body}");
    }
    for body in [r#"{"summarizer": 5, "summarizer.backends": ["codex"]}"#, r#"{"summarizer.backends": ["codex"], "summarizer": 5}"#] {
        let d = TempDir::new("set");
        put(&d, body.as_bytes());
        let l = load(d.path(), &no_env);
        assert_eq!((l.settings.summarizer.backends, l.settings.summarizer.daily_calls), (Ok(vec!["codex".to_string()]), Cap::Invalid), "{body}");
        assert!(l.errors.iter().any(|e| e.starts_with("summarizer:")), "{body}");
    }
}

#[test]
fn p3a_an_unrelated_set_never_turns_a_malformed_parent_into_a_valid_one() {
    for (body, key, value) in [
        (r#"{"summarizer": 5}"#, "summarizer.codex_path", "C:\\x\\codex.exe"),
        (r#"{"limits": 5, "alpha": 1}"#, "limits.standing_per_project", "3"),
        (r#"{"daemon": "x"}"#, "daemon.port", "41234"),
        (r#"{"summarizer": {"codex": 5}}"#, "summarizer.codex.model", "m"),
    ] {
        let d = TempDir::new("set");
        put(&d, body.as_bytes());
        let e = set(d.path(), key, value).unwrap_err();
        assert!(e.contains("is not an object of settings"), "{e}");
        assert_eq!(raw(&d), body, "the file stays as it was");
        assert!(!load(d.path(), &no_env).errors.is_empty(), "{body}");
    }
    // an explicit child that already wins is updated in place; the parent stays as it is and keeps hiding the rest
    let d = TempDir::new("set");
    put(&d, br#"{"summarizer": 5, "summarizer.codex_path": "C:\\a.exe"}"#);
    set(d.path(), "summarizer.codex_path", "C:\\b.exe").unwrap();
    let l = load(d.path(), &no_env);
    assert_eq!((l.settings.summarizer.codex_path.as_deref(), l.settings.summarizer.backends, l.settings.summarizer.daily_calls), (Some("C:\\b.exe"), Err(LIST_PARENT), Cap::Invalid));
    assert!(raw(&d).contains("\"summarizer\": 5"), "{}", raw(&d));
}

#[test]
fn p3a_a_repeated_member_keeps_only_its_last_whole_object_at_its_last_position() {
    let d = TempDir::new("set");
    put(&d, br#"{"retention": {"grace": "1d"}, "retention.checkpoint": "9d", "retention": {"checkpoint": "3d"}}"#);
    let s = load(d.path(), &no_env).settings;
    assert_eq!((s.retention_checkpoint, s.retention_grace), (days(3), days(7)));
    set(d.path(), "daemon.port", "41234").unwrap();
    let s = load(d.path(), &no_env).settings;
    assert_eq!((s.retention_checkpoint, s.retention_grace, s.daemon_port), (days(3), days(7), Some(41234)));
}

#[test]
fn p3a_an_object_with_an_empty_name_is_read_and_written_at_the_same_place() {
    let d = TempDir::new("set");
    put(&d, br#"{"limits": {"decisions_per_project": 4}, "": {"limits.decisions_per_project": 3}}"#);
    assert_eq!(limit(&d), Cap::Limit(3)); // the group named "" has always read as the top level
    set(d.path(), "limits.decisions_per_project", "7").unwrap();
    assert_eq!(limit(&d), Cap::Limit(7));
    assert!(raw(&d).contains("\"decisions_per_project\": 4"), "the earlier spelling is untouched: {}", raw(&d));
}

fn loaded(body: &str) -> Loaded {
    let d = TempDir::new("set");
    put(&d, body.as_bytes());
    load(d.path(), &no_env)
}

#[test]
fn p3a_only_the_winner_is_checked_so_an_overridden_bad_value_is_silent_and_a_bad_winner_never_recovers() {
    // overridden bad value: no error, no Invalid, prune stays allowed, the standing policy stays valid
    for body in [
        r#"{"limits": {"decisions_per_project": 0}, "limits.decisions_per_project": 5}"#,
        r#"{"limits.decisions_per_project": 0, "limits": {"decisions_per_project": 5}}"#,
    ] {
        let l = loaded(body);
        assert_eq!(l.settings.decisions_per_project, Cap::Limit(5), "{body}");
        assert!(l.errors.is_empty() && l.prune_allowed(), "{body}: {:?}", l.errors);
    }
    let l = loaded(r#"{"limits": {"standing_per_project": 0, "standing_per_session": "no"}, "limits.standing_per_project": 4, "limits.standing_per_session": "off"}"#);
    assert!(l.errors.is_empty() && !l.settings.standing_policy_invalid, "{:?}", l.errors);
    assert_eq!((l.settings.standing_per_project, l.settings.standing_per_session), (4, Cap::Off));
    // a bad winner: the key's error path, never the earlier good value
    let l = loaded(r#"{"limits": {"decisions_per_project": 5}, "limits.decisions_per_project": 0}"#);
    assert_eq!(l.settings.decisions_per_project, Cap::Invalid);
    assert!(l.errors.len() == 1 && !l.prune_allowed());
    let l = loaded(r#"{"limits.standing_per_project": 4, "limits": {"standing_per_project": 0}}"#);
    assert_eq!(l.settings.standing_per_project, Settings::default().standing_per_project, "a wrong ordinary key behaves as its default");
    assert!(l.settings.standing_policy_invalid && l.errors.len() == 1, "{:?}", l.errors);
    let l = loaded(r#"{"retention": {"checkpoint": "3d"}, "retention.checkpoint": "never"}"#);
    assert_eq!(l.settings.retention_checkpoint, days(30));
    assert!(!l.prune_allowed());
    let l = loaded(r#"{"retention.checkpoint": "never", "retention": {"checkpoint": "3d"}}"#);
    assert_eq!((l.settings.retention_checkpoint, l.errors.len()), (days(3), 0));
}

#[test]
fn p3a_the_backend_list_and_the_consent_follow_the_last_spelling_including_a_final_null() {
    let two = r#"["codex", "claude"]"#;
    for (body, ok) in [
        (format!(r#"{{"summarizer": {{"backends": {two}, "cross_vendor": true}}, "summarizer.cross_vendor": null}}"#), false),
        (format!(r#"{{"summarizer.cross_vendor": true, "summarizer": {{"backends": {two}, "cross_vendor": null}}}}"#), false),
        (format!(r#"{{"summarizer": {{"backends": {two}, "cross_vendor": null}}, "summarizer.cross_vendor": true}}"#), true),
        (format!(r#"{{"summarizer.cross_vendor": null, "summarizer": {{"backends": {two}, "cross_vendor": true}}}}"#), true),
    ] {
        let s = loaded(&body).settings.summarizer;
        assert_eq!(s.backends.is_ok(), ok, "{body}");
        if !ok {
            assert_eq!(s.backends, Err(LIST_VENDORS), "{body}");
        }
    }
    // the list: a final null is the empty list (an explicit opt-out), a bad winner is the list error, an overridden bad list is silent
    let l = loaded(r#"{"summarizer": {"backends": ["codex"]}, "summarizer.backends": null}"#);
    assert_eq!((l.settings.summarizer.backends, l.errors.len()), (Ok(vec![]), 0));
    let l = loaded(r#"{"summarizer.backends": ["nope"], "summarizer": {"backends": ["codex"]}}"#);
    assert_eq!((l.settings.summarizer.backends, l.errors.len()), (Ok(vec!["codex".to_string()]), 0));
    let l = loaded(r#"{"summarizer": {"backends": ["codex"]}, "summarizer.backends": ["nope"]}"#);
    assert_eq!((l.settings.summarizer.backends, l.errors.len()), (Err(LIST_UNKNOWN), 1));
    let l = loaded(r#"{"summarizer": {"backends": ["codex"]}, "summarizer.backends": ["codex", "codex"]}"#);
    assert_eq!(l.settings.summarizer.backends, Err(LIST_TWICE));
}

#[test]
fn p3a_relative_dotted_groups_in_the_middle_of_a_path_resolve_by_file_order() {
    let s = |b: &str| loaded(b).settings.summarizer;
    assert_eq!(s(r#"{"summarizer.codex": {"model": "a"}, "summarizer": {"codex": {"model": "b"}}}"#).model("codex"), "b");
    assert_eq!(s(r#"{"summarizer": {"codex": {"model": "b"}}, "summarizer.codex": {"model": "a"}}"#).model("codex"), "a");
    assert_eq!(s(r#"{"summarizer": {"codex.model": "b"}, "summarizer.codex.model": "a"}"#).model("codex"), "a");
    assert_eq!(s(r#"{"summarizer.codex.model": "a", "summarizer": {"codex.model": null}}"#).model("codex"), "gpt-6-luna");
    assert_eq!(s(r#"{"summarizer": {"anthropic.effort": "none"}, "summarizer.anthropic": {"effort": "low"}}"#).effort("anthropic"), "low");
    assert_eq!(s(r#"{"summarizer.anthropic": {"effort": "low"}, "summarizer": {"anthropic.effort": "none"}}"#).effort("anthropic"), "none");
    // a deeper repeated object keeps only its own last members
    assert_eq!(s(r#"{"summarizer": {"codex": {"model": "x"}}, "summarizer.openai.model": "o", "summarizer": {"claude": {"model": "c"}}}"#).models, [None, Some("c".into()), None, Some("o".into())]);
}

#[test]
fn p3a_environment_and_file_only_keys_after_resolution() {
    let d = TempDir::new("set");
    put(&d, br#"{"inject.session_start.max_tokens": 500, "inject": {"session_start": {"max_tokens": 700}}, "retention.backup": "2d", "retention": {"backup": "9d"}}"#);
    let l = load(d.path(), &no_env);
    assert_eq!((l.settings.session_start_max_tokens, l.settings.retention_backup), (700, days(9)));
    let env = |n: &str| match n {
        "MEMBATON_INJECT__SESSION_START__MAX_TOKENS" => Some("900".to_string()),
        "MEMBATON_RETENTION__BACKUP" => Some("1d".to_string()),
        _ => None,
    };
    let l = load(d.path(), &env);
    assert_eq!(l.settings.session_start_max_tokens, 900, "the environment still overrides a key that allows it");
    assert_eq!(l.settings.retention_backup, days(9), "a file-only key ignores the environment");
    assert!(l.errors.is_empty() && l.prune_allowed());
    // a winning null leaves the default for the environment to override only where allowed
    put(&d, br#"{"inject": {"session_start": {"max_tokens": 700}}, "inject.session_start.max_tokens": null, "retention": {"backup": "9d"}, "retention.backup": null}"#);
    let l = load(d.path(), &env);
    assert_eq!((l.settings.session_start_max_tokens, l.settings.retention_backup), (900, days(30)));
    let l = load(d.path(), &no_env);
    assert_eq!((l.settings.session_start_max_tokens, l.settings.retention_backup), (1200, days(30)));
}

#[test]
fn p3a_a_write_changes_only_settings_json_and_keeps_other_home_files_and_unknown_data() {
    let d = TempDir::new("set");
    let others: [(&str, &[u8]); 3] = [(".env", b"K=v\n"), ("token", b"t0k3n"), ("notes.txt", b"free text")];
    for (n, b) in others {
        std::fs::write(d.path().join(n), b).unwrap();
    }
    let body = "\u{feff}{\"zeta\": {\"b\": [1, 2.5, {\"y\": 1, \"x\": null}], \"a\": \"s\"}, \"limits.decisions_per_project\": 5, \"alpha\": true}";
    put(&d, body.as_bytes());
    set(d.path(), "retention.checkpoint", "2d").unwrap();
    for (n, b) in others {
        assert_eq!(std::fs::read(d.path().join(n)).unwrap(), b, "{n}");
    }
    let v: serde_json::Value = serde_json::from_str(&raw(&d)).unwrap();
    assert_eq!(v["zeta"], serde_json::json!({"b": [1, 2.5, {"y": 1, "x": null}], "a": "s"}));
    let text = raw(&d);
    let at = |s: &str| text.find(s).unwrap();
    assert!(at("\"b\"") < at("\"a\"") && at("\"y\"") < at("\"x\"") && at("\"zeta\"") < at("\"limits.decisions_per_project\"") && at("\"limits.decisions_per_project\"") < at("\"alpha\""), "{text}");
    assert!(!text.starts_with('\u{feff}') && at("\"retention\"") > at("\"alpha\""), "the new key goes last: {text}");
    assert_eq!(load(d.path(), &no_env).settings.retention_checkpoint, days(2));
}

#[test]
fn p3a_files_without_a_repeated_key_are_unchanged_by_the_resolution() {
    // the standalone behavior of published files: errors, warnings, hidden keys and null stay as they were
    let l = loaded(r#"{"retention": {"checkpoint": "x", "grace": "2d"}, "limits": {"decisions_per_project": "off"}, "unknown": 1, "$schema": "s", "summarizer": {"codex": {"model": null}}}"#);
    assert_eq!((l.settings.retention_grace, l.settings.decisions_per_project, l.settings.retention_checkpoint), (days(2), Cap::Off, days(30)));
    assert_eq!((l.errors.len(), l.warnings), (1, vec!["unknown key unknown".to_string()]));
    let l = loaded("not json");
    assert_eq!((l.settings.decisions_per_project, l.settings.summarizer.backends, l.settings.standing_policy_invalid), (Cap::Invalid, Err(LIST_FILE), true));
    let l = loaded(r#"{"limits": {"decisions_per_project": {}}}"#);
    assert_eq!((l.settings.decisions_per_project, l.errors.len()), (Cap::Invalid, 1));
}


#[test]
fn p4_the_stale_wait_limit_has_a_default_a_range_a_fallback_and_is_file_only() {
    let d = TempDir::new("set");
    assert_eq!(load(d.path(), &no_env).settings.summarizer.skip_after, Duration::from_secs(30 * 86_400));
    for (v, want) in [("1h", 3600), ("24h", 86_400), ("2d", 2 * 86_400), ("365d", 365 * 86_400), ("8760h", 8760 * 3600)] {
        put(&d, format!("{{\"summarizer\": {{\"skip_after\": \"{v}\"}}}}").as_bytes());
        let l = load(d.path(), &no_env);
        assert!(l.errors.is_empty() && l.warnings.is_empty(), "{v}: {:?} {:?}", l.errors, l.warnings);
        assert_eq!(l.settings.summarizer.skip_after, Duration::from_secs(want), "{v}");
    }
    // each wrong value: an error, and the key behaves as its default (no "off": 365 days turns it off in practice)
    for v in ["\"0h\"", "\"366d\"", "\"8761h\"", "\"24\"", "\"24m\"", "\"off\"", "\"\"", "24", "true"] {
        put(&d, format!("{{\"summarizer\": {{\"skip_after\": {v}}}}}").as_bytes());
        let l = load(d.path(), &no_env);
        assert!(!l.prune_allowed() && l.errors.len() == 1 && l.errors[0].starts_with("summarizer.skip_after"), "{v}: {:?}", l.errors);
        assert_eq!(l.settings.summarizer.skip_after, Duration::from_secs(30 * 86_400), "{v}");
    }
    // file only: the environment variable changes nothing
    std::fs::remove_file(settings_path(d.path())).unwrap();
    let env = |n: &str| (n == env_name("summarizer.skip_after")).then(|| "2h".to_string());
    let l = load(d.path(), &env);
    assert!(l.errors.is_empty());
    assert_eq!(l.settings.summarizer.skip_after, Duration::from_secs(30 * 86_400));
    // the writer validates like the loader
    set(d.path(), "summarizer.skip_after", "36h").unwrap();
    assert!(set(d.path(), "summarizer.skip_after", "0h").is_err() && set(d.path(), "summarizer.skip_after", "off").is_err());
    assert_eq!(load(d.path(), &no_env).settings.summarizer.skip_after, Duration::from_secs(36 * 3600));
    assert!(keys().any(|k| k == "summarizer.skip_after"));
}

#[test]
fn the_idle_task_setting_has_a_default_a_range_a_fallback_and_is_file_only() {
    let d = TempDir::new("set");
    assert_eq!(load(d.path(), &no_env).settings.retention_task_idle, Duration::from_secs(7 * 86_400));
    for (v, want) in [("1h", 3600), ("7d", 7 * 86_400), ("36h", 36 * 3600), ("365d", 365 * 86_400), ("8760h", 8760 * 3600)] {
        put(&d, format!("{{\"retention\": {{\"task_idle\": \"{v}\"}}}}").as_bytes());
        let l = load(d.path(), &no_env);
        assert!(l.errors.is_empty() && l.warnings.is_empty(), "{v}: {:?} {:?}", l.errors, l.warnings);
        assert_eq!(l.settings.retention_task_idle, Duration::from_secs(want), "{v}");
    }
    // each wrong value: an error that stops prune, and the key behaves as its default (no "off": 365 days turns it off in practice)
    for v in ["\"0h\"", "\"366d\"", "\"8761h\"", "\"7\"", "\"7m\"", "\"off\"", "\"\"", "7", "true"] {
        put(&d, format!("{{\"retention\": {{\"task_idle\": {v}}}}}").as_bytes());
        let l = load(d.path(), &no_env);
        assert!(!l.prune_allowed() && l.errors.len() == 1 && l.errors[0].starts_with("retention.task_idle"), "{v}: {:?}", l.errors);
        assert_eq!(l.settings.retention_task_idle, Duration::from_secs(7 * 86_400), "{v}");
    }
    // file only: the environment variable changes nothing
    std::fs::remove_file(settings_path(d.path())).unwrap();
    let env = |n: &str| (n == env_name("retention.task_idle")).then(|| "2h".to_string());
    let l = load(d.path(), &env);
    assert!(l.errors.is_empty());
    assert_eq!(l.settings.retention_task_idle, Duration::from_secs(7 * 86_400));
    // the writer validates like the loader
    set(d.path(), "retention.task_idle", "10d").unwrap();
    assert!(set(d.path(), "retention.task_idle", "0h").is_err() && set(d.path(), "retention.task_idle", "off").is_err());
    assert_eq!(load(d.path(), &no_env).settings.retention_task_idle, Duration::from_secs(10 * 86_400));
    assert!(keys().any(|k| k == "retention.task_idle"));
}
