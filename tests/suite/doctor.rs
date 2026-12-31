//! `membaton doctor` (0003 spec section 9, plan D5) in test homes: each item's ok and error output, no daemon,
//! 0.1.x's leftovers (`MEMBATON_PORT`, helper copies, the Codex table, a plugin without the relay), no secret value
//! in the output, exit codes.
#![cfg(debug_assertions)]
use crate::common;

use common::TempDir;
use common::m2c::*;
use membaton::daemon;
use membaton::doctor::{self, Report};
use membaton::setup::{self, Ctx};
use membaton::upgrade::{self, Limits};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn example(name: &str) -> PathBuf {
    Path::new(EXE).with_file_name("examples").join(format!("{name}.exe"))
}

fn fake_exe(version: &str) -> Vec<u8> {
    let mut b = std::fs::read(example("fake_daemon")).expect("examples/fake_daemon.exe: cargo test builds the examples");
    b.extend(format!("\n#FAKECFG{}", json!({"version": version, "mode": "ok"})).as_bytes());
    b
}

fn local_app_data() -> String {
    use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;
    daemon::known_folder(&FOLDERID_LocalAppData, "LocalAppData").unwrap().to_string_lossy().into_owned()
}

fn release_json(version: &str) -> String {
    json!({"version": version, "api": daemon::API, "url": format!("https://github.com/wotjr1649/membaton/releases/download/v{version}/membaton.exe"), "sha256": "0".repeat(64)}).to_string()
}

/// A home that passes: the exe installed, a user-only token, fake hosts with the relay plugin in their caches.
struct Lab {
    h: TestHome,
    hosts: TempDir,
    codex_home: TempDir,
    claude_dir: TempDir,
    env: HashMap<&'static str, String>,
}

impl Lab {
    fn good() -> Lab {
        let h = TestHome::new(false);
        membaton::ensure::ensure_token(h.path()).unwrap();
        let mut lab = Lab { h, hosts: TempDir::new("hosts"), codex_home: TempDir::new("codex-home"), claude_dir: TempDir::new("claude-dir"), env: HashMap::new() };
        std::fs::create_dir_all(lab.install()).unwrap();
        std::fs::write(lab.install().join("membaton.exe"), fake_exe(daemon::VERSION)).unwrap();
        for h in ["claude", "codex"] {
            std::fs::copy(example("fake_host"), lab.hosts.path().join(format!("{h}.exe"))).unwrap();
        }
        std::fs::write(lab.codex_home.path().join("config.toml"), "model = \"x\"\n[mcp_servers.other]\ncommand = \"x\"\n").unwrap();
        for cache in [lab.codex_home.path().join("plugins/cache"), lab.claude_dir.path().join("plugins/cache")] {
            let v = cache.join("wm").join("membaton").join(daemon::VERSION);
            std::fs::create_dir_all(&v).unwrap();
            std::fs::write(v.join("release.json"), release_json(daemon::VERSION)).unwrap();
            std::fs::write(v.join(".mcp.json"), RELAY_ENTRY).unwrap();
        }
        std::fs::create_dir_all(lab.h.path().join("state")).unwrap();
        std::fs::write(setup::record_path(&lab.h.home()), r#"{"version":"0.1.0","at_ms":1}"#).unwrap();
        lab.env.insert("LOCALAPPDATA", local_app_data());
        lab.env.insert("CLAUDE_CONFIG_DIR", lab.claude_dir.path().to_string_lossy().into_owned());
        lab
    }

    fn install(&self) -> PathBuf {
        self.h.path().join("install")
    }

    fn ctx(&self) -> Ctx {
        let s = Duration::from_secs;
        Ctx {
            home: self.h.home(),
            exe: PathBuf::from(EXE),
            path_var: Some(self.hosts.path().as_os_str().to_owned()),
            other_account: None,
            codex_home: self.codex_home.path().to_path_buf(),
            limits: Limits { migrate: s(5), stop: s(5), start: s(5), health: s(5), retry: s(1), bind_retry: s(1), breakaway: false },
            yes: false,
            no_path: false,
            no_autostart: false,
            purge: false,
            download: None,
            catalog: None,
            command_timeout: Duration::from_secs(60),
        }
    }

    fn run(&self) -> Report {
        doctor::doctor(&self.ctx(), &|k| self.env.get(k).cloned())
    }
}

const RELAY_ENTRY: &str = r#"{"mcpServers": {"membaton": {"command": "cmd.exe", "args": ["/d", "/v:on", "/c", "cd /d !LOCALAPPDATA!\\membaton\\bin && .\\membaton.exe mcp-relay --host codex"]}}}"#;

fn has(r: &Report, prefix: &str, needle: &str) -> bool {
    r.lines.iter().any(|l| l.starts_with(prefix) && l.contains(needle))
}

#[test]
fn a_good_home_has_no_error_and_needs_no_daemon() {
    let lab = Lab::good();
    drop(membaton::db::open(&lab.h.path().join("membaton.db")).unwrap());
    let r = lab.run();
    assert_eq!(r.errors, 0, "{}", r.text());
    for (item, needle) in [
        ("[ok] exe:", "membaton "),
        ("[ok] setup:", "the setup record exists"),
        ("[ok] leftovers:", "none"),
        ("[ok] LOCALAPPDATA:", "equals"),
        ("[ok] update:", "none tried"),
        ("[ok] daemon starts:", "0 in the last 10 minutes"),
        ("[ok] token:", "readable by you only"),
        ("[ok] daemon:", "not running"),
        ("[ok] port:", "is free"),
        ("[ok] Claude Code:", "plugin "),
        ("[ok] Codex plugin:", "plugin "),
        ("[ok] database:", "integrity ok, schema 21"),
        ("[ok] last prune:", "not yet"),
        ("[ok] backups:", "no migration backups; the daemon's hourly tick keeps only the newest backup and deletes it once its name time and its file time are both more than 7d old"),
        ("[ok] Codex hooks:", "if Codex asks, approve MemBaton's hooks in /hooks; until then MCP calls fail with session_not_registered"),
        ("[warn] summarizer:", "no backend is listed"),
        ("[ok] delivery:", "0 served, 0 delivered, 0 missed, 0 lost, 0 unverifiable (0 with a missing file), 0 unchecked, 0 abandoned"),
    ] {
        assert!(has(&r, item, needle), "{item} {needle}\n{}", r.text());
    }
    assert!(!r.text().contains("MEMBATON_PORT") && !r.text().contains("Codex config") && !r.text().contains("system proxy"), "{}", r.text());
    assert_eq!(daemon::read_lock(lab.h.path()).unwrap(), daemon::LockState::Free, "doctor starts no daemon");
}

/// 0010 section 10: a running daemon that reports `"elevated": true` (here through `test-elevated`) is a warning.
#[test]
fn a_daemon_running_as_administrator_is_a_warning() {
    let lab = Lab::good();
    let g = Guard::new(lab.h.path());
    g.mark();
    membaton::ensure::spawn_child(Path::new(EXE), &membaton::ensure::daemon_args(&lab.h.home()), &membaton::ensure::daemon_env().unwrap(), false).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !matches!(lab.h.lock(), daemon::LockState::Running { .. }) {
        assert!(std::time::Instant::now() < until, "the daemon did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let r = lab.run();
    assert!(has(&r, "[ok] daemon:", "pid ") && !has(&r, "[warn] daemon:", ""), "{}", r.text());
    std::fs::write(lab.h.path().join("test-elevated"), "").unwrap();
    let r = lab.run();
    assert!(has(&r, "[ok] daemon:", "pid "), "{}", r.text());
    assert!(has(&r, "[warn] daemon:", "runs as administrator. Run `") && has(&r, "[warn] daemon:", " daemon stop`; the next hook starts it unelevated (hook.log names a cause if that fails)"), "{}", r.text());
    assert_eq!(r.errors, 0, "{}", r.text());
}

#[test]
fn each_item_reports_its_error() {
    let _zone = common::utc_labels();
    let mut lab = Lab::good();
    // a cut-off update: no exe, an old one beside it
    std::fs::rename(lab.install().join("membaton.exe"), lab.install().join("membaton.old-5.exe")).unwrap();
    std::fs::write(lab.install().join("membaton.7.download"), b"x").unwrap();
    // the terminal's variables
    lab.env.insert("MEMBATON_PORT", lab.h.port.to_string());
    lab.env.insert("LOCALAPPDATA", r"C:\elsewhere".into());
    // a start storm and a failed update
    let now = membaton::auth::now_ms();
    std::fs::create_dir_all(lab.h.path().join("state")).unwrap();
    std::fs::write(lab.h.path().join("state/starts"), (0..5).map(|i| format!("{}\n", now - i)).collect::<String>()).unwrap();
    let g = upgrade::Guard { target: Some("9.0.0".into()), attempts: vec![now], outcome: Some("failed".into()), cause: Some("the download failed".into()), backup: None };
    upgrade::write_guard(&lab.h.home(), &g).unwrap();
    // 0.1.x's leftovers: a helper copy, the Codex table, Claude's plugin copy with the HTTP entry
    std::fs::create_dir_all(lab.h.path().join("bin")).unwrap();
    std::fs::write(lab.h.path().join("bin").join("mcp-headers-codex-43851.exe"), b"x").unwrap();
    std::fs::write(lab.codex_home.path().join("config.toml"), "[features]\nx = 1\n\n[mcp_servers.membaton]\nurl = \"http://127.0.0.1:1/mcp\"\n").unwrap();
    let claude_copy = lab.claude_dir.path().join("plugins/cache/wm/membaton").join(daemon::VERSION).join(".mcp.json");
    std::fs::write(&claude_copy, r#"{"mcpServers": {"membaton": {"type": "http", "url": "http://127.0.0.1:43851/mcp"}}}"#).unwrap();
    // settings with a wrong value, and a stopped backend in the database
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "summarizer": {"backends": ["codex"], "stuck_retry_minutes": -1}}).to_string()).unwrap();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    conn.execute("INSERT INTO meta(k, v) VALUES ('summary_stop_cause_codex', 'the login link is gone')", []).unwrap();
    conn.execute("INSERT INTO meta(k, v) VALUES ('last_prune_ms', '1800000000000')", []).unwrap();
    drop(conn);
    // the port held by another program
    let taken = membaton::port::bind_exclusive(lab.h.port).unwrap();
    let r = lab.run();
    for (item, needle) in [
        ("[error] exe:", "an update was cut off"),
        ("[warn] leftovers:", "membaton.old-5.exe"),
        ("[warn] leftovers:", "(the daemon's hourly sweep removes an old exe once no session uses it, 0.1.x helper copies, and a download once it is an hour old; "),
        ("[ok] last prune:", &format!("{} UTC", membaton::summarizer::utc(1_800_000_000_000))),
        ("[error] LOCALAPPDATA:", "differs from the Known Folder"),
        ("[warn] update:", "9.0.0 failed: the download failed"),
        ("[error] daemon starts:", "it was started 5 times in 10 minutes, updates included; no automatic start until the oldest is 10 minutes old"),
        ("[error] port:", "is in use by another program; run `& \""),
        ("[warn] MEMBATON_PORT (this terminal):", "MemBaton no longer reads it"),
        ("[warn] leftovers:", "mcp-headers-codex-43851.exe"),
        ("[error] Codex config:", "Delete the [mcp_servers.membaton] table from"),        ("[warn] Claude Code:", "has no MCP relay entry; run `"),
        ("[error] settings:", "prune stops until it is fixed and the daemon restarted ("),
        ("[error] summarizer:", "codex is stopped: the login link is gone"),
    ] {
        assert!(has(&r, item, needle), "{item} {needle}\n{}", r.text());
    }
    drop(taken);
    // a daemon.lock whose holder does not answer
    let other = free_port();
    let lock = daemon::acquire(lab.h.path()).unwrap().unwrap();
    lock.publish(4242, other).unwrap();
    let r = lab.run();
    assert!(has(&r, "[error] daemon:", "pid 4242 holds daemon.lock but does not answer") && has(&r, "[error] daemon:", "taskkill /PID 4242"), "{}", r.text());
    assert!(has(&r, "[error] port:", &format!("the daemon runs on {other}")), "{}", r.text());
    drop(lock);
}

#[test]
fn an_exe_without_the_setup_record_is_reported() {
    let lab = Lab::good();
    std::fs::remove_file(setup::record_path(&lab.h.home())).unwrap();
    let r = lab.run();
    // Path may lack the folder: the full path in PowerShell form (spec 5)
    let full = format!("setup is not finished; run `& \"{}\" setup`", lab.install().join("membaton.exe").display());
    assert!(has(&r, "[warn] setup:", &full), "{}", r.text());
    std::fs::remove_file(lab.install().join("membaton.exe")).unwrap();
    assert!(!lab.run().lines.iter().any(|l| l.contains("] setup:")), "no exe: only the exe item");
}

#[test]
fn an_invalid_or_shared_token_and_a_broken_database_are_errors() {
    let lab = Lab::good();
    let token = lab.h.path().join("token");
    // a token readable by others: written without the user-only ACL
    std::fs::remove_file(&token).unwrap();
    std::fs::write(&token, TOKEN).unwrap();
    std::fs::write(lab.h.path().join("membaton.db"), b"not a database").unwrap();
    let r = lab.run();
    assert!(has(&r, "[error] token:", "can be read by other accounts"), "{}", r.text());
    assert!(r.lines.iter().any(|l| l.starts_with("[error] database:")), "{}", r.text());
    std::fs::write(&token, "short").unwrap();
    assert!(has(&lab.run(), "[error] token:", "invalid"));
}

#[test]
fn no_secret_value_reaches_the_output() {
    let lab = Lab::good();
    let token = std::fs::read_to_string(lab.h.path().join("token")).unwrap();
    std::fs::write(lab.h.path().join(".env"), "ANTHROPIC_API_KEY=sk-ant-doctor-marker-1111\nCLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat-doctor-marker-2222\nOTHER_NAME=doctor-marker-3333\n").unwrap();
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "summarizer": {"backends": ["anthropic", "codex"], "cross_vendor": true}}).to_string()).unwrap();
    let r = lab.run();
    let text = r.text();
    assert!(!text.contains(token.trim()), "the token");
    assert!(!text.contains("doctor-marker"), "a .env value:\n{text}");
    assert!(has(&r, "[ok] .env:", "ANTHROPIC_API_KEY, CLAUDE_CODE_OAUTH_TOKEN"), "{text}");
    assert!(has(&r, "[warn] .env:", "ignored names: OTHER_NAME"), "{text}");
    assert!(has(&r, "[warn] .env:", "can be read by other accounts"), "a .env made by the user is a warning: {text}");
    assert!(has(&r, "[ok] summarizer:", "anthropic (claude-haiku-5-5)"), "{text}");
    assert!(has(&r, "[ok] codex login link:", "auth.json"), "{text}");
}

#[test]
fn doctor_exits_1_on_an_error_and_0_otherwise() {
    let lab = Lab::good();
    let cmd = || {
        let mut c = membaton(lab.h.path());
        c.arg("doctor")
            .env("PATH", lab.hosts.path())
            .env("CODEX_HOME", lab.codex_home.path())
            .env("CLAUDE_CONFIG_DIR", lab.claude_dir.path())
            .env("LOCALAPPDATA", local_app_data())
            .env("MEMBATON_PORT", "43851");
        run_short(c)
    };
    let ok = cmd();
    assert_eq!(ok.code, Some(0), "a warning only: {}", ok.stdout);
    assert!(ok.stdout.contains("[warn] MEMBATON_PORT (this terminal):"), "{}", ok.stdout);
    std::fs::write(lab.codex_home.path().join("config.toml"), "[mcp_servers.membaton]\nurl = \"x\"\n").unwrap();
    let bad = cmd();
    assert_eq!(bad.code, Some(1), "{}", bad.stdout);
}

#[test]
fn plugin_versions_come_from_the_host_cache() {
    let t = TempDir::new("cache");
    for v in ["0.0.9", "0.2.0"] {
        let d = t.path().join("wm").join("membaton").join(v);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("release.json"), release_json(v)).unwrap();
    }
    std::fs::create_dir_all(t.path().join("wm").join("membaton").join("broken")).unwrap();
    let v: Vec<String> = doctor::cached_releases(t.path()).iter().map(|r| r.version.to_string()).collect();
    assert_eq!(v, ["0.0.9", "0.2.0"]);
}

