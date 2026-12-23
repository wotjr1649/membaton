//! The plugins' hook lines run in their hook shells, the Claude host-process rule, and the bootstrap
//! `install.ps1` (0003 spec section 3, plan D2). Shells that are absent are skipped with a printed reason.

use membaton::hookcli::claude_host;
use membaton::proc::Ancestor;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime};

struct Tmp(PathBuf, #[allow(dead_code)] crate::common::TempDir); // the guard removes the folder

impl Tmp {
    fn new(tag: &str) -> Tmp {
        let d = crate::common::TempDir::new(tag);
        Tmp(d.path().to_path_buf(), d)
    }
}

/// The two test `LOCALAPPDATA` folder names of D0.
const LA_NAMES: [&str; 2] = ["space and 한글", "a&b (c) ^d 'e $f"];
const INPUT: &str = r#"{"session_id":"s1","cwd":"C:\\w","prompt":"입력 확인: 바톤-입력-한글"}"#;

fn plugin() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin")
}

fn fake() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_membaton")).with_file_name("examples").join("fake_membaton.exe")
}

fn existing(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().find(|p| p.is_file()).cloned()
}

fn env_path(var: &str, rest: &str) -> PathBuf {
    Path::new(&std::env::var_os(var).unwrap_or_default()).join(rest)
}

fn bash() -> Option<PathBuf> {
    existing(&[env_path("ProgramFiles", r"Git\bin\bash.exe"), env_path("ProgramW6432", r"Git\bin\bash.exe")])
}

fn powershell() -> Option<PathBuf> {
    existing(&[env_path("SystemRoot", r"System32\WindowsPowerShell\v1.0\powershell.exe")])
}

fn pwsh() -> Option<PathBuf> {
    let on_path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).map(|d| d.join("pwsh.exe")).collect::<Vec<_>>();
    existing(&[vec![env_path("ProgramFiles", r"PowerShell\7\pwsh.exe")], on_path].concat())
}

fn skip(what: &str) {
    println!("skipped: {what} not found");
}

/// (hooks.json event, the `hook` event argument, the line) for every hook of a plugin; `key` picks Codex's `commandWindows`.
fn lines(host: &str, key: &str) -> Vec<(String, String, String)> {
    let v: Value = serde_json::from_slice(&std::fs::read(plugin().join(host).join("hooks/hooks.json")).unwrap()).unwrap();
    v["hooks"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(ev, groups)| {
            let arg = match ev.as_str() {
                "SessionStart" => "session-start",
                "UserPromptSubmit" => "prompt",
                "PostToolUse" => "answer",
                _ => "stop",
            };
            (ev.clone(), arg.to_string(), groups[0]["hooks"][0][key].as_str().unwrap().to_string())
        })
        .collect()
}

