//! The header helper (M2c): the Claude helper's output and ancestor walk, its `Bearer invalid` cases,
//! the fake-listener and replay tests, and the Codex copy (file-name dispatch, parent check, waits).
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
mod common;

use common::harness::Env;
use common::m2c::*;
use membaton::daemon::{self, LockState};
use membaton::scope::parse_host_process;
use membaton::{auth, client};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// The two tests that time the copy's 8-second wait run alone: a loaded machine adds seconds to a
/// process start, and the bound is the margin below Codex's 10-second limit.
static QUIET: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn invalid() -> Value {
    json!({"Authorization": "Bearer invalid"})
}

fn claude_args(port: u16) -> Vec<String> {
    ["mcp-headers", "--host", "claude", "--port", &port.to_string()].map(String::from).to_vec()
}

fn claude(home: &Path, port: &str) -> Out {
    let mut c = membaton(home);
    c.args(["mcp-headers", "--host", "claude", "--port", port]);
    run_short(c)
}

fn json_of(o: &Out) -> Value {
    serde_json::from_str(&o.stdout).unwrap_or_else(|e| panic!("not JSON ({e}): {:?} {}", o.stdout, o.stderr))
}

fn assert_credential(v: &Value, before_ms: i64, after_ms: i64) {
    let cred = v["Authorization"].as_str().unwrap().strip_prefix("Bearer ").unwrap();
    assert!(auth::check_derived(TOKEN, cred, auth::now_ms()), "{cred}");
    let exp: i64 = cred.split('.').nth(1).unwrap().parse().unwrap();
    assert!((before_ms + auth::DERIVED_LIFETIME_MS..=after_ms + auth::DERIVED_LIFETIME_MS).contains(&exp), "expires one hour after it was made: {exp} vs {before_ms}..{after_ms}");
}

#[test]
fn the_claude_helper_emits_a_derived_credential_and_the_ancestor_walk() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let env = Env::start();
    let before = auth::now_ms();
    let mut c = command("cmd.exe", env.dir.path());
    c.args(["/d", "/c", EXE]).args(claude_args(env.port));
    let o = run_short(c);
    let after = auth::now_ms();
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let v = json_of(&o);
    assert_eq!(v.as_object().unwrap().len(), 2, "{v}");
    assert_credential(&v, before, after);
    let pairs = parse_host_process(v["X-MemBaton-Host-Process"].as_str().unwrap()).expect("the daemon's parser accepts it");
    assert!(pairs.len() >= 2 && pairs.len() <= 8, "{pairs:?}");
    assert_eq!(pairs[0], (i64::from(o.pid), o.ctime.unwrap()), "the first pair is the cmd.exe that ran the helper");
    assert!(pairs.windows(2).all(|w| w[0].1 > w[1].1), "older and older: {pairs:?}");
    // the daemon takes it on /mcp
    let r = client::request(env.port, "POST", "/mcp", &[("Authorization", v["Authorization"].as_str().unwrap()), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")], b"{}", Duration::from_secs(10)).unwrap();
    assert_ne!(r.status, 401);
}

#[test]
fn ten_nested_cmd_processes_give_eight_pairs() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let env = Env::start();
    let mut c = command("cmd.exe", env.dir.path());
    c.args(["/d", "/c"]);
    for _ in 0..9 {
        c.args(["cmd", "/d", "/c"]);
    }
    c.arg(EXE).args(claude_args(env.port));
    let o = run_short(c);
    let v = json_of(&o);
    let pairs = parse_host_process(v["X-MemBaton-Host-Process"].as_str().unwrap_or_else(|| panic!("{v} {}", o.stderr))).unwrap();
    assert_eq!(pairs.len(), 8, "{pairs:?}");
    assert!(pairs.windows(2).all(|w| w[0].1 > w[1].1), "{pairs:?}");
}

