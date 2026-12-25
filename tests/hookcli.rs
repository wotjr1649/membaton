//! The hook CLI (M2c): output, ack, Claude's project directory and parent pair, the 1.5-second limit,
//! the fake-listener tests (the time limits are in `tests/hook_timing.rs`), the notices and the latency measurement.
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
mod common;

use common::harness::*;
use common::m2c::*;
use common::*;
use membaton::daemon::LockState;
use membaton::{client, hookcli, scope};
use serde_json::{Value, json};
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
fn closed_prompt_output_preserves_the_cursor_and_redelivers_the_delta() {
    let env = Env::start();
    let (_t, r) = repo("hc-pipe");
    let home = env.dir.path();
    for sid in ["A", "B"] {
        env.hook_ok("session-start", &hreq("codex", "session-start", sid, &r));
    }
    let cursor = row(&env, "codex", "B").3;
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key":"pipe", "title":"Delta after closed pipe", "body":"b"}), None, Some("A"));
    let data = input("B", &r);
    closed_stdout(hook_cmd(home, "codex", "prompt"), &data);
    assert_eq!(row(&env, "codex", "B").3, cursor);
    assert!(read_log(home).contains("cannot write standard output"));
    assert!(!read_log(home).contains("Delta after closed pipe"));
    assert!(hook(home, "codex", "prompt", &data).stdout.contains("Delta after closed pipe"));
    assert!(row(&env, "codex", "B").3 > cursor);
    assert_eq!(hook(home, "codex", "prompt", &data).stdout, "");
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
    // stop: nothing on standard output, even after work in the tree (U28)
    std::fs::write(r.join("dirty.txt"), "x").unwrap();
    let o = hook(home, "codex", "stop", &input("B", &r));
    assert_eq!((o.code, o.stdout.as_str(), o.stderr.as_str()), (Some(0), "", ""));
}

