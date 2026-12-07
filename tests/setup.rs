//! setup, update, uninstall and autostart (0003 spec sections 4 to 6, plan D4) with fake hosts
//! (`examples/fake_host.rs`) and fake installed executables (`examples/fake_daemon.rs`), in test homes: the Run,
//! `Path` and `MEMBATON_PORT` changes are printed, never made.
#![cfg(debug_assertions)]
mod common;

use common::TempDir;
use common::m2c::*;
use membaton::daemon::{self, LockState};
use membaton::port;
use membaton::setup::{self, Ctx, RegKind, Ui, VarChange};
use membaton::upgrade::{self, Limits};
use serde_json::json;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn example(name: &str) -> PathBuf {
    Path::new(EXE).with_file_name("examples").join(format!("{name}.exe"))
}

fn fake_exe(version: &str, mode: &str) -> Vec<u8> {
    let mut b = std::fs::read(example("fake_daemon")).expect("examples/fake_daemon.exe: cargo test builds the examples");
    b.extend(format!("\n#FAKECFG{}", json!({"version": version, "mode": mode})).as_bytes());
    b
}

#[derive(Default)]
struct Script {
    answers: VecDeque<Option<bool>>,
    asked: Vec<String>,
    lines: Vec<String>,
}

impl Ui for Script {
    fn say(&mut self, line: &str) {
        self.lines.push(line.to_string());
    }
    fn ask(&mut self, q: &str) -> Option<bool> {
        self.asked.push(q.to_string());
        self.answers.pop_front().flatten()
    }
}

impl Script {
    fn answering(a: &[Option<bool>]) -> Script {
        Script { answers: a.iter().copied().collect(), ..Script::default() }
    }
    fn text(&self) -> String {
        self.lines.join("\n")
    }
    fn has(&self, needle: &str) -> bool {
        self.lines.iter().any(|l| l.contains(needle))
    }
}

/// A test home with an installed exe of this version (so setup keeps it), fake hosts and a Codex home.
struct Lab {
    h: TestHome,
    hosts: TempDir,
    codex_home: TempDir,
}

impl Lab {
    fn new() -> Lab {
        let lab = Lab::bare();
        std::fs::create_dir_all(lab.install()).unwrap();
        std::fs::write(lab.install().join("membaton.exe"), fake_exe(daemon::VERSION, "ok")).unwrap();
        lab
    }

    fn bare() -> Lab {
        let lab = Lab { h: TestHome::new(true), hosts: TempDir::new("hosts"), codex_home: TempDir::new("codex-home") };
        for h in ["claude", "codex"] {
            std::fs::copy(example("fake_host"), lab.hosts.path().join(format!("{h}.exe"))).expect("examples/fake_host.exe");
        }
        lab
    }

    fn install(&self) -> PathBuf {
        self.h.path().join("install")
    }

    fn bin(&self) -> PathBuf {
        self.h.path().join("bin")
    }

    fn ctx(&self) -> Ctx {
        let s = Duration::from_secs;
        Ctx {
            home: self.h.home(),
            exe: PathBuf::from(EXE),
            path_var: Some(self.hosts.path().as_os_str().to_owned()),
            elevated: false,
            codex_home: self.codex_home.path().to_path_buf(),
            limits: Limits { migrate: s(10), stop: s(5), start: s(10), health: s(10), retry: s(1), bind_retry: s(1), breakaway: false },
        }
    }

    fn state(&self, host: &str, v: serde_json::Value) {
        std::fs::write(self.hosts.path().join(format!("{host}-state.json")), v.to_string()).unwrap();
    }

    fn fail(&self, host: &str, args: &str) {
        std::fs::write(self.hosts.path().join(format!("{host}-fail")), args).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.hosts.path().join("calls.txt")).unwrap_or_default().lines().map(String::from).collect()
    }

    fn codex_config(&self) {
        std::fs::write(self.codex_home.path().join("config.toml"), "[marketplaces.wm]\nsource_type = \"git\"\nsource = \"wotjr1649/marketplace\"\n").unwrap();
    }

    fn installed_both(&self) {
        self.state("claude", json!({"marketplace": true, "installed": true}));
        self.state("codex", json!({"marketplace": true, "installed": true}));
        self.codex_config();
    }
}