#[test]
fn the_registry_values_are_judged_without_a_registry() {
    let dir = PathBuf::from(local_app_data()).join("membaton").join("bin");
    let live = dir.join("membaton.exe");
    let line = |f: &dyn Fn(&mut Report)| {
        let mut r = Report::default();
        f(&mut r);
        (r.errors, r.text())
    };
    // Path: the entry setup writes (REG_EXPAND_SZ, read unexpanded), a literal one with a trailing slash, none
    let (_, t) = line(&|r| doctor::path_item(Some(r"C:\Windows;%LOCALAPPDATA%\membaton\bin"), &dir, r));
    assert!(t.starts_with("[ok] Path:"), "{t}");
    let literal = format!(r"{}\;C:\x", dir.display()).to_uppercase();
    assert!(line(&|r| doctor::path_item(Some(&literal), &dir, r)).1.starts_with("[ok] Path:"));
    assert!(line(&|r| doctor::path_item(Some(r"C:\Windows"), &dir, r)).1.starts_with("[warn] Path:"));
    assert!(line(&|r| doctor::path_item(None, &dir, r)).1.starts_with("[warn] Path:"));
    // autostart: off, on, another value
    let off = line(&|r| doctor::autostart_item(None, &live, r)).1;
    assert!(off.starts_with("[ok] autostart: off: the daemon starts with the first session's hook") && !off.contains("without tools"), "{off}");
    let on = setup::run_value(&live);
    assert!(line(&|r| doctor::autostart_item(Some(&on), &live, r)).1.starts_with("[ok] autostart: on"));
    assert!(line(&|r| doctor::autostart_item(Some(r"C:\old\membaton.exe daemon run"), &live, r)).1.starts_with("[warn] autostart:"));
    // the MEMBATON_PORT user variable: nothing while absent, a warning while it exists (U56)
    let item = "MEMBATON_PORT (user variable)";
    assert_eq!(line(&|r| doctor::port_var_check(item, None, r)), (0, String::new()));
    for v in ["", "43852"] {
        let (errors, t) = line(&|r| doctor::port_var_check(item, Some(v), r));
        assert!(errors == 0 && t.starts_with("[warn] MEMBATON_PORT (user variable):"), "{t}");
    }
}

#[test]
fn the_codex_table_is_found_in_its_forms() {
    let t = TempDir::new("table");
    let found = |text: &str| {
        std::fs::write(t.path().join("config.toml"), text).unwrap();
        setup::codex_table(t.path()).is_some()
    };
    for yes in ["[mcp_servers.membaton]\nurl = \"x\"\n", "a = 1\n[ mcp_servers . \"membaton\" ] # 0.1.x\n", "[mcp_servers.membaton.env]\nX = \"1\"\n"] {
        assert!(found(yes), "{yes}");
    }
    for no in ["[mcp_servers.other]\n", "# [mcp_servers.membaton]\n", "[mcp_servers.membaton2]\n"] {
        assert!(!found(no), "{no}");
    }
    std::fs::remove_file(t.path().join("config.toml")).unwrap();
    assert!(setup::codex_table(t.path()).is_none(), "no file");
}

#[test]
fn the_last_failure_is_a_real_failure_and_a_starting_daemon_is_not_a_port_error() {
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    for (dt, b, o) in [(3, "codex", "failed"), (2, "codex", "test"), (1, "codex", "sample")] {
        conn.execute("INSERT INTO summary_log(at_ms, backend, outcome) VALUES (?1, ?2, ?3)", rusqlite::params![now - dt * 1000, b, o]).unwrap();
    }
    drop(conn);
    let lock = daemon::acquire(lab.h.path()).unwrap().unwrap();
    let _taken = membaton::port::bind_exclusive(lab.h.port).unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] summarizer:", "last failure: failed from codex"), "{}", r.text());
    assert!(!r.text().contains("last failure: test") && !r.text().contains("last failure: sample"), "{}", r.text());
    assert!(has(&r, "[warn] daemon:", "starting"), "{}", r.text());
    assert!(!r.lines.iter().any(|l| l.starts_with("[error] port:")), "the starting daemon may hold its port: {}", r.text());
    drop(lock);
}

#[test]
fn the_hook_log_is_bounded_and_doctor_reads_its_end() {
    let lab = Lab::good();
    let logs = lab.h.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("hook.log"), vec![b'x'; membaton::hooklog::MAX_BYTES as usize + 10]).unwrap();
    membaton::hooklog::append(lab.h.path(), "claude", "mcp-relay", "tools/call: the token file is missing");
    assert_eq!(std::fs::metadata(logs.join("hook.log.1")).unwrap().len(), membaton::hooklog::MAX_BYTES + 10);
    let r = lab.run();
    assert!(has(&r, "[warn] MCP relay:", "the last relay failure: tools/call: the token file is missing"), "{}", r.text());
}

// ---- hook.log rotation between processes (0016 P0 row 9) ----

/// A child process of the rotation tests: appends one line `writer <HOOKLOG_TAG>` to its test home's hook.log.
#[test]
#[ignore = "a child process of the hook.log rotation tests"]
fn hooklog_writer_child() {
    let Ok(tag) = std::env::var("HOOKLOG_TAG") else { return };
    let home = std::env::var_os(daemon::TEST_HOME_VAR).unwrap();
    membaton::hooklog::append(Path::new(&home), "test", "writer", &tag);
}

/// A writer process; killed and reaped on drop, so a failed test leaves none.
struct Writer(std::process::Child, PathBuf);

impl Writer {
    fn start(home: &Path, tag: &str) -> Writer {
        let name = common::libtest_name(module_path!(), "hooklog_writer_child");
        let c = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name.as_str(), "--ignored", "--test-threads=1"])
            .env(daemon::TEST_HOME_VAR, home)
            .env("HOOKLOG_TAG", tag)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        Writer(c, home.to_path_buf())
    }
    /// Waits until the writer holds at `stage` (`hooklog::test_hold`).
    fn at(&self, stage: &str) {
        let p = self.1.join(format!("test-hooklog-at-{stage}-{}", self.0.id()));
        let until = std::time::Instant::now() + Duration::from_secs(30);
        while !p.exists() {
            assert!(std::time::Instant::now() < until, "the writer never reached {stage}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn go(&self, stage: &str) {
        std::fs::write(self.1.join(format!("test-hooklog-go-{stage}-{}", self.0.id())), "").unwrap();
    }
    /// The writer ended with success within 30 s.
    fn done(&mut self) {
        let until = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(s) = self.0.try_wait().unwrap() {
                assert!(s.success(), "the writer failed: {s}");
                return;
            }
            assert!(std::time::Instant::now() < until, "the writer did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A test home whose hook.log is past the limit; (home, the full log's bytes).
fn full_log() -> (TempDir, Vec<u8>) {
    let d = TempDir::new("rotate");
    std::fs::create_dir_all(d.path().join("logs")).unwrap();
    let full = vec![b'x'; membaton::hooklog::MAX_BYTES as usize + 10];
    std::fs::write(d.path().join("logs").join("hook.log"), &full).unwrap();
    (d, full)
}

fn log_names(home: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(home.join("logs")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    v.sort();
    v
}

/// The writer tags of a log's lines, in order.
fn writers(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes).lines().filter_map(|l| l.split_once(" test writer ").map(|(_, t)| t.to_string())).collect()
}

/// Two writers that both read the size past the limit (a barrier) rotate it once: the second, released after the first
/// rotated and wrote, reads the size again under the lock and appends to the new log instead of renaming it over the full one.
#[test]
fn two_writers_that_both_saw_a_full_log_rotate_it_once() {
    let (d, full) = full_log();
    std::fs::write(d.path().join("test-hooklog-hold-full"), "").unwrap();
    let (mut a, mut b) = (Writer::start(d.path(), "A"), Writer::start(d.path(), "B"));
    a.at("full");
    b.at("full");
    a.go("full");
    a.done();
    b.go("full");
    b.done();
    let logs = d.path().join("logs");
    assert!(std::fs::read(logs.join("hook.log.1")).unwrap() == full, "hook.log.1 is the full log, not the new one renamed over it");
    assert_eq!(writers(&std::fs::read(logs.join("hook.log")).unwrap()), ["A", "B"]);
    assert_eq!(log_names(d.path()), ["hook.log", "hook.log.1", "hook.log.lock"], "no other file");
}

/// A writer that finds the rotation lock held does not wait: it appends to the full log and ends while the holder still
/// holds; the holder then reads the size again (still full) and rotates once.
#[test]
fn a_writer_that_finds_the_rotation_lock_busy_appends_without_waiting() {
    let (d, full) = full_log();
    std::fs::write(d.path().join("test-hooklog-hold-locked"), "").unwrap();
    let mut a = Writer::start(d.path(), "A");
    a.at("locked");
    let mut b = Writer::start(d.path(), "B");
    b.done();
    let logs = d.path().join("logs");
    let after_b = std::fs::read(logs.join("hook.log")).unwrap();
    assert!(after_b.starts_with(&full) && writers(&after_b) == ["B"], "B appended to the full log, no rotation");
    a.go("locked");
    a.done();
    assert!(std::fs::read(logs.join("hook.log.1")).unwrap() == after_b, "the full log with B's line rotated once");
    assert_eq!(writers(&std::fs::read(logs.join("hook.log")).unwrap()), ["A"]);
    assert_eq!(log_names(d.path()), ["hook.log", "hook.log.1", "hook.log.lock"], "no other file");
}

#[test]
fn delivery_lines_count_the_last_7_days_and_warn_on_loss_missing_files_old_misses_and_stale_rows() {
    let _zone = common::utc_labels();
    let lab = Lab::good();
    let c = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let (h, d) = (3_600_000, 86_400_000);
    for (n, host, state, served, due, path) in [
        ("a", "claude", "delivered", now - h, Some(now - h), None),
        ("b", "claude", "missed", now - 2 * d, Some(now - 2 * d), None),
        ("c", "codex", "lost", now - 3 * h, Some(now - 3 * h), None),
        ("d", "claude", "lost", now - 5 * h, Some(now - 5 * h), None),
        ("e", "codex", "unverifiable", now - h, Some(now - h), None),
        ("f", "codex", "unverifiable", now - h, Some(now - h), Some(r"C:\gone\t.jsonl")),
        ("g", "codex", "unchecked", now - 30 * h, None, None),
        ("h", "codex", "pending", now - 21 * 60_000, Some(now - 20 * 60_000), None),
        ("i", "codex", "delivered", now - 8 * d, Some(now - 8 * d), None),
        ("j", "codex", "abandoned", now - 2 * d, Some(now - 2 * d), None),
    ] {
        c.execute(
            "INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms, due_ms, transcript_path, state) VALUES (?1, 's', ?2, 'prompt', 1, ?3, ?4, ?5, ?6)",
            rusqlite::params![host, n, served, due, path, state],
        )
        .unwrap();
    }
    drop(c);
    let r = lab.run();
    for (item, needle) in [
        ("[ok] delivery:", "9 served, 1 delivered, 1 missed, 2 lost, 2 unverifiable (1 with a missing file), 1 unchecked, 1 abandoned"),
        ("[ok] delivery:", "A retry after partial output may repeat memory."),
        ("[warn] delivery:", &format!("2 injection(s) did not reach their session after being sent again; the newest: codex at {} UTC", membaton::summarizer::utc(now - 3 * h))),
        ("[warn] delivery:", "1 check(s) found the session's transcript file missing or unreadable"),
        ("[warn] delivery:", "a missed injection of an active session is older than 24 hours: it waits to be sent again"),
        ("[warn] delivery:", "1 injection(s) due over 10 minutes ago are still unchecked"),
    ] {
        assert!(has(&r, item, needle), "{item} {needle}\n{}", r.text());
    }
    assert!(!r.text().lines().any(|l| l.contains("[warn]") && l.contains("abandoned")), "no warning for abandoned rows");
    assert_eq!(r.errors, 0, "{}", r.text());
}

/// 0041 spec 7: the items of summaries over seven days, counts only.
#[test]
fn the_items_line_sums_the_counts_of_the_last_7_days() {
    let lab = Lab::good();
    let c = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let (now, d) = (membaton::auth::now_ms(), 86_400_000);
    for (at, counts) in [(now - d, Some((2, 1, 0, 3))), (now - 6 * d, Some((1, 0, 4, 0))), (now - 8 * d, Some((9, 9, 9, 9))), (now - d, None)] {
        let v = |i: fn((i64, i64, i64, i64)) -> i64| counts.map(i);
        c.execute(
            "INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome, items_stored, items_corrected, items_unchanged, items_refused)
             VALUES (?1, 'claude', 's', 'anthropic', 'm', 'written', ?2, ?3, ?4, ?5)",
            rusqlite::params![at, v(|c| c.0), v(|c| c.1), v(|c| c.2), v(|c| c.3)],
        )
        .unwrap();
    }
    let r = lab.run();
    assert!(has(&r, "[ok] items from summaries:", "3 stored, 1 corrected, 4 nothing new, 3 refused, in 2 calls"), "{}", r.text());
    assert!(!r.text().contains("check calls failed"), "{}", r.text());
    for at in [now - d, now - 6 * d, now - 8 * d] {
        c.execute("INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome) VALUES (?1, 'claude', 's', 'anthropic', 'm', 'items_failed')", [at]).unwrap();
    }
    drop(c);
    let r = lab.run();
    assert!(has(&r, "[ok] items from summaries:", "in 2 calls, 2 check calls failed"), "{}", r.text());
}

/// 0044 spec 7: the sessions that started, those that searched or opened memory, the tokens of their starts and the items given.
#[test]
fn the_memory_counts_line_counts_sessions_per_host_and_the_items_given() {
    let lab = Lab::good();
    let c = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let d = 86_400_000;
    let put = |host: &str, sid: &str, point: &str, items: i64, tokens: i64, at: i64| {
        c.execute("INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens, latency_ms) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, 0)", rusqlite::params![at, host, sid, point, items, tokens]).unwrap();
    };
    let line = |r: &Report| r.lines.iter().find(|l| l.contains("] memory counts:")).cloned().unwrap_or_default();
    assert_eq!(line(&lab.run()), "[ok] memory counts: last 7 days: Claude 0 sessions started; Codex 0 sessions started. 0 of 0 live facts, lessons and references were given to a session (a lower bound).");
    // Claude: three sessions, one of them started twice; only one search ended without a tool error, an empty answer included
    put("claude", "c1", "session_start", 2, 400, now - d);
    put("claude", "c1", "session_start", 0, 0, now - d);
    put("claude", "c2", "session_start", 1, 100, now - d);
    put("claude", "c3", "session_start", 1, 300, now - d);
    put("claude", "c1", "mcp:memory_recall", 1, 0, now - d);
    put("claude", "c1", "mcp:memory_get", 1, 0, now - d);
    put("claude", "c2", "mcp:memory_recall", 0, 0, now - d);
    put("claude", "c3", "mcp:handoff_edit", 1, 0, now - d);
    // Codex: one session in the window, one before it; a refused call has no session
    put("codex", "x1", "session_start", 1, 50, now - d);
    put("codex", "x2", "session_start", 1, 900, now - 8 * d);
    c.execute("INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens, latency_ms) VALUES (?1, 'codex', NULL, 'mcp:memory_recall', 0, 0, 0, 0)", [now - d]).unwrap();
    put("codex", "x1", "mcp:memory_get", 1, 0, now - d);
    // four live facts, lessons and references and two other rows: a fact was given, the given decision does not count
    let live = now + d;
    for (seq, kind, state, expires) in [(1, "fact", "active", live), (2, "lesson", "active", live), (3, "reference", "active", live), (4, "fact", "active", live), (5, "decision", "active", live), (6, "fact", "active", now - 1), (7, "fact", "forgotten", live)] {
        memory_row(&c, seq, kind, ("p1", None), ("agent", state), expires);
    }
    c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('claude', 'c1', 'w', 'p1', 'x', 0, 0, 0, 0)", []).unwrap();
    c.execute("INSERT INTO item_shown(host, session_id, memory_id) SELECT 'claude', 'c1', id FROM memory WHERE id IN (1, 5, 6)", []).unwrap();
    // a title alone gives no item (0059)
    c.execute("INSERT INTO item_shown(host, session_id, memory_id, title_only) VALUES ('claude', 'c1', 2, 1)", []).unwrap();
    drop(c);
    let r = lab.run();
    assert_eq!(
        line(&r),
        "[ok] memory counts: last 7 days: Claude 3 sessions started, 1 of them searched or opened memory, 200 estimated tokens at a start on average; Codex 1 session started, 1 of them searched or opened memory, 50 estimated tokens at a start on average. 1 of 4 live facts, lessons and references were given to a session (a lower bound)."
    );
    assert!(!line(&r).contains("used"));
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "metrics": {"enabled": false}}).to_string()).unwrap();
    let r = lab.run();
    assert_eq!(line(&r), "[ok] memory counts: the sessions of the last 7 days are not recorded while metrics.enabled is off. 1 of 4 live facts, lessons and references were given to a session (a lower bound).");
    assert_eq!(r.errors, 0, "{}", r.text());
}

/// 0059 spec 4: of the sessions that started, those seen for 15 minutes or more by their `session` row, and how many of these used memory.
#[test]
fn the_memory_counts_line_counts_the_long_sessions_apart() {
    let lab = Lab::good();
    let c = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let put = |host: &str, sid: &str, searched: bool, span: Option<i64>| {
        for point in [Some("session_start"), searched.then_some("mcp:memory_recall")].into_iter().flatten() {
            c.execute("INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens, latency_ms) VALUES (?1, ?2, ?3, ?4, 1, 0, 100, 0)", rusqlite::params![now - 1000, host, sid, point]).unwrap();
        }
        if let Some(span) = span {
            c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES (?1, ?2, 'w', 'p1', 'x', ?3, ?3 + ?4, 0, 0)", rusqlite::params![host, sid, now, span]).unwrap();
        }
    };
    let quarter = 15 * 60_000;
    put("claude", "searched", true, Some(quarter));
    put("claude", "did-not", false, Some(10 * quarter));
    put("claude", "short", true, Some(quarter - 1));
    put("claude", "no-row", true, None);
    put("claude", "back", true, Some(-quarter));
    // no long one: the part is absent
    put("codex", "short", true, Some(0));
    drop(c);
    let line = |r: &Report| r.lines.iter().find(|l| l.contains("] memory counts:")).cloned().unwrap_or_default();
    assert_eq!(
        line(&lab.run()),
        "[ok] memory counts: last 7 days: Claude 5 sessions started, 4 of them searched or opened memory, 2 of them were seen for 15 minutes or more, 1 of these searched or opened memory, 100 estimated tokens at a start on average; Codex 1 session started, 1 of them searched or opened memory, 100 estimated tokens at a start on average. 0 of 0 live facts, lessons and references were given to a session (a lower bound)."
    );
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "metrics": {"enabled": false}}).to_string()).unwrap();
    assert_eq!(line(&lab.run()), "[ok] memory counts: the sessions of the last 7 days are not recorded while metrics.enabled is off. 0 of 0 live facts, lessons and references were given to a session (a lower bound).");
}

