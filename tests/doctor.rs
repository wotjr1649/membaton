//! `membaton doctor` (0003 spec section 9, plan D5) in test homes: each item's ok and error output, no daemon,
//! an empty `MEMBATON_PORT`, no secret value in the output, exit codes.
#![cfg(debug_assertions)]
mod common;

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

/// A home that passes: the exe installed, a user-only token, the helper copy, fake hosts with the plugin in their
/// caches and the Codex entry.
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
        struct Quiet;
        impl setup::Ui for Quiet {
            fn say(&mut self, _: &str) {}
            fn console(&self) -> bool {
                false
            }
            fn read(&mut self, _: &str) -> Option<String> {
                None
            }
        }
        assert!(setup::helper_step(&lab.ctx(), &mut Quiet, lab.h.port));
        let copy = lab.h.path().join("bin").join(format!("mcp-headers-codex-{}.exe", lab.h.port));
        std::fs::write(lab.codex_home.path().join("config.toml"), format!("model = \"x\"\n\n{}\n", setup::codex_entry(lab.h.port, &copy))).unwrap();
        for cache in [lab.codex_home.path().join("plugins/cache"), lab.claude_dir.path().join("plugins/cache")] {
            let v = cache.join("wm").join("membaton").join(daemon::VERSION);
            std::fs::create_dir_all(&v).unwrap();
            std::fs::write(v.join("release.json"), release_json(daemon::VERSION)).unwrap();
        }
        std::fs::create_dir_all(lab.h.path().join("state")).unwrap();
        std::fs::write(setup::record_path(&lab.h.home()), r#"{"version":"0.1.0","at_ms":1}"#).unwrap();
        lab.env.insert("LOCALAPPDATA", local_app_data());
        lab.env.insert("MEMBATON_PORT", lab.h.port.to_string());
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
            elevated: false,
            codex_home: self.codex_home.path().to_path_buf(),
            limits: Limits { migrate: s(5), stop: s(5), start: s(5), health: s(5), retry: s(1), bind_retry: s(1), breakaway: false },
            yes: false,
            no_path: false,
            no_autostart: false,
        }
    }

    fn run(&self) -> Report {
        doctor::doctor(&self.ctx(), &|k| self.env.get(k).cloned())
    }
}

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
        ("[ok] bin:", "readable by you only"),
        ("[ok] daemon:", "not running"),
        ("[ok] port:", "is free"),
        ("[ok] MEMBATON_PORT (this terminal):", ""),
        ("[ok] Claude Code:", "plugin "),
        ("[ok] Codex:", "0.174.0"),
        ("[ok] Codex plugin:", "plugin "),
        ("[ok] Codex helper:", "mcp-headers-codex-"),
        ("[ok] Codex config:", "url http://127.0.0.1:"),
        ("[ok] Codex config:", "the four proxy variables"),
        ("[ok] database:", "integrity ok, schema 3"),
        ("[ok] summarizer calls:", "0 today"),
        ("[warn] summarizer:", "no backend is listed"),
        ("[ok] delivery:", "0 served, 0 delivered, 0 missed, 0 lost, 0 unverifiable (0 with a missing file), 0 unchecked"),
    ] {
        assert!(has(&r, item, needle), "{item} {needle}\n{}", r.text());
    }
    assert_eq!(daemon::read_lock(lab.h.path()).unwrap(), daemon::LockState::Free, "doctor starts no daemon");
}