// ---- setup ----

#[test]
fn setup_with_consent_installs_both_plugins_and_prints_the_codex_entry() {
    let lab = Lab::new();
    let mut ui = Script::answering(&[Some(true), Some(true)]);
    assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    assert_eq!(
        lab.calls(),
        [
            "claude plugin list --json",
            "claude plugin marketplace list --json",
            "claude plugin marketplace add wotjr1649/marketplace",
            "claude plugin marketplace list --json",
            "claude plugin install membaton@wm --scope user",
            "codex --version",
            "codex plugin list --json",
            "codex plugin marketplace list --json",
            "codex plugin marketplace add wotjr1649/marketplace --json",
            "codex plugin add membaton@wm",
        ]
    );
    let copy = lab.bin().join(format!("mcp-headers-codex-{}.exe", lab.h.port));
    assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(lab.install().join("membaton.exe")).unwrap());
    let entry = setup::codex_entry(lab.h.port, &copy);
    assert!(ui.text().contains(&entry), "{}", ui.text());
    assert!(entry.contains(&format!("url = \"http://127.0.0.1:{}/mcp\"", lab.h.port)) && entry.contains("default_tools_approval_mode = \"approve\""));
    assert!(ui.has("open /hooks and approve") && ui.has("mcp__plugin_membaton_membaton__*"));
    assert!(ui.has(&format!("Kept the installed MemBaton {}", daemon::VERSION)));
    assert!(ui.has("Test home: would add") && ui.has("Test home: would set HKCU Run"), "{}", ui.text());
    assert_eq!(ui.lines.last().unwrap(), "Next: choose a summarizer. Run `membaton summarizer detect`.");
    assert_eq!(ui.asked.len(), 2, "only the plugin questions with a test home: {:?}", ui.asked);
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(setup::record_path(&lab.h.home())).unwrap()).unwrap();
    assert_eq!(record["version"], daemon::VERSION);
    assert!(record["at_ms"].as_i64().unwrap() > 0);
}

#[test]
fn setup_without_consent_or_console_prints_the_commands() {
    for answer in [Some(false), None] {
        let lab = Lab::new();
        let mut ui = Script::answering(&[answer, answer]);
        assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
        assert_eq!(lab.calls(), ["claude plugin list --json", "codex --version", "codex plugin list --json"], "{answer:?}");
        assert!(ui.has("Claude Code: not installed. To install it: `claude plugin marketplace add wotjr1649/marketplace`, then `claude plugin install membaton@<m> --scope user`"), "{}", ui.text());
        assert!(ui.has("`codex plugin add membaton@<m>`"));
        assert!(ui.has("[mcp_servers.membaton]"), "the Codex entry is always printed");
    }
}

#[test]
fn setup_asks_nothing_when_the_plugins_are_installed() {
    let lab = Lab::new();
    lab.installed_both();
    let mut ui = Script::default();
    assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(ui.asked.is_empty(), "{:?}", ui.asked);
    assert!(ui.has("Claude Code: the MemBaton plugin is installed.") && ui.has("Codex: the MemBaton plugin is installed."));
    assert!(!lab.calls().iter().any(|c| c.contains("mcp add")));
}

#[test]
fn a_failing_host_command_does_not_stop_setup_but_fails_it() {
    let lab = Lab::new();
    lab.fail("claude", "plugin install");
    let mut ui = Script::answering(&[Some(true), Some(true)]);
    assert!(!setup::setup(&lab.ctx(), &mut ui));
    assert!(ui.has("`claude plugin install membaton@wm --scope user` failed: simulated failure"), "{}", ui.text());
    assert!(lab.calls().contains(&"codex plugin add membaton@wm".to_string()), "Codex still runs");
    assert!(ui.has("Next: choose a summarizer"));
}

