//! Update and handoff (0003 spec sections 7 and 8, plan D3): the guard, the swap and its restore, the sweep,
//! the start storm guard, the session-start check and notices, and the upgrader's handoff and rollback with
//! fake daemons (`examples/fake_daemon.rs`) started without breakaway (an older Cargo's test job refuses it).
// MEMBATON_TEST_HOME and --home work only in debug builds.
#![cfg(debug_assertions)]
use crate::common;

use common::TempDir;
use common::m2c::*;
use membaton::daemon::{self, Home, LockState};
use membaton::ensure::{self, Outcome};
use membaton::hookcli::{StartCause, port_cause, start_failure_notice};
use membaton::release::Version;
use membaton::upgrade::{self, Guard, Limits, Run};
use membaton::{client, proc};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

fn fake(version: &str, mode: &str, migrate_ms: u64) -> Vec<u8> {
    fake_cfg(json!({"version": version, "mode": mode, "migrate_ms": migrate_ms}))
}

/// The fake daemon with this `#FAKECFG` object.
fn fake_cfg(cfg: serde_json::Value) -> Vec<u8> {
    let exe = Path::new(EXE).with_file_name("examples").join("fake_daemon.exe");
    let mut b = std::fs::read(&exe).expect("examples/fake_daemon.exe: cargo test builds the examples");
    b.extend(format!("\n#FAKECFG{cfg}").as_bytes());
    b
}

