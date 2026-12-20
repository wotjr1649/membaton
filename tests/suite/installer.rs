//! The one-line installer `scripts/installer.ps1` (0003 spec sections 1 and 3a, plan D5b) with fake exes
//! (`examples/fake_daemon.rs`) and a fake `gh` (`examples/fake_host.rs`) in temporary folders; the workflow's template
//! filling and `release.py`'s installer checks. Shells that are absent are skipped with a printed reason.
use crate::common;

use common::TempDir;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const VERSION: &str = "1.2.3";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_membaton")).with_file_name("examples").join(format!("{name}.exe"))
}

fn fake_exe(version: &str, setup_exit: i32) -> Vec<u8> {
    let mut b = std::fs::read(example("fake_daemon")).expect("examples/fake_daemon.exe: cargo test builds the examples");
    b.extend(format!("\n#FAKECFG{}", json!({"version": version, "setup_exit": setup_exit})).as_bytes());
    b
}

fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn template() -> String {
    std::fs::read_to_string(repo().join("scripts/installer.ps1")).unwrap()
}

/// The template filled as the release build fills it.
fn filled(version: &str, sha: &str) -> String {
    template().replace("__VERSION__", version).replace("__SHA256__", sha)
}

fn system32() -> PathBuf {
    Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32")
}

fn powershell() -> Option<PathBuf> {
    Some(system32().join(r"WindowsPowerShell\v1.0\powershell.exe")).filter(|p| p.is_file())
}

fn pwsh() -> Option<PathBuf> {
    let on_path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).map(|d| d.join("pwsh.exe")).collect::<Vec<_>>();
    [vec![Path::new(&std::env::var_os("ProgramFiles").unwrap_or_default()).join(r"PowerShell\7\pwsh.exe")], on_path].concat().into_iter().find(|p| p.is_file())
}

fn shells() -> Vec<PathBuf> {
    let found: Vec<PathBuf> = [powershell(), pwsh()].into_iter().flatten().collect();
    if found.is_empty() {
        println!("skipped: neither powershell.exe nor pwsh.exe found");
    }
    found
}

/// A filled installer for VERSION and the source's hash, an install folder, a test home and a PATH holding only System32 and the gh folder (so no real gh runs).
struct Lab {
    t: TempDir,
    ps: PathBuf,
    script: PathBuf,
    source: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    gh: PathBuf,
}

impl Lab {
    fn new(ps: &Path) -> Lab {
        Lab::with_source(ps, &fake_exe(VERSION, 0))
    }

    fn with_source(ps: &Path, source: &[u8]) -> Lab {
        let t = TempDir::new("installer");
        let script = t.path().join("install.ps1");
        std::fs::write(&script, filled(VERSION, &sha256_hex(source))).unwrap();
        let src = t.path().join("download.bin");
        std::fs::write(&src, source).unwrap();
        let (dir, home, gh) = (t.path().join(r"la\membaton\bin"), t.path().join("home"), t.path().join("gh"));
        std::fs::create_dir_all(&gh).unwrap();
        Lab { ps: ps.to_path_buf(), script, source: src, dir, home, gh, t }
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(&self.ps);
        c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&self.script)
            .arg("-Source")
            .arg(&self.source)
            .arg("-InstallDir")
            .arg(&self.dir)
            .arg("-Home")
            .arg(&self.home)
            .env("PATH", std::env::join_paths([self.gh.clone(), system32()]).unwrap())
            .env(membaton::daemon::TEST_HOME_VAR, &self.home)
            .stdin(Stdio::null());
        c
    }

    fn run(&self) -> (Option<i32>, String) {
        let o: Output = self.cmd().output().unwrap();
        (o.status.code(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }

    fn exe(&self) -> PathBuf {
        self.dir.join("membaton.exe")
    }

    fn install(&self, bytes: &[u8]) {
        std::fs::create_dir_all(&self.dir).unwrap();
        std::fs::write(self.exe(), bytes).unwrap();
    }

    fn record(&self) {
        std::fs::create_dir_all(self.home.join("state")).unwrap();
        std::fs::write(self.home.join(r"state\setup.json"), r#"{"version":"1.2.3","at_ms":1}"#).unwrap();
    }

    /// The file names setup ran from, in order.
    fn setup_runs(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("setup-runs")).unwrap_or_default().lines().map(String::from).collect()
    }

    fn update_runs(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("update-runs")).unwrap_or_default().lines().map(String::from).collect()
    }

    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.dir).map(|r| r.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        v.sort();
        v
    }

    fn fake_gh(&self, fail: Option<&str>) {
        std::fs::copy(example("fake_host"), self.gh.join("gh.exe")).expect("examples/fake_host.exe");
        if let Some(f) = fail {
            std::fs::write(self.gh.join("gh-fail"), f).unwrap();
        }
    }

    fn gh_calls(&self) -> String {
        std::fs::read_to_string(self.gh.join("calls.txt")).unwrap_or_default()
    }
}