#[test]
fn codex_without_the_helper_variables_is_skipped() {
    let lab = Lab::new();
    lab.state("codex", json!({"version": "0.173.0"}));
    let mut ui = Script::answering(&[Some(false)]);
    assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(ui.has("Codex 0.173.0 lacks http_headers_helper_env_vars"), "{}", ui.text());
    assert!(!lab.calls().iter().any(|c| c.starts_with("codex plugin")));
}

#[test]
fn setup_and_uninstall_refuse_elevated_and_stop_while_an_update_runs() {
    let lab = Lab::new();
    let mut c = lab.ctx();
    c.elevated = true;
    for run in [setup::setup as fn(&Ctx, &mut dyn Ui) -> bool, setup::uninstall] {
        let mut ui = Script::default();
        assert!(!run(&c, &mut ui));
        assert!(ui.text().ends_with("refused: run it from a terminal without administrator rights."), "{}", ui.text());
    }
    let held = upgrade::hold_lock(&lab.h.home(), Duration::ZERO).unwrap().unwrap();
    for run in [setup::setup as fn(&Ctx, &mut dyn Ui) -> bool, setup::uninstall] {
        let mut ui = Script::default();
        assert!(!run(&lab.ctx(), &mut ui));
        assert!(ui.text().ends_with("an update is running; try again later."), "{}", ui.text());
    }
    drop(held);
    assert!(lab.calls().is_empty());
    assert!(lab.install().join("membaton.exe").is_file());
}

#[test]
fn setup_keeps_a_same_or_newer_installed_exe() {
    let lab = Lab::new();
    std::fs::write(lab.install().join("membaton.exe"), fake_exe("9.0.0", "ok")).unwrap();
    let mut ui = Script::default();
    setup::setup(&lab.ctx(), &mut ui);
    assert!(ui.has(&format!("Kept the installed MemBaton 9.0.0 in {} (this file is {})", lab.install().join("membaton.exe").display(), daemon::VERSION)), "{}", ui.text());
    assert_eq!(std::fs::read(lab.install().join("membaton.exe")).unwrap(), fake_exe("9.0.0", "ok"));
}

#[test]
fn setup_installs_the_exe_when_none_is_installed_and_its_daemon_runs() {
    let lab = Lab::bare();
    let g = Guard::new(lab.h.path());
    g.mark();
    let no_hosts = TempDir::new("no-hosts");
    let mut c = lab.ctx();
    c.path_var = Some(no_hosts.path().as_os_str().to_owned());
    let mut ui = Script::default();
    assert!(setup::setup(&c, &mut ui), "{}", ui.text());
    let live = lab.install().join("membaton.exe");
    assert!(ui.has(&format!("Installed MemBaton {} in {}; its daemon runs.", daemon::VERSION, live.display())), "{}", ui.text());
    assert_eq!(std::fs::read(&live).unwrap(), std::fs::read(EXE).unwrap());
    let LockState::Running { pid, port } = lab.h.lock() else { panic!("{:?}", lab.h.lock()) };
    assert_eq!(port, lab.h.port);
    let image = membaton::proc::image_path(i64::from(pid)).unwrap();
    assert!(upgrade::same_file(Path::new(&image), &live), "the daemon runs the installed exe: {image}");
    assert!(ui.has("Claude Code was not found on PATH; skipped.") && ui.has("Codex was not found on PATH; skipped."));
    assert_eq!(std::fs::read(lab.bin().join(format!("mcp-headers-codex-{}.exe", lab.h.port))).unwrap(), std::fs::read(EXE).unwrap());
}