fn sha(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn limits() -> Limits {
    let s = Duration::from_secs;
    Limits { migrate: s(3), stop: s(3), start: s(3), health: s(3), retry: s(1), bind_retry: s(1), breakaway: false }
}

/// A test home with the test token, an install folder with an old fake exe, and a folder for the new one.
struct Lab {
    h: TestHome,
    src: TempDir,
}

impl Lab {
    fn new(old_mode: &str) -> Lab {
        Lab::with_old("0.1.0", old_mode)
    }

    fn with_old(version: &str, old_mode: &str) -> Lab {
        let lab = Lab { h: TestHome::new(true), src: TempDir::new("upgrade-src") };
        // no test here exercises the 10-s --version limit; a fresh exe's first start on a loaded machine can take longer
        std::fs::write(lab.h.path().join("test-version-timeout-ms"), "60000").unwrap();
        std::fs::create_dir_all(lab.dir()).unwrap();
        std::fs::write(lab.live(), fake(version, old_mode, 0)).unwrap();
        lab
    }

    fn home(&self) -> Home {
        self.h.home()
    }

    fn dir(&self) -> PathBuf {
        self.h.path().join("install")
    }

    fn live(&self) -> PathBuf {
        self.dir().join("membaton.exe")
    }

    /// Starts the installed exe as the daemon and waits until it holds the lock with its port.
    fn start_old(&self) {
        ensure::spawn_child(&self.live(), &ensure::daemon_args(&self.home()), &ensure::daemon_env().unwrap(), false).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !matches!(self.h.lock(), LockState::Running { .. }) {
            assert!(Instant::now() < until, "the old daemon did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A release.json for `version` whose hash is that of `bytes`, written with the new exe; its path.
    fn release(&self, version: &str, bytes: &[u8], hash_of: &[u8]) -> (PathBuf, PathBuf) {
        let exe = self.src.path().join("new.exe");
        std::fs::write(&exe, bytes).unwrap();
        let rel = self.src.path().join("release.json");
        let url = format!("https://github.com/wotjr1649/membaton/releases/download/v{version}/membaton.exe");
        std::fs::write(&rel, json!({"version": version, "api": 1, "url": url, "sha256": sha(hash_of)}).to_string()).unwrap();
        (rel, exe)
    }

    fn upgrade(&self, new: &[u8]) -> Run {
        self.upgrade_with(new, &limits())
    }

    fn upgrade_with(&self, new: &[u8], l: &Limits) -> Run {
        let (rel, exe) = self.release("9.2.0", new, new);
        upgrade::run(&self.home(), &rel, Some(&exe), l)
    }

    /// The handoff's and rollback's stages with their elapsed ms (debug builds, test home), for failure messages.
    fn stages(&self) -> String {
        std::fs::read_to_string(self.h.path().join("test-stages")).unwrap_or_default()
    }

    /// The elapsed ms of the first stage that starts with `name`.
    fn stage_ms(&self, name: &str) -> Option<u64> {
        self.stages().lines().find(|l| l.starts_with(name)).and_then(|l| l.rsplit(' ').nth(1)?.parse().ok())
    }

    fn live_version(&self) -> String {
        let o = std::process::Command::new(self.live()).arg("--version").output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// The version of the daemon that answers with a correct proof.
    fn answering(&self) -> Option<String> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let client::Probe::Ok(h) = client::probe(self.h.port, Some(TOKEN), Instant::now() + Duration::from_secs(1)) {
                return Some(h.version);
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn starts(&self) -> Vec<String> {
        std::fs::read_to_string(self.h.path().join("fake-starts")).unwrap_or_default().lines().map(String::from).collect()
    }

    fn guard(&self) -> Guard {
        upgrade::read_guard(&self.home())
    }

    fn done(outcome: &str) -> impl Fn(&Run) -> bool + '_ {
        move |r| matches!(r, Run::Done { outcome: o, .. } if o == outcome)
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for line in self.starts() {
            // `<pid> <version> <mode> <creation time>`: only a process of that identity is ended, through the handle that
            // checked it, so a reused pid is never hit
            let mut w = line.split(' ');
            let (Some(Ok(pid)), Some(Ok(ctime))) = (w.next().map(str::parse::<u32>), w.nth(2).map(str::parse::<i64>)) else { continue };
            if let Some(p) = proc::Process::open_to_end(pid).filter(|p| p.ctime() == Some(ctime)) {
                if !p.wait(Duration::ZERO) {
                    p.end();
                }
                p.wait(Duration::from_secs(10));
            }
        }
        let until = Instant::now() + Duration::from_secs(5);
        while self.h.lock() != LockState::Free && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn cause(r: &Run) -> String {
    match r {
        Run::Done { cause, .. } => cause.clone().unwrap_or_default(),
        Run::Skipped(c) => c.clone(),
    }
}

// ---- the handoff ----

#[test]
fn an_update_hands_over_on_the_same_port_and_sweeps_the_helper_copies() {
    let lab = Lab::new("ok");
    let helpers = lab.h.path().join("bin");
    std::fs::create_dir_all(&helpers).unwrap();
    let copy = helpers.join(format!("mcp-headers-codex-{}.exe", lab.h.port));
    std::fs::write(&copy, b"old helper").unwrap();
    lab.start_old();
    assert_eq!(lab.answering().as_deref(), Some("0.1.0"));
    let new = fake("9.2.0", "ok", 0);
    let r = lab.upgrade(&new);
    assert!(Lab::done("updated")(&r), "{r:?}");
    assert_eq!(lab.answering().as_deref(), Some("9.2.0"));
    assert_eq!(lab.live_version(), "membaton 9.2.0");
    assert!(!copy.exists() && !helpers.exists(), "0.1.x's helper copy and its empty folder are swept");
    let g = lab.guard();
    assert_eq!((g.target.as_deref(), g.outcome.as_deref(), g.attempts.len()), (Some("9.2.0"), Some("updated"), 1));
    assert!(lab.h.log().contains("9.2.0 updated"), "{}", lab.h.log());
    assert!(!upgrade::lock_held(&lab.home()), "upgrade.lock is released");
}

#[test]
fn a_new_daemon_that_exits_at_once_is_rolled_back_and_the_old_one_started() {
    let lab = Lab::new("ok");
    lab.start_old();
    let r = lab.upgrade(&fake("9.2.0", "exit", 0));
    assert!(Lab::done("rolled_back")(&r), "{r:?}");
    assert!(cause(&r).contains("exit code 1"), "{r:?}");
    assert_eq!(lab.live_version(), "membaton 0.1.0", "the old exe is swapped back");
    assert_eq!(lab.answering().as_deref(), Some("0.1.0"), "the old daemon runs again");
    assert_eq!(lab.guard().outcome.as_deref(), Some("rolled_back"));
}

/// A child process of the test below (this test executable run again): it enters a job of its own that kills on close and refuses
/// breakaway, so what the job of the test runner allows does not matter.
#[test]
#[ignore = "a child process of a_handoff_in_a_job_that_refuses_breakaway_is_rolled_back_and_says_where_to_run_it"]
fn refused_breakaway_child() {
    if std::env::var_os("REFUSED_BREAKAWAY_CHILD").is_none() {
        return;
    }
    proc::join_own_job().unwrap();
    assert!(ensure::job_refuses_breakaway());
    let lab = Lab::new("ok");
    lab.start_old();
    let r = lab.upgrade_with(&fake("9.2.0", "ok", 0), &Limits { breakaway: true, ..limits() });
    assert!(Lab::done("rolled_back")(&r), "{r:?}");
    let denied = std::io::Error::from_raw_os_error(5);
    let want = format!(
        "cannot start {}: the job this process runs in refuses breakaway ({denied}), so the daemon could not outlive it; run `membaton update` (or `membaton setup`) from a terminal window you opened yourself; the previous version is back, and the next session start tries its daemon again",
        lab.live().display()
    );
    assert_eq!(cause(&r), want);
    assert_eq!(lab.live_version(), "membaton 0.1.0", "the old exe is swapped back");
}

/// In a job that kills on close and refuses breakaway a handoff that asks for breakaway can start neither daemon: the cause names the job
/// and where to run the command, once.
#[test]
fn a_handoff_in_a_job_that_refuses_breakaway_is_rolled_back_and_says_where_to_run_it() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "upgrade::refused_breakaway_child", "--ignored", "--test-threads=1", "--nocapture"])
        .env("REFUSED_BREAKAWAY_CHILD", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn a_new_daemon_that_never_answers_is_ended_by_its_image_and_rolled_back() {
    let lab = Lab::new("ok");
    lab.start_old();
    let r = lab.upgrade(&fake("9.2.0", "silent", 0));
    assert!(Lab::done("rolled_back")(&r), "{r:?}");
    assert!(cause(&r).contains("did not answer /health"), "{r:?}");
    assert_eq!(lab.answering().as_deref(), Some("0.1.0"));
    assert_eq!(lab.live_version(), "membaton 0.1.0");
}

#[test]
fn a_migration_longer_than_the_start_wait_is_waited_for() {
    let lab = Lab::new("ok");
    lab.start_old();
    // the migration is the test's: the new daemon holds daemon.lock empty until fake-publish, written a full start wait
    // after the lock was seen empty, so it surely outlasts the start wait; the migration cap is far past it
    let l = Limits { start: Duration::from_secs(5), migrate: Duration::from_secs(60), ..limits() };
    let (path, start) = (lab.h.path().to_path_buf(), l.start);
    let t = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(120);
        while !std::fs::read_to_string(path.join("fake-starts")).unwrap_or_default().contains(" 9.2.0 ") || daemon::read_lock(&path).ok() != Some(LockState::Starting) {
            assert!(Instant::now() < until, "the new daemon did not take daemon.lock");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(start);
        std::fs::write(path.join("fake-publish"), "").unwrap();
    });
    let r = lab.upgrade_with(&fake_cfg(json!({"version": "9.2.0", "mode": "ok", "publish_on_file": true})), &l);
    assert!(t.join().is_ok(), "{r:?}\n{}", lab.stages());
    assert!(Lab::done("updated")(&r), "{r:?}");
    assert_eq!(lab.answering().as_deref(), Some("9.2.0"));
}

/// The product's 10-s --version limit (no test-version-timeout-ms): a download that never answers is ended with the
/// child it started and removed, and the install is kept.
#[test]
fn a_download_that_does_not_answer_version_within_10_s_is_ended_and_removed() {
    let lab = Lab::new("ok");
    std::fs::remove_file(lab.h.path().join("test-version-timeout-ms")).unwrap();
    let before = std::fs::read(lab.live()).unwrap();
    let t0 = Instant::now();
    let l = Limits { retry: Duration::from_secs(10), ..limits() };
    let r = lab.upgrade_with(&fake_cfg(json!({"version": "9.2.0", "mode": "ok", "version_hang": true})), &l);
    let took = t0.elapsed();
    assert!(Lab::done("failed")(&r) && cause(&r).ends_with(".download did not answer --version within 10 s"), "{r:?}");
    assert!(took >= Duration::from_secs(10), "{took:?}");
    assert_eq!(std::fs::read(lab.live()).unwrap(), before, "the install is kept");
    let names: Vec<String> = std::fs::read_dir(lab.dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.iter().any(|n| n.ends_with(".download")), "the download is removed: {names:?}");
    let pids: Vec<(i64, i64)> = std::fs::read_to_string(lab.dir().join("version-pids")).unwrap().lines().map(|l| l.split_once(' ').map(|(p, c)| (p.parse().unwrap(), c.parse().unwrap())).unwrap()).collect();
    assert_eq!(pids.len(), 2, "the --version run and its child: {pids:?}");
    let until = Instant::now() + Duration::from_secs(5);
    while pids.iter().any(|&(p, c)| proc::is_alive(p, c)) {
        assert!(Instant::now() < until, "the --version run's tree was not ended: {pids:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_daemon_still_migrating_at_the_cap_is_left_running_with_the_new_exe() {
    let lab = Lab::new("ok");
    lab.start_old();
    let l = Limits { migrate: Duration::from_secs(1), ..limits() };
    let r = lab.upgrade_with(&fake("9.2.0", "ok", 8000), &l);
    assert!(Lab::done("failed_after_migration")(&r), "{r:?}");
    assert_eq!(cause(&r), "the migration still runs");
    assert_eq!(lab.h.lock(), LockState::Starting, "the migrating daemon is not ended");
    assert_eq!(lab.live_version(), "membaton 9.2.0", "the new exe stays");
}

#[test]
fn a_lock_freed_without_a_port_fails_with_the_exit_code_read_through_the_handle() {
    let lab = Lab::new("ok");
    lab.start_old();
    let r = lab.upgrade(&fake("9.2.0", "freed", 0));
    assert!(Lab::done("rolled_back")(&r), "{r:?}");
    assert!(cause(&r).contains("exit code 4"), "{r:?}");
    assert_eq!(lab.answering().as_deref(), Some("0.1.0"));
}

#[test]
fn a_daemon_still_migrating_at_the_first_wait_cap_stops_the_handoff() {
    let lab = Lab::new("ok");
    let held = daemon::acquire(lab.h.path()).unwrap().unwrap();
    let l = Limits { migrate: Duration::from_secs(1), ..limits() };
    let r = lab.upgrade_with(&fake("9.2.0", "ok", 0), &l);
    assert!(Lab::done("failed_after_migration")(&r), "{r:?}");
    assert!(lab.starts().is_empty(), "nothing started: {:?}", lab.starts());
    assert_eq!(lab.h.lock(), LockState::Starting);
    drop(held);
}

#[test]
fn a_daemon_lock_held_empty_before_the_handoff_is_waited_for() {
    let lab = Lab::new("ok");
    let held = daemon::acquire(lab.h.path()).unwrap().unwrap();
    assert_eq!(lab.h.lock(), LockState::Starting);
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        drop(held);
    });
    let r = lab.upgrade(&fake("9.2.0", "ok", 0));
    t.join().unwrap();
    assert!(Lab::done("updated")(&r), "{r:?}\n{}", lab.stages());
}

#[test]
fn a_schema_change_before_the_failure_keeps_the_new_exe_and_records_the_backup() {
    let lab = Lab::new("ok");
    let db = lab.h.path().join("membaton.db");
    drop(membaton::db::open(&db).unwrap());
    let backup = lab.h.path().join("membaton.db.v1-5.bak");
    std::fs::write(&backup, b"x").unwrap();
    lab.start_old();
    let r = lab.upgrade(&fake("9.2.0", "schema", 0));
    assert!(Lab::done("failed")(&r), "{r:?}");
    assert!(cause(&r).contains("the database schema changed, so the new version stays"), "{r:?}");
    assert_eq!(lab.live_version(), "membaton 9.2.0");
    assert_eq!(lab.guard().backup.as_deref(), Some(backup.to_string_lossy().as_ref()));
    assert_eq!(upgrade::schema_version(&db).as_deref(), Some("99"));
}

#[test]
fn a_port_taken_during_the_handoff_swaps_back_and_starts_nothing() {
    let lab = Lab::new("ok");
    let _taken = membaton::port::bind_exclusive(lab.h.port).unwrap();
    // the new daemon holds daemon.lock empty while it retries the bind; no wait cap is what this test is about
    let l = Limits { migrate: Duration::from_secs(60), start: Duration::from_secs(30), ..limits() };
    let r = lab.upgrade_with(&fake("9.2.0", "ok", 0), &l);
    assert!(Lab::done("failed")(&r), "{r:?}");
    assert!(cause(&r).starts_with(&format!("port {} is in use (connections still closing, or another program)", lab.h.port)), "{r:?}");
    assert_eq!(lab.live_version(), "membaton 0.1.0");
    assert_eq!(lab.starts().len(), 1, "only the new daemon was started: {:?}", lab.starts());
    assert_eq!(lab.h.lock(), LockState::Free);
    assert!(lab.h.log().contains("daemon start bind refused: 10048"), "{}", lab.h.log());
}

#[test]
fn an_old_daemon_that_does_not_stop_fails_the_update_and_nothing_starts() {
    let lab = Lab::new("stubborn");
    lab.start_old();
    let r = lab.upgrade(&fake("9.2.0", "ok", 0));
    assert!(Lab::done("failed")(&r), "{r:?}");
    assert_eq!(cause(&r), "the running daemon did not stop");
    assert_eq!(lab.live_version(), "membaton 0.1.0");
    assert_eq!(lab.starts().len(), 1, "{:?}", lab.starts());
}

#[test]
fn a_newer_running_daemon_is_never_replaced() {
    let lab = Lab::with_old("9.3.0", "ok");
    lab.start_old();
    let r = lab.upgrade(&fake("9.2.0", "ok", 0));
    assert!(Lab::done("failed")(&r), "{r:?}");
    assert_eq!(cause(&r), "a newer daemon 9.3.0 runs");
    assert_eq!(lab.answering().as_deref(), Some("9.3.0"));
}

#[test]
fn an_older_or_equal_release_and_a_held_lock_try_nothing() {
    let lab = Lab::new("ok");
    for v in ["0.1.0", "0.0.9"] {
        let new = fake(v, "ok", 0);
        let (rel, exe) = lab.release(v, &new, &new);
        let r = upgrade::run(&lab.home(), &rel, Some(&exe), &limits());
        assert!(matches!(&r, Run::Skipped(c) if c.contains("is not newer")), "{r:?}");
    }
    let _held = upgrade::hold_lock(&lab.home(), Duration::ZERO).unwrap().unwrap();
    let r = lab.upgrade(&fake("9.2.0", "ok", 0));
    assert!(matches!(&r, Run::Skipped(c) if c.contains("upgrade.lock is held")), "{r:?}");
    assert_eq!(lab.guard(), Guard::default(), "no attempt recorded");
    assert_eq!(lab.live_version(), "membaton 0.1.0");
}

#[test]
fn a_download_with_the_wrong_hash_or_version_is_refused_and_removed() {
    let lab = Lab::new("ok");
    let new = fake("9.2.0", "ok", 0);
    let (rel, exe) = lab.release("9.2.0", &new, b"something else");
    let r = upgrade::run(&lab.home(), &rel, Some(&exe), &limits());
    assert_eq!(cause(&r), "the download does not match the SHA-256 in release.json");
    let wrong = fake("9.2.1", "ok", 0);
    let (rel, exe) = lab.release("9.2.0", &wrong, &wrong);
    upgrade::reset_guard(&lab.home());
    let r = upgrade::run(&lab.home(), &rel, Some(&exe), &limits());
    assert!(cause(&r).contains("reports \"membaton 9.2.1\""), "{r:?}");
    assert_eq!(lab.live_version(), "membaton 0.1.0");
    let left: Vec<_> = std::fs::read_dir(lab.dir()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["membaton.exe"], "no download left");
}

#[test]
fn the_image_test_matches_only_a_process_running_the_current_exe() {
    let lab = Lab::new("silent");
    lab.start_old();
    let LockState::Running { pid, .. } = lab.h.lock() else { panic!() };
    let image = proc::image_path(i64::from(pid)).unwrap();
    assert!(upgrade::same_file(Path::new(&image), &lab.live()));
    let renamed = lab.dir().join("membaton.old-1.exe");
    std::fs::rename(lab.live(), &renamed).unwrap();
    std::fs::write(lab.live(), b"new").unwrap();
    let image = proc::image_path(i64::from(pid)).unwrap();
    assert!(image.to_lowercase().ends_with("membaton.old-1.exe"), "{image}");
    assert!(!upgrade::same_file(Path::new(&image), &lab.live()));
}

/// The real path: `membaton upgrade` started detached with breakaway, as session-start starts it, and its handoff
/// starting the new daemon with breakaway too. An older Cargo's test job refuses breakaway, so this runs from
/// `scripts/run_breakaway_tests.py` (U24, plan D8).
#[test]
#[ignore]
fn the_detached_upgrader_hands_over_with_breakaway() {
    let lab = Lab::new("ok");
    lab.start_old();
    let new = fake("9.2.0", "ok", 0);
    let (rel, exe) = lab.release("9.2.0", &new, &new);
    let mut args = upgrade::upgrader_args(&lab.home(), &rel);
    args.extend(["--source".to_string(), exe.to_string_lossy().into_owned()]);
    let env = upgrade::upgrader_env(ensure::daemon_env().unwrap(), &|_| None);
    ensure::spawn_detached(Path::new(EXE), &args, &env).expect("breakaway allowed: run this from scripts/run_breakaway_tests.py");
    let until = Instant::now() + Duration::from_secs(60);
    while lab.guard().outcome.is_none() {
        assert!(Instant::now() < until, "no outcome: {}", lab.h.log());
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(lab.guard().outcome.as_deref(), Some("updated"), "{:?} {}", lab.guard(), lab.h.log());
    assert_eq!(lab.answering().as_deref(), Some("9.2.0"));
}

/// 0010 section 10 from an elevated caller: the upgrader starts with the shell's token, in a job without limits, and its
/// handoff starts the new daemon there without the breakaway flag (the Jobs rule).
#[test]
#[ignore]
fn an_elevated_start_runs_the_upgrader_unelevated_and_its_handoff_starts_the_daemon() {
    if !elevated_or_skip("an_elevated_start_runs_the_upgrader_unelevated_and_its_handoff_starts_the_daemon") {
        return;
    }
    let lab = Lab::new("ok");
    lab.start_old();
    let new = fake("9.2.0", "ok", 0);
    let (rel, exe) = lab.release("9.2.0", &new, &new);
    let mut args = upgrade::upgrader_args(&lab.home(), &rel);
    args.extend(["--source".to_string(), exe.to_string_lossy().into_owned()]);
    let env = upgrade::upgrader_env(ensure::daemon_env().unwrap(), &|_| None);
    ensure::spawn_detached(Path::new(EXE), &args, &env).expect("breakaway allowed: run this from scripts/run_breakaway_tests.py");
    let until = Instant::now() + Duration::from_secs(60);
    while lab.guard().outcome.is_none() {
        assert!(Instant::now() < until, "no outcome: {}", lab.h.log());
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(lab.guard().outcome.as_deref(), Some("updated"), "{:?} {}", lab.guard(), lab.h.log());
    assert_eq!(lab.answering().as_deref(), Some("9.2.0"));
    assert!(!lab.h.log().contains("unelevated start failed"), "the upgrader started elevated: {}", lab.h.log());
    let pid: u32 = lab.starts().iter().find(|l| l.contains(" 9.2.0 ")).and_then(|l| l.split(' ').next()?.parse().ok()).expect("the new daemon's start");
    assert!(!process_elevated(pid), "the new daemon runs elevated");
}

// ---- the daemon's bind ----

#[test]
fn a_daemon_whose_bind_is_refused_logs_it_and_exits_with_code_3() {
    // 10048: the same address held exclusively; 10013: the wildcard address held by a plain socket
    for (code, wildcard) in [(10048, false), (10013, true)] {
        let h = TestHome::new(true);
        let _taken = if wildcard { wildcard_exclusive(h.port) } else { membaton::port::bind_exclusive(h.port).unwrap() };
        let mut c = membaton(h.path());
        c.args(["daemon", "run", "--bind-retry-ms", "300"]);
        let o = run_short(c);
        assert_eq!(o.code, Some(daemon::EXIT_BIND_REFUSED), "{code}: {}", o.stderr);
        assert_last_log(&h.log(), "daemon", "start", &format!("bind refused: {code}"));
        assert_eq!(h.lock(), LockState::Free);
    }
}

/// `0.0.0.0:<port>` held with `SO_EXCLUSIVEADDRUSE`.
fn wildcard_exclusive(port: u16) -> std::net::TcpListener {
    use std::os::windows::io::FromRawSocket;
    use windows_sys::Win32::Networking::WinSock::*;
    // SAFETY: plain Winsock calls with valid pointers; the socket is owned by the TcpListener at once.
    unsafe {
        let mut data: WSADATA = std::mem::zeroed();
        WSAStartup(0x0202, &mut data);
        let s = WSASocketW(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP, std::ptr::null(), 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
        let l = std::net::TcpListener::from_raw_socket(s as _);
        let one: i32 = 1;
        assert_eq!(setsockopt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (&one as *const i32).cast(), 4), 0);
        let mut addr: SOCKADDR_IN = std::mem::zeroed();
        addr.sin_family = AF_INET;
        addr.sin_port = port.to_be();
        assert_eq!(bind(s, (&addr as *const SOCKADDR_IN).cast(), std::mem::size_of::<SOCKADDR_IN>() as i32), 0);
        assert_eq!(listen(s, 8), 0);
        l
    }
}

// ---- the swap and the sweep ----

fn held_without_share_delete(p: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).share_mode(1 | 2).open(p).unwrap() // FILE_SHARE_READ | FILE_SHARE_WRITE
}

#[test]
fn a_held_exe_is_retried_then_restored() {
    let t = TempDir::new("swap");
    let dir = t.path().join("install");
    std::fs::create_dir_all(&dir).unwrap();
    let live = dir.join("membaton.exe");
    let new = dir.join("membaton.1.download");
    // held for less than the retry: the swap waits and succeeds
    std::fs::write(&live, b"old").unwrap();
    std::fs::write(&new, b"new").unwrap();
    let f = held_without_share_delete(&live);
    let th = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1200));
        drop(f);
    });
    let s = upgrade::swap(&dir, &new, Duration::from_secs(5)).unwrap();
    th.join().unwrap();
    assert_eq!(std::fs::read(&live).unwrap(), b"new");
    s.restore(Duration::from_secs(1)).unwrap();
    assert_eq!(std::fs::read(&live).unwrap(), b"old", "restore puts the old exe back");
    assert!(!new.exists(), "and deletes the new file");
    // held past the retry: the swap fails and restores
    std::fs::write(&new, b"new").unwrap();
    let f = held_without_share_delete(&live);
    let e = upgrade::swap(&dir, &new, Duration::from_millis(600)).unwrap_err();
    drop(f);
    assert!(e.contains("cannot rename"), "{e}");
    assert_eq!(std::fs::read(&live).unwrap(), b"old");
    // the new file is opened exclusively before any rename: still written to, nothing is renamed
    std::fs::write(&new, b"new").unwrap();
    let w = std::fs::OpenOptions::new().write(true).open(&new).unwrap();
    let e = upgrade::swap(&dir, &new, Duration::from_millis(600)).unwrap_err();
    drop(w);
    assert!(e.contains("exclusively"), "{e}");
    assert_eq!(std::fs::read(&live).unwrap(), b"old");
}

#[test]
fn upgrade_lock_briefly_held_is_retried_for_a_second() {
    let h = TestHome::new(true);
    let held = upgrade::hold_lock(&h.home(), Duration::ZERO).unwrap().unwrap();
    assert!(upgrade::lock_held(&h.home()));
    assert!(upgrade::hold_lock(&h.home(), Duration::from_millis(200)).unwrap().is_none());
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
    });
    assert!(upgrade::hold_lock(&h.home(), Duration::from_secs(1)).unwrap().is_some());
    t.join().unwrap();
}

