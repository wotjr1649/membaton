//! `ensure` (M2c): token creation and its ACL, the daemon start and its arguments, the minimal
//! environment, the `api`-mismatch restart and the refusal path. Starts daemons, so every test holds a Guard.
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
mod common;

use common::m2c::*;
use membaton::daemon::{self, Home, LockState};
use membaton::ensure::{self, Outcome};
use membaton::{auth, client, upgrade};
use std::cell::Cell;
use std::path::Path;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn exe() -> &'static Path {
    Path::new(EXE)
}

/// Why a test that starts a daemon through the real breakaway start is ignored.
// an older Cargo runs the tests in its own job, whose limit flags here are 0x2000 (no BREAKAWAY_OK), so
// CREATE_BREAKAWAY_FROM_JOB is refused with ERROR_ACCESS_DENIED (evidence in the M2c report). These tests
// pass when the test executable runs outside that job: `<test exe> --ignored`.
/// The start of `ensure` without `CREATE_BREAKAWAY_FROM_JOB`: every other flag, the NUL handles and the
/// handle list are the real ones.
fn start_here(exe: &Path, args: &[String], env: &[(String, String)]) -> std::io::Result<()> {
    ensure::spawn_with(exe, args, env, false)
}

#[test]
fn ensure_starts_the_daemon_with_home_and_creates_the_token() {
    let h = TestHome::new(false);
    let g = Guard::new(h.path());
    g.mark();
    let o = ensure::ensure_with(&h.home(), exe(), Duration::from_secs(8), &start_here);
    let Outcome::Ready(r) = o else { panic!("{o:?}") };
    assert_eq!(r.port, h.port);
    assert_eq!(r.health.api, daemon::API);
    let t = std::fs::read_to_string(h.path().join("token")).unwrap();
    assert!(auth::is_hex(&t, 64), "64 hex characters and nothing else: {t:?}");
    assert_eq!(r.token, t);
    // the daemon runs on the test home (it was started with --home) and answers with its proof
    assert!(matches!(h.lock(), LockState::Running { port, .. } if port == h.port));
    assert!(client::health(h.port, &t).is_ok());
    // a second ensure only checks
    assert!(matches!(ensure::ensure(&h.home(), exe(), Duration::ZERO), Outcome::Ready(_)));
}

#[test]
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which an older Cargo's test job refuses; run the test executable with --ignored"]
fn ensure_with_the_real_breakaway_start() {
    let h = TestHome::new(false);
    let g = Guard::new(h.path());
    g.mark();
    let o = ensure::ensure(&h.home(), exe(), Duration::from_secs(8));
    record_daemon(&h);
    assert!(matches!(o, Outcome::Ready(_)), "{o:?}");
    assert!(matches!(h.lock(), LockState::Running { .. }));
}

/// 0010 section 10 from an elevated caller: the daemon `ensure` starts runs with the shell's unelevated token, shows no
/// window and proves the token this elevated test created.
#[test]
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which an older Cargo's test job refuses; run the test executable with --ignored"]
fn an_elevated_ensure_starts_an_unelevated_daemon_without_a_window() {
    if !elevated_or_skip("an_elevated_ensure_starts_an_unelevated_daemon_without_a_window") {
        return;
    }
    let h = TestHome::new(false);
    let g = Guard::new(h.path());
    g.mark();
    let o = ensure::ensure(&h.home(), exe(), Duration::from_secs(8));
    record_daemon(&h);
    // Ready: its /health proof checked out under the token this process created
    assert!(matches!(o, Outcome::Ready(_)), "{o:?} {}", h.log());
    let LockState::Running { pid, .. } = h.lock() else { panic!("no daemon holds the lock") };
    assert!(!process_elevated(pid), "the daemon runs elevated; {}", h.log());
    assert_eq!(visible_windows(pid), 0, "the daemon has a visible window");
    assert!(!h.log().contains("unelevated start failed"), "{}", h.log());
}