#[test]
fn the_claude_helper_answers_bearer_invalid_for_a_wrong_port_or_a_proxy() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let env = Env::start();
    let home = env.dir.path();
    let wrong = (env.port + 1).to_string();
    for (port, cause) in [(wrong.as_str(), "differs"), ("12a", "digits"), ("0x1", "digits"), ("", "digits"), ("+1", "digits"), (" 1", "digits")] {
        let o = claude(home, port);
        assert_eq!(o.code, Some(0), "{port:?}");
        assert_eq!(json_of(&o), invalid(), "{port:?}");
        assert_last_log(&read_log(home), "claude", "mcp-headers", cause);
    }
    let port = env.port.to_string();
    for (var, value) in [("HTTP_PROXY", "http://127.0.0.1:9"), ("https_proxy", "http://127.0.0.1:9"), ("ALL_PROXY", "socks5://127.0.0.1:9")] {
        let mut c = membaton(home);
        c.args(["mcp-headers", "--host", "claude", "--port", &port]).env(var, value);
        let o = run_short(c);
        assert_eq!((o.code, json_of(&o)), (Some(0), invalid()), "{var}");
        assert_last_log(&read_log(home), "claude", "mcp-headers", "proxy");
    }
    // covered by NO_PROXY: a credential again
    let mut c = membaton(home);
    c.args(["mcp-headers", "--host", "claude", "--port", &port]).env("HTTP_PROXY", "http://127.0.0.1:9").env("NO_PROXY", "localhost, 127.0.0.1");
    assert!(json_of(&run_short(c))["Authorization"].as_str().unwrap().starts_with("Bearer mcp1."));
}

#[test]
fn a_helper_with_no_token_file_and_no_daemon_start_answers_bearer_invalid() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    // cargo test's job refuses breakaway, so the start is refused here (the start itself: the ignored test below)
    let h = TestHome::new(false);
    let g = Guard::new(h.path());
    g.mark();
    let o = claude(h.path(), &h.port.to_string());
    assert_eq!((o.code, json_of(&o)), (Some(0), invalid()));
    assert!(o.elapsed < Duration::from_secs(8), "{:?}", o.elapsed);
}

#[test]
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which cargo test's job refuses; run the test executable with --ignored"]
fn the_claude_helper_creates_the_token_and_starts_the_daemon() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let h = TestHome::new(false);
    let g = Guard::new(h.path());
    g.mark();
    let o = claude(h.path(), &h.port.to_string());
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let token = std::fs::read_to_string(h.path().join("token")).unwrap();
    let cred = json_of(&o)["Authorization"].as_str().unwrap().strip_prefix("Bearer ").unwrap().to_string();
    assert!(auth::check_derived(&token, &cred, auth::now_ms()), "{cred}");
    assert!(matches!(h.lock(), LockState::Running { .. }));
}

fn recorded_health(env: &Env) -> String {
    client::request(env.port, "GET", &format!("/health?c={}", "ab".repeat(16)), &[], b"", Duration::from_secs(5)).unwrap().text()
}

#[test]
fn a_listener_with_a_wrong_or_replayed_proof_gets_no_token_and_the_helpers_emit_only_bearer_invalid() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let real = Env::start();
    let copies = Copies::new();
    for mode in [Mode::WrongProof, Mode::Replay(recorded_health(&real))] {
        let fake = Listener::start(mode);
        let h = TestHome::on_port(fake.port, true);
        let o = claude(h.path(), &fake.port.to_string());
        assert_eq!((o.code, json_of(&o)), (Some(0), invalid()), "claude helper");
        assert_last_log(&h.log(), "claude", "mcp-headers", "proof");
        let copy = copies.copy_named(&format!("mcp-headers-codex-{}.exe", fake.port));
        let o = run_short(copies.launched(h.path(), &copy, &[]));
        assert_eq!((o.code, json_of(&o)), (Some(0), invalid()), "codex copy");
        assert_last_log(&h.log(), "codex", "mcp-headers", "proof");
        {
            // daemon stop trusts daemon.lock only while it is held; hold it with the fake's port
            let lock = daemon::acquire(h.path()).unwrap().unwrap();
            lock.publish(std::process::id(), fake.port).unwrap();
            let mut c = membaton(h.path());
            c.args(["daemon", "stop"]);
            let o = run_short(c);
            assert_ne!(o.code, Some(0));
            assert!(o.stderr.contains("proof"), "{}", o.stderr);
        }
        fake.assert_no_token_sent();
        assert_eq!(h.lock(), LockState::Free, "nothing was started");
    }
}

// ---- the Codex copy ----

fn copy_for(copies: &Copies, port: u16) -> std::path::PathBuf {
    copies.copy_named(&format!("mcp-headers-codex-{port}.exe"))
}

