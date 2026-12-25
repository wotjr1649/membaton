//! `setup`, `update`, `uninstall` and `autostart` (0003 spec sections 4 to 6). Setup reads the state, prints its
//! plan and asks one question (U52); uninstall asks it too, `update` asks none (0010). `--yes` or
//! `MEMBATON_YES=1` consents; without them and without a console the answer is no and the command is printed. With a
//! test home, the Run, `Path` and `MEMBATON_PORT` changes are printed instead of made. MemBaton no longer reads
//! `MEMBATON_PORT` (U56): setup, `update` and uninstall only delete it.

use crate::client::{self, Probe};
use crate::daemon::{self, Home, LockState};
use crate::release::{Release, Version};
use crate::upgrade::{self, Limits};
use crate::{auth, ensure, homefiles, port, proc, settings};
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const MARKETPLACE: &str = "wotjr1649/marketplace";
pub const PLUGIN: &str = "membaton";
pub const BUSY: &str = "an update is running; try again later";
/// The user `Path` entry setup adds (U47).
pub const PATH_ENTRY: &str = r"%LOCALAPPDATA%\membaton\bin";
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE: &str = "MemBaton";
const ENV_KEY: &str = "Environment";
pub const PORT_VAR: &str = "MEMBATON_PORT";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Where setup's lines go and where its answers come from.
pub trait Ui {
    fn say(&mut self, line: &str);
    /// Whether answers can be read: standard input is a console.
    fn console(&self) -> bool;
    /// Prints `prompt` and reads one answer, trimmed; `None` at the end of input.
    fn read(&mut self, prompt: &str) -> Option<String>;
}

/// The terminal.
pub struct Console;

impl Ui for Console {
    fn say(&mut self, line: &str) {
        println!("{line}");
    }

    fn console(&self) -> bool {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal()
    }

    fn read(&mut self, prompt: &str) -> Option<String> {
        use std::io::{BufRead, Write};
        print!("{prompt}");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim().to_string()),
        }
    }
}

/// The answer to a question that only an affirmative answer passes (uninstall's `--purge`, the memory CLI's purge and
/// retention apply): `y` or `yes`, any case; anything else, or the end of input, is no.
// reading: U56's "only y proceeds" is uninstall's existing test, which also takes "yes"
pub fn confirmed(answer: Option<String>) -> bool {
    answer.is_some_and(|a| matches!(a.to_ascii_lowercase().as_str(), "y" | "yes"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Proceed,
    Choose,
    Cancel,
}

/// Setup's one question: Enter (or `y`, unadvertised) proceeds, `c` chooses each optional step, `q` or the end of
/// input cancels; other input asks again.
pub fn plan_choice(ui: &mut dyn Ui) -> Choice {
    plan_choice_for(ui, "set up")
}

/// The plan question of setup and `update`.
fn plan_choice_for(ui: &mut dyn Ui, verb: &str) -> Choice {
    loop {
        let Some(a) = ui.read(&format!("Press Enter to {verb}, c to choose steps, q to quit: ")) else { return Choice::Cancel };
        match a.to_ascii_lowercase().as_str() {
            "" | "y" | "yes" => return Choice::Proceed,
            "c" => return Choice::Choose,
            "q" => return Choice::Cancel,
            _ => ui.say("Please press Enter, c or q."),
        }
    }
}

/// One optional step after `c`, default yes; `None` at the end of input (setup cancels).
fn step_choice(ui: &mut dyn Ui, question: &str) -> Option<bool> {
    loop {
        match ui.read(&format!("{question} [Y/n] "))?.to_ascii_lowercase().as_str() {
            "" | "y" | "yes" => return Some(true),
            "n" | "no" => return Some(false),
            _ => ui.say("Please answer y or n."),
        }
    }
}

/// The installed exe as a PowerShell command, `& "<expanded path>" <args>` (spec 5), for messages read where `Path`
/// may not hold the install folder.
pub fn exe_command(home: &Home, args: &str) -> String {
    let exe = upgrade::install_dir(home).map(|d| d.join(upgrade::EXE)).unwrap_or_else(|_| PathBuf::from(PATH_ENTRY).join(upgrade::EXE));
    format!("& \"{}\" {args}", exe.display())
}

/// `text` with each quoted `membaton <args>` command naming the installed exe by its full path.
pub fn full_commands(text: &str, home: &Home) -> String {
    text.replace("`membaton ", &format!("`{}", exe_command(home, "")))
}

/// Session-start's notice for an exe without the setup record (0003 spec section 3a).
pub fn not_finished(home: &Home) -> String {
    format!("MemBaton setup is not finished; in PowerShell: `{}`.", exe_command(home, "setup"))
}

/// A Win32 error code as the system's text (`FormatMessageW`, through `std::io::Error`).
pub fn win32_text(code: u32) -> String {
    std::io::Error::from_raw_os_error(code as i32).to_string()
}

/// One step's result line, `[ok]`, `[skip]` or `[fail]`.
fn mark(ui: &mut dyn Ui, status: &str, name: &str, text: impl std::fmt::Display) {
    ui.say(&format!("[{status}] {name}: {text}"));
}

/// What the commands run with.
pub struct Ctx {
    pub home: Home,
    /// The running file.
    pub exe: PathBuf,
    /// `PATH` for finding the hosts.
    pub path_var: Option<OsString>,
    /// The account check's refusal (0010 spec section 2), `None` when the process may proceed.
    pub other_account: Option<String>,
    pub codex_home: PathBuf,
    pub limits: Limits,
    /// `--yes` or `MEMBATON_YES=1`: consent to setup's plan and uninstall's question; `update` asks nothing and ignores it.
    pub yes: bool,
    /// setup's `--no-path` and `--no-autostart`.
    pub no_path: bool,
    pub no_autostart: bool,
    /// uninstall's `--purge`.
    pub purge: bool,
    /// Tests only: this file instead of `update`'s curl download.
    pub download: Option<PathBuf>,
    /// Tests only: a folder holding the two hosts' catalog files (`.claude-plugin/marketplace.json`, `.agents/plugins/marketplace.json`) instead of curl.
    pub catalog: Option<PathBuf>,
    /// The limit of each host and `gh` command (spec 5: 5 minutes).
    pub command_timeout: Duration,
}

// ---- pure parts ----

/// Setup's refusal (0003 spec section 5): the hooks and the MCP relay find the exe under `LOCALAPPDATA`, so it must
/// name the Known Folder setup installs into.
pub fn localappdata_check(env: Option<&str>, known: &Path) -> Result<(), String> {
    let norm = |p: &str| p.trim().trim_end_matches(['\\', '/']).to_lowercase();
    match env {
        Some(v) if norm(v) == norm(&known.to_string_lossy()) => Ok(()),
        v => Err(format!(
            "LOCALAPPDATA is {:?} but the Local AppData Known Folder is {}: the hooks and the MCP relay would not find the exe setup installs. Run setup from a terminal whose LOCALAPPDATA is the Known Folder.",
            v.unwrap_or_default(),
            known.display()
        )),
    }
}

/// Codex's `config.toml` when it holds 0.1.x's `[mcp_servers.membaton]` table, which MemBaton never edits (U42).
pub fn codex_table(codex_home: &Path) -> Option<PathBuf> {
    let path = codex_home.join("config.toml");
    let text = std::fs::read_to_string(&path).ok()?;
    // shortcut: headers only (also subtables such as [mcp_servers.membaton.env]); a dotted key outside them is missed
    let found = text.lines().any(|l| {
        let l = l.split('#').next().unwrap_or("").trim();
        let parts: Vec<&str> = l.trim_matches(['[', ']']).split('.').map(|p| p.trim().trim_matches(['"', '\''])).collect();
        l.starts_with('[') && parts.len() >= 2 && parts[..2] == ["mcp_servers", "membaton"]
    });
    found.then_some(path)
}

/// The line setup's, `update`'s and uninstall's summaries and doctor give for a leftover Codex table (spec 4).
pub fn table_line(path: &Path) -> String {
    format!("Delete the [mcp_servers.membaton] table from {}; while it exists Codex runs it instead of the plugin's MCP relay and shows no MemBaton tools.", path.display())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegKind {
    Sz,
    ExpandSz,
}

fn same_dir(entry: &str, dir: &str, expand: &dyn Fn(&str) -> String) -> bool {
    let norm = |s: &str| s.trim().trim_end_matches(['\\', '/']).to_lowercase();
    !entry.trim().is_empty() && norm(&expand(entry)) == norm(dir)
}

/// The user `Path` with the install folder added, or `None` when an entry equals it (case-insensitive,
/// expanded). `entry` is the unexpanded form for `REG_EXPAND_SZ` (also when the value is created), `dir` the
/// expanded folder for `REG_SZ`. It goes after a `;` and before any trailing `;`, so `path_without` gives back
/// every other byte.
pub fn path_with(current: Option<(&str, RegKind)>, entry: &str, dir: &str, expand: &dyn Fn(&str) -> String) -> Option<(String, RegKind)> {
    let Some((value, kind)) = current else { return Some((entry.to_string(), RegKind::ExpandSz)) };
    if value.split(';').any(|e| same_dir(e, dir, expand)) {
        return None;
    }
    let add = if kind == RegKind::ExpandSz { entry } else { dir };
    let base = value.trim_end_matches(';');
    Some((format!("{base};{add}{}", &value[base.len()..]), kind))
}

/// The user `Path` without setup's entry: `None` when it holds none, `Some(None)` when it held only that entry
/// (setup created the value: delete it); other entries and separators stay as they are.
pub fn path_without(current: &str, dir: &str, expand: &dyn Fn(&str) -> String) -> Option<Option<String>> {
    let kept: Vec<&str> = current.split(';').filter(|e| !same_dir(e, dir, expand)).collect();
    (kept.len() != current.split(';').count()).then(|| (!kept.is_empty()).then(|| kept.join(";")))
}

/// The HKCU Run value text.
pub fn run_value(exe: &Path) -> String {
    format!("\"{}\" ensure", exe.display())
}

fn mentions_repo(v: &Value) -> bool {
    match v {
        Value::String(s) => s.to_ascii_lowercase().contains(MARKETPLACE),
        Value::Array(a) => a.iter().any(mentions_repo),
        Value::Object(m) => m.values().any(mentions_repo),
        _ => false,
    }
}

/// The name a host's `plugin marketplace list --json` gives `wotjr1649/marketplace`: an object with a `name` that
/// mentions the repository, or a key whose value does.
// reading: the hosts' list formats are not specified; D8's real runs check them.
pub fn find_marketplace(v: &Value) -> Option<String> {
    match v {
        Value::Array(a) => a.iter().find_map(find_marketplace),
        Value::Object(m) => {
            if let Some(Value::String(n)) = m.get("name")
                && mentions_repo(v)
            {
                return Some(n.clone());
            }
            m.iter().find_map(|(k, x)| match x {
                Value::Object(o) if !o.contains_key("name") && mentions_repo(x) => Some(k.clone()),
                _ => find_marketplace(x),
            })
        }
        _ => None,
    }
}

/// The `[marketplaces.<name>]` table of Codex's `config.toml` whose lines mention the repository (read only).
pub fn codex_config_marketplace(text: &str) -> Option<String> {
    let mut current = None;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            current = line.strip_prefix("[marketplaces.").and_then(|r| r.strip_suffix(']')).map(|n| n.trim_matches('"').to_string());
        } else if line.to_ascii_lowercase().contains(MARKETPLACE) && current.is_some() {
            return current;
        }
    }
    None
}

/// The plugin appears in `plugin list --json` (Codex: under `installed`) as `membaton` or `membaton@<m>`.
pub fn plugin_listed(v: &Value) -> bool {
    fn any(v: &Value) -> bool {
        match v {
            Value::String(s) => s == PLUGIN || s.starts_with("membaton@"),
            Value::Array(a) => a.iter().any(any),
            Value::Object(m) => m.values().any(any),
            _ => false,
        }
    }
    any(v.get("installed").unwrap_or(v))
}

// ---- the hosts ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Claude,
    Codex,
}

