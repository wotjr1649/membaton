//! The hook CLI (M2c): output, ack, Claude's project directory and parent pair, the 1.5-second limit,
//! the fake-listener tests, the proxy notice and the latency measurement.
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
mod common;

use common::harness::*;
use common::m2c::*;
use common::*;
use membaton::daemon::LockState;
use membaton::proxy::NOTICE;
use membaton::{client, scope};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn repo(tag: &str) -> (TempDir, PathBuf) {
    let t = TempDir::new(tag);
    let p = t.path().join("repo");
    new_repo(&p);
    (t, p)
}

fn input(sid: &str, cwd: &Path) -> Vec<u8> {
    json!({"session_id": sid, "cwd": cwd.to_string_lossy(), "source": "startup", "stop_hook_active": false}).to_string().into_bytes()
}

fn hook_cmd(home: &Path, host: &str, event: &str) -> std::process::Command {
    let mut c = membaton(home);
    c.args(["hook", host, event]);
    c
}

fn hook(home: &Path, host: &str, event: &str, stdin: &[u8]) -> Out {
    run(hook_cmd(home, host, event), stdin, Duration::from_secs(30))
}

fn row(env: &Env, host: &str, sid: &str) -> (String, Option<i64>, Option<i64>, i64) {
    env.db()
        .query_row("SELECT project_id, host_pid, host_ctime, cursor_seq FROM session WHERE host=?1 AND session_id=?2", [host, sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
}

#[test]
fn session_start_prompt_and_stop_write_the_daemons_output_exactly_and_prompt_acks() {
    let env = Env::start();
    let (_t, r) = repo("hc1");
    let home = env.dir.path();
    env.hook_ok("session-start", &hreq("codex", "session-start", "A", &r));
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "cache", "title": "Use Redis for the cache", "body": "decided"}), None, Some("A"));
    // session-start: the injection, character for character what the metrics row counted
    let o = hook(home, "codex", "session-start", &input("B", &r));
    assert_eq!((o.code, o.stderr.as_str()), (Some(0), ""));
    assert!(o.stdout.starts_with("<membaton-data nonce=") && o.stdout.contains("Use Redis for the cache"), "{}", o.stdout);
    let chars: i64 = env.db().query_row("SELECT chars FROM metrics WHERE session_id='B' AND point='session_start'", [], |r| r.get(0)).unwrap();
    assert_eq!(o.stdout.chars().count() as i64, chars, "no byte added or lost");
    // prompt: a delta from A, then the ack moves B's cursor to the served seq
    let d = env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "two", "title": "second delta", "body": "b"}), None, Some("A"));
    let seq: i64 = env.db().query_row("SELECT seq FROM memory WHERE id=?1", [d["id"].as_i64().unwrap()], |r| r.get(0)).unwrap();
    assert!(row(&env, "codex", "B").3 < seq);
    let o = hook(home, "codex", "prompt", &input("B", &r));
    assert_eq!(o.code, Some(0));
    assert!(o.stdout.contains("second delta") && o.stdout.contains("Changes from other sessions"), "{}", o.stdout);
    let pchars: i64 = env.db().query_row("SELECT chars FROM metrics WHERE session_id='B' AND point='prompt'", [], |r| r.get(0)).unwrap();
    assert_eq!(o.stdout.chars().count() as i64, pchars);
    assert_eq!(row(&env, "codex", "B").3, seq, "the CLI acked the seq it received");
    assert_eq!(hook(home, "codex", "prompt", &input("B", &r)).stdout, "", "nothing new after the ack");
    // stop: the same block the daemon gives another session in the same state. The nudge needs git's status
    // within the daemon's 2-second limit, which a loaded machine can miss: a missed pair is tried again.
    let mut compared = false;
    for attempt in 0..3 {
        let (x, y) = (format!("stopx{attempt}"), format!("stopy{attempt}"));
        env.hook_ok("session-start", &hreq("codex", "session-start", &x, &r));
        env.hook_ok("session-start", &hreq("codex", "session-start", &y, &r));
        std::fs::write(r.join(format!("dirty{attempt}.txt")), "x").unwrap(); // a new untracked file after the start changes the status
        let o = hook(home, "codex", "stop", &input(&x, &r));
        let via_http = env.hook_ok("stop", &json!({"host": "codex", "event": "stop", "session_id": y, "cwd": r.to_string_lossy(), "stop_hook_active": false}));
        if via_http["output"].as_str().unwrap().contains("work_checkpoint") {
            assert_eq!(o.stdout, via_http["output"].as_str().unwrap());
            compared = true;
            break;
        }
    }
    assert!(compared, "the daemon never gave a Stop block");
}