const SKIPPED: &str = "The build attestation check was skipped: gh is not installed or not signed in (gh auth status). The SHA-256 matched.";
/// The handover to `update` with the setup record (U55).
fn handover(run: &Path) -> String {
    format!("MemBaton is set up; running its update from {}.", run.display())
}

#[test]
fn the_template_holds_each_placeholder_once() {
    let t = template();
    assert_eq!((t.matches("__VERSION__").count(), t.matches("__SHA256__").count()), (1, 1));
}

#[test]
fn the_installer_installs_runs_setup_without_the_record_and_keeps_a_same_or_newer_exe() {
    for ps in shells() {
        let what = ps.display().to_string();
        // no exe, no record: installed, setup runs from it, no gh: the check skipped and said
        let l = Lab::new(&ps);
        let (code, out) = l.run();
        assert_eq!(code, Some(0), "{what}: {out}");
        assert!(out.contains(&format!("MemBaton {VERSION} was installed in")) && out.contains(SKIPPED), "{what}: {out}");
        assert_eq!(std::fs::read(l.exe()).unwrap(), fake_exe(VERSION, 0));
        assert_eq!(l.setup_runs(), ["membaton.exe"], "{what}");
        assert_eq!(l.names(), ["membaton.exe", "setup-runs"], "{what}: no download left");
        // the same version without the record: kept, setup again
        let (code, out) = l.run();
        assert_eq!(code, Some(0), "{what}: {out}");
        assert!(out.contains(&format!("Kept the installed MemBaton {VERSION} in")), "{what}: {out}");
        assert_eq!(l.setup_runs(), ["membaton.exe", "membaton.exe"], "{what}");
        // with the record and the same exe: the installed exe's update runs
        l.record();
        let (code, out) = l.run();
        assert_eq!(code, Some(0), "{what}: {out}");
        assert!(out.contains(&handover(&l.exe())), "{what}: {out}");
        assert_eq!((l.setup_runs().len(), l.update_runs()), (2, vec!["membaton.exe".to_string()]), "{what}");
        // no exe but the record: installed, then its update, no setup
        let l = Lab::new(&ps);
        l.record();
        let (code, out) = l.run();
        assert_eq!((code, out.contains(&handover(&l.exe()))), (Some(0), true), "{what}: {out}");
        assert!(l.exe().is_file() && l.setup_runs().is_empty() && l.update_runs() == ["membaton.exe"], "{what}");
        // a newer exe: kept byte for byte, setup from it
        let l = Lab::new(&ps);
        l.install(&fake_exe("9.0.0", 0));
        let (code, out) = l.run();
        assert_eq!(code, Some(0), "{what}: {out}");
        assert!(out.contains("Kept the installed MemBaton 9.0.0"), "{what}: {out}");
        assert_eq!(std::fs::read(l.exe()).unwrap(), fake_exe("9.0.0", 0));
        assert_eq!(l.setup_runs(), ["membaton.exe"], "{what}");
        // setup's exit code is the installer's
        let l = Lab::with_source(&ps, &fake_exe(VERSION, 3));
        assert_eq!(l.run().0, Some(3), "{what}");
    }
}

#[test]
fn over_an_older_exe_setup_or_update_runs_from_the_verified_download() {
    for ps in shells() {
        for record in [false, true] {
            let what = format!("{} record {record}", ps.display());
            let l = Lab::new(&ps);
            l.install(&fake_exe("1.0.0", 0));
            if record {
                l.record();
            }
            let (code, out) = l.run();
            assert_eq!(code, Some(0), "{what}: {out}");
            // without the record setup, with it update (U55): from the download
            let (runs, other) = if record { (l.update_runs(), l.setup_runs()) } else { (l.setup_runs(), l.update_runs()) };
            assert!(runs.len() == 1 && runs[0].starts_with("membaton.") && runs[0].ends_with(".download") && other.is_empty(), "{what}: {runs:?} {out}");
            // the fake swaps nothing; the real one replaces the exe (spec 7)
            assert_eq!(std::fs::read(l.exe()).unwrap(), fake_exe("1.0.0", 0));
            let log = if record { "update-runs" } else { "setup-runs" };
            assert_eq!(l.names(), ["membaton.exe", log], "{what}: the download is deleted afterwards");
        }
    }
}