#[test]
fn a_claude_hook_sends_the_project_dir_and_its_parent_pair() {
    let env = Env::start();
    let (t, r) = repo("hc2");
    let home = env.dir.path();
    let elsewhere = t.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    // a copy of cmd.exe named claude.exe stands in for the Claude process; the cmd.exe between it and the
    // hook is a hook shell and is skipped (0003 spec section 3)
    let claude = t.path().join("claude.exe");
    std::fs::copy(Path::new(&std::env::var("SystemRoot").unwrap()).join(r"System32\cmd.exe"), &claude).unwrap();
    let mut c = command(claude.to_str().unwrap(), home);
    c.args(["/d", "/c", "cmd.exe", "/d", "/c", EXE, "hook", "claude", "session-start"]).env("CLAUDE_PROJECT_DIR", &r);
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
fn a_codex_hook_records_its_nearest_codex_ancestor_not_its_parent() {
    let env = Env::start();
    let (t, r) = repo("hc11");
    let home = env.dir.path();
    // a copy of cmd.exe named codex.exe stands in for Codex; a plain cmd.exe between it and the hook
    let codex = t.path().join("codex.exe");
    std::fs::copy(std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into()), &codex).unwrap();
    let mut c = command(codex.to_str().unwrap(), home);
    c.args(["/d", "/c", "cmd.exe", "/d", "/c", EXE, "hook", "codex", "session-start"]);
    let o = run(c, &input("cx1", &r), Duration::from_secs(30));
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let (_, pid, ctime, _) = row(&env, "codex", "cx1");
    assert_eq!((pid, ctime), (Some(i64::from(o.pid)), o.ctime), "the codex.exe process, two levels up");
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

/// 0014 spec 6.3: a Claude subagent's session-start (any source) and Stop or StopFailure stay in the hook process.
#[test]
fn claude_subagent_starts_and_stops_send_nothing_and_log_one_line_without_the_id() {
    let fake = Listener::start(Mode::WrongProof);
    let h = TestHome::on_port(fake.port, true);
    let (_t, r) = repo("hc12");
    let id = "a1b2c3d4e5f60718";
    let body = |agent: Value, ev: &str, source: Option<&str>| {
        json!({"session_id": "s1", "cwd": r.to_string_lossy(), "transcript_path": r.join("main.jsonl").to_string_lossy(), "hook_event_name": ev, "source": source, "agent_id": agent}).to_string().into_bytes()
    };
    let go = |host: &str, event: &str, b: &[u8]| {
        let mut c = hook_cmd(h.path(), host, event);
        c.env("CLAUDE_PROJECT_DIR", &r);
        run(c, b, Duration::from_secs(30))
    };
    for (event, ev, source) in [("session-start", "SessionStart", Some("compact")), ("session-start", "SessionStart", Some("startup")), ("stop", "Stop", None), ("stop", "StopFailure", None)] {
        let lines = h.log().lines().count();
        let o = go("claude", event, &body(json!(id), ev, source));
        assert!(o.code == Some(0) && o.stdout.is_empty() && o.stderr.is_empty(), "{ev} {source:?}: exit 0 with no output");
        assert_eq!(h.log().lines().count(), lines + 1, "{ev} {source:?}: one line");
        assert_last_log(&h.log(), "claude", event, &format!("subagent {event}: not handled"));
    }
    assert!(!h.log().contains(id), "no agent id in hook.log");
    assert!(fake.requests().is_empty(), "no request");
    assert_eq!(h.lock(), LockState::Free, "no daemon was started");
    // an empty or non-string agent_id, and Codex input with one, reach the daemon as today
    for (host, agent, case) in [("claude", json!(""), "empty"), ("claude", json!(7), "number"), ("claude", Value::Null, "null"), ("codex", json!(id), "string")] {
        for (event, ev) in [("session-start", "SessionStart"), ("stop", "Stop")] {
            let before = fake.requests().len();
            go(host, event, &body(agent.clone(), ev, Some("compact")));
            assert!(fake.requests().len() > before, "{host} {case} agent_id {event}: the daemon gets the request");
            assert_last_log(&h.log(), host, event, "proof");
        }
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
                // the daemon is not confirmed: session-start shows the start-failure notice (0001 section 1)
                let want = if event == "session-start" { json!({"systemMessage": START_FAILED}).to_string() } else { String::new() };
                assert_eq!((o.code, o.stdout.as_str()), (Some(0), want.as_str()), "{host} {event}");
                assert_last_log(&h.log(), host, event, "proof");
            }
        }
        fake.assert_no_token_sent();
        assert_eq!(h.lock(), LockState::Free, "nothing was started");
    }
}

const START_FAILED: &str = "MemBaton could not start its daemon. Run `membaton doctor`.";

fn session_start(home: &Path, host: &str, sid: &str, cwd: &Path, vars: &[(&str, &str)]) -> Out {
    let mut c = hook_cmd(home, host, "session-start");
    c.env("CLAUDE_PROJECT_DIR", cwd);
    for (k, v) in vars {
        c.env(k, v);
    }
    run(c, &input(sid, cwd), Duration::from_secs(30))
}