fn run(shell: &Path, args: &[&str], line: &str, la: &Path, root: &Path, input: &[u8]) -> Output {
    let mut c = Command::new(shell);
    c.args(args)
        .arg(line)
        .env("LOCALAPPDATA", la)
        .env("CLAUDE_PLUGIN_ROOT", root)
        .env("PLUGIN_ROOT", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

/// Each hook line of `host` in `shell`, under both `LOCALAPPDATA` names: no exe (the bootstrap only at
/// session-start), the fake exe (input and output bytes unchanged, its arguments), an exe that cannot start.
fn check_lines(host: &str, shell: &Path, args: &[&str], key: &str, wrap: &dyn Fn(&str) -> String) {
    for name in LA_NAMES {
        let t = Tmp::new(host);
        let la = t.0.join(name);
        let bin = la.join(r"membaton\bin");
        let root = la.join("plugin root");
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::write(root.join(r"scripts\install.ps1"), "[Console]::Out.Write('BOOTSTRAP')").unwrap();
        for (ev, arg, line) in lines(host, key) {
            let line = wrap(&line);
            let what = format!("{host} {ev} in {} under {name:?}", shell.display());
            let o = run(shell, args, &line, &la, &root, INPUT.as_bytes());
            assert_eq!(o.status.code(), Some(0), "{what}, no exe: {}", String::from_utf8_lossy(&o.stderr));
            let want: &[u8] = if arg == "session-start" { b"BOOTSTRAP" } else { b"" };
            assert_eq!(o.stdout, want, "{what}, no exe: {}", String::from_utf8_lossy(&o.stderr));

            std::fs::create_dir_all(&bin).unwrap();
            std::fs::copy(fake(), bin.join("membaton.exe")).expect("examples/fake_membaton.exe: cargo test builds the examples");
            let o = run(shell, args, &line, &la, &root, INPUT.as_bytes());
            assert_eq!(o.status.code(), Some(0), "{what}, exe");
            assert_eq!(o.stdout, INPUT.as_bytes(), "{what}, exe: bytes unchanged ({})", String::from_utf8_lossy(&o.stdout));
            assert_eq!(std::fs::read_to_string(bin.join("args.txt")).unwrap(), format!("hook {host} {arg}"), "{what}");

            // a real PE that fails at once: an empty or non-PE file makes shells fall back to ShellExecute, whose
            // "this app can't run on your PC" dialog blocks an unattended run
            std::fs::copy(fake().with_file_name("fake_daemon.exe"), bin.join("membaton.exe")).unwrap();
            let o = run(shell, args, &line, &la, &root, INPUT.as_bytes());
            assert_eq!(o.status.code(), Some(0), "{what}, an exe that cannot start");
            // the shell's last child may still hold the exe for a moment after it exited
            crate::common::remove_dir(&bin).unwrap();
        }
    }
}

#[test]
fn the_answer_line_ends_with_exit_0_and_shows_nothing_under_an_exe_without_the_event() {
    let Some(bash) = bash() else { return skip("Git Bash") };
    let line = lines("claude", "command").into_iter().find(|l| l.0 == "PostToolUse").expect("the answer hook").2;
    // an exe of an earlier release refuses `answer` as this one refuses a word it does not know
    let line = line.replace("hook claude answer", "hook claude no-such-event");
    let t = Tmp::new("old-exe");
    let bin = t.0.join(r"membaton\bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_membaton"), bin.join("membaton.exe")).unwrap();
    let o = run(&bash, &["-c"], &line, &t.0, &t.0, INPUT.as_bytes());
    assert_eq!((o.status.code(), o.stdout.as_slice()), (Some(0), &b""[..]), "{}", String::from_utf8_lossy(&o.stderr));
    crate::common::remove_dir(&bin).unwrap();
}

#[test]
fn claude_lines_run_in_git_bash() {
    let Some(bash) = bash() else { return skip("Git Bash") };
    check_lines("claude", &bash, &["-c"], "command", &|l| l.to_string());
}

/// Codex's PowerShell form: `-Command` with the line and its exit-code suffix.
fn codex_wrap(l: &str) -> String {
    format!("{l}\nif ($?) {{ exit 0 }}\nif ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\nexit 1")
}

#[test]
fn codex_lines_run_in_windows_powershell() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    check_lines("codex", &ps, &["-NoProfile", "-Command"], "commandWindows", &codex_wrap);
}

#[test]
fn codex_lines_run_in_pwsh() {
    let Some(ps) = pwsh() else { return skip("pwsh.exe") };
    check_lines("codex", &ps, &["-NoProfile", "-Command"], "commandWindows", &codex_wrap);
}

#[test]
fn the_claude_host_process_skips_each_hook_shell() {
    let a = |pid, image: &str| Ancestor { pid, ctime: pid * 10, image: image.into() };
    let chain = [a(1, "bash.exe"), a(2, "BASH.EXE"), a(3, "sh.exe"), a(4, "cmd.exe"), a(5, "powershell.exe"), a(6, "Pwsh.exe"), a(7, "claude.exe"), a(8, "node.exe")];
    assert_eq!(claude_host(&chain).map(|x| x.pid), Some(7));
    assert_eq!(claude_host(&chain[..6]), None, "only shells: none");
    assert_eq!(claude_host(&[a(1, "node.exe"), a(2, "claude.exe")]).map(|x| x.pid), Some(1), "the first other process");
    assert_eq!(claude_host(&[]), None);
}

// ---- install.ps1 ----

fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn release_json(sha: &str) -> String {
    let v = env!("CARGO_PKG_VERSION");
    format!(r#"{{"version": "{v}", "api": 1, "url": "https://github.com/wotjr1649/membaton/releases/download/v{v}/membaton.exe", "sha256": "{sha}"}}"#)
}

/// A plugin root holding the shipped `install.ps1` and the given `release.json`.
fn plugin_root(t: &Tmp, release: &str) -> PathBuf {
    let root = t.0.join("plugin");
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::copy(plugin().join(r"claude\scripts\install.ps1"), root.join(r"scripts\install.ps1")).unwrap();
    std::fs::write(root.join("release.json"), release).unwrap();
    root
}

/// Always with a test `-Home` and `-DryWindow`: no test reads the real setup record or opens a window.
fn install_cmd(ps: &Path, root: &Path, la: &Path, source: &Path, dir: Option<&Path>, home: &Path) -> Command {
    let mut c = Command::new(ps);
    c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(root.join(r"scripts\install.ps1"))
        .arg("-Source")
        .arg(source)
        .arg("-Home")
        .arg(home)
        .arg("-DryWindow")
        .env("LOCALAPPDATA", la)
        .stdin(Stdio::null());
    if let Some(d) = dir {
        c.arg("-InstallDir").arg(d);
    }
    c
}

/// Exit code 0 always; the `systemMessage` printed, if any.
fn message(o: &Output) -> Option<String> {
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    if o.stdout.is_empty() {
        return None;
    }
    let v: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stdout)));
    Some(v["systemMessage"].as_str().unwrap().to_string())
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).map(|r| r.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn set_age(p: &Path, hours: u64) {
    let f = std::fs::File::options().write(true).open(p).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(hours * 3600)).unwrap();
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis()
}

/// The bootstrap's notice, naming `dir` and the exe by their expanded paths, the command in PowerShell form (spec 5).
fn installed(dir: &Path) -> String {
    format!(
        "MemBaton {} was installed in {} and starts with your next session; to finish setup, in PowerShell: `& \"{}\" setup`",
        env!("CARGO_PKG_VERSION"),
        dir.display(),
        dir.join("membaton.exe").display()
    )
}

struct Lab {
    _t: Tmp,
    ps: PathBuf,
    root: PathBuf,
    la: PathBuf,
    dir: PathBuf,
    source: PathBuf,
    /// The test home, with the setup record unless removed.
    home: PathBuf,
}

impl Lab {
    /// A source file, a matching `release.json` (unless `release` is given) and an install folder whose path has a space and Hangul.
    fn new(ps: &Path, release: Option<&str>) -> Lab {
        let t = Tmp::new("install");
        let source = t.0.join("new.exe");
        std::fs::write(&source, b"MZ fake release build").unwrap();
        let rel = release.map(String::from).unwrap_or_else(|| release_json(&sha256_hex(b"MZ fake release build")));
        let root = plugin_root(&t, &rel);
        let la = t.0.join(LA_NAMES[0]);
        let dir = la.join(r"membaton\bin");
        let home = t.0.join("home");
        std::fs::create_dir_all(home.join("state")).unwrap();
        std::fs::write(home.join(r"state\setup.json"), r#"{"version":"0.1.0","at_ms":1}"#).unwrap();
        Lab { ps: ps.to_path_buf(), root, la, dir, source, home, _t: t }
    }

    fn cmd(&self) -> Command {
        install_cmd(&self.ps, &self.root, &self.la, &self.source, Some(&self.dir), &self.home)
    }

    fn run(&self) -> Option<String> {
        message(&self.cmd().output().unwrap())
    }
}

#[test]
fn install_ps1_installs_skips_and_refuses() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    let v = env!("CARGO_PKG_VERSION");

    // success, with an old download deleted and a recent one kept
    let l = Lab::new(&ps, None);
    std::fs::create_dir_all(&l.dir).unwrap();
    for n in ["membaton.901.download", "membaton.902.download"] {
        std::fs::write(l.dir.join(n), b"x").unwrap();
    }
    set_age(&l.dir.join("membaton.901.download"), 2);
    assert_eq!(l.run(), Some(installed(&l.dir)));
    assert_eq!(std::fs::read(l.dir.join("membaton.exe")).unwrap(), b"MZ fake release build");
    assert_eq!(names(&l.dir), ["membaton.902.download", "membaton.exe"]);

    // exe present: nothing printed, nothing downloaded
    assert_eq!(l.run(), None);
    assert_eq!(names(&l.dir), ["membaton.902.download", "membaton.exe"]);

    // a swap under way (old-<ms> with a recent ms, even with an old file time): no download
    let l = Lab::new(&ps, None);
    std::fs::create_dir_all(&l.dir).unwrap();
    let recent = l.dir.join(format!("membaton.old-{}.exe", now_ms() - 1000));
    std::fs::write(&recent, b"old").unwrap();
    set_age(&recent, 3);
    assert_eq!(l.run(), None);
    assert!(!l.dir.join("membaton.exe").exists());