/// 0044 spec 2.3: how many entries left a handoff document for space in the last 7 days, by section; `agreed` among them warns.
#[test]
fn the_handoff_room_line_counts_the_entries_that_left_for_space_by_section() {
    let lab = Lab::good();
    let c = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let d = 86_400_000;
    let put = |point: &str, items: i64, at: i64| {
        c.execute("INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens, latency_ms) VALUES (?1, 'claude', 's', ?2, ?3, 9, 0, NULL)", rusqlite::params![at, point, items]).unwrap();
    };
    let line = |r: &Report| r.lines.iter().find(|l| l.contains("] handoff room:")).cloned();
    assert_eq!(line(&lab.run()), None, "nothing left: no line");
    put("fit:dropped", 5, now - d);
    put("fit:dropped:tried", 1, now - d);
    put("fit:dropped:agreed", 7, now - 8 * d);
    let r = lab.run();
    assert_eq!(line(&r).as_deref(), Some("[ok] handoff room: entries that left a handoff document for space in the last 7 days: tried 1"));
    put("fit:dropped:agreed", 2, now - d);
    put("fit:dropped:agreed", 1, now - 2 * d);
    put("fit:dropped:changed", 2, now - d);
    let r = lab.run();
    let got = line(&r).unwrap();
    assert!(got.starts_with("[warn] handoff room:") && got.contains("changed 2, agreed 3, tried 1") && got.contains("save lasting decisions as items"), "{got}");
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "metrics": {"enabled": false}}).to_string()).unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] handoff room:", "metrics.enabled is off: entries that leave a handoff document for space are not recorded"), "{}", r.text());
    assert_eq!(r.errors, 0, "{}", r.text());
}

/// 0028 spec 4 (Codes): the starts that carried no handoff document, by host and closed code (`handoff_none:*`) for the last 7 days, as event counts; a note when metrics are off.
#[test]
fn the_injection_line_counts_the_outcome_codes_per_host_for_the_last_7_days_and_notes_metrics_off() {
    let lab = Lab::good();
    let c = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let (h, d) = (3_600_000, 86_400_000);
    for (host, point, at) in [
        ("claude", "handoff_none:absent", now - h),
        ("claude", "handoff_none:absent", now - 2 * d),
        ("claude", "handoff_none:budget", now - h),
        ("codex", "handoff_none:expired", now - 6 * d),
        ("codex", "handoff_none:expired", now - 8 * d),
        ("codex", "handoff_none:an_unknown_code", now - h),
        // the retired code family is not counted any more, whatever an old database still holds
        ("codex", "inject_none:no_task", now - h),
        ("codex", "session_start", now - h),
    ] {
        c.execute("INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens, latency_ms) VALUES (?1, ?2, 's', ?3, 0, 0, 0, NULL)", rusqlite::params![at, host, point]).unwrap();
    }
    drop(c);
    let r = lab.run();
    // the codes in the contract's order, only what happened, and nothing older than 7 days
    assert!(has(&r, "[ok] injection:", "(event counts, not a success rate): claude: absent 2, budget 1; codex: expired 1"), "{}", r.text());
    assert!(!r.text().contains("metrics.enabled is off") && !r.text().contains("an_unknown_code") && !r.text().contains("no_task"), "{}", r.text());
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "metrics": {"enabled": false}}).to_string()).unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] injection:", "metrics.enabled is off: no outcome code is recorded"), "{}", r.text());
    assert_eq!(r.errors, 0, "{}", r.text());
    // a database with no such row: none, for both hosts
    let lab = Lab::good();
    drop(membaton::db::open(&lab.h.path().join("membaton.db")).unwrap());
    let r = lab.run();
    assert!(has(&r, "[ok] injection:", "claude: none; codex: none"), "{}", r.text());
}

/// 0013 spec section 5: one `mcp` line per host from `mcp_era_<host>`, the date in UTC; a value that is not a supported
/// version and a time reads as not observed and is never printed.
#[test]
fn the_mcp_lines_show_each_host_s_last_recorded_era() {
    let _zone = common::utc_labels();
    let lab = Lab::good();
    let put = |claude: &str, codex: &str| {
        let c = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
        c.execute("DELETE FROM meta WHERE k LIKE 'mcp_era_%'", []).unwrap();
        for (k, v) in [("mcp_era_claude", claude), ("mcp_era_codex", codex)] {
            if !v.is_empty() {
                c.execute("INSERT INTO meta(k, v) VALUES (?1, ?2)", [k, v]).unwrap();
            }
        }
    };
    let lines = |r: &Report| r.lines.iter().filter(|l| l.contains("] mcp: ")).cloned().collect::<Vec<_>>();
    let none = |name: &str| format!("[ok] mcp: {name}: no MemBaton tool call observed yet");
    // 1796947199000 is 2026-12-10T23:59:59Z, already the next day in a zone east of UTC
    let modern = |name: &str| format!("[ok] mcp: {name}'s last observed MemBaton tool call used MCP 2026-07-28 (recorded 2026-12-10 UTC)");
    let codex_old = "[warn] mcp: Codex's last observed MemBaton tool call used MCP 2025-06-18 (recorded 2026-12-10 UTC). Possible causes: Codex's mcp_connection_sharing feature is off (in your Codex config or by a Codex default), the session reused an older connection, or another Codex fallback condition (such as Windows process containment). MemBaton works on both. If sharing is off, you may run `codex features enable mcp_connection_sharing` and start a new Codex session; for the other causes that may not change the version. MemBaton changes no Codex setting.";
    let claude_old = "[warn] mcp: Claude Code's last observed MemBaton tool call used MCP 2025-06-18 (recorded 2026-12-10 UTC), a version Claude Code did not use with MemBaton in its checks; MemBaton works on both.";
    let r = lab.run();
    assert_eq!(lines(&r), [none("Claude Code"), none("Codex")], "{}", r.text());
    let at = r.lines.iter().position(|l| l.starts_with("[ok] database:")).unwrap();
    assert!(r.lines[at + 1].starts_with("[ok] mcp: Claude Code"), "after the database item: {}", r.text());
    put("2026-07-28 1796947199000", "2025-06-18 1796947199000");
    assert_eq!(lines(&lab.run()), [modern("Claude Code"), codex_old.to_string()]);
    put("2025-06-18 1796947199000", "2026-07-28 1796947199000");
    assert_eq!(lines(&lab.run()), [claude_old.to_string(), modern("Codex")]);
    for bad in ["2025-11-25 1796947199000", "2026-07-28", "2026-07-28 ", "2026-07-28 x1", "2026-07-28 -5", "2026-07-28 1 2", "garbled-value"] {
        put(bad, bad);
        let r = lab.run();
        assert_eq!(lines(&r), [none("Claude Code"), none("Codex")], "{bad}");
        assert!(!r.text().contains(bad.trim()), "{bad}: {}", r.text());
    }
    assert_eq!(lab.run().errors, 0);
}

/// 0013 spec 10.3: each host's newest `mcp-refused` line of the last 7 days follows its era line, in one of three
/// wordings; the raw cause is never printed, and without such a line there is none.
#[test]
fn the_refused_version_lines_follow_each_host_s_era_line() {
    // the date shown is the logged instant in the current zone (here a fixed +09:00 KST), the version in the cause stays as logged
    let kst = kst();
    let _zone = membaton::localtime::set_test_zone(kst.clone());
    let lab = Lab::good();
    let logs = lab.h.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let now = membaton::auth::now_ms();
    let write = |entries: &[(i64, &str, &str)]| {
        let text: String = entries.iter().map(|(ago, host, cause)| membaton::hooklog::line(now - ago, host, "mcp-refused", cause)).collect();
        std::fs::write(logs.join("hook.log"), text).unwrap();
    };
    let lines = |r: &Report| r.lines.iter().filter(|l| l.contains("] mcp: ")).cloned().collect::<Vec<_>>();
    let list = membaton::mcp::supported().iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", ");
    let (hour, day) = (3_600_000, 86_400_000);
    let date = |ago: i64| kst.date(now - ago);
    let none = |name: &str| format!("[ok] mcp: {name}: no MemBaton tool call observed yet");
    // none: an empty log, and a line older than 7 days
    assert_eq!(lines(&lab.run()), [none("Claude Code"), none("Codex")]);
    write(&[(8 * day, "codex", "2099-01-01")]);
    assert_eq!(lines(&lab.run()), [none("Claude Code"), none("Codex")]);
    // the newest per host; a date after every supported version, and another date
    write(&[(3 * hour, "codex", "2025-11-25"), (2 * hour, "claude", "2025-11-25"), (hour, "codex", "2099-01-01")]);
    assert_eq!(
        lines(&lab.run()),
        [
            none("Claude Code"),
            format!("[warn] mcp: Claude Code asked for MCP 2025-11-25 on {}, a version this MemBaton does not serve (it serves {list}).", date(2 * hour)),
            none("Codex"),
            // doctor names the installed exe by its full path, as for every command it prints
            setup::full_commands(&format!("[warn] mcp: Codex asked for MCP 2099-01-01 on {}, which this MemBaton does not support (it serves {list}; the host may have retried with one); a MemBaton release built for it adds it, so run `membaton update` later.", date(hour)), &lab.h.home()),
        ]
    );
    // not a date, also a raw cause written by hand: never printed
    write(&[(2 * hour, "claude", "not-a-date"), (hour, "codex", "v<script>9")]);
    let r = lab.run();
    assert_eq!(
        lines(&r),
        [
            none("Claude Code"),
            format!("[warn] mcp: Claude Code asked for an MCP version that is not a date on {}.", date(2 * hour)),
            none("Codex"),
            format!("[warn] mcp: Codex asked for an MCP version that is not a date on {}.", date(hour)),
        ]
    );
    assert!(!r.text().contains("<script>"), "{}", r.text());
}

/// 0016 spec 6: a daemon takes daemon.lock before anything else, so the lock is held and empty while it starts; doctor and
/// `daemon status` then name no pid or port.
#[test]
fn doctor_and_daemon_status_trust_no_pid_or_port_while_daemon_lock_is_empty() {
    let lab = Lab::good();
    let _starting = daemon::acquire(lab.h.path()).unwrap().unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] daemon:", "starting"), "{}", r.text());
    assert!(!r.lines.iter().any(|l| l.contains(" daemon:") && (l.contains("pid ") || l.contains("port "))), "{}", r.text());
    let mut c = membaton(lab.h.path());
    c.args(["daemon", "status"]);
    let o = run_short(c);
    assert_ne!(o.code, Some(0));
    assert!(o.stderr.contains("still starting") && !o.stdout.contains("pid") && !o.stderr.contains("pid"), "{}{}", o.stdout, o.stderr);
}

/// 0011 spec section 8: the decisions line, through the function with a given `now` and settings.
mod decisions_line {
    use super::*;
    use common::{D, T0};
    use membaton::settings::Settings;
    use rusqlite::Connection;

    fn conn() -> (TempDir, Connection) {
        let d = TempDir::new("doctor-decisions");
        let c = membaton::db::open(&d.path().join("m.db")).unwrap();
        (d, c)
    }

    fn project(c: &Connection, id: &str, path: &str) {
        c.execute("INSERT INTO scope(id, kind, project_id, display_path, last_seen_ms) VALUES (?1, 'project', ?1, ?2, 0)", rusqlite::params![id, path]).unwrap();
    }

    /// An active decision with `seq` as its topic; returns its id.
    fn dec(c: &Connection, project: &str, seq: i64, title: &str, expires: i64, verified: i64) -> i64 {
        let id = common::insert_decision(c, project, seq, &format!("t{seq}"), title, "body", expires);
        c.execute("UPDATE memory SET verified_ms = ?2 WHERE id = ?1", rusqlite::params![id, verified]).unwrap();
        id
    }

    /// The near-expiry line; 0017 P2 adds a second line for the decisions that expired within the grace period (`expired_line`).
    fn lines(c: &Connection, now: i64, s: &Settings) -> Vec<String> {
        let mut r = Report::default();
        doctor::decisions(c, now, s, &mut r);
        assert!(r.lines.len() <= 2, "{}", r.text());
        r.lines
    }

    fn line(c: &Connection, now: i64, s: &Settings) -> Option<String> {
        lines(c, now, s).into_iter().find(|l| l.contains("near expiry"))
    }

    fn expired_line(c: &Connection, now: i64, s: &Settings) -> Option<String> {
        lines(c, now, s).into_iter().find(|l| l.contains("expired within the grace period"))
    }