impl Host {
    fn label(self) -> &'static str {
        match self {
            Host::Claude => "Claude Code",
            Host::Codex => "Codex",
        }
    }

    fn cmd(self) -> &'static str {
        match self {
            Host::Claude => "claude",
            Host::Codex => "codex",
        }
    }

    fn install(self, m: &str) -> Vec<String> {
        let sel = format!("{PLUGIN}@{m}");
        match self {
            Host::Claude => vec!["plugin".into(), "install".into(), sel, "--scope".into(), "user".into()],
            Host::Codex => vec!["plugin".into(), "add".into(), sel],
        }
    }

    fn remove(self, m: &str) -> Vec<String> {
        let sel = format!("{PLUGIN}@{m}");
        match self {
            Host::Claude => vec!["plugin".into(), "uninstall".into(), sel],
            Host::Codex => vec!["plugin".into(), "remove".into(), sel],
        }
    }

    /// The refresh of a listed marketplace: the first of `update`'s commands.
    fn refresh(self, m: &str) -> Vec<String> {
        self.update(m).remove(0)
    }

    fn update(self, m: &str) -> Vec<Vec<String>> {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match self {
            Host::Claude => vec![v(&["plugin", "marketplace", "update", m]), v(&["plugin", "update", &format!("{PLUGIN}@{m}")])],
            Host::Codex => vec![v(&["plugin", "marketplace", "upgrade", m])],
        }
    }
}

fn find_host(host: Host, path_var: Option<&OsStr>) -> Option<PathBuf> {
    match host {
        Host::Claude => crate::summarizer::claude::find_claude(path_var),
        Host::Codex => crate::summarizer::codex::find_codex(path_var),
    }
}

struct Run {
    ok: bool,
    out: String,
    err: String,
}

/// A host or `gh` command, stopped after `limit` (spec 5: 5 minutes) with every process it started, which counts as a
/// failure. After a normal exit a host's long-lived helper survives (the runner's Host kind, 0016 spec 3).
fn run(exe: &Path, args: &[String], limit: Duration) -> Run {
    use crate::proc::{Kind, Opts, Pipe};
    // both pipes read meanwhile: a full pipe would stall the command
    let o = Opts { stdout: Pipe::Read(HOST_OUTPUT_CAP), stderr: Pipe::Read(HOST_OUTPUT_CAP), ..Opts::new(Kind::Host, limit) };
    match proc::run(Command::new(exe).args(args), o) {
        Err(e) => Run { ok: false, out: String::new(), err: e.to_string() },
        Ok(o) => match o.status {
            Some(st) => Run { ok: st.success(), out: String::from_utf8_lossy(&o.stdout).into_owned(), err: String::from_utf8_lossy(&o.stderr).trim().to_string() },
            None => Run { ok: false, out: String::new(), err: format!("it did not end within {} s and was stopped", limit.as_secs()) },
        },
    }
}

/// The bytes kept of each of a host or `gh` command's outputs.
const HOST_OUTPUT_CAP: usize = 16 << 20;

/// A host command as the user would type it; Codex's `--json` on `marketplace add` is only for MemBaton's reading.
fn shown(host: Host, args: &[String]) -> String {
    let hide = host == Host::Codex && args.get(2).is_some_and(|a| a == "add");
    let shown: Vec<&str> = args.iter().map(String::as_str).filter(|a| !(hide && *a == "--json")).collect();
    format!("{} {}", host.cmd(), shown.join(" "))
}

struct HostCtx<'a> {
    host: Host,
    exe: PathBuf,
    codex_home: &'a Path,
    limit: Duration,
}

impl HostCtx<'_> {
    /// Runs a host command, announced first (spec 5).
    fn run(&self, ui: &mut dyn Ui, args: &[String]) -> Run {
        ui.say(&format!("Running `{}` (this can take a minute)", shown(self.host, args)));
        run(&self.exe, args, self.limit)
    }

    /// A host command's JSON; `loud` announces it first (the read-only ones are announced together, spec 5).
    fn json(&self, ui: &mut dyn Ui, loud: bool, args: &[&str]) -> Result<Value, String> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let r = if loud { self.run(ui, &args) } else { run(&self.exe, &args, self.limit) };
        if !r.ok {
            return Err(format!("`{}` failed: {}", shown(self.host, &args), r.err));
        }
        serde_json::from_str(&r.out).map_err(|_| format!("`{}` did not print JSON", shown(self.host, &args)))
    }

    fn marketplace(&self, ui: &mut dyn Ui, loud: bool) -> Option<String> {
        let listed = self.json(ui, loud, &["plugin", "marketplace", "list", "--json"]).ok().and_then(|v| find_marketplace(&v));
        listed.or_else(|| match self.host {
            Host::Codex => std::fs::read_to_string(self.codex_home.join("config.toml")).ok().and_then(|t| codex_config_marketplace(&t)),
            Host::Claude => None,
        })
    }

    /// Runs one host command and reports it; false on failure.
    fn step(&self, ui: &mut dyn Ui, args: &[String]) -> bool {
        let r = self.run(ui, args);
        if r.ok {
            ui.say(&format!("Ran `{}`.", shown(self.host, args)));
        } else {
            ui.say(&format!("`{}` failed: {}", shown(self.host, args), r.err));
        }
        r.ok
    }

    fn add_args(&self) -> Vec<String> {
        let mut args = vec!["plugin".to_string(), "marketplace".into(), "add".into(), MARKETPLACE.into()];
        if self.host == Host::Codex {
            args.push("--json".into());
        }
        args
    }

    /// Adds `wotjr1649/marketplace` and returns the name the host gives it.
    fn add_marketplace(&self, ui: &mut dyn Ui) -> Result<String, String> {
        let args = self.add_args();
        let r = self.run(ui, &args);
        if !r.ok {
            return Err(format!("`{}` failed: {}", shown(self.host, &args), r.err));
        }
        let added = serde_json::from_str::<Value>(&r.out).ok().and_then(|v| v.get("name").and_then(Value::as_str).map(String::from));
        added.or_else(|| self.marketplace(ui, true)).ok_or_else(|| format!("cannot find the name {} gives the marketplace {MARKETPLACE}", self.host.label()))
    }
}

// ---- the registry (never with a test home) ----

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// A string value under HKCU with its type; `Ok(None)` only when the key or value is absent. Any other failure
/// (another type, access denied) is an error, so a caller never rewrites a value it could not read.
pub fn reg_read(key: &str, name: &str) -> Result<Option<(String, RegKind)>, String> {
    use windows_sys::Win32::System::Registry::*;
    let (k, n) = (wide(key), wide(name));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let failed = |rc: u32| format!("cannot read HKCU\\{key} {name}: {}", win32_text(rc));
    // a value that grows between the two calls (ERROR_MORE_DATA) is read again
    for _ in 0..3 {
        let (mut kind, mut len) = (0u32, 0u32);
        // SAFETY: the first call asks for the size, the second fills a buffer of that size.
        unsafe {
            match RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr(), flags, &mut kind, std::ptr::null_mut(), &mut len) {
                0 => {}
                2 => return Ok(None), // ERROR_FILE_NOT_FOUND
                rc => return Err(failed(rc)),
            }
            let mut buf = vec![0u16; (len as usize).div_ceil(2)];
            match RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr(), flags, &mut kind, buf.as_mut_ptr().cast(), &mut len) {
                0 => {
                    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    return Ok(Some((String::from_utf16_lossy(&buf[..end]), if kind == REG_EXPAND_SZ { RegKind::ExpandSz } else { RegKind::Sz })));
                }
                2 => return Ok(None),
                234 => continue, // ERROR_MORE_DATA
                rc => return Err(failed(rc)),
            }
        }
    }
    Err(format!("cannot read HKCU\\{key} {name}: it kept changing"))
}

fn reg_write(key: &str, name: &str, value: &str, kind: RegKind) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::*;
    let data = wide(value);
    let t = if kind == RegKind::ExpandSz { REG_EXPAND_SZ } else { REG_SZ };
    // SAFETY: NUL-terminated strings and the data length in bytes.
    let rc = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr(), t, data.as_ptr().cast(), (data.len() * 2) as u32) };
    if rc != 0 { Err(format!("cannot write HKCU\\{key}\\{name}: {}", win32_text(rc))) } else { Ok(()) }
}

fn reg_delete(key: &str, name: &str) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::RegDeleteKeyValueW;
    use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
    // SAFETY: NUL-terminated strings.
    let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr()) };
    if rc != 0 && rc != 2 { Err(format!("cannot delete HKCU\\{key}\\{name}: {}", win32_text(rc))) } else { Ok(()) }
}

/// Tells running programs that the user environment changed.
fn broadcast_env() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
    let env = wide("Environment");
    // SAFETY: a NUL-terminated string that outlives the call.
    unsafe {
        SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, env.as_ptr() as isize, SMTO_ABORTIFHUNG, 5000, std::ptr::null_mut());
    }
}

/// `%VAR%` expanded with this process's environment; an unknown variable stays as written.
pub fn expand(s: &str) -> String {
    let parts: Vec<&str> = s.split('%').collect();
    let mut out = String::from(parts[0]);
    let mut i = 1;
    while i < parts.len() {
        match std::env::var(parts[i]) {
            Ok(v) if i + 1 < parts.len() && !parts[i].is_empty() => {
                out.push_str(&v);
                out.push_str(parts[i + 1]);
                i += 2;
            }
            _ => {
                out.push('%');
                out.push_str(parts[i]);
                i += 1;
            }
        }
    }
    out
}