#[test]
fn a_first_setup_without_a_token_file_installs_the_exe_and_its_daemon_runs() {
    let lab = Lab::bare();
    std::fs::remove_file(lab.h.path().join("token")).unwrap();
    let g = Guard::new(lab.h.path());
    g.mark();
    let no_hosts = TempDir::new("no-hosts-nt");
    let mut c = lab.ctx();
    c.path_var = Some(no_hosts.path().as_os_str().to_owned());
    let mut ui = Script::default();
    assert!(setup::setup(&c, &mut ui), "{}", ui.text());
    let live = lab.install().join("membaton.exe");
    assert!(ui.has(&format!("Installed MemBaton {} in {}; its daemon runs.", daemon::VERSION, live.display())), "{}", ui.text());
    assert!(matches!(lab.h.lock(), LockState::Running { .. }), "{:?}", lab.h.lock());
}

#[test]
fn setup_takes_the_port_and_token_before_the_exe_and_a_step_1_stop_installs_nothing() {
    // the order: the port line comes before the install line
    let lab = Lab::bare();
    std::fs::remove_file(lab.h.path().join("token")).unwrap();
    let g = Guard::new(lab.h.path());
    g.mark();
    let no_hosts = TempDir::new("no-hosts-order");
    let mut c = lab.ctx();
    c.path_var = Some(no_hosts.path().as_os_str().to_owned());
    let mut ui = Script::default();
    assert!(setup::setup(&c, &mut ui), "{}", ui.text());
    let text = ui.text();
    let (port_at, install_at) = (text.find(&format!("Port {}.", lab.h.port)).expect("port line"), text.find("Installed MemBaton").expect("install line"));
    assert!(port_at < install_at, "{text}");
    let LockState::Running { port, .. } = lab.h.lock() else { panic!("{:?}", lab.h.lock()) };
    assert_eq!(port, lab.h.port, "the handoff's daemon runs on the stored port");
    drop(g);
    // a step-1 stop (a daemon on another port) leaves no exe installed
    let lab = Lab::bare();
    let lock = daemon::acquire(lab.h.path()).unwrap().unwrap();
    lock.publish(std::process::id(), free_port()).unwrap();
    let mut ui = Script::default();
    assert!(!setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(!lab.install().join("membaton.exe").exists(), "{}", ui.text());
    drop(lock);
}

#[test]
fn setup_writes_the_record_only_when_steps_1_and_2_succeed() {
    // every consent refused: written all the same
    let lab = Lab::new();
    let mut ui = Script::answering(&[Some(false), Some(false)]);
    assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(setup::record_path(&lab.h.home()).is_file(), "{}", ui.text());
    // a step-1 stop: a daemon on another port
    let lab = Lab::new();
    let lock = daemon::acquire(lab.h.path()).unwrap().unwrap();
    lock.publish(std::process::id(), free_port()).unwrap();
    let mut ui = Script::default();
    assert!(!setup::setup(&lab.ctx(), &mut ui));
    assert!(!setup::record_path(&lab.h.home()).exists(), "{}", ui.text());
    drop(lock);
    // a step-2 failure: the helper copy cannot be replaced
    let lab = Lab::new();
    std::fs::create_dir_all(lab.bin()).unwrap();
    let copy = lab.bin().join(format!("mcp-headers-codex-{}.exe", lab.h.port));
    std::fs::write(&copy, b"in use").unwrap();
    let busy = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(1).open(&copy).unwrap()
    };
    let mut ui = Script::default();
    assert!(!setup::setup(&lab.ctx(), &mut ui));
    drop(busy);
    assert!(ui.has("the old copy is kept"), "{}", ui.text());
    assert!(!setup::record_path(&lab.h.home()).exists(), "{}", ui.text());
}

