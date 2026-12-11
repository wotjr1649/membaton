//! The ancestor walk and the Codex parent check over an injected lookup (spec section 3, section 2).
use membaton::hookcli::parent_is_codex;
use membaton::proc::{Info, host_process_header, parent_image, walk};
use membaton::scope::parse_host_process;
use std::collections::HashMap;

/// pid -> (parent, ctime, image)
fn table(rows: &[(i64, i64, i64, &str)]) -> impl Fn(i64) -> Option<Info> + use<> {
    let m: HashMap<i64, Info> = rows.iter().map(|&(pid, parent, ctime, image)| (pid, Info { parent, ctime, image: image.into() })).collect();
    move |pid| m.get(&pid).cloned()
}

#[test]
fn the_walk_goes_parent_first_and_stops_after_the_limit() {
    // 1 <- 2 <- ... <- 12, each parent created earlier than its child
    let rows: Vec<_> = (1..=12).map(|p| (p, p + 1, 1000 - p * 10, "x.exe")).collect();
    let l = table(&rows);
    let w = walk(1, 8, &l);
    assert_eq!(w.iter().map(|a| a.pid).collect::<Vec<_>>(), (2..=9).collect::<Vec<_>>());
    assert_eq!(w[0].ctime, 980);
    assert_eq!(walk(1, 1, &l).len(), 1);
    assert_eq!(walk(11, 8, &l).iter().map(|a| a.pid).collect::<Vec<_>>(), vec![12], "12 has no row: it cannot be opened");
}

#[test]
fn a_parent_not_created_earlier_is_not_listed_and_ends_the_walk() {
    for parent_ctime in [500, 501] {
        // 1 (ctime 500) <- 2 (the same or later) <- 3
        let l = table(&[(1, 2, 500, "a.exe"), (2, 3, parent_ctime, "b.exe"), (3, 0, 100, "c.exe")]);
        assert!(walk(1, 8, &l).is_empty(), "ctime {parent_ctime}");
    }
    // the chain continues only while each child is later than its parent: 3 is later than 4 is false
    let l = table(&[(1, 2, 500, "a"), (2, 3, 400, "b"), (3, 4, 400, "c"), (4, 0, 100, "d")]);
    assert_eq!(walk(1, 8, &l).iter().map(|a| a.pid).collect::<Vec<_>>(), vec![2]);
}

#[test]
fn the_walk_stops_at_a_process_that_cannot_be_opened() {
    let l = table(&[(1, 2, 500, "a"), (2, 3, 400, "b"), (4, 0, 100, "d")]); // 3 is missing
    assert_eq!(walk(1, 8, &l).iter().map(|a| a.pid).collect::<Vec<_>>(), vec![2]);
    assert!(walk(9, 8, &l).is_empty(), "an unknown start");
}

#[test]
fn the_parent_image_and_the_codex_check() {
    let l = table(&[(1, 2, 500, "helper.exe"), (2, 0, 400, "Codex.exe"), (5, 6, 500, "helper.exe"), (6, 0, 600, "codex.exe"), (7, 8, 500, "h.exe")]);
    assert_eq!(parent_image(1, &l).as_deref(), Some("Codex.exe"));
    assert!(parent_is_codex(parent_image(1, &l).as_deref()));
    // a parent created later than its child: a reused pid, cannot be determined
    assert_eq!(parent_image(5, &l), None);
    assert!(!parent_is_codex(parent_image(5, &l).as_deref()));
    // a parent that cannot be opened
    assert!(!parent_is_codex(parent_image(7, &l).as_deref()));
    assert!(!parent_is_codex(None));
    for (name, yes) in [("codex.exe", true), ("CODEX.EXE", true), ("codex-launcher.exe", true), ("codex", true), ("cod.exe", false), ("cmd.exe", false), ("xcodex.exe", false), ("", false)] {
        assert_eq!(parent_is_codex(Some(name)), yes, "{name}");
    }
}

#[test]
fn the_header_value_is_what_the_daemon_parses() {
    let l = table(&[(1, 2, 500, "a"), (2, 3, 400, "b"), (3, 0, 300, "c")]);
    let h = host_process_header(&walk(1, 8, &l));
    assert_eq!(h, "2.400;3.300");
    assert_eq!(parse_host_process(&h), Some(vec![(2, 400), (3, 300)]));
}

#[test]
fn the_real_walk_starts_at_this_process_parent() {
    let a = membaton::proc::ancestors(8);
    assert!(!a.is_empty() && a.len() <= 8);
    assert!(a.windows(2).all(|w| w[0].ctime > w[1].ctime), "older and older: {a:?}");
    assert!(a.iter().all(|x| !x.image.is_empty()));
}