#[test]
fn the_installer_does_not_check_elevation_and_refuses_a_differing_localappdata_and_a_hash_mismatch() {
    for ps in shells() {
        let what = ps.display().to_string();
        // no elevation check, whatever this test process's rights: the install and the setup run go through
        let l0 = Lab::new(&ps);
        let (code, out) = l0.run();
        assert_eq!(code, Some(0), "{what}: {out}");
        assert!(!out.contains("administrator") && l0.setup_runs().len() == 1, "{what}: {out}");
        let l = Lab::new(&ps);
        // LOCALAPPDATA unlike the Known Folder (no -InstallDir)
        let la = l.t.path().join("la");
        let o = Command::new(&ps)
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&l.script)
            .arg("-Source")
            .arg(&l.source)
            .arg("-Home")
            .arg(&l.home)
            .env("LOCALAPPDATA", &la)
            .env("PATH", system32())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        assert_eq!(o.status.code(), Some(1), "{what}: {out}");
        assert!(out.contains("differs from the Known Folder"), "{what}: {out}");
        assert!(!la.exists(), "{what}");
        // a download that does not match the embedded SHA-256: deleted, nothing installed, setup not run
        std::fs::write(&l.source, fake_exe("1.2.4", 0)).unwrap();
        let (code, out) = l.run();
        assert_eq!(code, Some(1), "{what}: {out}");
        assert!(out.contains("the downloaded file does not match the SHA-256 of this installer"), "{what}: {out}");
        assert!(l.names().is_empty(), "{what}: {:?}", l.names());
    }
}

#[test]
fn gh_verifies_the_attestation_only_when_signed_in() {
    let Some(ps) = powershell() else { return println!("skipped: powershell.exe not found") };
    // signed in: verified as release.py does, without the commit
    let l = Lab::new(&ps);
    l.fake_gh(None);
    let (code, out) = l.run();
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("The build attestation was verified with gh."), "{out}");
    let calls = l.gh_calls();
    assert!(calls.contains("gh auth status"), "{calls}");
    let verify = calls.lines().find(|c| c.starts_with("gh attestation verify ")).unwrap_or_else(|| panic!("{calls}"));
    assert!(verify.contains(".download -R wotjr1649/membaton --signer-workflow wotjr1649/membaton/.github/workflows/release.yml --source-ref refs/heads/main"), "{verify}");
    // not signed in: skipped and said, no failure
    let l = Lab::new(&ps);
    l.fake_gh(Some("auth status"));
    let (code, out) = l.run();
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains(SKIPPED) && l.exe().is_file(), "{out}");
    assert!(!l.gh_calls().contains("attestation"), "{}", l.gh_calls());
    // a failed verification: stop, the download deleted
    let l = Lab::new(&ps);
    l.fake_gh(Some("attestation verify"));
    let (code, out) = l.run();
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("gh attestation verify failed"), "{out}");
    assert!(l.names().is_empty(), "{:?}", l.names());
}

#[test]
fn through_invoke_expression_the_console_stays_alive_with_lastexitcode_set() {
    for ps in shells() {
        let what = ps.display().to_string();
        let t = TempDir::new("iex");
        let script = t.path().join("install.ps1");
        std::fs::write(&script, filled(VERSION, &"0".repeat(64))).unwrap();
        // a LOCALAPPDATA unlike the Known Folder: a failure before setup, nothing touched
        let la = t.path().join("la");
        let line = format!(
            "$env:LOCALAPPDATA = '{}'; $global:LASTEXITCODE = 5; Invoke-Expression ([IO.File]::ReadAllText('{}')); [Console]::Out.Write(\"|alive $LASTEXITCODE $ErrorActionPreference $([bool](Get-Variable version -ErrorAction SilentlyContinue)) $([bool](Get-Variable asFile -ErrorAction SilentlyContinue)) $([bool]$env:MEMBATON_YES)\")",
            la.display(),
            script.display()
        );
        let o = Command::new(&ps).args(["-NoProfile", "-NonInteractive", "-Command", &line]).env("PATH", system32()).stdin(Stdio::null()).output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(out.contains("MemBaton could not be installed: "), "{what}: {out}{}", String::from_utf8_lossy(&o.stderr));
        assert!(out.ends_with("|alive 1 Continue False False False"), "{what}: no exit, LASTEXITCODE 1, nothing leaked, no MEMBATON_YES: {out}");
        assert!(!la.exists(), "{what}");
    }
}