// ---- setup ----

/// The setup record `state/setup.json` (`version`, `at_ms`): setup ran to its end with steps 1 and 2 done.
pub fn record_path(home: &Home) -> PathBuf {
    home.dir.join("state").join("setup.json")
}

/// `exe` is the installed exe and the setup record is missing.
pub fn unfinished(home: &Home, exe: &Path) -> bool {
    upgrade::install_dir(home).is_ok_and(|d| upgrade::same_file(exe, &d.join(upgrade::EXE))) && !record_path(home).is_file()
}

fn write_record(home: &Home) -> Result<(), String> {
    let path = record_path(home);
    let body = serde_json::json!({"version": daemon::VERSION, "at_ms": auth::now_ms()}).to_string();
    std::fs::create_dir_all(home.dir.join("state")).and_then(|()| upgrade::write_atomic(&path, body.as_bytes())).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Holds `upgrade.lock` for setup, `update` and uninstall: refused for another account, stopped while an update runs.
fn begin(c: &Ctx, ui: &mut dyn Ui, name: &str) -> Option<std::fs::File> {
    if let Some(m) = &c.other_account {
        ui.say(&format!("membaton {name}: {m}."));
        return None;
    }
    match upgrade::hold_lock(&c.home, Duration::from_secs(1)) {
        Ok(Some(f)) => Some(f),
        Ok(None) => {
            ui.say(&format!("membaton {name}: {BUSY}."));
            None
        }
        Err(e) => {
            ui.say(&format!("membaton {name}: cannot open upgrade.lock: {e}"));
            None
        }
    }
}

/// Setup's output: `membaton` commands named by the full path until `Path` holds the install folder; the `[ok]`,
/// `[skip]` and `[fail]` lines kept for the summary.
struct Out<'a> {
    ui: &'a mut dyn Ui,
    home: &'a Home,
    on_path: bool,
    marks: Vec<String>,
}

impl Ui for Out<'_> {
    fn say(&mut self, line: &str) {
        let line = if self.on_path { line.to_string() } else { full_commands(line, self.home) };
        if ["[ok] ", "[skip] ", "[fail] "].iter().any(|p| line.starts_with(p)) {
            self.marks.push(line.clone());
        }
        self.ui.say(&line);
    }

    fn console(&self) -> bool {
        self.ui.console()
    }

    fn read(&mut self, prompt: &str) -> Option<String> {
        self.ui.read(prompt)
    }
}

/// Step 1 as read: the port, whether it is stored, whether the user variable `MEMBATON_PORT` exists, the port notes.
struct PortPlan {
    port: u16,
    store: bool,
    var: bool,
    notes: Vec<String>,
}

/// Step 1's checks, changing nothing; an error stops setup.
fn read_port(c: &Ctx) -> Result<PortPlan, String> {
    let s = settings::load_from_env(&c.home.dir).settings;
    let effective = daemon::effective_port(&c.home, &s).ok();
    let token = auth::read_token(&c.home.dir).ok();
    let holds = |p: u16| token.as_deref().is_some_and(|t| matches!(client::probe(p, Some(t), Instant::now() + Duration::from_secs(1)), Probe::Ok(_)));
    let choice = port::choose_port(s.daemon_port, &port::excluded_ranges(), port::dynamic_range(), &|p| port::test_bind(p).is_ok(), &holds)?;
    let p = choice.port;
    if let Ok(LockState::Running { port: rp, .. }) = daemon::read_lock(&c.home.dir)
        && rp != p
    {
        return Err(format!("The daemon runs on port {rp}, not {p}; run `membaton daemon stop` first, then `membaton setup` again."));
    }
    Ok(PortPlan { port: p, store: effective != Some(p), var: port_var_present(c)?, notes: choice.notes })
}

enum ExeState {
    Runs,
    Keep(Version),
    Install,
}

fn exe_state(c: &Ctx) -> ExeState {
    let live = live(c);
    if live.is_file() {
        if upgrade::same_file(&c.exe, &live) {
            return ExeState::Runs;
        }
        let installed = upgrade::exe_version(&live, upgrade::version_limit(&c.home)).ok().and_then(|t| t.strip_prefix("membaton ").and_then(Version::parse));
        if let Some(v) = installed
            && v >= Version::current()
        {
            return ExeState::Keep(v);
        }
    }
    ExeState::Install
}

enum PathPlan {
    Done,
    Add,
    Unreadable(String),
}

fn read_path(c: &Ctx, dir: &str, entry: &str) -> PathPlan {
    let current = if c.home.test {
        None
    } else {
        match reg_read(ENV_KEY, "Path") {
            Ok(v) => v,
            Err(e) => return PathPlan::Unreadable(e),
        }
    };
    match path_with(current.as_ref().map(|(v, k)| (v.as_str(), *k)), entry, dir, &expand) {
        Some(_) => PathPlan::Add,
        None => PathPlan::Done,
    }
}

enum HostPlan {
    Missing,
    Unreadable(String),
    Installed,
    /// The marketplace's name when the host lists it.
    Install(Option<String>),
}

/// A host's plugin state from its read-only commands (`--version`, `plugin list`, `plugin marketplace list`).
fn read_host<'a>(c: &'a Ctx, ui: &mut dyn Ui, host: Host) -> (Option<HostCtx<'a>>, HostPlan) {
    let Some(exe) = find_host(host, c.path_var.as_deref()) else { return (None, HostPlan::Missing) };
    let h = HostCtx { host, exe, codex_home: &c.codex_home, limit: c.command_timeout };
    let plan = match h.json(ui, false, &["plugin", "list", "--json"]) {
        Err(e) => HostPlan::Unreadable(e),
        Ok(v) if plugin_listed(&v) => HostPlan::Installed,
        Ok(_) => HostPlan::Install(h.marketplace(ui, false)),
    };
    (Some(h), plan)
}

/// The commands a host's plugin install runs, quoted.
fn install_cmds(h: &HostCtx, m: Option<&str>) -> String {
    let install = format!("`{}`", shown(h.host, &h.host.install(m.unwrap_or("<m>"))));
    match m {
        Some(m) => format!("`{}`, then {install}", shown(h.host, &h.host.refresh(m))),
        None => format!("`{}`, then {install} (the marketplace name it reports)", shown(h.host, &h.add_args())),
    }
}

/// One setup registry change as its lines name it: the result line's `name`, `what` it does, the command `by_hand` and
/// the `ok` text.
struct Change<'a> {
    name: &'a str,
    what: &'a str,
    by_hand: &'a str,
    ok: &'a str,
}

/// Setup's registry change: printed with a test home, made when accepted, else its command printed.
fn reg_step(c: &Ctx, ui: &mut dyn Ui, ch: &Change, accepted: bool, act: &dyn Fn() -> Result<(), String>) -> bool {
    let Change { name, what, by_hand, ok } = *ch;
    if !accepted {
        mark(ui, "skip", name, format!("not accepted. To {what} yourself: {by_hand}"));
        return true;
    }
    if c.home.test {
        mark(ui, "skip", name, format!("test home: would {what}"));
        return true;
    }
    match act() {
        Ok(()) => {
            mark(ui, "ok", name, ok);
            true
        }
        Err(e) => {
            mark(ui, "fail", name, format!("could not {what}: {e}. Next: {by_hand}"));
            false
        }
    }
}

/// The plan's consents: with `--yes` all, without a console none, else the one question (`None`: cancelled).
fn decide(c: &Ctx, ui: &mut dyn Ui, optional: &[(&str, String)]) -> Option<Vec<bool>> {
    let all = |v: bool| Some(vec![v; optional.len()]);
    if c.yes {
        ui.say("--yes or MEMBATON_YES=1: proceeding with this plan.");
        return all(true);
    }
    if !ui.console() {
        ui.say("No console to answer: the optional steps are skipped and their commands printed. `membaton setup --yes` accepts this plan without a question.");
        return all(false);
    }
    match plan_choice(ui) {
        Choice::Proceed => all(true),
        Choice::Cancel => None,
        Choice::Choose => optional.iter().map(|(_, q)| step_choice(ui, q)).collect(),
    }
}