    #[test]
    fn only_expiring_or_long_unverified_active_decisions_are_named_by_id_and_date_without_a_title() {
        let (_d, c) = conn();
        project(&c, "p", "D:/alpha");
        let (now, fresh) = (T0, T0 - D);
        let soon = dec(&c, "p", 1, "SECRET-TITLE-1", now + 14 * D, fresh); // exactly the window
        let late = dec(&c, "p", 2, "SECRET-TITLE-2", now + 14 * D + 1, fresh);
        let old = dec(&c, "p", 3, "SECRET-TITLE-3", now + 300 * D, now - 60 * D); // exactly the limit
        let newer = dec(&c, "p", 4, "SECRET-TITLE-4", now + 300 * D, now - 60 * D + 1);
        let at_now = dec(&c, "p", 5, "SECRET-TITLE-5", now, now - 90 * D);
        let gone = dec(&c, "p", 6, "SECRET-TITLE-6", now + D, fresh);
        c.execute("UPDATE memory SET state = 'forgotten' WHERE id = ?1", [gone]).unwrap();
        let expired = dec(&c, "p", 7, "SECRET-TITLE-7", now - D, now - 90 * D);
        dec(&c, "p", 8, "SECRET-TITLE-8", now + 300 * D, fresh); // healthy
        let cp = dec(&c, "p", 9, "SECRET-TITLE-9", now + D, fresh);
        c.execute("UPDATE memory SET kind = 'checkpoint', topic_key = NULL, worktree_id = 'w', thread = NULL WHERE id = ?1", [cp]).unwrap();
        let l = line(&c, now, &Settings::default()).unwrap();
        let expect = format!(
            "[warn] decisions: 2 near expiry or due for re-verification (inject.stale settings); re-add them or move what must stay to AGENTS.md or CLAUDE.md, then open one with `membaton show <id>` in its project. D:/alpha: {soon} (expires {}), {old} (expires {})",
            membaton::inject::ymd(now + 14 * D),
            membaton::inject::ymd(now + 300 * D)
        );
        assert_eq!(l, expect);
        assert!(!l.contains("SECRET-TITLE"));
        let _ = (late, newer);
        // 0017 spec 4: the two expired decisions (the one expiring exactly now included) are a line of their own, by expiry
        let e = expired_line(&c, now, &Settings::default()).unwrap();
        let grace = 7 * D;
        let want = format!(
            "[warn] decisions: 2 expired within the grace period (retention.grace); each can still be read until it is deleted, and writing its topic again starts a new chain. D:/alpha: {expired} (expired {}, deleted from {}), {at_now} (expired {}, deleted from {})",
            membaton::inject::ymd(now - D),
            membaton::inject::ymd(now - D + grace),
            membaton::inject::ymd(now),
            membaton::inject::ymd(now + grace)
        );
        assert_eq!(e, want);
        assert!(!e.contains("SECRET-TITLE"));
        // no near-expiry line when nothing qualifies; the expired line stays
        c.execute("UPDATE memory SET state = 'forgotten' WHERE id IN (?1, ?2)", [soon, old]).unwrap();
        assert_eq!(line(&c, now, &Settings::default()), None);
        assert!(expired_line(&c, now, &Settings::default()).is_some());
    }

    #[test]
    fn doctor_prints_the_line_from_the_home_database() {
        let lab = Lab::good();
        let c = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
        project(&c, "p", "D:/alpha");
        let now = membaton::auth::now_ms();
        let id = dec(&c, "p", 1, "SECRET-TITLE", now + D, now);
        drop(c);
        let r = lab.run();
        assert!(has(&r, "[warn] decisions:", &format!("D:/alpha: {id} (expires ")) && !r.text().contains("SECRET-TITLE"), "{}", r.text());
        assert_eq!(r.errors, 0, "{}", r.text());
    }

    #[test]
    fn the_inject_stale_settings_decide_and_the_caps_are_five_projects_by_five_ids() {
        let (_d, c) = conn();
        let now = T0;
        let day = |n: i64| now + n * D;
        project(&c, "pa", "D:/alpha");
        dec(&c, "pa", 1, "t", day(20), now);
        assert_eq!(line(&c, now, &Settings::default()), None, "20 days is outside the default 14-day window");
        let wide = Settings { stale_promote_before_expiry: std::time::Duration::from_secs(30 * 86_400), ..Settings::default() };
        assert!(line(&c, now, &wide).unwrap().contains("1 near expiry"));
        // 7 projects: alpha holds 8 decisions (7 qualify), each other one; ids by expiry then id, projects by display path
        for (i, name) in ["g", "f", "e", "d", "c", "b"].iter().enumerate() {
            project(&c, name, &format!("D:/{name}"));
            dec(&c, name, 10 + i as i64, "t", day(1 + i as i64), now);
        }
        for k in 0..7 {
            dec(&c, "pa", 100 + k, "t", day(7 - k), now); // 7 more in alpha
        }
        let l = line(&c, now, &Settings::default()).unwrap();
        assert!(l.contains("13 near expiry"), "{l}");
        let tail = l.split("in its project. ").nth(1).unwrap();
        let projects: Vec<&str> = tail.split("; ").collect();
        // 5 projects printed (alpha, b, c, d, e), f and g are cut; alpha shows 5 of its 7 ids; "+M more" is 13 minus the 9 ids printed
        assert_eq!(projects.len(), 6, "{l}");
        assert!(projects[0].starts_with("D:/alpha: ") && projects[0].matches(" (expires ").count() == 5 && projects[4].starts_with("D:/e: ") && projects[5] == "+4 more", "{l}");
        // alpha alone: 5 of its 8 ids, soonest first
        let (_d2, c2) = conn();
        project(&c2, "pa", "D:/alpha");
        let ids2: Vec<i64> = (0..8).map(|k| dec(&c2, "pa", 1 + k, "t", day(8 - k), now)).collect();
        let l2 = line(&c2, now, &Settings::default()).unwrap();
        let want: Vec<String> = ids2.iter().rev().take(5).map(|id| id.to_string()).collect();
        let got: Vec<String> = l2.split("D:/alpha: ").nth(1).unwrap().split(", ").take(5).map(|s| s.split(' ').next().unwrap().to_string()).collect();
        assert_eq!(got, want, "{l2}");
        assert!(l2.ends_with(", +3 more") || l2.ends_with("; +3 more"), "{l2}");
    }
}

/// 0017 D3: the clock line tells a pending forward jump from a backward one; an accepted jump shows the prune hold, which
/// ends after 24 hours.
#[test]
fn the_clock_line_tells_forward_from_backward_and_the_hold_follows_acceptance() {
    let _zone = common::utc_labels();
    use membaton::policy;
    const H: i64 = 3_600_000;
    const D: i64 = 24 * H;
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let forward = "the clock jumped forward at ";
    let forward_rest = "UTC; recall uses the wall clock; nothing is deleted until the jump is accepted (an hour of use or `";
    let back = "the clock went back at ";
    let held = "held until ";
    let reset = |c: &rusqlite::Connection| c.execute("DELETE FROM meta WHERE k IN ('high_water_ms','jump_since_ms','jump_last_w_ms','prune_hold_until_ms')", []).unwrap();
    // pending forward: the high-water mark three days behind the wall clock
    policy::clock(&conn, now - 3 * D).unwrap();
    assert!(policy::clock(&conn, now).unwrap().jump);
    let r = lab.run();
    assert!(has(&r, "[warn] clock:", forward) && has(&r, "[warn] clock:", forward_rest) && has(&r, "[warn] clock:", "prune`) and for 24 hours after"), "{}", r.text());
    assert!(!r.text().contains(back) && !has(&r, "[warn] prune:", held), "{}", r.text());
    // pending backward
    reset(&conn);
    policy::clock(&conn, now + 3 * D).unwrap();
    assert!(policy::clock(&conn, now).unwrap().jump);
    let r = lab.run();
    assert!(has(&r, "[warn] clock:", back) && !r.text().contains(forward), "{}", r.text());
    // accepted automatically after an hour of use: no clock line, the hold line
    reset(&conn);
    policy::clock(&conn, now - 3 * D).unwrap();
    policy::clock(&conn, now - 2 * H).unwrap();
    assert!(!policy::clock(&conn, now).unwrap().jump);
    let r = lab.run();
    assert!(!r.text().contains("[warn] clock:") && has(&r, "[warn] prune:", held), "{}", r.text());
    // accepted by `membaton prune`
    reset(&conn);
    policy::clock(&conn, now - 3 * D).unwrap();
    assert!(!policy::accept_jump(&conn, now).unwrap().jump);
    let r = lab.run();
    assert!(!r.text().contains("[warn] clock:") && has(&r, "[warn] prune:", held), "{}", r.text());
    // the hold's end: neither line
    reset(&conn);
    policy::clock(&conn, now - 5 * D).unwrap();
    policy::accept_jump(&conn, now - D - 60_000).unwrap();
    let r = lab.run();
    assert!(!r.text().contains("[warn] clock:") && !has(&r, "[warn] prune:", held), "{}", r.text());
}

/// 0023 section 2: a leftover `summarizer.daily_calls` of 0 or an invalid value is a doctor error that asks to delete the key and to empty the list to pause; any other value is only
/// an unknown key. The calls line and the daily segment of the waits line are gone. An empty list says that nothing is captured.
#[test]
fn a_leftover_daily_calls_is_a_doctor_error_and_there_is_no_calls_line_or_daily_segment() {
    let lab = Lab::good();
    let write = |sum: serde_json::Value| std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "summarizer": sum}).to_string()).unwrap();
    drop(membaton::db::open(&lab.h.path().join("membaton.db")).unwrap());
    let leftover = |r: &Report| r.lines.iter().any(|l| l.starts_with("[error] summarizer:") && l.contains("`summarizer.daily_calls`") && l.contains("Delete") && l.contains("empty") && l.contains("`summarizer.backends`"));
    for (name, v) in [("0", json!(0)), ("an invalid string", json!("soon")), ("an object", json!({"x": 1}))] {
        write(json!({"backends": ["anthropic"], "daily_calls": v}));
        let r = lab.run();
        assert!(leftover(&r), "{name}: {}", r.text());
        assert!(!r.text().contains("summarizer calls:") && !r.text().contains("daily setting"), "{name}: {}", r.text());
    }
    for (name, v) in [("a number", json!(5)), ("off", json!("off"))] {
        write(json!({"backends": ["anthropic"], "daily_calls": v}));
        let r = lab.run();
        assert!(!leftover(&r) && !r.text().contains("summarizer calls:"), "{name}: {}", r.text());
        assert!(has(&r, "[warn] settings:", "unknown key summarizer.daily_calls"), "{name}: {}", r.text());
    }
    write(json!({"backends": []}));
    let r = lab.run();
    assert!(has(&r, "[warn] summarizer:", "nothing is captured while the list is empty"), "{}", r.text());
    assert!(!leftover(&r));
}

#[test]
fn a_scrub_cleanup_left_open_is_a_warning_until_it_completes() {
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    // the report names the installed exe in place of `membaton`
    let warning = "a removed event id may remain in the database files; run `";
    assert!(!has(&lab.run(), "[warn] database:", warning));
    conn.execute("INSERT INTO meta(k, v) VALUES ('scrub_cleanup', '1')", []).unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] database:", warning), "the scrub cleanup warning");
    assert!(membaton::policy::finish_delete(&conn).unwrap());
    assert!(!has(&lab.run(), "[warn] database:", warning), "a complete cleanup clears the key");
}


// ---- 0016 spec 7 and row 3: the leftovers' classes, the host-process line's 7 days ----

/// A process the test owns, ended on success and failure.
struct Held(std::process::Child);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn leftovers_are_classified() {
    use std::process::{Command, Stdio};
    let lab = Lab::good();
    let inst = lab.install();
    // an old exe a running process uses as its image: fake_membaton copies stdin until the test closes it
    let used = inst.join("membaton.old-1.exe");
    std::fs::copy(example("fake_membaton"), &used).unwrap();
    let mut held = Held(Command::new(&used).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    std::fs::write(inst.join("membaton.2.download"), b"x").unwrap();
    let aged = inst.join("membaton.3.download");
    std::fs::write(&aged, b"x").unwrap();
    std::fs::File::options().write(true).open(&aged).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(7200)).unwrap();
    let r = lab.run();
    assert!(has(&r, "[ok] leftovers:", "membaton.old-1.exe: in use by 1 MemBaton processes; removed after they end"), "{}", r.text());
    assert!(has(&r, "[ok] leftovers:", "membaton.2.download: removed once it is an hour old"), "{}", r.text());
    assert!(has(&r, "[warn] leftovers:", "membaton.3.download (the daemon's hourly sweep removes"), "{}", r.text());
    assert!(!r.lines.iter().any(|l| l.starts_with("[warn] leftovers:") && (l.contains("old-1") || l.contains(".2.download"))), "{}", r.text());
    // while upgrade.lock is held, every download belongs to an update in progress
    let lock = upgrade::hold_lock(&lab.h.home(), Duration::ZERO).unwrap().unwrap();
    let r = lab.run();
    for name in ["membaton.2.download", "membaton.3.download"] {
        assert!(has(&r, "[ok] leftovers:", &format!("{name}: an update is in progress")), "{}", r.text());
    }
    drop(lock);
    // once its process has ended, the old exe is no longer in use
    drop(held.0.stdin.take());
    assert!(held.0.wait().unwrap().success());
    let r = lab.run();
    assert!(!r.text().contains("in use by"), "{}", r.text());
    assert!(has(&r, "[warn] leftovers:", "membaton.old-1.exe"), "{}", r.text());
}

#[test]
fn a_leftover_s_class_follows_its_users_the_update_lock_and_its_age() {
    use doctor::leftover;
    let ok = |t: &str| Some((true, t.to_string()));
    assert_eq!(leftover("membaton.old-1.exe", 2, 5, false, false), ok("in use by 2 MemBaton processes; removed after they end"));
    assert_eq!(leftover("membaton.old-1.exe", 0, 3, false, false), Some((false, "may be in use (3 processes could not be checked)".to_string())));
    assert_eq!(leftover("membaton.old-1.exe", 0, 0, true, true), None, "no user and every image read: today's warning");
    assert_eq!(leftover("membaton.7.download", 0, 3, true, false), ok("an update is in progress"));
    assert_eq!(leftover("membaton.7.download", 0, 3, false, true), ok("removed once it is an hour old"));
    assert_eq!(leftover("membaton.7.download", 0, 3, false, false), None);
    assert_eq!(leftover("mcp-headers-codex-1.exe", 0, 3, true, true), None, "0.1.x's helper copies keep today's warning");
}

#[test]
fn the_host_process_line_counts_only_the_last_7_days() {
    let lab = Lab::good();
    let now = membaton::auth::now_ms();
    let line = |at: i64| membaton::hooklog::line(at, "claude", "session-start", "no Claude host process within the ancestor walk");
    let logs = lab.h.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("hook.log"), [line(now - 9 * 86_400_000), line(now - 8 * 86_400_000), line(now - 3_600_000)].concat()).unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] sessions:", "1 Claude hook(s) in the recent log found no host process"), "{}", r.text());
    std::fs::write(logs.join("hook.log"), [line(now - 9 * 86_400_000), line(now - 8 * 86_400_000)].concat()).unwrap();
    let r = lab.run();
    assert!(!r.lines.iter().any(|l| l.contains("] sessions:")), "{}", r.text());
}


#[test]
fn only_the_current_user_s_unreadable_images_count_as_not_checked() {
    let (paths, n) = membaton::proc::readable([(true, Some("a.exe".to_string())), (false, None), (false, None), (true, None), (false, Some("b.exe".to_string()))]);
    assert_eq!((paths, n), (vec!["a.exe".to_string(), "b.exe".to_string()], 1), "another account's unreadable images are not counted");
    let (_, n) = membaton::proc::readable([(false, None), (false, None)]);
    assert_eq!(n, 0);
    assert_eq!(doctor::leftover("membaton.old-1.exe", 0, n, false, false), None, "only other accounts unread: today's warning");
}


/// A live memory row for the warning counts.
fn memory_row(c: &rusqlite::Connection, seq: i64, kind: &str, (project, worktree): (&str, Option<&str>), (trust, state): (&str, &str), expires: i64) {
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, topic_key, title, body, norm_text, fts_text, trust, state, revision, chain_created_ms,
           host, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, 't', '{}', '', '', ?6, ?7, 1, 0, 'codex', 0, 0, 0, ?8)",
        rusqlite::params![seq, project, worktree, kind, (kind == "decision").then(|| format!("topic{seq}")), trust, state, expires],
    )
    .unwrap();
}

