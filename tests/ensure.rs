//! `ensure` (M2c): token creation and its ACL, the daemon start and its arguments, the minimal
//! environment, the `api`-mismatch restart and the refusal path. Starts daemons, so every test holds a Guard.
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
mod common;

use common::m2c::*;
use membaton::daemon::{self, Home, LockState};
use membaton::ensure::{self, Outcome};
use membaton::{auth, client};
use std::path::Path;
use std::time::{Duration, Instant};

fn exe() -> &'static Path {
    Path::new(EXE)
}

/// Why a test that starts a daemon through the real breakaway start is ignored.
// cargo test runs the tests in Cargo's own job, whose limit flags here are 0x2000 (no BREAKAWAY_OK), so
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
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which cargo test's job refuses; run the test executable with --ignored"]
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
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which cargo test's job refuses; run the test executable with --ignored"]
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
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which cargo test's job refuses; run the test executable with --ignored"]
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
#[ignore = "the real start uses CREATE_BREAKAWAY_FROM_JOB, which cargo test's job refuses; run the test executable with --ignored"]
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