/// U56: MCP no longer goes through a host's HTTP client, so a proxy variable shows no notice.
#[test]
fn a_proxy_variable_shows_no_notice_and_old_markers_go() {
    // a backend is set, so the no-backend notice (section 16) does not join these messages
    let env = Env::start_with(json!({"summarizer": {"backends": ["anthropic"]}}));
    let (_t, r) = repo("hc7");
    let home = env.dir.path();
    for host in ["codex", "claude"] {
        let o = session_start(home, host, "p1", &r, &[("HTTP_PROXY", "http://127.0.0.1:9"), ("HTTPS_PROXY", "x")]);
        assert_eq!((o.code, o.stdout.as_str()), (Some(0), ""), "{host}: {}", o.stderr);
    }
    // a stored decision: the injection alone
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "cache", "title": "Use Redis for the cache", "body": "decided"}), None, Some("p1"));
    let o = session_start(home, "codex", "p2", &r, &[("HTTP_PROXY", "http://127.0.0.1:9")]);
    assert!(o.stdout.contains("Use Redis for the cache") && !o.stdout.contains("systemMessage"), "the daemon's output exactly: {}", o.stdout);
    // old markers of both kinds (0.1.x's proxy-*) go when a marker is written; other files stay
    let fake = Listener::start(Mode::WrongProof);
    let h = TestHome::on_port(fake.port, true);
    let state = h.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(8 * 86_400);
    for n in ["notice-0000000000000000", "proxy-0000000000000000", "keep-me"] {
        std::fs::File::create(state.join(n)).unwrap().set_modified(old).unwrap();
    }
    session_start(h.path(), "codex", "p5", &r, &[]);
    let names: std::collections::BTreeSet<String> = std::fs::read_dir(&state).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.contains("notice-0000000000000000") && !names.contains("proxy-0000000000000000"), "{names:?}");
    assert!(names.contains("keep-me") && names.iter().any(|n| n.starts_with("notice-")), "{names:?}");
}

/// 0010 section 10: the notice at each session start while the daemon reports itself elevated.
#[test]
fn session_start_warns_at_each_start_while_the_daemon_runs_elevated() {
    let env = Env::start_with(json!({"summarizer": {"backends": ["anthropic"]}}));
    let (_t, r) = repo("hc11");
    let home = env.dir.path();
    assert_eq!(session_start(home, "codex", "e1", &r, &[]).stdout, "");
    std::fs::write(home.join("test-elevated"), "").unwrap();
    for (host, sid) in [("codex", "e2"), ("codex", "e2"), ("claude", "e3")] {
        let o = session_start(home, host, sid, &r, &[]);
        assert_eq!(serde_json::from_str::<Value>(&o.stdout).unwrap(), json!({"systemMessage": membaton::hookcli::ELEVATED_NOTICE}), "{host} {sid}");
    }
    std::fs::remove_file(home.join("test-elevated")).unwrap();
    assert_eq!(session_start(home, "codex", "e4", &r, &[]).stdout, "");
}

#[test]
fn the_start_failure_notice_is_shown_once_per_session() {
    let fake = Listener::start(Mode::WrongProof);
    let h = TestHome::on_port(fake.port, true);
    let (_t, r) = repo("hc8");
    let o = session_start(h.path(), "codex", "q1", &r, &[("ALL_PROXY", "http://127.0.0.1:9")]);
    assert_eq!(serde_json::from_str::<Value>(&o.stdout).unwrap(), json!({"systemMessage": START_FAILED}));
    assert_eq!(session_start(h.path(), "codex", "q1", &r, &[]).stdout, "", "once");
    fake.assert_no_token_sent();
}