/// `membaton setup`; false when a step failed or setup was cancelled (exit 1).
pub fn setup(c: &Ctx, ui: &mut dyn Ui) -> bool {
    if !c.home.test
        && let Err(e) = known_local_app_data().and_then(|k| localappdata_check(std::env::var("LOCALAPPDATA").ok().as_deref(), &k))
    {
        ui.say(&format!("membaton setup: refused: {e}"));
        return false;
    }
    let Some(_lock) = begin(c, ui, "setup") else { return false };
    let dir = match upgrade::install_dir(&c.home) {
        Ok(d) => d.to_string_lossy().into_owned(),
        Err(e) => {
            ui.say(&format!("[fail] exe: {e}"));
            return false;
        }
    };
    let live = live(c);
    let entry = if c.home.test { dir.clone() } else { PATH_ENTRY.to_string() };
    // the state first: nothing changes before the answer, only read-only host commands run (spec 5)
    let path = read_path(c, &dir, &entry);
    let mut o = Out { ui, home: &c.home, on_path: matches!(path, PathPlan::Done), marks: Vec::new() };
    let found: Vec<Host> = [Host::Claude, Host::Codex].into_iter().filter(|h| find_host(*h, c.path_var.as_deref()).is_some()).collect();
    if !found.is_empty() {
        let labels: Vec<&str> = found.iter().map(|h| h.label()).collect();
        let cmds: Vec<String> = found
            .iter()
            .flat_map(|h| {
                let list = |a: &str| format!("`{} plugin {a}`", h.cmd());
                [list("list --json"), list("marketplace list --json")]
            })
            .collect();
        o.say(&format!("Checking {} (read only: {}); this can take a minute.", labels.join(" and "), cmds.join(", ")));
    }
    let port = match read_port(c) {
        Ok(p) => p,
        Err(e) => {
            mark(&mut o, "fail", "port", e);
            o.say("Setup stopped at step 1; nothing was changed.");
            return false;
        }
    };
    let exe = exe_state(c);
    let hosts: Vec<_> = [Host::Claude, Host::Codex].into_iter().map(|h| (h, read_host(c, &mut o, h))).collect();
    let present: Vec<Host> = hosts.iter().filter(|(_, (h, _))| h.is_some()).map(|(host, _)| *host).collect();
    let run = run_value(&live);
    let autostart_done = !c.home.test && reg_read(RUN_KEY, RUN_VALUE).ok().flatten().is_some_and(|(v, _)| v == run);
    let test = if c.home.test { " (test home: printed, not made)" } else { "" };
    let current = Version::current();

    let mut optional: Vec<(&str, String)> = Vec::new();
    o.say("Plan (optional steps default to yes):");
    for n in &port.notes {
        o.say(&format!("  note: {n}"));
    }
    let token = if c.home.dir.join("token").is_file() { "keep the token" } else { "create the token" };
    let var = if port.var {
        optional.push(("var", format!("Delete the user variable {PORT_VAR}, which MemBaton no longer reads?")));
        format!("; optional: delete the user variable {PORT_VAR}, which MemBaton no longer reads{test}")
    } else {
        String::new()
    };
    let stored = if port.store { " (stored as daemon.port)" } else { "" };
    o.say(&format!("  1. Port and token: port {}{stored}, {token}{var}", port.port));
    o.say(&match &exe {
        ExeState::Runs => format!("  2. Exe: done, MemBaton {current} runs from {}", live.display()),
        ExeState::Keep(v) => format!("  2. Exe: done, keep the installed MemBaton {v} in {} (this file is {current})", live.display()),
        ExeState::Install => format!("  2. Exe: install MemBaton {current} as {} (then starts MemBaton)", live.display()),
    });
    o.say(&match &path {
        PathPlan::Done => format!("  3. Path: done, {dir} is on your user Path"),
        PathPlan::Unreadable(e) => format!("  3. Path: {e}; it will not be changed"),
        PathPlan::Add if c.no_path => "  3. Path: declined (--no-path)".to_string(),
        PathPlan::Add => {
            optional.push(("path", "Add MemBaton's folder to your user Path, so `membaton` runs in new terminals?".to_string()));
            format!("  3. Path: optional: add {entry} to your user Path{test}")
        }
    });
    for (host, (h, plan)) in &hosts {
        let label = host.label();
        let text = match (plan, h) {
            (HostPlan::Missing, _) => format!("skip, {} was not found on PATH", host.cmd()),
            (HostPlan::Unreadable(e), _) => format!("cannot tell: {e}"),
            (HostPlan::Installed, _) => "done, installed".to_string(),
            (HostPlan::Install(m), Some(h)) => {
                optional.push((if *host == Host::Claude { "claude" } else { "codex" }, format!("Install the MemBaton plugin for {label}?")));
                format!("optional: run {}", install_cmds(h, m.as_deref()))
            }
            (HostPlan::Install(_), None) => unreachable!("a host to install was found"),
        };
        o.say(&format!("  {}. {label} plugin: {text}", if *host == Host::Claude { 4 } else { 5 }));
    }
    o.say(&if autostart_done {
        format!("  6. Autostart: done, HKCU\\{RUN_KEY} {RUN_VALUE} is {run}")
    } else if c.no_autostart {
        "  6. Autostart: declined (--no-autostart)".to_string()
    } else {
        optional.push(("autostart", "Start the MemBaton daemon when you sign in to Windows?".to_string()));
        format!("  6. Autostart: optional: set HKCU\\{RUN_KEY} {RUN_VALUE} to {run}{test}")
    });
    let idle = !port.store
        && !port.var
        && c.home.dir.join("token").is_file()
        && matches!(exe, ExeState::Runs | ExeState::Keep(_))
        && (matches!(path, PathPlan::Done) || (c.no_path && matches!(path, PathPlan::Add)))
        && hosts.iter().all(|(_, (_, plan))| matches!(plan, HostPlan::Missing | HostPlan::Installed))
        && (autostart_done || c.no_autostart);
    let answers = if idle {
        o.say("MemBaton is already set up; nothing to change.");
        Vec::new()
    } else {
        let Some(a) = decide(c, &mut o, &optional) else {
            o.say("Setup cancelled; nothing was changed.");
            return false;
        };
        a
    };
    let yes = |id: &str| optional.iter().zip(&answers).any(|((i, _), a)| *i == id && *a);

    upgrade::reset_guard(&c.home);
    // step 1 (spec 5): the port and the token first, so the exe's handoff starts its daemon on the stored port
    if !apply_port(c, &mut o, &port, yes("var")) {
        o.say("Setup stopped at step 1; steps 2 to 6 were skipped and the exe is unchanged.");
        upgrade::sweep(&c.home);
        summary(&mut o, c, &present);
        return false;
    }
    let mut ok = exe_step(c, &mut o);
    let installed = ok;
    ok &= home_files_step(c, &mut o, true);
    match &path {
        PathPlan::Done => mark(&mut o, "ok", "Path", format!("{dir} is on your user Path")),
        PathPlan::Unreadable(e) => {
            mark(&mut o, "fail", "Path", format!("{e}; your Path was not changed. Next: add {dir} to your user Path in Settings, Environment Variables"));
            ok = false;
        }
        PathPlan::Add => {
            let accepted = !c.no_path && yes("path");
            let by_hand = format!("add {dir} to your user Path in Settings, Environment Variables");
            // this console lacks the new Path: `on_path` stays false, so the summary names the full path
            let ch = Change { name: "Path", what: &format!("add {entry} to your user Path"), by_hand: &by_hand, ok: &format!("added {dir}") };
            // read again: a change made while the question waited is kept
            let act = || match path_with(reg_read(ENV_KEY, "Path")?.as_ref().map(|(v, k)| (v.as_str(), *k)), &entry, &dir, &expand) {
                Some((v, k)) => reg_write(ENV_KEY, "Path", &v, k).map(|()| broadcast_env()),
                None => Ok(()),
            };
            ok &= reg_step(c, &mut o, &ch, accepted, &act);
        }
    }
    for (host, (h, plan)) in &hosts {
        ok &= host_step(&mut o, *host, h.as_ref(), plan, yes(if *host == Host::Claude { "claude" } else { "codex" }));
    }
    ok &= if autostart_done {
        mark(&mut o, "ok", "autostart", "on");
        true
    } else {
        let accepted = !c.no_autostart && yes("autostart");
        let ch = Change { name: "autostart", what: &format!("set HKCU\\{RUN_KEY} {RUN_VALUE} to {run}"), by_hand: "run `membaton autostart enable`", ok: "on" };
        reg_step(c, &mut o, &ch, accepted, &|| reg_write(RUN_KEY, RUN_VALUE, &run, RegKind::Sz))
    };
    upgrade::sweep(&c.home);
    // whatever the consents: only steps 1 and 2 decide (0003 spec section 3a)
    if installed && let Err(e) = write_record(&c.home) {
        mark(&mut o, "fail", "setup record", format!("{e}. Next: run `membaton setup` again"));
        ok = false;
    }
    summary(&mut o, c, &present);
    ok
}

/// Step 1's changes: the token, `daemon.port` and, if present and accepted, the `MEMBATON_PORT` deletion; false stops
/// setup.
fn apply_port(c: &Ctx, o: &mut dyn Ui, plan: &PortPlan, var_accepted: bool) -> bool {
    if let Err(e) = ensure::ensure_token(&c.home.dir) {
        mark(o, "fail", "port", format!("cannot create the token: {e}. Next: run `membaton doctor`"));
        return false;
    }
    let p = plan.port;
    if plan.store
        && let Err(e) = settings::set(&c.home.dir, "daemon.port", &p.to_string())
    {
        mark(o, "fail", "port", format!("cannot store daemon.port: {e}. Next: run `membaton doctor`"));
        return false;
    }
    mark(o, "ok", "port", format!("{p}, token ready"));
    !plan.var || port_var_step(c, o, var_accepted)
}

/// Whether the user variable `MEMBATON_PORT` exists; with a test home it counts as present, so its step is printed.
fn port_var_present(c: &Ctx) -> Result<bool, String> {
    if c.home.test {
        // settings.md: a test home counts the variable as present unless its test-no-port-var file exists
        return Ok(!c.home.dir.join("test-no-port-var").exists());
    }
    reg_read(ENV_KEY, PORT_VAR)
        .map(|v| v.is_some())
        .map_err(|e| format!("{e}; {PORT_VAR} was not changed. Check it in Settings, Environment Variables, then run `membaton setup` again."))
}

/// The `MEMBATON_PORT` deletion (U56), setup's and `update`'s optional step.
fn port_var_step(c: &Ctx, o: &mut dyn Ui, accepted: bool) -> bool {
    let what = format!("delete the user variable {PORT_VAR}");
    let ch = Change { name: PORT_VAR, what: &what, by_hand: &format!("`reg delete HKCU\\Environment /v {PORT_VAR} /f`"), ok: &format!("done: {what}") };
    reg_step(c, o, &ch, accepted, &|| reg_delete(ENV_KEY, PORT_VAR).map(|()| broadcast_env()))
}

/// Every step's result, then the next steps (spec 5).
fn summary(o: &mut Out, c: &Ctx, present: &[Host]) {
    let marks = std::mem::take(&mut o.marks);
    o.say("Summary:");
    for m in &marks {
        o.say(&format!("  {m}"));
    }
    o.say("Next steps:");
    o.say("- Open a new terminal: terminals and hosts started before this do not see the Path change.");
    if live(c).is_file() && !matches!(daemon::read_lock(&c.home.dir), Ok(LockState::Running { .. })) {
        let logon = !c.home.test && reg_read(RUN_KEY, RUN_VALUE).ok().flatten().is_some();
        o.say(&format!("- MemBaton's daemon is not running yet: it starts with your next Claude Code or Codex session{}.", if logon { ", or when you next sign in to Windows" } else { "" }));
    }
    if present.contains(&Host::Claude) {
        o.say("- Claude Code: to use MemBaton's tools without a prompt, add \"mcp__plugin_membaton_membaton__*\" to permissions.allow in your Claude Code settings.");
    }
    if let Some(t) = codex_table(&c.codex_home) {
        o.say(&format!("- {}", table_line(&t)));
    }
    if present.contains(&Host::Codex) {
        o.say("- Start Codex, open /hooks and approve the MemBaton hooks; approve them again whenever Codex asks.");
    }
    o.say("- Next: choose a summarizer. Run `membaton summarizer detect`.");
}

/// The home files (spec 6a): `README.md` and `settings.example.json` rewritten; with `env` (setup) `.env` made when
/// absent.
fn home_files_step(c: &Ctx, ui: &mut dyn Ui, env: bool) -> bool {
    let dir = c.home.dir.display();
    let r = homefiles::write(&c.home.dir).and_then(|w| if env { homefiles::create_env(&c.home.dir).map(|e| (w, Some(e))) } else { Ok((w, None)) });
    match r {
        Ok((written, env)) => {
            let what = if written.is_empty() { "up to date".to_string() } else { format!("wrote {}", written.join(" and ")) };
            let env = match env {
                Some(true) => "; created .env (comment lines only)",
                Some(false) => "; kept your .env",
                None => "",
            };
            mark(ui, "ok", "home files", format!("{what} in {dir}{env}"));
            true
        }
        Err(e) => {
            mark(ui, "fail", "home files", format!("{e}. Next: run `membaton doctor`"));
            false
        }
    }
}