    // an old-<ms> over 1 hour old: download
    std::fs::remove_file(&recent).unwrap();
    std::fs::write(l.dir.join(format!("membaton.old-{}.exe", now_ms() - 2 * 3_600_000)), b"old").unwrap();
    assert_eq!(l.run(), Some(installed(&l.dir)));

    // hash mismatch: the cause, no exe, no download left
    let l = Lab::new(&ps, Some(&release_json(&"0".repeat(64))));
    let m = l.run().unwrap();
    assert!(m.starts_with("MemBaton could not be installed (the downloaded file does not match the SHA-256 in release.json)"), "{m}");
    assert!(m.ends_with("; it tries again at the next session start."), "{m}");
    assert_eq!(names(&l.dir), Vec::<String>::new(), "no exe, no download left");

    // invalid release.json
    let zeros = "0".repeat(64);
    for (rel, cause) in [
        (release_json("ABC"), "release.json has an invalid sha256"),
        (release_json(&zeros).replace(&format!("\"version\": \"{v}\""), "\"version\": \"1.0\""), "release.json has an invalid version"),
        (release_json(&zeros).replace("\"api\": 1", "\"api\": 0"), "release.json has an invalid api"),
        (release_json(&zeros).replace("wotjr1649/membaton", "other/membaton"), "release.json has a url not built from its version"),
        (format!("{}{}", release_json(&zeros), " ".repeat(4096)), "release.json is over 4 KB"),
    ] {
        let l = Lab::new(&ps, Some(&rel));
        let m = l.run().unwrap();
        assert!(m.contains(&format!("({cause})")), "{m}");
        assert!(names(&l.dir).is_empty(), "{:?}", names(&l.dir));
    }
}

#[test]
fn install_ps1_refuses_a_localappdata_unlike_the_known_folder_in_utf8_json() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    // A mismatching hash as well, so nothing could be installed even if the check were missing.
    let l = Lab::new(&ps, Some(&release_json(&"0".repeat(64))));
    let o = install_cmd(&ps, &l.root, &l.la, &l.source, None, &l.home).output().unwrap();
    assert!(std::str::from_utf8(&o.stdout).is_ok(), "UTF-8 output");
    let m = message(&o).unwrap();
    assert!(m.starts_with("MemBaton could not be installed (LOCALAPPDATA ("), "{m}");
    assert!(m.contains(LA_NAMES[0]) && m.contains("differs from the Known Folder"), "the non-ASCII cause intact: {m}");
    assert!(!l.dir.exists());
}