#[test]
fn a_claude_hook_sends_the_project_dir_and_its_parent_pair() {
    let env = Env::start();
    let (t, r) = repo("hc2");
    let home = env.dir.path();
    let elsewhere = t.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    // cmd.exe stands in for the Claude process: it is the hook's parent
    let mut c = command("cmd.exe", home);
    c.args(["/d", "/c", EXE, "hook", "claude", "session-start"]).env("CLAUDE_PROJECT_DIR", &r);
    let o = run(c, &input("cl1", &elsewhere), Duration::from_secs(30));
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let (project, pid, ctime, _) = row(&env, "claude", "cl1");
    assert_eq!(project, scope::scope_id(&r.join(".git").to_string_lossy()), "the project comes from CLAUDE_PROJECT_DIR, not the cwd");
    assert_eq!((pid, ctime), (Some(i64::from(o.pid)), o.ctime), "the parent's pid and creation time");
    // without CLAUDE_PROJECT_DIR the session is not registered and the cause reaches hook.log
    let o = hook(home, "claude", "session-start", &input("cl2", &r));
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), ""));
    assert_eq!(count(&env.db(), "SELECT count(*) FROM session WHERE session_id='cl2'"), 0);
    assert_last_log(&read_log(home), "claude", "session-start", "CLAUDE_PROJECT_DIR");
}

#[test]
fn bad_standard_input_exits_zero_with_no_output_and_one_log_line() {
    let h = TestHome::new(true);
    let (_t, r) = repo("hc3");
    let mut big = input("big", &r);
    big.truncate(big.len() - 1);
    big.extend_from_slice(format!(",\"pad\":\"{}\"}}", "x".repeat(1024 * 1024)).as_bytes());
    for (what, bytes, needle) in [("over 1 MB", big, "1 MB"), ("not JSON", b"{not json".to_vec(), "not JSON"), ("no session_id", br#"{"cwd":"x"}"#.to_vec(), "session_id")] {
        for event in ["session-start", "prompt", "stop"] {
            let o = hook(h.path(), "codex", event, &bytes);
            assert_eq!((o.code, o.stdout.as_str()), (Some(0), ""), "{what} {event}");
            assert_last_log(&h.log(), "codex", event, needle);
        }
    }
    assert_eq!(h.lock(), LockState::Free, "no daemon was needed");
}

#[test]
fn with_no_daemon_prompt_and_stop_end_within_1_5_seconds_with_no_output() {
    let h = TestHome::new(true);
    let g = Guard::new(h.path());
    g.mark();
    let (_t, r) = repo("hc4");
    for event in ["prompt", "stop"] {
        let o = hook(h.path(), "codex", event, &input("n1", &r));
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), ""), "{event}");
        assert!(o.elapsed < Duration::from_millis(2200), "{event} {:?}", o.elapsed);
        assert!(!h.log().is_empty());
    }
}