/// A command line over the 1,024 characters `CreateProcessWithTokenW` takes: logged, then started as before.
#[test]
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which an older Cargo's test job refuses; run the test executable with --ignored"]
fn a_command_line_over_1024_characters_falls_back_and_still_starts() {
    if !elevated_or_skip("a_command_line_over_1024_characters_falls_back_and_still_starts") {
        return;
    }
    let h = TestHome::new(false);
    let cmd = ensure::windows_dir().unwrap().join("System32").join("cmd.exe");
    // `rem` ignores the rest; `--home` names the hook.log the fallback writes to
    let args = ["/d", "/c", "rem", "--home", &h.path().to_string_lossy(), &"x".repeat(1100)].map(String::from);
    let child = ensure::spawn_child(&cmd, &args, &ensure::daemon_env().unwrap(), true).expect("the fallback start");
    assert_eq!(child.wait(Duration::from_secs(10)), Some(0));
    assert_last_log(&h.log(), "membaton", "start", "unelevated start failed: CreateProcessWithTokenW: ");
    assert!(h.log().contains("; starting elevated"), "{}", h.log());
}

#[test]
fn the_daemon_arguments_carry_home_only_for_a_test_home() {
    let test = Home { dir: "C:\\x y\\home".into(), test: true };
    assert_eq!(ensure::daemon_args(&test), ["daemon", "run", "--home", "C:\\x y\\home"]);
    let real = Home { dir: "C:\\x".into(), test: false };
    assert_eq!(ensure::daemon_args(&real), ["daemon", "run"]);
}

#[test]
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which an older Cargo's test job refuses; run the test executable with --ignored"]
fn membaton_ensure_exits_zero_when_the_daemon_answers() {
    let h = TestHome::new(false);
    let g = Guard::new(h.path());
    g.mark();
    let o = run_short({
        let mut c = membaton(h.path());
        c.arg("ensure");
        c
    });
    record_daemon(&h);
    assert_eq!((o.code, o.stdout.as_str()), (Some(0), ""), "{}", o.stderr);
    assert!(matches!(h.lock(), LockState::Running { .. }));
}

#[test]
fn ensure_creates_no_token_while_daemon_lock_is_held() {
    let h = TestHome::new(false);
    let _lock = daemon::acquire(h.path()).unwrap().unwrap();
    let o = ensure::ensure(&h.home(), exe(), Duration::ZERO);
    assert!(matches!(&o, Outcome::Error(e) if e.contains("daemon.lock")), "{o:?}");
    assert!(!h.path().join("token").exists());
    assert!(ensure::ensure_token(h.path()).is_err());
    assert!(!h.path().join("token").exists());
}

#[test]
fn ensure_without_daemon_port_in_a_test_home_starts_nothing() {
    let h = TestHome::new(true);
    std::fs::remove_file(h.path().join("settings.json")).unwrap();
    let o = ensure::ensure(&h.home(), exe(), Duration::from_secs(1));
    assert!(matches!(&o, Outcome::Error(e) if e.contains("daemon.port")), "{o:?}");
    assert_eq!(h.lock(), LockState::Free);
    let c = run_short({
        let mut c = membaton(h.path());
        c.arg("ensure");
        c
    });
    assert_ne!(c.code, Some(0));
    assert!(c.stderr.contains("daemon.port"), "{}", c.stderr);
    assert_eq!(h.lock(), LockState::Free);
}

/// The DACL of `path` as an SDDL string, read back through the API.
fn sddl(path: &Path) -> String {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
    let w: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
    // SAFETY: valid out pointers; the descriptor and the string are freed with LocalFree.
    unsafe {
        let mut sd = std::ptr::null_mut();
        let err = GetNamedSecurityInfoW(w.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut sd);
        assert_eq!(err, 0, "GetNamedSecurityInfoW");
        let mut s = std::ptr::null_mut();
        assert_ne!(ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut s, std::ptr::null_mut()), 0);
        let n = (0..).take_while(|&i| *s.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s.cast());
        LocalFree(sd);
        text
    }
}

#[test]
fn the_token_file_has_a_protected_dacl_with_one_entry_for_the_current_user() {
    let h = TestHome::new(false);
    let t = ensure::ensure_token(h.path()).unwrap();
    assert_eq!(std::fs::read_to_string(h.path().join("token")).unwrap(), t);
    let s = sddl(&h.path().join("token"));
    assert!(s.starts_with("D:P("), "protected DACL: {s}");
    assert_eq!(s.matches('(').count(), 1, "one entry: {s}");
    assert!(s.contains("(A;;FA;;;"), "full access: {s}");
    // the trustee is compared as a full SID string: SDDL abbreviates some accounts (LA for the built-in Administrator)
    assert!(membaton::doctor::user_only(&h.path().join("token")).unwrap(), "the entry is the current user's: {s}");
    // the home folder's own DACL is inherited and not protected, so the protection is the file's own
    assert!(!sddl(h.path()).starts_with("D:P("));
}