#[test]
fn session_start_says_setup_is_not_finished_only_for_the_installed_exe_without_the_record() {
    let lab = Lab::bare();
    let g = Guard::new(lab.h.path());
    g.mark();
    std::fs::create_dir_all(lab.install()).unwrap();
    let installed = lab.install().join("membaton.exe");
    std::fs::copy(EXE, &installed).unwrap();
    let work = TempDir::new("work");
    let input = json!({"session_id": "s-setup", "cwd": work.path()}).to_string();
    let message = |exe: &Path| {
        let mut c = command(exe, lab.h.path());
        c.args(["hook", "claude", "session-start"]).env_remove("CLAUDE_PLUGIN_ROOT");
        let o = run(c, input.as_bytes(), Duration::from_secs(30));
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        serde_json::from_str::<serde_json::Value>(&o.stdout).ok().and_then(|v| v["systemMessage"].as_str().map(String::from)).unwrap_or_default()
    };
    assert!(message(&installed).contains(setup::NOT_FINISHED), "{}", lab.h.log());
    assert!(!message(Path::new(EXE)).contains(setup::NOT_FINISHED), "not the installed exe");
    std::fs::create_dir_all(lab.h.path().join("state")).unwrap();
    std::fs::write(setup::record_path(&lab.h.home()), r#"{"version":"0.1.0","at_ms":1}"#).unwrap();
    assert!(!message(&installed).contains(setup::NOT_FINISHED), "with the record");
}

#[test]
fn an_absent_registry_value_reads_as_none_not_as_an_error() {
    assert_eq!(setup::reg_read("Environment", "MEMBATON_SURELY_ABSENT_VALUE"), Ok(None));
    assert_eq!(setup::reg_read(r"Software\MemBaton-surely-absent-key", "x"), Ok(None));
}

#[test]
fn setup_does_not_change_the_port_while_a_daemon_runs_on_another() {
    let lab = Lab::new();
    let lock = daemon::acquire(lab.h.path()).unwrap().unwrap();
    let other = free_port();
    lock.publish(std::process::id(), other).unwrap();
    let mut ui = Script::default();
    assert!(!setup::setup(&lab.ctx(), &mut ui));
    assert!(ui.has(&format!("The daemon runs on port {other}, not {}; run `membaton daemon stop` first", lab.h.port)), "{}", ui.text());
    assert!(lab.calls().is_empty(), "setup stopped before the hosts");
    drop(lock);
}

#[test]
fn the_helper_copy_replaces_old_copies_and_keeps_one_in_use() {
    let lab = Lab::new();
    std::fs::create_dir_all(lab.bin()).unwrap();
    let old = lab.bin().join("mcp-headers-codex-1234.exe");
    let other = lab.bin().join("mcp-headers-codex-x.exe");
    std::fs::write(&old, b"old").unwrap();
    std::fs::write(&other, b"other").unwrap();
    let mut ui = Script::default();
    assert!(setup::helper_step(&lab.ctx(), &mut ui, lab.h.port), "{}", ui.text());
    assert!(!old.exists() && other.exists());
    let copy = lab.bin().join(format!("mcp-headers-codex-{}.exe", lab.h.port));
    std::fs::write(&copy, b"in use").unwrap();
    let busy = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(1).open(&copy).unwrap()
    };
    let mut ui = Script::default();
    assert!(!setup::helper_step(&lab.ctx(), &mut ui, lab.h.port));
    drop(busy);
    assert!(ui.has("the old copy is kept"), "{}", ui.text());
    assert_eq!(std::fs::read(&copy).unwrap(), b"in use");
    let left: Vec<_> = std::fs::read_dir(lab.bin()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".tmp")).collect();
    assert!(left.is_empty(), "{left:?}");
    let icacls = std::process::Command::new("icacls").arg(lab.bin()).output().unwrap();
    assert!(!String::from_utf8_lossy(&icacls.stdout).contains("(I)"), "bin has a protected ACL: {}", String::from_utf8_lossy(&icacls.stdout));
}

// ---- update ----

