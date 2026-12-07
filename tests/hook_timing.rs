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
use std::time::Duration;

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
