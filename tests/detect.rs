//! `membaton summarizer detect` (0002 section 6) and the parts of `membaton summarizer test` that need no daemon
//! (0002 section 5): no list, the list error, and the elevated run over a list. Fake `codex.exe` and `claude.exe`
//! (the examples, which log every launch next to themselves) stand on `PATH` and in the settings; the user's login
//! files deny `FILE_READ_DATA` to the test user, so any read fails. No test touches the real homes.
// The test home needs a debug build.
#![cfg(debug_assertions)]
mod common;

use common::TempDir;
use membaton::daemon::Home;
use membaton::summarizer::{claude, codex, detect, setup};
use membaton::settings;
use serde_json::json;
use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

fn system32() -> String {
    membaton::ensure::daemon_env().unwrap().into_iter().find(|(k, _)| k == "PATH").unwrap().1
}

/// Copies of both fakes as `codex.exe` and `claude.exe` in `dir`.
fn fakes(dir: &Path) -> (PathBuf, PathBuf) {
    std::fs::create_dir_all(dir).unwrap();
    let examples = Path::new(env!("CARGO_BIN_EXE_membaton")).with_file_name("examples");
    let copy = |from: &str, to: &str| {
        let src = examples.join(from);
        assert!(src.is_file(), "{} is missing: run the whole `cargo test` (or `cargo build --examples`) first", src.display());
        std::fs::copy(&src, dir.join(to)).unwrap();
        dir.join(to)
    };
    (copy("fake_codex.exe", "codex.exe"), copy("fake_claude.exe", "claude.exe"))
}

/// A file the test user cannot read: a DACL entry denies it `FILE_READ_DATA`.
fn unreadable(p: &Path) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, "not a login").unwrap();
    let sid = membaton::port::user_sid().unwrap();
    let out = Command::new("icacls").arg(p).args(["/deny", &format!("*{sid}:(RD)")]).output().unwrap();
    assert!(out.status.success(), "icacls: {}", String::from_utf8_lossy(&out.stdout));
    assert!(std::fs::read(p).is_err());
}

/// Every file and folder under `dirs` with its modification time and size, read without opening a file's data.
fn snapshot(dirs: &[&Path]) -> BTreeMap<PathBuf, (SystemTime, u64)> {
    let mut out = BTreeMap::new();
    let mut todo: Vec<PathBuf> = dirs.iter().map(|d| d.to_path_buf()).collect();
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let m = std::fs::symlink_metadata(e.path()).unwrap();
            if m.is_dir() {
                todo.push(e.path());
            }
            out.insert(e.path(), (m.modified().unwrap(), m.len()));
        }
    }
    out
}

/// A fake launch left its log or counter next to itself.
fn launched(bins: &[&Path]) -> bool {
    bins.iter().any(|b| ["fake_codex.n", "fake_codex.log", "fake_claude.n", "fake_claude.log"].iter().any(|f| b.join(f).exists()))
}