fn live(c: &Ctx) -> PathBuf {
    upgrade::install_dir(&c.home).map(|d| d.join(upgrade::EXE)).unwrap_or_else(|_| c.exe.clone())
}

fn exe_step(c: &Ctx, ui: &mut dyn Ui) -> bool {
    let live = live(c);
    let current = Version::current();
    match exe_state(c) {
        ExeState::Runs => {
            mark(ui, "ok", "exe", format!("MemBaton {current} runs from {}.", live.display()));
            return true;
        }
        ExeState::Keep(v) => {
            mark(ui, "skip", "exe", format!("Kept the installed MemBaton {v} in {} (this file is {current}).", live.display()));
            return true;
        }
        ExeState::Install => {}
    }
    let (outcome, cause) = upgrade::install_copy(&c.home, &c.exe, &c.limits);
    let cause = cause.map(|c| format!(": {c}")).unwrap_or_default();
    if outcome == "updated" {
        mark(ui, "ok", "exe", format!("Installed MemBaton {current} in {}; its daemon runs.", live.display()));
        true
    } else {
        mark(ui, "fail", "exe", format!("Could not install MemBaton {current} in {} ({outcome}{cause}). Next: run `membaton doctor`, then `membaton setup` again.", live.display()));
        false
    }
}

/// Step 4 for one host: the plugin installed if accepted; a failed host command fails setup without stopping it.
fn host_step(ui: &mut dyn Ui, host: Host, h: Option<&HostCtx>, plan: &HostPlan, accepted: bool) -> bool {
    let name = format!("{} plugin", host.label());
    let Some(h) = h else {
        mark(ui, "skip", &name, format!("{} was not found on PATH", host.cmd()));
        return true;
    };
    match plan {
        HostPlan::Missing => true,
        HostPlan::Unreadable(e) => {
            mark(ui, "fail", &name, format!("{e}. Next: check that `{}` runs in this terminal, then run `membaton setup` again", h.host.cmd()));
            false
        }
        HostPlan::Installed => {
            mark(ui, "ok", &name, "installed");
            true
        }
        HostPlan::Install(m) if !accepted => {
            mark(ui, "skip", &name, format!("not accepted. To install it: {}", install_cmds(h, m.as_deref())));
            true
        }
        HostPlan::Install(m) => {
            // a listed marketplace is refreshed first: its snapshot may predate MemBaton's entry (spec 5 step 4)
            let mut refresh = None;
            let m = match m {
                Some(m) => {
                    let args = h.host.refresh(m);
                    let r = h.run(ui, &args);
                    if !r.ok {
                        mark(ui, "fail", &name, format!("`{}` failed: {}. Next: run it yourself, then `membaton setup` again", shown(h.host, &args), r.err));
                        return false;
                    }
                    refresh = Some(shown(h.host, &args));
                    m.clone()
                }
                None => match h.add_marketplace(ui) {
                    Ok(m) => m,
                    Err(e) => {
                        mark(ui, "fail", &name, format!("{e}. Next: run it yourself, then `membaton setup` again"));
                        return false;
                    }
                },
            };
            let args = h.host.install(&m);
            let r = h.run(ui, &args);
            let cmd = shown(h.host, &args);
            if r.ok {
                let ran = refresh.map(|f| format!("`{f}`, then ")).unwrap_or_default();
                mark(ui, "ok", &name, format!("installed (ran {ran}`{cmd}`)"));
            } else if let Some(f) = refresh {
                // the refresh succeeded and the host still fails the install: the plugin is not in the marketplace it holds
                mark(ui, "fail", &name, format!("`{cmd}` failed after `{f}` succeeded: {}. Next: run `{f}`, then `{cmd}` yourself, then `membaton setup` again", r.err));
            } else {
                mark(ui, "fail", &name, format!("`{cmd}` failed: {}. Next: run it yourself, then `membaton setup` again", r.err));
            }
            r.ok
        }
    }
}

/// The Local AppData Known Folder.
fn known_local_app_data() -> Result<PathBuf, String> {
    daemon::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData, "LocalAppData")
}

// ---- update ----

/// Where an `update`'s exe comes from (spec 7).
enum ExeSource {
    /// The running file, newer than the installed exe (the installer's handover).
    Running,
    /// The newest valid `release.json` among the hosts' installed plugin copies, newer than the installed exe.
    Release(Release),
    /// Nothing newer than the installed version (`None`: it does not answer `--version`).
    Keep(Option<Version>),
}

fn installed_version(c: &Ctx) -> Option<Version> {
    let live = live(c);
    live.is_file().then(|| upgrade::exe_version(&live, upgrade::version_limit(&c.home)).ok()).flatten().and_then(|t| t.strip_prefix("membaton ").and_then(Version::parse))
}

/// The hosts' plugin caches, read as doctor reads them.
fn plugin_caches(c: &Ctx) -> Vec<PathBuf> {
    // shortcut: a test home reads only the Codex home's cache, so a test never sees the user's Claude Code plugins
    let claude = if c.home.test { None } else { std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| daemon::profile_dir().ok().map(|d| d.join(".claude"))) };
    claude.into_iter().chain([c.codex_home.clone()]).map(|d| d.join("plugins").join("cache")).collect()
}

fn exe_source(c: &Ctx) -> ExeSource {
    let installed = installed_version(c);
    if !upgrade::same_file(&c.exe, &live(c)) && installed.is_none_or(|v| Version::current() > v) {
        return ExeSource::Running;
    }
    let newest = plugin_caches(c).iter().flat_map(|d| crate::doctor::cached_plugins(d)).map(|(r, _)| r).max_by_key(|r| r.version);
    match newest {
        Some(r) if installed.is_none_or(|v| r.version > v) => ExeSource::Release(r),
        _ => ExeSource::Keep(installed),
    }
}

fn find_on_path(c: &Ctx, exe: &str) -> Option<PathBuf> {
    std::env::split_paths(c.path_var.as_deref()?).map(|d| d.join(exe)).find(|p| p.is_file())
}

const REPO: &str = "wotjr1649/membaton";

/// `gh attestation verify` as the installer runs it, when `gh auth status` succeeds; else said skipped.
fn attest(c: &Ctx, ui: &mut dyn Ui, file: &Path) -> Result<(), String> {
    let s = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let Some(gh) = find_on_path(c, "gh.exe").filter(|gh| run(gh, &s(&["auth", "status"]), c.command_timeout).ok) else {
        ui.say("The build attestation check was skipped: gh is not installed or not signed in (gh auth status). The SHA-256 matched.");
        return Ok(());
    };
    let workflow = format!("{REPO}/.github/workflows/release.yml");
    let r = run(&gh, &s(&["attestation", "verify", &file.to_string_lossy(), "-R", REPO, "--signer-workflow", &workflow, "--source-ref", "refs/heads/main"]), c.command_timeout);
    if !r.ok {
        return Err(format!("gh attestation verify failed: {}", r.err));
    }
    ui.say("The build attestation was verified with gh.");
    Ok(())
}

/// `rel` downloaded into the install folder as the upgrader does, with curl's progress bar (a test's `download`
/// file instead), its SHA-256, `--version` and attestation checked; a failure deletes the download.
fn fetch(c: &Ctx, ui: &mut dyn Ui, rel: &Release) -> Result<PathBuf, String> {
    let dir = upgrade::install_dir(&c.home)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let dl = dir.join(format!("membaton.{}.download", auth::now_ms()));
    let mut get = || -> Result<(), String> {
        if let Some(src) = &c.download {
            std::fs::copy(src, &dl).map_err(|e| format!("cannot copy {}: {e}", src.display()))?;
        } else {
            ui.say(&format!("Downloading MemBaton {} ...", rel.version));
            let mut curl = Command::new(ensure::windows_dir()?.join(r"System32\curl.exe"));
            curl.args(["-#", "-fL", "--proto", "=https", "--proto-redir", "=https", "--max-filesize", "64M", "--max-time", "300", "-o"]).arg(&dl).arg(&rel.url);
            // curl's progress bar stays on this console, so its outputs are not read; the deadline is --max-time plus 30 s
            let o = proc::Opts { stdout: proc::Pipe::Inherit, stderr: proc::Pipe::Inherit, ..proc::Opts::new(proc::Kind::Owned, Duration::from_secs(330)) };
            let out = proc::run(&mut curl, o).map_err(|e| format!("cannot run curl.exe: {e}"))?;
            match out.status {
                None => return Err("the download did not end within 330 s and was stopped".into()),
                Some(st) if !st.success() => return Err(format!("the download failed (curl exit code {})", st.code().unwrap_or(-1))),
                Some(_) => {}
            }
        }
        upgrade::verify(rel, &dl, upgrade::version_limit(&c.home))?;
        attest(c, ui, &dl)
    };
    get().map(|()| dl.clone()).inspect_err(|_| {
        let _ = std::fs::remove_file(&dl);
    })
}

/// How a host's installed plugin compares with the catalog's newest.
enum Compare {
    Current(Version),
    Older(Version, Version),
    Unknown(String),
}

/// A host's plugin as `update` reads it.
enum UpdatePlan {
    Missing,
    NotInstalled,
    Unreadable(String),
    NoMarketplace,
    Current(Version),
    Update(String, Compare),
}

/// The `membaton` entry of a host's `plugin list --json`: an object of the top-level array or of `installed` (0010 spec section 11).
fn plugin_entry(v: &Value) -> Option<&Value> {
    let named = |s: &str| s == PLUGIN || s.starts_with("membaton@");
    v.get("installed").unwrap_or(v).as_array()?.iter().find(|e| ["id", "pluginId", "name"].iter().any(|k| e.get(k).and_then(Value::as_str).is_some_and(named)))
}

fn plugin_version(v: &Value) -> Option<Version> {
    plugin_entry(v)?.get("version")?.as_str().and_then(Version::parse)
}

fn catalog_file(host: Host) -> &'static str {
    match host {
        Host::Claude => ".claude-plugin/marketplace.json",
        Host::Codex => ".agents/plugins/marketplace.json",
    }
}

/// The `membaton` entry's `source.ref` in a catalog, without its leading `v`.
fn catalog_version(v: &Value) -> Option<Version> {
    match v {
        Value::Array(a) => a.iter().find_map(catalog_version),
        Value::Object(m) => {
            if m.get("name").and_then(Value::as_str) == Some(PLUGIN)
                && let Some(r) = m.get("source").and_then(|s| s.get("ref")).and_then(Value::as_str)
            {
                return Version::parse(r.strip_prefix('v').unwrap_or(r));
            }
            m.values().find_map(catalog_version)
        }
        _ => None,
    }
}