/// 0028 spec 8: the handoff documents that hold anything, per project (live, those with no open or next items, expired), bounded to 5 projects; counts only.
#[test]
fn the_documents_line_counts_live_and_expired_documents_per_project_and_shows_no_text() {
    use membaton::handoff::{self, Actor, Ctx, Edit, Section, Who};
    let lab = Lab::good();
    let db_path = lab.h.path().join("membaton.db");
    let mut conn = membaton::db::open(&db_path).unwrap();
    let r = lab.run();
    assert!(has(&r, "[ok] handoff documents:", "none"), "{}", r.text());
    let now = membaton::auth::now_ms();
    let ctx = Ctx { token: None, language: None, retention_ms: 30 * 86_400_000 };
    let who = Who { actor: Actor::Agent, host: "codex", session: Some("S1") };
    let mut put = |project: &str, worktree: &str, section: Section, text: &str| {
        handoff::edit(&mut conn, project, worktree, &who, &Edit { add: vec![(section, text)], ..Edit::default() }, &ctx, now).unwrap();
    };
    put("p1", "w1", Section::Next, "PRIVATE-next-item");
    put("p1", "w2", Section::Changed, "PRIVATE-changed-item");
    put("p1", "w3", Section::Agreed, "PRIVATE-old-agreed");
    put("p2", "w4", Section::Open, "PRIVATE-expired-open");
    put("p1", "w6", Section::Tried, "PRIVATE-gone-tried");
    conn.execute("UPDATE handoff SET expires_ms = ?1 WHERE worktree_id IN ('w3', 'w4')", [now - 1000]).unwrap();
    // a live document whose goal and entry are expired counts as neither live nor expired
    conn.execute("UPDATE handoff_item SET expires_ms = ?1 WHERE work_id = (SELECT id FROM handoff WHERE worktree_id = 'w6')", [now - 1000]).unwrap();
    conn.execute("UPDATE handoff SET goal = 'PRIVATE-gone-goal', goal_expires_ms = ?1 WHERE worktree_id = 'w6'", [now - 1000]).unwrap();
    // a document without a goal and items holds nothing
    conn.execute("INSERT INTO handoff(worktree_id, project_id, goal, revision, base_rev, updated_ms, expires_ms, host) VALUES ('w5', 'proj-empty', '', 1, 1, ?1, ?2, 'user')", [now, now + 86_400_000]).unwrap();
    drop(conn);
    let r = lab.run();
    assert!(has(&r, "[ok] handoff documents:", "p1: 2 live (1 with no open or next items), 1 expired; p2: 0 live (0 with no open or next items), 1 expired"), "{}", r.text());
    assert!(!r.text().contains("PRIVATE") && !r.text().contains("proj-empty"), "{}", r.text());
    assert!(!r.text().contains("withheld"), "{}", r.text());
    assert_eq!(r.errors, 0, "{}", r.text());
    // ended works are counted apart (0051 spec 14)
    let conn = membaton::db::open(&db_path).unwrap();
    conn.execute("UPDATE handoff SET ended_ms=?1, ended_by='user' WHERE worktree_id='w2'", [now]).unwrap();
    drop(conn);
    let r = lab.run();
    assert!(has(&r, "[ok] handoff documents:", "p1: 1 live (0 with no open or next items), 1 expired, 1 ended; p2: 0 live (0 with no open or next items), 1 expired"), "{}", r.text());
    // more than 5 projects: the first 5 by name, then a note
    let conn = membaton::db::open(&db_path).unwrap();
    for (i, p) in ["p4", "p5", "p6", "p7"].into_iter().enumerate() {
        conn.execute("INSERT INTO handoff(worktree_id, project_id, goal, revision, base_rev, updated_ms, expires_ms, host) VALUES (?1, ?2, 'g', 1, 1, ?3, ?4, 'user')", rusqlite::params![format!("x{i}"), p, now, now + 86_400_000]).unwrap();
    }
    drop(conn);
    let r = lab.run();
    assert!(has(&r, "[ok] handoff documents:", "p6: 1 live (1 with no open or next items), 0 expired; and more projects") && !r.text().contains("p7:"), "{}", r.text());
}

/// 0048 spec 2.3: the codes of a start that withheld recent turns, the rows written before under the one code included.
#[test]
fn the_injection_line_counts_the_codes_of_withheld_recent_turns() {
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    for point in ["recent_withheld:elsewhere", "recent_withheld:unjudged", "recent_withheld:growing"] {
        conn.execute("INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens) VALUES (?1, 'claude', 'S1', ?2, 0, 0, 0)", rusqlite::params![membaton::auth::now_ms(), point]).unwrap();
    }
    drop(conn);
    let r = lab.run();
    let line = "starts that withheld recent turns of other sessions in the last 7 days (event counts): claude: unjudged 1, growing 1, elsewhere 1; codex: none";
    assert!(has(&r, "[ok] injection:", line), "{}", r.text());
}

/// 0028 spec 1: doctor counts the worktrees whose live document is withheld because an author's memory state cannot be read (a marker that
/// cannot be looked at), without adopting a marker or changing the database.
#[test]
fn doctor_counts_the_worktrees_whose_document_is_withheld_by_an_unknown_author_state_and_changes_nothing() {
    use membaton::handoff::{self, Actor, Ctx, Edit, Section, Who};
    use membaton::scope::Host;
    let lab = Lab::good();
    let db_path = lab.h.path().join("membaton.db");
    let mut conn = membaton::db::open(&db_path).unwrap();
    let now = membaton::auth::now_ms();
    let ctx = Ctx { token: None, language: None, retention_ms: 30 * 86_400_000 };
    for (wt, session) in [("w1", "S1"), ("w2", "S1"), ("w3", "S2"), ("w4", "S3")] {
        let who = Who { actor: Actor::Agent, host: "codex", session: Some(session) };
        handoff::edit(&mut conn, "p", wt, &who, &Edit { add: vec![(Section::Open, "work")], ..Edit::default() }, &ctx, now).unwrap();
    }
    // w4's author wrote only into an expired document
    conn.execute("UPDATE handoff SET expires_ms = ?1 WHERE worktree_id = 'w4'", [now - 1000]).unwrap();
    drop(conn);
    let r = lab.run();
    assert!(!r.text().contains("withheld"), "no marker: every state is known\n{}", r.text());
    // S1's marker path holds a folder: its state cannot be established; S3's too, but its document is expired; S2 left a real marker (off)
    for s in ["S1", "S3"] {
        std::fs::create_dir_all(membaton::exclusion::marker_path(lab.h.path(), Host::Codex, s)).unwrap();
    }
    let off = membaton::exclusion::marker_path(lab.h.path(), Host::Codex, "S2");
    std::fs::create_dir_all(off.parent().unwrap()).unwrap();
    std::fs::write(&off, b"").unwrap();
    let rows = |p: &Path| {
        let c = membaton::db::open(p).unwrap();
        let n = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        (n("SELECT count(*) FROM handoff"), n("SELECT count(*) FROM handoff_item"), n("SELECT count(*) FROM handoff_rev"), n("SELECT count(*) FROM meta"))
    };
    let before = rows(&db_path);
    let r = lab.run();
    assert!(has(&r, "[warn] handoff documents:", "2 worktree(s) hold a live document that is withheld"), "{}", r.text());
    assert_eq!(rows(&db_path), before, "doctor adopts no marker and deletes nothing");
    assert_eq!(r.errors, 0, "{}", r.text());
    // the folder goes: the state is known again
    for s in ["S1", "S3"] {
        std::fs::remove_dir(membaton::exclusion::marker_path(lab.h.path(), Host::Codex, s)).unwrap();
    }
    let r = lab.run();
    assert!(!r.text().contains("withheld"), "{}", r.text());
}

/// 0018 spec 7: at or above the configured live count doctor warns, below it does not; the warning writes and deletes nothing. Legacy checkpoints
/// (0028 spec 5) are no longer counted, however many are live.
#[test]
fn the_live_decision_count_warns_at_its_threshold_and_changes_nothing() {
    let lab = Lab::good();
    std::fs::write(
        lab.h.path().join("settings.json"),
        json!({"daemon": {"port": lab.h.port}, "limits": {"warn_decisions_per_project": 2}}).to_string(),
    )
    .unwrap();
    let db_path = lab.h.path().join("membaton.db");
    let conn = membaton::db::open(&db_path).unwrap();
    let now = membaton::auth::now_ms();
    let (live, dead) = (now + 86_400_000, now - 1000);
    // legacy checkpoints in any number: no count line
    for (i, wt) in ["w1", "w1", "w2", "w2"].into_iter().enumerate() {
        memory_row(&conn, i as i64 + 1, "checkpoint", ("p", Some(wt)), ("agent", "active"), live);
    }
    memory_row(&conn, 5, "checkpoint", ("p", Some("w1")), ("agent", "active"), dead);
    memory_row(&conn, 6, "checkpoint", ("p", Some("w1")), ("agent", "superseded"), live);
    // one agent decision and any number of user decisions: below 2
    memory_row(&conn, 7, "decision", ("p", None), ("agent", "active"), live);
    for seq in 8..12 {
        memory_row(&conn, seq, "decision", ("p", None), ("user", "active"), live);
    }
    let r = lab.run();
    assert!(!r.text().contains("[warn] item count:"), "{}", r.text());
    // the second live agent decision of p reaches the threshold
    memory_row(&conn, 13, "decision", ("p", None), ("agent", "active"), live);
    drop(conn);
    // SQLite's own -wal and -shm of the read-only open (doctor's integrity check) are not the warning's doing
    let names = |p: &Path| std::fs::read_dir(p).unwrap().map(|e| e.unwrap().file_name()).filter(|n| !n.to_string_lossy().starts_with("membaton.db-")).collect::<std::collections::BTreeSet<_>>();
    let before = (names(lab.h.path()), std::fs::metadata(&db_path).unwrap().modified().unwrap(), std::fs::metadata(&db_path).unwrap().len());
    let r = lab.run();
    assert!(!r.text().contains("checkpoint count"), "{}", r.text());
    assert!(has(&r, "[warn] item count:", "2") && has(&r, "[warn] item count:", "limits.warn_decisions_per_project"), "{}", r.text());
    assert_eq!(r.errors, 0, "{}", r.text());
    let after = (names(lab.h.path()), std::fs::metadata(&db_path).unwrap().modified().unwrap(), std::fs::metadata(&db_path).unwrap().len());
    assert_eq!(before, after, "a warning writes and deletes nothing");
}

/// A row of an item (0034 spec 9): `kind` of project `p`, with or without search words and naming the other side of a conflict.
fn item_row(c: &rusqlite::Connection, seq: i64, kind: &str, (project, trust, state): (&str, &str, &str), expires: i64, words: bool, conflict: Option<i64>) -> i64 {
    c.execute(
        "INSERT INTO memory(seq, project_id, kind, topic_key, title, body, norm_text, fts_text, trust, state, revision, chain_created_ms,
           host, occurred_ms, verified_ms, created_ms, expires_ms, standing, words, aside, conflict_id)
         VALUES (?1, ?2, ?3, CASE WHEN ?3 IN ('decision','preference') THEN 'SECRET-TOPIC-' || ?1 END, 'SECRET-TITLE', 'SECRET-BODY', '', '', ?4, ?5, 1, 0,
           'codex', 0, 0, 0, ?6, ?3 = 'preference', ?7, ?8 IS NOT NULL, ?8)",
        rusqlite::params![seq, project, kind, trust, state, expires, words.then_some("SECRET-WORDS"), conflict],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// 0034 spec 9: one line over the live items of all projects, by kind, without search words and in conflict as reads work it out.
#[test]
fn the_knowledge_line_counts_live_items_by_kind_without_words_and_conflicted_and_shows_no_text() {
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let line = |lab: &Lab| {
        let r = lab.run();
        assert!(!r.text().contains("SECRET"), "{}", r.text());
        r.lines.iter().filter(|l| l.split(": ").next().is_some_and(|h| h.ends_with(" knowledge"))).cloned().collect::<Vec<_>>()
    };
    assert_eq!(line(&lab), ["[ok] knowledge: no live items"]);
    let now = membaton::auth::now_ms();
    let (live, dead) = (now + 86_400_000, now - 1000);
    let p = ("p", "agent", "active");
    memory_row(&conn, 1, "checkpoint", ("p", Some("w1")), ("agent", "active"), live);
    item_row(&conn, 2, "fact", ("p", "agent", "superseded"), live, false, None);
    let expired = item_row(&conn, 3, "fact", p, dead, false, None);
    assert_eq!(line(&lab), ["[ok] knowledge: no live items"], "a checkpoint, a superseded and an expired row are no live item");
    let d = item_row(&conn, 4, "decision", p, live, false, None);
    item_row(&conn, 5, "decision", ("p", "user", "active"), live, true, None);
    item_row(&conn, 6, "fact", ("q", "agent", "active"), live, true, None);
    // stored beside the active item: conflicted while that item is active and unexpired
    item_row(&conn, 7, "fact", p, live, false, Some(d));
    item_row(&conn, 8, "lesson", p, live, false, Some(expired));
    // two rows naming each other are two conflicted items
    let a = item_row(&conn, 9, "lesson", p, live, false, None);
    let b = item_row(&conn, 10, "lesson", p, live, false, Some(a));
    conn.execute("UPDATE memory SET conflict_id = ?2 WHERE id = ?1", [a, b]).unwrap();
    item_row(&conn, 11, "preference", p, live, false, None);
    assert_eq!(line(&lab), ["[ok] knowledge: 8 live items: decision 2, fact 2, lesson 3, preference 1; 6 without search words (75%); 3 conflicted"]);
}

/// 0034 spec 9: `limits.warn_decisions_per_project` counts the live agent items of every kind; a checkpoint is no item.
#[test]
fn the_live_item_count_warns_over_every_kind_of_agent_item() {
    let lab = Lab::good();
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "limits": {"warn_decisions_per_project": 5}}).to_string()).unwrap();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let live = membaton::auth::now_ms() + 86_400_000;
    memory_row(&conn, 1, "checkpoint", ("p", Some("w1")), ("agent", "active"), live);
    for (seq, kind) in [(2, "decision"), (3, "fact"), (4, "lesson"), (5, "reference")] {
        item_row(&conn, seq, kind, ("p", "agent", "active"), live, false, None);
    }
    item_row(&conn, 6, "fact", ("p", "user", "active"), live, false, None);
    let warns = |lab: &Lab| lab.run().lines.into_iter().find(|l| l.starts_with("[warn] item count:"));
    assert_eq!(warns(&lab), None, "four agent items");
    item_row(&conn, 7, "preference", ("p", "agent", "active"), live, false, None);
    assert_eq!(warns(&lab).as_deref(), Some("[warn] item count: 5 live agent items in p (warning at 5, `limits.warn_decisions_per_project`); nothing is deleted or stopped at this size"));
}

/// Both item reads walk the partial index of the active items, so no checkpoint row or body is scanned, however many there are.
#[test]
fn the_item_reads_of_doctor_walk_the_item_index_at_10000_items() {
    let dir = TempDir::new("doctor-item-plan");
    let conn = membaton::db::open(&dir.path().join("m.db")).unwrap();
    conn.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
         INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms,
           host, occurred_ms, verified_ms, created_ms, expires_ms)
         SELECT i, 'p', CASE WHEN i > 10000 THEN 'w' END, CASE WHEN i > 10000 THEN 'checkpoint' ELSE 'fact' END, 't' || i, 'b', '', '', 'agent', 1, 0,
           'codex', 0, 0, 0, 9000000000000 FROM n",
    )
    .unwrap();
    let plan = |sql: &str, args: &[&dyn rusqlite::ToSql]| {
        let mut st = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        st.query_map(args, |x| x.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>()
    };
    for p in [plan(doctor::KNOWLEDGE_SQL, &[&0]), plan(doctor::ITEM_COUNTS_SQL, &[&0, &1000, &6])] {
        assert!(p.iter().any(|l| l.contains("USING INDEX item_title")), "{p:?}");
        // the one other reach into the table is the conflict's other side, by its id
        assert!(p.iter().filter(|l| l.starts_with("SCAN m") || l.starts_with("SEARCH o")).all(|l| l.contains("item_title") || l.contains("INTEGER PRIMARY KEY")), "{p:?}");
    }
}

/// 0018 spec 7: the database and its WAL, logical sizes together, warn at or above `limits.warn_database_mib`; a missing WAL is zero.
#[test]
fn the_database_size_warns_at_and_above_the_configured_boundary() {
    let lab = Lab::good();
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "limits": {"warn_database_mib": 1}}).to_string()).unwrap();
    let db_path = lab.h.path().join("membaton.db");
    drop(membaton::db::open(&db_path).unwrap());
    assert!(!lab.h.path().join("membaton.db-wal").exists(), "a closed database leaves no WAL: the missing WAL counts zero");
    let size = |n: u64| std::fs::OpenOptions::new().write(true).open(&db_path).unwrap().set_len(n).unwrap();
    const MIB: u64 = 1024 * 1024;
    size(MIB - 1);
    let r = lab.run();
    assert!(has(&r, "[ok] database size:", "1 MiB") && !r.text().contains("[warn] database size:"), "just below: {}", r.text());
    for n in [MIB, MIB + 1] {
        size(n);
        let r = lab.run();
        assert!(has(&r, "[warn] database size:", "limits.warn_database_mib"), "{n}: {}", r.text());
    }
}

