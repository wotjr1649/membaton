//! setup, update, uninstall and autostart (0003 spec sections 4 to 6, plans D4 and D5c) with fake hosts
//! (`examples/fake_host.rs`) and fake installed executables (`examples/fake_daemon.rs`), in test homes: the Run,
//! `Path` and `MEMBATON_PORT` changes are printed, never made.
#![cfg(debug_assertions)]
use crate::common;

use common::TempDir;
use common::m2c::*;
use membaton::daemon::{self, LockState};
use membaton::setup::{self, Ctx, RegKind, Ui};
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

/// Scripted answers: `console` false is no console; an exhausted answer list is the end of input.
#[derive(Default)]
struct Script {
    console: bool,
    answers: VecDeque<String>,
    asked: Vec<String>,
    lines: Vec<String>,
}

impl Ui for Script {
    fn say(&mut self, line: &str) {
        self.lines.push(line.to_string());
    }
    fn console(&self) -> bool {
        self.console
    }
    fn read(&mut self, prompt: &str) -> Option<String> {
        self.asked.push(prompt.to_string());
        self.answers.pop_front()
    }
}

impl Script {
    /// A console answering these lines, then the end of input.
    fn console(a: &[&str]) -> Script {
        Script { console: true, answers: a.iter().map(|s| s.to_string()).collect(), ..Script::default() }
    }
    fn text(&self) -> String {
        self.lines.join("\n")
    }
    fn has(&self, needle: &str) -> bool {
        self.lines.iter().any(|l| l.contains(needle))
    }
    fn at(&self, needle: &str) -> usize {
        self.lines.iter().position(|l| l.contains(needle)).unwrap_or_else(|| panic!("{needle}: {}", self.text()))
    }
}

/// The account check's refusal as the commands print it (0010 spec section 2).
const OTHER: &str = r"refused: this terminal runs as PC\admin, but PC\js is signed in; run it from PC\js's own terminal";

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
            other_account: None,
            codex_home: self.codex_home.path().to_path_buf(),
            limits: Limits { migrate: s(10), stop: s(5), start: s(10), health: s(10), retry: s(1), bind_retry: s(1), breakaway: false },
            yes: false,
            no_path: false,
            no_autostart: false,
            purge: false,
            download: None,
            catalog: None,
            command_timeout: Duration::from_secs(60),
        }
    }

    fn yes(&self) -> Ctx {
        Ctx { yes: true, ..self.ctx() }
    }

    /// `membaton <args>` named by the installed exe's full path (a test home's Path never holds it).
    fn full(&self, args: &str) -> String {
        format!("& \"{}\" {args}", self.install().join("membaton.exe").display())
    }

    /// Every file under the test home and the install folder with its bytes.
    fn snapshot(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(d: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out)
                } else if !p.ends_with("upgrade.lock") {
                    // setup holds upgrade.lock while it reads; the lock file is no change
                    out.push((p.clone(), std::fs::read(&p).unwrap_or_default()))
                }
            }
        }
        let mut v = Vec::new();
        walk(self.h.path(), &mut v);
        v.sort();
        v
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

/// The read-only host commands setup runs before its question, for hosts with nothing installed.
const READS: [&str; 4] = ["claude plugin list --json", "claude plugin marketplace list --json", "codex plugin list --json", "codex plugin marketplace list --json"];

#[test]
fn enter_installs_both_plugins_with_ok_skip_lines_and_a_summary_without_a_codex_entry() {
    let lab = Lab::new();
    let mut ui = Script::console(&[""]);
    assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    let apply = [
        "claude plugin marketplace add wotjr1649/marketplace",
        "claude plugin marketplace list --json",
        "claude plugin install membaton@wm --scope user",
        "codex plugin marketplace add wotjr1649/marketplace --json",
        "codex plugin add membaton@wm",
    ];
    assert_eq!(lab.calls(), [&READS[..], &apply[..]].concat());
    assert_eq!(ui.asked.len(), 1, "one question: {:?}", ui.asked);
    // the read-only host commands are announced together before the plan, the others each before they run
    let checking = ui.at("Checking Claude Code and Codex (read only: ");
    assert!(checking < ui.at("Plan ("), "{}", ui.text());
    for c in READS {
        assert!(ui.lines[checking].contains(&format!("`{c}`")), "{c}: {}", ui.text());
    }
    assert!(ui.lines[..ui.at("Plan (")].iter().all(|l| !l.starts_with("Running")), "no read-only command is announced alone: {}", ui.text());
    assert!(ui.lines[checking].ends_with("); this can take a minute."), "{}", ui.lines[checking]);
    for c in lab.calls().iter().skip(READS.len()) {
        let c = if c.starts_with("codex plugin marketplace add") { c.replace(" --json", "") } else { c.clone() };
        assert!(ui.has(&format!("Running `{c}` (this can take a minute)")), "{c}: {}", ui.text());
    }
    for l in [
        format!("[ok] port: {}, token ready", lab.h.port),
        format!("[skip] exe: Kept the installed MemBaton {}", daemon::VERSION),
        format!("[skip] Path: test home: would add {} to your user Path", lab.install().display()),
        "[ok] Claude Code plugin: installed (ran `claude plugin install membaton@wm --scope user`)".to_string(),
        "[ok] Codex plugin: installed (ran `codex plugin add membaton@wm`)".to_string(),
        "[skip] autostart: test home: would set HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run MemBaton to ".to_string(),
    ] {
        assert!(ui.lines.iter().any(|x| x.starts_with(&l)), "{l}: {}", ui.text());
    }
    // the summary repeats every step, then the next steps; the last line names the full path
    let sum = ui.at("Summary:");
    let marks: Vec<&String> = ui.lines.iter().filter(|l| ["[ok] ", "[skip] ", "[fail] "].iter().any(|p| l.starts_with(p))).collect();
    assert!(marks.len() >= 7, "{marks:?}");
    for m in &marks {
        assert!(ui.lines[sum..].contains(&format!("  {m}")), "{m} in the summary: {}", ui.text());
    }
    let next = ui.at("Next steps:");
    assert!(sum < next, "{}", ui.text());
    assert!(ui.lines[next..].iter().any(|l| l.contains("Open a new terminal")) && ui.lines[next..].iter().any(|l| l.contains("open /hooks and approve")));
    assert!(ui.lines[next..].iter().any(|l| l.contains("mcp__plugin_membaton_membaton__*")));
    assert!(!ui.has("config.toml") && !ui.has("[mcp_servers.membaton]") && !ui.has("helper"), "no Codex entry (U53): {}", ui.text());
    // the summarizer line is the last item of the same list
    assert_eq!(ui.lines.last().unwrap(), &format!("- Next: choose a summarizer. Run `{}`.", lab.full("summarizer detect")));
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(setup::record_path(&lab.h.home())).unwrap()).unwrap();
    assert_eq!(record["version"], daemon::VERSION);
    assert!(record["at_ms"].as_i64().unwrap() > 0);
}

#[test]
fn the_plan_names_each_step_s_effect_and_q_changes_nothing() {
    // a fresh state: no exe, no token, nothing in the hosts
    let lab = Lab::bare();
    std::fs::remove_file(lab.h.path().join("token")).unwrap();
    let before = lab.snapshot();
    let mut ui = Script::console(&["q"]);
    assert!(!setup::setup(&lab.ctx(), &mut ui), "q: exit 1");
    let live = lab.install().join("membaton.exe");
    let test = " (test home: printed, not made)";
    for l in [
        format!("  1. Port and token: port {}, create the token; optional: delete the user variable MEMBATON_PORT, which MemBaton no longer reads{test}", lab.h.port),
        format!("  2. Exe: install MemBaton {} as {} (then starts MemBaton)", daemon::VERSION, live.display()),
        format!("  3. Path: optional: add {} to your user Path{test}", lab.install().display()),
        "  4. Claude Code plugin: optional: run `claude plugin marketplace add wotjr1649/marketplace`, then `claude plugin install membaton@<m> --scope user` (the marketplace name it reports)".to_string(),
        "  5. Codex plugin: optional: run `codex plugin marketplace add wotjr1649/marketplace`, then `codex plugin add membaton@<m>` (the marketplace name it reports)".to_string(),
        format!("  6. Autostart: optional: set HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run MemBaton to \"{}\" ensure{test}", live.display()),
    ] {
        assert!(ui.lines.iter().any(|x| x.starts_with(&l)), "{l}: {}", ui.text());
    }
    assert!(ui.at("  1. Port") < ui.at("  6. Autostart") && ui.at("  6. Autostart") < ui.lines.len(), "{}", ui.text());
    assert_eq!(ui.lines.last().unwrap(), "Setup cancelled; nothing was changed.");
    assert_eq!(lab.calls(), READS, "only read-only host commands");
    assert_eq!(lab.snapshot(), before, "nothing changed: no token, no exe, no record, no setting");
    assert!(!live.exists() && !setup::record_path(&lab.h.home()).exists());
    // a done state: the exe kept, both plugins installed
    let lab = Lab::new();
    lab.installed_both();
    let mut ui = Script::console(&["q"]);
    assert!(!setup::setup(&lab.ctx(), &mut ui));
    assert!(ui.has(&format!("  2. Exe: done, keep the installed MemBaton {} in", daemon::VERSION)), "{}", ui.text());
    assert!(ui.has("  4. Claude Code plugin: done, installed") && ui.has("  5. Codex plugin: done, installed"), "{}", ui.text());
    assert_eq!(lab.calls(), ["claude plugin list --json", "codex plugin list --json"]);
}

#[test]
fn y_proceeds_eof_cancels_and_other_input_asks_again() {
    let lab = Lab::new();
    lab.installed_both();
    let mut ui = Script::console(&["what", "Y"]);
    assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    assert_eq!(ui.asked.len(), 2, "{:?}", ui.asked);
    assert!(ui.has("Please press Enter, c or q.") && setup::record_path(&lab.h.home()).is_file());
    let lab = Lab::new();
    let mut ui = Script::console(&[]);
    assert!(!setup::setup(&lab.ctx(), &mut ui), "end of input acts as q");
    assert_eq!(ui.lines.last().unwrap(), "Setup cancelled; nothing was changed.");
    assert!(!setup::record_path(&lab.h.home()).exists());
    // the end of input during c cancels too
    let lab = Lab::new();
    let mut ui = Script::console(&["c", "y"]);
    assert!(!setup::setup(&lab.ctx(), &mut ui));
    assert!(!setup::record_path(&lab.h.home()).exists() && !lab.calls().iter().any(|c| c.contains(" add ")), "{:?}", lab.calls());
}

#[test]
fn c_asks_each_optional_step_with_mixed_answers() {
    let lab = Lab::new();
    // MEMBATON_PORT (its deletion is offered with a test home), Path, Claude Code, Codex, autostart
    let mut ui = Script::console(&["c", "y", "n", "", "maybe", "n", "Y"]);
    assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    assert_eq!(ui.asked.len(), 7, "{:?}", ui.asked);
    assert!(ui.asked[1..].iter().all(|q| q.ends_with("[Y/n] ")), "{:?}", ui.asked);
    assert!(ui.has("Please answer y or n."));
    assert!(ui.has("[skip] MEMBATON_PORT: test home: would delete the user variable MEMBATON_PORT"), "{}", ui.text());
    assert!(ui.has("[skip] Path: not accepted. To add ") && ui.has("[ok] Claude Code plugin: installed"), "{}", ui.text());
    assert!(ui.has("[skip] Codex plugin: not accepted. To install it: `codex plugin marketplace add wotjr1649/marketplace`, then"), "{}", ui.text());
    assert!(ui.has("[skip] autostart: test home: would set"), "{}", ui.text());
    assert!(lab.calls().contains(&"claude plugin install membaton@wm --scope user".to_string()) && !lab.calls().iter().any(|c| c.starts_with("codex plugin add")), "{:?}", lab.calls());
}