#[test]
fn through_invoke_expression_setup_s_exit_code_is_lastexitcode_and_the_console_stays_alive() {
    // iex clears the test-only parameters, which would send the install to the real %LOCALAPPDATA% (the Known Folder
    // check cannot be pointed elsewhere): the line that clears them is replaced by this test's folders, so the rest
    // of the script runs exactly as through iex ($PSCommandPath empty: no exit, a returned code).
    const CLEAR: &str = "if (-not $asFile) { $Source = $InstallDir = $HomeDir = '' }";
    for ps in shells() {
        for code in [0, 3] {
            let what = format!("{} setup exit {code}", ps.display());
            let l = Lab::with_source(&ps, &fake_exe(VERSION, code));
            let text = std::fs::read_to_string(&l.script).unwrap();
            assert!(text.contains(CLEAR), "the template's clearing line changed");
            let set = format!("$Source = '{}'; $InstallDir = '{}'; $HomeDir = '{}'", l.source.display(), l.dir.display(), l.home.display());
            let script = l.t.path().join("iex.ps1");
            std::fs::write(&script, text.replace(CLEAR, &set)).unwrap();
            let line = format!(
                "$global:LASTEXITCODE = 5; Invoke-Expression ([IO.File]::ReadAllText('{}')); [Console]::Out.Write(\"|alive $LASTEXITCODE $ErrorActionPreference $([bool](Get-Variable version -ErrorAction SilentlyContinue)) $([bool]$env:MEMBATON_YES)\")",
                script.display()
            );
            let o = Command::new(&ps)
                .args(["-NoProfile", "-NonInteractive", "-Command", &line])
                .env("PATH", std::env::join_paths([l.gh.clone(), system32()]).unwrap())
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&o.stdout).into_owned();
            assert!(out.contains(&format!("MemBaton {VERSION} was installed in")), "{what}: {out}{}", String::from_utf8_lossy(&o.stderr));
            assert!(out.ends_with(&format!("|alive {code} Continue False False")), "{what}: LASTEXITCODE is setup's code, nothing leaked, the console alive: {out}");
            assert_eq!(l.setup_runs(), ["membaton.exe"], "{what}");
            assert_eq!(l.names(), ["membaton.exe", "setup-runs"], "{what}: no download left");
        }
    }
}

#[test]
fn a_non_pe_mz_file_is_refused_without_being_executed() {
    for ps in shells() {
        let what = ps.display().to_string();
        // a verified download that is not a 64-bit PE: setup does not run from it
        let l = Lab::with_source(&ps, b"MZ fake release build");
        let (code, out) = l.run();
        assert_eq!(code, Some(1), "{what}: {out}");
        assert!(out.contains(&format!("{} is not a 64-bit Windows program; delete it and run the installer again", l.exe().display())), "{what}: {out}");
        assert!(l.setup_runs().is_empty(), "{what}");
        // an installed non-PE exe is unreadable (not probed with --version): the older-exe path runs setup from the download
        let l = Lab::new(&ps);
        l.install(b"MZ fake release build");
        let (code, out) = l.run();
        assert_eq!(code, Some(0), "{what}: {out}");
        let runs = l.setup_runs();
        assert!(runs.len() == 1 && runs[0].ends_with(".download"), "{what}: {runs:?} {out}");
    }
}