#[test]
fn concurrent_creation_leaves_one_token() {
    let h = TestHome::new(false);
    let dir = h.path().to_path_buf();
    let tokens: Vec<String> = (0..8)
        .map(|_| {
            let d = dir.clone();
            std::thread::spawn(move || ensure::ensure_token(&d).unwrap())
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect();
    let on_disk = std::fs::read_to_string(h.path().join("token")).unwrap();
    assert!(auth::is_hex(&on_disk, 64));
    assert!(tokens.iter().all(|t| *t == on_disk), "every thread ends with the one token: {tokens:?}");
}

#[test]
fn the_daemon_environment_is_minimal_and_nothing_is_inherited() {
    let env = ensure::daemon_env().unwrap();
    let names: Vec<&str> = env.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["USERPROFILE", "LOCALAPPDATA", "APPDATA", "TEMP", "SystemRoot", "windir", "PATH"]);
    let get = |n: &str| env.iter().find(|(k, _)| k == n).unwrap().1.clone();
    assert_eq!(get("PATH"), format!("{}\\System32", get("SystemRoot")));
    assert_eq!(get("windir"), get("SystemRoot"));
    assert_eq!(get("TEMP"), format!("{}\\Temp", get("LOCALAPPDATA")));
    assert_eq!(std::path::PathBuf::from(get("USERPROFILE")), daemon::profile_dir().unwrap());
    assert!(get("APPDATA").ends_with("Roaming") || get("APPDATA").contains("AppData"));
    // the block holds exactly these, sorted by name, ended by an extra NUL; the test's own variables are not in it
    let block = ensure::env_block(&env);
    let text = String::from_utf16(&block).unwrap();
    let entries: Vec<&str> = text.trim_end_matches('\0').split('\0').collect();
    assert_eq!(entries.len(), 7, "{entries:?}");
    let mut sorted = entries.clone();
    sorted.sort_by_key(|e| e.split('=').next().unwrap().to_uppercase());
    assert_eq!(entries, sorted);
    assert!(text.ends_with("\0\0"));
    assert!(!entries.iter().any(|e| e.starts_with("CARGO") || e.starts_with("MEMBATON")), "{entries:?}");
}

#[test]
fn a_refused_breakaway_starts_nothing_and_is_reported() {
    let h = TestHome::new(true);
    let called = std::cell::Cell::new(0);
    let refuse = |_: &Path, _: &[String], _: &[(String, String)]| {
        called.set(called.get() + 1);
        Err(std::io::Error::from_raw_os_error(5)) // ERROR_ACCESS_DENIED
    };
    let o = ensure::ensure_with(&h.home(), exe(), Duration::from_secs(2), &refuse);
    assert!(matches!(&o, Outcome::BreakawayRefused(m) if m.contains("cannot start")), "{o:?}");
    assert_eq!(called.get(), 1);
    assert_eq!(h.lock(), LockState::Free);
    // another spawn error is an error, not a refusal
    let o = ensure::ensure_with(&h.home(), exe(), Duration::ZERO, &|_: &Path, _: &[String], _: &[(String, String)]| Err(std::io::Error::from_raw_os_error(2)));
    assert!(matches!(o, Outcome::Error(_)), "{o:?}");
}

#[test]
fn a_daemon_with_another_api_gets_an_authenticated_shutdown_and_is_replaced() {
    let port = free_port();
    let h = TestHome::on_port(port, true);
    let g = Guard::new(h.path());
    let fake = Listener::start_on(port, Mode::Knows { api: daemon::API + 1 });
    g.mark();
    // only the exe itself replaces an older daemon: `exe` is this test binary, and the real daemon starts
    let me = std::env::current_exe().unwrap();
    let o = ensure::ensure_with(&h.home(), &me, Duration::from_secs(8), &|_: &Path, a: &[String], e: &[(String, String)]| start_here(exe(), a, e));
    let Outcome::Ready(r) = o else { panic!("{o:?}") };
    assert_eq!(r.health.api, daemon::API);
    let reqs = fake.requests();
    let shutdown: Vec<_> = reqs.iter().filter(|r| r.starts_with("POST /admin/shutdown")).collect();
    assert_eq!(shutdown.len(), 1, "{reqs:?}");
    assert!(shutdown[0].contains(&format!("Bearer {TOKEN}")));
    assert!(matches!(h.lock(), LockState::Running { .. }), "a real daemon answers now");
    drop(fake);
}

#[test]
fn a_daemon_with_another_api_is_kept_when_not_running_as_the_exe() {
    let h = TestHome::new(true);
    let fake = Listener::start_on(h.port, Mode::Knows { api: daemon::API + 1 });
    let o = ensure::ensure_with(&h.home(), exe(), Duration::from_secs(1), &start_here);
    let Outcome::Error(e) = &o else { panic!("{o:?}") };
    assert_eq!(*e, format!("the running daemon 0.0.1 (api {}) differs from this MemBaton {} (api {}); not replacing it", daemon::API + 1, daemon::VERSION, daemon::API));
    assert!(!fake.requests().iter().any(|r| r.starts_with("POST /admin/shutdown")));
}

#[test]
fn a_wrong_proof_starts_nothing_and_sends_no_token() {
    for mode in [Mode::WrongProof, Mode::Replay(String::new())] {
        let fake = Listener::start(mode);
        let h = TestHome::on_port(fake.port, true);
        let o = ensure::ensure(&h.home(), exe(), Duration::from_secs(1));
        assert!(matches!(o, Outcome::WrongProof(_)), "{o:?}");
        assert_eq!(h.lock(), LockState::Free);
        fake.assert_no_token_sent();
    }
}

#[test]
fn health_probe_outcomes_and_one_total_deadline() {
    let stall = Listener::start(Mode::Stall);
    let t = Instant::now();
    let p = client::probe(stall.port, Some(TOKEN), Instant::now() + Duration::from_millis(400));
    assert!(matches!(p, client::Probe::NoAnswer(_)), "{p:?}");
    assert!(t.elapsed() < Duration::from_millis(900), "{:?}", t.elapsed());
    let closed = free_port();
    assert!(matches!(client::probe(closed, Some(TOKEN), Instant::now() + Duration::from_secs(1)), client::Probe::NoAnswer(_)));
    let wrong = Listener::start(Mode::WrongProof);
    assert!(matches!(client::probe(wrong.port, Some(TOKEN), Instant::now() + Duration::from_secs(1)), client::Probe::WrongProof(_)));
    let knows = Listener::start(Mode::Knows { api: 7 });
    assert_eq!(client::probe(knows.port, Some(TOKEN), Instant::now() + Duration::from_secs(1)), client::Probe::Ok(client::Health { version: "0.0.1".into(), api: 7, elevated: false }));
    assert!(matches!(client::probe(knows.port, None, Instant::now() + Duration::from_secs(1)), client::Probe::WrongProof(_)), "no token, no proof");
    assert!(matches!(client::probe(knows.port, Some(&TOKEN.replace('a', "b")), Instant::now() + Duration::from_secs(1)), client::Probe::WrongProof(_)));
}

// ---- 0016 spec 6: one budget, the probe windows, the lock first and the daemon's own start record; rows 1 and 2 ----

/// `state/starts` of the test home.
fn starts(h: &TestHome) -> Vec<i64> {
    upgrade::read_starts(&h.path().join("state").join("starts"))
}

/// Five starts within the last minute: the guard is full.
fn fill_guard(h: &TestHome) {
    let now = auth::now_ms();
    std::fs::create_dir_all(h.path().join("state")).unwrap();
    std::fs::write(h.path().join("state").join("starts"), (0..5).rev().map(|i| format!("{}\n", now - 1000 - i)).collect::<String>()).unwrap();
}

/// `membaton daemon run` on the test home, started by hand (no breakaway).
fn daemon_run(h: &TestHome) -> std::process::Child {
    let mut c = membaton(h.path());
    c.args(["daemon", "run"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c.spawn().unwrap()
}

fn wait_running(h: &TestHome) {
    let until = Instant::now() + Duration::from_secs(15);
    while !matches!(h.lock(), LockState::Running { .. }) {
        assert!(Instant::now() < until, "no daemon published its port; hook.log: {}", h.log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A start that only counts its calls.
fn counter(n: &Cell<u32>) -> impl Fn(&Path, &[String], &[(String, String)]) -> std::io::Result<()> + '_ {
    move |_: &Path, _: &[String], _: &[(String, String)]| {
        n.set(n.get() + 1);
        Ok(())
    }
}

/// A refused port costs one 100-ms connect window, not the budget: a prompt's ensure on a cold home starts at once.
#[test]
fn a_refused_port_costs_one_connect_window() {
    let h = TestHome::new(true);
    let n = Cell::new(0);
    let t = Instant::now();
    let o = ensure::ensure_with(&h.home(), exe(), Duration::ZERO, &counter(&n));
    let took = t.elapsed();
    assert!(matches!(o, Outcome::NoAnswer(_)), "{o:?}");
    assert_eq!(n.get(), 1);
    assert!(took < Duration::from_millis(600), "{took:?}");
}

/// The probe windows: a refused port ends within the 100-ms connect window, a listener that never answers after the 1-s
/// answer window, each within a later deadline, and a nearer deadline ends either first.
#[test]
fn the_probe_connects_within_100_ms_and_waits_1_s_for_the_answer() {
    let far = || Instant::now() + Duration::from_secs(5);
    let t = Instant::now();
    assert!(matches!(ensure::probe(free_port(), Some(TOKEN), far()), client::Probe::NoAnswer(_)));
    assert!(t.elapsed() < Duration::from_millis(500), "refused: {:?}", t.elapsed());
    let stall = Listener::start(Mode::Stall);
    let t = Instant::now();
    assert!(matches!(ensure::probe(stall.port, Some(TOKEN), far()), client::Probe::NoAnswer(_)));
    assert!(t.elapsed() >= Duration::from_millis(950) && t.elapsed() < Duration::from_millis(1600), "never answers: {:?}", t.elapsed());
    let t = Instant::now();
    assert!(matches!(ensure::probe(stall.port, Some(TOKEN), Instant::now() + Duration::from_millis(300)), client::Probe::NoAnswer(_)));
    assert!(t.elapsed() < Duration::from_millis(800), "the deadline first: {:?}", t.elapsed());
    let knows = Listener::start(Mode::Knows { api: daemon::API });
    assert!(matches!(ensure::probe(knows.port, Some(TOKEN), far()), client::Probe::Ok(_)));
}

/// A listener that accepts and never answers: each probe costs at most its 1-s answer window, and ensure ends at its
/// budget, 1 s without a wait (prompt, stop) and 3 s with one (session-start).
#[test]
fn a_listener_that_never_answers_holds_ensure_to_its_budget() {
    let stall = Listener::start(Mode::Stall);
    for (wait, budget) in [(Duration::ZERO, Duration::from_secs(1)), (Duration::from_secs(3), Duration::from_secs(3))] {
        let h = TestHome::on_port(stall.port, true);
        let n = Cell::new(0);
        let t = Instant::now();
        let o = ensure::ensure_with(&h.home(), exe(), wait, &counter(&n));
        let took = t.elapsed();
        assert!(matches!(o, Outcome::NoAnswer(_)), "{o:?}");
        assert_eq!(n.get(), 1, "nothing answered and daemon.lock is free: one start");
        assert!(took >= budget - Duration::from_millis(100) && took < budget + Duration::from_millis(500), "{wait:?}: {took:?}");
    }
}

/// Row 2: after its shutdown request to a daemon of another api, ensure waits at most 1 s for daemon.lock to be free,
/// then starts, also without a wait (a prompt or stop hook).
#[test]
fn after_its_shutdown_request_ensure_waits_up_to_1_s_for_a_free_lock_then_starts() {
    // only the exe itself replaces an older daemon: `exe` is this test binary
    let me = std::env::current_exe().unwrap();
    for (wait, free_after) in [(Duration::ZERO, Some(300)), (Duration::ZERO, None), (Duration::from_secs(3), None)] {
        let port = free_port();
        let h = TestHome::on_port(port, true);
        let fake = Listener::start_on(port, Mode::Knows { api: daemon::API + 1 });
        // the old daemon's lock, held by this test: freed 300 ms in, or kept
        let lock = daemon::acquire(h.path()).unwrap().unwrap();
        let held = match free_after {
            Some(ms) => {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(ms));
                    drop(lock);
                });
                None
            }
            None => Some(lock),
        };
        let n = Cell::new(0);
        let t = Instant::now();
        let o = ensure::ensure_with(&h.home(), &me, wait, &counter(&n));
        let took = t.elapsed();
        assert!(fake.requests().iter().any(|r| r.starts_with("POST /admin/shutdown")), "{wait:?} {free_after:?}: {o:?}");
        if free_after.is_some() {
            assert_eq!(n.get(), 1, "the lock was freed within 1 s: started; {o:?}");
        } else {
            assert_eq!(n.get(), 0, "{o:?}");
            assert!(matches!(&o, Outcome::NoAnswer(c) if c.contains("still holds daemon.lock")), "{o:?}");
            assert!(took >= Duration::from_millis(900) && took < Duration::from_millis(1800), "at most 1 s for the lock, also with a wait: {took:?}");
        }
        drop(held);
    }
}

/// Row 1: while upgrade.lock is held, a caller that waits keeps polling `/health` to its deadline (the update's daemon may
/// answer), and one that does not wait (a prompt) gets the cause at once; nothing is started.
#[test]
fn during_an_update_a_waiting_ensure_polls_health_to_its_deadline() {
    let h = TestHome::new(true);
    let held = upgrade::hold_lock(&h.home(), Duration::ZERO).unwrap().unwrap();
    let n = Cell::new(0);
    let updating = Outcome::Updating("an update is running".into());
    let t = Instant::now();
    assert_eq!(ensure::ensure_with(&h.home(), exe(), Duration::ZERO, &counter(&n)), updating);
    assert!(t.elapsed() < Duration::from_millis(800), "{:?}", t.elapsed());
    let t = Instant::now();
    assert_eq!(ensure::ensure_with(&h.home(), exe(), Duration::from_secs(3), &counter(&n)), updating);
    let took = t.elapsed();
    assert!(took >= Duration::from_millis(2900) && took < Duration::from_millis(3600), "{took:?}");
    // the update's daemon answers 500 ms into the wait
    let port = h.port;
    let late = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        Listener::start_on(port, Mode::Knows { api: daemon::API })
    });
    let o = ensure::ensure_with(&h.home(), exe(), Duration::from_secs(3), &counter(&n));
    assert!(matches!(o, Outcome::Ready(_)), "{o:?}");
    assert_eq!(n.get(), 0, "nothing is started during an update");
    drop(late.join().unwrap());
    // the same while daemon.lock is held and empty (the update's daemon starting) or published by a daemon that does not
    // answer: the whole wait, then the update's cause
    let lock = daemon::acquire(h.path()).unwrap().unwrap();
    for published in [false, true] {
        if published {
            lock.publish(4242, h.port).unwrap();
        }
        let t = Instant::now();
        assert_eq!(ensure::ensure_with(&h.home(), exe(), Duration::from_secs(3), &counter(&n)), updating, "published {published}");
        let took = t.elapsed();
        assert!(took >= Duration::from_millis(2900) && took < Duration::from_millis(3600), "published {published}: {took:?}");
        assert_eq!(ensure::ensure_with(&h.home(), exe(), Duration::ZERO, &counter(&n)), updating, "a prompt, published {published}");
    }
    assert_eq!(n.get(), 0);
    drop(lock);
    drop(held);
}

