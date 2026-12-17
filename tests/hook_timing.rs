//! The hook CLI's time limits (0003 spec section 10): kept apart from `tests/hookcli.rs` so no other test of that
//! binary loads the machine while they measure, and run one at a time behind `ALONE`.
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
mod common;

use common::m2c::*;
use common::*;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static ALONE: Mutex<()> = Mutex::new(());

fn repo(tag: &str) -> (TempDir, PathBuf) {
    let t = TempDir::new(tag);
    let p = t.path().join("repo");
    new_repo(&p);
    (t, p)
}

fn input(sid: &str, cwd: &Path) -> Vec<u8> {
    json!({"session_id": sid, "cwd": cwd.to_string_lossy(), "source": "startup", "stop_hook_active": false}).to_string().into_bytes()
}

fn hook(home: &Path, host: &str, event: &str, stdin: &[u8]) -> Out {
    let mut c = membaton(home);
    c.args(["hook", host, event]);
    run(c, stdin, Duration::from_secs(30))
}

// Keep the obstructed pipe alive through the assertion, but always reap the child.
fn exits_by(mut child: std::process::Child, started: Instant, limit: Duration) -> bool {
    while started.elapsed() < limit {
        if let Some(status) = child.try_wait().unwrap() {
            return status.success();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    child.wait().unwrap();
    false
}

#[test]
fn stalled_session_start_input_is_bounded() {
    use std::process::Stdio;
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let h = TestHome::new(true);
    let mut cmd = membaton(h.path());
    cmd.args(["hook", "claude", "session-start"]).stdin(Stdio::piped()).stdout(Stdio::null());
    let started = Instant::now();
    let mut child = cmd.spawn().unwrap();
    let _open = child.stdin.take().unwrap();
    assert!(exits_by(child, started, Duration::from_millis(9700)), "startup stuck on stdin");
}

#[test]
fn stalled_prompt_output_is_bounded_and_the_delta_is_still_owed() {
    use common::harness::{Env, Era, hreq};
    use std::io::Write;
    use std::process::Stdio;
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let env = Env::start();
    let (_t, r) = repo("hc-stalled-pipe");
    for sid in ["A", "B"] {
        env.hook_ok("session-start", &hreq("codex", "session-start", sid, &r));
    }
    let positions = || env.db().query_row("SELECT cursor_seq, served_seq FROM session WHERE session_id='B'", [], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    }).unwrap();
    let before = positions().0;
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key":"pipe", "title":"Waiting delta", "body":"value"}), None, Some("A"));
    let home = env.dir.path();
    let data = input("B", &r);
    let (reader, mut writer) = std::io::pipe().unwrap();
    let mut cmd = membaton(home);
    cmd.args(["hook", "codex", "prompt"]).stdin(Stdio::piped()).stdout(writer.try_clone().unwrap());
    let started = Instant::now();
    let mut child = cmd.spawn().unwrap();
    drop(cmd);
    // Occupy the pipe before releasing stdin. Its reader stays open but consumes nothing.
    let fill = std::thread::spawn(move || writer.write_all(&[0; 1024 * 256]));
    std::thread::sleep(Duration::from_millis(100));
    child.stdin.take().unwrap().write_all(&data).unwrap();
    let finished = exits_by(child, started, Duration::from_millis(2200));
    drop(reader);
    assert!(fill.join().unwrap().is_err());
    let (cursor, served) = positions();
    assert!(served > before, "daemon must have produced a delta");
    assert_eq!(cursor, before);
    assert!(finished, "prompt stuck on stdout");
    assert!(hook(home, "codex", "prompt", &data).stdout.contains("Waiting delta"));
    assert_eq!(positions().0, served);
}

/// The hooks stop waiting at 1.5 s; 2.2 s leaves room for starting the process under load.
#[test]
fn with_no_daemon_prompt_and_stop_end_within_1_5_seconds_with_no_output() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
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
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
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