/// The Installer step's `run` block of the release workflow.
fn installer_step() -> String {
    let yml = std::fs::read_to_string(repo().join(".github/workflows/release.yml")).unwrap();
    let mut lines = yml.lines().skip_while(|l| l.trim() != "- name: Installer").skip_while(|l| l.trim() != "run: |");
    let run = lines.next().expect("the Installer step's run block");
    let indent = run.len() - run.trim_start().len() + 2;
    lines.take_while(|l| l.trim().is_empty() || l.len() - l.trim_start().len() >= indent).map(|l| l.get(indent..).unwrap_or("")).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_workflow_fills_only_the_two_placeholders_and_attaches_install_ps1() {
    let yml = std::fs::read_to_string(repo().join(".github/workflows/release.yml")).unwrap();
    assert!(yml.contains("dist/membaton.exe dist/membaton.exe.sha256 dist/install.ps1"), "the draft attaches install.ps1");
    let Some(ps) = pwsh() else { return println!("skipped: pwsh.exe not found (the workflow's shell)") };
    let t = TempDir::new("fill");
    std::fs::create_dir_all(t.path().join("scripts")).unwrap();
    std::fs::create_dir_all(t.path().join("dist")).unwrap();
    std::fs::copy(repo().join("scripts/installer.ps1"), t.path().join("scripts/installer.ps1")).unwrap();
    let sha = "ab".repeat(32);
    std::fs::write(t.path().join("dist/membaton.exe.sha256"), format!("{sha}\n")).unwrap();
    let o = Command::new(ps).args(["-NoProfile", "-NonInteractive", "-Command", &installer_step()]).current_dir(t.path()).env("VERSION", VERSION).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let got = std::fs::read(t.path().join("dist/install.ps1")).unwrap();
    assert_eq!(got, filled(VERSION, &sha).into_bytes());
    // release.py accepts exactly this asset
    release_py(&t.path().join("dist/install.ps1"), &sha);
}

/// release.py's installer checks, run through its own functions.
fn release_py(asset: &Path, sha: &str) {
    let probe = Command::new("python").arg("--version").output();
    if !probe.is_ok_and(|o| o.status.success()) {
        return println!("skipped: python not found");
    }
    let t = TempDir::new("release-py");
    let prog = t.path().join("check.py");
    std::fs::write(
        &prog,
        r##"import importlib.util, sys
s = importlib.util.spec_from_file_location("release", sys.argv[1])
m = importlib.util.module_from_spec(s)
s.loader.exec_module(m)
template = open(sys.argv[2], "rb").read()
asset = open(sys.argv[3], "rb").read()
v, sha = sys.argv[4], sys.argv[5]
assert m.template_errors(template) == []
assert m.installer_errors(asset, template, v, sha) == [], m.installer_errors(asset, template, v, sha)
missing = template.replace(b"__SHA256__", b"")
repeated = template + b"# __VERSION__\n"
assert len(m.template_errors(missing)) == 1 and len(m.template_errors(repeated)) == 1
assert m.installer_errors(asset, missing, v, sha) and m.installer_errors(asset, repeated, v, sha)
for bad in (asset + b" ", asset.replace(b"wotjr1649/membaton", b"other/membaton", 1), asset.replace(v.encode(), b"9.9.9", 1)):
    assert m.installer_errors(bad, template, v, sha), bad[:80]
assert m.installer_errors(asset, template, v, "cd" * 32)
print("ok")
"##,
    )
    .unwrap();
    let o = Command::new("python").args(["-I", "-B"]).arg(&prog).arg(repo().join("scripts/release.py")).arg(repo().join("scripts/installer.ps1")).arg(asset).arg(VERSION).arg(sha).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "ok", "{}", String::from_utf8_lossy(&o.stderr));
    // the offline lifetime check of release()'s download folder (0025)
    let o = Command::new("python").args(["-I", "-B"]).arg(repo().join("scripts/test_release.py")).output().unwrap();
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
}

#[test]
fn an_exe_placed_by_another_session_during_the_download_is_used_and_setup_runs() {
    let Some(ps) = powershell() else { return println!("skipped: powershell.exe not found") };
    // a large download keeps the copy and the hash running while the test places the racing exe
    let mut big = std::fs::read(example("fake_daemon")).unwrap();
    big.extend(vec![0u8; 64 << 20]);
    big.extend(format!("\n#FAKECFG{}", json!({"version": VERSION})).as_bytes());
    let racer = fake_exe("9.9.9", 0);
    for _ in 0..5 {
        let l = Lab::with_source(&ps, &big);
        std::fs::create_dir_all(&l.dir).unwrap();
        let child = l.cmd().stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let t0 = std::time::Instant::now();
        let mut raced = false;
        while t0.elapsed() < std::time::Duration::from_secs(60) {
            if l.names().iter().any(|n| n.ends_with(".download")) {
                raced = std::fs::File::create_new(l.exe()).and_then(|mut f| std::io::Write::write_all(&mut f, &racer)).is_ok();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let o = child.wait_with_output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        if raced && out.contains("Another session installed MemBaton meanwhile; setup runs from it.") {
            assert_eq!(o.status.code(), Some(0), "{out}");
            assert_eq!(std::fs::read(l.exe()).unwrap(), racer);
            assert_eq!(l.setup_runs(), ["membaton.exe"], "setup runs from the placed exe: {out}");
            assert_eq!(l.names(), ["membaton.exe", "setup-runs"], "the download deleted: {out}");
            return;
        }
    }
    panic!("the race was never set up in 5 rounds");
}

#[test]
fn the_installer_shows_curl_s_progress_bar_and_never_sets_membaton_yes() {
    let t = template();
    let curl = t.lines().find(|l| l.contains("curl.exe")).expect("the curl line");
    assert!(curl.contains("curl.exe\" -# -fL --proto =https --proto-redir =https --max-filesize 64M --max-time 300 "), "{curl}");
    assert!(!t.contains("$env:MEMBATON_YES") && !t.contains("--yes"), "setup's plan is the user's to accept");
}