fn set_age(p: &Path, hours: u64) {
    let f = std::fs::File::options().write(true).open(p).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(hours * 3600)).unwrap();
}

#[test]
fn the_sweep_keeps_old_exes_while_membaton_exe_is_missing() {
    let h = TestHome::new(true);
    let home = h.home();
    let dir = upgrade::install_dir(&home).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("membaton.old-1.exe"), b"x").unwrap();
    upgrade::sweep(&home);
    assert!(dir.join("membaton.old-1.exe").exists(), "the only copy after a cut-off swap stays");
    std::fs::write(dir.join("membaton.exe"), b"x").unwrap();
    upgrade::sweep(&home);
    assert!(!dir.join("membaton.old-1.exe").exists());
}

#[test]
fn the_sweep_deletes_old_exes_and_stale_partial_files_only() {
    let h = TestHome::new(true);
    let home = h.home();
    let (dir, helpers) = (upgrade::install_dir(&home).unwrap(), upgrade::helper_dir(&home));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&helpers).unwrap();
    for (d, n, age) in [
        (&dir, "membaton.exe", 0),
        (&dir, "membaton.old-1.exe", 0),
        (&dir, "membaton.2.download", 2),
        (&dir, "membaton.3.download", 0),
        (&dir, "other.old-1.exe", 0),
        (&helpers, "mcp-headers-codex-43851.exe", 0),
        (&helpers, "mcp-headers-codex-43851.old-1.exe", 0),
        (&helpers, "mcp-headers-codex-x.exe", 0),
        (&helpers, "mcp-headers-codex-43851.4.tmp", 2),
        (&helpers, "mcp-headers-codex-43851.5.tmp", 0),
    ] {
        std::fs::write(d.join(n), b"x").unwrap();
        if age > 0 {
            set_age(&d.join(n), age);
        }
    }
    // an old exe in use is skipped
    std::fs::write(dir.join("membaton.old-9.exe"), b"x").unwrap();
    let busy = held_without_share_delete(&dir.join("membaton.old-9.exe"));
    upgrade::sweep(&home);
    drop(busy);
    let names = |d: &Path| {
        let mut v: Vec<_> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    };
    assert_eq!(names(&dir), ["membaton.3.download", "membaton.exe", "membaton.old-9.exe", "other.old-1.exe"]);
    // every helper copy goes (U56); the folder stays while a fresh temporary file is in it
    assert_eq!(names(&helpers), ["mcp-headers-codex-43851.5.tmp"]);
    set_age(&helpers.join("mcp-headers-codex-43851.5.tmp"), 2);
    upgrade::sweep(&home);
    assert!(!helpers.exists(), "the empty folder goes");
}