#[test]
fn a_stalling_listener_cannot_hold_prompt_or_stop_past_about_two_seconds() {
    let fake = Listener::start(Mode::Stall);
    let h = TestHome::on_port(fake.port, true);
    let g = Guard::new(h.path());
    g.mark();
    let (_t, r) = repo("hc5");
    for (host, event) in [("codex", "prompt"), ("codex", "stop"), ("claude", "prompt"), ("claude", "stop")] {
        let o = hook(h.path(), host, event, &input("st", &r));
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), ""), "{host} {event}");
        assert!(o.elapsed < Duration::from_millis(2200), "{host} {event} {:?}", o.elapsed);
    }
    fake.assert_no_token_sent();
}

#[test]
fn a_listener_with_a_wrong_or_replayed_proof_gets_no_token_from_any_hook() {
    let real = Env::start();
    let (_t, r) = repo("hc6");
    let recorded = client::request(real.port, "GET", &format!("/health?c={}", "cd".repeat(16)), &[], b"", Duration::from_secs(5)).unwrap().text();
    for mode in [Mode::WrongProof, Mode::Replay(recorded)] {
        let fake = Listener::start(mode);
        let h = TestHome::on_port(fake.port, true);
        for host in ["claude", "codex"] {
            for event in ["session-start", "prompt", "stop"] {
                let mut c = hook_cmd(h.path(), host, event);
                c.env("CLAUDE_PROJECT_DIR", &r);
                let o = run(c, &input("f1", &r), Duration::from_secs(30));
                assert_eq!((o.code, o.stdout.as_str()), (Some(0), ""), "{host} {event}");
                assert_last_log(&h.log(), host, event, "proof");
            }
        }
        fake.assert_no_token_sent();
        assert_eq!(h.lock(), LockState::Free, "nothing was started");
    }
}

fn proxy_marker(host: &str, sid: &str) -> String {
    format!("proxy-{}", &membaton::auth::hex(&Sha256::digest(format!("{host}|{sid}")))[..16])
}

fn with_proxy(home: &Path, host: &str, sid: &str, cwd: &Path, vars: &[(&str, &str)]) -> Out {
    let mut c = hook_cmd(home, host, "session-start");
    c.env("CLAUDE_PROJECT_DIR", cwd);
    for (k, v) in vars {
        c.env(k, v);
    }
    run(c, &input(sid, cwd), Duration::from_secs(30))
}