/// The newest plugin version in a host's catalog: read-only, from `c.catalog` in a test, else by curl (never in a test home).
fn newest(c: &Ctx, host: Host) -> Result<Version, String> {
    let rel = catalog_file(host);
    let text = if let Some(dir) = &c.catalog {
        std::fs::read_to_string(dir.join(rel)).map_err(|e| format!("cannot read the catalog {rel}: {e}"))?
    } else if c.home.test {
        return Err("no catalog in a test home".into());
    } else {
        let mut curl = Command::new(ensure::windows_dir()?.join(r"System32\curl.exe"));
        curl.args(["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-filesize", "1M", "--max-time", "30"])
            .arg(format!("https://raw.githubusercontent.com/{MARKETPLACE}/HEAD/{rel}"));
        // the deadline: --max-time plus 30 s; the cap above --max-filesize
        let o = proc::Opts { stdout: proc::Pipe::Read(2 << 20), ..proc::Opts::new(proc::Kind::Owned, Duration::from_secs(60)) };
        let out = proc::run(&mut curl, o).map_err(|e| format!("cannot run curl.exe: {e}"))?;
        match out.status {
            None => return Err(format!("cannot fetch the catalog {rel} (stopped after 60 s)")),
            Some(st) if !st.success() => return Err(format!("cannot fetch the catalog {rel} (curl exit code {})", st.code().unwrap_or(-1))),
            Some(_) => {}
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    serde_json::from_str::<Value>(&text).ok().and_then(|v| catalog_version(&v)).ok_or_else(|| format!("the catalog {rel} names no MemBaton version"))
}

fn compare(c: &Ctx, host: Host, list: &Value) -> Compare {
    let Some(old) = plugin_version(list) else { return Compare::Unknown("the plugin list names no readable MemBaton version".into()) };
    match newest(c, host) {
        Ok(new) if old >= new => Compare::Current(old),
        Ok(new) => Compare::Older(old, new),
        Err(e) => Compare::Unknown(e),
    }
}

/// `membaton update` (0003 spec section 7, U55; 0010 spec sections 4 and 11): reads what is newest, prints the plan without a
/// question, then updates what is older: the plugins, the exe under `upgrade.lock` (held throughout, so the sweep never
/// runs beside an upgrader), the `MEMBATON_PORT` deletion, the sweep and the home files, and a summary. With nothing to do
/// it says so and ends.
pub fn update(c: &Ctx, ui: &mut dyn Ui) -> bool {
    if !c.home.test
        && let Err(e) = known_local_app_data().and_then(|k| localappdata_check(std::env::var("LOCALAPPDATA").ok().as_deref(), &k))
    {
        ui.say(&format!("membaton update: refused: {e}"));
        return false;
    }
    let Some(_lock) = begin(c, ui, "update") else { return false };
    let dir = upgrade::install_dir(&c.home).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let entry = if c.home.test { dir.clone() } else { PATH_ENTRY.to_string() };
    let mut o = Out { ui, home: &c.home, on_path: matches!(read_path(c, &dir, &entry), PathPlan::Done), marks: Vec::new() };
    let found: Vec<HostCtx> = [Host::Claude, Host::Codex].into_iter().filter_map(|host| find_host(host, c.path_var.as_deref()).map(|exe| HostCtx { host, exe, codex_home: &c.codex_home, limit: c.command_timeout })).collect();
    if !found.is_empty() {
        let cmds: Vec<String> = found.iter().flat_map(|h| [format!("`{} plugin list --json`", h.host.cmd()), format!("`{} plugin marketplace list --json`", h.host.cmd())]).collect();
        o.say(&format!("Checking {} (read only: {}); this can take a minute.", found.iter().map(|h| h.host.label()).collect::<Vec<_>>().join(" and "), cmds.join(", ")));
    }
    let mut hosts: Vec<(Host, Option<HostCtx>, UpdatePlan)> = Vec::new();
    for host in [Host::Claude, Host::Codex] {
        let h = found.iter().find(|h| h.host == host).map(|h| HostCtx { host, exe: h.exe.clone(), codex_home: &c.codex_home, limit: c.command_timeout });
        let plan = match &h {
            None => UpdatePlan::Missing,
            Some(h) => match h.json(&mut o, false, &["plugin", "list", "--json"]) {
                Err(e) => UpdatePlan::Unreadable(e),
                Ok(v) if !plugin_listed(&v) => UpdatePlan::NotInstalled,
                Ok(v) => {
                    let cmp = compare(c, host, &v);
                    // a missing marketplace is a failure even for a current plugin (0010 spec section 11)
                    h.marketplace(&mut o, false).map_or(UpdatePlan::NoMarketplace, |m| match cmp {
                        Compare::Current(old) => UpdatePlan::Current(old),
                        cmp => UpdatePlan::Update(m, cmp),
                    })
                }
            },
        };
        hosts.push((host, h, plan));
    }
    let (var, var_failed) = match port_var_present(c) {
        Ok(v) => (v, false),
        Err(e) => {
            mark(&mut o, "fail", PORT_VAR, e);
            (false, true)
        }
    };
    let live = live(c);
    let current = Version::current();
    let test = if c.home.test { " (test home: printed, not made)" } else { "" };
    let src = exe_source(c);
    let files = homefiles::pending(&c.home.dir);
    if !var && !var_failed && files.is_empty() && matches!(src, ExeSource::Keep(Some(_))) && hosts.iter().all(|(_, _, p)| matches!(p, UpdatePlan::Missing | UpdatePlan::NotInstalled | UpdatePlan::Current(_))) {
        let mut parts: Vec<String> = hosts.iter().filter_map(|(host, _, p)| if let UpdatePlan::Current(v) = p { Some(format!("{} plugin {v}", host.label())) } else { None }).collect();
        if let ExeSource::Keep(Some(v)) = &src {
            parts.push(format!("exe {v}"));
        }
        upgrade::reset_guard(&c.home);
        upgrade::sweep(&c.home);
        o.say(&format!("MemBaton is up to date: {}.", parts.join(", ")));
        return true;
    }
    o.say("Plan:");
    for (i, (host, h, plan)) in hosts.iter().enumerate() {
        let label = host.label();
        let text = match (plan, h) {
            (UpdatePlan::Missing, _) => format!("skip, {} was not found on PATH", host.cmd()),
            (UpdatePlan::NotInstalled, _) => "skip, the MemBaton plugin is not installed (`membaton setup` installs it)".to_string(),
            (UpdatePlan::Unreadable(e), _) => format!("cannot tell: {e}"),
            (UpdatePlan::NoMarketplace, _) => format!("cannot update: the marketplace {MARKETPLACE} is not added; run `membaton setup`"),
            (UpdatePlan::Current(v), _) => format!("up to date ({v})"),
            (UpdatePlan::Update(m, cmp), Some(_)) => {
                let cmds = host.update(m).iter().map(|a| format!("`{}`", shown(*host, a))).collect::<Vec<_>>().join(", then ");
                let when = if *host == Host::Claude { "Claude Code applies it at its next start" } else { "at once; approve the hooks in /hooks if Codex asks" };
                match cmp {
                    Compare::Older(old, new) => format!("{old} to {new}: run {cmds} ({when})"),
                    Compare::Unknown(why) => format!("run {cmds} ({when}) (cannot compare: {why})"),
                    Compare::Current(_) => unreachable!("a current plugin has no update"),
                }
            }
            (UpdatePlan::Update(..), None) => unreachable!("a host to update was found"),
        };
        o.say(&format!("  {}. {label} plugin: {text}", i + 1));
    }
    o.say(&match &src {
        ExeSource::Running => format!("  3. Exe: install MemBaton {current} from {} as {}, restarting its daemon", c.exe.display(), live.display()),
        ExeSource::Release(r) => format!("  3. Exe: download MemBaton {} from {}, check its SHA-256, version and (when gh is signed in) build attestation, install it as {} and restart its daemon", r.version, r.url, live.display()),
        ExeSource::Keep(v) => format!("  3. Exe: keep MemBaton {} unless an updated plugin names a newer release, which is then downloaded and checked", v.map_or("(not installed)".to_string(), |v| v.to_string())),
    });
    if var {
        o.say(&format!("  4. {PORT_VAR}: delete the user variable, which MemBaton no longer reads{test}"));
    }
    // numbered on: an absent MEMBATON_PORT step leaves no gap
    let n = if var { 5 } else { 4 };
    o.say(&if files.is_empty() { format!("  {n}. Home files: up to date in {}", c.home.dir.display()) } else { format!("  {n}. Home files: write README.md and settings.example.json in {}", c.home.dir.display()) });

    upgrade::reset_guard(&c.home);
    let mut ok = !var_failed;
    let mut updated: Vec<Host> = Vec::new();
    for (host, h, plan) in &hosts {
        let name = format!("{} plugin", host.label());
        match (plan, h) {
            (UpdatePlan::Current(v), _) => mark(&mut o, "ok", &name, format!("up to date ({v})")),
            (UpdatePlan::Update(m, cmp), Some(h)) => {
                if host.update(m).iter().all(|a| h.step(&mut o, a)) {
                    let now = h.json(&mut o, false, &["plugin", "list", "--json"]).ok().and_then(|v| plugin_version(&v));
                    let text = match (cmp, now) {
                        (Compare::Older(old, new), Some(n)) if n >= *new => format!("updated {old} to {n}"),
                        (_, Some(n)) => format!("ran the update; it lists {n}"),
                        (_, None) => "ran the update; its plugin list names no readable version".to_string(),
                    };
                    mark(&mut o, "ok", &name, text);
                    updated.push(*host);
                } else {
                    mark(&mut o, "fail", &name, format!("its update failed (above). Next: run `membaton update` again, or check `{} plugin list`", host.cmd()));
                    ok = false;
                }
            }
            (UpdatePlan::Unreadable(e), _) => {
                mark(&mut o, "fail", &name, format!("{e}. Next: check that `{}` runs in this terminal", host.cmd()));
                ok = false;
            }
            (UpdatePlan::NoMarketplace, _) => {
                mark(&mut o, "fail", &name, format!("the marketplace {MARKETPLACE} is not added. Next: run `membaton setup`"));
                ok = false;
            }
            _ => {}
        }
    }
    // after the plugins: an updated plugin may name a newer release
    let mut exe_updated = false;
    {
        let (outcome, what) = match exe_source(c) {
            ExeSource::Running => (Some(upgrade::install_copy(&c.home, &c.exe, &c.limits)), current),
            ExeSource::Release(r) => match fetch(c, &mut o, &r) {
                Ok(dl) => (Some(upgrade::install_download(&c.home, &dl, r.version, &c.limits)), r.version),
                Err(e) => (Some(("failed".to_string(), Some(e))), r.version),
            },
            ExeSource::Keep(v) => {
                mark(&mut o, "skip", "exe", format!("no newer MemBaton than the installed {}", v.map_or("one".to_string(), |v| v.to_string())));
                (None, current)
            }
        };
        match outcome {
            Some((out, _)) if out == "updated" => {
                mark(&mut o, "ok", "exe", format!("Installed MemBaton {what} as {}; its daemon runs.", live.display()));
                exe_updated = true;
            }
            Some((out, cause)) => {
                let cause = cause.map(|c| format!(": {c}")).unwrap_or_default();
                mark(&mut o, "fail", "exe", format!("Could not install MemBaton {what} ({out}{cause}). Next: run `membaton doctor`, then `membaton update` again."));
                ok = false;
            }
            None => {}
        }
    }
    if var {
        ok &= port_var_step(c, &mut o, true);
    }
    upgrade::sweep(&c.home);
    upgrade::delete_own_image_after_exit(&c.home, "update");
    ok &= home_files_step(c, &mut o, false);
    let marks = std::mem::take(&mut o.marks);
    o.say("Summary:");
    for m in &marks {
        o.say(&format!("  {m}"));
    }
    let next: Vec<String> = [
        updated.contains(&Host::Claude).then(|| "- Restart Claude Code: it applies the plugin update at its next start.".to_string()),
        updated.contains(&Host::Codex).then(|| "- If Codex asks, open /hooks and approve the MemBaton hooks again.".to_string()),
        exe_updated.then(|| "- Start new sessions: running sessions keep the MCP relay of the MemBaton they started with until they end.".to_string()),
        codex_table(&c.codex_home).map(|t| format!("- {}", table_line(&t))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !next.is_empty() {
        o.say("Next steps:");
    }
    for l in &next {
        o.say(l);
    }
    ok
}

// ---- autostart ----

pub fn autostart(c: &Ctx, enable: bool) -> Result<String, String> {
    if c.home.test {
        return Err("autostart is refused with a test home".into());
    }
    if let Some(m) = &c.other_account {
        return Err(format!("autostart {m}"));
    }
    if !enable {
        reg_delete(RUN_KEY, RUN_VALUE)?;
        return Ok("Autostart disabled.".into());
    }
    let exe = live(c);
    reg_write(RUN_KEY, RUN_VALUE, &run_value(&exe), RegKind::Sz)?;
    ensure::ensure_cli(&c.home, &exe)?;
    Ok(format!("Autostart enabled: {}; the daemon runs.", run_value(&exe)))
}

// ---- uninstall ----

/// A detached `cmd.exe` deletes `path` once process `pid` has ended (up to about 10 minutes). Only a process listing that ran
/// and whose search (find's exit code 1) does not show `pid` counts as ended; a failed listing or search waits for the next
/// round, and the listing's temp file goes on every exit. A path with `%`, `!` or `"` is refused, so the caller names it
/// instead. Returns the helper's `Child`.
/// The folder's parent goes too if empty (`%LOCALAPPDATA%\membaton`), except with a test home, which is the parent there.
pub fn delete_after_exit(pid: u32, path: &Path, home: &Home) -> Result<std::process::Child, String> {
    let p = path.to_string_lossy();
    // the listing's output file (the exit code of tasklist is lost in a pipe)
    let list = std::env::temp_dir().join(format!("membaton-del-{pid}.txt"));
    let list = list.to_string_lossy();
    if p.contains(['%', '!', '"']) || list.contains(['%', '!', '"']) {
        return Err(format!("delete {p} yourself once this MemBaton has ended"));
    }
    // the folder goes too when that leaves it empty (rmdir is never recursive without /s)
    let dir = path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let parent = path.parent().and_then(Path::parent).filter(|_| !home.test).map(|d| format!(" & rmdir \"{}\" 2>nul", d.display())).unwrap_or_default();
    let root = ensure::windows_dir()?;
    // System32 paths: a PATH with Git's tools would otherwise find a Unix `find`
    let sys = |exe: &str| format!("\"{}\"", Path::new(&root).join("System32").join(exe).display());
    // test homes only: a file in the home replaces a program (a .bat that logs calls or fails on demand) or the round count
    let knob = |name: &str| if cfg!(debug_assertions) && home.test { std::fs::read_to_string(home.dir.join(name)).ok().map(|s| s.trim().to_string()) } else { None };
    let prog = |name: &str, exe: &str| knob(name).map_or_else(|| sys(exe), |s| format!("\"{s}\""));
    let (tasklist, find, ping) = (prog("tasklist-stand-in", "tasklist.exe"), prog("find-stand-in", "find.exe"), sys("PING.EXE"));
    let rounds = knob("rounds").and_then(|s| s.parse::<u32>().ok()).unwrap_or(300);
    // only find's exit code 1 (searched, pid absent) after a tasklist that ran counts as ended; 2 or more (find failed) waits
    let script = format!(
        "for /l %n in (1,1,{rounds}) do @(call {tasklist} /nh /fi \"PID eq {pid}\" >\"{list}\" 2>nul && (call {find} \" {pid} \" \"{list}\" >nul & if errorlevel 1 if not errorlevel 2 (del /f /q \"{p}\" \"{list}\" & rmdir \"{dir}\" 2>nul{parent} & exit)) & {ping} -n 3 127.0.0.1 >nul) & del /f /q \"{list}\" 2>nul"
    );
    let start = |flags: u32| {
        Command::new(root.join(r"System32\cmd.exe"))
            .raw_arg(format!("/d /s /c \"{script}\""))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | 0x0000_0200 | flags) // CREATE_NEW_PROCESS_GROUP
            .spawn()
    };
    // out of this terminal's job when it allows that (CREATE_BREAKAWAY_FROM_JOB), so closing it does not end cmd.exe
    match start(0x0100_0000) {
        Ok(c) => {
            if home.test {
                proc::record_left_job(c.id());
            }
            Ok(c)
        }
        Err(_) => start(0).map_err(|e| format!("cannot start cmd.exe to delete {p}: {e}")),
    }
}

/// The install folder's own files: the exe, renamed old exes, downloads, temporary copies and the setup-window markers.
fn named(name: &str) -> bool {
    name.eq_ignore_ascii_case(upgrade::EXE)
        || name.starts_with("setup-window-")
        || (name.starts_with("membaton.") && (name.ends_with(".download") || name.ends_with(".tmp") || (name.contains(".old-") && name.ends_with(".exe"))))
}

/// Deletes a file, retrying for up to 5 seconds while it is in use (a stopped daemon's process may still be ending).
fn remove_soon(path: &Path) -> std::io::Result<()> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match std::fs::remove_file(path) {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && Instant::now() < until => std::thread::sleep(Duration::from_millis(100)),
            r => return r,
        }
    }
}

/// Deletes a folder tree; links (junctions, symbolic links) are removed, never followed.
pub fn remove_tree(p: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    let m = std::fs::symlink_metadata(p)?;
    let (dir, link) = (m.file_attributes() & 0x10 != 0, m.file_attributes() & 0x400 != 0); // DIRECTORY, REPARSE_POINT
    if dir && !link {
        for e in std::fs::read_dir(p)? {
            remove_tree(&e?.path())?;
        }
        std::fs::remove_dir(p)
    } else if dir {
        // a junction or a directory symbolic link: the link only
        std::fs::remove_dir(p)
    } else {
        let mut perm = m.permissions();
        if perm.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(p, perm);
        }
        std::fs::remove_file(p)
    }
}