#[test]
fn update_runs_each_host_s_commands_after_consent_and_resets_the_guard() {
    let lab = Lab::new();
    lab.installed_both();
    let g = upgrade::Guard { target: Some("9.0.0".into()), attempts: vec![1, 2, 3], ..upgrade::Guard::default() };
    upgrade::write_guard(&lab.h.home(), &g).unwrap();
    let mut ui = Script::answering(&[Some(true), Some(true)]);
    assert!(setup::update(&lab.ctx(), &mut ui), "{}", ui.text());
    assert_eq!(
        lab.calls(),
        [
            "claude plugin marketplace list --json",
            "claude plugin marketplace update wm",
            "claude plugin update membaton@wm",
            "codex plugin marketplace list --json",
            "codex plugin marketplace upgrade wm",
        ]
    );
    assert_eq!(upgrade::read_guard(&lab.h.home()), upgrade::Guard::default());
    assert!(ui.has("MemBaton itself updates at the next session start."));
    let lab = Lab::new();
    lab.installed_both();
    let mut ui = Script::default();
    assert!(setup::update(&lab.ctx(), &mut ui));
    assert!(ui.has("Claude Code: skipped. To update it: `claude plugin marketplace update wm`, then `claude plugin update membaton@wm`"), "{}", ui.text());
    assert!(lab.calls().iter().all(|c| c.contains("list --json")), "nothing run without consent: {:?}", lab.calls());
}

// ---- uninstall ----