#[test]
fn without_a_console_optional_steps_are_skipped_unless_yes_and_the_no_flags_decline() {
    let lab = Lab::new();
    let mut ui = Script::default();
    assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(ui.asked.is_empty() && ui.has("No console to answer"), "{}", ui.text());
    assert_eq!(lab.calls(), READS, "nothing installed");
    assert!(ui.has("[skip] Claude Code plugin: not accepted. To install it: `claude plugin marketplace add wotjr1649/marketplace`, then `claude plugin install membaton@<m> --scope user`"), "{}", ui.text());
    assert!(ui.has("`codex plugin add membaton@<m>`") && ui.has("[skip] Path: not accepted") && ui.has("[skip] autostart: not accepted"), "{}", ui.text());
    assert!(!ui.has("[mcp_servers.membaton]"), "no Codex entry is printed, and no table exists to delete");
    assert!(setup::record_path(&lab.h.home()).is_file(), "the record whatever the consents");
    // the installed exe kept and no daemon running: the summary says when it starts
    assert!(ui.has("- MemBaton's daemon is not running yet: it starts with your next Claude Code or Codex session."), "{}", ui.text());
    // --yes without a console: the plan is consented; --no-path and --no-autostart decline those two
    for console in [false, true] {
        let lab = Lab::new();
        let mut ui = Script { console, ..Script::default() };
        let c = Ctx { no_path: true, no_autostart: true, ..lab.yes() };
        assert!(setup::setup(&c, &mut ui), "{}", ui.text());
        assert!(ui.asked.is_empty(), "--yes asks nothing, console {console}: {:?}", ui.asked);
        assert!(ui.has("  1. Port and token") && ui.has("--yes or MEMBATON_YES=1: proceeding with this plan."), "{}", ui.text());
        assert!(ui.has("  3. Path: declined (--no-path)") && ui.has("  6. Autostart: declined (--no-autostart)"), "{}", ui.text());
        assert!(ui.has("[skip] Path: not accepted") && ui.has("[skip] autostart: not accepted"), "{}", ui.text());
        assert!(ui.has("[ok] Claude Code plugin: installed") && ui.has("[ok] Codex plugin: installed"), "{}", ui.text());
    }
}