#[test]
fn each_item_reports_its_error() {
    let mut lab = Lab::good();
    // a cut-off update: no exe, an old one beside it
    std::fs::rename(lab.install().join("membaton.exe"), lab.install().join("membaton.old-5.exe")).unwrap();
    std::fs::write(lab.install().join("membaton.7.download"), b"x").unwrap();
    // the terminal's variables
    lab.env.insert("MEMBATON_PORT", String::new());
    lab.env.insert("LOCALAPPDATA", r"C:\elsewhere".into());
    // a start storm and a failed update
    let now = membaton::auth::now_ms();
    std::fs::create_dir_all(lab.h.path().join("state")).unwrap();
    std::fs::write(lab.h.path().join("state/starts"), (0..5).map(|i| format!("{}\n", now - i)).collect::<String>()).unwrap();
    let g = upgrade::Guard { target: Some("9.0.0".into()), attempts: vec![now], outcome: Some("failed".into()), cause: Some("the download failed".into()), backup: None };
    upgrade::write_guard(&lab.h.home(), &g).unwrap();
    // the Codex side: too old, no helper copy, the entry on another port with the system-proxy feature
    std::fs::write(lab.hosts.path().join("codex-state.json"), json!({"version": "0.173.0"}).to_string()).unwrap();
    std::fs::remove_file(lab.h.path().join("bin").join(format!("mcp-headers-codex-{}.exe", lab.h.port))).unwrap();
    std::fs::write(lab.codex_home.path().join("config.toml"), "[features]\nrespect_system_proxy = true\n\n[mcp_servers.membaton]\nurl = \"http://127.0.0.1:1/mcp\"\nhttp_headers_helper = 'C:\\x\\mcp-headers-codex-1.exe'\nhttp_headers_helper_env_vars = [\"HTTP_PROXY\"]\n").unwrap();
    // settings with a wrong value, and a stopped backend in the database
    std::fs::write(lab.h.path().join("settings.json"), json!({"daemon": {"port": lab.h.port}, "summarizer": {"backends": ["codex"], "daily_calls": -1}}).to_string()).unwrap();
    let conn = membaton::db::open(&lab.h.path().join("membaton.db")).unwrap();
    conn.execute("INSERT INTO meta(k, v) VALUES ('summary_stop_cause_codex', 'the login link is gone')", []).unwrap();
    drop(conn);
    // the port held by another program
    let taken = membaton::port::bind_exclusive(lab.h.port).unwrap();
    let r = lab.run();
    for (item, needle) in [
        ("[error] exe:", "an update was cut off"),
        ("[warn] leftovers:", "membaton.old-5.exe"),
        ("[error] LOCALAPPDATA:", "differs from the Known Folder"),
        ("[warn] update:", "9.0.0 failed: the download failed"),
        ("[error] daemon starts:", "it was started 5 times in 10 minutes"),
        ("[error] port:", "is in use by another program; run `& \""),
        ("[error] MEMBATON_PORT (this terminal):", "is empty"),
        ("[error] Codex:", "0.173.0 lacks http_headers_helper_env_vars"),
        ("[error] Codex helper:", "is missing"),
        ("[error] Codex config:", "url is \"http://127.0.0.1:1/mcp\""),
        ("[error] Codex config:", "names port \"1\""),
        ("[error] Codex config:", "must list HTTP_PROXY"),
        ("[error] Codex config:", "respect_system_proxy is true"),
        ("[error] settings:", "prune stops"),
        ("[error] summarizer:", "codex is stopped: the login link is gone"),
    ] {
        assert!(has(&r, item, needle), "{item} {needle}\n{}", r.text());
    }
    drop(taken);
    // another value of the variable, and a daemon.lock whose holder does not answer
    lab.env.insert("MEMBATON_PORT", "43999".into());
    let other = free_port();
    let lock = daemon::acquire(lab.h.path()).unwrap().unwrap();
    lock.publish(4242, other).unwrap();
    let r = lab.run();
    assert!(has(&r, "[error] MEMBATON_PORT (this terminal):", "is \"43999\" but daemon.port is"), "{}", r.text());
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
    let cmd = |port_var: &str| {
        let mut c = membaton(lab.h.path());
        c.arg("doctor")
            .env("PATH", lab.hosts.path())
            .env("CODEX_HOME", lab.codex_home.path())
            .env("CLAUDE_CONFIG_DIR", lab.claude_dir.path())
            .env("LOCALAPPDATA", local_app_data())
            .env("MEMBATON_PORT", port_var);
        run_short(c)
    };
    let ok = cmd(&lab.h.port.to_string());
    assert_eq!(ok.code, Some(0), "{}", ok.stdout);
    let bad = cmd("");
    assert_eq!(bad.code, Some(1), "{}", bad.stdout);
    assert!(bad.stdout.contains("[error] MEMBATON_PORT (this terminal): is empty"), "{}", bad.stdout);
}

#[test]
fn the_codex_entry_check_reads_the_table_and_the_feature() {
    let copy = Path::new(r"C:\Users\a b\.membaton\bin\mcp-headers-codex-43851.exe");
    let good = doctor::codex_entry_check(&setup::codex_entry(43851, copy), 43851);
    assert!(good.iter().all(|(ok, _)| *ok), "{good:?}");
    let none = doctor::codex_entry_check("[mcp_servers.other]\nurl = \"x\"\n", 43851);
    assert_eq!(none, [(false, "no [mcp_servers.membaton] entry in config.toml; `membaton setup` prints it".to_string())]);
    let dotted = doctor::codex_entry_check(&format!("features.respect_system_proxy = true\n{}", setup::codex_entry(43851, copy)), 43851);
    assert!(dotted.iter().any(|(ok, t)| !ok && t.contains("respect_system_proxy")), "{dotted:?}");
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
    assert!(line(&|r| doctor::autostart_item(None, &live, r)).1.starts_with("[ok] autostart: off"));
    let on = setup::run_value(&live);
    assert!(line(&|r| doctor::autostart_item(Some(&on), &live, r)).1.starts_with("[ok] autostart: on"));
    assert!(line(&|r| doctor::autostart_item(Some(r"C:\old\membaton.exe daemon run"), &live, r)).1.starts_with("[warn] autostart:"));
    // the MEMBATON_PORT user variable
    let item = "MEMBATON_PORT (user variable)";
    assert_eq!(line(&|r| doctor::port_var_check(item, 43851, None, r)).0, 0);
    assert_eq!(line(&|r| doctor::port_var_check(item, 43852, Some("43852"), r)).0, 0);
    for (p, v) in [(43852, None), (43851, Some("")), (43851, Some("43852"))] {
        let (errors, t) = line(&|r| doctor::port_var_check(item, p, v, r));
        assert_eq!(errors, 1, "{t}");
    }
}