#[test]
fn install_ps1_leaves_a_racing_exe_in_place_and_says_nothing() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    // A large source keeps the hash running while the test places a racing exe; a round the script wins is retried.
    let big = vec![7u8; 64 << 20];
    let sha = sha256_hex(&big);
    for _ in 0..5 {
        let l = Lab::new(&ps, Some(&release_json(&sha)));
        std::fs::write(&l.source, &big).unwrap();
        std::fs::create_dir_all(&l.dir).unwrap();
        let child = l.cmd().stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let t0 = Instant::now();
        let mut raced = false;
        while t0.elapsed() < Duration::from_secs(60) {
            if names(&l.dir).iter().any(|n| n.ends_with(".download")) {
                raced = std::fs::File::create_new(l.dir.join("membaton.exe")).and_then(|mut f| f.write_all(b"racer")).is_ok();
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let o = child.wait_with_output().unwrap();
        if raced {
            assert_eq!(message(&o), None, "an exe placed by a racing session counts as installed");
            assert_eq!(std::fs::read(l.dir.join("membaton.exe")).unwrap(), b"racer");
            assert_eq!(names(&l.dir), ["membaton.exe"], "no download left");
            return;
        }
    }
    panic!("the race was never set up in 5 rounds");
}

#[test]
fn install_ps1_hashes_with_pwsh_7s_module_path() {
    let (Some(ps), Some(pw)) = (powershell(), pwsh()) else { return skip("powershell.exe or pwsh.exe") };
    // Git Bash started from pwsh 7 hands Windows PowerShell pwsh's PSModulePath.
    let o = Command::new(pw).args(["-NoProfile", "-Command", "[Console]::Out.Write($env:PSModulePath)"]).output().unwrap();
    let module_path = String::from_utf8(o.stdout).unwrap();
    assert!(!module_path.is_empty());
    let l = Lab::new(&ps, None);
    let o = l.cmd().env("PSModulePath", &module_path).output().unwrap();
    assert_eq!(message(&o), Some(installed(&l.dir)));
}

// ---- install.ps1 without the setup record (spec 3a) ----

const OPENED: &str = "MemBaton setup opened in a new window; finish it there.";
const IRM: &str = "MemBaton is not set up; run `irm https://github.com/wotjr1649/membaton/releases/latest/download/install.ps1 | iex` in PowerShell.";

fn marker(l: &Lab, n: u32) -> PathBuf {
    l.dir.join(format!("setup-window-{n}"))
}

#[test]
fn install_ps1_without_the_record_opens_at_most_3_windows_one_per_24_hours() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    let l = Lab::new(&ps, None);
    std::fs::remove_file(l.home.join(r"state\setup.json")).unwrap();
    // window 1: the dry Start-Process command, a marker holding its time, no download
    let before = now_ms();
    let o = l.cmd().output().unwrap();
    assert_eq!(message(&o).as_deref(), Some(OPENED));
    let cmd = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(cmd.starts_with("Start-Process -FilePath ") && cmd.contains(r"WindowsPowerShell\v1.0\powershell.exe"), "{cmd}");
    assert!(cmd.contains("-NoExit -NoLogo -NoProfile -ExecutionPolicy Bypass -File ") && cmd.contains(r#"scripts\install.ps1" -Window"#), "{cmd}");
    let t: u128 = std::fs::read_to_string(marker(&l, 1)).unwrap().parse().unwrap();
    assert!(t >= before && t <= now_ms(), "{t}");
    assert!(!l.dir.join("membaton.exe").exists());
    // setup was cancelled (no record): within 24 hours no window, the silent download
    assert_eq!(l.run(), Some(installed(&l.dir)));
    assert!(!marker(&l, 2).exists());
    // the next after 24 hours
    std::fs::remove_file(l.dir.join("membaton.exe")).unwrap();
    std::fs::write(marker(&l, 1), (now_ms() - 25 * 3_600_000).to_string()).unwrap();
    assert_eq!(l.run().as_deref(), Some(OPENED));
    assert!(marker(&l, 2).is_file());
    // a time in the future counts as expired
    std::fs::write(marker(&l, 2), (now_ms() + 3_600_000).to_string()).unwrap();
    assert_eq!(l.run().as_deref(), Some(OPENED));
    assert!(marker(&l, 3).is_file());
    // after 3: no window, the installer named, the silent download still runs
    std::fs::write(marker(&l, 3), (now_ms() - 25 * 3_600_000).to_string()).unwrap();
    assert_eq!(l.run().as_deref(), Some(IRM));
    assert_eq!(std::fs::read(l.dir.join("membaton.exe")).unwrap(), b"MZ fake release build");
    assert!(!marker(&l, 4).exists());
    // with the record: the silent download only
    std::fs::remove_file(l.dir.join("membaton.exe")).unwrap();
    for n in 1..=3 {
        std::fs::remove_file(marker(&l, n)).unwrap();
    }
    std::fs::write(l.home.join(r"state\setup.json"), "{}").unwrap();
    assert_eq!(l.run(), Some(installed(&l.dir)));
    assert!(!marker(&l, 1).exists());
}

#[test]
fn install_ps1_opens_the_window_whatever_the_host_s_elevation() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    let l = Lab::new(&ps, None);
    std::fs::remove_file(l.home.join(r"state\setup.json")).unwrap();
    // the script has no elevation check and no -Elevated parameter (this test process may itself be elevated); -DryWindow as the other window tests
    let script = std::fs::read_to_string(l.root.join(r"scripts\install.ps1")).unwrap();
    assert!(!script.contains("Elevated") && !script.contains("IsInRole"), "an elevation check is back");
    let o = l.cmd().output().unwrap();
    assert_eq!(message(&o).as_deref(), Some(OPENED));
    assert!(String::from_utf8_lossy(&o.stderr).starts_with("Start-Process -FilePath "), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(marker(&l, 1).is_file());
}

#[test]
fn install_ps1_concurrent_callers_open_one_window() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    let l = Lab::new(&ps, None);
    std::fs::remove_file(l.home.join(r"state\setup.json")).unwrap();
    let children: Vec<_> = (0..4).map(|_| l.cmd().stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()).collect();
    let messages: Vec<Option<String>> = children.into_iter().map(|c| message(&c.wait_with_output().unwrap())).collect();
    assert_eq!(messages.iter().filter(|m| m.as_deref() == Some(OPENED)).count(), 1, "{messages:?}");
    assert!(names(&l.dir).iter().filter(|n| n.starts_with("setup-window-")).eq(["setup-window-1"].iter()), "{:?}", names(&l.dir));
}

#[test]
fn install_ps1_window_mode_installs_the_exe_and_runs_setup() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    let mut exe = std::fs::read(fake().with_file_name("fake_daemon.exe")).expect("examples/fake_daemon.exe");
    exe.extend(br#"
#FAKECFG{"version": "0.1.0"}"#);
    let l = Lab::new(&ps, Some(&release_json(&sha256_hex(&exe))));
    std::fs::write(&l.source, &exe).unwrap();
    std::fs::remove_file(l.home.join(r"state\setup.json")).unwrap();
    let o = l.cmd().arg("-Window").output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(out.contains("was installed in") && out.contains("Setup finished. You can close this window."), "{out}");
    // the first two lines: why the window opened and what setup asks; then the windows left (no marker here: 3)
    assert_eq!(out.lines().take(2).collect::<Vec<_>>(), WINDOW_FIRST, "{out}");
    assert_eq!(out.lines().nth(2).unwrap_or(""), format!("{} {}", left(3), IRM_AGAIN), "{out}");
    // setup finished but wrote no record (the fake): the windows left are said again after it
    assert_eq!(out.matches(left(3).as_str()).count(), 2, "{out}");
    assert_eq!(std::fs::read(l.dir.join("membaton.exe")).unwrap(), exe);
    assert_eq!(std::fs::read_to_string(l.dir.join("setup-runs")).unwrap().trim(), "membaton.exe");
    assert!(!marker(&l, 1).exists(), "the window itself opens no window");
    // with the record after setup (it exists here from the start), the windows left are said once, at the start
    let l = Lab::new(&ps, Some(&release_json(&sha256_hex(&exe))));
    std::fs::write(&l.source, &exe).unwrap();
    let out = String::from_utf8_lossy(&l.cmd().arg("-Window").output().unwrap().stdout).into_owned();
    assert!(out.trim_end().ends_with("Setup finished. You can close this window.") && out.matches(left(3).as_str()).count() == 1, "{out}");
}

#[test]
fn install_ps1_window_refuses_a_non_pe_mz_exe_without_running_it() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    let l = Lab::new(&ps, None); // the source is "MZ fake release build"
    let out = String::from_utf8_lossy(&l.cmd().arg("-Window").output().unwrap().stdout).into_owned();
    let msg = format!("{} is not a 64-bit Windows program; delete it and run the installer again", l.dir.join("membaton.exe").display());
    assert!(out.contains(&format!("MemBaton could not be installed ({msg})")), "{out}");
    assert!(!out.contains("Setup finished") && !l.dir.join("setup-runs").exists(), "{out}");
}