/// 0018 spec 7: the database and the WAL count together, a missing WAL as zero, and a file that cannot be measured is reported unknown.
#[test]
fn the_wal_counts_with_the_database_and_an_unmeasurable_file_is_unknown() {
    let lab = Lab::good();
    let settings = lab.h.path().join("settings.json");
    std::fs::write(&settings, json!({"daemon": {"port": lab.h.port}, "limits": {"warn_database_mib": 1}}).to_string()).unwrap();
    let before = std::fs::read(&settings).unwrap();
    let db_path = lab.h.path().join("membaton.db");
    drop(membaton::db::open(&db_path).unwrap());
    const MIB: u64 = 1024 * 1024;
    let main = std::fs::metadata(&db_path).unwrap().len();
    let wal = lab.h.path().join("membaton.db-wal");
    // the database alone is below, the WAL brings the sum exactly to the boundary, one more byte is above
    for (log, warn) in [(MIB - main - 1, false), (MIB - main, true), (MIB - main + 1, true)] {
        std::fs::write(&wal, vec![0u8; log as usize]).unwrap();
        let r = lab.run();
        assert_eq!(has(&r, "[warn] database size:", &format!("WAL {log}")), warn, "WAL {log}: {}", r.text());
        assert_eq!(has(&r, "[ok] database size:", &format!("WAL {log}")), !warn, "WAL {log}: {}", r.text());
    }
    // a WAL that is not a file cannot be measured
    std::fs::remove_file(&wal).unwrap();
    std::fs::create_dir(&wal).unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] database size:", "unknown"), "{}", r.text());
    assert_eq!(std::fs::read(&settings).unwrap(), before, "doctor never changes the settings");
}

/// 0018 spec 7: reached calls and known tokens by backend, today and over the last 7 UTC days, with unknown tokens counted apart.
#[test]
fn the_usage_line_counts_reached_calls_by_backend_with_known_and_unknown_tokens() {
    let _zone = common::utc_labels();
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let today = now - now.rem_euclid(86_400_000);
    let call = |at: i64, backend: &str, latency: Option<i64>, i: Option<i64>, o: Option<i64>| {
        conn.execute("INSERT INTO summary_log(at_ms, backend, outcome, in_tokens, out_tokens, latency_ms) VALUES (?1, ?2, 'written', ?3, ?4, ?5)", rusqlite::params![at, backend, i, o, latency]).unwrap();
    };
    call(today + 1, "codex", Some(5), Some(100), Some(10));
    call(today + 2, "codex", Some(5), None, None);
    call(today + 3, "claude", Some(5), Some(7), Some(3));
    call(today + 4, "codex", None, Some(999), Some(999)); // reached no backend
    call(today + 5, "codex", Some(5), Some(20), None); // only the output tokens are unknown
    call(today - 3 * 86_400_000, "codex", Some(5), Some(50), Some(5)); // inside the 7 days
    call(today - 7 * 86_400_000, "codex", Some(5), Some(1000), Some(1000)); // outside them
    let r = lab.run();
    let line = r.lines.iter().find(|l| l.starts_with("[ok] summarizer usage:")).unwrap_or_else(|| panic!("{}", r.text())).clone();
    // 0065 spec 6: what a backend says of the parts of its tokens, the cut answers and Codex's long ones
    conn.execute_batch(&format!("DELETE FROM summary_log;
        INSERT INTO summary_log(at_ms, backend, outcome, in_tokens, out_tokens, latency_ms, reasoning_tokens, cached_tokens, written_tokens) VALUES
          ({0}, 'openai', 'cut', 900, 8000, 5, 7900, 800, 0), ({0}, 'openai', 'written', 900, 300, 5, 200, 800, NULL),
          ({0}, 'codex', 'written', 100, 8001, 5, 7000, NULL, NULL), ({0}, 'codex', 'written', 100, 8000, 5, 1, NULL, NULL)", today + 1)).unwrap();
    let parts = lab.run().text();
    assert!(parts.contains("openai 2 calls, 1800 input and 8300 output tokens known (1600 of the input from a cache, 0 written to a cache, 8100 of the output reasoning), 0 with unknown tokens, 1 cut at summarizer.max_output_tokens"), "{parts}");
    assert!(parts.contains("codex 2 calls, 200 input and 16001 output tokens known (7001 of the output reasoning), 0 with unknown tokens, 1 longer than summarizer.max_output_tokens, which Codex does not take"), "{parts}");
    assert!(line.contains("today: claude 1 calls, 7 input and 3 output tokens known, 0 with unknown tokens; codex 3 calls, 120 input and 10 output tokens known, 2 with unknown tokens."), "{line}");
    assert!(line.contains("Last 7 calendar dates (UTC): claude 1 calls, 7 input and 3 output tokens known, 0 with unknown tokens; codex 4 calls, 170 input and 15 output tokens known, 2 with unknown tokens"), "{line}");
}

/// 0018 spec 7 as 0022 and 0028 amend it: pending and delayed counts, the oldest wait, the next retry, policy holds, open circuits and usage pauses
/// (no count of a retry that waits on a removed checkpoint: that outcome is retired); never text, and no wording of a stale wait, a refused input, a
/// blocked source or "eligible again".
#[test]
fn source_gone_runs_of_the_last_7_days_are_counted_only_when_there_are_some() {
    let lab = Lab::good();
    let line = |n: i64| format!("{n} runs ended source_gone in the last 7 days (a source was forgotten during a run; the session retries later)");
    let add = |dt: i64, o: &str| {
        let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
        conn.execute("INSERT INTO summary_log(at_ms, outcome) VALUES (?1, ?2)", rusqlite::params![membaton::auth::now_ms() - dt, o]).unwrap();
    };
    add(8 * 86_400_000, "source_gone");
    add(1000, "written");
    let r = lab.run();
    assert!(!r.text().contains("source_gone"), "none at 0, the 8-day-old row not counted: {}", r.text());
    add(3_600_000, "source_gone");
    add(6 * 86_400_000, "source_gone");
    let r = lab.run();
    assert!(has(&r, "[warn] summarizer:", &line(2)), "{}", r.text());
}

#[test]
fn the_waits_line_counts_pending_delayed_policy_holds_removed_checkpoints_circuits_and_pauses() {
    let lab = Lab::good();
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "summarizer": {"backends": ["codex"]}}).to_string()).unwrap();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let line = |lab: &Lab| lab.run().lines.iter().find(|l| l.contains("summarizer waits:")).cloned().unwrap_or_default();
    assert!(line(&lab).starts_with("[ok] summarizer waits: 0 pending (none), 0 delayed (next retry none)") && !line(&lab).contains("daily setting"), "{}", line(&lab));
    let ses = |sid: &str, extra: &str| {
        conn.execute(
            &format!("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex', '{sid}', 'w', 'p', 'c', 0, 0, 0, 0)"),
            [],
        )
        .unwrap();
        conn.execute(&format!("UPDATE session SET {extra} WHERE session_id='{sid}'"), []).unwrap();
    };
    ses("a", &format!("pending_ms={}", now - 120 * 60_000));
    ses("b", &format!("pending_ms={}, retry_ms={}, retry_reason='transient'", now - 5 * 60_000, now + 30 * 60_000));
    ses("c", &format!("pending_ms={}, retry_ms={}, retry_reason='source_gone'", now - 5 * 60_000, now + 90 * 60_000));
    ses("d", &format!("pending_ms={}, hold_reason='policy'", now - 5 * 60_000));
    ses("e", &format!("pending_ms={}, hold_reason='input'", now - 5 * 60_000));
    ses("f", &format!("retry_ms={}, retry_reason='transient'", now - 1000)); // a retry time in the past is not delayed
    conn.execute("INSERT INTO meta(k, v) VALUES ('summary_breaker_codex', ?1), ('summary_breaker_claude', ?2), ('summary_limit_until_codex', ?3)", rusqlite::params![
        json!({"streak": 3, "stage": 1, "until": now + 600_000, "reason": "transient"}).to_string(),
        json!({"streak": 1, "stage": 0, "until": 0, "reason": ""}).to_string(), // closed
        (now + 3_600_000).to_string(),
    ])
    .unwrap();
    let l = line(&lab);
    assert!(l.starts_with("[warn] summarizer waits: 5 pending (oldest 12"), "{l}");
    assert!(l.contains(", 2 delayed (next retry ") && l.contains("; policy holds: 1; 1 retrying after a removed checkpoint;"), "{l}");
    assert!(l.contains("open circuits: codex until ") && !l.contains("claude until ") && l.contains("usage pauses: codex until "), "{l}");
    for gone in ["held input", "refused", "missing source", "eligible again", "stale"] {
        assert!(!l.contains(gone), "{gone}: {l}");
    }
}

/// 0022 spec section 6: a session that an older version blocked (its retry reason) is an ordinary delay now; no source is statted and no
/// wording of "eligible again" remains. The doctor only reads.
#[test]
fn the_waits_line_counts_every_future_retry_as_delayed_whatever_its_stored_reason_and_reads_no_source() {
    let lab = Lab::good();
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "summarizer": {"daily_calls": 0}}).to_string()).unwrap();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    for n in 0..201 {
        conn.execute(
            "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, pending_ms, transcript_path, retry_ms, retry_reason)
             VALUES ('codex', ?1, 'w', 'p', 'c', 0, 0, 0, 0, ?2, 'PAYLOAD-nowhere.jsonl', ?3, 'format_unknown')",
            rusqlite::params![format!("S{n:03}"), now - 60_000, now + 3_600_000 + n * 60_000],
        )
        .unwrap();
    }
    let dump = || -> String {
        conn.prepare("SELECT json_array(retry_ms, retry_reason, pending_ms, summary_offset, wait_id) FROM session UNION ALL SELECT CAST(count(*) AS TEXT) FROM summary_log")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .join("|")
    };
    let before = dump();
    let l = lab.run().lines.iter().find(|l| l.contains("summarizer waits:")).cloned().unwrap_or_default();
    assert!(l.contains("201 pending (") && l.contains(", 201 delayed (next retry "), "{l}");
    for gone in ["eligible again", "missing source", "held input", "PAYLOAD", ".jsonl"] {
        assert!(!l.contains(gone), "{gone}: {l}");
    }
    assert_eq!(dump(), before, "doctor only reads");
}

/// 0022 spec section 6 (Doctor): the turns dropped for age and the malformed skips of the last 7 days, from the ledger, in fixed words; a failed
/// read is unknown, never a zero.
#[test]
fn the_turn_line_sums_dropped_turns_and_counts_malformed_skips_of_the_last_7_days_and_unknown_on_a_failed_read() {
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let day = 86_400_000;
    let line = |lab: &Lab| lab.run().lines.iter().find(|l| l.contains("summarizer turns:")).cloned().unwrap_or_default();
    assert_eq!(line(&lab), "[ok] summarizer turns: In the last 7 days, 0 turns expired and 0 summaries were skipped after repeated input or response errors.", "{}", line(&lab));
    let row = |at: i64, outcome: &str, dropped: Option<i64>| {
        conn.execute("INSERT INTO summary_log(at_ms, host, session_id, outcome, dropped_turns) VALUES (?1, 'codex', 'PAYLOAD-sid', ?2, ?3)", rusqlite::params![at, outcome, dropped]).unwrap();
    };
    row(now - 1000, "dropped_old", Some(5)); // one row counts its turns, not itself
    row(now - 6 * day, "dropped_old", Some(2));
    row(now - 8 * day, "dropped_old", Some(100)); // outside the 7 days
    row(now - 1000, "dropped_old", None); // a row without a count adds nothing
    row(now - 1000, "skipped_malformed", None);
    row(now - 2000, "skipped_malformed", None);
    row(now - 9 * day, "skipped_malformed", None);
    row(now - 1000, "written", None);
    let l = line(&lab);
    assert_eq!(l, "[ok] summarizer turns: In the last 7 days, 7 turns expired and 2 summaries were skipped after repeated input or response errors.", "{l}");
    assert!(!l.contains("PAYLOAD"));
    conn.execute_batch("DROP TABLE summary_log").unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] summarizer turns:", "unknown") && !r.text().contains("0 turns expired"), "{}", r.text());
}

/// The turn line reads right for one of each.
#[test]
fn the_turn_line_uses_the_singular_for_one_turn_and_one_summary() {
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    conn.execute("INSERT INTO summary_log(at_ms, host, session_id, outcome, dropped_turns) VALUES (?1, 'codex', 's', 'dropped_old', 1), (?1, 'codex', 's', 'skipped_malformed', NULL)", [now - 1000]).unwrap();
    let l = lab.run().lines.iter().find(|l| l.contains("summarizer turns:")).cloned().unwrap_or_default();
    assert_eq!(l, "[ok] summarizer turns: In the last 7 days, 1 turn expired and 1 summary was skipped after repeated input or response errors.", "{l}");
}

/// A hook.log of the given lines (private synthetic values only), written as the real writers do (\`hooklog::line\`).
fn log_with(lab: &Lab, lines: &[(&str, &str, &str)]) {
    let logs = lab.h.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let now = membaton::auth::now_ms();
    let text: String = lines.iter().enumerate().map(|(i, (host, what, cause))| membaton::hooklog::line(now - 10_000 + i as i64, host, what, cause)).collect();
    std::fs::write(logs.join("hook.log"), text).unwrap();
}

/// What the digest path writes for a consumed unknown record (\`digest::announce\`): the summarizer event with the label, once per session, label and reason.
const CONSUMED: &str = "format_unknown: a transcript record of kind PRIVATE-label-1 was consumed";

/// 0022 spec section 6 (Doctor): an unknown record is a consumed record that did not stop summarization, never a stopped run.
#[test]
fn a_consumed_unknown_record_entry_of_the_digest_path_is_reported_as_consumed_not_a_stopped_run() {
    let lab = Lab::good();
    log_with(&lab, &[("codex", "summarizer", CONSUMED)]);
    let r = lab.run();
    let l = r.lines.iter().find(|l| l.contains("format_unknown")).cloned().unwrap_or_default();
    assert!(l.starts_with("[warn] summarizer:") && l.contains("The parser consumed unknown records without stopping summaries. Recent format_unknown entries (one per session, label and reason) = 1."), "{l}");
    assert!(!l.contains("no known record") && !l.contains("run(s)") && !l.contains("stopped run") && !l.contains("PRIVATE"), "{l}");
}

/// 0036 spec section 6: a consumed lineage record adds the sentence about memory off, whatever its reason; no other kind does, and no label is shown.
#[test]
fn a_consumed_lineage_record_adds_the_memory_off_sentence_and_no_other_kind_does() {
    const SENTENCE: &str = "A session that continues one with memory off may have stayed on.";
    let consumed = |label: &str| format!("format_unknown: a transcript record of kind {label} was consumed");
    for (label, warns) in [
        ("derived-from (repeated key)", true),
        ("derived-from (field v)", true),
        ("derived-from", true),
        ("derived-from-later (type)", false),
        ("event_msg:derived-from (event)", false),
        ("PRIVATE-label (type)", false),
    ] {
        let lab = Lab::good();
        log_with(&lab, &[("claude", "summarizer", &consumed(label))]);
        let r = lab.run();
        assert!(has(&r, "[warn] summarizer:", "Recent format_unknown entries (one per session, label and reason) = 1."), "{}", r.text());
        assert_eq!(r.text().contains(SENTENCE), warns, "{label}: {}", r.text());
        assert!(!r.text().contains("derived-from") && !r.text().contains("PRIVATE"), "{}", r.text());
    }
}

/// The lines that merely contain the word are not consumed records: a strict evidence failure (\`quote format_unknown\`, still a quote failure), the
/// wait line of the writer before 0022 (nothing was consumed then) and an unrelated summarizer line.
#[test]
fn quote_failures_pre_upgrade_waits_and_unrelated_lines_are_not_consumed_records() {
    let lab = Lab::good();
    log_with(&lab, &[
        ("claude", "quote", "format_unknown"),
        ("codex", "summarizer", "format_unknown: more than 64 KiB of unknown records wait"),
        ("codex", "summarizer", "check failed: database error: PRIVATE-detail"),
        ("codex", "hook", "format_unknown"),
    ]);
    let r = lab.run();
    assert!(!r.text().contains("consumed unknown records") && !r.text().contains("Recent format_unknown entries"), "{}", r.text());
    assert!(has(&r, "[warn] standing decisions:", "quote checks failed in the recent log: format_unknown 1"), "the quote failure still counts: {}", r.text());
    assert!(!r.text().contains("PRIVATE"), "{}", r.text());
}