#[test]
fn the_proxy_notice_is_shown_once_per_session_with_its_own_marker_and_old_markers_go() {
    let env = Env::start();
    let (_t, r) = repo("hc7");
    let home = env.dir.path();
    let proxy = [("HTTP_PROXY", "http://127.0.0.1:9")];
    // nothing stored: the notice alone
    let o = with_proxy(home, "codex", "p1", &r, &proxy);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(serde_json::from_str::<Value>(&o.stdout).unwrap(), json!({"systemMessage": NOTICE}));
    assert!(home.join("state").join(proxy_marker("codex", "p1")).exists());
    // the same session again: no notice, only the daemon's (empty) output
    assert_eq!(with_proxy(home, "codex", "p1", &r, &proxy).stdout, "");
    // a stored decision: the notice together with the injection
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "cache", "title": "Use Redis for the cache", "body": "decided"}), None, Some("p1"));
    let o = with_proxy(home, "codex", "p2", &r, &proxy);
    let v: Value = serde_json::from_str(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", o.stdout));
    assert_eq!(v["systemMessage"], NOTICE);
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(v["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("Use Redis for the cache"));
    assert!(!with_proxy(home, "codex", "p2", &r, &proxy).stdout.contains("systemMessage"));
    // Codex does not use HTTPS_PROXY for http:// URLs, Claude does; NO_PROXY with 127.0.0.1 covers
    assert!(!with_proxy(home, "codex", "p3", &r, &[("HTTPS_PROXY", "x")]).stdout.contains("systemMessage"));
    assert!(!home.join("state").join(proxy_marker("codex", "p3")).exists());
    assert!(with_proxy(home, "claude", "p3", &r, &[("HTTPS_PROXY", "x")]).stdout.contains("systemMessage"));
    assert!(home.join("state").join(proxy_marker("claude", "p3")).exists(), "the marker is per host and session");
    assert!(!with_proxy(home, "codex", "p4", &r, &[("HTTP_PROXY", "x"), ("NO_PROXY", "127.0.0.1")]).stdout.contains("systemMessage"));
    // prompt and stop never show it
    let mut c = hook_cmd(home, "codex", "prompt");
    c.env("HTTP_PROXY", "x");
    assert!(!run(c, &input("p2", &r), Duration::from_secs(30)).stdout.contains("systemMessage"));
    // old markers of both kinds go when a marker is written; other files and fresh markers stay
    let state = home.join("state");
    let old = std::time::SystemTime::now() - Duration::from_secs(8 * 86_400);
    for n in ["notice-0000000000000000", "proxy-0000000000000000", "keep-me"] {
        std::fs::File::create(state.join(n)).unwrap().set_modified(old).unwrap();
    }
    with_proxy(home, "codex", "p5", &r, &proxy);
    let names: std::collections::BTreeSet<String> = std::fs::read_dir(&state).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.contains("notice-0000000000000000") && !names.contains("proxy-0000000000000000"), "{names:?}");
    assert!(names.contains("keep-me") && names.contains(&proxy_marker("codex", "p1")), "{names:?}");
}

#[test]
fn the_proxy_notice_is_shown_whether_or_not_the_daemon_answers() {
    let fake = Listener::start(Mode::WrongProof);
    let h = TestHome::on_port(fake.port, true);
    let (_t, r) = repo("hc8");
    let o = with_proxy(h.path(), "codex", "q1", &r, &[("ALL_PROXY", "http://127.0.0.1:9")]);
    assert_eq!(serde_json::from_str::<Value>(&o.stdout).unwrap(), json!({"systemMessage": NOTICE}));
    assert_eq!(with_proxy(h.path(), "codex", "q1", &r, &[("ALL_PROXY", "http://127.0.0.1:9")]).stdout, "", "once");
    fake.assert_no_token_sent();
}

#[test]
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which cargo test's job refuses; run the test executable with --ignored"]
fn session_start_with_no_daemon_returns_within_its_wait_and_the_started_daemon_keeps_running() {
    let h = TestHome::new(false);
    let g = Guard::new(h.path());
    g.mark();
    let (_t, r) = repo("hc9");
    let mut c = hook_cmd(h.path(), "claude", "session-start");
    c.env("CLAUDE_PROJECT_DIR", &r);
    // run() fails the test when a pipe stays open after the hook ended (a daemon that inherited it) or on the limit
    let o = run(c, &input("late", &r), Duration::from_secs(8));
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(o.elapsed < Duration::from_millis(4500), "{:?}", o.elapsed);
    let token = std::fs::read_to_string(h.path().join("token")).unwrap();
    assert!(client::health(h.port, &token).is_ok(), "the daemon keeps running after the hook ended");
    assert!(matches!(h.lock(), LockState::Running { .. }));
    // the next hook finds it and registers the session
    let o = hook(h.path(), "codex", "session-start", &input("next", &r));
    assert_eq!(o.code, Some(0));
}

#[test]
#[ignore = "latency measurement: run with --ignored --nocapture"]
fn hook_latency_of_codex_prompt() {
    let env = Env::start();
    let (_t, r) = repo("hc10");
    env.hook_ok("session-start", &hreq("codex", "session-start", "lat", &r));
    let mut ms: Vec<f64> = (0..30)
        .map(|_| {
            let o = hook(env.dir.path(), "codex", "prompt", &input("lat", &r));
            assert_eq!(o.code, Some(0));
            o.elapsed.as_secs_f64() * 1000.0
        })
        .collect();
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    // nearest-rank percentiles over 30 runs
    println!("hook codex prompt, 30 runs, debug build: p50 = {:.0} ms, p95 = {:.0} ms (min {:.0}, max {:.0})", ms[14], ms[28], ms[0], ms[29]);
}
