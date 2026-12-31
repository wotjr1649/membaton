//! `membaton summarizer detect` (0002 section 6) and the parts of `membaton summarizer test` that need no daemon
//! (0002 section 5): no list, the list error, and a run over a list. Fake `codex.exe` and `claude.exe`
//! (the examples, which log every launch next to themselves) stand on `PATH` and in the settings; the user's login
//! files deny `FILE_READ_DATA` to the test user, so any read fails. Claude logs in only with the token (U38), so the
//! user's Claude folder plays no part. No test touches the real homes.
// The test home needs a debug build.
#![cfg(debug_assertions)]
use crate::common;

use common::TempDir;
use common::harness::Env;
use membaton::daemon::Home;
use membaton::summarizer::{claude, codex, detect, setup};
use membaton::settings;
use serde_json::json;
use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

fn system32() -> String {
    membaton::ensure::daemon_env().unwrap().into_iter().find(|(k, _)| k == "PATH").unwrap().1
}

/// Copies of both fakes as `codex.exe` and `claude.exe` in `dir`.
fn fakes(dir: &Path) -> (PathBuf, PathBuf) {
    std::fs::create_dir_all(dir).unwrap();
    let examples = Path::new(env!("CARGO_BIN_EXE_membaton")).with_file_name("examples");
    let copy = |from: &str, to: &str| {
        let src = examples.join(from);
        assert!(src.is_file(), "{} is missing: run the whole `cargo test` (or `cargo build --examples`) first", src.display());
        std::fs::copy(&src, dir.join(to)).unwrap();
        dir.join(to)
    };
    (copy("fake_codex.exe", "codex.exe"), copy("fake_claude.exe", "claude.exe"))
}

/// A file the test user cannot read: a DACL entry denies it `FILE_READ_DATA`.
fn unreadable(p: &Path) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, "not a login").unwrap();
    let sid = membaton::port::user_sid().unwrap();
    let out = Command::new("icacls").arg(p).args(["/deny", &format!("*{sid}:(RD)")]).output().unwrap();
    assert!(out.status.success(), "icacls: {}", String::from_utf8_lossy(&out.stdout));
    assert!(std::fs::read(p).is_err());
}

/// Every file and folder under `dirs` with its modification time and size, read without opening a file's data.
fn snapshot(dirs: &[&Path]) -> BTreeMap<PathBuf, (SystemTime, u64)> {
    let mut out = BTreeMap::new();
    let mut todo: Vec<PathBuf> = dirs.iter().map(|d| d.to_path_buf()).collect();
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let m = std::fs::symlink_metadata(e.path()).unwrap();
            if m.is_dir() {
                todo.push(e.path());
            }
            out.insert(e.path(), (m.modified().unwrap(), m.len()));
        }
    }
    out
}

/// A fake launch left its log or counter next to itself.
fn launched(bins: &[&Path]) -> bool {
    bins.iter().any(|b| ["fake_codex.n", "fake_codex.log", "fake_claude.n", "fake_claude.log"].iter().any(|f| b.join(f).exists()))
}