/// A mixed tail counts only the digest path's own entries, each label and reason's entry once per session, and shows no label.
#[test]
fn a_mixed_log_tail_counts_only_the_digest_events_and_leaks_no_label() {
    let lab = Lab::good();
    log_with(&lab, &[
        ("codex", "summarizer", CONSUMED),
        ("claude", "quote", "format_unknown"),
        ("claude", "summarizer", "format_unknown: a transcript record of kind PRIVATE-label-2 was consumed"),
        ("codex", "summarizer", "format_unknown: more than 64 KiB of unknown records wait"),
        ("codex", "summarizer", "something else"),
    ]);
    let r = lab.run();
    assert!(has(&r, "[warn] summarizer:", "Recent format_unknown entries (one per session, label and reason) = 2."), "{}", r.text());
    assert!(has(&r, "[warn] standing decisions:", "format_unknown 1"), "{}", r.text());
    assert!(!r.text().contains("PRIVATE"), "{}", r.text());
}

/// 0018 spec 7 at the default threshold (1,000 live agent items in a project): just below, at and above, on rows of the real schema;
/// 10,001 legacy checkpoints in a worktree draw no warning.
#[test]
fn the_default_warning_threshold_is_1000_agent_decisions_and_legacy_checkpoints_are_not_counted() {
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let live = membaton::auth::now_ms() + 86_400_000;
    let fill = |kind: &str, from: i64, to: i64| {
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT ?1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
             INSERT INTO memory(seq, project_id, worktree_id, kind, topic_key, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, occurred_ms, verified_ms, created_ms, expires_ms)
             SELECT i, 'p', CASE ?3 WHEN 'checkpoint' THEN 'w1' END, ?3, CASE ?3 WHEN 'decision' THEN 'topic' || i END, 't', '{}', '', '', 'agent', 1, 0, 'codex', 0, ?4, 0, ?4 FROM n",
            rusqlite::params![from, to, kind, live],
        )
        .unwrap();
    };
    let warns = |lab: &Lab| {
        let r = lab.run();
        assert!(!r.text().contains("checkpoint count"), "{}", r.text());
        r.lines.iter().find(|l| l.starts_with("[warn] item count:")).cloned()
    };
    fill("checkpoint", 1, 10_001);
    fill("decision", 100_000, 100_998);
    assert_eq!(warns(&lab), None, "999 decisions");
    fill("decision", 100_999, 100_999);
    let d = warns(&lab);
    assert!(d.is_some_and(|l| l.contains("1000 live agent items") && l.contains("(warning at 1000,")), "at 1,000");
    fill("decision", 101_000, 101_000);
    let d = warns(&lab);
    assert!(d.is_some_and(|l| l.contains("1001 live agent items")), "above");
}

/// A read that fails is reported unknown, never as an empty list, a zero or a pass.
#[test]
fn a_failed_read_is_reported_unknown_never_as_zero_or_none() {
    let lab = Lab::good();
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "limits": {"warn_decisions_per_project": 1}}).to_string()).unwrap();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let live = membaton::auth::now_ms() + 86_400_000;
    memory_row(&conn, 2, "decision", ("p", None), ("agent", "active"), live);
    // the sessions cannot be read: the waits line says so instead of showing zero pending
    conn.execute_batch("DROP TABLE session").unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] summarizer waits:", "unknown") && !r.text().contains("[ok] summarizer waits:"), "{}", r.text());
    // the scope names cannot be read: the count warnings still say that a threshold was reached or that they cannot tell
    conn.execute_batch("DROP TABLE scope").unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] item count:", "unknown"), "{}", r.text());
}

/// 0017 P5: the standing lines hold counts, ids, dates and stored paths only.
mod standing_lines {
    use super::*;
    use common::{D, H, T0};
    use membaton::settings::Settings;
    use rusqlite::Connection;

    fn conn() -> (TempDir, Connection) {
        let d = TempDir::new("doctor-standing");
        let c = membaton::db::open(&d.path().join("m.db")).unwrap();
        (d, c)
    }

    fn std_row(c: &Connection, project: &str, seq: i64, title: &str) -> i64 {
        let id = common::insert_decision(c, project, seq, &format!("t{seq}"), title, "BODY-SECRET", T0 + 253_402_300_799_999 - T0);
        c.execute("UPDATE memory SET standing = 1, trust = 'user' WHERE id = ?1", [id]).unwrap();
        id
    }

    fn lines(c: &Connection, s: &Settings) -> Vec<String> {
        let mut r = Report::default();
        doctor::standing(c, T0, s, &mut r);
        r.lines
    }

    #[test]
    fn limits_and_flags_are_counted_with_ids_dates_and_paths_and_no_text() {
        let (_d, c) = conn();
        let mut s = Settings { standing_per_project: 3, ..Settings::default() };
        assert!(lines(&c, &s).is_empty(), "nothing standing, nothing printed");
        let ids: Vec<i64> = (1..=3).map(|i| std_row(&c, "p", i, &format!("SECRET-TITLE-{i}"))).collect();
        std_row(&c, "q", 10, "SECRET-TITLE-Q");
        for i in 0..8 {
            c.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, 'p', ?2, 'added', ?3)", rusqlite::params![i + 1, ids[0], T0 - i]).unwrap();
        }
        let out = lines(&c, &s);
        assert_eq!(out, ["[warn] standing decisions: 4 live in 2 project(s); 1 at limits.standing_per_project (3); 0 at limits.standing_per_project_window (30 new or restored in the window); no per-session promotion limit"]);
        s.standing_per_project_window = 8;
        assert!(lines(&c, &s)[0].contains("1 at limits.standing_per_project_window (8"), "{:?}", lines(&c, &s));
        // one decision with age, drift in two worktrees and a conflict; one with a conflict only; the conflict details are digests
        c.execute(
            "INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES
               (?1, 'drift', 'w1', ?2, 'src/b.rs'), (?1, 'drift', 'w2', ?2, 'src/a.rs'), (?1, 'age', '', ?2, 'AGE-DETAIL-SECRET'), (?1, 'conflict', '', ?2, 'DIGEST-SECRET-0123'),
               (?3, 'conflict', '', ?4, 'DIGEST-SECRET-4567')",
            rusqlite::params![ids[0], T0 - 2 * D, ids[1], T0 - D],
        )
        .unwrap();
        let out = lines(&c, &s);
        assert_eq!(out.len(), 2);
        let (d1, d2) = (membaton::inject::ymd(T0 - 2 * D), membaton::inject::ymd(T0 - D));
        let want = format!(
            "[warn] standing decisions: 2 flagged to re-verify; by reason: age 1, conflict 2, drift 1; re-verify each with decision_upsert (only a verified user withdrawal retires a standing decision), then open one with `membaton show <id>` in its project. {a} (age since {d1}), {a} (conflict since {d1}), {a} (drift since {d1}, src/b.rs), {b} (conflict since {d2})",
            a = ids[0], b = ids[1]
        );
        assert_eq!(out[1], want, "a row with several kinds counts once; a drift in two worktrees is one example, the flag row of the lower worktree id (w1: src/b.rs)");
        assert!(!out.join("\n").contains("SECRET"));
        // 7 (decision, kind) pairs, 5 shown: the exact number left out is of pairs
        for (i, id) in ids.iter().enumerate().skip(2) {
            for kind in ["age", "conflict", "drift"] {
                c.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, ?2, '', ?3, 'x')", rusqlite::params![id, kind, T0 - 3 * D + i as i64]).unwrap();
            }
        }
        let more = lines(&c, &s)[1].clone();
        assert!(more.starts_with("[warn] standing decisions: 3 flagged to re-verify; by reason: age 2, conflict 3, drift 2;") && more.ends_with("; +2 more flags"), "{more}");
        // a retired or superseded row's flags are not counted
        c.execute("UPDATE memory SET state = 'superseded' WHERE id IN (?1, ?2)", rusqlite::params![ids[0], ids[2]]).unwrap();
        assert!(lines(&c, &s)[1].contains("1 flagged to re-verify; by reason: conflict 1;"), "{:?}", lines(&c, &s));
    }

    /// A live preference is standing: it is counted against the limit as the admission counts it, and its flag is named (0034 spec 9).
    #[test]
    fn a_preference_is_counted_and_flagged_as_a_standing_decision_is() {
        let (_d, c) = conn();
        let s = Settings { standing_per_project: 2, ..Settings::default() };
        std_row(&c, "p", 1, "SECRET-TITLE-1");
        let pref = std_row(&c, "p", 2, "SECRET-TITLE-2");
        c.execute("UPDATE memory SET kind = 'preference' WHERE id = ?1", [pref]).unwrap();
        c.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'conflict', '', ?2, 'DIGEST-SECRET')", rusqlite::params![pref, T0 - D]).unwrap();
        let out = lines(&c, &s);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(out[0].starts_with("[warn] standing decisions: 2 live in 1 project(s); 1 at limits.standing_per_project (2);"), "{}", out[0]);
        assert!(out[1].starts_with("[warn] standing decisions: 1 flagged to re-verify; by reason: conflict 1;"), "{}", out[1]);
        assert!(out[1].ends_with(&format!("{pref} (conflict since {})", membaton::inject::ymd(T0 - D))), "{}", out[1]);
    }

    #[test]
    fn a_drift_example_pairs_the_date_and_path_of_one_flag_row_in_reversed_lexical_order() {
        let (_d, c) = conn();
        let id = std_row(&c, "p", 1, "T");
        // the older flag belongs to the worktree 'a-w' and the path z.rs; the newer one to 'z-w' and a.rs
        c.execute(
            "INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'drift', 'a-w', ?2, 'src/z.rs'), (?1, 'drift', 'z-w', ?3, 'src/a.rs')",
            rusqlite::params![id, T0 - 3 * D, T0 - D],
        )
        .unwrap();
        let out = lines(&c, &Settings::default());
        let line = out.iter().find(|l| l.contains("flagged to re-verify")).unwrap();
        assert!(line.contains(&format!("{id} (drift since {}, src/z.rs)", membaton::inject::ymd(T0 - 3 * D))), "{line}");
        assert!(!line.contains("src/a.rs"), "one example, one flag row: {line}");
        // the same earliest time in two worktrees: the lower worktree id decides, as the path with it
        c.execute("UPDATE decision_flag SET at_ms = ?1", [T0 - D]).unwrap();
        let out = lines(&c, &Settings::default());
        assert!(out.iter().any(|l| l.contains(&format!("{id} (drift since {}, src/z.rs)", membaton::inject::ymd(T0 - D)))), "{out:?}");
    }

    #[test]
    fn the_per_session_limit_the_invalid_policy_and_a_clock_jump_follow_the_admission() {
        let (_d, c) = conn();
        let ids: Vec<i64> = (1..=2).map(|i| std_row(&c, "p", i, "T")).collect();
        let mut s = Settings::default();
        // off: nothing extra; a limit: the sessions at it
        assert!(lines(&c, &s)[0].starts_with("[ok] standing decisions: 2 live") && lines(&c, &s)[0].ends_with("no per-session promotion limit"));
        s.standing_per_session = membaton::settings::Cap::Limit(2);
        c.execute("INSERT INTO session(host, session_id, project_id, worktree_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, standing_promotions) VALUES ('claude', 'a', 'p', 'w', '', 0, 0, 0, 0, 2), ('claude', 'b', 'p', 'w', '', 0, 0, 0, 0, 1)", []).unwrap();
        assert_eq!(lines(&c, &s), ["[warn] standing decisions: 2 live in 1 project(s); 0 at limits.standing_per_project (30); 0 at limits.standing_per_project_window (30 new or restored in the window); 1 session(s) at limits.standing_per_session (2 promotions)"]);
        s.standing_per_session = membaton::settings::Cap::Invalid;
        assert!(lines(&c, &s)[0].starts_with("[warn]") && lines(&c, &s)[0].contains("limits.standing_per_session is invalid, so promotions to standing are blocked"));
        s.standing_per_session = membaton::settings::Cap::Off;
        s.standing_policy_invalid = true;
        assert!(lines(&c, &s)[0].ends_with("so promotions to standing and restores of retired standing decisions are blocked (edits of live standing decisions are not)"), "{:?}", lines(&c, &s));
        s.standing_policy_invalid = false;
        // the window cutoff is the admission's: with the clock held far from the high-water mark it is the earlier of the two
        s.standing_per_project_window = 2;
        for (i, at) in [T0 - H, T0 - 2 * H].into_iter().enumerate() {
            c.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, 'p', ?2, 'added', ?3)", rusqlite::params![i as i64 + 1, ids[0], at]).unwrap();
        }
        let busy = |c: &Connection, s: &Settings, now: i64| {
            let mut r = Report::default();
            doctor::standing(c, now, s, &mut r);
            r.lines[0].contains(&format!("1 at limits.standing_per_project_window ({} ", s.standing_per_project_window))
        };
        assert!(busy(&c, &s, T0), "no clock recorded: the wall clock");
        c.execute("INSERT INTO meta(k, v) VALUES ('high_water_ms', ?1)", [T0.to_string()]).unwrap();
        assert!(busy(&c, &s, T0 + H), "near the high-water mark: the wall clock");
        assert!(!busy(&c, &s, T0 + 23 * H), "23 hours on both events (1 and 2 hours before) are out of the 24h window");
        // wall clock days ahead and the jump not accepted: the window ends at the high-water mark, as in the admission
        c.execute("INSERT INTO meta(k, v) VALUES ('jump_since_ms', ?1)", [(T0 + 3 * D).to_string()]).unwrap();
        assert!(busy(&c, &s, T0 + 3 * D), "a pending jump never moves the cutoff past the high-water mark");
        // wall clock days behind: the wall clock is the earlier of the two, so older events count again
        s.standing_per_project_window = 4;
        for (i, at) in [T0 - 2 * D, T0 - 2 * D - 1].into_iter().enumerate() {
            c.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, 'p', ?2, 'added', ?3)", rusqlite::params![i as i64 + 3, ids[0], at]).unwrap();
        }
        assert!(!busy(&c, &s, T0), "at the high-water mark only the two recent events are in the window");
        assert!(busy(&c, &s, T0 - 3 * D + 2 * H), "behind the mark the window is cut from the earlier wall clock");
    }

    #[test]
    fn failed_quote_checks_are_counted_per_fixed_code_from_the_recent_log_only() {
        let lab = Lab::good();
        let logs = lab.h.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let now = membaton::auth::now_ms();
        let mut text = String::new();
        for (ago, host, code) in [(0, "claude", "too_short"), (1000, "codex", "too_short"), (2000, "claude", "unbound"), (9 * D, "claude", "not_found"), (0, "claude", "SECRET-CODE")] {
            text.push_str(&membaton::hooklog::line(now - ago, host, "quote", code));
        }
        text.push_str(&membaton::hooklog::line(now, "claude", "other", "too_short"));
        std::fs::write(logs.join("hook.log"), text).unwrap();
        let r = lab.run();
        let line: Vec<&String> = r.lines.iter().filter(|l| l.contains("quote checks failed")).collect();
        assert_eq!(line, ["[warn] standing decisions: quote checks failed in the recent log: unbound 1, too_short 2"], "{}", r.text());
        assert!(!r.text().contains("SECRET-CODE"));
        std::fs::remove_file(logs.join("hook.log")).unwrap();
        assert!(!lab.run().text().contains("quote checks failed"));
    }
}

