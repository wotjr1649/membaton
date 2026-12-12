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
    assert_eq!((s.prompt_delta_max_items, s.decisions_per_project, s.checkpoints_per_worktree), (3, Cap::Limit(200), Cap::Limit(300)));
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
    let want = Settings {
        decisions_per_project: Cap::Invalid,
        checkpoints_per_worktree: Cap::Invalid,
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
    assert_eq!((l.settings.decisions_per_project, l.settings.checkpoints_per_worktree), (Cap::Limit(200), Cap::Limit(300)));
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
    // each backend's own model; effort none only for the API backends, which have the key; the plan backends run at low
    put(&d, br#"{"summarizer": {"codex": {"model": "m1"}, "openai": {"model": "m4", "effort": "none"}, "anthropic.effort": "none", "codex.effort": "none"}}"#);
    let l = load(d.path(), &no_env);
    let s = &l.settings.summarizer;
    assert_eq!((s.model("codex"), s.model("openai"), s.model("anthropic")), ("m1", "m4", "claude-haiku-5-5"));
    assert_eq!((s.effort("codex"), s.effort("claude"), s.effort("anthropic"), s.effort("openai")), ("low", "low", "none", "none"));
    assert!(l.errors.is_empty(), "{:?}", l.errors);
    assert_eq!(l.warnings, ["unknown key summarizer.codex.effort"]);
}

const DEFERRED: [&str; 7] = [
    "limits.standing_per_project",
    "limits.standing_per_session",
    "retention.standing_grace",
    "retention.backup",
    "retention.codex_logs",
    "inject.stale.standing_review_after",
    "inject.stale.handoff_before_expiry",
];

/// 0018 spec 1: the seven unused keys of 0017 P1 are unknown keys again: a warning, never an error, no typed value, and
/// the user's file keeps them through unrelated edits. Every previously released stale key stays.
#[test]
fn the_seven_deferred_keys_are_unknown_keys_that_the_file_keeps() {
    let d = TempDir::new("set");
    assert!(keys().all(|k| !DEFERRED.contains(&k)), "no validation entry");
    for k in ["inject.stale.reverify_after", "inject.stale.promote_before_expiry", "retention.grace"] {
        assert!(keys().any(|x| x == k), "{k} is kept");
    }
    // any value, even one the old validation rejected, only warns; the typed settings are the defaults
    let body = br#"{"limits": {"standing_per_project": 0, "standing_per_session": "3"}, "retention": {"standing_grace": "off", "backup": "0d", "codex_logs": 14},
        "inject": {"stale": {"standing_review_after": "366d", "handoff_before_expiry": "7w", "reverify_after": "20d"}}, "extra": {"note": [1, 2]}}"#;
    put(&d, body);
    let l = load(d.path(), &no_env);
    assert!(l.errors.is_empty() && l.prune_allowed(), "{:?}", l.errors);
    let mut want: Vec<String> = DEFERRED.iter().map(|k| format!("unknown key {k}")).collect();
    want.push("unknown key extra.note".into());
    let mut got = l.warnings.clone();
    got.sort();
    want.sort();
    assert_eq!(got, want);
    assert_eq!(l.settings, Settings { stale_reverify_after: days(20), ..Settings::default() });
    // file only before, and now nothing at all: their variables change nothing
    let env = |n: &str| DEFERRED.iter().any(|k| env_name(k) == n).then(|| "2d".to_string());
    assert_eq!(load(d.path(), &env).settings, l.settings);
    // an edit of another key round trips the whole file, unknown and deferred keys included
    set(d.path(), "daemon.port", "41234").unwrap();
    let mut v: serde_json::Value = serde_json::from_slice(body).unwrap();
    v["daemon"] = serde_json::json!({"port": 41234});
    assert_eq!(json_of(d.path()), v);
    // the deferred keys cannot be set through the settings writer
    for k in DEFERRED {
        assert!(set(d.path(), k, "1").is_err(), "{k}");
    }
    assert_eq!(json_of(d.path()), v);
}

/// 0018 spec 2 and the staging of P1: an explicit "off" is unlimited, a number is a cap, and the key omitted or null keeps
/// today's finite default until the guards of P4 (daily calls) and P5 (storage) land and flip the default.
#[test]
fn the_three_caps_take_off_or_a_number_and_keep_the_staged_default() {
    let d = TempDir::new("set");
    let l = load(d.path(), &no_env);
    assert_eq!((l.settings.summarizer.daily_calls, l.settings.decisions_per_project, l.settings.checkpoints_per_worktree), (Cap::Off, Cap::Limit(200), Cap::Limit(300)));
    assert_eq!((DEFAULT_DAILY_CALLS, DEFAULT_DECISIONS_PER_PROJECT, DEFAULT_CHECKPOINTS_PER_WORKTREE), (Cap::Off, Cap::Limit(200), Cap::Limit(300)), "one place to flip at P5");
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
    // null is the key's default (settings.md): the staged default, no error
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
        (r#"{"summarizer": [1]}"#, [Cap::Invalid, Cap::Limit(200), Cap::Limit(300)]),
        (r#"{"summarizer": null}"#, [Cap::Invalid, Cap::Limit(200), Cap::Limit(300)]),
        (r#"{"summarizer": {"daily_calls": "off"}, "limits": {"decisions_per_project": "off", "checkpoints_per_worktree": "off"}}"#, [Cap::Off; 3]),
        // keys are read in sorted order, so the dotted key after its parent wins, as for any key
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