/// Uninstall's one question: Enter or `y` proceeds; `q` or the end of input cancels; other input asks again.
fn proceed_choice(ui: &mut dyn Ui) -> bool {
    loop {
        let Some(a) = ui.read("Press Enter to uninstall, q to quit: ") else { return false };
        match a.to_ascii_lowercase().as_str() {
            "" | "y" | "yes" => return true,
            "q" => return false,
            _ => ui.say("Please press Enter or q."),
        }
    }
}

/// A registry change of uninstall, after its one consent: printed with a test home.
fn uninstall_change(c: &Ctx, ui: &mut dyn Ui, what: &str, by_hand: &str, act: &dyn Fn() -> Result<(), String>) -> bool {
    if c.home.test {
        ui.say(&format!("Test home: would {what}."));
        return true;
    }
    match act() {
        Ok(()) => {
            ui.say(&format!("Done: {what}."));
            true
        }
        Err(e) => {
            ui.say(&format!("Could not {what}: {e}. To do it yourself: {by_hand}"));
            false
        }
    }
}

const CLOSE_SESSIONS: &str = "Close running Claude Code and Codex sessions first: their hooks could install MemBaton again.";

/// The words that delete the home by hand. A command is printed only for a path that no shell reads as another folder (0046 spec 7),
/// and as `cmd /d /c`, so that one line works in cmd and in both PowerShells.
fn delete_by_hand(home: &str) -> String {
    if home.chars().all(|c| c.is_alphanumeric() || " \\:._-".contains(c)) {
        format!("`cmd /d /c rmdir /s /q \"{home}\"`")
    } else {
        format!("delete the folder {home} by hand")
    }
}