// ---- the guard, the start storm and ensure ----

#[test]
fn the_guard_limits_a_target_and_starts_over_for_a_newer_one() {
    let v = |s| Version::parse(s).unwrap();
    let min = 60_000;
    let mut g = Guard::default();
    assert!(upgrade::guard_allows(&g, v("9.2.0"), 0));
    upgrade::record_attempt(&mut g, v("9.2.0"), 0);
    assert!(!upgrade::guard_allows(&g, v("9.2.0"), 9 * min), "once per 10 minutes");
    assert!(upgrade::guard_allows(&g, v("9.2.0"), 10 * min));
    upgrade::record_attempt(&mut g, v("9.2.0"), 10 * min);
    upgrade::record_attempt(&mut g, v("9.2.0"), 20 * min);
    assert!(!upgrade::guard_allows(&g, v("9.2.0"), 60 * min), "3 times in all");
    assert!(!upgrade::guard_allows(&g, v("0.1.9"), 60 * min), "an older target waits for a reset");
    assert!(upgrade::guard_allows(&g, v("9.2.1"), 60 * min), "a newer target starts over");
    upgrade::record_attempt(&mut g, v("9.2.1"), 60 * min);
    assert_eq!((g.target.as_deref(), g.attempts.len()), (Some("9.2.1"), 1));
    let h = TestHome::new(true);
    upgrade::write_guard(&h.home(), &g).unwrap();
    assert_eq!(upgrade::read_guard(&h.home()), g);
    upgrade::reset_guard(&h.home());
    assert_eq!(upgrade::read_guard(&h.home()), Guard::default());
}

#[test]
fn the_start_storm_guard_reads_five_starts_in_ten_minutes_and_the_record_is_pure() {
    let h = TestHome::new(true);
    let home = h.home();
    let min = 60_000;
    let now = 100 * min;
    for i in 0..4 {
        upgrade::record_start(&home, now + i).unwrap();
    }
    assert!(!upgrade::start_storm(&home, now + 9 * min), "4 starts");
    upgrade::record_start(&home, now + 4).unwrap();
    assert!(upgrade::start_storm(&home, now + 9 * min), "5 starts within 10 minutes");
    assert!(!upgrade::start_storm(&home, now + 10 * min), "the oldest is 10 minutes old");
    // the record never refuses: a sixth start within the window is kept (0016 spec 6)
    upgrade::record_start(&home, now + 9 * min).unwrap();
    let starts = h.path().join("state").join("starts");
    assert_eq!(upgrade::read_starts(&starts).len(), 6);
    std::fs::write(&starts, "1\n2\nnot a time\n").unwrap();
    assert!(upgrade::read_starts(&starts).is_empty(), "an unreadable file reads as empty");
    for i in 0..12 {
        upgrade::record_start(&home, now + i * 3 * min).unwrap();
    }
    assert_eq!(upgrade::read_starts(&starts).len(), 10, "the last 10 kept");
    // a record that cannot be written is an error for the daemon to log
    std::fs::remove_file(&starts).unwrap();
    std::fs::create_dir(&starts).unwrap();
    assert!(upgrade::record_start(&home, now).is_err());
}

#[test]
fn ensure_starts_nothing_while_an_update_runs_or_after_a_start_storm() {
    let h = TestHome::new(true);
    let spawned = std::cell::Cell::new(0);
    let spawn = |_: &Path, _: &[String], _: &[(String, String)]| {
        spawned.set(spawned.get() + 1);
        Ok(())
    };
    let held = upgrade::hold_lock(&h.home(), Duration::ZERO).unwrap().unwrap();
    let o = ensure::ensure_with(&h.home(), Path::new(EXE), Duration::ZERO, &spawn);
    assert_eq!(o, Outcome::Updating("an update is running".into()));
    drop(held);
    // ensure only reads the guard: the daemon that takes the lock records its start (0016 spec 6)
    let starts = h.path().join("state").join("starts");
    let now = membaton::auth::now_ms();
    for i in 0..4 {
        upgrade::record_start(&h.home(), now - 1000 - i).unwrap();
    }
    let _ = ensure::ensure_with(&h.home(), Path::new(EXE), Duration::ZERO, &spawn);
    assert_eq!((spawned.get(), upgrade::read_starts(&starts).len()), (1, 4), "started, nothing recorded by ensure");
    upgrade::record_start(&h.home(), now - 1000).unwrap();
    let o = ensure::ensure_with(&h.home(), Path::new(EXE), Duration::ZERO, &spawn);
    assert_eq!(o, Outcome::StartStorm(upgrade::STORM_CAUSE.into()));
    assert_eq!((spawned.get(), upgrade::read_starts(&starts).len()), (1, 5));
}

#[test]
fn a_daemon_of_another_api_is_replaced_only_by_the_exe_and_only_when_older() {
    assert!(ensure::replaces("0.0.1", true));
    assert!(!ensure::replaces("0.0.1", false), "not the exe");
    assert!(!ensure::replaces(daemon::VERSION, true), "not older");
    assert!(!ensure::replaces("9.0.0", true), "newer");
    assert!(!ensure::replaces("0", true), "no version");
}

#[test]
fn ensure_starts_the_installed_exe_except_with_a_test_home() {
    let h = TestHome::new(true);
    assert_eq!(upgrade::start_exe(&h.home()).unwrap(), std::env::current_exe().unwrap());
    assert_eq!(upgrade::install_dir(&h.home()).unwrap(), h.path().join("install"));
}

// ---- the session-start check and notices ----