#[test]
fn the_cli_takes_yes_membaton_yes_and_the_no_flags() {
    let go = |lab: &Lab, yes: Option<&str>, args: &[&str]| {
        let mut c = command(EXE, lab.h.path());
        let path = std::env::join_paths([lab.hosts.path().to_path_buf(), Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32")]).unwrap();
        c.arg("setup").args(args).env("PATH", path).env("CODEX_HOME", lab.codex_home.path()).env_remove("MEMBATON_YES");
        if let Some(v) = yes {
            c.env("MEMBATON_YES", v);
        }
        run(c, b"", Duration::from_secs(120))
    };
    let installs = |lab: &Lab| lab.calls().contains(&"claude plugin install membaton@wm --scope user".to_string());
    for yes in [None, Some("0")] {
        let lab = Lab::new();
        let o = go(&lab, yes, &[]);
        assert_eq!(o.code, Some(0), "{yes:?}: {}{}", o.stdout, o.stderr);
        assert!(o.stdout.contains("No console to answer") && !installs(&lab), "{yes:?}: {}", o.stdout);
    }
    let lab = Lab::new();
    let o = go(&lab, Some("1"), &["--no-path", "--no-autostart"]);
    assert_eq!(o.code, Some(0), "{}{}", o.stdout, o.stderr);
    assert!(o.stdout.contains("--yes or MEMBATON_YES=1: proceeding") && installs(&lab), "{}", o.stdout);
    assert!(o.stdout.contains("3. Path: declined (--no-path)") && o.stdout.contains("6. Autostart: declined (--no-autostart)"), "{}", o.stdout);
    let lab = Lab::new();
    let o = go(&lab, None, &["--yes"]);
    assert_eq!(o.code, Some(0), "{}{}", o.stdout, o.stderr);
    assert!(installs(&lab) && !o.stdout.contains("Press Enter to set up"), "{}", o.stdout);
}

#[test]
fn a_failing_host_command_names_its_cause_and_next_action_and_fails_setup_without_stopping_it() {
    let lab = Lab::new();
    lab.fail("claude", "plugin install");
    let mut ui = Script::console(&["y"]);
    assert!(!setup::setup(&lab.ctx(), &mut ui));
    let fail = format!("[fail] Claude Code plugin: `claude plugin install membaton@wm --scope user` failed: simulated failure. Next: run it yourself, then `{}` again", lab.full("setup"));
    assert!(ui.has(&fail), "{}", ui.text());
    assert!(ui.lines[ui.at("Summary:")..].iter().any(|l| l.contains(&fail)), "the summary holds the failure");
    assert!(lab.calls().contains(&"codex plugin add membaton@wm".to_string()), "Codex still runs");
    assert!(ui.has("- Next: choose a summarizer"));
    assert!(setup::record_path(&lab.h.home()).is_file(), "steps 1 and 2 succeeded");
}

// ---- D5d: a listed marketplace is refreshed before the install ----

fn stale(lab: &Lab, host: &str, extra: serde_json::Value) {
    let mut s = json!({"marketplace": true, "stale": true});
    s.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    lab.state(host, s);
}

#[test]
fn a_listed_marketplace_is_refreshed_announced_and_named_in_the_plan_before_the_install_and_an_unlisted_one_is_added() {
    let lab = Lab::new();
    stale(&lab, "claude", json!({}));
    let mut ui = Script::console(&[""]);
    assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    let apply = [
        "claude plugin marketplace update wm",
        "claude plugin install membaton@wm --scope user",
        "codex plugin marketplace add wotjr1649/marketplace --json",
        "codex plugin add membaton@wm",
    ];
    assert_eq!(lab.calls(), [&READS[..], &apply[..]].concat(), "Claude refreshes then installs, Codex (unlisted) adds and never refreshes");
    let checking = ui.at("Checking Claude Code and Codex (read only: ");
    assert!(ui.lines[checking].contains("`claude plugin marketplace list --json`"), "{}", ui.lines[checking]);
    assert!(ui.has("  4. Claude Code plugin: optional: run `claude plugin marketplace update wm`, then `claude plugin install membaton@wm --scope user`"), "{}", ui.text());
    assert!(ui.has("  5. Codex plugin: optional: run `codex plugin marketplace add wotjr1649/marketplace`, then `codex plugin add membaton@<m>`"), "{}", ui.text());
    assert!(ui.at("Running `claude plugin marketplace update wm` (this can take a minute)") < ui.at("Running `claude plugin install membaton@wm --scope user`"), "{}", ui.text());
    assert!(ui.has("[ok] Claude Code plugin: installed (ran `claude plugin marketplace update wm`, then `claude plugin install membaton@wm --scope user`)"), "{}", ui.text());
    assert!(ui.has("[ok] Codex plugin: installed (ran `codex plugin add membaton@wm`)"), "{}", ui.text());
}

#[test]
fn codex_upgrades_its_listed_marketplace_by_the_hosts_own_name_and_yes_without_a_console_prints_the_refresh() {
    let lab = Lab::new();
    lab.codex_config();
    stale(&lab, "codex", json!({}));
    let mut ui = Script::default();
    assert!(setup::setup(&lab.yes(), &mut ui), "{}", ui.text());
    assert!(ui.has("  5. Codex plugin: optional: run `codex plugin marketplace upgrade wm`, then `codex plugin add membaton@wm`"), "{}", ui.text());
    assert!(ui.asked.is_empty() && ui.has("--yes or MEMBATON_YES=1: proceeding with this plan."), "{}", ui.text());
    let calls = lab.calls();
    let at = |c: &str| calls.iter().position(|x| x == c).unwrap_or_else(|| panic!("{c}: {calls:?}"));
    assert!(at("codex plugin marketplace upgrade wm") < at("codex plugin add membaton@wm"), "{calls:?}");
    assert!(!calls.iter().any(|c| c.starts_with("codex plugin marketplace add")), "{calls:?}");
    assert!(ui.has("[ok] Codex plugin: installed (ran `codex plugin marketplace upgrade wm`, then `codex plugin add membaton@wm`)"), "{}", ui.text());
}

#[test]
fn a_failing_refresh_fails_with_cause_and_next_action_and_skips_that_host_s_install() {
    let lab = Lab::new();
    stale(&lab, "claude", json!({}));
    lab.fail("claude", "plugin marketplace update");
    let mut ui = Script::console(&["y"]);
    assert!(!setup::setup(&lab.ctx(), &mut ui));
    let fail = format!("[fail] Claude Code plugin: `claude plugin marketplace update wm` failed: simulated failure. Next: run it yourself, then `{}` again", lab.full("setup"));
    assert!(ui.has(&fail), "{}", ui.text());
    assert!(ui.lines[ui.at("Summary:")..].iter().any(|l| l.contains(&fail)), "the summary holds the failure");
    assert!(!lab.calls().iter().any(|c| c.starts_with("claude plugin install")), "{:?}", lab.calls());
    assert!(lab.calls().contains(&"codex plugin add membaton@wm".to_string()), "Codex still runs");
}

#[test]
fn a_refresh_that_succeeds_while_the_install_says_not_found_fails_naming_both_commands() {
    let lab = Lab::new();
    stale(&lab, "claude", json!({"stays_stale": true}));
    let mut ui = Script::console(&["y"]);
    assert!(!setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    let refresh = "claude plugin marketplace update wm";
    let install = "claude plugin install membaton@wm --scope user";
    let fail = format!("[fail] Claude Code plugin: `{install}` failed after `{refresh}` succeeded: plugin membaton not found in marketplace wm. Next: run `{refresh}`, then `{install}` yourself, then `{}` again", lab.full("setup"));
    assert!(ui.has(&fail), "{}", ui.text());
    let calls = lab.calls();
    assert!(calls.contains(&refresh.to_string()) && calls.contains(&install.to_string()), "{calls:?}");
}

#[test]
fn an_old_codex_is_not_gated_and_a_leftover_table_is_named_in_the_summary() {
    let lab = Lab::new();
    lab.state("codex", json!({"version": "0.173.0"}));
    let config = lab.codex_home.path().join("config.toml");
    std::fs::write(&config, "[mcp_servers.membaton]\nurl = \"http://127.0.0.1:43851/mcp\"\n").unwrap();
    let mut ui = Script::console(&[""]);
    assert!(setup::setup(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(ui.has("[ok] Codex plugin: installed"), "U22's gate is gone: {}", ui.text());
    let line = format!("- Delete the [mcp_servers.membaton] table from {}; while it exists Codex runs it instead of the plugin's MCP relay and shows no MemBaton tools.", config.display());
    assert!(ui.lines[ui.at("Next steps:")..].contains(&line), "{}", ui.text());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "[mcp_servers.membaton]\nurl = \"http://127.0.0.1:43851/mcp\"\n", "never edited (U42)");
}

#[test]
fn setup_refuses_a_localappdata_other_than_the_known_folder() {
    let known = Path::new(r"C:\Users\a b\AppData\Local");
    assert!(setup::localappdata_check(Some(r"c:\users\a b\appdata\local\"), known).is_ok());
    for v in [None, Some("D:/elsewhere")] {
        let e = setup::localappdata_check(v, known).unwrap_err();
        assert!(e.contains(&known.display().to_string()) && e.contains(v.unwrap_or("")), "{e}");
    }
}

#[test]
fn setup_update_and_uninstall_refuse_another_account_and_stop_while_an_update_runs() {
    let lab = Lab::new();
    let mut c = lab.ctx();
    c.other_account = Some(OTHER.into());
    let before = lab.snapshot();
    for (name, run) in [("setup", setup::setup as fn(&Ctx, &mut dyn Ui) -> bool), ("update", setup::update), ("uninstall", setup::uninstall)] {
        let mut ui = Script::console(&[""]);
        assert!(!run(&c, &mut ui));
        assert_eq!(ui.lines, [format!("membaton {name}: {OTHER}.")], "refused before anything else");
        assert!(ui.asked.is_empty());
    }
    assert!(lab.snapshot() == before, "nothing changed");
    let held = upgrade::hold_lock(&lab.h.home(), Duration::ZERO).unwrap().unwrap();
    for run in [setup::setup as fn(&Ctx, &mut dyn Ui) -> bool, setup::update, setup::uninstall] {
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
    assert!(ui.has("[skip] Claude Code plugin: claude was not found on PATH") && ui.has("[skip] Codex plugin: codex was not found on PATH"), "{}", ui.text());
    // no host present: no host-specific next step, the Codex entry and the summarizer line stay
    assert!(!ui.has("mcp__plugin_membaton_membaton__*") && !ui.has("open /hooks"), "{}", ui.text());
    assert!(ui.has("- Next: choose a summarizer.") && !ui.has("config.toml"), "{}", ui.text());
    assert!(!ui.has("Checking ") && !ui.has("daemon is not running yet"), "no host to check, the daemon runs: {}", ui.text());
    assert!(!lab.bin().exists(), "no helper copy");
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
    let (port_at, install_at) = (text.find(&format!("[ok] port: {}, token ready", lab.h.port)).expect("port line"), text.find("Installed MemBaton").expect("install line"));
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
    let mut ui = Script::console(&["c", "n", "n", "n", "n", "n"]);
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
    // a step-2 failure: the install folder cannot be made
    let lab = Lab::bare();
    std::fs::write(lab.install(), b"a file").unwrap();
    let mut ui = Script::default();
    assert!(!setup::setup(&lab.ctx(), &mut ui));
    assert!(ui.lines.iter().any(|l| l.starts_with("[fail] exe")), "{}", ui.text());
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
    let notice = setup::not_finished(&lab.h.home());
    assert_eq!(notice, format!("MemBaton setup is not finished; in PowerShell: `& \"{}\" setup`.", installed.display()), "the full path");
    assert!(message(&installed).contains(&notice), "{}", lab.h.log());
    assert!(!message(Path::new(EXE)).contains(&notice), "not the installed exe");
    std::fs::create_dir_all(lab.h.path().join("state")).unwrap();
    std::fs::write(setup::record_path(&lab.h.home()), r#"{"version":"0.1.0","at_ms":1}"#).unwrap();
    assert!(!message(&installed).contains(&notice), "with the record");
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
    assert!(ui.has(&format!("[fail] port: The daemon runs on port {other}, not {}; run `{}` first", lab.h.port, lab.full("daemon stop"))), "{}", ui.text());
    assert_eq!(ui.lines.last().unwrap(), "Setup stopped at step 1; nothing was changed.");
    assert!(lab.calls().is_empty(), "setup stopped before the hosts");
    drop(lock);
}

#[test]
fn setup_and_update_delete_the_helper_copies_and_their_empty_folder() {
    for update in [false, true] {
        let lab = Lab::new();
        lab.installed_both();
        std::fs::create_dir_all(lab.bin()).unwrap();
        for n in ["mcp-headers-codex-43851.exe", "mcp-headers-codex-1234.old-5.exe"] {
            std::fs::write(lab.bin().join(n), b"x").unwrap();
        }
        let mut ui = Script::default();
        assert!(if update { setup::update(&lab.yes(), &mut ui) } else { setup::setup(&lab.ctx(), &mut ui) }, "{}", ui.text());
        assert!(!lab.bin().exists(), "update {update}: {}", ui.text());
    }
    // another file keeps the folder; a copy in use is skipped
    let lab = Lab::new();
    lab.installed_both();
    std::fs::create_dir_all(lab.bin()).unwrap();
    std::fs::write(lab.bin().join("notes.txt"), b"x").unwrap();
    let busy_copy = lab.bin().join("mcp-headers-codex-43851.exe");
    std::fs::write(&busy_copy, b"x").unwrap();
    let busy = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(1).open(&busy_copy).unwrap()
    };
    assert!(setup::update(&lab.yes(), &mut Script::default()));
    drop(busy);
    assert!(busy_copy.exists() && lab.bin().join("notes.txt").exists());
    // update holds upgrade.lock throughout: held elsewhere, it refuses and sweeps nothing
    let lab = Lab::new();
    lab.installed_both();
    std::fs::create_dir_all(lab.bin()).unwrap();
    std::fs::write(lab.bin().join("mcp-headers-codex-43851.exe"), b"x").unwrap();
    let held = upgrade::hold_lock(&lab.h.home(), Duration::ZERO).unwrap().unwrap();
    let mut ui = Script::default();
    assert!(!setup::update(&lab.yes(), &mut ui), "{}", ui.text());
    drop(held);
    assert!(lab.bin().join("mcp-headers-codex-43851.exe").exists() && ui.has(setup::BUSY), "{}", ui.text());
}

// ---- update ----

#[test]
fn update_prints_its_plan_asks_nothing_and_runs_every_step() {
    // with and without a console, with and without --yes: the same plan, no question, every step run
    for (console, yes) in [(false, false), (true, false), (false, true), (true, true)] {
        let lab = Lab::new();
        lab.installed_both();
        let g = upgrade::Guard { target: Some("9.0.0".into()), attempts: vec![1, 2, 3], ..upgrade::Guard::default() };
        upgrade::write_guard(&lab.h.home(), &g).unwrap();
        let mut ui = Script { console, ..Script::default() };
        let c = if yes { lab.yes() } else { lab.ctx() };
        assert!(setup::update(&c, &mut ui), "{}", ui.text());
        assert!(ui.asked.is_empty(), "console {console}, yes {yes}: {:?}", ui.asked);
        for s in [
            "  1. Claude Code plugin: run `claude plugin marketplace update wm`, then `claude plugin update membaton@wm` (Claude Code applies it at its next start) (cannot compare: no catalog in a test home)",
            "  2. Codex plugin: run `codex plugin marketplace upgrade wm` (at once; approve the hooks in /hooks if Codex asks) (cannot compare: no catalog in a test home)",
            &format!("  3. Exe: keep MemBaton {}", daemon::VERSION),
            "  4. MEMBATON_PORT: delete the user variable",
            "  5. Home files: write README.md and settings.example.json",
        ] {
            assert!(ui.has(s), "{s}: {}", ui.text());
        }
        assert!(ui.has("Plan:") && ui.at("Plan:") < ui.at("  1. Claude Code plugin"), "{}", ui.text());
        for s in ["optional", "Plan (", "not accepted", "cancelled", "No console", "proceeding with this plan", "--yes"] {
            assert!(!ui.has(s), "{s}: {}", ui.text());
        }
        let mut want: Vec<&str> = READS.to_vec();
        // each host's list is read again after its commands
        want.extend(["claude plugin marketplace update wm", "claude plugin update membaton@wm", "claude plugin list --json", "codex plugin marketplace upgrade wm", "codex plugin list --json"]);
        assert_eq!(lab.calls(), want, "console {console}, yes {yes}");
        assert_eq!(upgrade::read_guard(&lab.h.home()), upgrade::Guard::default());
        for s in ["[ok] Claude Code plugin: ran the update; it lists 0.1.0", "[ok] Codex plugin: ran the update; it lists 0.1.0", &format!("[skip] exe: no newer MemBaton than the installed {}", daemon::VERSION), "MEMBATON_PORT: test home: would delete", "- Restart Claude Code", "- If Codex asks, open /hooks and approve the MemBaton hooks again."] {
            assert!(ui.has(s), "{s}: {}", ui.text());
        }
        assert!(ui.at("[ok] Codex plugin") < ui.at("[skip] exe:") && ui.at("[skip] exe:") < ui.at("Summary:"), "plugins before the exe: {}", ui.text());
        assert!(!ui.has("Start new sessions") && !ui.has("[mcp_servers.membaton]"), "{}", ui.text());
    }
    // MEMBATON_PORT absent: no deletion step and no gap in the numbers
    let lab = Lab::new();
    lab.installed_both();
    std::fs::write(lab.h.path().join("test-no-port-var"), "").unwrap();
    let mut ui = Script::console(&[]);
    assert!(setup::update(&lab.ctx(), &mut ui), "{}", ui.text());
    let nums: Vec<&str> = ui.lines.iter().filter_map(|l| l.strip_prefix("  ")?.split_once(". ").map(|(n, _)| n)).collect();
    assert_eq!(nums, ["1", "2", "3", "4"], "{}", ui.text());
    assert!(ui.has("  4. Home files:") && !ui.has("MEMBATON_PORT:") && ui.asked.is_empty(), "{}", ui.text());
    // a leftover Codex table is named, never edited
    let lab = Lab::new();
    lab.installed_both();
    let config = lab.codex_home.path().join("config.toml");
    let text = format!("{}\n[mcp_servers.membaton]\nurl = \"x\"\n", std::fs::read_to_string(&config).unwrap());
    std::fs::write(&config, &text).unwrap();
    let mut ui = Script::console(&[]);
    assert!(setup::update(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(ui.asked.is_empty() && lab.calls().contains(&"codex plugin marketplace upgrade wm".to_string()), "{:?}", lab.calls());
    assert!(ui.has(&format!("Delete the [mcp_servers.membaton] table from {}; while it exists Codex runs it instead of the plugin's MCP relay and shows no MemBaton tools.", config.display())), "{}", ui.text());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
}


/// A folder with both hosts' catalog files naming MemBaton at `claude` and `codex` (with the `v` the marketplace writes), and
/// the fake hosts told to raise their plugin to those versions; the context reads the folder instead of curl.
fn catalog(lab: &Lab, claude: &str, codex: &str) -> (TempDir, Ctx) {
    let dir = TempDir::new("catalog");
    for (host, rel, ver) in [("claude", ".claude-plugin/marketplace.json", claude), ("codex", ".agents/plugins/marketplace.json", codex)] {
        let f = dir.path().join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        let entry = json!({"name": "membaton", "source": {"source": "git-subdir", "path": format!("plugin/{host}"), "ref": format!("v{ver}"), "sha": "abc"}});
        std::fs::write(f, json!({"name": "wm", "plugins": [{"name": "other", "source": {"ref": "v9.9.9"}}, entry]}).to_string()).unwrap();
        std::fs::write(lab.hosts.path().join(format!("{host}-latest")), ver).unwrap();
    }
    let c = Ctx { catalog: Some(dir.path().to_path_buf()), ..lab.ctx() };
    (dir, c)
}

/// Both plugins installed at these versions, no `MEMBATON_PORT`, the home files as MemBaton writes them: nothing for `update` to do.
fn current_lab(claude: &str, codex: &str) -> Lab {
    let lab = Lab::new();
    lab.state("claude", json!({"marketplace": true, "installed": true, "plugin_version": claude}));
    lab.state("codex", json!({"marketplace": true, "installed": true, "plugin_version": codex}));
    lab.codex_config();
    std::fs::write(lab.h.path().join("test-no-port-var"), "").unwrap();
    membaton::homefiles::write(lab.h.path()).unwrap();
    lab
}

type Change<'a> = (&'a str, &'a dyn Fn(&Lab, &mut Ctx));

const LISTS: [&str; 4] = ["claude plugin list --json", "claude plugin marketplace list --json", "codex plugin list --json", "codex plugin marketplace list --json"];

#[test]
fn update_with_everything_current_says_so_runs_no_host_command_and_still_resets_the_guard_and_sweeps() {
    // installed at or above the newest, in the top-level array (Claude Code) and in installed[] (Codex)
    for (installed, newest) in [("0.5.0", "0.5.0"), ("0.6.0", "0.5.0")] {
        let lab = current_lab(installed, installed);
        let (_dir, c) = catalog(&lab, newest, newest);
        upgrade::write_guard(&lab.h.home(), &upgrade::Guard { target: Some("9.0.0".into()), attempts: vec![1], ..upgrade::Guard::default() }).unwrap();
        std::fs::create_dir_all(lab.bin()).unwrap();
        std::fs::write(lab.bin().join("mcp-headers-codex-43851.exe"), b"x").unwrap();
        let modified = |n: &str| std::fs::metadata(lab.h.path().join(n)).unwrap().modified().unwrap();
        let (r, s) = (modified("README.md"), modified("settings.example.json"));
        let mut ui = Script::console(&[]);
        assert!(setup::update(&c, &mut ui), "{}", ui.text());
        assert_eq!(ui.lines.last().unwrap(), &format!("MemBaton is up to date: Claude Code plugin {installed}, Codex plugin {installed}, exe {}.", daemon::VERSION));
        assert!(ui.asked.is_empty() && !ui.has("Plan:") && !ui.has("Summary:") && !ui.has("Next steps:"), "{}", ui.text());
        assert_eq!(lab.calls(), LISTS, "no update command, no re-read");
        assert_eq!(upgrade::read_guard(&lab.h.home()), upgrade::Guard::default());
        assert!(!lab.bin().exists(), "the sweep ran");
        assert!((modified("README.md"), modified("settings.example.json")) == (r, s), "files that match are not written");
    }
    // a host without the plugin or not on PATH is left out; an exe line alone is still the line
    let lab = current_lab("0.5.0", "0.5.0");
    lab.state("codex", json!({"marketplace": true, "installed": false}));
    let (_dir, c) = catalog(&lab, "0.5.0", "0.5.0");
    let mut ui = Script::default();
    assert!(setup::update(&c, &mut ui), "{}", ui.text());
    assert_eq!(ui.lines.last().unwrap(), &format!("MemBaton is up to date: Claude Code plugin 0.5.0, exe {}.", daemon::VERSION));
    let none = TempDir::new("no-hosts-update");
    let c = Ctx { path_var: Some(none.path().as_os_str().to_owned()), ..lab.ctx() };
    let mut ui = Script::default();
    assert!(setup::update(&c, &mut ui), "{}", ui.text());
    assert_eq!(ui.lines, [format!("MemBaton is up to date: exe {}.", daemon::VERSION)]);
}

#[test]
fn update_with_something_to_change_prints_the_plan_even_when_the_plugins_are_current() {
    // MEMBATON_PORT present, a home file that differs, a newer cached release, an unreadable list, a missing marketplace
    let cases: [Change; 5] = [
        ("port", &|lab, _| std::fs::remove_file(lab.h.path().join("test-no-port-var")).unwrap()),
        ("file", &|lab, _| std::fs::write(lab.h.path().join("README.md"), b"old").unwrap()),
        ("release", &|lab, _| cached_release(lab, "9.0.0", b"new")),
        ("unreadable", &|lab, _| std::fs::write(lab.hosts.path().join("claude-fail"), "plugin list").unwrap()),
        ("marketplace", &|lab, _| lab.state("claude", json!({"installed": true, "plugin_version": "0.5.0"}))),
    ];
    for (case, change) in cases {
        let lab = current_lab("0.5.0", "0.5.0");
        change(&lab, &mut lab.ctx());
        let (_dir, c) = catalog(&lab, "0.5.0", "0.5.0");
        // never the network: the newer release's download is a missing file
        let c = Ctx { download: Some(lab.h.path().join("no-such-download")), ..c };
        let mut ui = Script::default();
        let ok = setup::update(&c, &mut ui);
        assert!(ui.has("Plan:") && ui.has("Summary:") && !ui.has("MemBaton is up to date"), "{case}: {}", ui.text());
        assert_eq!(ok, !matches!(case, "unreadable" | "marketplace" | "release"), "{case}: {}", ui.text());
        match case {
            "file" => assert!(ui.has("[ok] home files: wrote README.md in"), "{}", ui.text()),
            "unreadable" => assert!(ui.has("[fail] Claude Code plugin:") && ui.has("  2. Codex plugin: up to date (0.5.0)"), "{}", ui.text()),
            "marketplace" => assert!(ui.has("[fail] Claude Code plugin: the marketplace wotjr1649/marketplace is not added"), "{}", ui.text()),
            _ => {}
        }
    }
}

#[test]
fn update_runs_the_commands_only_for_an_older_plugin_and_reports_old_to_new() {
    let lab = current_lab("0.5.0", "0.3.0");
    let (_dir, c) = catalog(&lab, "0.5.0", "0.5.0");
    let mut ui = Script::default();
    assert!(setup::update(&c, &mut ui), "{}", ui.text());
    assert!(ui.has("  1. Claude Code plugin: up to date (0.5.0)"), "{}", ui.text());
    assert!(ui.has("  2. Codex plugin: 0.3.0 to 0.5.0: run `codex plugin marketplace upgrade wm` (at once; approve the hooks in /hooks if Codex asks)"), "{}", ui.text());
    assert!(ui.has("[ok] Claude Code plugin: up to date (0.5.0)") && ui.has("[ok] Codex plugin: updated 0.3.0 to 0.5.0"), "{}", ui.text());
    assert_eq!(lab.calls(), [&LISTS[..], &["codex plugin marketplace upgrade wm", "codex plugin list --json"][..]].concat());
    // the next steps only for the host that changed
    let next = ui.at("Next steps:");
    assert!(ui.lines[next..].iter().any(|l| l.contains("open /hooks")) && !ui.has("Restart Claude Code"), "{}", ui.text());
    // both older: both run, both next steps
    let lab = current_lab("0.4.0", "0.3.0");
    let (_dir, c) = catalog(&lab, "0.5.0", "0.5.0");
    let mut ui = Script::default();
    assert!(setup::update(&c, &mut ui), "{}", ui.text());
    assert!(ui.has("  1. Claude Code plugin: 0.4.0 to 0.5.0: run `claude plugin marketplace update wm`, then `claude plugin update membaton@wm` (Claude Code applies it at its next start)"), "{}", ui.text());
    assert!(ui.has("[ok] Claude Code plugin: updated 0.4.0 to 0.5.0") && ui.has("[ok] Codex plugin: updated 0.3.0 to 0.5.0"), "{}", ui.text());
    assert!(ui.has("- Restart Claude Code") && ui.has("- If Codex asks, open /hooks"), "{}", ui.text());
    // a host that keeps listing the old version after its commands: said so, still the commands' success
    let lab = current_lab("0.4.0", "0.3.0");
    std::fs::write(lab.hosts.path().join("claude-stays-old"), "").unwrap();
    let (_dir, c) = catalog(&lab, "0.5.0", "0.5.0");
    let mut ui = Script::default();
    assert!(setup::update(&c, &mut ui), "{}", ui.text());
    assert!(ui.has("[ok] Claude Code plugin: ran the update; it lists 0.4.0") && ui.has("[ok] Codex plugin: updated 0.3.0 to 0.5.0"), "{}", ui.text());
    assert!(ui.has("- Restart Claude Code"), "Claude Code may list the new version only after its next start: {}", ui.text());
    // a failing command is still [fail]
    let lab = current_lab("0.4.0", "0.5.0");
    lab.fail("claude", "plugin update");
    let (_dir, c) = catalog(&lab, "0.5.0", "0.5.0");
    let mut ui = Script::default();
    assert!(!setup::update(&c, &mut ui), "{}", ui.text());
    assert!(ui.has("[fail] Claude Code plugin: its update failed (above)") && !ui.has("Restart Claude Code"), "{}", ui.text());
}

#[test]
fn update_that_cannot_compare_updates_as_before_and_names_the_cause() {
    let lab = current_lab("0.4.0", "0.4.0");
    let (dir, c) = catalog(&lab, "0.5.0", "0.5.0");
    // an unreadable catalog file and one without a MemBaton version
    std::fs::remove_file(dir.path().join(".claude-plugin/marketplace.json")).unwrap();
    std::fs::write(dir.path().join(".agents/plugins/marketplace.json"), r#"{"plugins": [{"name": "membaton", "source": {"ref": "main"}}]}"#).unwrap();
    let mut ui = Script::default();
    assert!(setup::update(&c, &mut ui), "{}", ui.text());
    assert!(ui.has("then `claude plugin update membaton@wm` (Claude Code applies it at its next start) (cannot compare: cannot read the catalog .claude-plugin/marketplace.json: "), "{}", ui.text());
    assert!(ui.has("(at once; approve the hooks in /hooks if Codex asks) (cannot compare: the catalog .agents/plugins/marketplace.json names no MemBaton version)"), "{}", ui.text());
    assert!(lab.calls().contains(&"claude plugin update membaton@wm".to_string()) && lab.calls().contains(&"codex plugin marketplace upgrade wm".to_string()), "{:?}", lab.calls());
    // the host raised its plugin, but the newest is unknown: no claim that it lists the newest
    assert!(ui.has("[ok] Claude Code plugin: ran the update; it lists ") && ui.has("[ok] Codex plugin: ran the update; it lists "), "{}", ui.text());
    // an installed version that is no version: no catalog read at all
    let lab = current_lab("unknown", "0.5.0");
    let (_dir, c) = catalog(&lab, "0.5.0", "0.5.0");
    let mut ui = Script::default();
    assert!(setup::update(&c, &mut ui), "{}", ui.text());
    assert!(ui.has("(cannot compare: the plugin list names no readable MemBaton version)") && ui.has("  2. Codex plugin: up to date (0.5.0)"), "{}", ui.text());
}

#[test]
fn the_plugin_entry_is_found_in_both_list_shapes_and_the_catalog_ref_loses_its_v() {
    // update's plan shows what was read: a Claude Code array with other plugins first, and Codex's installed[]
    let lab = current_lab("0.5.0", "0.5.0");
    let (_dir, c) = catalog(&lab, "0.6.0", "0.5.0");
    let mut ui = Script::default();
    assert!(setup::update(&c, &mut ui), "{}", ui.text());
    assert!(ui.has("  1. Claude Code plugin: 0.5.0 to 0.6.0: run") && ui.has("  2. Codex plugin: up to date (0.5.0)"), "{}", ui.text());
}

#[test]
fn update_writes_a_home_file_only_when_its_content_differs() {
    let lab = Lab::new();
    lab.installed_both();
    let home = lab.h.path();
    let mut ui = Script::default();
    assert!(setup::update(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(ui.has("[ok] home files: wrote README.md and settings.example.json in"), "{}", ui.text());
    let modified = |n: &str| std::fs::metadata(home.join(n)).unwrap().modified().unwrap();
    let (r, s) = (modified("README.md"), modified("settings.example.json"));
    std::thread::sleep(Duration::from_millis(50));
    let mut ui = Script::default();
    assert!(setup::update(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(ui.has("[ok] home files: up to date in") && ui.has("Home files: up to date in"), "{}", ui.text());
    assert!((modified("README.md"), modified("settings.example.json")) == (r, s), "unchanged files are not written");
    std::fs::write(home.join("settings.example.json"), b"old").unwrap();
    let mut ui = Script::default();
    assert!(setup::update(&lab.ctx(), &mut ui), "{}", ui.text());
    assert!(ui.has("[ok] home files: wrote settings.example.json in") && modified("README.md") == r, "{}", ui.text());
    // setup shares the step
    let mut ui = Script::default();
    assert!(setup::setup(&lab.yes(), &mut ui), "{}", ui.text());
    assert!(ui.has("[ok] home files: up to date in"), "{}", ui.text());
}

// ---- setup and uninstall with nothing to do (0010 spec section 12) ----

/// Everything setup would check is done: the token, the port, the exe, both plugins, and `--no-path --no-autostart`.
fn done_lab() -> (Lab, Ctx) {
    let lab = Lab::new();
    lab.installed_both();
    std::fs::write(lab.h.path().join("test-no-port-var"), "").unwrap();
    let c = Ctx { no_path: true, no_autostart: true, ..lab.ctx() };
    (lab, c)
}

#[test]
fn setup_with_nothing_to_do_prints_its_line_instead_of_a_question_and_still_writes_the_record() {
    for (console, yes) in [(true, false), (false, false), (true, true), (false, true)] {
        let (lab, c) = done_lab();
        let c = Ctx { yes, ..c };
        upgrade::write_guard(&lab.h.home(), &upgrade::Guard { target: Some("9.0.0".into()), attempts: vec![1], ..upgrade::Guard::default() }).unwrap();
        let mut ui = Script { console, ..Script::default() };
        assert!(setup::setup(&c, &mut ui), "console {console}, yes {yes}: {}", ui.text());
        assert!(ui.asked.is_empty(), "{:?}", ui.asked);
        assert!(ui.has("Plan (") && ui.has("  4. Claude Code plugin: done, installed"), "{}", ui.text());
        assert!(ui.at("  6. Autostart") < ui.at("MemBaton is already set up; nothing to change."), "{}", ui.text());
        for s in ["--yes or MEMBATON_YES=1", "No console to answer", "Setup cancelled"] {
            assert!(!ui.has(s), "{s}: {}", ui.text());
        }
        assert!(setup::record_path(&lab.h.home()).is_file(), "the missing record is written");
        assert_eq!(upgrade::read_guard(&lab.h.home()), upgrade::Guard::default());
        assert_eq!(lab.calls(), ["claude plugin list --json", "codex plugin list --json"], "no host change");
    }
}

#[test]
fn setup_keeps_its_question_when_anything_would_change() {
    // each change alone: MEMBATON_PORT, the Path, autostart, a plugin to install, no token, an unreadable host
    let cases: [Change; 6] = [
        ("port", &|lab, _| std::fs::remove_file(lab.h.path().join("test-no-port-var")).unwrap()),
        ("path", &|_, c| c.no_path = false),
        ("autostart", &|_, c| c.no_autostart = false),
        ("plugin", &|lab, _| lab.state("codex", json!({"marketplace": true, "installed": false}))),
        ("token", &|lab, _| std::fs::remove_file(lab.h.path().join("token")).unwrap()),
        ("unreadable", &|lab, _| lab.fail("claude", "plugin list")),
    ];
    for (case, change) in cases {
        let (lab, mut c) = done_lab();
        change(&lab, &mut c);
        let mut ui = Script::console(&["q"]);
        setup::setup(&c, &mut ui);
        assert_eq!(ui.asked.len(), 1, "{case}: {}", ui.text());
        assert!(!ui.has("MemBaton is already set up"), "{case}: {}", ui.text());
    }
}

#[test]
fn uninstall_with_nothing_installed_asks_nothing_and_says_so() {
    let lab = Lab::bare();
    std::fs::write(lab.h.path().join("test-no-port-var"), "").unwrap();
    // the hosts exist but hold no MemBaton plugin
    for console in [true, false] {
        let mut ui = Script { console, ..Script::default() };
        assert!(setup::uninstall(&lab.ctx(), &mut ui), "{}", ui.text());
        assert_eq!(ui.lines.last().unwrap(), "MemBaton is not installed; nothing to remove.");
        assert!(ui.asked.is_empty() && !ui.has("Plan:") && !ui.has("No console"), "{}", ui.text());
    }
    assert!(lab.calls().iter().all(|c| c.contains(" list --json")), "{:?}", lab.calls());
    // anything to remove keeps the plan and its question: the record, a marker, the plugin, a purge
    let cases: [Change; 5] = [
        ("record", &|lab, _| {
            std::fs::create_dir_all(lab.h.path().join("state")).unwrap();
            std::fs::write(setup::record_path(&lab.h.home()), b"{}").unwrap();
        }),
        ("marker", &|lab, _| {
            std::fs::create_dir_all(lab.install()).unwrap();
            std::fs::write(lab.install().join("setup-window-1"), b"1").unwrap();
        }),
        ("exe", &|lab, _| {
            std::fs::create_dir_all(lab.install()).unwrap();
            std::fs::write(lab.install().join("membaton.exe"), fake_exe(daemon::VERSION, "ok")).unwrap();
        }),
        ("plugin", &|lab, _| lab.state("claude", json!({"marketplace": true, "installed": true}))),
        ("purge", &|_, c| c.purge = true),
    ];
    for (case, change) in cases {
        let lab = Lab::bare();
        std::fs::write(lab.h.path().join("test-no-port-var"), "").unwrap();
        let mut c = lab.ctx();
        change(&lab, &mut c);
        let mut ui = Script::console(&["q"]);
        assert!(!setup::uninstall(&c, &mut ui), "{case}: {}", ui.text());
        assert!(ui.has("Plan:") && ui.asked.len() == 1 && !ui.has("not installed; nothing to remove"), "{case}: {}", ui.text());
    }
}

/// A Codex plugin copy naming a release whose download is `bytes`.
fn cached_release(lab: &Lab, version: &str, bytes: &[u8]) {
    use sha2::Digest;
    let d = lab.codex_home.path().join("plugins").join("cache").join("wm").join("membaton").join(version);
    std::fs::create_dir_all(&d).unwrap();
    let sha: String = sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    let url = format!("https://github.com/wotjr1649/membaton/releases/download/v{version}/membaton.exe");
    std::fs::write(d.join("release.json"), json!({"version": version, "api": daemon::API, "url": url, "sha256": sha}).to_string()).unwrap();
}

fn downloads(lab: &Lab) -> Vec<String> {
    std::fs::read_dir(lab.install()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".download")).collect()
}

#[test]
fn update_installs_the_exe_from_a_newer_running_file_or_the_newest_checked_release() {
    // the running file, newer than the installed exe
    let lab = Lab::new();
    let g = Guard::new(lab.h.path());
    g.mark();
    lab.installed_both();
    std::fs::write(lab.install().join("membaton.exe"), fake_exe("0.0.1", "ok")).unwrap();
    let mut ui = Script::default();
    assert!(setup::update(&lab.yes(), &mut ui), "{}", ui.text());
    let live = lab.install().join("membaton.exe");
    assert!(ui.has(&format!("  3. Exe: install MemBaton {} from {EXE}", daemon::VERSION)), "{}", ui.text());
    assert!(ui.has(&format!("[ok] exe: Installed MemBaton {} as {}; its daemon runs.", daemon::VERSION, live.display())), "{}", ui.text());
    assert!(ui.at("[ok] Codex plugin") < ui.at("[ok] exe:") && ui.has("- Start new sessions"), "{}", ui.text());
    assert!(std::fs::read(&live).unwrap() == std::fs::read(EXE).unwrap(), "the running file installed");
    drop(g);
    // the newest release.json among the plugin copies: downloaded (a local file here), checked, installed
    let new = fake_exe("9.0.0", "ok");
    let lab = Lab::new();
    let g = Guard::new(lab.h.path());
    g.mark();
    lab.installed_both();
    cached_release(&lab, "8.0.0", b"older");
    cached_release(&lab, "9.0.0", &new);
    let dl = lab.h.path().join("dl.bin");
    std::fs::write(&dl, &new).unwrap();
    std::fs::copy(example("fake_host"), lab.hosts.path().join("gh.exe")).unwrap();
    let c = Ctx { download: Some(dl.clone()), ..lab.yes() };
    let mut ui = Script::default();
    assert!(setup::update(&c, &mut ui), "{}", ui.text());
    assert!(ui.has("  3. Exe: download MemBaton 9.0.0 from https://github.com/wotjr1649/membaton/releases/download/v9.0.0/membaton.exe"), "{}", ui.text());
    assert!(ui.has("The build attestation was verified with gh.") && ui.has("[ok] exe: Installed MemBaton 9.0.0"), "{}", ui.text());
    assert!(lab.calls().iter().any(|c| c.starts_with("gh attestation verify ") && c.ends_with(" -R wotjr1649/membaton --signer-workflow wotjr1649/membaton/.github/workflows/release.yml --source-ref refs/heads/main")), "{:?}", lab.calls());
    assert!(std::fs::read(lab.install().join("membaton.exe")).unwrap() == new, "the release installed");
    assert!(downloads(&lab).is_empty());
    drop(g);
    // gh not signed in: skipped and said; a failing attestation or a hash mismatch stops the step and deletes the download
    for (case, gh_fail, bytes) in [("skipped", Some("auth"), new.clone()), ("attestation", Some("attestation"), new.clone()), ("hash", None, fake_exe("9.0.0", "stubborn"))] {
        let lab = Lab::new();
        let g = Guard::new(lab.h.path());
        g.mark();
        lab.installed_both();
        cached_release(&lab, "9.0.0", &new);
        std::fs::write(&dl, &bytes).unwrap();
        std::fs::copy(example("fake_host"), lab.hosts.path().join("gh.exe")).unwrap();
        if let Some(f) = gh_fail {
            std::fs::write(lab.hosts.path().join("gh-fail"), f).unwrap();
        }
        let c = Ctx { download: Some(dl.clone()), ..lab.yes() };
        let live = lab.install().join("membaton.exe");
        let mut ui = Script::default();
        let ok = setup::update(&c, &mut ui);
        assert!(downloads(&lab).is_empty(), "{case}: the download is deleted");
        match case {
            "skipped" => assert!(ok && ui.has("The build attestation check was skipped: gh is not installed or not signed in") && std::fs::read(&live).unwrap() == new, "{case}: {}", ui.text()),
            _ => {
                let cause = if case == "hash" { "the download does not match the SHA-256 in release.json" } else { "gh attestation verify failed" };
                assert!(!ok && ui.has("[fail] exe: Could not install MemBaton 9.0.0") && ui.has(cause), "{case}: {}", ui.text());
                assert!(std::fs::read(&live).unwrap() == fake_exe(daemon::VERSION, "ok"), "{case}: the installed exe is kept");
            }
        }
        drop(g);
    }
}

// ---- home files (spec 6a, U54) ----

/// Every dotted key of a nested JSON object.
fn dotted(v: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
    for (k, x) in v.as_object().unwrap() {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        if x.is_object() { dotted(x, &key, out) } else { out.push(key) }
    }
}

#[test]
fn setup_and_update_write_the_home_files_and_env_only_when_absent() {
    let lab = Lab::new();
    lab.installed_both();
    let home = lab.h.path().to_path_buf();
    std::fs::write(home.join("README.md"), b"old").unwrap();
    std::fs::write(home.join("settings.example.json"), b"old").unwrap();
    let mut ui = Script::default();
    setup::setup(&lab.yes(), &mut ui);
    assert!(ui.has("[ok] home files:"), "{}", ui.text());
    assert_eq!(std::fs::read_to_string(home.join("README.md")).unwrap(), membaton::homefiles::README, "overwritten");
    let example: serde_json::Value = serde_json::from_slice(&std::fs::read(home.join("settings.example.json")).unwrap()).unwrap();
    let mut keys = Vec::new();
    dotted(&example, "", &mut keys);
    keys.sort();
    let mut want: Vec<String> = membaton::settings::keys().map(String::from).collect();
    want.sort();
    assert_eq!(keys, want, "every key settings.md's table names, nested");
    // loaded as settings.json it gives the defaults
    let t = TempDir::new("example-as-settings");
    std::fs::copy(home.join("settings.example.json"), t.path().join("settings.json")).unwrap();
    let loaded = membaton::settings::load(t.path(), &|_| None);
    let mut s = loaded.settings.clone();
    for b in membaton::settings::BACKENDS {
        assert_eq!(s.summarizer.model(b), membaton::settings::Settings::default().summarizer.model(b));
    }
    s.summarizer.models = Default::default();
    assert_eq!(s, membaton::settings::Settings::default());
    assert!(loaded.errors.is_empty() && loaded.warnings.is_empty() && loaded.prune_allowed(), "{:?} {:?}", loaded.errors, loaded.warnings);
    // .env: comment lines only, user-only (doctor's strict check), no temporary file left
    let env = std::fs::read_to_string(home.join(".env")).unwrap();
    assert!(env.lines().all(|l| l.starts_with('#')) && env.contains("# ANTHROPIC_API_KEY=") && env.contains("# CLAUDE_CODE_OAUTH_TOKEN="), "{env}");
    assert_eq!(membaton::doctor::user_only(&home.join(".env")), Ok(true));
    assert!(std::fs::read_dir(&home).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
    // an existing .env is never touched; update rewrites the other two
    std::fs::write(home.join(".env"), b"OPENAI_API_KEY=x\r\n# mine").unwrap();
    std::fs::write(home.join("README.md"), b"old").unwrap();
    let mut ui = Script::default();
    setup::setup(&lab.yes(), &mut ui);
    assert!(ui.has("kept your .env"), "{}", ui.text());
    std::fs::write(home.join("settings.example.json"), b"old").unwrap();
    assert!(setup::update(&lab.yes(), &mut Script::default()));
    assert_eq!(std::fs::read(home.join(".env")).unwrap(), b"OPENAI_API_KEY=x\r\n# mine", "byte for byte");
    assert_eq!(std::fs::read_to_string(home.join("README.md")).unwrap(), membaton::homefiles::README);
    assert_ne!(std::fs::read(home.join("settings.example.json")).unwrap(), b"old");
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
    let config = lab.codex_home.path().join("config.toml");
    std::fs::write(&config, format!("{}\n[mcp_servers.membaton]\nurl = \"x\"\n", std::fs::read_to_string(&config).unwrap())).unwrap();
    for n in ["README.md", "settings.example.json", ".env"] {
        std::fs::write(lab.h.path().join(n), b"x").unwrap();
    }
    // a daemon running the installed exe
    membaton::ensure::spawn_child(&lab.install().join("membaton.exe"), &membaton::ensure::daemon_args(&lab.h.home()), &membaton::ensure::daemon_env().unwrap(), false).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !matches!(lab.h.lock(), LockState::Running { .. }) {
        assert!(Instant::now() < until, "the daemon did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut ui = Script::default();
    assert!(setup::uninstall(&lab.yes(), &mut ui), "--yes without a console: {}", ui.text());
    assert!(ui.asked.is_empty());
    let renamed = ui.lines.iter().position(|l| l.starts_with("Renamed ")).expect("renamed");
    let stopped = ui.lines.iter().position(|l| l == "Stopped the daemon.").expect("stopped");
    assert!(renamed < stopped, "{}", ui.text());
    assert_eq!(lab.h.lock(), LockState::Free);
    let names = |d: &Path| std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert_eq!(names(&lab.install()), ["keep.txt"], "never recursive: other files stay");
    assert_eq!(names(&lab.bin()), ["notes.txt"]);
    assert!(lab.h.path().join("token").is_file(), "~/.membaton is kept");
    assert!(["README.md", "settings.example.json", ".env"].iter().all(|n| lab.h.path().join(n).is_file()), "uninstall keeps the home files");
    assert!(!setup::record_path(&lab.h.home()).exists() && ui.has("Deleted the setup record."), "{}", ui.text());
    assert!(lab.calls().contains(&"claude plugin uninstall membaton@wm".to_string()) && lab.calls().contains(&"codex plugin remove membaton@wm".to_string()), "{:?}", lab.calls());
    for s in ["Test home: would delete HKCU Run MemBaton", "Test home: would remove", "Test home: would delete the user variable MEMBATON_PORT", "Delete the [mcp_servers.membaton] table from", "plugin marketplace remove wm", "rmdir /s /q", "- If you added mcp__plugin_membaton_membaton__* to permissions.allow in Claude Code's settings, remove it; MemBaton does not edit them."] {
        assert!(ui.has(s), "{s}: {}", ui.text());
    }
    assert_eq!(ui.lines.iter().filter(|l| l.contains("Close running Claude Code and Codex sessions first")).count(), 2, "plan and summary: {}", ui.text());
    assert!(ui.at("Close running") < ui.at("Renamed ") && ui.at("Renamed ") < ui.lines.iter().rposition(|l| l.contains("Close running")).unwrap());
    // an empty install folder goes; its parent (here the test home) only if empty
    std::fs::remove_file(lab.install().join("keep.txt")).unwrap();
    std::fs::write(lab.install().join("membaton.exe"), b"x").unwrap();
    let mut ui = Script::default();
    assert!(setup::uninstall(&lab.yes(), &mut ui), "{}", ui.text());
    assert!(!lab.install().exists() && lab.h.path().is_dir());
}

/// The one question of uninstall.
const UNINSTALL_Q: &str = "Press Enter to uninstall, q to quit: ";

#[test]
fn uninstall_asks_once_cancels_with_nothing_changed_and_goes_on_past_a_failing_plugin() {
    for (console, answers, says) in [(true, &["q"][..], "membaton uninstall cancelled; nothing was changed."), (true, &[][..], "membaton uninstall cancelled; nothing was changed."), (false, &[][..], "No console to answer: nothing was changed.")] {
        let lab = Lab::new();
        lab.installed_both();
        std::fs::create_dir_all(lab.h.path().join("state")).unwrap();
        std::fs::write(setup::record_path(&lab.h.home()), b"{}").unwrap();
        let before = lab.snapshot();
        let mut ui = Script { console, ..Script::console(answers) };
        assert!(!setup::uninstall(&lab.ctx(), &mut ui), "{}", ui.text());
        assert!(ui.has(says) && ui.has("  - Run `claude plugin uninstall membaton@wm`") && ui.has("  - Keep "), "{says}: {}", ui.text());
        assert!(lab.calls().iter().all(|c| c.contains("list --json")), "{:?}", lab.calls());
        assert!(lab.snapshot() == before, "{says}: nothing changed");
    }
    // Enter proceeds; Claude Code's uninstall fails: [fail], Codex's still runs, a held file is named
    let lab = Lab::new();
    lab.installed_both();
    std::fs::write(lab.hosts.path().join("claude-fail"), "uninstall").unwrap();
    let held = lab.install().join("membaton.2.download");
    std::fs::write(&held, b"x").unwrap();
    let busy = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(1).open(&held).unwrap()
    };
    let mut ui = Script::console(&[""]);
    assert!(!setup::uninstall(&lab.ctx(), &mut ui), "{}", ui.text());
    drop(busy);
    assert_eq!(ui.asked, [UNINSTALL_Q]);
    assert!(ui.has("[fail] Claude Code plugin: not uninstalled; a MemBaton plugin left installed opens a MemBaton setup window at its next session start (up to 3 times)."), "{}", ui.text());
    assert!(lab.calls().contains(&"codex plugin remove membaton@wm".to_string()), "{:?}", lab.calls());
    assert!(ui.has(&format!("- In use by a running session's MCP relay: {}; delete it after", held.display())), "{}", ui.text());
    assert!(held.exists() && !lab.install().join("membaton.exe").exists());
}

#[test]
fn purge_asks_its_own_question_needs_a_stopped_daemon_and_never_follows_a_junction() {
    let purge = |lab: &Lab, yes: bool| Ctx { purge: true, yes, ..lab.ctx() };
    let q = |lab: &Lab| format!("Delete {} for good? Its memory database, token, .env keys and logs cannot be restored. [y/N] ", lab.h.path().display());
    // --yes answers the plan, not the purge: without a console it is skipped with the command printed
    let lab = Lab::new();
    let mut ui = Script::default();
    assert!(setup::uninstall(&purge(&lab, true), &mut ui), "{}", ui.text());
    assert!(lab.h.path().join("token").is_file() && ui.has("- --purge skipped: no console to answer its question.") && ui.has("rmdir /s /q"), "{}", ui.text());
    // with a console: its own question; no keeps the home
    let lab = Lab::new();
    let mut ui = Script::console(&["", "n"]);
    assert!(setup::uninstall(&purge(&lab, false), &mut ui), "{}", ui.text());
    assert_eq!(ui.asked, [UNINSTALL_Q.to_string(), q(&lab)]);
    assert!(lab.h.path().join("token").is_file() && ui.has(&format!("- Kept {}.", lab.h.path().display())), "{}", ui.text());
    // yes deletes the tree; a junction inside is removed, its target kept
    let lab = Lab::new();
    let outside = TempDir::new("outside");
    std::fs::write(outside.path().join("keep.txt"), b"x").unwrap();
    let link = lab.h.path().join("link");
    let st = std::process::Command::new("cmd").arg("/c").arg("mklink").arg("/J").arg(&link).arg(outside.path()).stdout(std::process::Stdio::null()).status().unwrap();
    assert!(st.success() && link.join("keep.txt").is_file());
    let mut ui = Script::console(&["y"]);
    assert!(setup::uninstall(&purge(&lab, true), &mut ui), "{}", ui.text());
    assert_eq!(ui.asked, [q(&lab)], "--yes does not answer the purge");
    assert!(!lab.h.path().exists() && outside.path().join("keep.txt").is_file(), "{}", ui.text());
    // a daemon that does not stop: the home is kept
    let lab = Lab::new();
    let g = Guard::new(lab.h.path());
    g.mark();
    std::fs::write(lab.install().join("membaton.exe"), fake_exe(daemon::VERSION, "stubborn")).unwrap();
    membaton::ensure::spawn_child(&lab.install().join("membaton.exe"), &membaton::ensure::daemon_args(&lab.h.home()), &membaton::ensure::daemon_env().unwrap(), false).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !matches!(lab.h.lock(), LockState::Running { .. }) {
        assert!(Instant::now() < until, "the daemon did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut ui = Script::console(&["y"]);
    assert!(!setup::uninstall(&purge(&lab, true), &mut ui), "{}", ui.text());
    assert!(lab.h.path().join("token").is_file() && ui.has("the daemon did not stop. Stop it with"), "{}", ui.text());
}

/// Stand-ins (test homes only) for tasklist and find: each logs its calls to `<name>.log`, fails while `<name>-fails` exists in
/// the home, else runs the real program. Returns the tasklist log.
fn stand_ins(t: &TempDir) -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap();
    for (name, exe, code) in [("tasklist", "tasklist.exe", 1), ("find", "find.exe", 2)] {
        let bat = t.path().join(format!("{name}.bat"));
        let (log, flag) = (t.path().join(format!("{name}.log")), t.path().join(format!("{name}-fails")));
        let real = Path::new(&root).join("System32").join(exe);
        std::fs::write(&bat, format!("@echo x>>\"{}\"\r\n@if exist \"{}\" exit /b {code}\r\n@\"{}\" %*\r\n", log.display(), flag.display(), real.display())).unwrap();
        std::fs::write(t.path().join(format!("{name}-stand-in")), bat.to_string_lossy().as_bytes()).unwrap();
    }
    t.path().join("tasklist.log")
}

fn calls(log: &Path) -> usize {
    std::fs::read_to_string(log).map(|s| s.lines().count()).unwrap_or(0)
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !ok() {
        assert!(Instant::now() < until, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A child that ends only when the test closes its standard input.
fn held_child() -> std::process::Child {
    std::process::Command::new("findstr").arg("x").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap()
}

fn test_home(t: &TempDir) -> membaton::daemon::Home {
    membaton::daemon::Home { dir: t.path().to_path_buf(), test: true }
}

/// The cmd.exe helper `delete_after_exit` started. It holds the `Child` (so the pid cannot be reused) and on drop ends that
/// process tree if still running, waits for its end (10 s) and only then removes its listing file; failures are reported.
struct Helper {
    child: std::process::Child,
    list: PathBuf,
}

impl Helper {
    fn start(watched: u32, f: &Path, t: &TempDir) -> Helper {
        let child = setup::delete_after_exit(watched, f, &test_home(t)).unwrap();
        Helper { child, list: std::env::temp_dir().join(format!("membaton-del-{watched}.txt")) }
    }

    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // ended through handles, never by pid alone: the helper through its Child, then its tasklist/find/ping children (which
        // can hold the listing open) through handles opened by identity; the held Child keeps its pid from reuse meanwhile
        let ctime = membaton::proc::creation_time(i64::from(self.child.id()));
        if self.running()
            && let Err(e) = self.child.kill()
        {
            eprintln!("ending the delete helper {} failed: {e}", self.child.id());
        }
        let until = Instant::now() + Duration::from_secs(10);
        while self.running() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        let (owned, unconfirmed) = ctime.map(|c| descendants(self.child.id(), c)).unwrap_or_default();
        if !unconfirmed.is_empty() {
            eprintln!("left running, not confirmed as the delete helper's: {unconfirmed:?}");
        }
        for (pid, p) in owned {
            if !p.wait(Duration::ZERO) && !p.end() {
                eprintln!("ending {pid} of the delete helper failed");
            }
            if !p.wait(until.saturating_duration_since(Instant::now())) {
                eprintln!("{pid} of the delete helper did not end");
            }
        }
        if self.running() {
            eprintln!("the delete helper {} did not end; its listing {} stays", self.child.id(), self.list.display());
        } else {
            let _ = std::fs::remove_file(&self.list);
        }
    }
}

/// A pid that a first snapshot shows under the root but that another process holds by the time it is pinned (its parent
/// or its age differ in the second snapshot) is reported, never returned to be ended; real descendants are.
#[test]
fn a_descendant_pid_reused_before_its_pin_is_not_ended() {
    let snaps = std::cell::Cell::new(0);
    // root 10 (created at 100): child 20 and grandchild 30 are its own; 40 is reused by an older process of the same
    // parent pid, 50 by a process of another parent; 70 and 80 cannot be pinned, 70 still runs, 80 has ended
    let snapshot = || {
        snaps.set(snaps.get() + 1);
        if snaps.get() == 1 { vec![(20, 10), (30, 20), (40, 10), (50, 10), (60, 99), (70, 10), (80, 10)] } else { vec![(20, 10), (30, 20), (40, 10), (50, 77), (70, 10)] }
    };
    let pin = |pid: u32| {
        assert_eq!(snaps.get(), 1, "pinned before the second snapshot");
        match pid {
        20 => Some(("child", 110)),
        30 => Some(("grandchild", 120)),
        40 => Some(("older", 90)),
        50 => Some(("other parent", 130)),
        _ => None,
        }
    };
    let (owned, unconfirmed) = confirmed_descendants(10, 100, snapshot, pin);
    assert_eq!(owned, [(20, "child"), (30, "grandchild")]);
    let mut unconfirmed = unconfirmed;
    unconfirmed.sort();
    assert_eq!(unconfirmed, [40, 50, 70], "reported, never ended; 80 is neither");
    assert_eq!(snaps.get(), 2, "the second snapshot comes after the pins");
}

fn old_exe(t: &TempDir, name: &str) -> PathBuf {
    let f = t.path().join(name);
    std::fs::write(&f, b"x").unwrap();
    f
}

#[test]
fn the_running_exe_is_deleted_by_cmd_after_its_process_ends() {
    let t = TempDir::new("del");
    let f = old_exe(&t, "membaton.old-1.exe");
    let log = stand_ins(&t);
    let mut child = held_child();
    let mut h = Helper::start(child.id(), &f, &t);
    // two listings means a whole round (with its wait) went by while the process lived
    wait_for("two listings", || calls(&log) >= 2);
    assert!(f.exists(), "kept while the process runs");
    drop(child.stdin.take());
    child.wait().unwrap();
    wait_for("deleted", || !f.exists());
    wait_for("the helper ended", || !h.running());
    assert!(!h.list.exists(), "the listing file is gone");
    for odd in ["50%", "a!b"] {
        let e = setup::delete_after_exit(1, &t.path().join(odd).join("membaton.exe"), &membaton::daemon::Home { dir: t.path().to_path_buf(), test: false }).unwrap_err();
        assert!(e.starts_with("delete ") && e.contains(odd), "{e}");
    }
}

/// A failing process listing or search is not the process's end: the file stays, also after the process has ended, until
/// both ran (a search that finds nothing is the end).
#[test]
fn a_failing_process_listing_or_search_does_not_delete_the_exe() {
    for step in ["tasklist", "find"] {
        let t = TempDir::new(&format!("del-fail-{step}"));
        let f = old_exe(&t, "membaton.old-2.exe");
        let flag = t.path().join(format!("{step}-fails"));
        std::fs::write(&flag, b"").unwrap();
        let log = stand_ins(&t);
        let mut child = held_child();
        let mut h = Helper::start(child.id(), &f, &t);
        wait_for("two rounds", || calls(&log) >= 2);
        assert!(f.exists(), "{step}: kept while the process runs");
        drop(child.stdin.take());
        child.wait().unwrap();
        let n = calls(&log);
        wait_for("two more rounds after the end", || calls(&log) >= n + 2);
        assert!(f.exists(), "{step}: a failure is not an end");
        std::fs::remove_file(&flag).unwrap();
        wait_for("deleted once both ran", || !f.exists());
        wait_for("the helper ended", || !h.running());
        assert!(!h.list.exists(), "{step}: the listing file is gone");
    }
}

/// After the last round the helper ends, the exe stays and the listing file is gone.
#[test]
fn the_helper_that_runs_out_of_rounds_keeps_the_exe_and_removes_its_listing() {
    let t = TempDir::new("del-rounds");
    let f = old_exe(&t, "membaton.old-3.exe");
    stand_ins(&t);
    std::fs::write(t.path().join("rounds"), "2").unwrap();
    let mut child = held_child();
    let mut h = Helper::start(child.id(), &f, &t);
    wait_for("the helper ended", || !h.running());
    assert!(f.exists() && !h.list.exists(), "exe kept, listing removed");
    drop(child.stdin.take());
    child.wait().unwrap();
}

/// A test body that fails while the helper runs: the guard still ends the helper and removes its listing.
#[test]
fn a_failing_test_body_leaves_no_helper_and_no_listing() {
    let t = TempDir::new("del-guard");
    let f = old_exe(&t, "membaton.old-4.exe");
    let log = stand_ins(&t);
    let mut child = held_child();
    let mut seen = None;
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let h = Helper::start(child.id(), &f, &t);
        wait_for("a listing", || calls(&log) >= 1);
        seen = Some((i64::from(h.child.id()), membaton::proc::creation_time(i64::from(h.child.id())).unwrap(), h.list.clone()));
        assert!(h.list.exists(), "the listing exists while the helper runs");
        panic!("the test body fails on purpose");
    }));
    assert!(r.is_err());
    let (pid, ctime, list) = seen.unwrap();
    assert!(!membaton::proc::is_alive(pid, ctime), "the helper is gone");
    assert!(!list.exists() && f.exists(), "listing removed, exe kept");
    drop(child.stdin.take());
    child.wait().unwrap();
}

// ---- autostart ----

#[test]
fn autostart_run_value_and_refusals() {
    assert_eq!(setup::run_value(Path::new(r"C:\Users\a b\AppData\Local\membaton\bin\membaton.exe")), r#""C:\Users\a b\AppData\Local\membaton\bin\membaton.exe" ensure"#);
    let lab = Lab::new();
    assert_eq!(setup::autostart(&lab.ctx(), true).unwrap_err(), "autostart is refused with a test home");
    let mut c = lab.ctx();
    c.home.test = false;
    c.other_account = Some(OTHER.into());
    assert_eq!(setup::autostart(&c, false).unwrap_err(), format!("autostart {OTHER}"));
    assert_eq!(setup::autostart(&c, true).unwrap_err(), format!("autostart {OTHER}"));
}

// ---- the port and the variables ----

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
fn the_path_entry_is_added_once_with_the_value_type_kept_and_only_it_removed() {
    let dir = r"C:\Users\a\AppData\Local\membaton\bin";
    let expand = |s: &str| s.replace("%LOCALAPPDATA%", r"C:\Users\a\AppData\Local");
    let add = |cur: Option<(&str, RegKind)>| setup::path_with(cur, setup::PATH_ENTRY, dir, &expand);
    assert_eq!(add(None), Some((setup::PATH_ENTRY.to_string(), RegKind::ExpandSz)), "created as REG_EXPAND_SZ");
    assert_eq!(add(Some((r"C:\x;", RegKind::ExpandSz))), Some((format!(r"C:\x;{};", setup::PATH_ENTRY), RegKind::ExpandSz)), "before the trailing ;");
    assert_eq!(add(Some((r"C:\x", RegKind::Sz))), Some((format!(r"C:\x;{dir}"), RegKind::Sz)), "expanded in REG_SZ");
    assert_eq!(add(Some((r"C:\x;%LOCALAPPDATA%\MemBaton\bin\", RegKind::ExpandSz))), None, "no duplicate (case, expansion, trailing slash)");
    assert_eq!(add(Some((&format!(r"C:\x;{}", dir.to_uppercase()), RegKind::Sz))), None);
    let cur = format!(r"C:\x;%LOCALAPPDATA%\membaton\bin;C:\y;{dir}\");
    assert_eq!(setup::path_without(&cur, dir, &expand), Some(Some(r"C:\x;C:\y".to_string())));
    assert_eq!(setup::path_without(r"C:\x;C:\membaton-other", dir, &expand), None, "only setup's entry");
    assert_eq!(setup::expand("%NO_SUCH_VAR_HERE%\\a"), "%NO_SUCH_VAR_HERE%\\a");
    // setup then uninstall gives back the value byte for byte, its type kept; a value setup created is deleted
    for kind in [RegKind::ExpandSz, RegKind::Sz] {
        for before in [r"C:\x;", r"C:\x", "", ";", r"C:\x;;", r";C:\x"] {
            let (after, k) = add(Some((before, kind))).unwrap();
            assert_eq!((setup::path_without(&after, dir, &expand), k), (Some(Some(before.to_string())), kind), "{before:?} -> {after:?}");
        }
    }
    let (after, _) = add(None).unwrap();
    assert_eq!(setup::path_without(&after, dir, &expand), Some(None), "missing before: deleted");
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
fn win32_errors_read_as_system_text() {
    // the system's own message (any language) followed by the code, never a bare number or an unknown-error stub
    let named = |code: u32| {
        let t = setup::win32_text(code);
        let msg = t.strip_suffix(&format!(" (os error {code})")).unwrap_or_else(|| panic!("{t}"));
        assert!(msg.trim().len() > 3 && !msg.contains("Unknown error") && msg.parse::<u32>().is_err(), "{t}");
        t
    };
    assert_ne!(named(5), named(1630), "one message per code");
    // a REG_DWORD read as a string fails with ERROR_UNSUPPORTED_TYPE, named by the system's text
    match setup::reg_read("Console", "ColorTable00") {
        Err(e) => assert!(e.starts_with("cannot read HKCU\\Console ColorTable00: ") && e.ends_with(&named(1630)), "{e}"),
        Ok(v) => println!("skipped: HKCU\\Console ColorTable00 reads as {v:?}"),
    }
}

// ---- review fixes ----

#[test]
fn uninstall_plans_a_host_whose_list_fails_and_stops_a_hung_host_command() {
    // an unreadable plugin list counts as listed: the uninstall is planned and run
    let lab = Lab::new();
    lab.installed_both();
    std::fs::write(lab.hosts.path().join("claude-fail"), "plugin list").unwrap();
    let mut ui = Script::default();
    assert!(setup::uninstall(&lab.yes(), &mut ui), "{}", ui.text());
    assert!(ui.has("  - Run `claude plugin uninstall membaton@wm`"), "{}", ui.text());
    assert!(lab.calls().contains(&"claude plugin uninstall membaton@wm".to_string()), "{:?}", lab.calls());
    // a host command that hangs is stopped at the limit and fails that step only
    let lab = Lab::new();
    lab.installed_both();
    std::fs::write(lab.hosts.path().join("codex-hang"), "plugin remove").unwrap();
    // far above the start-up of the fake host under load: the child's identity is written by the fake host's parent right after its spawn
    let c = Ctx { command_timeout: Duration::from_secs(8), ..lab.yes() };
    let mut ui = Script::default();
    let t = Instant::now();
    assert!(!setup::uninstall(&c, &mut ui), "{}", ui.text());
    assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
    assert!(ui.has("did not end within 8 s and was stopped") && ui.has("[fail] Codex plugin: not uninstalled"), "{}", ui.text());
    assert!(lab.calls().contains(&"claude plugin uninstall membaton@wm".to_string()));
    // the command's own child is stopped with it
    let id = common::ident::read_id(&lab.hosts.path().join("codex-child.pid"));
    assert!(id.1 != 0, "{id:?}: no creation time");
    // a handle opened at its creation time (not a later process reusing the pid); the guard ends it if the test fails
    let child = common::ident::Grandchild::new(id);
    assert!(child.ends_within(Duration::from_secs(10)), "child {id:?} still runs");
}

#[test]
fn uninstall_counts_a_daemon_lock_that_is_not_free_as_not_stopped() {
    let lab = Lab::new();
    let held = daemon::acquire(lab.h.path()).unwrap().expect("daemon.lock");
    assert_eq!(lab.h.lock(), LockState::Starting);
    let mut ui = Script::default();
    assert!(!setup::uninstall(&lab.yes(), &mut ui), "{}", ui.text());
    assert!(ui.has("and stop the daemon") && ui.has("The daemon did not stop; stop it with"), "{}", ui.text());
    drop(held);
}

#[test]
fn purge_of_a_home_that_is_a_link_removes_only_the_link() {
    let lab = Lab::new();
    let t = TempDir::new("home-link");
    let link = t.path().join("home");
    let st = std::process::Command::new("cmd").arg("/c").arg("mklink").arg("/J").arg(&link).arg(lab.h.path()).stdout(std::process::Stdio::null()).status().unwrap();
    assert!(st.success());
    let c = Ctx { home: daemon::Home { dir: link.clone(), test: true }, purge: true, ..lab.yes() };
    let mut ui = Script::console(&["y"]);
    setup::uninstall(&c, &mut ui);
    assert!(ui.has(&format!("is a link to {}", lab.h.path().display())) && ui.has("the target was kept, not deleted"), "{}", ui.text());
    assert!(!ui.lines.iter().any(|l| l.starts_with("- Deleted")), "{}", ui.text());
    assert!(!link.exists() && lab.h.path().join("token").is_file(), "the link only");
}

#[test]
fn update_skips_an_older_release_and_reports_a_failed_handoff_or_a_hung_gh() {
    // a plugin's release.json older than the installed exe: [skip]
    let lab = Lab::new();
    lab.installed_both();
    cached_release(&lab, "0.0.1", b"old");
    let mut ui = Script::default();
    assert!(setup::update(&lab.yes(), &mut ui), "{}", ui.text());
    assert!(ui.has(&format!("[skip] exe: no newer MemBaton than the installed {}", daemon::VERSION)), "{}", ui.text());
    // a verified download whose daemon ends at once: the handoff fails, the old exe is back
    let new = fake_exe("9.0.0", "exit");
    let lab = Lab::new();
    let g = Guard::new(lab.h.path());
    g.mark();
    lab.installed_both();
    cached_release(&lab, "9.0.0", &new);
    let dl = lab.h.path().join("dl.bin");
    std::fs::write(&dl, &new).unwrap();
    let c = Ctx { download: Some(dl.clone()), ..lab.yes() };
    let mut ui = Script::default();
    assert!(!setup::update(&c, &mut ui), "{}", ui.text());
    assert!(ui.has("[fail] exe: Could not install MemBaton 9.0.0"), "{}", ui.text());
    assert!(std::fs::read(lab.install().join("membaton.exe")).unwrap() == fake_exe(daemon::VERSION, "ok"), "the old exe is back");
    assert!(downloads(&lab).is_empty());
    drop(g);
    // gh that hangs: stopped at the limit, the step fails, the download is deleted
    let lab = Lab::new();
    lab.installed_both();
    let new = fake_exe("9.0.0", "ok");
    cached_release(&lab, "9.0.0", &new);
    std::fs::write(&dl, &new).unwrap();
    std::fs::copy(example("fake_host"), lab.hosts.path().join("gh.exe")).unwrap();
    std::fs::write(lab.hosts.path().join("gh-hang"), "attestation").unwrap();
    let c = Ctx { download: Some(dl.clone()), command_timeout: Duration::from_secs(2), ..lab.yes() };
    let mut ui = Script::default();
    assert!(!setup::update(&c, &mut ui), "{}", ui.text());
    assert!(ui.has("gh attestation verify failed: it did not end within 2 s and was stopped") && downloads(&lab).is_empty(), "{}", ui.text());
}


#[test]
fn uninstall_goes_on_only_after_the_daemon_s_process_ended() {
    // the installed daemon frees daemon.lock 7 s before its process ends (0016 spec 4): longer than the 5-s retry of a file
    // deletion, within uninstall's 10 s
    let lab = Lab::new();
    let mut b = std::fs::read(example("fake_daemon")).unwrap();
    b.extend(format!("\n#FAKECFG{}", json!({"version": daemon::VERSION, "mode": "ok", "linger_ms": 7000})).as_bytes());
    std::fs::write(lab.install().join("membaton.exe"), b).unwrap();
    membaton::ensure::spawn_child(&lab.install().join("membaton.exe"), &membaton::ensure::daemon_args(&lab.h.home()), &membaton::ensure::daemon_env().unwrap(), false).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    let pid = loop {
        if let LockState::Running { pid, .. } = lab.h.lock() {
            break pid;
        }
        assert!(Instant::now() < until, "the daemon did not start");
        std::thread::sleep(Duration::from_millis(50));
    };
    let ctime = membaton::proc::creation_time(i64::from(pid)).unwrap();
    let mut ui = Script::default();
    let ok = setup::uninstall(&lab.yes(), &mut ui);
    assert!(!membaton::proc::is_alive(i64::from(pid), ctime), "uninstall went on while the daemon process ran: {}", ui.text());
    assert!(ok && ui.has("Stopped the daemon."), "{}", ui.text());
}


#[test]
fn uninstall_does_not_count_a_daemon_it_cannot_open_as_stopped() {
    let lab = Lab::new();
    let mut b = std::fs::read(example("fake_daemon")).unwrap();
    b.extend(format!("\n#FAKECFG{}", json!({"version": daemon::VERSION, "mode": "ok", "linger_ms": 2000})).as_bytes());
    std::fs::write(lab.install().join("membaton.exe"), b).unwrap();
    membaton::ensure::spawn_child(&lab.install().join("membaton.exe"), &membaton::ensure::daemon_args(&lab.h.home()), &membaton::ensure::daemon_env().unwrap(), false).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    let pid = loop {
        if let LockState::Running { pid, .. } = lab.h.lock() {
            break pid;
        }
        assert!(Instant::now() < until, "the daemon did not start");
        std::thread::sleep(Duration::from_millis(50));
    };
    // held open from here to its end, so the end below cannot hit a reused pid
    let held = membaton::proc::Process::open_to_end(pid).expect("the daemon's process");
    assert!(matches!(lab.h.lock(), LockState::Running { pid: q, .. } if q == pid), "the lock still names the opened process");
    // debug builds: its handle cannot be opened
    std::fs::write(lab.h.path().join("test-refuse-open"), "").unwrap();
    let mut ui = Script::default();
    let ok = setup::uninstall(&lab.yes(), &mut ui);
    let alive = !held.wait(Duration::ZERO);
    held.end();
    held.wait(Duration::from_secs(10));
    assert!(!ok && ui.has("The daemon did not stop; stop it with"), "{}", ui.text());
    assert!(alive, "not asked to stop");
}

// ---- 0046 spec 7: the command that deletes the home ----

/// The line as a user types it at cmd, Windows PowerShell and PowerShell 7.
fn typed(shell: &str, line: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new(shell);
    if shell == "cmd" {
        c.raw_arg(format!("/d /s /c \"{line}\""));
    } else {
        c.args(["-NoProfile", "-NonInteractive", "-Command", line]);
    }
    c
}

/// Uninstalls with the home at `root\name`; the home and what was said.
fn uninstall_at(lab: &Lab, root: &Path, name: &str) -> (PathBuf, Script) {
    let home = root.join(name);
    std::fs::create_dir_all(home.join("install")).unwrap();
    std::fs::write(home.join("install").join("membaton.exe"), fake_exe(daemon::VERSION, "ok")).unwrap();
    let c = Ctx { home: daemon::Home { dir: home.clone(), test: true }, ..lab.yes() };
    let mut ui = Script::default();
    assert!(setup::uninstall(&c, &mut ui), "{name}: {}", ui.text());
    (home, ui)
}

#[test]
fn the_printed_command_deletes_exactly_the_home_in_each_shell() {
    let lab = Lab::new();
    for shell in ["cmd", "powershell", "pwsh"] {
        for name in ["a b", "Jo.do_e-1", "한글 폴더"] {
            let root = TempDir::new("rm");
            // the folders an unquoted or misread path would delete
            for other in ["a", "b", "Jo", "한글"] {
                std::fs::create_dir(root.path().join(other)).unwrap();
            }
            let (home, ui) = uninstall_at(&lab, root.path(), name);
            let line = &ui.lines[ui.at("To delete it:")];
            let command = line.split('`').nth(1).unwrap_or_else(|| panic!("no command: {line}"));
            let o = typed(shell, command).current_dir(root.path()).output().unwrap();
            assert!(!home.exists(), "{shell}: {command}: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 4, "{shell}: {command}: the other folders stay");
        }
    }
}

#[test]
fn a_home_whose_path_a_shell_could_read_as_another_folder_gets_no_command() {
    let lab = Lab::new();
    for name in ["a&b", "a$b", "a^b", "a%b%", "a(1)", "a'b"] {
        let root = TempDir::new("rm");
        let (home, ui) = uninstall_at(&lab, root.path(), name);
        assert!(!ui.text().contains("rmdir"), "{name}: {}", ui.text());
        assert!(ui.has(&format!("delete the folder {} by hand", home.display())), "{name}: {}", ui.text());
    }
}