#[test]
fn detect_reports_without_reading_writing_starting_or_connecting_anything() {
    let t = TempDir::new("detect");
    let home = t.path().join("home");
    let (on_path, in_settings) = (t.path().join("path-bin"), t.path().join("set-bin"));
    fakes(&on_path);
    let (codex_exe, claude_exe) = fakes(&in_settings);
    let (user_codex, user_claude) = (t.path().join("user-codex"), t.path().join("user-claude"));
    unreadable(&user_codex.join("auth.json"));
    unreadable(&user_claude.join(".credentials.json"));
    std::fs::create_dir_all(&home).unwrap();
    let sum = json!({"backends": ["claude", "anthropic"], "codex_path": codex_exe.to_string_lossy(), "claude_path": claude_exe.to_string_lossy()});
    std::fs::write(home.join("settings.json"), json!({"daemon": {"port": 1}, "summarizer": sum}).to_string()).unwrap();
    std::fs::write(home.join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=MARKER-token-4711\nANTHROPIC_API_KEY=MARKER-key-0815\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let path = std::env::join_paths([&on_path, &PathBuf::from(system32())]).unwrap();
    let before = snapshot(&[&home, &user_codex, &user_claude]);
    let o = Command::new(env!("CARGO_BIN_EXE_membaton"))
        .args(["summarizer", "detect"])
        .env("MEMBATON_TEST_HOME", &home)
        .env("CODEX_HOME", &user_codex)
        .env("CLAUDE_CONFIG_DIR", &user_claude)
        .env("PATH", &path)
        .env("MEMBATON_TEST_SUMMARIZER_URL", &url)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(out.contains(&format!("{} exists", user_codex.join("auth.json").display())), "{out}");
    assert!(out.contains(&format!("{} exists: yes", user_claude.join(".credentials.json").display())), "{out}");
    assert!(out.contains(&codex_exe.to_string_lossy().into_owned()) && out.contains(&claude_exe.to_string_lossy().into_owned()), "the settings' paths come first: {out}");
    assert!(out.contains(r#"summarizer.backends: ["claude","anthropic"]"#), "{out}");
    assert!(out.contains(r#"Suggested: "summarizer": {"backends": ["claude","anthropic"]}"#) && out.contains(r#"Suggested: "summarizer": {"backends": ["codex"]}"#), "{out}");
    assert!(out.contains("cross_vendor") && out.trim_end().ends_with("then run `membaton summarizer test`."), "{out}");
    assert!(!out.contains("MARKER"), "no .env value: {out}");
    assert!(!out.to_lowercase().contains("denied") && !out.contains("os error"), "no access error: {out}");
    assert_eq!(snapshot(&[&home, &user_codex, &user_claude]), before, "nothing written, not even a log");
    assert!(!launched(&[&on_path, &in_settings]), "no executable was started");
    assert!(listener.accept().is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock), "nothing connected");
    assert!(std::fs::read(user_codex.join("auth.json")).is_err() && std::fs::read(user_claude.join(".credentials.json")).is_err());
}

/// The `ready:` verdict of a backend's section.
fn ready(out: &str, b: &str) -> bool {
    let section = &out[out.find(&format!("{b}:\n")).unwrap()..];
    section.lines().find(|l| l.trim_start().starts_with("ready:")).unwrap().contains("ready: yes")
}

#[test]
fn detect_verdicts_for_a_token_a_credentials_file_with_or_without_the_link_and_the_link_privilege() {
    let t = TempDir::new("verdict");
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let bin = t.path().join("bin");
    fakes(&bin);
    let path = std::env::join_paths([&bin]).unwrap();
    let (no_codex, empty) = (t.path().join("no-codex"), t.path().join("empty"));
    std::fs::create_dir_all(&empty).unwrap();
    let user_claude = t.path().join("user-claude");
    unreadable(&user_claude.join(".credentials.json"));
    let report = |claude_dir: &Path, can_link: bool| detect::report(&home, &no_codex, claude_dir, Some(&path), can_link);
    // a token only: ready, whatever the terminal
    std::fs::write(home.join(".env"), "CLAUDE_CODE_OAUTH_TOKEN=tok\n").unwrap();
    for can in [true, false] {
        let out = report(&empty, can);
        assert!(ready(&out, "claude") && ready(&out, "codex") && !ready(&out, "anthropic"), "{out}");
        assert!(out.contains(r#"Suggested: "summarizer": {"backends": ["claude"]}"#) && out.contains(r#"{"backends": ["codex"]}"#), "{out}");
    }
    assert!(report(&empty, true).contains("can create symbolic links") && report(&empty, false).contains("cannot create symbolic links"));
    assert!(report(&no_codex, true).contains("does not exist: the backend would run in"), "no auth.json");
    // .credentials.json without a token: ready only where the link exists or can be made
    std::fs::remove_file(home.join(".env")).unwrap();
    assert!(ready(&report(&user_claude, true), "claude"));
    let out = report(&user_claude, false);
    assert!(!ready(&out, "claude") && out.contains("MemBaton's .credentials.json link: missing"), "{out}");
    assert!(!ready(&report(&empty, true), "claude"), "neither a token nor a login file");
    // an API key: its backend is ready, and the suggestion lists the plan backend first
    std::fs::write(home.join(".env"), "ANTHROPIC_API_KEY=k\n").unwrap();
    assert!(report(&user_claude, true).contains(r#"{"backends": ["claude","anthropic"]}"#));
    std::fs::remove_file(home.join(".env")).unwrap();
    // no executable: not ready
    let out = detect::report(&home, &no_codex, &user_claude, None, true);
    assert!(!ready(&out, "claude") && !ready(&out, "codex") && out.contains("No backend is ready yet."), "{out}");
    // with MemBaton's link to it, ready without the privilege
    let (target, cause) = claude::link_login(&home, &user_claude).unwrap();
    if target.is_none() {
        assert_eq!(cause, Some(codex::NO_PRIVILEGE));
        eprintln!("SKIP link creation: this process may not create symbolic links");
        return;
    }
    let out = report(&user_claude, false);
    assert!(ready(&out, "claude") && out.contains("MemBaton's .credentials.json link: a link to that file"), "{out}");
    assert!(std::fs::read(user_claude.join(".credentials.json")).is_err());
}

#[test]
fn summarizer_test_without_a_valid_list_exits_1_and_contacts_no_daemon() {
    let t = TempDir::new("nolist");
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let run = |settings: serde_json::Value| {
        std::fs::write(home.join("settings.json"), settings.to_string()).unwrap();
        let o = Command::new(env!("CARGO_BIN_EXE_membaton")).args(["summarizer", "test"]).env("MEMBATON_TEST_HOME", &home).output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let (code, err) = run(json!({"daemon": {"port": 1}}));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("no summarizer is set") && err.contains("summarizer.backends"), "{err}");
    let (code, err) = run(json!({"daemon": {"port": 1}, "summarizer": {"backends": ["codex", "claude"]}}));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains(settings::LIST_VENDORS), "{err}");
    assert!(!home.join("daemon.lock").exists() && !home.join("token").exists(), "the daemon was neither started nor called");
}

#[test]
fn elevated_summarizer_test_over_the_list_only_makes_the_links_and_exits_1_when_one_is_missing() {
    let t = TempDir::new("elevlist");
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("settings.json"), json!({"daemon": {"port": 1}, "summarizer": {"backends": ["codex", "openai"]}}).to_string()).unwrap();
    let bin = t.path().join("bin");
    fakes(&bin);
    let path = std::env::join_paths([&bin, &PathBuf::from(system32())]).unwrap();
    let (user_codex, user_claude) = (t.path().join("user-codex"), t.path().join("user-claude"));
    unreadable(&user_codex.join("auth.json"));
    unreadable(&user_claude.join(".credentials.json"));
    let h = Home { dir: home.clone(), test: true };
    let exe = Path::new(env!("CARGO_BIN_EXE_membaton"));
    let r = setup::cli_test(&h, exe, true, None, &user_codex, &user_claude, Some(&path));
    let out = r.clone().unwrap_or_else(|e| e);
    assert!(out.contains("[codex]") && out.contains("[openai]") && out.contains("from a normal terminal"), "{out}");
    assert_eq!(r.is_ok(), !out.contains(codex::NO_PRIVILEGE), "exit 0 only when every link was made: {out}");
    // claude with no login file to link: no link, exit 1
    let r = setup::cli_test(&h, exe, true, Some("claude"), &user_codex, &t.path().join("nothing"), Some(&path));
    let out = r.clone().unwrap_err();
    assert!(out.contains(claude::NO_CRED) && out.contains("created no login link"), "{out}");
    assert!(!home.join("daemon.lock").exists() && !home.join("token").exists(), "the daemon was neither started nor called");
    let s = settings::load(&home, &|_| None).settings.summarizer;
    assert_eq!((s.codex_path, s.claude_path), (None, None), "only the links");
    assert!(!launched(&[&bin]), "no backend was called");
}