const WINDOW_FIRST: [&str; 2] = [
    "MemBaton is not set up yet; a MemBaton plugin opened this window to set it up.",
    "It installs membaton.exe and shows a plan: Enter to proceed, c to choose, q to cancel.",
];
const IRM_AGAIN: &str = "You can also run `irm https://github.com/wotjr1649/membaton/releases/latest/download/install.ps1 | iex` in PowerShell.";

fn left(n: u32) -> String {
    if n == 0 { "No setup window opens after this one.".into() } else { format!("If setup does not finish, a later session start opens this window again, at most {n} more time(s), one per 24 hours.") }
}

/// A fake exe whose `setup` writes setup-runs beside it and ends with `exit`.
fn fake_setup_exe(exit: i32, pad: usize) -> Vec<u8> {
    let mut exe = std::fs::read(fake().with_file_name("fake_daemon.exe")).expect("examples/fake_daemon.exe");
    exe.extend(vec![0u8; pad]);
    exe.extend(format!("\n#FAKECFG{{\"version\": \"0.1.0\", \"setup_exit\": {exit}}}").as_bytes());
    exe
}

#[test]
fn install_ps1_window_says_the_windows_left_on_a_failure_or_an_unfinished_setup() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    // a failed download with window 1 opened: 2 left, said at the start and after the failure
    let l = Lab::new(&ps, Some(&release_json(&"0".repeat(64))));
    std::fs::remove_file(l.home.join(r"state\setup.json")).unwrap();
    std::fs::create_dir_all(&l.dir).unwrap();
    std::fs::write(marker(&l, 1), now_ms().to_string()).unwrap();
    let out = String::from_utf8_lossy(&l.cmd().arg("-Window").output().unwrap().stdout).into_owned();
    assert_eq!(out.lines().take(2).collect::<Vec<_>>(), WINDOW_FIRST, "{out}");
    assert!(out.contains("MemBaton could not be installed (the downloaded file does not match the SHA-256 in release.json)"), "{out}");
    assert_eq!(out.matches(left(2).as_str()).count(), 2, "{out}");
    assert_eq!(names(&l.dir), ["setup-window-1"], "no download left");
    // setup ended early (cancelled, exit 1) in the last window: none left
    let exe = fake_setup_exe(1, 0);
    let l = Lab::new(&ps, Some(&release_json(&sha256_hex(&exe))));
    std::fs::write(&l.source, &exe).unwrap();
    std::fs::remove_file(l.home.join(r"state\setup.json")).unwrap();
    std::fs::create_dir_all(&l.dir).unwrap();
    for n in 1..=3 {
        std::fs::write(marker(&l, n), now_ms().to_string()).unwrap();
    }
    let out = String::from_utf8_lossy(&l.cmd().arg("-Window").output().unwrap().stdout).into_owned();
    assert!(out.contains("Setup did not finish (exit code 1)."), "{out}");
    assert_eq!(out.matches(left(0).as_str()).count(), 2, "{out}");
}