#[test]
fn the_copy_serves_a_credential_only_when_codex_launched_it() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let env = Env::start();
    let copies = Copies::new();
    let copy = copy_for(&copies, env.port);
    let home = env.dir.path();
    // launched by the test process: non-zero, no output, one log line
    let o = run_short(command(&copy, home));
    assert_ne!(o.code, Some(0));
    assert_eq!(o.stdout, "");
    assert_last_log(&read_log(home), "codex", "mcp-headers", "not Codex");
    // launched by cmd.exe
    let mut c = command("cmd.exe", home);
    c.args(["/d", "/c"]).arg(&copy);
    let o = run_short(c);
    assert_ne!(o.code, Some(0));
    assert_eq!(o.stdout, "");
    // launched by a parent whose image name begins with codex
    let before = auth::now_ms();
    let o = run_short(copies.launched(home, &copy, &[]));
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let v = json_of(&o);
    assert_eq!(v.as_object().unwrap().keys().collect::<Vec<_>>(), ["Authorization"]);
    assert_credential(&v, before, auth::now_ms());
}

#[test]
fn the_file_name_decides_the_behaviour_whatever_the_arguments() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let env = Env::start();
    let copies = Copies::new();
    let home = env.dir.path();
    let copy = copy_for(&copies, env.port);
    // arguments that would mean something else are ignored
    let o = run_short(copies.launched(home, &copy, &["hook", "claude", "stop", "--port", "1", "daemon", "stop"]));
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(json_of(&o)["Authorization"].as_str().unwrap().starts_with("Bearer mcp1."));
    assert!(json_of(&o).get("X-MemBaton-Host-Process").is_none());
    // the name compares without case
    let upper = copies.copy_named(&format!("MCP-HEADERS-CODEX-{}.EXE", env.port));
    let o = run_short(copies.launched(home, &upper, &[]));
    assert!(json_of(&o)["Authorization"].as_str().unwrap().starts_with("Bearer mcp1."), "{}", o.stdout);
    // another port in the name, a name that is not digits
    for name in [format!("mcp-headers-codex-{}.exe", env.port + 1), "mcp-headers-codex-x.exe".into(), "mcp-headers-codex-.exe".into(), format!("mcp-headers-codex-0{}.exe", env.port)] {
        let c = copies.copy_named(&name);
        let o = run_short(copies.launched(home, &c, &[]));
        assert_eq!((o.code, json_of(&o)), (Some(0), invalid()), "{name}");
        assert_last_log(&read_log(home), "codex", "mcp-headers", "port");
    }
    // the same flags through the CLI act as the helper too, and the parent check applies there as well
    let mut c = membaton(home);
    c.args(["mcp-headers", "--host", "codex", "--port", &env.port.to_string()]);
    let o = run_short(c);
    assert_ne!(o.code, Some(0));
    assert_last_log(&read_log(home), "codex", "mcp-headers", "not Codex");
}

#[test]
fn the_copy_refuses_an_uncovered_proxy_with_a_non_zero_exit() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let env = Env::start();
    let copies = Copies::new();
    let home = env.dir.path();
    let copy = copy_for(&copies, env.port);
    for (var, uncovered) in [("HTTP_PROXY", true), ("ALL_PROXY", true), ("all_proxy", true), ("HTTPS_PROXY", false)] {
        let mut c = copies.launched(home, &copy, &[]);
        c.env(var, "http://127.0.0.1:9");
        let o = run_short(c);
        if uncovered {
            assert_ne!(o.code, Some(0), "{var}");
            assert_eq!(o.stdout, "");
            assert_last_log(&read_log(home), "codex", "mcp-headers", "proxy");
        } else {
            assert!(json_of(&o)["Authorization"].as_str().unwrap().starts_with("Bearer mcp1."), "{var}: Codex does not apply HTTPS_PROXY to http:// URLs");
        }
    }
    let mut c = copies.launched(home, &copy, &[]);
    c.env("HTTP_PROXY", "http://127.0.0.1:9").env("NO_PROXY", " 127.0.0.1 ");
    assert!(json_of(&run_short(c))["Authorization"].as_str().unwrap().starts_with("Bearer mcp1."));
}

#[test]
fn the_copy_without_a_token_file_waits_eight_seconds_then_answers_bearer_invalid_and_creates_nothing() {
    let _q = QUIET.write().unwrap_or_else(|e| e.into_inner());
    let h = TestHome::new(false);
    let copies = Copies::new();
    let copy = copy_for(&copies, h.port);
    let o = run_short(copies.launched(h.path(), &copy, &[]));
    assert_eq!((o.code, json_of(&o)), (Some(0), invalid()));
    // the upper bound is Codex's 10-second helper limit (U25)
    assert!(o.elapsed >= Duration::from_millis(7900) && o.elapsed < Duration::from_secs(10), "{:?}", o.elapsed);
    assert!(!h.path().join("token").exists());
    assert_eq!(h.lock(), LockState::Free);
    assert_last_log(&h.log(), "codex", "mcp-headers", "token");
}