#[test]
fn the_system_proxy_line_is_one_of_ok_or_warn() {
    let lab = Lab::good();
    let r = lab.run();
    let l: Vec<&String> = r.lines.iter().filter(|l| l.contains(" system proxy: ")).collect();
    assert!(!l.is_empty() && l.iter().all(|l| l.starts_with("[ok] system proxy: ") || l.starts_with("[warn] system proxy: ")), "{}", r.text());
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
fn a_toml_comment_after_a_value_or_a_header_is_not_part_of_it() {
    let copy = Path::new(r"C:\Users\a b\.membaton\bin\mcp-headers-codex-43851.exe");
    let entry = setup::codex_entry(43851, copy).lines().map(|l| if l.is_empty() { l.to_string() } else { format!("{l} # note") }).collect::<Vec<_>>().join("\n");
    let r = doctor::codex_entry_check(&entry, 43851);
    assert!(r.iter().all(|(ok, _)| *ok), "{r:?}");
    let hash_in_string = doctor::codex_entry_check("[mcp_servers.membaton]\nurl = \"http://127.0.0.1:43851/mcp#x\"\n", 43851);
    assert!(hash_in_string.iter().any(|(ok, t)| !ok && t.contains("mcp#x")), "a # inside a string stays: {hash_in_string:?}");
}

#[test]
fn the_hook_log_is_bounded_and_doctor_reads_its_end() {
    let lab = Lab::good();
    let logs = lab.h.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("hook.log"), vec![b'x'; membaton::hooklog::MAX_BYTES as usize + 10]).unwrap();
    membaton::hooklog::append(lab.h.path(), "claude", "mcp-headers", "the token file is missing");
    assert_eq!(std::fs::metadata(logs.join("hook.log.1")).unwrap().len(), membaton::hooklog::MAX_BYTES + 10);
    let r = lab.run();
    assert!(has(&r, "[warn] MCP 401:", "the token file is missing"), "{}", r.text());
}

#[test]
fn the_system_proxy_warns_only_for_what_a_host_may_use() {
    use doctor::SystemProxy;
    let lines = |p: SystemProxy, respect: bool| {
        let mut r = Report::default();
        doctor::system_proxy_items(&p, respect, &mut r);
        r.lines
    };
    let server = |bypass: Option<&str>| SystemProxy { server: Some("proxy.example:8080".into()), bypass: bypass.map(String::from), ..Default::default() };
    assert_eq!(lines(SystemProxy::default(), true), ["[ok] system proxy: none"]);
    assert!(lines(server(None), false)[0].starts_with("[warn] system proxy: a proxy server is set and its bypass list does not name 127.0.0.1"));
    for b in ["*.local;127.0.0.1", "intranet 127.0.0.1", " 127.0.0.1 "] {
        assert_eq!(lines(server(Some(b)), false), ["[ok] system proxy: a proxy server is set; its bypass list names 127.0.0.1"], "{b}");
    }
    for b in ["<local>", "127.*", "*", "127.0.0.10"] {
        assert!(lines(server(Some(b)), false)[0].starts_with("[warn]"), "{b} does not count");
    }
    let script = SystemProxy { script: true, detect: true, ..Default::default() };
    assert!(lines(script.clone(), false).iter().all(|l| l.starts_with("[ok] system proxy: ")), "{:?}", lines(script.clone(), false));
    let on = lines(script, true);
    assert!(on.len() == 2 && on.iter().all(|l| l.starts_with("[warn] system proxy: ") && l.contains("respect_system_proxy is true")), "{on:?}");
    assert_eq!(lines(SystemProxy { winhttp: true, ..Default::default() }, true), ["[ok] system proxy: a WinHTTP default proxy is set; no host uses it for MemBaton's requests"]);
    assert!(doctor::respects_system_proxy("[features]\nrespect_system_proxy = true # on\n"));
    assert!(doctor::respects_system_proxy("features.respect_system_proxy = true\n[mcp_servers.x]\n"));
    assert!(!doctor::respects_system_proxy("[other]\nrespect_system_proxy = true\n"));
}

#[test]
fn delivery_lines_count_the_last_7_days_and_warn_on_loss_missing_files_old_misses_and_stale_rows() {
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
        ("[ok] delivery:", "8 served, 1 delivered, 1 missed, 2 lost, 2 unverifiable (1 with a missing file), 1 unchecked"),
        ("[warn] delivery:", &format!("2 injection(s) did not reach their session after being sent again; the newest: codex at {} UTC", membaton::summarizer::utc(now - 3 * h))),
        ("[warn] delivery:", "1 check(s) found the session's transcript file missing or unreadable"),
        ("[warn] delivery:", "a missed injection is older than 24 hours"),
        ("[warn] delivery:", "1 injection(s) due over 10 minutes ago are still unchecked"),
    ] {
        assert!(has(&r, item, needle), "{item} {needle}\n{}", r.text());
    }
    assert_eq!(r.errors, 0, "{}", r.text());
}