/// 0017 spec 9: doctor counts the exact backups with their bytes and oldest, warns about forgotten text, shows the sizes of the
/// Codex diagnostic database and sandbox logs of MemBaton's own Codex home only, and changes nothing.
#[test]
fn backups_and_own_codex_logs_are_reported_without_changing_a_file() {
    let _zone = common::utc_labels();
    let lab = Lab::good();
    let home = lab.h.path().to_path_buf();
    let old = 1_700_000_000_000_i64;
    for (name, body) in [(format!("membaton.db.v7-{old}.bak"), "12345678"), (format!("membaton.db.v6-{}-1.bak", old + 5), "1234"), (format!("membaton.db.v7-{old}-0.bak"), "impostor"), ("MEMBATON.DB.v7-1.bak".into(), "impostor")] {
        std::fs::write(home.join(name), body).unwrap();
    }
    let own = home.join("state").join("codex-home");
    std::fs::create_dir_all(own.join(".sandbox")).unwrap();
    std::fs::write(own.join("logs_2.sqlite"), b"12345").unwrap();
    std::fs::write(own.join("logs_2.sqlite-wal"), b"123").unwrap();
    std::fs::write(own.join(".sandbox").join("sandbox.2026-01-02.log"), b"abcd").unwrap();
    std::fs::write(own.join(".sandbox").join("sandbox.log"), b"not a rotated log").unwrap();
    // the user's own Codex home (here the fallback home of the Ctx) is never read
    std::fs::create_dir_all(lab.codex_home.path().join(".sandbox")).unwrap();
    std::fs::write(lab.codex_home.path().join(".sandbox").join("sandbox.2026-01-02.log"), vec![b'x'; 5000]).unwrap();
    std::fs::write(lab.codex_home.path().join("logs_2.sqlite"), vec![b'x'; 7000]).unwrap();
    // each entry is opened for its metadata: a listing alone can carry a directory time NTFS has not refreshed yet
    let snapshot = |dirs: &[&Path]| -> Vec<(PathBuf, u64, std::time::SystemTime)> {
        let mut v = Vec::new();
        for d in dirs {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let m = std::fs::symlink_metadata(e.path()).unwrap();
                v.push((e.path(), m.len(), m.modified().unwrap()));
            }
        }
        v.sort();
        v
    };
    let dirs = [home.as_path(), own.as_path(), &own.join(".sandbox"), lab.codex_home.path(), &lab.codex_home.path().join(".sandbox")];
    let _settle = snapshot(&dirs);
    let before = snapshot(&dirs);
    let r = lab.run();
    assert_eq!(snapshot(&dirs), before, "doctor changes no file");
    assert!(has(&r, "[warn] backups:", "2 migration backups, 12 bytes, the oldest from 2023-11-14 22:13 UTC;"), "{}", r.text());
    assert!(has(&r, "[warn] backups:", "forgotten or purged") && has(&r, "[warn] backups:", "7d"), "{}", r.text());
    assert!(has(&r, "[ok] codex logs:", "diagnostic database 8 bytes in 2 files; 1 sandbox logs, 4 bytes"), "{}", r.text());
    let mine: String = r.lines.iter().filter(|l| l.contains("backups:") || l.contains("codex logs:")).cloned().collect::<Vec<_>>().join("\n");
    assert!(!mine.contains("impostor") && !mine.contains("membaton.db.v") && !mine.contains("sandbox.20") && !mine.contains(&home.to_string_lossy().into_owned()), "no name, content or path: {mine}");
    // output stays one line however many backups there are
    for i in 0..300 {
        std::fs::write(home.join(format!("membaton.db.v7-{}.bak", old + 10 + i)), b"x").unwrap();
    }
    let r = lab.run();
    assert_eq!(r.lines.iter().filter(|l| l.contains("backups:")).count(), 1);
    assert!(has(&r, "[warn] backups:", "302 migration backups, 312 bytes"), "{}", r.text());
}

/// 0041 spec 1.3: the key of a failed database check is why the backups are kept.
#[test]
fn doctor_says_that_a_failed_database_check_keeps_the_backups() {
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    assert!(!lab.run().text().contains("database check failed"));
    conn.execute("INSERT INTO meta(k, v) VALUES ('backup_check_failed', '1')", []).unwrap();
    let r = lab.run();
    let line = r.lines.iter().position(|l| l.contains("backups:")).unwrap();
    assert!(r.lines[line + 1].starts_with("[warn] backups: kept: the daemon's database check failed"), "after the line it explains\n{}", r.text());
}

/// A link on the way to the Codex home or its folders is never listed or followed, and is not reported as empty.
#[test]
fn a_link_in_the_codex_home_chain_is_reported_not_read() {
    let lab = Lab::good();
    let elsewhere = TempDir::new("doctor-elsewhere");
    std::fs::create_dir_all(elsewhere.path().join("codex-home").join(".sandbox")).unwrap();
    std::fs::write(elsewhere.path().join("codex-home").join("logs_2.sqlite"), b"12345").unwrap();
    std::fs::write(elsewhere.path().join("codex-home").join(".sandbox").join("sandbox.2026-01-02.log"), b"abcd").unwrap();
    let state = lab.h.path().join("state");
    let junction = |link: &Path, target: &Path| {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(made.status.success(), "a junction: {made:?}");
    };
    // the state parent is a link (the real one is set aside and put back)
    let aside = lab.h.path().join("state-aside");
    std::fs::rename(&state, &aside).unwrap();
    junction(&state, elsewhere.path());
    let r = lab.run();
    assert!(has(&r, "[warn] codex logs:", "a folder on the way is a link"), "{}", r.text());
    assert!(!r.text().contains("diagnostic database"), "{}", r.text());
    std::fs::remove_dir(&state).unwrap();
    std::fs::rename(&aside, &state).unwrap();
    // the Codex home is a plain folder and its .sandbox a link
    std::fs::create_dir_all(state.join("codex-home")).unwrap();
    std::fs::write(state.join("codex-home").join("logs_2.sqlite"), b"123").unwrap();
    junction(&state.join("codex-home").join(".sandbox"), &elsewhere.path().join("codex-home").join(".sandbox"));
    let r = lab.run();
    assert!(has(&r, "[warn] codex logs:", "a folder on the way is a link"), "{}", r.text());
    assert!(has(&r, "[warn] codex logs:", "diagnostic database 3 bytes in 1 files; 0 sandbox logs"), "the partial total is a warning\n{}", r.text());
    assert!(!r.text().contains("[ok] codex logs:"), "{}", r.text());
    std::fs::remove_dir(state.join("codex-home").join(".sandbox")).unwrap();
    // the MemBaton folder itself reached through a link above it
    assert!(elsewhere.path().join("codex-home").join(".sandbox").join("sandbox.2026-01-02.log").exists());
}

/// A Codex log measurement that left a file unverified is a warning, never an ok total; an unavailable backup folder keeps the
/// retention and privacy warning.
#[test]
fn an_incomplete_measurement_and_an_unavailable_backup_folder_are_warnings() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES};
    let lab = Lab::good();
    let own = lab.h.path().join("state").join("codex-home").join(".sandbox");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("sandbox.2026-01-02.log"), b"abcd").unwrap();
    let r = lab.run();
    assert!(has(&r, "[ok] codex logs:", "1 sandbox logs, 4 bytes"), "complete: ok\n{}", r.text());
    // a second name for the file, so it cannot be verified; and a name that is no possible date, which is not counted at all
    let outside = TempDir::new("doctor-outside");
    std::fs::write(outside.path().join("target"), b"0123456789").unwrap();
    std::fs::hard_link(outside.path().join("target"), own.join("sandbox.2026-01-08.log")).unwrap();
    std::fs::write(own.join("sandbox.2026-02-31.log"), b"not a date").unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] codex logs:", "1 sandbox logs, 4 bytes (plus 1 files that could not be verified") && has(&r, "[warn] codex logs:", "the count is incomplete"), "{}", r.text());
    assert!(!r.text().contains("[ok] codex logs:"), "{}", r.text());
    // the backup folder cannot be opened: not checked, never "no backups", and the warnings stay
    let _held = std::fs::OpenOptions::new().access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES).share_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(lab.h.path()).unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] backups:", "not checked: a folder on the way cannot be opened"), "{}", r.text());
    assert!(has(&r, "[warn] backups:", "forgotten or purged") && has(&r, "[warn] backups:", "7d"), "{}", r.text());
    assert!(!r.text().contains("[ok] backups:"), "{}", r.text());
}

/// The same suffix rule as the cleanup: the last name `reserve` can write counts, the first impossible one does not.
#[test]
fn doctor_counts_only_collision_suffixes_that_reserve_can_write() {
    let _zone = common::utc_labels();
    let lab = Lab::good();
    let ms = 1_700_000_000_000_i64;
    for (name, body) in [(format!("membaton.db.v7-{ms}-2147483647.bak"), "123"), (format!("membaton.db.v7-{ms}-2147483648.bak"), "impossible"), (format!("membaton.db.v7-{ms}-4294967295.bak"), "impossible")] {
        std::fs::write(lab.h.path().join(name), body).unwrap();
    }
    let r = lab.run();
    assert!(has(&r, "[warn] backups:", "1 migration backups, 3 bytes, the oldest from 2023-11-14 22:13 UTC;"), "{}", r.text());
}

// ---- 0017 P8e: one zone snapshot for the whole report, the calendar dates of the usage line ----

const H: i64 = 3_600_000;
const D: i64 = 24 * H;

/// +09:00 with the Korea label, as a fixed synthetic zone (no PC setting involved).
fn kst() -> membaton::localtime::Zone {
    membaton::localtime::Zone::synthetic("kst", true, |_| Some(9 * H))
}

fn usage_line(r: &Report) -> String {
    r.lines.iter().find(|l| l.starts_with("[ok] summarizer usage:")).cloned().unwrap_or_else(|| panic!("{}", r.text()))
}

fn put_call(conn: &rusqlite::Connection, at: i64, backend: &str) {
    conn.execute("INSERT INTO summary_log(at_ms, backend, outcome, latency_ms) VALUES (?1, ?2, 'written', 5)", rusqlite::params![at, backend]).unwrap();
}

#[test]
fn in_korea_the_usage_counts_local_dates_and_shows_the_offset_with_the_label() {
    let _zone = membaton::localtime::set_test_zone(kst());
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let today = (now + 9 * H).div_euclid(D) * D - 9 * H; // local midnight
    // two calls today (at its first millisecond and the next), one in the last millisecond of the date before
    put_call(&conn, today, "codex");
    put_call(&conn, today + 1, "codex");
    put_call(&conn, today - 1, "claude");
    let r = lab.run();
    let usage = usage_line(&r);
    assert!(usage.contains("today: codex 2 calls,") && usage.contains("Last 7 calendar dates (+09:00 KST): claude 1 calls,") && usage.contains("codex 2 calls"), "{usage}");
    assert!(!r.text().contains("summarizer calls:") && !r.text().contains("active daily window"), "the calls line and the window are gone: {}", r.text());
    assert_eq!(conn.query_row("SELECT count(*) FROM meta WHERE k='day_window'", [], |r| r.get::<_, i64>(0)).unwrap(), 0, "doctor writes nothing");
}

#[test]
fn with_the_zone_unavailable_the_usage_says_utc_for_the_same_calls() {
    let _zone = membaton::localtime::set_test_zone(membaton::localtime::Zone::Unavailable);
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    let today = now.div_euclid(D) * D;
    put_call(&conn, today, "codex");
    put_call(&conn, today + 1, "codex");
    put_call(&conn, today - 1, "claude");
    let usage = usage_line(&lab.run());
    assert!(usage.contains("today: codex 2 calls,") && usage.contains("Last 7 calendar dates (UTC): claude 1 calls,"), "{usage}");
}

#[test]
fn a_series_the_zone_cannot_place_in_full_is_unknown_not_shorter() {
    let now = membaton::auth::now_ms();
    // the zone answers only near the present, so the earlier boundaries cannot be placed
    let partial = membaton::localtime::Zone::synthetic("partial", false, move |t| (t >= now - 3 * D).then_some(9 * H));
    let _zone = membaton::localtime::set_test_zone(partial);
    let lab = Lab::good();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    put_call(&conn, now, "codex");
    let r = lab.run();
    assert!(r.lines.iter().any(|l| l.starts_with("[ok] summarizer usage: unknown")), "{}", r.text());
}

#[test]
fn the_refused_version_line_shows_the_logged_instant_in_the_zone_and_keeps_the_logged_revision() {
    // 16:00 UTC is 01:00 the next date at +09:00, so the zone's date differs from the logged UTC date
    let now = membaton::auth::now_ms();
    let at = (now - 16 * H).div_euclid(D) * D + 16 * H;
    let utc_date = membaton::inject::ymd(at);
    for (zone, shown) in [(kst(), kst().date(at)), (membaton::localtime::Zone::Unavailable, format!("{utc_date} UTC"))] {
        let _zone = membaton::localtime::set_test_zone(zone);
        let lab = Lab::good();
        let logs = lab.h.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("hook.log"), membaton::hooklog::line(at, "claude", "mcp-refused", "2025-11-25")).unwrap();
        let r = lab.run();
        let list = membaton::mcp::supported().iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", ");
        let want = format!("[warn] mcp: Claude Code asked for MCP 2025-11-25 on {shown}, a version this MemBaton does not serve (it serves {list}).");
        assert!(r.lines.contains(&want), "{want}\n{}", r.text());
    }
    assert_ne!(kst().date(at), utc_date, "the two dates differ for this instant");
}

/// U140: a refusal line whose timestamp is impossible is skipped, never shown under another date. The invalid stamps sort after the 7-day
/// threshold as text, so the line is chosen as the newest one and its stamp is what the doctor then checks. The version in the cause is a
/// protocol revision and is not read as a date.
#[test]
fn a_refusal_line_with_an_impossible_timestamp_is_skipped_and_a_valid_one_shows_its_date_in_the_zone() {
    let zone = kst();
    let _zone = membaton::localtime::set_test_zone(zone.clone());
    let lab = Lab::good();
    let logs = lab.h.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let now = membaton::auth::now_ms();
    let threshold = membaton::hooklog::line(now - 7 * D, "", "", "");
    let month = &threshold[..7];
    let today = membaton::inject::ymd(now);
    let refused = |l: &Report| l.lines.iter().any(|x| x.starts_with("[warn] mcp: Codex asked for"));
    for bad in [format!("{month}-32T00:00:00Z"), format!("{today}T23:59:60Z"), format!("{month}-99T00:00:00Z")] {
        assert!(bad.as_str() >= threshold.as_str(), "{bad} reaches the validation as a recent line");
        std::fs::write(logs.join("hook.log"), format!("{bad} codex mcp-refused 2025-11-25\n")).unwrap();
        let r = lab.run();
        assert!(!refused(&r), "{bad}\n{}", r.text());
        assert!(r.lines.iter().any(|l| l.starts_with("[ok] mcp: Codex: no MemBaton tool call observed yet")), "{}", r.text());
    }
    // a valid stamp of the same shape shows the date of that instant in the zone
    let at = (now - 16 * H).div_euclid(D) * D + 16 * H;
    std::fs::write(logs.join("hook.log"), membaton::hooklog::line(at, "codex", "mcp-refused", "2025-11-25")).unwrap();
    let r = lab.run();
    assert!(refused(&r) && r.text().contains(&format!("asked for MCP 2025-11-25 on {}", zone.date(at))), "{}", r.text());
}

/// 0080 spec 3, 4: a hold at the share of the quota has a line of its own and is no failure; a real limit is one.
#[test]
fn a_hold_at_the_share_of_the_quota_is_told_apart_and_is_no_last_failure() {
    let lab = Lab::good();
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "summarizer": {"backends": ["codex"]}}).to_string()).unwrap();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    let now = membaton::auth::now_ms();
    conn.execute_batch(&format!(
        "INSERT INTO meta(k, v) VALUES ('summary_limit_until_codex', '{}'), ('summary_limit_reserve_codex', '95');
         INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome) VALUES ({now}, 'codex', 's', 'codex', 'm', 'limited');",
        now + 3_600_000
    ))
    .unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] summarizer:", "codex holds at 95 percent of its quota until "), "{}", r.text());
    // 0084: made at another share it is none
    conn.execute_batch("UPDATE meta SET v='1' WHERE k='summary_limit_reserve_codex'").unwrap();
    assert!(!lab.run().text().contains("percent of its quota"));
    assert!(!r.text().contains("last failure") && !r.text().contains("reached its usage limit"), "{}", r.text());
    conn.execute_batch("UPDATE summary_log SET latency_ms=5; DELETE FROM meta WHERE k='summary_limit_reserve_codex'").unwrap();
    let r = lab.run();
    assert!(has(&r, "[warn] summarizer:", "last failure: limited from codex") && has(&r, "[warn] summarizer:", "codex reached its usage limit"), "{}", r.text());
}