#[test]
fn uninstall_renames_the_exe_before_the_stop_deletes_named_files_and_keeps_the_home() {
    let lab = Lab::new();
    lab.installed_both();
    let g = Guard::new(lab.h.path());
    g.mark();
    for n in ["membaton.old-1.exe", "membaton.2.download", "keep.txt"] {
        std::fs::write(lab.install().join(n), b"x").unwrap();
    }
    std::fs::create_dir_all(lab.bin()).unwrap();
    std::fs::write(lab.bin().join("mcp-headers-codex-43851.exe"), b"x").unwrap();
    std::fs::write(lab.bin().join("notes.txt"), b"x").unwrap();
    for n in ["setup-window-1", "setup-window-2"] {
        std::fs::write(lab.install().join(n), b"1").unwrap();
    }
    std::fs::create_dir_all(lab.h.path().join("state")).unwrap();
    std::fs::write(setup::record_path(&lab.h.home()), b"{}").unwrap();
    // a daemon running the installed exe
    membaton::ensure::spawn_child(&lab.install().join("membaton.exe"), &membaton::ensure::daemon_args(&lab.h.home()), &membaton::ensure::daemon_env().unwrap(), false).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !matches!(lab.h.lock(), LockState::Running { .. }) {
        assert!(Instant::now() < until, "the daemon did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut ui = Script::answering(&[Some(true), Some(true)]);
    assert!(setup::uninstall(&lab.ctx(), &mut ui), "{}", ui.text());
    let renamed = ui.lines.iter().position(|l| l.starts_with("Renamed ")).expect("renamed");
    let stopped = ui.lines.iter().position(|l| l == "Stopped the daemon.").expect("stopped");
    assert!(renamed < stopped, "{}", ui.text());
    assert_eq!(lab.h.lock(), LockState::Free);
    let names = |d: &Path| std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert_eq!(names(&lab.install()), ["keep.txt"], "never recursive: other files stay");
    assert_eq!(names(&lab.bin()), ["notes.txt"]);
    assert!(lab.h.path().join("token").is_file(), "~/.membaton is kept");
    assert!(!setup::record_path(&lab.h.home()).exists() && ui.has("Deleted the setup record."), "{}", ui.text());
    assert!(lab.calls().contains(&"claude plugin uninstall membaton@wm".to_string()) && lab.calls().contains(&"codex plugin remove membaton@wm".to_string()), "{:?}", lab.calls());
    for s in ["Test home: would delete HKCU Run MemBaton", "Test home: would remove", "Test home: would delete the user variable MEMBATON_PORT", "[mcp_servers.membaton]", "plugin marketplace remove wm", "installs MemBaton again", "rmdir /s /q"] {
        assert!(ui.has(s), "{s}: {}", ui.text());
    }
    // an empty install folder goes
    std::fs::remove_file(lab.install().join("keep.txt")).unwrap();
    std::fs::write(lab.install().join("membaton.exe"), b"x").unwrap();
    let mut ui = Script::default();
    assert!(setup::uninstall(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(!lab.install().exists());
}

#[test]
fn the_running_exe_is_deleted_by_cmd_after_its_process_ends() {
    let t = TempDir::new("del");
    let f = t.path().join("membaton.old-1.exe");
    std::fs::write(&f, b"x").unwrap();
    let mut child = std::process::Command::new("ping").args(["-n", "3", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
    setup::delete_after_exit(child.id(), &f).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(f.exists(), "kept while the process runs");
    child.wait().unwrap();
    let until = Instant::now() + Duration::from_secs(15);
    while f.exists() {
        assert!(Instant::now() < until, "not deleted");
        std::thread::sleep(Duration::from_millis(100));
    }
    for odd in ["50%", "a!b"] {
        let e = setup::delete_after_exit(1, &t.path().join(odd).join("membaton.exe")).unwrap_err();
        assert!(e.starts_with("delete ") && e.contains(odd), "{e}");
    }
}

// ---- autostart ----

#[test]
fn autostart_run_value_and_refusals() {
    assert_eq!(setup::run_value(Path::new(r"C:\Users\a b\AppData\Local\membaton\bin\membaton.exe")), r#""C:\Users\a b\AppData\Local\membaton\bin\membaton.exe" ensure"#);
    let lab = Lab::new();
    assert_eq!(setup::autostart(&lab.ctx(), true).unwrap_err(), "autostart is refused with a test home");
    let mut c = lab.ctx();
    c.home.test = false;
    c.elevated = true;
    assert_eq!(setup::autostart(&c, false).unwrap_err(), "autostart refused: run it from a terminal without administrator rights");
}

// ---- the port, the variables and the helper line ----

#[test]
fn the_effective_port_is_daemon_port_else_43851() {
    let t = TempDir::new("port");
    let s = membaton::settings::load(t.path(), &|_| None).settings;
    assert_eq!(daemon::effective_port(&daemon::Home { dir: t.path().into(), test: false }, &s), Ok(43851));
    assert!(daemon::effective_port(&daemon::Home { dir: t.path().into(), test: true }, &s).is_err(), "a test home needs daemon.port");
    let h = TestHome::new(true);
    assert_eq!(daemon::effective_port(&h.home(), &membaton::settings::load_from_env(h.path()).settings), Ok(h.port));
}

#[test]
fn port_env_takes_membaton_port_else_43851() {
    use membaton::helper::{env_port, port_matches};
    let eff = Ok(43851);
    assert_eq!(env_port("env", None), "43851");
    assert!(port_matches(&env_port("env", None), &eff).is_ok(), "unset");
    assert!(port_matches(&env_port("env", Some(String::new())), &eff).is_err(), "empty: Bearer invalid");
    assert!(port_matches(&env_port("env", Some("43851".into())), &eff).is_ok(), "equal");
    assert!(port_matches(&env_port("env", Some("43852".into())), &eff).is_err(), "different");
    assert!(port_matches(&env_port("env", Some("43a51".into())), &eff).is_err(), "not digits");
    assert_eq!(env_port("43852", Some("1".into())), "43852", "--port <n> ignores the variable");
}

#[test]
fn membaton_port_is_set_for_another_port_deleted_when_it_differs_and_never_empty() {
    assert_eq!(setup::port_var_change(43851, None), VarChange::Keep);
    assert_eq!(setup::port_var_change(43851, Some("43851")), VarChange::Keep);
    assert_eq!(setup::port_var_change(43851, Some("43900")), VarChange::Delete);
    assert_eq!(setup::port_var_change(43851, Some("")), VarChange::Delete);
    assert_eq!(setup::port_var_change(43900, None), VarChange::Set("43900".into()));
    assert_eq!(setup::port_var_change(43900, Some("43851")), VarChange::Set("43900".into()));
    assert_eq!(setup::port_var_change(43900, Some("43900")), VarChange::Keep);
    for p in [port::DEFAULT, 43900, 1] {
        for cur in [None, Some(""), Some("x")] {
            assert_ne!(setup::port_var_change(p, cur), VarChange::Set(String::new()));
        }
    }
}

#[test]
fn the_path_entry_is_added_once_with_the_value_type_kept_and_only_it_removed() {
    let dir = r"C:\Users\a\AppData\Local\membaton\bin";
    let expand = |s: &str| s.replace("%LOCALAPPDATA%", r"C:\Users\a\AppData\Local");
    let add = |cur: Option<(&str, RegKind)>| setup::path_with(cur, setup::PATH_ENTRY, dir, &expand);
    assert_eq!(add(None), Some((setup::PATH_ENTRY.to_string(), RegKind::ExpandSz)), "created as REG_EXPAND_SZ");
    assert_eq!(add(Some((r"C:\x;", RegKind::ExpandSz))), Some((format!(r"C:\x;{}", setup::PATH_ENTRY), RegKind::ExpandSz)));
    assert_eq!(add(Some((r"C:\x", RegKind::Sz))), Some((format!(r"C:\x;{dir}"), RegKind::Sz)), "expanded in REG_SZ");
    assert_eq!(add(Some((r"C:\x;%LOCALAPPDATA%\MemBaton\bin\", RegKind::ExpandSz))), None, "no duplicate (case, expansion, trailing slash)");
    assert_eq!(add(Some((&format!(r"C:\x;{}", dir.to_uppercase()), RegKind::Sz))), None);
    let cur = format!(r"C:\x;%LOCALAPPDATA%\membaton\bin;C:\y;{dir}\");
    assert_eq!(setup::path_without(&cur, dir, &expand).as_deref(), Some(r"C:\x;C:\y"));
    assert_eq!(setup::path_without(r"C:\x;C:\membaton-other", dir, &expand), None, "only setup's entry");
    assert_eq!(setup::expand("%NO_SUCH_VAR_HERE%\\a"), "%NO_SUCH_VAR_HERE%\\a");
}

#[test]
fn the_marketplace_and_plugin_lists_are_read() {
    use membaton::setup::{codex_config_marketplace, find_marketplace, plugin_listed};
    assert_eq!(find_marketplace(&json!([{"name": "a", "repo": "x/y"}, {"name": "wm", "source": {"repo": "WOTJR1649/marketplace"}}])).as_deref(), Some("wm"));
    assert_eq!(find_marketplace(&json!({"wm": {"source": {"source": "github", "repo": "wotjr1649/marketplace"}}})).as_deref(), Some("wm"));
    assert_eq!(find_marketplace(&json!({"marketplaces": [{"name": "wm", "root": "C:\\x"}]})), None);
    assert_eq!(codex_config_marketplace("[marketplaces.other]\nsource = \"a/b\"\n[marketplaces.wm]\nsource = \"wotjr1649/marketplace\"\n").as_deref(), Some("wm"));
    assert_eq!(codex_config_marketplace("[mcp_servers.x]\nurl = \"wotjr1649/marketplace\"\n"), None);
    assert!(plugin_listed(&json!([{"id": "membaton@wm"}])));
    assert!(!plugin_listed(&json!({"installed": [], "available": [{"name": "membaton"}]})), "available is not installed");
    assert!(plugin_listed(&json!({"installed": [{"name": "membaton"}]})));
}

#[test]
fn the_headers_helper_line_prints_bearer_invalid_without_a_runnable_exe() {
    let mcp: serde_json::Value = serde_json::from_slice(&std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin/claude/.mcp.json")).unwrap()).unwrap();
    let line = mcp["mcpServers"]["membaton"]["headersHelper"].as_str().expect("headersHelper").to_string();
    let local = TempDir::new("local app data");
    let run = || {
        use std::os::windows::process::CommandExt;
        let o = std::process::Command::new("cmd.exe").raw_arg(format!("/d /s /c \"{line}\"")).env("LOCALAPPDATA", local.path()).output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    assert_eq!(run(), r#"{"Authorization": "Bearer invalid"}"#, "exe missing");
    let bin = local.path().join("membaton").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("membaton.exe"), b"not a program").unwrap();
    assert_eq!(run(), r#"{"Authorization": "Bearer invalid"}"#, "exe cannot run");
}