#[test]
fn the_session_start_check_starts_the_upgrader_or_names_an_old_plugin() {
    let h = TestHome::new(true);
    let home = h.home();
    let root = TempDir::new("plugin-root");
    let write = |v: &str, api: u64| {
        let url = format!("https://github.com/wotjr1649/membaton/releases/download/v{v}/membaton.exe");
        std::fs::write(root.path().join("release.json"), json!({"version": v, "api": api, "url": url, "sha256": "0".repeat(64)}).to_string()).unwrap();
    };
    let logged = std::cell::RefCell::new(Vec::<String>::new());
    let log = |s: &str| logged.borrow_mut().push(s.to_string());
    let check = |running: Option<&str>| upgrade::session_start_check(&home, Some(root.path()), running, &log);
    write("9.0.0", daemon::API);
    assert_eq!(check(None).start, Some(root.path().join("release.json")));
    write(daemon::VERSION, daemon::API);
    assert_eq!(check(None), upgrade::Check::default());
    write("0.0.1", daemon::API + 1);
    assert_eq!(check(None).notice.as_deref(), Some(format!("The MemBaton plugin 0.0.1 is older than MemBaton {}; run `membaton update`.", daemon::VERSION).as_str()));
    write("0.0.1", daemon::API);
    let old = format!("The MemBaton plugin 0.0.1 is older than MemBaton {}; run `membaton update`.", daemon::VERSION);
    assert_eq!(check(None).notice.as_deref(), Some(old.as_str()), "no .mcp.json with the relay: 0.1.x's entry fails with this exe");
    std::fs::write(root.path().join(".mcp.json"), r#"{"mcpServers": {"membaton": {"type": "http", "url": "http://127.0.0.1:43851/mcp"}}}"#).unwrap();
    assert_eq!(check(None).notice.as_deref(), Some(old.as_str()));
    std::fs::write(root.path().join(".mcp.json"), std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin/codex/.mcp.json")).unwrap()).unwrap();
    assert_eq!(check(None), upgrade::Check::default(), "an older plugin of the same api with the relay says nothing");
    std::fs::write(root.path().join("release.json"), "{").unwrap();
    assert_eq!(check(None), upgrade::Check::default());
    assert_eq!(logged.borrow().last().map(String::as_str), Some("release.json is not valid JSON"));
    // the update failure notice until a daemon of the target version answers
    write("9.0.0", daemon::API);
    let g = Guard { target: Some("9.0.0".into()), attempts: vec![membaton::auth::now_ms()], outcome: Some("failed_after_migration".into()), cause: Some("the download failed".into()), backup: None };
    upgrade::write_guard(&home, &g).unwrap();
    let c = check(Some(daemon::VERSION));
    assert_eq!(c.notice.as_deref(), Some("MemBaton could not update to 9.0.0: the download failed. Run `membaton doctor`."));
    assert_eq!(c.start, None, "the guard holds the target back within 10 minutes");
    assert_eq!(check(Some("9.0.0")).notice, None);
    assert_eq!(upgrade::session_start_check(&home, None, None, &log).notice.as_deref(), c.notice.as_deref(), "no plugin root: only the failure");
}

#[test]
fn the_upgrader_gets_the_session_start_proxy_variables() {
    let base = vec![("PATH".to_string(), "x".to_string())];
    let env = upgrade::upgrader_env(base, &|k| match k {
        "HTTPS_PROXY" => Some("http://proxy:8080".into()),
        "NO_PROXY" => Some(String::new()),
        _ => None,
    });
    assert_eq!(env, [("PATH".to_string(), "x".to_string()), ("HTTPS_PROXY".to_string(), "http://proxy:8080".to_string())]);
    let home = Home { dir: "C:\\h".into(), test: true };
    assert_eq!(upgrade::upgrader_args(&home, Path::new("C:\\p\\release.json")), ["upgrade", "C:\\p\\release.json", "--home", "C:\\h"]);
}

#[test]
fn the_start_failure_notice_names_its_cause() {
    let setup = "Run `membaton setup` to choose another port.";
    assert_eq!(start_failure_notice(None), "MemBaton could not start its daemon. Run `membaton doctor`.");
    assert_eq!(start_failure_notice(Some(&StartCause::Storm)), "MemBaton could not start its daemon: it was started 5 times in 10 minutes. Run `membaton doctor`.");
    assert_eq!(start_failure_notice(Some(&StartCause::Updating)), "MemBaton could not start its daemon: an update is running. Run `membaton doctor`.");
    assert_eq!(start_failure_notice(Some(&StartCause::Reserved(5))), format!("MemBaton could not start its daemon: port 5 is reserved by Windows. {setup}"));
    assert_eq!(start_failure_notice(Some(&StartCause::InUse(5))), format!("MemBaton could not start its daemon: port 5 is in use by another program. {setup}"));
    assert_eq!(start_failure_notice(Some(&StartCause::Denied(5))), format!("MemBaton could not start its daemon: port 5 is held or denied by another program (error 10013). {setup}"));
    assert_eq!(start_failure_notice(Some(&StartCause::Other(5, 7))), format!("MemBaton could not start its daemon: port 5 cannot be used (error 7). {setup}"));
    let port = free_port();
    let bind = |p: u16| membaton::port::test_bind(p);
    assert_eq!(port_cause(port, true, false, &[], &bind), None, "a free port keeps the general text");
    assert_eq!(port_cause(port, true, false, &[(port - 1, port + 1)], &bind), Some(StartCause::Reserved(port)));
    let _taken = membaton::port::bind_exclusive(port).unwrap();
    assert_eq!(port_cause(port, true, false, &[], &bind), Some(StartCause::InUse(port)));
    assert_eq!(port_cause(port, false, false, &[], &bind), None, "a held daemon.lock: no test bind");
    assert_eq!(port_cause(port, true, true, &[], &bind), None, "something answered: no test bind");
    let calls = std::cell::Cell::new(0);
    let denied = |_: u16| {
        calls.set(calls.get() + 1);
        Err(std::io::Error::from_raw_os_error(10013))
    };
    assert_eq!(port_cause(port, true, false, &[], &denied), Some(StartCause::Denied(port)));
    assert_eq!(calls.get(), 1, "only WSAEADDRINUSE is retried");
}

#[test]
fn session_start_shows_the_start_storm_notice_once() {
    let h = TestHome::new(true);
    let now = membaton::auth::now_ms();
    std::fs::create_dir_all(h.path().join("state")).unwrap();
    std::fs::write(h.path().join("state").join("starts"), (0..5).map(|i| format!("{}\n", now - i)).collect::<String>()).unwrap();
    let input = json!({"session_id": "storm", "cwd": h.path()}).to_string();
    let hook = || {
        let mut c = membaton(h.path());
        c.args(["hook", "codex", "session-start"]);
        run(c, input.as_bytes(), Duration::from_secs(30))
    };
    let o = hook();
    assert_eq!(o.code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", o.stdout));
    assert_eq!(v["systemMessage"], start_failure_notice(Some(&StartCause::Storm)));
    assert_eq!(hook().stdout, "", "once per session");
}


// ---- 0016 P3: the handoff and the rollback wait for the daemon's process, not only its lock ----

#[test]
fn the_handoff_waits_for_the_old_daemon_s_process_and_not_only_its_lock() {
    // the old daemon frees daemon.lock 2 s before it ends, its port still bound; the new one retries its bind for 1 s
    let lab = Lab::new("ok");
    std::fs::write(lab.live(), fake_cfg(json!({"version": "0.1.0", "mode": "ok", "linger_ms": 2000}))).unwrap();
    lab.start_old();
    // room over the 2-s linger for the stop and the new start (test limits; the product's stay)
    let l = Limits { stop: Duration::from_secs(8), start: Duration::from_secs(8), health: Duration::from_secs(8), ..limits() };
    let r = lab.upgrade_with(&fake("9.2.0", "ok", 0), &l);
    let stages = lab.stages();
    assert!(Lab::done("updated")(&r), "{r:?}\n{stages}");
    let (asked, waited, started) = (lab.stage_ms("handoff shutdown request sent"), lab.stage_ms("handoff handle wait: true"), lab.stage_ms("handoff new start"));
    assert!(matches!((asked, waited, started), (Some(a), Some(w), Some(s)) if w >= a + 1900 && s >= w), "the new start follows the old process's end, after its linger:\n{stages}");
    assert_eq!(lab.answering().as_deref(), Some("9.2.0"), "{stages}");
}

#[test]
fn the_rollback_waits_for_the_new_daemon_s_process_before_it_starts_the_old_one() {
    let lab = Lab::new("ok");
    lab.start_old();
    // the new daemon answers as another version, so the handoff rolls back; it frees its lock 2 s before it ends
    let l = Limits { stop: Duration::from_secs(8), start: Duration::from_secs(8), health: Duration::from_secs(8), ..limits() };
    let r = lab.upgrade_with(&fake_cfg(json!({"version": "9.2.0", "mode": "ok", "health_version": "9.1.9", "linger_ms": 2000})), &l);
    let stages = lab.stages();
    assert!(Lab::done("rolled_back")(&r), "{r:?}\n{stages}");
    let (asked, waited, started) = (lab.stage_ms("rollback shutdown request sent"), lab.stage_ms("rollback handle wait: true"), lab.stage_ms("rollback old start"));
    assert!(matches!((asked, waited, started), (Some(a), Some(w), Some(s)) if w >= a + 1900 && s >= w), "the old start follows the new process's end, after its linger:\n{stages}");
    assert_eq!(lab.answering().as_deref(), Some("0.1.0"), "the old daemon could bind once the new one had ended:\n{stages}");
}

#[test]
fn summarizer_test_stops_before_any_request_when_the_daemon_is_older() {
    let lab = Lab::new("ok");
    lab.start_old();
    let out = membaton::summarizer::setup::cli_test(&lab.home(), &lab.live(), Some("anthropic"), lab.h.path(), None).unwrap_err();
    assert!(out.contains("the running daemon is older than this command; run `membaton daemon stop`, then try again"), "{out}");
    assert!(!out.contains("summarizer test failed"), "{out}");
}


// ---- 0016 P3: a daemon whose end cannot be confirmed ----

#[test]
fn the_lock_holder_is_identified_only_by_a_handle_no_newer_than_the_first_read_and_the_same_running_pid() {
    use membaton::upgrade::{Daemon, identify};
    use std::cell::Cell;
    let running = |pid| Ok(LockState::Running { pid, port: 1 });
    // reads in order, each process a (pid, creation time)
    let run = |reads: Vec<std::io::Result<LockState>>, open: Option<(u32, i64)>| {
        let (reads, at) = (std::cell::RefCell::new(reads.into_iter()), Cell::new(0));
        let read = || {
            at.set(at.get() + 1);
            reads.borrow_mut().next().unwrap_or(Ok(LockState::Free))
        };
        identify(100, &read, &|_| open, &|p: &(u32, i64)| Some(p.1))
    };
    assert!(matches!(run(vec![running(7), running(7)], Some((7, 100))), Daemon::Held((7, 100))));
    assert!(matches!(run(vec![Ok(LockState::Free)], Some((7, 1))), Daemon::Unconfirmed), "a lock freed since the caller saw the daemon");
    assert!(matches!(run(vec![Ok(LockState::Starting)], Some((7, 1))), Daemon::Unconfirmed));
    assert!(matches!(run(vec![running(7), running(7)], None), Daemon::Unconfirmed), "a handle that cannot be opened");
    assert!(matches!(run(vec![running(7), running(7)], Some((7, 101))), Daemon::Unconfirmed), "a newer process holds a reused pid");
    assert!(matches!(run(vec![running(7), running(8)], Some((7, 1))), Daemon::Unconfirmed), "another daemon took the lock");
    assert!(matches!(run(vec![running(7), Ok(LockState::Free)], Some((7, 1))), Daemon::Unconfirmed), "the daemon ended between the reads");
}

#[test]
fn a_handoff_whose_old_daemon_cannot_be_opened_stops_and_leaves_it_running() {
    // the old daemon would free its lock 2 s before it ends; its handle cannot be opened (debug builds: test-refuse-open)
    let lab = Lab::new("ok");
    std::fs::write(lab.live(), fake_cfg(json!({"version": "0.1.0", "mode": "ok", "linger_ms": 2000}))).unwrap();
    lab.start_old();
    std::fs::write(lab.h.path().join("test-refuse-open"), "").unwrap();
    let r = lab.upgrade(&fake("9.2.0", "ok", 0));
    assert!(Lab::done("failed")(&r), "{r:?}");
    assert_eq!(cause(&r), upgrade::UNCONFIRMED);
    assert_eq!(lab.live_version(), "membaton 0.1.0");
    assert_eq!(lab.answering().as_deref(), Some("0.1.0"), "not asked to stop");
}

#[test]
fn a_rollback_whose_new_daemon_cannot_be_opened_does_not_undo_the_update() {
    let lab = Lab::new("ok");
    std::fs::write(lab.h.path().join("test-refuse-open"), "").unwrap();
    // the new daemon answers as another version and frees its lock 2 s before it ends
    let r = lab.upgrade(&fake_cfg(json!({"version": "9.2.0", "mode": "ok", "health_version": "9.1.9", "linger_ms": 2000})));
    assert!(Lab::done("failed")(&r), "{r:?}");
    assert!(cause(&r).contains("the new daemon did not stop, so the update was not undone"), "{r:?}");
    assert_eq!(lab.live_version(), "membaton 9.2.0");
}


#[test]
fn a_handoff_whose_old_daemon_freed_its_lock_after_answering_but_still_runs_stops() {
    let lab = Lab::new("ok");
    std::fs::write(lab.live(), fake_cfg(json!({"version": "0.1.0", "mode": "ok", "free_on_file": true}))).unwrap();
    lab.start_old();
    // between the /health answer and the identification, the old daemon frees its lock and keeps running
    std::fs::write(lab.h.path().join("test-free-first"), "").unwrap();
    let r = lab.upgrade(&fake("9.2.0", "ok", 0));
    assert!(Lab::done("failed")(&r), "{r:?}\n{}", lab.stages());
    assert_eq!(cause(&r), upgrade::UNCONFIRMED);
    assert_eq!(lab.live_version(), "membaton 0.1.0");
    assert_eq!(lab.answering().as_deref(), Some("0.1.0"), "no new daemon started beside it");
}

#[test]
fn a_rollback_whose_new_daemon_freed_its_lock_but_still_runs_does_not_undo_the_update() {
    let lab = Lab::new("ok");
    std::fs::write(lab.h.path().join("test-free-first"), "").unwrap();
    // the new daemon answers as another version; after rollback reads it Running, it frees its lock and keeps running
    let r = lab.upgrade(&fake_cfg(json!({"version": "9.2.0", "mode": "ok", "health_version": "9.1.9", "free_on_file": true})));
    assert!(Lab::done("failed")(&r), "{r:?}\n{}", lab.stages());
    assert!(cause(&r).contains("the new daemon did not stop, so the update was not undone"), "{r:?}");
    assert_eq!(lab.live_version(), "membaton 9.2.0");
    assert_ne!(lab.answering().as_deref(), Some("0.1.0"), "the old daemon was not started beside it");
}


// ---- 0016 P8: a free lock never replaces the wait for a process the handoff observed or started ----

/// The running fake daemon of `version` from `fake-starts`, by its recorded identity.
fn fake_process(lab: &Lab, version: &str) -> proc::Process {
    let line = lab.starts().into_iter().find(|l| l.contains(&format!(" {version} "))).expect("its start");
    let w: Vec<&str> = line.split(' ').collect();
    proc::Process::open(w[0].parse().unwrap()).filter(|p| p.ctime() == w[3].parse().ok()).expect("it still runs")
}

#[test]
fn a_silent_old_daemon_that_frees_its_lock_after_the_health_wait_is_waited_for_and_not_replaced() {
    let lab = Lab::new("ok");
    std::fs::write(lab.live(), fake_cfg(json!({"version": "0.1.0", "mode": "silent", "free_on_file": true}))).unwrap();
    lab.start_old();
    let old = fake_process(&lab, "0.1.0");
    // identified before the swap; once the health wait has passed without a proof, it frees its lock and keeps running
    std::fs::write(lab.h.path().join("test-free-after-health"), "").unwrap();
    let r = lab.upgrade(&fake("9.2.0", "ok", 0));
    let stages = lab.stages();
    assert!(Lab::done("failed")(&r), "{r:?}
{stages}");
    assert_eq!(cause(&r), "the running daemon did not stop", "{stages}");
    assert!(stages.contains("handoff old daemon ended: false"), "its handle was waited for:
{stages}");
    assert_eq!(lab.live_version(), "membaton 0.1.0", "swapped back");
    assert!(!old.wait(Duration::ZERO), "a daemon whose lock is free is not ended");
    assert!(lab.starts().iter().all(|l| !l.contains(" 9.2.0 ")), "no new daemon was started: {:?}", lab.starts());
}

#[test]
fn a_started_daemon_that_frees_its_lock_before_the_rollback_reads_it_is_waited_for_and_the_update_stays() {
    let lab = Lab::new("ok");
    // the new daemon answers as another version, so the handoff rolls back; it frees its lock before rollback's first read
    std::fs::write(lab.h.path().join("test-free-before-rollback"), "").unwrap();
    let r = lab.upgrade(&fake_cfg(json!({"version": "9.2.0", "mode": "ok", "health_version": "9.1.9", "free_on_file": true})));
    let stages = lab.stages();
    assert!(Lab::done("failed")(&r), "{r:?}
{stages}");
    assert!(cause(&r).contains("the new daemon did not stop, so the update was not undone"), "{r:?}
{stages}");
    assert!(stages.contains("rollback handle wait: false"), "{stages}");
    assert_eq!(lab.live_version(), "membaton 9.2.0");
    assert!(!fake_process(&lab, "9.2.0").wait(Duration::ZERO), "the started daemon still runs");
    assert!(lab.starts().iter().all(|l| !l.contains(" 0.1.0 ")), "the old daemon was not started beside it: {:?}", lab.starts());
}

#[test]
fn a_started_daemon_not_yet_ended_after_the_kill_request_is_waited_for_and_the_update_stays() {
    let lab = Lab::new("ok");
    // the new daemon never takes its lock (no fake-go); the kill is not sent, so its handle is not signalled
    std::fs::write(lab.h.path().join("test-kill-unsent"), "").unwrap();
    let r = lab.upgrade(&fake_cfg(json!({"version": "9.2.0", "mode": "ok", "lock_on_file": true})));
    let stages = lab.stages();
    assert!(Lab::done("failed")(&r), "{r:?}
{stages}");
    assert!(cause(&r).contains("the new daemon did not take daemon.lock; the new daemon did not stop, so the update was not undone"), "{r:?}
{stages}");
    assert_eq!(lab.live_version(), "membaton 9.2.0");
    assert!(!fake_process(&lab, "9.2.0").wait(Duration::ZERO), "the started daemon still runs");
    assert!(lab.starts().iter().all(|l| !l.contains(" 0.1.0 ")), "the old daemon was not started: {:?}", lab.starts());
}

// ---- 0016 spec 6: the daemon records its own start; row 1's notice ----

#[test]
fn session_start_during_an_update_polls_to_its_deadline_then_names_the_update() {
    let h = TestHome::new(true);
    let _held = upgrade::hold_lock(&h.home(), Duration::ZERO).unwrap().unwrap();
    let input = json!({"session_id": "upd", "cwd": h.path()}).to_string();
    let hook = || {
        let mut c = membaton(h.path());
        c.args(["hook", "codex", "session-start"]);
        run(c, input.as_bytes(), Duration::from_secs(30))
    };
    let o = hook();
    assert_eq!(o.code, Some(0));
    assert!(o.elapsed >= Duration::from_millis(2900), "it polled /health to its 3-s deadline: {:?}", o.elapsed);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", o.stdout));
    assert_eq!(v["systemMessage"], start_failure_notice(Some(&StartCause::Updating)));
    assert_eq!(hook().stdout, "", "once per session");
    // the same while daemon.lock is held and empty, or published by a daemon that does not answer
    let lock = daemon::acquire(h.path()).unwrap().unwrap();
    for (sid, published) in [("upd-starting", false), ("upd-silent", true)] {
        if published {
            lock.publish(4242, h.port).unwrap();
        }
        let mut c = membaton(h.path());
        c.args(["hook", "codex", "session-start"]);
        let o = run(c, json!({"session_id": sid, "cwd": h.path()}).to_string().as_bytes(), Duration::from_secs(30));
        assert!(o.elapsed >= Duration::from_millis(2900), "{sid}: {:?}", o.elapsed);
        let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap_or_else(|e| panic!("{sid}: {e}: {}", o.stdout));
        assert_eq!(v["systemMessage"], start_failure_notice(Some(&StartCause::Updating)), "{sid}");
    }
    drop(lock);
    assert!(upgrade::read_starts(&h.path().join("state").join("starts")).is_empty(), "nothing was started");
}

/// The upgrader never reads the guard: a rollback past a full guard starts the old daemon, which records its own start.
#[test]
fn a_rollback_past_a_full_start_guard_starts_the_old_daemon_and_it_records_its_start() {
    let lab = Lab::new("ok");
    // the old exe is the real one, so its daemon records its own start
    std::fs::write(lab.live(), std::fs::read(EXE).unwrap()).unwrap();
    let g = common::m2c::Guard::new(lab.h.path());
    g.mark();
    lab.start_old();
    let starts = lab.h.path().join("state").join("starts");
    assert_eq!(upgrade::read_starts(&starts).len(), 1, "the started daemon recorded its own start");
    let now = membaton::auth::now_ms();
    std::fs::write(&starts, (0..5).rev().map(|i| format!("{}\n", now - 1000 - i)).collect::<String>()).unwrap();
    let l = Limits { stop: Duration::from_secs(8), start: Duration::from_secs(8), health: Duration::from_secs(8), ..limits() };
    let r = lab.upgrade_with(&fake("9.2.0", "exit", 0), &l);
    assert!(Lab::done("rolled_back")(&r), "{r:?}\n{}", lab.stages());
    assert_eq!(lab.answering().as_deref(), Some(daemon::VERSION), "the old daemon started past the full guard");
    assert_eq!(upgrade::read_starts(&starts).len(), 6, "and recorded its start");
}


// ---- 0016 spec 7: an old daemon that does not answer, the started pid, the upgrader's own image ----

#[test]
fn a_silent_old_daemon_running_the_installed_exe_is_ended_and_the_update_goes_on() {
    let lab = Lab::new("silent");
    lab.start_old();
    let LockState::Running { pid: old, .. } = lab.h.lock() else { panic!("the old daemon holds the lock") };
    let held = proc::Process::open(old).expect("the old daemon's process");
    let r = lab.upgrade(&fake("9.2.0", "ok", 0));
    let stages = lab.stages();
    assert!(Lab::done("updated")(&r), "{r:?}\n{stages}");
    assert!(held.wait(Duration::ZERO), "the silent old daemon was ended:\n{stages}");
    // it was ended only after the test limit for a /health proof (3 s) passed without one
    assert!(lab.stage_ms("handoff old daemon ended").is_some_and(|ms| ms >= 2900), "{stages}");
    assert_eq!(lab.answering().as_deref(), Some("9.2.0"), "{stages}");
}

#[test]
fn a_silent_old_daemon_with_another_image_is_left_running_and_the_update_fails_with_the_taskkill_cause() {
    let lab = Lab::new("ok");
    let other = lab.src.path().join("other.exe");
    std::fs::write(&other, fake("0.1.0", "silent", 0)).unwrap();
    let child = ensure::spawn_child(&other, &ensure::daemon_args(&lab.home()), &ensure::daemon_env().unwrap(), false).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !matches!(lab.h.lock(), LockState::Running { pid, .. } if pid == child.pid()) {
        assert!(Instant::now() < until, "the silent daemon did not publish its lock");
        std::thread::sleep(Duration::from_millis(50));
    }
    let pid = child.pid();
    let r = lab.upgrade(&fake("9.2.0", "ok", 0));
    assert!(Lab::done("failed")(&r), "{r:?}\n{}", lab.stages());
    assert_eq!(cause(&r), format!("the running daemon (pid {pid}) does not answer; end it with `taskkill /PID {pid}`, then start a new session"));
    assert_eq!(lab.live_version(), "membaton 0.1.0", "swapped back");
    assert_eq!(child.wait(Duration::ZERO), None, "a process with another image is not ended");
    assert!(lab.starts().iter().all(|l| !l.contains(" 9.2.0 ")), "no new daemon was started: {:?}", lab.starts());
}

#[test]
fn a_lock_of_another_pid_is_not_the_new_daemon() {
    let lab = Lab::new("ok");
    lab.start_old();
    // while the new daemon waits to take daemon.lock (lock_on_file), a daemon of the old version from another file takes it
    let intruder = lab.src.path().join("intruder.exe");
    std::fs::write(&intruder, fake("0.1.0", "ok", 0)).unwrap();
    let (home, path) = (lab.home(), lab.h.path().to_path_buf());
    let t = std::thread::spawn(move || {
        // past the upgrader's own waits before the start (the download's --version, the old daemon's stop)
        let until = Instant::now() + Duration::from_secs(120);
        while !std::fs::read_to_string(path.join("fake-starts")).unwrap_or_default().contains(" 9.2.0 ") {
            assert!(Instant::now() < until, "the new daemon was not started");
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut args = ensure::daemon_args(&home);
        args.extend(["--bind-retry-ms".to_string(), "10000".to_string()]);
        let child = ensure::spawn_child(&intruder, &args, &ensure::daemon_env().unwrap(), false).unwrap();
        while !matches!(daemon::read_lock(&path), Ok(LockState::Running { pid, .. }) if pid == child.pid()) {
            assert!(Instant::now() < until, "the intruder did not publish its lock: {:?} {:?} {:?}", child.wait(Duration::ZERO), daemon::read_lock(&path), std::fs::read_to_string(path.join("fake-starts")));
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::write(path.join("fake-go"), "").unwrap();
    });
    let l = Limits { stop: Duration::from_secs(8), start: Duration::from_secs(8), health: Duration::from_secs(8), ..limits() };
    let r = lab.upgrade_with(&fake_cfg(json!({"version": "9.2.0", "mode": "ok", "lock_on_file": true})), &l);
    let stages = lab.stages();
    assert!(t.join().is_ok(), "the intruder's thread failed; the upgrade: {r:?}\n{stages}");
    assert!(Lab::done("rolled_back")(&r), "{r:?}\n{stages}");
    assert!(cause(&r).contains("the new daemon ended with exit code 1"), "the intruder's lock was not taken for the new daemon: {r:?}\n{stages}");
    assert_eq!(lab.answering().as_deref(), Some("0.1.0"), "{stages}");
}

/// The upgrader this test started, with the helpers it recorded (`procs.txt` lines after `from`): on success and failure each
/// still running is ended, by its handle or by pid and creation time, and its end confirmed before the test home goes.
struct Upgrader {
    child: ensure::Child,
    from: usize,
}

impl Upgrader {
    /// The deferred-delete helpers this run recorded (debug builds, test home: `proc::record_left_job`).
    fn helpers(&self) -> Vec<(u32, i64)> {
        let text = std::fs::read_to_string(std::env::temp_dir().join("procs.txt")).unwrap_or_default();
        text.get(self.from..).unwrap_or("").lines().filter_map(|l| Some((l.split(' ').next()?.parse().ok()?, l.split(' ').nth(1)?.parse().ok()?))).collect()
    }
}

impl Drop for Upgrader {
    fn drop(&mut self) {
        let mut left = Vec::new();
        if self.child.wait(Duration::ZERO).is_none() {
            self.child.kill();
        }
        if self.child.wait(Duration::from_secs(10)).is_none() {
            left.push(format!("the upgrader {}", self.child.pid()));
        }
        for (pid, ctime) in self.helpers() {
            // the open handle keeps the pid from reuse between the identity check and the end
            let Some(p) = proc::Process::open_to_end(pid).filter(|p| p.ctime() == Some(ctime)) else { continue };
            if !p.wait(Duration::ZERO) {
                p.end();
            }
            if !p.wait(Duration::from_secs(10)) {
                left.push(format!("the helper {pid}"));
            }
        }
        if !left.is_empty() {
            let msg = format!("not ended: {}", left.join(", "));
            if std::thread::panicking() { eprintln!("{msg}") } else { panic!("{msg}") }
        }
    }
}

/// The upgrader started from the installed exe (a copy of this build), as session-start starts it; waited for at most
/// `wait`. With `gate` the handoff holds right after the swap (`test-hold-handoff`), and the wait starts only once it is
/// there, so the upgrader certainly still runs. `started` receives its pid and creation time.
fn own_image_run(wait: Duration, gate: bool, started: &std::cell::Cell<Option<(u32, i64)>>) {
    let lab = Lab::new("ok");
    std::fs::copy(EXE, lab.live()).unwrap();
    if gate {
        std::fs::write(lab.h.path().join("test-hold-handoff"), "").unwrap();
    }
    let new = fake("9.2.0", "ok", 0);
    let (rel, exe) = lab.release("9.2.0", &new, &new);
    let mut args = upgrade::upgrader_args(&lab.home(), &rel);
    args.extend(["--source".to_string(), exe.to_string_lossy().into_owned()]);
    let env = upgrade::upgrader_env(ensure::daemon_env().unwrap(), &|_| None);
    let from = std::fs::metadata(std::env::temp_dir().join("procs.txt")).map_or(0, |m| m.len() as usize);
    let child = ensure::spawn_child(&lab.live(), &args, &env, true).expect("breakaway allowed: run this from scripts/run_breakaway_tests.py");
    // declared after the lab, so it is dropped (and its processes ended) before the lab removes the home
    let upgrader = Upgrader { child, from };
    started.set(proc::creation_time(i64::from(upgrader.child.pid())).map(|c| (upgrader.child.pid(), c)));
    if gate {
        let until = Instant::now() + Duration::from_secs(60);
        while !lab.stages().contains("handoff held") {
            assert!(Instant::now() < until, "the upgrader did not reach the gate: {}", lab.h.log());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert_eq!(upgrader.child.wait(wait), Some(0), "the upgrader ended within {wait:?}: {}", lab.h.log());
    assert_eq!(lab.guard().outcome.as_deref(), Some("updated"), "{:?} {}", lab.guard(), lab.h.log());
    let olds = || -> Vec<String> {
        std::fs::read_dir(lab.dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".old-")).collect()
    };
    let until = Instant::now() + Duration::from_secs(30);
    while !olds().is_empty() {
        assert!(Instant::now() < until, "the upgrader's renamed image is still there: {:?}\n{}", olds(), lab.h.log());
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(lab.live_version(), "membaton 9.2.0");
    // the file's absence does not say the helper has ended: each recorded helper still there is waited for through its handle
    for (pid, ctime) in upgrader.helpers() {
        if let Some(p) = proc::Process::open(pid).filter(|p| p.ctime() == Some(ctime)) {
            assert!(p.wait(Duration::from_secs(10)), "the delete helper {pid} did not end after its delete");
        }
    }
}

/// The upgrader running from the installed exe renames its own file in the swap; that file goes once the upgrader has
/// ended (setup's deferred delete, which starts with breakaway), so this runs from `scripts/run_breakaway_tests.py` (U24).
#[test]
#[ignore]
fn the_upgrader_s_own_renamed_image_is_deleted_after_it_exits() {
    own_image_run(Duration::from_secs(60), false, &std::cell::Cell::new(None));
}

/// The same run held at the handoff's test gate, then waited for 0 ms: the failing test still ends the upgrader it started
/// (and any helper it recorded) before its home goes.
#[test]
#[ignore]
fn the_own_image_test_ends_its_upgrader_when_its_wait_limit_passes() {
    let started = std::cell::Cell::new(None);
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| own_image_run(Duration::ZERO, true, &started)));
    assert!(failed.is_err(), "the zero wait limit failed the run");
    let (pid, ctime) = started.get().expect("the upgrader started");
    assert!(!proc::is_alive(i64::from(pid), ctime), "the upgrader {pid} still runs");
}

/// The pre-swap wait reaches its limit while the installed old daemon holds daemon.lock empty; between the swap and the
/// handoff (its test gate) the old daemon publishes (`ok`) or frees the lock (`freed`). The handoff still ends with
/// `failed_after_migration`: the new exe stays, no shutdown, no forced end, no new daemon.
fn a_migration_past_the_pre_swap_limit(mode: &str) {
    let lab = Lab::new("ok");
    std::fs::write(lab.live(), fake_cfg(json!({"version": "0.1.0", "mode": mode, "publish_on_file": true}))).unwrap();
    let old = ensure::spawn_child(&lab.live(), &ensure::daemon_args(&lab.home()), &ensure::daemon_env().unwrap(), false).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while lab.h.lock() != LockState::Starting {
        assert!(Instant::now() < until, "the old daemon did not take daemon.lock");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::write(lab.h.path().join("test-hold-handoff"), "").unwrap();
    let (path, old_pid, mode2) = (lab.h.path().to_path_buf(), old.pid(), mode.to_string());
    let t = std::thread::spawn(move || {
        // past the upgrader's own waits before the gate (the download's --version, the pre-swap wait, the swap)
        let until = Instant::now() + Duration::from_secs(120);
        // the gate is reached only after the swap, so the pre-swap wait (lock still empty) ended at its limit
        while !std::fs::read_to_string(path.join("test-stages")).unwrap_or_default().contains("handoff held") {
            assert!(Instant::now() < until, "the handoff did not reach its gate");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(daemon::read_lock(&path).unwrap(), LockState::Starting, "the lock was still empty at the limit");
        std::fs::write(path.join("fake-publish"), "").unwrap();
        while !match daemon::read_lock(&path).unwrap() {
            LockState::Running { pid, .. } => mode2 == "ok" && pid == old_pid,
            LockState::Free => mode2 == "freed",
            LockState::Starting => false,
        } {
            assert!(Instant::now() < until, "the old daemon did not publish or free its lock");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::write(path.join("test-go-handoff"), "").unwrap();
    });
    let l = Limits { migrate: Duration::from_secs(1), ..limits() };
    let r = lab.upgrade_with(&fake("9.2.0", "ok", 0), &l);
    let stages = lab.stages();
    assert!(t.join().is_ok(), "the gate thread failed; the upgrade: {r:?}\n{stages}");
    assert!(Lab::done("failed_after_migration")(&r), "{r:?}\n{stages}");
    assert_eq!(cause(&r), "the migration still runs");
    assert_eq!(lab.live_version(), "membaton 9.2.0", "the new exe stays");
    assert!(!stages.contains("shutdown request sent") && !stages.contains("old daemon ended") && !stages.contains("new start"), "{stages}");
    assert!(lab.starts().iter().all(|s| !s.contains(" 9.2.0 ")), "no new daemon: {:?}", lab.starts());
    if mode == "ok" {
        assert_eq!(old.wait(Duration::ZERO), None, "the old daemon was neither asked to stop nor ended");
        assert!(matches!(lab.h.lock(), LockState::Running { pid, .. } if pid == old.pid()));
    }
}

#[test]
fn a_migration_past_the_pre_swap_limit_then_published_fails_after_migration() {
    a_migration_past_the_pre_swap_limit("ok");
}

#[test]
fn a_migration_past_the_pre_swap_limit_then_freed_fails_after_migration() {
    a_migration_past_the_pre_swap_limit("freed");
}

#[test]
fn a_silent_old_daemon_that_publishes_while_the_upgrader_waits_before_the_swap_is_ended() {
    let lab = Lab::new("ok");
    // the installed old daemon holds daemon.lock empty until the test lets it publish, then answers nothing
    std::fs::write(lab.live(), fake_cfg(json!({"version": "0.1.0", "mode": "silent", "publish_on_file": true}))).unwrap();
    let old = ensure::spawn_child(&lab.live(), &ensure::daemon_args(&lab.home()), &ensure::daemon_env().unwrap(), false).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while lab.h.lock() != LockState::Starting {
        assert!(Instant::now() < until, "the old daemon did not take daemon.lock");
        std::thread::sleep(Duration::from_millis(20));
    }
    let path = lab.h.path().to_path_buf();
    let t = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(20);
        while !std::fs::read_to_string(path.join("test-stages")).unwrap_or_default().contains("pre-swap wait for a starting daemon") {
            assert!(Instant::now() < until, "the upgrader did not wait before the swap");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::write(path.join("fake-publish"), "").unwrap();
    });
    let l = Limits { migrate: Duration::from_secs(30), ..limits() };
    let r = lab.upgrade_with(&fake("9.2.0", "ok", 0), &l);
    t.join().unwrap();
    let stages = lab.stages();
    assert!(Lab::done("updated")(&r), "{r:?}\n{stages}");
    assert!(old.wait(Duration::ZERO).is_some(), "the silent old daemon was ended:\n{stages}");
    assert!(stages.contains("handoff old daemon ended: true"), "{stages}");
    assert_eq!(lab.answering().as_deref(), Some("9.2.0"), "{stages}");
}