#[test]
fn detect_reports_without_reading_writing_starting_or_connecting_anything() {
    let t = TempDir::new("detect");
    let home = t.path().join("home");
    let (on_path, in_settings) = (t.path().join("path-bin"), t.path().join("set-bin"));
    fakes(&on_path);
    let (codex_exe, claude_exe) = fakes(&in_settings);
    let (user_codex, user_claude) = (t.path().join("user-codex"), t.path().join("user-claude"));
    unreadable(&user_codex.join("auth.json"));
    unreadable(&user_claude.join(".credentials.json"));
    std::fs::create_dir_all(&home).unwrap();
    let sum = json!({"backends": ["claude", "anthropic"], "codex_path": codex_exe.to_string_lossy(), "claude_path": claude_exe.to_string_lossy()});
    std::fs::write(home.join("settings.json"), json!({"daemon": {"port": 1}, "summarizer": sum}).to_string()).unwrap();
    std::fs::write(home.join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=MARKER-token-4711\nANTHROPIC_API_KEY=MARKER-key-0815\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let path = std::env::join_paths([&on_path, &PathBuf::from(system32())]).unwrap();
    let before = snapshot(&[&home, &user_codex, &user_claude]);
    let o = Command::new(env!("CARGO_BIN_EXE_membaton"))
        .args(["summarizer", "detect"])
        .env("MEMBATON_TEST_HOME", &home)
        .env("CODEX_HOME", &user_codex)
        .env("CLAUDE_CONFIG_DIR", &user_claude)
        .env("PATH", &path)
        .env("MEMBATON_TEST_SUMMARIZER_URL", &url)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(out.contains(&format!("{} exists", user_codex.join("auth.json").display())), "{out}");
    assert!(out.contains(".env names CLAUDE_CODE_OAUTH_TOKEN: yes") && ready(&out, "claude"), "{out}");
    assert!(!out.contains(&*user_claude.to_string_lossy()) && !out.contains(".credentials.json"), "no user Claude folder: {out}");
    assert!(out.contains(&codex_exe.to_string_lossy().into_owned()) && out.contains(&claude_exe.to_string_lossy().into_owned()), "the settings' paths come first: {out}");
    assert!(out.contains(r#"summarizer.backends: ["claude","anthropic"]"#), "{out}");
    assert!(out.contains("Suggested: \"backends\": [\"claude\",\"codex\"], \"cross_vendor\": true\n") && out.contains(": \"backends\": [\"claude\",\"codex\",\"anthropic\"], \"cross_vendor\": true\n"), "{out}");
    assert!( out.trim_end().ends_with("then run `membaton summarizer test`."), "{out}");
    assert!(!out.contains("MARKER"), "no .env value: {out}");
    assert!(!out.to_lowercase().contains("denied") && !out.contains("os error"), "no access error: {out}");
    assert_eq!(snapshot(&[&home, &user_codex, &user_claude]), before, "nothing written, not even a log");
    assert!(!launched(&[&on_path, &in_settings]), "no executable was started");
    assert!(listener.accept().is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock), "nothing connected");
    assert!(std::fs::read(user_codex.join("auth.json")).is_err() && std::fs::read(user_claude.join(".credentials.json")).is_err());
    // without the token, the user's .credentials.json makes claude no more ready
    std::fs::write(home.join(".env"), "ANTHROPIC_API_KEY=MARKER-key-0815\n").unwrap();
    let before = snapshot(&[&home, &user_codex, &user_claude]);
    let o = Command::new(env!("CARGO_BIN_EXE_membaton"))
        .args(["summarizer", "detect"])
        .env("MEMBATON_TEST_HOME", &home)
        .env("CODEX_HOME", &user_codex)
        .env("CLAUDE_CONFIG_DIR", &user_claude)
        .env("PATH", &path)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(!ready(&out, "claude") && out.contains("run `claude setup-token` and add CLAUDE_CODE_OAUTH_TOKEN to .env"), "{out}");
    assert!(out.contains("Suggested: \"backends\": [\"codex\"]\n") && !out.contains(&*user_claude.to_string_lossy()), "{out}");
    assert_eq!(snapshot(&[&home, &user_codex, &user_claude]), before);
    assert!(!launched(&[&on_path, &in_settings]));
}

/// The `ready:` verdict of a backend's section.
fn ready(out: &str, b: &str) -> bool {
    let section = &out[out.find(&format!("{b}:\n")).unwrap()..];
    section.lines().find(|l| l.trim_start().starts_with("ready:")).unwrap().contains("ready: yes")
}

/// `membaton summarizer status` in `home`: exit code and output.
fn status(home: &Path) -> (Option<i32>, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_membaton")).args(["summarizer", "status"]).env("MEMBATON_TEST_HOME", home).output().unwrap();
    (o.status.code(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
}

/// 0077 spec 4: the route, each state, an overlap, a lifted stop, the counts, each kind of list, no database and an unreadable one; nothing is
/// written, started or connected to, and no key, path or session id is shown.
#[test]
fn status_says_who_summarizes_now_why_and_until_when() {
    let t = TempDir::new("status");
    let home = t.path().join("home");
    let bin = t.path().join("bin");
    std::fs::create_dir_all(&home).unwrap();
    let (codex_exe, claude_exe) = fakes(&bin);
    let set = |sum: serde_json::Value| std::fs::write(home.join("settings.json"), json!({"daemon": {"port": 1}, "summarizer": sum}).to_string()).unwrap();
    let listed = |list: serde_json::Value| set(json!({"backends": list, "cross_vendor": true, "codex_path": codex_exe.to_string_lossy(), "claude_path": claude_exe.to_string_lossy()}));
    std::fs::write(home.join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=MARKER-token-4711\n").unwrap();
    listed(json!(["claude", "codex", "anthropic", "openai"]));
    let now = membaton::policy::wall_ms();
    let (min, later) = (60_000, now + 3_600_000);
    // opened and closed for each write, so the files are as an ended daemon leaves them
    let sql = |q: &str| membaton::db::open(&home.join("membaton.db")).unwrap().execute_batch(q).unwrap();
    // claude stopped after the files' last change and limited too, codex limited, anthropic resting, openai ready
    sql(&format!(
        "INSERT INTO meta(k, v) VALUES ('summary_stop_cause_claude', 'the token was rejected'), ('summary_stop_ms_claude', '{later}'), ('summary_limit_until_claude', '{later}'),
           ('summary_limit_until_codex', '{later}'), ('summary_breaker_codex', '{{\"streak\": 3, \"until\": {}, \"reason\": \"transient\"}}'),
           ('summary_breaker_anthropic', '{{\"streak\": 3, \"until\": {later}, \"reason\": \"transient\"}}'), ('summary_limit_until_openai', '{}');
         INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome, latency_ms) VALUES ({}, 'codex', 'MARKER-s1', 'claude', 'sonnet', 'written', 5), ({now}, 'codex', 'MARKER-s1', 'claude', 'haiku', 'failed', NULL);
         INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, pending_ms, retry_ms, retry_reason)
           VALUES ('codex', 'MARKER-s1', 'w', 'p', 'MARKER-cwd', 1, 1, 0, 0, {}, NULL, NULL), ('codex', 'MARKER-s2', 'w', 'p', 'MARKER-cwd', 1, 1, 0, 0, {now}, {later}, 'transient');",
        now - min,
        now - min,
        now - min,
        now - 12 * min - 1000,
    ));
    let before = snapshot(&[&home]);
    let (code, out) = status(&home);
    assert_eq!(code, Some(0), "{out}");
    let l: Vec<&str> = out.lines().collect();
    assert_eq!(l.len(), 6, "{out}");
    let at = membaton::localtime::Zone::detect().at(later);
    assert_eq!(l[0], "The next summary goes to openai (gpt-6-luna, medium).", "a rest is passed over (U350)");
    assert!(l[1].starts_with(&format!("1. claude (haiku, low): stopped: the token was rejected; also at its usage limit until {at}. Run `membaton summarizer test --backend claude` once it is fixed. Last summary call ")), "{out}");
    assert!(l[1].ends_with(" with sonnet."), "a call that reached nothing is none: {out}");
    assert_eq!(l[2], format!("2. codex (gpt-6-luna, high): at its usage limit until {at}. No summary call in the last 30 days."), "a circuit whose time has passed is no hold");
    assert_eq!(l[3], format!("3. anthropic (claude-haiku-5-5, low): resting until {at}, after repeated failures. No summary call in the last 30 days."));
    assert_eq!(l[4], "4. openai (gpt-6-luna, medium): ready. No summary call in the last 30 days.");
    assert_eq!(l[5], format!("Waiting: 2 sessions, the oldest for 12 min; 1 delayed, the next retry at {at}."));
    assert!(!out.contains("MARKER") && !out.contains(&*home.to_string_lossy()), "{out}");
    // a read-only open of a WAL database makes SQLite's two side files, empty of any change
    let after: BTreeMap<_, _> = snapshot(&[&home]).into_iter().filter(|(p, _)| !p.to_string_lossy().ends_with("-shm") && !p.to_string_lossy().ends_with("-wal")).collect();
    assert_eq!(after, before, "nothing written");
    assert!(std::fs::metadata(home.join("membaton.db-wal")).is_ok_and(|m| m.len() == 0), "no change in the log either");
    assert!(!launched(&[&bin]), "nothing started");
    // 0080: a hold at the share has words of its own, and open turns are said
    sql(&format!("INSERT INTO meta(k, v) VALUES ('summary_limit_reserve_codex', '95'); UPDATE session SET turn_open=1 WHERE session_id='MARKER-s1';
         INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome) VALUES ({now}, 'codex', 'MARKER-s1', 'codex', 'm', 'limited')"));
    let (_, out) = status(&home);
    assert!(out.contains(&format!("2. codex (gpt-6-luna, high): holding at 95 percent of its quota until {at}. No summary call in the last 30 days.")), "a hold is no call: {out}");
    // 0084: a hold made at another share is none, also before the daemon's next look; `1` is the mark of the fixed 85 percent
    for (mark, held) in [("80", false), ("1", false), ("95", true)] {
        sql(&format!("UPDATE meta SET v='{mark}' WHERE k='summary_limit_reserve_codex'"));
        let (_, out) = status(&home);
        assert_eq!((out.contains("percent of its quota"), out.contains("2. codex (gpt-6-luna, high): ready.")), (held, !held), "{mark}: {out}");
    }
    assert!(out.trim_end().ends_with(&format!("\nWaiting: 2 sessions, the oldest for 12 min; 1 of them with an open turn; 1 delayed, the next retry at {at}.")), "{out}");
    // a stop from before the last change of the files: the next look lifts it, so the route takes it; the limit beside it still holds
    sql(&format!("UPDATE meta SET v='{}' WHERE k='summary_stop_ms_claude'; DELETE FROM session;", now - 3_600_000));
    let (_, out) = status(&home);
    assert!(out.contains("1. claude (haiku, low): stopped, tried again at the next look: the token was rejected; also at its usage limit until "), "{out}");
    assert!(out.starts_with("The next summary goes to openai") && out.trim_end().ends_with("\nNo session has work waiting."), "{out}");
    sql("DELETE FROM meta WHERE k='summary_limit_until_claude'");
    assert!(status(&home).1.starts_with("The next summary goes to claude (haiku, low)."), "{}", status(&home).1);
    // only held ones: a rest is waited for, a limit alone is not
    listed(json!(["anthropic"]));
    assert!(status(&home).1.starts_with(&format!("The next summary waits for anthropic (claude-haiku-5-5, low) until {at}.\n1. anthropic")), "{}", status(&home).1);
    listed(json!(["codex"]));
    assert!(status(&home).1.starts_with("Summaries wait: no listed backend is available.\n1. codex"), "{}", status(&home).1);
    // a stop for a spend limit says when it is tried again, and once that has passed that the next look does (0079 spec 3)
    listed(json!(["anthropic", "claude"]));
    let cause = membaton::summarizer::api::Api::Anthropic.spend();
    let stopped = membaton::policy::wall_ms() + 1;
    std::thread::sleep(std::time::Duration::from_millis(5));
    sql(&format!("DELETE FROM meta WHERE k LIKE 'summary_%'; INSERT INTO meta(k, v) VALUES ('summary_stop_cause_anthropic', '{cause}'), ('summary_stop_ms_anthropic', '{stopped}')"));
    let at = membaton::localtime::Zone::detect().at(membaton::summarizer::states::tried_again(cause, stopped, stopped).unwrap());
    let (_, out) = status(&home);
    assert!(out.starts_with("The next summary goes to claude (haiku, low).") && out.contains(&format!("low): stopped: {cause}; tried again after {at}. Run `membaton summarizer test --backend anthropic`")), "{out}");
    let old = SystemTime::now() - std::time::Duration::from_secs(90 * 86_400);
    for f in ["settings.json", ".env"] {
        std::fs::File::options().write(true).open(home.join(f)).unwrap().set_modified(old).unwrap();
    }
    for since in [stopped - 40 * 86_400_000, stopped + 86_400_000] {
        sql(&format!("UPDATE meta SET v='{since}' WHERE k='summary_stop_ms_anthropic'"));
        let (_, out) = status(&home);
        assert!(out.starts_with("The next summary goes to anthropic (claude-haiku-5-5, low).") && out.contains(&format!("low): stopped, tried again at the next look: {cause}. No summary")), "{since}: {out}");
    }
    // the lists that call nothing say what the start notice says
    for (sum, text) in [
        (json!({}), membaton::summarizer::NO_BACKEND.to_string()),
        (json!({"backends": ["claude", "codex"]}), "MemBaton's summarizer is stopped: `summarizer.backends` names backends of both vendors; set `summarizer.cross_vendor` to true to allow that.".into()),
        (json!({"backends": ["claude"], "daily_calls": 0}), membaton::summarizer::wait::LEFTOVER_TEXT.into()),
    ] {
        set(sum);
        let (code, out) = status(&home);
        assert_eq!((code, out.lines().next()), (Some(0), Some(text.as_str())), "{out}");
    }
    // no database: nothing is recorded, and none is made
    let bare = TempDir::new("status-bare");
    std::fs::write(bare.path().join("settings.json"), json!({"summarizer": {"backends": ["claude"]}}).to_string()).unwrap();
    let (code, out) = status(bare.path());
    assert_eq!((code, out.trim_end()), (Some(0), "The next summary goes to claude (haiku, low).\n1. claude (haiku, low): ready. No summary call in the last 30 days.\nNo session has work waiting."));
    assert!(!bare.path().join("membaton.db").exists());
    // a file that is no database
    std::fs::write(bare.path().join("membaton.db"), "no database at all, but long enough to be looked at as one".repeat(40)).unwrap();
    let (code, out) = status(bare.path());
    assert!(code == Some(1) && out.starts_with("membaton: the database cannot be read: ") && out.trim_end().lines().count() == 1, "{out}");
}

/// What detect says when it suggests an API backend (0079 spec 4).
const COSTS: &str = "An API backend costs money for each summary. Set a monthly limit with the vendor first: MemBaton cannot see whether there is one.";

/// 0082 spec 4: one order for what is ready, the plans first and an API last, each as a line to paste that the settings take.
#[test]
fn detect_proposes_one_order_the_plans_first_and_an_api_last() {
    let t = TempDir::new("order");
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let (both, only) = (t.path().join("both"), t.path().join("only"));
    let (_, claude_exe) = fakes(&both);
    std::fs::create_dir_all(&only).unwrap();
    std::fs::copy(&claude_exe, only.join("claude.exe")).unwrap();
    let (token, a, o) = ("CLAUDE_CODE_OAUTH_TOKEN=t\n", "ANTHROPIC_API_KEY=k\n", "OPENAI_API_KEY=k\n");
    let two = "Turns can then go to both Anthropic and OpenAI.";
    let alone = |x: &str, y: &str| format!("{two} For one vendor alone: [\"{x}\"] or [\"{y}\"].");
    let order = "The first backend of the list that can be used takes a summary. One that is stopped, at its limit or resting after failures is passed over until then.";
    let set = |list: &str, cross: bool| format!("\"backends\": {list}{}", if cross { ", \"cross_vendor\": true" } else { "" });
    let first = |list: &str, cross: bool| format!("Suggested: {}", set(list, cross));
    let last = |list: &str, cross: bool| format!("With an API as the last resort: {}", set(list, cross));
    let cases: [(&PathBuf, String, Vec<String>); 8] = [
        (&only, String::new(), vec!["No backend is ready yet.".into()]),
        (&only, token.into(), vec![first(r#"["claude"]"#, false), order.into()]),
        (&both, String::new(), vec![first(r#"["codex"]"#, false), order.into()]),
        (&both, token.into(), vec![first(r#"["claude","codex"]"#, true), alone("claude", "codex"), order.into()]),
        (&only, format!("{token}{a}"), vec![first(r#"["claude"]"#, false), last(r#"["claude","anthropic"]"#, false), COSTS.into(), order.into()]),
        (&both, a.into(), vec![first(r#"["codex"]"#, false), last(r#"["codex","anthropic"]"#, true), two.into(), COSTS.into(), order.into()]),
        (&both, format!("{token}{o}"), vec![first(r#"["claude","codex"]"#, true), alone("claude", "codex"), last(r#"["claude","codex","openai"]"#, true), COSTS.into(), order.into()]),
        (&only, format!("{a}{o}"), vec![first(r#"["anthropic","openai"]"#, true), alone("anthropic", "openai"), COSTS.into(), order.into()]),
    ];
    for (bin, env, want) in cases {
        std::fs::write(home.join(".env"), &env).unwrap();
        let out = detect::report(&home, &t.path().join("no-codex"), Some(&std::env::join_paths([bin]).unwrap()), true);
        let lines: Vec<&str> = out.lines().collect();
        let from = lines.iter().position(|l| l.starts_with("summarizer.backends")).unwrap() + 1;
        assert_eq!(lines[from..lines.len() - 1], want, "{env}");
        assert_eq!(*lines.last().unwrap(), "Put the keys into the \"summarizer\" object of ~/.membaton/settings.json, in place of those of the same name (without that object, add \"summarizer\": { } around them), then run `membaton summarizer test`.");
        // what is to be pasted is a list that the settings take
        for l in lines.iter().filter_map(|l| l.find("\"backends\"").filter(|_| !l.starts_with("summarizer")).map(|at| &l[at..])) {
            std::fs::write(home.join("settings.json"), format!("{{\"summarizer\": {{{l}}}}}")).unwrap();
            let s = membaton::settings::load_from_env(&home).settings.summarizer;
            assert!(s.backends.as_ref().is_ok_and(|b| !b.is_empty()), "{l}: {:?}", s.backends);
        }
        let _ = std::fs::remove_file(home.join("settings.json"));
    }
}

#[test]
fn detect_verdicts_follow_the_token_alone_for_claude_and_the_executable_for_codex() {
    let t = TempDir::new("verdict");
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let bin = t.path().join("bin");
    fakes(&bin);
    let path = std::env::join_paths([&bin]).unwrap();
    let no_codex = t.path().join("no-codex");
    let report = |can_link: bool| detect::report(&home, &no_codex, Some(&path), can_link);
    // a token: ready, whatever the terminal
    std::fs::write(home.join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=tok\n").unwrap();
    for can in [true, false] {
        let out = report(can);
        assert!(ready(&out, "claude") && ready(&out, "codex") && !ready(&out, "anthropic"), "{out}");
        assert!(out.contains(r#"Suggested: "backends": ["claude","codex"], "cross_vendor": true"#) && !out.contains(COSTS), "{out}");
    }
    assert!(report(true).contains("can create symbolic links") && report(false).contains("cannot create symbolic links"));
    assert!(report(true).contains("does not exist: the backend would run in"), "no auth.json");
    // no token: not ready, even where links can be made or MemBaton's folder holds a .credentials.json
    std::fs::remove_file(home.join(".env")).unwrap();
    let cred = claude::claude_home(&home).join(".credentials.json");
    std::fs::create_dir_all(cred.parent().unwrap()).unwrap();
    std::fs::write(&cred, "a login").unwrap();
    for can in [true, false] {
        let out = report(can);
        assert!(!ready(&out, "claude") && out.contains("run `claude setup-token` and add CLAUDE_CODE_OAUTH_TOKEN to .env"), "{out}");
    }
    assert_eq!(std::fs::read_to_string(&cred).unwrap(), "a login", "detect deletes nothing");
    // an API key: its backend is ready, and the suggestion lists the plan backend first
    std::fs::write(home.join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=tok\nANTHROPIC_API_KEY=k\n").unwrap();
    let out = report(true);
    assert!(out.contains(r#": "backends": ["claude","codex","anthropic"], "cross_vendor": true"#) && out.contains(COSTS), "{out}");
    // no executable: not ready
    let out = detect::report(&home, &no_codex, None, true);
    assert!(!ready(&out, "claude") && !ready(&out, "codex") && out.contains("Suggested: \"backends\": [\"anthropic\"]\n"), "{out}");
    std::fs::remove_file(home.join(".env")).unwrap();
    assert!(detect::report(&home, &no_codex, None, true).contains("No backend is ready yet."));
    // empty or blank values are not set (0014 spec 9)
    std::fs::write(home.join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=\nANTHROPIC_API_KEY=\" \"\nOPENAI_API_KEY=''\n").unwrap();
    let out = detect::report(&home, &no_codex, Some(&path), true);
    assert!(!ready(&out, "claude") && !ready(&out, "anthropic") && !ready(&out, "openai") && out.contains(".env names CLAUDE_CODE_OAUTH_TOKEN: no"), "empty values are not ready");
}

#[test]
fn summarizer_test_without_a_valid_list_exits_1_and_contacts_no_daemon() {
    let t = TempDir::new("nolist");
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let run = |settings: serde_json::Value| {
        std::fs::write(home.join("settings.json"), settings.to_string()).unwrap();
        let o = Command::new(env!("CARGO_BIN_EXE_membaton")).args(["summarizer", "test"]).env("MEMBATON_TEST_HOME", &home).output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let (code, err) = run(json!({"daemon": {"port": 1}}));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("no summarizer is set") && err.contains("summarizer.backends"), "{err}");
    let (code, err) = run(json!({"daemon": {"port": 1}, "summarizer": {"backends": ["codex", "claude"]}}));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains(settings::LIST_VENDORS), "{err}");
    assert!(!home.join("daemon.lock").exists() && !home.join("token").exists(), "the daemon was neither started nor called");
}

#[test]
fn summarizer_test_over_the_list_makes_the_codex_link_calls_the_daemon_and_exits_1_when_one_fails() {
    let t = TempDir::new("elevlist");
    let bin = t.path().join("bin");
    let (codex_exe, _) = fakes(&bin);
    let path = std::env::join_paths([&bin, &PathBuf::from(system32())]).unwrap();
    let user_codex = t.path().join("user-codex");
    unreadable(&user_codex.join("auth.json"));
    let cache = json!({"etag": "e", "models": [{"slug": "gpt-6-luna", "display_name": "GPT-6 Luna", "apply_patch_tool_type": "freeform", "priority": 3, "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}, {"effort": "high"}]}]});
    std::fs::write(user_codex.join("models_cache.json"), cache.to_string()).unwrap();
    let env = Env::start_env(json!({"summarizer": {"backends": ["codex", "openai"]}}), &[("PATH", path.as_os_str())]);
    let home = Home { dir: env.dir.path().to_path_buf(), test: true };
    let exe = Path::new(env!("CARGO_BIN_EXE_membaton"));
    // codex works, openai has no key: the text holds both, the run fails
    let out = setup::cli_test(&home, exe, None, &user_codex, Some(&path)).unwrap_err();
    assert!(out.contains("[codex]") && out.contains("[openai]") && out.contains("tokens: ") && out.contains("summarizer test failed"), "{out}");
    // the no-privilege fallback names an elevated terminal as one way to get the link; that is not a message about this process's elevation
    assert!(!out.contains("normal terminal") && (out.contains(codex::NO_PRIVILEGE) || !out.contains("elevated")), "no message about elevation: {out}");
    if out.contains(codex::NO_PRIVILEGE) {
        eprintln!("SKIP link creation: this process may not create symbolic links");
    } else {
        assert!(codex::is_link_to(&codex::codex_home(&home.dir).join("auth.json"), &user_codex.join("auth.json")), "{out}");
    }
    assert_eq!(settings::load(&home.dir, &|_| None).settings.summarizer.codex_path.as_deref(), Some(&*codex_exe.to_string_lossy()), "the path found on PATH is recorded");
    assert!(launched(&[&bin]), "the daemon called codex");
    // claude: no link to make (U38); the daemon is called
    let out = setup::cli_test(&home, exe, Some("claude"), &user_codex, Some(&path)).unwrap_or_else(|e| e);
    assert!(out.contains("[claude]") && !out.contains("normal terminal"), "{out}");
    assert!(!claude::claude_home(&home.dir).join(".credentials.json").exists(), "no Claude link: {out}");
}
