//! The test folder helper (0023 P1c): removal of read-only and briefly held files, folder names that state their owner process, and the
//! sweep of the folders of processes confirmed ended.
#![cfg(debug_assertions)]
use crate::common::{self, TempDir};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::AtomicU32;
use std::time::Duration;

fn read_only(f: &Path) {
    let mut perm = std::fs::metadata(f).unwrap().permissions();
    perm.set_readonly(true);
    std::fs::set_permissions(f, perm).unwrap();
}

/// A thread that holds `f` open without sharing for `ms` milliseconds; returns once the file is held.
fn hold(f: &Path, ms: u64) -> std::thread::JoinHandle<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let f = f.to_path_buf();
    let t = std::thread::spawn(move || {
        let held = std::fs::OpenOptions::new().write(true).share_mode(0).open(&f).unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(ms));
        drop(held);
    });
    rx.recv().unwrap();
    t
}

#[test]
fn a_folder_holding_a_read_only_file_is_removed_on_drop() {
    let d = TempDir::new("ro");
    let p = d.path().to_path_buf();
    std::fs::create_dir(p.join("sub")).unwrap();
    let f = p.join("sub").join("locked.txt");
    std::fs::write(&f, "x").unwrap();
    read_only(&f);
    drop(d);
    assert!(!p.exists(), "the folder with a read-only file is gone");
}

#[test]
fn a_folder_with_a_file_held_for_a_moment_is_removed_after_retries() {
    let d = TempDir::new("held");
    let p = d.path().to_path_buf();
    let f = p.join("held.txt");
    std::fs::write(&f, "x").unwrap();
    let t = hold(&f, 300);
    drop(d);
    t.join().unwrap();
    assert!(!p.exists(), "the folder was removed once the file was released");
}

#[test]
fn a_removal_that_keeps_failing_reports_without_panicking() {
    let d = TempDir::new("stuck");
    let p = d.path().to_path_buf();
    let f = p.join("held.txt");
    std::fs::write(&f, "x").unwrap();
    let t = hold(&f, 500);
    let e = common::remove_dir_tries(&p, 3).expect_err("a held file is not removable within two short pauses");
    assert!(e.contains("held") || e.contains("stuck"), "{e}");
    assert!(p.exists());
    t.join().unwrap();
    drop(d);
    assert!(!p.exists());
}

fn mine() -> (u32, i64) {
    let pid = std::process::id();
    (pid, membaton::proc::creation_time(i64::from(pid)).unwrap())
}

#[test]
fn a_new_folder_is_named_for_the_pid_and_the_creation_time_of_this_process() {
    let d = TempDir::new("owner");
    let (pid, ctime) = mine();
    let name = d.path().file_name().unwrap().to_str().unwrap().to_string();
    assert!(name.starts_with(&format!("membaton-test-{pid}-{ctime}-owner-")), "{name}");
}

/// A folder that already has the next name, with a sentinel inside, is neither deleted nor adopted: the new folder takes the next free name.
#[test]
fn a_folder_that_already_has_the_name_is_skipped_never_deleted_or_adopted() {
    let root = TempDir::new("collide");
    let (pid, ctime) = mine();
    let taken = root.path().join(format!("membaton-test-{pid}-{ctime}-t-0"));
    std::fs::create_dir(&taken).unwrap();
    std::fs::write(taken.join("sentinel.txt"), "keep").unwrap();
    let made = common::create_dir_in(root.path(), "t", &AtomicU32::new(0));
    assert_ne!(made, taken);
    assert!(made.ends_with(format!("membaton-test-{pid}-{ctime}-t-1")), "{}", made.display());
    assert_eq!(std::fs::read_to_string(taken.join("sentinel.txt")).unwrap(), "keep");
    assert_eq!(std::fs::read_dir(&made).unwrap().count(), 0, "the new folder is empty, not the old one");
}

/// (pid, creation time) of a process that has ended; the child is returned too, so a test can keep its handle open.
fn ended() -> ((i64, i64), std::process::Child) {
    let (c, id) = running();
    let mut c = c;
    c.kill().unwrap();
    c.wait().unwrap();
    (id, c)
}

fn running() -> (std::process::Child, (i64, i64)) {
    let ping = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32").join("PING.EXE");
    let c = std::process::Command::new(ping).args(["-n", "60", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
    let id = (i64::from(c.id()), membaton::proc::creation_time(i64::from(c.id())).expect("the process runs"));
    (c, id)
}

#[test]
fn the_sweep_removes_only_folders_named_for_a_process_confirmed_ended() {
    let root = TempDir::new("sweep");
    let r = root.path();
    let (mpid, mctime) = mine();
    let ((dpid, dctime), _gone) = ended();
    let ((hpid, hctime), held) = ended();
    let (mut live, (lpid, lctime)) = running();
    let folder = |name: String| {
        let d = r.join(name);
        std::fs::create_dir(&d).unwrap();
        let f = d.join("f.txt");
        std::fs::write(&f, "x").unwrap();
        read_only(&f);
        d
    };
    // removed: an ended process; an ended process whose handle is still open (held); a live pid under another creation time (reused)
    let removed = [
        folder(format!("membaton-test-{dpid}-{dctime}-t-0")),
        folder(format!("membaton-test-{hpid}-{hctime}-t-0")),
        folder(format!("membaton-test-{lpid}-{}-t-0", lctime + 1)),
    ];
    // kept: a live process (another one, and this one by any creation time), and every name that is not exactly the new pattern
    let kept = [
        folder(format!("membaton-test-{lpid}-{lctime}-t-0")),
        folder(format!("membaton-test-{mpid}-{mctime}-t-0")),
        folder(format!("membaton-test-{mpid}-{}-t-0", mctime + 1)),
        folder(format!("membaton-test-{dpid}-t-0")),           // the old pattern: no creation time
        folder(format!("membaton-test-{dpid}-12-0")),
        folder(format!("membaton-test-{dpid}-5-t-0")),          // a creation time too short to be one
        folder(format!("membaton-test-{dpid}-{}-t-0", "0".repeat(17))),
        folder(format!("membaton-test-x-{dctime}-t-0")),
        folder(format!("membaton-test-{dpid}-{dctime}-t-x")),
        folder(format!("membaton-test-{dpid}-{dctime}--0")),
        // numbers the creator never writes: a pid of 0 or above u32::MAX, a leading zero, a counter above u32::MAX
        folder(format!("membaton-test-0-{dctime}-t-0")),
        folder(format!("membaton-test-{}-{dctime}-t-0", u64::from(u32::MAX) + 1)),
        folder(format!("membaton-test-0{dpid}-{dctime}-t-0")),
        folder(format!("membaton-test-{dpid}-0{dctime}-t-0")),
        folder(format!("membaton-test-{dpid}-{dctime}-t-{}", u64::from(u32::MAX) + 1)),
        folder(format!("membaton-test-{dpid}-{dctime}-t-00")),
        folder(format!("other-{dpid}-{dctime}-t-0")),
        folder("membaton-test-".to_string()),
    ];
    let file = r.join(format!("membaton-test-{dpid}-{dctime}-file-0"));
    std::fs::write(&file, "x").unwrap();
    assert_eq!(common::sweep(r), removed.len());
    for gone in &removed {
        assert!(!gone.exists(), "{} is gone", gone.display());
    }
    for k in kept.iter().chain([&file]) {
        assert!(k.exists(), "{} stays", k.display());
    }
    assert_eq!(common::sweep(r), 0, "nothing is left to sweep, and a folder already gone is no failure");
    drop(held);
    live.kill().unwrap();
    live.wait().unwrap();
}