/// A token file still being written (incomplete) is retried only to the caller's deadline: a prompt's ensure ends by its 1 s.
#[test]
fn an_incomplete_token_is_retried_only_to_the_deadline() {
    let h = TestHome::new(false);
    std::fs::write(h.path().join("token"), "0123").unwrap();
    let t = Instant::now();
    let o = ensure::ensure_with(&h.home(), exe(), Duration::ZERO, &counter(&Cell::new(0)));
    let took = t.elapsed();
    assert!(matches!(o, Outcome::Error(_)), "{o:?}");
    assert!(took >= Duration::from_millis(950) && took < Duration::from_millis(1300), "{took:?}");
}

/// Concurrent cold starts may each spawn, but only the daemon that takes the lock records a start; the others exit at
/// the lock.
#[test]
fn concurrent_ensures_record_one_start_and_leave_one_daemon() {
    let h = TestHome::new(false);
    let g = Guard::new(h.path());
    g.mark();
    let children = Mutex::new(Vec::new());
    let spawn = |e: &Path, a: &[String], env: &[(String, String)]| {
        children.lock().unwrap().push(ensure::spawn_child(e, a, env, false)?);
        Ok(())
    };
    let outcomes: Vec<Outcome> = std::thread::scope(|s| {
        let ts: Vec<_> = (0..6).map(|_| s.spawn(|| ensure::ensure_with(&h.home(), exe(), Duration::from_secs(8), &spawn))).collect();
        ts.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(outcomes.iter().all(|o| matches!(o, Outcome::Ready(_))), "{outcomes:?}");
    assert_eq!(starts(&h).len(), 1, "only the daemon that took the lock recorded a start");
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let running = children.lock().unwrap().iter().filter(|c| c.wait(Duration::ZERO).is_none()).count();
        if running == 1 {
            break;
        }
        assert!(Instant::now() < until, "{running} of the started daemons still run");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(matches!(h.lock(), LockState::Running { .. }));
}

/// `daemon run` by hand with a full guard: the sixth start runs and is recorded (only ensure refuses); a second daemon
/// exits at the lock and records nothing.
#[test]
fn a_daemon_run_by_hand_takes_its_lock_and_records_its_start_past_a_full_guard() {
    let h = TestHome::new(true);
    let g = Guard::new(h.path());
    g.mark();
    fill_guard(&h);
    let before = auth::now_ms();
    let mut d = daemon_run(&h);
    wait_running(&h);
    let s = starts(&h);
    assert_eq!(s.len(), 6, "the sixth start is recorded and not refused");
    assert!(s[5] >= before, "{s:?}");
    let mut c = membaton(h.path());
    c.args(["daemon", "run"]);
    let o = run_short(c);
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(o.stderr.contains("another MemBaton daemon is running"), "{}", o.stderr);
    assert_eq!(starts(&h).len(), 6, "a daemon that did not take the lock records nothing");
    assert!(matches!(ensure::ensure(&h.home(), exe(), Duration::ZERO), Outcome::Ready(_)), "a daemon answers: no start, no refusal");
    drop(g);
    let _ = d.kill();
    let _ = d.wait();
}

/// A daemon that fails after its lock (no token, an invalid one, a failed database open, a port in use) has taken the lock
/// first, so it recorded its start; it frees the lock and exits.
#[test]
fn a_daemon_that_fails_after_its_lock_records_its_start_frees_the_lock_and_exits() {
    let fail = |h: &TestHome, what: &str| {
        let mut c = membaton(h.path());
        c.args(["daemon", "run"]);
        let o = run_short(c);
        assert_ne!(o.code, Some(0), "{what}");
        assert_eq!(h.lock(), LockState::Free, "{what}");
        assert_eq!(starts(h).len(), 1, "{what}: it took the lock first, so it recorded its start");
        o
    };
    fail(&TestHome::new(false), "no token");
    let h = TestHome::new(true);
    std::fs::write(h.path().join("token"), "not a token").unwrap();
    fail(&h, "an invalid token");
    let h = TestHome::new(true);
    std::fs::create_dir(h.path().join("membaton.db")).unwrap();
    fail(&h, "a failed database open");
    let h = TestHome::new(true);
    let _taken = membaton::port::bind_exclusive(h.port).unwrap();
    assert_eq!(fail(&h, "a port in use").code, Some(daemon::EXIT_BIND_REFUSED));
}

/// A settings error still serves (prune stopped), and a start record that cannot be written is logged while the daemon
/// goes on.
#[test]
fn a_settings_error_still_serves_and_a_failed_start_record_is_logged() {
    let h = TestHome::new(true);
    let g = Guard::new(h.path());
    g.mark();
    std::fs::write(h.path().join("settings.json"), serde_json::json!({"daemon": {"port": h.port}, "summarizer": {"stuck_retry_minutes": -1}}).to_string()).unwrap();
    // a folder where the record's file goes: the record cannot be written
    std::fs::create_dir_all(h.path().join("state").join("starts")).unwrap();
    let mut d = daemon_run(&h);
    wait_running(&h);
    assert!(client::health(h.port, TOKEN).is_ok(), "the daemon serves");
    assert!(h.log().lines().any(|l| l.contains(" daemon start cannot record the start in state/starts: ")), "{}", h.log());
    drop(g);
    let _ = d.kill();
    let _ = d.wait();
}