/// Session-start, prompt, and the stop route with the input Claude's `StopFailure` or Codex's `Interrupt`
/// sends; the session row's turn and pending state, then the branch read the daemon stores in the background.
#[test]
fn stop_failure_and_interrupt_inputs_close_the_turn_set_pending_and_print_nothing() {
    let env = Env::start_with(json!({"summarizer": {"backends": ["anthropic"]}}));
    let (t, r) = repo("hc9");
    let home = env.dir.path();
    for (host, sid, event_name) in [("codex", "i1", "Interrupt"), ("claude", "i2", "StopFailure")] {
        let tp = t.path().join(format!("{sid}.jsonl"));
        std::fs::write(&tp, "{}\n").unwrap();
        // the prompt and its closing event name the same turn, as both hosts do: the session waits because that turn closed
        let body = |ev: &str| json!({"session_id": sid, "cwd": r.to_string_lossy(), "transcript_path": tp.to_string_lossy(), "hook_event_name": ev, "prompt": "fix the parser", "prompt_id": "t1", "turn_id": "t1"}).to_string().into_bytes();
        let go = |event: &str, ev: &str| {
            let mut c = hook_cmd(home, host, event);
            c.env("CLAUDE_PROJECT_DIR", &r);
            run(c, &body(ev), Duration::from_secs(30))
        };
        go("session-start", "SessionStart");
        go("prompt", "UserPromptSubmit");
        let o = go("stop", event_name);
        assert_eq!((o.code, o.stdout.as_str(), o.stderr.as_str()), (Some(0), "", ""), "{host}");
        let q = "SELECT transcript_path, turn_open, pending_ms IS NOT NULL, stop_branch FROM session WHERE host=?1 AND session_id=?2";
        let get = || env.db().query_row(q, [host, sid], |x| Ok((x.get::<_, String>(0)?, x.get::<_, i64>(1)?, x.get::<_, bool>(2)?, x.get::<_, Option<String>>(3)?))).unwrap();
        let (path, open, pending, _) = get();
        assert_eq!((path.as_str(), open, pending), (&*tp.to_string_lossy(), 0, true), "{host}");
        let t0 = std::time::Instant::now();
        while get().3.is_none() {
            assert!(t0.elapsed() < Duration::from_secs(10), "{host}: the background branch read stored nothing");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(get().3.as_deref(), Some("main"));
    }
}

#[test]
fn the_summarizer_notice_is_shown_once_per_host() {
    let env = Env::start();
    let (_t, r) = repo("hc10");
    let home = env.dir.path();
    let o = session_start(home, "codex", "n1", &r, &[]);
    assert_eq!(serde_json::from_str::<Value>(&o.stdout).unwrap(), json!({"systemMessage": membaton::summarizer::NO_BACKEND}));
    assert_eq!(session_start(home, "codex", "n2", &r, &[]).stdout, "");
    let o = session_start(home, "claude", "n3", &r, &[]);
    assert_eq!(serde_json::from_str::<Value>(&o.stdout).unwrap(), json!({"systemMessage": membaton::summarizer::NO_BACKEND}));
}

#[test]
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which an older Cargo's test job refuses; run the test executable with --ignored"]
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


/// 0016 spec 6: several prompt hooks on a cold home may each start a daemon, but only the one that takes the lock records
/// a start; the others exit at the lock. (A daemon the unelevated start created has another parent and is not counted.)
#[test]
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which an older Cargo's test job refuses; run the test executable with --ignored"]
fn concurrent_prompt_hooks_on_a_cold_home_record_one_start_and_leave_one_daemon() {
    let h = TestHome::new(false);
    let g = Guard::new(h.path());
    g.mark();
    let (_t, r) = repo("hc11");
    let outs: Vec<Out> = std::thread::scope(|s| {
        let ts: Vec<_> = (0..6).map(|i| s.spawn({
            let (home, r) = (h.path(), &r);
            move || hook(home, "codex", "prompt", &input(&format!("p{i}"), r))
        })).collect();
        ts.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(outs.iter().all(|o| o.code == Some(0)), "every hook exits 0");
    let until = std::time::Instant::now() + Duration::from_secs(15);
    while !matches!(h.lock(), LockState::Running { .. }) {
        assert!(std::time::Instant::now() < until, "no daemon published its port; {}", h.log());
        std::thread::sleep(Duration::from_millis(50));
    }
    record_daemon(&h);
    let LockState::Running { pid, .. } = h.lock() else { unreachable!() };
    assert_eq!(membaton::upgrade::read_starts(&h.path().join("state").join("starts")).len(), 1, "one start recorded");
    let hooks: Vec<u32> = outs.iter().map(|o| o.pid).collect();
    let until = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let others: Vec<u32> = children_running(&hooks, Path::new(EXE)).into_iter().filter(|&p| p != pid).collect();
        if others.is_empty() {
            break;
        }
        assert!(std::time::Instant::now() < until, "daemons {others:?} still run beside the lock holder {pid}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

// ---- 0017 P8d2, 0028: what the hook sends of the host's request identity (the first-line controls but memory off are retired) ----

fn prompt_input(sid: &str, cwd: &Path, prompt: &str, ids: &[(&str, &str)], agent: Option<&str>) -> Vec<u8> {
    let mut v = json!({"session_id": sid, "cwd": cwd.to_string_lossy(), "prompt": prompt});
    for (k, id) in ids {
        v[*k] = json!(id);
    }
    if let Some(a) = agent {
        v["agent_id"] = json!(a);
    }
    v.to_string().into_bytes()
}

#[test]
fn a_prompt_carries_a_digest_of_the_hosts_own_request_identity_and_stores_no_control_digest() {
    // a backend in the list, so the daemon captures turns (no list pauses the capture); no call is made within the test
    let env = Env::start_with(json!({"summarizer": {"backends": ["anthropic"]}}));
    let (_t, r) = repo("hc-ctl");
    let home = env.dir.path();
    // the digest each turn of the session was opened with (NULL: the request had no identity of the host's own)
    let rids = |env: &Env, sid: &str| -> Vec<Option<String>> {
        let db = env.db();
        let mut st = db.prepare("SELECT rid FROM turn WHERE host = 'codex' AND session_id = ?1 ORDER BY turn").unwrap();
        st.query_map([sid], |x| x.get(0)).unwrap().map(Result::unwrap).collect()
    };
    let control_digests = |env: &Env| -> i64 { env.db().query_row("SELECT count(*) FROM meta WHERE k LIKE 'ctlr\\_%' ESCAPE '\\'", [], |x| x.get(0)).unwrap() };
    // a Claude hook needs a Claude process above it, so its identity is read here as the hook reads it
    let (c, x) = (hookcli::request_digest(scope::Host::Claude, &json!({"prompt_id": "id-1", "turn_id": "id-1"})), hookcli::request_digest(scope::Host::Codex, &json!({"prompt_id": "id-1", "turn_id": "id-1"})));
    assert!(c.as_ref().is_some_and(|d| d.len() == 32 && d.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())) && x.is_some() && c != x, "one host's id never stands for the other's: {c:?} {x:?}");
    assert_eq!(hookcli::request_digest(scope::Host::Claude, &json!({"turn_id": "id-1"})), None, "the other host's field is no identity");
    for bad in [json!(""), json!("a b"), json!("é"), json!("x".repeat(129)), json!(5), json!(null)] {
        assert_eq!(hookcli::request_digest(scope::Host::Codex, &json!({"turn_id": bad})), None, "{bad}");
    }
    hook(home, "codex", "session-start", &input("S", &r));
    // a prompt with the host's own identity opens its turn with the digest only, never the raw identity; the other host's field gives none
    hook(home, "codex", "prompt", &prompt_input("S", &r, "please fix the parser", &[("turn_id", "id-1")], None));
    hook(home, "codex", "prompt", &prompt_input("S", &r, "continue", &[("prompt_id", "id-1")], None));
    let want = hookcli::request_digest(scope::Host::Codex, &json!({"turn_id": "id-1"}));
    assert!(want.is_some());
    assert_eq!(rids(&env, "S"), vec![want, None], "the host's own identity is sent as its digest, the other host's field as none");
    // nothing a prompt says first is a control any more: no digest of one is stored, whatever the words
    hook(home, "codex", "prompt", &prompt_input("S", &r, "continue", &[("turn_id", "id-2")], None));
    assert_eq!(control_digests(&env), 0, "no control digest is stored");
    // memory off first: the command is the one control that stays, and a marked session's later prompts store no turn
    hook(home, "codex", "session-start", &input("M", &r));
    hook(home, "codex", "prompt", &prompt_input("M", &r, "memory off", &[("turn_id", "id-3")], None));
    hook(home, "codex", "prompt", &prompt_input("M", &r, "continue", &[("turn_id", "id-4")], None));
    assert_eq!(rids(&env, "M"), Vec::<Option<String>>::new(), "an excluded session sends and stores no turn");
    assert_eq!(control_digests(&env), 0);
}