#[test]
fn the_copy_never_calls_shutdown_or_starts_a_daemon_on_an_api_mismatch() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let fake = Listener::start(Mode::Knows { api: daemon::API + 1 });
    let h = TestHome::on_port(fake.port, true);
    let copies = Copies::new();
    let copy = copy_for(&copies, fake.port);
    let o = run_short(copies.launched(h.path(), &copy, &[]));
    assert_eq!((o.code, json_of(&o)), (Some(0), invalid()));
    assert!(o.elapsed < Duration::from_secs(3), "the mismatch ends the wait at once: {:?}", o.elapsed);
    assert_last_log(&h.log(), "codex", "mcp-headers", "api");
    let reqs = fake.requests();
    assert!(!reqs.is_empty() && reqs.iter().all(|r| r.starts_with("GET /health?c=")), "{reqs:?}");
    fake.assert_no_token_sent();
    assert_eq!(h.lock(), LockState::Free);
}

#[test]
fn the_copy_waits_for_a_daemon_that_starts_two_seconds_later() {
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let h = TestHome::new(true);
    let g = Guard::new(h.path());
    let copies = Copies::new();
    let copy = copy_for(&copies, h.port);
    let home = h.path().to_path_buf();
    let starter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        let mut c = membaton(&home);
        c.args(["daemon", "run"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        c.spawn().unwrap()
    });
    g.mark();
    let o = run_short(copies.launched(h.path(), &copy, &[]));
    let mut daemon_child = starter.join().unwrap();
    let v = json_of(&o);
    assert!(v["Authorization"].as_str().unwrap().starts_with("Bearer mcp1."), "{v} {}", h.log());
    assert!(o.elapsed >= Duration::from_millis(1900) && o.elapsed < Duration::from_secs(8), "{:?}", o.elapsed);
    let _ = daemon_child.kill();
    let _ = daemon_child.wait();
}

#[test]
fn the_copy_waits_for_a_token_and_daemon_that_appear_two_seconds_later() {
    // C8, C9: Codex ran the copy before the session-start hook had written the token
    let _q = QUIET.read().unwrap_or_else(|e| e.into_inner());
    let h = TestHome::new(false);
    let g = Guard::new(h.path());
    let copies = Copies::new();
    let copy = copy_for(&copies, h.port);
    let home = h.path().to_path_buf();
    let starter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        std::fs::write(home.join("token"), TOKEN).unwrap();
        let mut c = membaton(&home);
        c.args(["daemon", "run"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        c.spawn().unwrap()
    });
    g.mark();
    let o = run_short(copies.launched(h.path(), &copy, &[]));
    let mut daemon_child = starter.join().unwrap();
    let v = json_of(&o);
    assert!(v["Authorization"].as_str().unwrap().starts_with("Bearer mcp1."), "{v} {}", h.log());
    assert!(o.elapsed >= Duration::from_millis(1900) && o.elapsed < Duration::from_secs(8), "{:?}", o.elapsed);
    let _ = daemon_child.kill();
    let _ = daemon_child.wait();
}

#[test]
fn with_no_daemon_the_copy_gives_up_after_eight_seconds_within_codexs_ten() {
    let _q = QUIET.write().unwrap_or_else(|e| e.into_inner());
    let h = TestHome::new(true);
    let copies = Copies::new();
    let copy = copy_for(&copies, h.port);
    let o = run_short(copies.launched(h.path(), &copy, &[]));
    assert_eq!((o.code, json_of(&o)), (Some(0), invalid()));
    assert!(o.elapsed >= Duration::from_millis(7900) && o.elapsed < Duration::from_secs(10), "{:?}", o.elapsed);
    assert_last_log(&h.log(), "codex", "mcp-headers", "gave up");
    assert_eq!(h.lock(), LockState::Free);
}

#[test]
fn a_stalling_listener_cannot_hold_the_copy_past_codexs_ten_seconds() {
    let _q = QUIET.write().unwrap_or_else(|e| e.into_inner());
    let fake = Listener::start(Mode::Stall);
    let h = TestHome::on_port(fake.port, true);
    let copies = Copies::new();
    let copy = copy_for(&copies, fake.port);
    let o = run_short(copies.launched(h.path(), &copy, &[]));
    assert_eq!((o.code, json_of(&o)), (Some(0), invalid()));
    assert!(o.elapsed < Duration::from_secs(10), "{:?}", o.elapsed);
    fake.assert_no_token_sent();
}