/// `membaton uninstall` (0003 spec section 6, U55, U56): its plan, one question (proceed or cancel), then every
/// effect; `--purge` asks its own question at the end. False when a step failed or it was cancelled (exit 1).
pub fn uninstall(c: &Ctx, ui: &mut dyn Ui) -> bool {
    let Some(lock) = begin(c, ui, "uninstall") else { return false };
    let dir = upgrade::install_dir(&c.home).ok();
    let live = live(c);
    let running_installed = upgrade::same_file(&c.exe, &live);
    let test = if c.home.test { " (test home: printed, not made)" } else { "" };
    // the state, read only
    let found: Vec<HostCtx> = [Host::Claude, Host::Codex].into_iter().filter_map(|host| find_host(host, c.path_var.as_deref()).map(|exe| HostCtx { host, exe, codex_home: &c.codex_home, limit: c.command_timeout })).collect();
    let mut hosts: Vec<(HostCtx, Option<String>)> = Vec::new();
    for h in found {
        // an unreadable list counts as listed: its uninstall is planned, and a failure is [fail]
        let listed = h.json(ui, false, &["plugin", "list", "--json"]).map_or(true, |v| plugin_listed(&v));
        let m = h.marketplace(ui, false);
        if listed {
            hosts.push((h, m));
        } else {
            ui.say(&format!("{}: the MemBaton plugin is not installed. To remove the marketplace: `{} plugin marketplace remove {}`.", h.host.label(), h.host.cmd(), m.as_deref().unwrap_or("<m>")));
        }
    }
    let run_set = c.home.test || reg_read(RUN_KEY, RUN_VALUE).ok().flatten().is_some();
    let mut ok = true;
    let path_now = match (&dir, c.home.test) {
        (Some(d), false) => match reg_read(ENV_KEY, "Path") {
            Ok(v) => v.and_then(|(v, k)| path_without(&v, &d.to_string_lossy(), &expand).map(|n| (n, k))),
            Err(e) => {
                ui.say(&format!("{e}; your Path will not be changed."));
                ok = false;
                None
            }
        },
        _ => None,
    };
    let var = port_var_present(c).unwrap_or(false);
    let daemon_runs = !matches!(daemon::read_lock(&c.home.dir), Ok(LockState::Free));
    // shortcut: a test home never counts the Run value or the Path entry, which it only prints; a real run reads them
    let files = live.is_file() || dir.as_ref().is_some_and(|d| std::fs::read_dir(d).is_ok_and(|r| r.flatten().any(|e| named(&e.file_name().to_string_lossy()))));
    if !c.purge && !files && !daemon_runs && !(run_set && !c.home.test) && path_now.is_none() && !var && !record_path(&c.home).is_file() && hosts.is_empty() {
        ui.say("MemBaton is not installed; nothing to remove.");
        return ok;
    }
    ui.say("Plan:");
    ui.say(&format!("  {CLOSE_SESSIONS}"));
    if live.is_file() {
        ui.say(&format!("  - Rename {} to membaton.old-<ms>.exe{}", live.display(), if daemon_runs { " and stop the daemon" } else { "" }));
    }
    if run_set {
        ui.say(&format!("  - Delete HKCU\\{RUN_KEY} {RUN_VALUE}{test}"));
    }
    if let Some(d) = &dir
        && (path_now.is_some() || c.home.test)
    {
        ui.say(&format!("  - Remove {} from your user Path{test}", d.display()));
    }
    if var {
        ui.say(&format!("  - Delete the user variable {PORT_VAR}{test}"));
    }
    ui.say("  - Delete the setup record and the setup-window markers");
    for (h, m) in &hosts {
        ui.say(&format!("  - Run `{}`", shown(h.host, &h.host.remove(m.as_deref().unwrap_or("<m>")))));
    }
    if let Some(d) = &dir {
        let parent = d.parent().map(|p| p.display().to_string()).unwrap_or_default();
        ui.say(&format!("  - Delete MemBaton's files in {} (membaton.exe, old copies, downloads, markers), then that folder{} if empty", d.display(), if c.home.test { String::new() } else { format!(" and {parent}") }));
    }
    ui.say(&if c.purge {
        format!("  - {}: its own question at the end; on yes it is deleted for good", c.home.dir.display())
    } else {
        format!("  - Keep {} (your memory)", c.home.dir.display())
    });
    if c.yes {
        ui.say("--yes or MEMBATON_YES=1: proceeding with this plan.");
    } else if !ui.console() {
        ui.say("No console to answer: nothing was changed. `membaton uninstall --yes` accepts this plan without a question.");
        return false;
    } else if !proceed_choice(ui) {
        ui.say("membaton uninstall cancelled; nothing was changed.");
        return false;
    }

    let mut renamed = None;
    if live.is_file() {
        let old = live.with_file_name(format!("membaton.old-{}.exe", auth::now_ms()));
        match std::fs::rename(&live, &old) {
            Ok(()) => {
                ui.say(&format!("Renamed {} to {}.", live.display(), old.display()));
                renamed = Some(old);
            }
            Err(e) => {
                ui.say(&format!("Cannot rename {}: {e}", live.display()));
                ok = false;
            }
        }
    }
    let stopped = match daemon::read_lock(&c.home.dir) {
        Ok(LockState::Free) => true,
        Ok(LockState::Running { port, .. }) => {
            // its process is opened first: a free lock alone is not a stopped daemon (0016 spec 4)
            // and one whose end cannot be confirmed is not asked to stop
            let p = upgrade::daemon_process(&c.home);
            !matches!(p, upgrade::Daemon::Unconfirmed)
                && auth::read_token(&c.home.dir).ok().is_some_and(|t| upgrade::shutdown(port, &t))
                && upgrade::wait_stopped(&c.home, &p, Duration::from_secs(10))
        }
        // still starting, or unreadable: not stopped
        _ => false,
    };
    if !stopped || daemon_runs {
        ui.say(if stopped { "Stopped the daemon." } else { "The daemon did not stop; stop it with `membaton daemon stop` or end membaton.exe." });
    }
    ok &= stopped;
    if run_set {
        ok &= uninstall_change(c, ui, &format!("delete HKCU Run {RUN_VALUE}"), &format!("reg delete HKCU\\{RUN_KEY} /v {RUN_VALUE} /f"), &|| reg_delete(RUN_KEY, RUN_VALUE));
    }
    if let Some(d) = &dir {
        match &path_now {
            Some(_) => {
                let by_hand = format!("remove {} from your user Path in Settings, Environment Variables", d.display());
                // read again: a change made while the question waited is kept
                let act = || match reg_read(ENV_KEY, "Path")? {
                    Some((cur, k)) => match path_without(&cur, &d.to_string_lossy(), &expand) {
                        Some(Some(v)) => reg_write(ENV_KEY, "Path", &v, k),
                        Some(None) => reg_delete(ENV_KEY, "Path"),
                        None => Ok(()),
                    },
                    None => Ok(()),
                };
                ok &= uninstall_change(c, ui, "remove MemBaton's folder from your user Path", &by_hand, &|| act().map(|()| broadcast_env()));
            }
            None if c.home.test => ui.say(&format!("Test home: would remove {} from your user Path.", d.display())),
            None => {}
        }
    }
    if var {
        ok &= uninstall_change(c, ui, &format!("delete the user variable {PORT_VAR}"), &format!("reg delete HKCU\\Environment /v {PORT_VAR} /f"), &|| reg_delete(ENV_KEY, PORT_VAR).map(|()| broadcast_env()));
    }
    match std::fs::remove_file(record_path(&c.home)) {
        Ok(()) => ui.say("Deleted the setup record."),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            ui.say(&format!("Cannot delete {}: {e}", record_path(&c.home).display()));
            ok = false;
        }
    }
    for (h, m) in &hosts {
        let label = h.host.label();
        let name = m.as_deref().unwrap_or("<m>");
        if m.is_none() || !h.step(ui, &h.host.remove(name)) {
            ui.say(&format!("[fail] {label} plugin: not uninstalled; a MemBaton plugin left installed opens a MemBaton setup window at its next session start (up to 3 times). To remove it: `{}`.", shown(h.host, &h.host.remove(name))));
            ok = false;
        }
    }
    upgrade::sweep(&c.home);
    let mut held = Vec::new();
    if let Some(d) = &dir {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let path = e.path();
            if !named(&e.file_name().to_string_lossy()) {
                continue;
            }
            if running_installed && renamed.as_deref() == Some(path.as_path()) {
                match delete_after_exit(std::process::id(), &path, &c.home) {
                    Ok(_) => ui.say(&format!("{} is deleted once this command ends, then its folder and {} if empty.", path.display(), d.parent().map(|p| p.display().to_string()).unwrap_or_default())),
                    Err(m) => ui.say(&format!("Please {m}.")),
                }
            } else if let Err(err) = remove_soon(&path) {
                if matches!(err.raw_os_error(), Some(5 | 32)) {
                    held.push(path);
                } else {
                    ui.say(&format!("Cannot delete {}: {err}", path.display()));
                    ok = false;
                }
            }
        }
        // never recursive: only an empty folder goes, then its parent if that is empty too
        if std::fs::remove_dir(d).is_ok() {
            ui.say(&format!("Deleted {}.", d.display()));
            // a test home's install folder has the home itself as its parent
            if let Some(p) = d.parent().filter(|_| !c.home.test)
                && std::fs::remove_dir(p).is_ok()
            {
                ui.say(&format!("Deleted {}.", p.display()));
            }
        } else if !running_installed && d.exists() && std::fs::read_dir(d).is_ok_and(|mut r| r.next().is_some()) && !held.is_empty() {
            held.push(d.clone());
        }
    }
    ui.say("Summary:");
    ui.say(&format!("- {CLOSE_SESSIONS}"));
    for p in &held {
        ui.say(&format!("- In use by a running session's MCP relay: {}; delete it after your Claude Code and Codex sessions end.", p.display()));
    }
    for (h, m) in &hosts {
        ui.say(&format!("- {}: to remove the marketplace: `{} plugin marketplace remove {}`.", h.host.label(), h.host.cmd(), m.as_deref().unwrap_or("<m>")));
    }
    ui.say("- If you added mcp__plugin_membaton_membaton__* to permissions.allow in Claude Code's settings, remove it; MemBaton does not edit them.");
    if let Some(t) = codex_table(&c.codex_home) {
        ui.say(&format!("- {}", table_line(&t)));
    }
    let home = c.home.dir.display();
    let rm = delete_by_hand(&home.to_string());
    if !c.purge {
        ui.say(&format!("- Kept {home} (your memory). To delete it: {rm}"));
        return ok;
    }
    // --purge (U56): its own question, which --yes and MEMBATON_YES do not answer
    if !ui.console() {
        ui.say(&format!("- --purge skipped: no console to answer its question. To delete {home} yourself: {rm}"));
        return ok;
    }
    let q = format!("Delete {home} for good? Its memory database, token, .env keys and logs cannot be restored. [y/N] ");
    if !confirmed(ui.read(&q)) {
        ui.say(&format!("- Kept {home}."));
        return ok;
    }
    if !stopped || !matches!(daemon::read_lock(&c.home.dir), Ok(LockState::Free)) {
        ui.say(&format!("- Kept {home}: the daemon did not stop. Stop it with `membaton daemon stop`, then: {rm}"));
        return false;
    }
    drop(lock);
    if let Ok(target) = std::fs::read_link(&c.home.dir) {
        // a junction or symbolic link: the link only, its target never followed
        let gone = std::fs::remove_dir(&c.home.dir).is_ok();
        ui.say(&format!("- {home} is a link to {}; {} the target was kept, not deleted.", target.display(), if gone { "removed the link only;" } else { "the link stays;" }));
        return gone && ok;
    }
    match remove_tree(&c.home.dir) {
        Ok(()) => {
            ui.say(&format!("- Deleted {home}."));
            ok
        }
        Err(e) => {
            ui.say(&format!("- Could not delete all of {home}: {e}. To finish: {rm}"));
            false
        }
    }
}