// ---- the runner (0016 spec 3) ----

use membaton::proc::{Error as RunError, Kind, Opts, Pipe, creation_time, run};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// A folder for one test's scripts and pid files, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("membaton-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }

    /// A `.cmd` script of these lines.
    fn script(&self, name: &str, lines: &[&str]) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, format!("@echo off\r\n{}\r\n", lines.join("\r\n"))).unwrap();
        p
    }

    fn pid_file(&self) -> PathBuf {
        self.0.join("gc.txt")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// cmd lines that start a PowerShell grandchild writing its pid to `pid` and sleeping 60 s, sharing the script's
/// standard handles; `wait` makes the script wait until the pid is written.
fn grandchild(pid: &Path, wait: bool) -> Vec<String> {
    let p = pid.display();
    let mut v = vec![format!("start \"\" /b powershell.exe -NoProfile -NonInteractive -Command \"Set-Content -LiteralPath '{p}' -Value $PID; Start-Sleep 60\"")];
    if wait {
        v.extend([":w".into(), format!("if not exist \"{p}\" (%SystemRoot%\\System32\\PING.EXE -n 2 127.0.0.1 >nul & goto w)")]);
    }
    v
}

fn read_pid(p: &Path) -> i64 {
    // the file can exist a moment before PowerShell has written it
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(n) = std::fs::read_to_string(p).ok().and_then(|t| t.trim().parse().ok()) {
            return n;
        }
        assert!(Instant::now() < until, "no pid in {}", p.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether the process ends within `wait` (it may take a moment after its job is terminated).
fn ends_within(pid: i64, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    while creation_time(pid).is_some() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

fn kill(pid: i64) {
    membaton::proc::terminate(pid);
}

fn lines(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

#[test]
fn a_grandchild_started_at_once_does_not_outlive_a_normal_exit() {
    let d = Dir::new("runner-owned");
    let mut l = grandchild(&d.pid_file(), true);
    l.push("echo done".into());
    let s = d.script("launch.cmd", &lines(&l));
    let o = run(&mut Command::new(&s), Opts { stdout: Pipe::Read(4096), ..Opts::new(Kind::Owned, Duration::from_secs(60)) }).unwrap();
    assert!(o.status.is_some_and(|s| s.success()), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stdout).contains("done"));
    let pid = read_pid(&d.pid_file());
    let ended = ends_within(pid, Duration::from_secs(5));
    kill(pid);
    assert!(ended, "the grandchild {pid} survived its parent's normal exit");
}

#[test]
fn a_grandchild_holding_stdout_returns_within_250_ms_with_complete_false() {
    let d = Dir::new("runner-hold");
    let mut l = grandchild(&d.pid_file(), false);
    l.push("echo answer".into());
    let s = d.script("launch.cmd", &lines(&l));
    let t = Instant::now();
    let o = run(&mut Command::new(&s), Opts { stdout: Pipe::Read(4096), ..Opts::new(Kind::Owned, Duration::from_secs(60)) }).unwrap();
    let took = t.elapsed();
    assert!(o.status.is_some_and(|s| s.success()), "{o:?}");
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "answer", "the output read before the parent's exit counts");
    assert!(!o.complete, "a descendant held the pipe");
    // the grandchild sleeps 60 s; the call ends 250 ms after its parent
    assert!(took < Duration::from_secs(3), "{took:?}");
}

#[test]
fn a_host_helper_survives_a_normal_exit_and_dies_at_the_deadline() {
    let d = Dir::new("runner-host");
    let s = d.script("launch.cmd", &lines(&grandchild(&d.pid_file(), true)));
    let o = run(&mut Command::new(&s), Opts { stdout: Pipe::Read(4096), stderr: Pipe::Read(4096), ..Opts::new(Kind::Host, Duration::from_secs(60)) }).unwrap();
    assert!(o.status.is_some_and(|s| s.success()), "{o:?}");
    let pid = read_pid(&d.pid_file());
    let ended = ends_within(pid, Duration::from_secs(1));
    kill(pid);
    assert!(!ended, "a host's helper survives a normal exit");
    // at the deadline the whole tree goes, the helper included
    std::fs::remove_file(d.pid_file()).unwrap();
    let mut l = grandchild(&d.pid_file(), true);
    l.push("%SystemRoot%\\System32\\PING.EXE -n 60 127.0.0.1 >nul".into());
    let s = d.script("hang.cmd", &lines(&l));
    let t = Instant::now();
    let o = run(&mut Command::new(&s), Opts { stdout: Pipe::Read(4096), ..Opts::new(Kind::Host, Duration::from_secs(8)) }).unwrap();
    assert!(o.status.is_none() && !o.complete, "{o:?}");
    assert!(t.elapsed() < Duration::from_secs(12), "{:?}", t.elapsed());
    let pid = read_pid(&d.pid_file());
    let ended = ends_within(pid, Duration::from_secs(5));
    kill(pid);
    assert!(ended, "the helper {pid} survived the deadline");
}

#[test]
fn a_failed_job_step_ends_the_suspended_child_before_it_runs() {
    let d = Dir::new("runner-job");
    let marker = d.0.join("ran.txt");
    let s = d.script("mark.cmd", &[&format!("echo x> \"{}\"", marker.display())]);
    for step in ["create", "limits", "assign", "resume"] {
        let o = Opts { fail_step: Some(step), ..Opts::new(Kind::Owned, Duration::from_secs(10)) };
        let Err(RunError::Job { step: s2, pid }) = run(&mut Command::new(&s), o) else { panic!("{step}: no job error") };
        assert!(s2.starts_with(step), "{s2}");
        assert_eq!(RunError::Job { step: s2.clone(), pid }.to_string(), format!("job: {s2}"));
        assert!(ends_within(i64::from(pid), Duration::from_secs(5)), "{step}: the child {pid} was left");
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(!marker.exists(), "a child ran outside its job");
    // and with no failure it runs
    run(&mut Command::new(&s), Opts::new(Kind::Owned, Duration::from_secs(10))).unwrap();
    assert!(marker.exists());
}

#[test]
fn a_capped_pipe_is_drained_and_marked_incomplete_and_stdin_is_fed() {
    let d = Dir::new("runner-cap");
    let s = d.script("lots.cmd", &["for /l %%i in (1,1,3000) do @echo 0123456789"]);
    let o = run(&mut Command::new(&s), Opts { stdout: Pipe::Read(1000), ..Opts::new(Kind::Owned, Duration::from_secs(30)) }).unwrap();
    assert!(o.status.is_some_and(|s| s.success()), "the child was not blocked: {o:?}");
    assert_eq!(o.stdout.len(), 1000);
    assert!(!o.complete);
    let all = run(&mut Command::new(&s), Opts { stdout: Pipe::Read(1 << 20), ..Opts::new(Kind::Owned, Duration::from_secs(30)) }).unwrap();
    assert!(all.complete && all.stdout.len() == 36_000, "{}", all.stdout.len());
    let findstr = Path::new(&std::env::var("SystemRoot").unwrap()).join(r"System32\findstr.exe");
    let o = run(Command::new(findstr).arg("^"), Opts { stdin: Some(b"fed\r\n".to_vec()), stdout: Pipe::Read(100), ..Opts::new(Kind::Owned, Duration::from_secs(10)) }).unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "fed");
    assert!(o.complete);
    // a program that does not exist is a spawn error
    assert!(matches!(run(&mut Command::new(d.0.join("none.exe")), Opts::new(Kind::Owned, Duration::from_secs(1))), Err(RunError::Spawn(e)) if e.kind() == std::io::ErrorKind::NotFound));
}

/// The exe version check (and through the same runner kind `netsh` and the update-path curl calls) leaves no descendant.
#[test]
fn a_version_stand_in_leaves_no_descendant_after_a_normal_exit() {
    let d = Dir::new("runner-version");
    let mut l = grandchild(&d.pid_file(), true);
    l.push("echo membaton 9.9.9".into());
    let s = d.script("membaton.cmd", &lines(&l));
    let t = Instant::now();
    assert_eq!(membaton::upgrade::exe_version(&s).unwrap(), "membaton 9.9.9");
    // the grandchild sleeps 60 s and holds the pipe: the check does not wait for it
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    let pid = read_pid(&d.pid_file());
    let ended = ends_within(pid, Duration::from_secs(5));
    kill(pid);
    assert!(ended, "the version check's grandchild {pid} survived");
}


#[test]
fn no_summarizer_child_starts_once_the_daemon_stops() {
    // only the daemon sets this; no other test of this binary runs a stoppable child
    let t = Dir::new("stopped");
    let mark = t.0.join("ran.txt");
    let mut cmd = Command::new("cmd.exe");
    cmd.arg("/c").arg(format!("echo x> \"{}\"", mark.display()));
    membaton::proc::stop_children();
    let r = run(&mut cmd, Opts { stoppable: true, ..Opts::new(Kind::Owned, Duration::from_secs(10)) });
    assert!(matches!(r, Err(membaton::proc::Error::Spawn(_))), "{r:?}");
    assert!(!mark.exists(), "the child ran");
    assert!(run(Command::new("cmd.exe").args(["/c", "exit 0"]), Opts::new(Kind::Owned, Duration::from_secs(10))).is_ok(), "other children still run");
}