#[test]
fn install_ps1_window_uses_an_exe_placed_by_another_session_during_its_download_and_runs_setup() {
    let Some(ps) = powershell() else { return skip("powershell.exe") };
    // a large download keeps the copy and the hash running while the test places the racing exe
    let big = fake_setup_exe(0, 64 << 20);
    let racer = fake_setup_exe(0, 1);
    for _ in 0..5 {
        let l = Lab::new(&ps, Some(&release_json(&sha256_hex(&big))));
        std::fs::write(&l.source, &big).unwrap();
        std::fs::remove_file(l.home.join(r"state\setup.json")).unwrap();
        std::fs::create_dir_all(&l.dir).unwrap();
        let child = l.cmd().arg("-Window").stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let t0 = Instant::now();
        let mut raced = false;
        while t0.elapsed() < Duration::from_secs(60) {
            if names(&l.dir).iter().any(|n| n.ends_with(".download")) {
                raced = std::fs::File::create_new(l.dir.join("membaton.exe")).and_then(|mut f| f.write_all(&racer)).is_ok();
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let o = child.wait_with_output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        if raced && out.contains("Another session installed MemBaton meanwhile; setup runs from it.") {
            assert_eq!(std::fs::read(l.dir.join("membaton.exe")).unwrap(), racer, "{out}");
            assert_eq!(std::fs::read_to_string(l.dir.join("setup-runs")).unwrap().trim(), "membaton.exe", "{out}");
            assert!(out.contains("Setup finished. You can close this window."), "{out}");
            assert_eq!(names(&l.dir), ["membaton.exe", "setup-runs"], "no download left: {out}");
            return;
        }
    }
    panic!("the race was never set up in 5 rounds");
}

#[test]
fn the_window_shows_curl_s_progress_bar_with_the_upgrader_s_limits_and_the_hook_stays_silent() {
    for host in ["claude", "codex"] {
        let s = std::fs::read_to_string(plugin().join(host).join("scripts/install.ps1")).unwrap();
        assert!(s.contains("Install-Exe $r $dir $exe @('-#', '--max-filesize', '64M', '--max-time', '300')"), "{host}: the window");
        assert!(s.contains("Install-Exe $r $dir $exe @('-s', '--max-time', '7')"), "{host}: the hook");
        assert!(s.contains("curl.exe\" @curlArgs -fL --proto =https --proto-redir =https -o"), "{host}");
        assert!(!s.contains("$env:MEMBATON_YES"), "{host}: the window never sets MEMBATON_YES");
    }
}
