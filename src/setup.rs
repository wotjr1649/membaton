//! `setup`, `update`, `uninstall` and `autostart` (0003 spec sections 4 to 6). Consents are `y`/`N` console
//! questions; without a console the answer is no and the command is printed. With a test home, the Run, `Path` and
//! `MEMBATON_PORT` changes are printed instead of made.

use crate::client::{self, Probe};
use crate::daemon::{self, Home, LockState};
use crate::release::Version;
use crate::upgrade::{self, Limits};
use crate::{auth, ensure, port, settings};
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const MARKETPLACE: &str = "wotjr1649/marketplace";
pub const PLUGIN: &str = "membaton";
/// The first Codex release with `http_headers_helper_env_vars` (U22).
pub const CODEX_MIN: Version = Version(0, 174, 0);
pub const BUSY: &str = "an update is running; try again later";
pub const ELEVATED: &str = "refused: run it from a terminal without administrator rights";
/// The user `Path` entry setup adds (U47).
pub const PATH_ENTRY: &str = r"%LOCALAPPDATA%\membaton\bin";
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE: &str = "MemBaton";
const ENV_KEY: &str = "Environment";
pub const PORT_VAR: &str = "MEMBATON_PORT";
/// Session-start's notice for an exe without the setup record (0003 spec section 3a).
pub const NOT_FINISHED: &str = "MemBaton setup is not finished; run `membaton setup`.";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Where setup's lines go and where its questions are answered.
pub trait Ui {
    fn say(&mut self, line: &str);
    /// `None` without a console.
    fn ask(&mut self, question: &str) -> Option<bool>;
}

/// The terminal: a question is asked only when standard input is a console.
pub struct Console;

impl Ui for Console {
    fn say(&mut self, line: &str) {
        println!("{line}");
    }

    fn ask(&mut self, question: &str) -> Option<bool> {
        use std::io::{BufRead, IsTerminal, Write};
        if !std::io::stdin().is_terminal() {
            return None;
        }
        print!("{question} [y/N] ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).ok()?;
        Some(matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
    }
}

/// What the commands run with.
pub struct Ctx {
    pub home: Home,
    /// The running file.
    pub exe: PathBuf,
    /// `PATH` for finding the hosts.
    pub path_var: Option<OsString>,
    pub elevated: bool,
    pub codex_home: PathBuf,
    pub limits: Limits,
}

// ---- pure parts ----

/// The change of the user variable `MEMBATON_PORT` for the effective port; never an empty value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VarChange {
    Set(String),
    Delete,
    Keep,
}

pub fn port_var_change(port: u16, current: Option<&str>) -> VarChange {
    let want = port.to_string();
    match current {
        _ if port != port::DEFAULT && current == Some(want.as_str()) => VarChange::Keep,
        _ if port != port::DEFAULT => VarChange::Set(want),
        Some(v) if v != want => VarChange::Delete,
        _ => VarChange::Keep,
    }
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

/// The user `Path` with the install folder appended, or `None` when an entry equals it (case-insensitive,
/// expanded). `entry` is the unexpanded form for `REG_EXPAND_SZ` (also when the value is created), `dir` the
/// expanded folder for `REG_SZ`.
pub fn path_with(current: Option<(&str, RegKind)>, entry: &str, dir: &str, expand: &dyn Fn(&str) -> String) -> Option<(String, RegKind)> {
    let (value, kind) = current.unwrap_or(("", RegKind::ExpandSz));
    if value.split(';').any(|e| same_dir(e, dir, expand)) {
        return None;
    }
    let add = if kind == RegKind::ExpandSz { entry } else { dir };
    let base = value.trim_end_matches(';');
    Some((if base.is_empty() { add.to_string() } else { format!("{base};{add}") }, kind))
}

/// The user `Path` without setup's entry (`None` when it holds none); other entries stay as they are.
pub fn path_without(current: &str, dir: &str, expand: &dyn Fn(&str) -> String) -> Option<String> {
    let kept: Vec<&str> = current.split(';').filter(|e| !same_dir(e, dir, expand)).collect();
    (kept.len() != current.split(';').count()).then(|| kept.join(";"))
}

/// The HKCU Run value text.
pub fn run_value(exe: &Path) -> String {
    format!("\"{}\" ensure", exe.display())
}

/// The Codex entry for `~/.codex/config.toml` (network-auth.md; 0003 spec section 4).
pub fn codex_entry(port: u16, helper: &Path) -> String {
    let path = crate::summarizer::codex::toml_basic(&helper.to_string_lossy());
    format!(
        "[mcp_servers.membaton]\nurl = \"http://127.0.0.1:{port}/mcp\"\nhttp_headers_helper = {path}\nhttp_headers_helper_env_vars = [\"HTTP_PROXY\", \"HTTPS_PROXY\", \"ALL_PROXY\", \"NO_PROXY\"]\ndefault_tools_approval_mode = \"approve\""
    )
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

fn run(exe: &Path, args: &[String]) -> Run {
    match Command::new(exe).args(args).stdin(Stdio::null()).creation_flags(CREATE_NO_WINDOW).output() {
        Ok(o) => Run { ok: o.status.success(), out: String::from_utf8_lossy(&o.stdout).into_owned(), err: String::from_utf8_lossy(&o.stderr).trim().to_string() },
        Err(e) => Run { ok: false, out: String::new(), err: e.to_string() },
    }
}

fn shown(host: Host, args: &[String]) -> String {
    format!("{} {}", host.cmd(), args.join(" "))
}

struct HostCtx<'a> {
    host: Host,
    exe: PathBuf,
    codex_home: &'a Path,
}

impl HostCtx<'_> {
    fn json(&self, args: &[&str]) -> Result<Value, String> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let r = run(&self.exe, &args);
        if !r.ok {
            return Err(format!("`{}` failed: {}", shown(self.host, &args), r.err));
        }
        serde_json::from_str(&r.out).map_err(|_| format!("`{}` did not print JSON", shown(self.host, &args)))
    }

    fn marketplace(&self) -> Option<String> {
        let listed = self.json(&["plugin", "marketplace", "list", "--json"]).ok().and_then(|v| find_marketplace(&v));
        listed.or_else(|| match self.host {
            Host::Codex => std::fs::read_to_string(self.codex_home.join("config.toml")).ok().and_then(|t| codex_config_marketplace(&t)),
            Host::Claude => None,
        })
    }

    /// Runs one host command and reports it; false on failure.
    fn step(&self, ui: &mut dyn Ui, args: &[String]) -> bool {
        let r = run(&self.exe, args);
        if r.ok {
            ui.say(&format!("Ran `{}`.", shown(self.host, args)));
        } else {
            ui.say(&format!("`{}` failed: {}", shown(self.host, args), r.err));
        }
        r.ok
    }

    /// The marketplace name, adding `wotjr1649/marketplace` first when the host lists none.
    fn add_marketplace(&self, ui: &mut dyn Ui) -> Result<String, ()> {
        if let Some(m) = self.marketplace() {
            return Ok(m);
        }
        let mut args = vec!["plugin".to_string(), "marketplace".into(), "add".into(), MARKETPLACE.into()];
        if self.host == Host::Codex {
            args.push("--json".into());
        }
        let r = run(&self.exe, &args);
        if !r.ok {
            ui.say(&format!("`{}` failed: {}", shown(self.host, &args), r.err));
            return Err(());
        }
        ui.say(&format!("Ran `{}`.", shown(self.host, &args)));
        let added = serde_json::from_str::<Value>(&r.out).ok().and_then(|v| v.get("name").and_then(Value::as_str).map(String::from));
        added.or_else(|| self.marketplace()).ok_or_else(|| ui.say(&format!("{}: cannot find the name of the marketplace {MARKETPLACE}.", self.host.label())))
    }
}

fn codex_version_ok(exe: &Path) -> Result<(), String> {
    let r = run(exe, &["--version".into()]);
    let v = r.out.split_whitespace().last().and_then(Version::parse);
    match v {
        Some(v) if v >= CODEX_MIN => Ok(()),
        _ => Err(format!(
            "Codex {} lacks http_headers_helper_env_vars, which MemBaton needs; update Codex to {CODEX_MIN} or later, then run `membaton setup` again.",
            v.map(|v| v.to_string()).unwrap_or_else(|| "(version unknown)".into())
        )),
    }
}

fn hosts<'a>(c: &'a Ctx, ui: &mut dyn Ui) -> Vec<HostCtx<'a>> {
    [Host::Claude, Host::Codex]
        .into_iter()
        .filter_map(|host| match find_host(host, c.path_var.as_deref()) {
            Some(exe) => Some(HostCtx { host, exe, codex_home: &c.codex_home }),
            None => {
                ui.say(&format!("{} was not found on PATH; skipped.", host.label()));
                None
            }
        })
        .collect()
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
    let failed = |rc: u32| format!("cannot read HKCU\\{key} {name} (error {rc})");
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
    if rc != 0 { Err(format!("cannot write HKCU\\{key}\\{name}: error {rc}")) } else { Ok(()) }
}

fn reg_delete(key: &str, name: &str) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::RegDeleteKeyValueW;
    use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
    // SAFETY: NUL-terminated strings.
    let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr()) };
    if rc != 0 && rc != 2 { Err(format!("cannot delete HKCU\\{key}\\{name}: error {rc}")) } else { Ok(()) }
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

/// A registry change: printed with a test home; otherwise made after consent (or printed with its command).
fn change(c: &Ctx, ui: &mut dyn Ui, what: &str, question: &str, by_hand: &str, act: &dyn Fn() -> Result<(), String>) -> bool {
    if c.home.test {
        ui.say(&format!("Test home: would {what}."));
        return true;
    }
    if ui.ask(question) != Some(true) {
        ui.say(&format!("Skipped: {what}. To do it yourself: {by_hand}"));
        return true;
    }
    match act() {
        Ok(()) => {
            ui.say(&format!("Done: {what}."));
            true
        }
        Err(e) => {
            ui.say(&format!("Could not {what}: {e}"));
            false
        }
    }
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

/// Holds `upgrade.lock` for setup and uninstall: refused elevated, stopped while an update runs.
fn begin(c: &Ctx, ui: &mut dyn Ui, name: &str) -> Option<std::fs::File> {
    if c.elevated {
        ui.say(&format!("membaton {name}: {ELEVATED}."));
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

/// `membaton setup`; false when a step failed (exit 1).
pub fn setup(c: &Ctx, ui: &mut dyn Ui) -> bool {
    let Some(_lock) = begin(c, ui, "setup") else { return false };
    upgrade::reset_guard(&c.home);
    // step 1 (spec 5): the port and the token first, so the exe's handoff starts its daemon on the stored port
    let Some(port) = port_step(c, ui) else {
        upgrade::sweep(&c.home);
        return false;
    };
    let mut ok = exe_step(c, ui);
    ok &= helper_step(c, ui, port);
    let installed = ok;
    ok &= path_step(c, ui);
    for h in hosts(c, ui) {
        ok &= host_step(c, ui, &h, port);
    }
    ok &= change(
        c,
        ui,
        &format!("set HKCU Run {RUN_VALUE} to {}", run_value(&live(c))),
        "Start the MemBaton daemon when you sign in to Windows?",
        "membaton autostart enable",
        &|| reg_write(RUN_KEY, RUN_VALUE, &run_value(&live(c)), RegKind::Sz),
    );
    upgrade::sweep(&c.home);
    // whatever the consents: only steps 1 and 2 decide (0003 spec section 3a)
    if installed && let Err(e) = write_record(&c.home) {
        ui.say(&format!("Could not record that setup ran: {e}"));
        ok = false;
    }
    ui.say("Next: choose a summarizer. Run `membaton summarizer detect`.");
    ok
}

fn live(c: &Ctx) -> PathBuf {
    upgrade::install_dir(&c.home).map(|d| d.join(upgrade::EXE)).unwrap_or_else(|_| c.exe.clone())
}

fn exe_step(c: &Ctx, ui: &mut dyn Ui) -> bool {
    let live = live(c);
    let current = Version::current();
    if live.is_file() {
        if upgrade::same_file(&c.exe, &live) {
            ui.say(&format!("MemBaton {current} runs from {}.", live.display()));
            return true;
        }
        let installed = upgrade::exe_version(&live).ok().and_then(|t| t.strip_prefix("membaton ").and_then(Version::parse));
        if let Some(v) = installed
            && v >= current
        {
            ui.say(&format!("Kept the installed MemBaton {v} in {} (this file is {current}).", live.display()));
            return true;
        }
    }
    let (outcome, cause) = upgrade::install_copy(&c.home, &c.exe, &c.limits);
    let cause = cause.map(|c| format!(": {c}")).unwrap_or_default();
    if outcome == "updated" {
        ui.say(&format!("Installed MemBaton {current} in {}; its daemon runs.", live.display()));
        true
    } else {
        ui.say(&format!("Could not install MemBaton {current} in {} ({outcome}{cause}).", live.display()));
        false
    }
}

fn port_step(c: &Ctx, ui: &mut dyn Ui) -> Option<u16> {
    let token = match ensure::ensure_token(&c.home.dir) {
        Ok(t) => t,
        Err(e) => {
            ui.say(&format!("Cannot create the token: {e}"));
            return None;
        }
    };
    let s = settings::load_from_env(&c.home.dir).settings;
    let effective = daemon::effective_port(&c.home, &s).ok();
    let holds = |p: u16| matches!(client::probe(p, Some(&token), Instant::now() + Duration::from_secs(1)), Probe::Ok(_));
    let choice = match port::choose_port(s.daemon_port, &port::excluded_ranges(), port::dynamic_range(), &|p| port::test_bind(p).is_ok(), &holds) {
        Ok(ch) => ch,
        Err(e) => {
            ui.say(&e);
            return None;
        }
    };
    for n in &choice.notes {
        ui.say(n);
    }
    let p = choice.port;
    if let Ok(LockState::Running { port: rp, .. }) = daemon::read_lock(&c.home.dir)
        && rp != p
    {
        ui.say(&format!("The daemon runs on port {rp}, not {p}; run `membaton daemon stop` first, then `membaton setup` again."));
        return None;
    }
    if effective != Some(p) {
        if let Err(e) = settings::set(&c.home.dir, "daemon.port", &p.to_string()) {
            ui.say(&format!("Cannot store daemon.port: {e}"));
            return None;
        }
        ui.say(&format!("Stored daemon.port {p}."));
    }
    ui.say(&format!("Port {p}."));
    let current = if c.home.test {
        None
    } else {
        match reg_read(ENV_KEY, PORT_VAR) {
            Ok(v) => v.map(|(v, _)| v),
            Err(e) => {
                ui.say(&format!("{e}; {PORT_VAR} was not changed."));
                return None;
            }
        }
    };
    let ok = match port_var_change(p, current.as_deref()) {
        VarChange::Keep => true,
        VarChange::Set(v) => change(c, ui, &format!("set the user variable {PORT_VAR} to {v}"), &format!("Set the user variable {PORT_VAR} to {v} so the hosts use port {v}?"), &format!("setx {PORT_VAR} {v}"), &|| {
            reg_write(ENV_KEY, PORT_VAR, &v, RegKind::Sz).map(|()| broadcast_env())
        }),
        VarChange::Delete => change(c, ui, &format!("delete the user variable {PORT_VAR}"), &format!("Delete the user variable {PORT_VAR}, which names another port?"), &format!("reg delete HKCU\\Environment /v {PORT_VAR} /f"), &|| {
            reg_delete(ENV_KEY, PORT_VAR).map(|()| broadcast_env())
        }),
    };
    if !ok {
        return None;
    }
    if !c.home.test && port_var_change(p, current.as_deref()) != VarChange::Keep {
        ui.say("Hosts started before this need a new terminal to see the change.");
    }
    Some(p)
}

/// Gives a folder the token file's user-only ACL (protected, one entry for the current user, inherited by its files).
fn user_only_dir(dir: &Path) -> Result<(), String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW};
    let sid = port::user_sid().map_err(|e| format!("cannot read the user SID: {e}"))?;
    let sddl = wide(&format!("D:P(A;OICI;FA;;;{sid})"));
    // SAFETY: the descriptor is freed after the call.
    unsafe {
        let mut sd = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let ok = SetFileSecurityW(wide(&dir.to_string_lossy()).as_ptr(), DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, sd);
        let err = std::io::Error::last_os_error();
        LocalFree(sd.cast());
        if ok == 0 { Err(format!("cannot set the ACL of {}: {err}", dir.display())) } else { Ok(()) }
    }
}

/// `~/.membaton/bin/mcp-headers-codex-<port>.exe` from the installed exe, by a temporary file and rename; the other
/// copies are deleted.
pub fn helper_step(c: &Ctx, ui: &mut dyn Ui, port: u16) -> bool {
    let bin = upgrade::helper_dir(&c.home);
    let src = Some(live(c)).filter(|p| p.is_file()).unwrap_or_else(|| c.exe.clone());
    let copy = bin.join(format!("mcp-headers-codex-{port}.exe"));
    let tmp = bin.join(format!("mcp-headers-codex-{port}.{}.tmp", auth::now_ms()));
    let made = std::fs::create_dir_all(&bin)
        .map_err(|e| format!("cannot create {}: {e}", bin.display()))
        .and_then(|()| user_only_dir(&bin))
        .and_then(|()| std::fs::copy(&src, &tmp).map(drop).map_err(|e| format!("cannot copy {} to {}: {e}", src.display(), tmp.display())))
        .and_then(|()| {
            std::fs::rename(&tmp, &copy).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("cannot replace {} ({e}); it may be in use by a Codex session, so the old copy is kept. Close Codex and run `membaton setup` again", copy.display())
            })
        });
    if let Err(e) = made {
        ui.say(&format!("Codex helper: {e}."));
        return false;
    }
    for old in upgrade::helper_copies(&bin).into_iter().filter(|p| *p != copy) {
        match std::fs::remove_file(&old) {
            Ok(()) => ui.say(&format!("Deleted the old Codex helper {}.", old.display())),
            Err(e) => ui.say(&format!("Could not delete the old Codex helper {}: {e}", old.display())),
        }
    }
    ui.say(&format!("Codex helper: {}.", copy.display()));
    true
}

fn path_step(c: &Ctx, ui: &mut dyn Ui) -> bool {
    let Ok(dir) = upgrade::install_dir(&c.home) else { return false };
    let dir = dir.to_string_lossy().into_owned();
    let entry = if c.home.test { dir.as_str() } else { PATH_ENTRY };
    let current = if c.home.test {
        None
    } else {
        match reg_read(ENV_KEY, "Path") {
            Ok(v) => v,
            Err(e) => {
                ui.say(&format!("{e}; your Path was not changed."));
                return false;
            }
        }
    };
    let Some((value, kind)) = path_with(current.as_ref().map(|(v, k)| (v.as_str(), *k)), entry, &dir, &expand) else {
        ui.say("The install folder is already on your Path.");
        return true;
    };
    change(c, ui, &format!("add {entry} to your user Path"), "Add MemBaton's folder to your user Path, so `membaton` runs in new terminals?", &format!("add {dir} to your user Path in Settings, Environment Variables"), &|| {
        reg_write(ENV_KEY, "Path", &value, kind).map(|()| broadcast_env())
    })
}

fn host_step(c: &Ctx, ui: &mut dyn Ui, h: &HostCtx, port: u16) -> bool {
    let label = h.host.label();
    if h.host == Host::Codex
        && let Err(e) = codex_version_ok(&h.exe)
    {
        ui.say(&e);
        return true;
    }
    let mut ok = true;
    match h.json(&["plugin", "list", "--json"]) {
        Err(e) => {
            ui.say(&e);
            ok = false;
        }
        Ok(v) if plugin_listed(&v) => ui.say(&format!("{label}: the MemBaton plugin is installed.")),
        Ok(_) => match ui.ask(&format!("Install the MemBaton plugin for {label}?")) {
            Some(true) => {
                ok = match h.add_marketplace(ui) {
                    Ok(m) => h.step(ui, &h.host.install(&m)),
                    Err(()) => false,
                };
            }
            _ => ui.say(&format!(
                "{label}: not installed. To install it: `{} plugin marketplace add {MARKETPLACE}`, then `{}` with <m> the name `{} plugin marketplace list` shows for it.",
                h.host.cmd(),
                shown(h.host, &h.host.install("<m>")),
                h.host.cmd()
            )),
        },
    }
    match h.host {
        Host::Claude => ui.say("Claude Code: to use MemBaton's tools without a prompt, add \"mcp__plugin_membaton_membaton__*\" to permissions.allow in your Claude Code settings."),
        Host::Codex => {
            let helper = upgrade::helper_dir(&c.home).join(format!("mcp-headers-codex-{port}.exe"));
            ui.say(&format!("Codex: add this to ~/.codex/config.toml:\n{}", codex_entry(port, &helper)));
            ui.say("Start Codex, open /hooks and approve the MemBaton hooks; Codex asks again after each MemBaton update.");
        }
    }
    ok
}

// ---- update ----

/// `membaton update`: the hosts' plugin update commands after consent; the exe follows at the next session start.
pub fn update(c: &Ctx, ui: &mut dyn Ui) -> bool {
    let mut ok = true;
    for h in hosts(c, ui) {
        let label = h.host.label();
        let m = h.marketplace();
        let cmds = h.host.update(m.as_deref().unwrap_or("<m>"));
        let Some(m) = m else {
            ui.say(&format!("{label}: the marketplace {MARKETPLACE} is not added; run `membaton setup`."));
            ok = false;
            continue;
        };
        if ui.ask(&format!("Update the MemBaton plugin for {label} from {m}?")) == Some(true) {
            for a in &cmds {
                if !h.step(ui, a) {
                    ok = false;
                    break;
                }
            }
        } else {
            ui.say(&format!("{label}: skipped. To update it: {}", cmds.iter().map(|a| format!("`{}`", shown(h.host, a))).collect::<Vec<_>>().join(", then ")));
        }
    }
    upgrade::reset_guard(&c.home);
    ui.say("Claude Code applies a plugin update at its next start. MemBaton itself updates at the next session start.");
    ok
}

// ---- autostart ----

pub fn autostart(c: &Ctx, enable: bool) -> Result<String, String> {
    if c.home.test {
        return Err("autostart is refused with a test home".into());
    }
    if c.elevated {
        return Err(format!("autostart {ELEVATED}"));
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

/// A detached `cmd.exe` deletes `path` once process `pid` has ended (up to about 10 minutes). A path with `%`, `!`
/// or `"` is refused, so the caller names it instead.
pub fn delete_after_exit(pid: u32, path: &Path) -> Result<(), String> {
    let p = path.to_string_lossy();
    if p.contains(['%', '!', '"']) {
        return Err(format!("delete {p} yourself once this MemBaton has ended"));
    }
    // the folder goes too when that leaves it empty (rmdir is never recursive without /s)
    let dir = path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let root = ensure::windows_dir()?;
    // System32 paths: a PATH with Git's tools would otherwise find a Unix `find`
    let sys = |exe: &str| format!("\"{}\"", Path::new(&root).join("System32").join(exe).display());
    let (tasklist, find, ping) = (sys("tasklist.exe"), sys("find.exe"), sys("PING.EXE"));
    let script = format!(
        "for /l %n in (1,1,300) do @({tasklist} /nh /fi \"PID eq {pid}\" 2>nul | {find} \" {pid} \" >nul && {ping} -n 3 127.0.0.1 >nul || (del /f /q \"{p}\" & rmdir \"{dir}\" 2>nul & exit))"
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
    start(0x0100_0000).or_else(|_| start(0)).map(drop).map_err(|e| format!("cannot start cmd.exe to delete {p}: {e}"))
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

/// `membaton uninstall`; false when a step failed (exit 1).
pub fn uninstall(c: &Ctx, ui: &mut dyn Ui) -> bool {
    let Some(_lock) = begin(c, ui, "uninstall") else { return false };
    let mut ok = true;
    let dir = upgrade::install_dir(&c.home).ok();
    let live = live(c);
    let running_installed = upgrade::same_file(&c.exe, &live);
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
    if let Ok(LockState::Running { port, .. }) = daemon::read_lock(&c.home.dir) {
        let stopped = auth::read_token(&c.home.dir).ok().is_some_and(|t| upgrade::shutdown(port, &t)) && upgrade::wait_free(&c.home, Duration::from_secs(10));
        ui.say(if stopped { "Stopped the daemon." } else { "The daemon did not stop; stop it with `membaton daemon stop` or end membaton.exe." });
        ok &= stopped;
    }
    ok &= change(c, ui, &format!("delete HKCU Run {RUN_VALUE}"), "Delete MemBaton's autostart entry?", &format!("reg delete HKCU\\{RUN_KEY} /v {RUN_VALUE} /f"), &|| reg_delete(RUN_KEY, RUN_VALUE));
    if let Some(d) = &dir {
        let d = d.to_string_lossy().into_owned();
        let current = if c.home.test {
            None
        } else {
            reg_read(ENV_KEY, "Path").unwrap_or_else(|e| {
                ui.say(&format!("{e}; your Path was not changed."));
                ok = false;
                None
            })
        };
        match current.as_ref().map(|(v, k)| (path_without(v, &d, &expand), *k)) {
            Some((Some(v), k)) => ok &= change(c, ui, "remove MemBaton's folder from your user Path", "Remove MemBaton's folder from your user Path?", &format!("remove {d} from your user Path in Settings, Environment Variables"), &|| {
                reg_write(ENV_KEY, "Path", &v, k).map(|()| broadcast_env())
            }),
            _ if c.home.test => ui.say(&format!("Test home: would remove {d} from your user Path.")),
            _ => {}
        }
    }
    if c.home.test || reg_read(ENV_KEY, PORT_VAR).is_ok_and(|v| v.is_some()) {
        ok &= change(c, ui, &format!("delete the user variable {PORT_VAR}"), &format!("Delete the user variable {PORT_VAR}?"), &format!("reg delete HKCU\\Environment /v {PORT_VAR} /f"), &|| {
            reg_delete(ENV_KEY, PORT_VAR).map(|()| broadcast_env())
        });
    }
    match std::fs::remove_file(record_path(&c.home)) {
        Ok(()) => ui.say("Deleted the setup record."),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            ui.say(&format!("Cannot delete {}: {e}", record_path(&c.home).display()));
            ok = false;
        }
    }
    for h in hosts(c, ui) {
        let label = h.host.label();
        let m = h.marketplace();
        let name = m.as_deref().unwrap_or("<m>");
        if m.is_some() && ui.ask(&format!("Uninstall the MemBaton plugin from {label}?")) == Some(true) {
            ok &= h.step(ui, &h.host.remove(name));
        } else {
            ui.say(&format!("{label}: to remove the plugin: `{}`.", shown(h.host, &h.host.remove(name))));
        }
        ui.say(&format!("{label}: a MemBaton plugin left installed installs MemBaton again at its next session start. To remove the marketplace: `{} plugin marketplace remove {name}`.", h.host.cmd()));
    }
    ui.say("Codex: remove the [mcp_servers.membaton] table from ~/.codex/config.toml.");
    let bin = upgrade::helper_dir(&c.home);
    for f in upgrade::helper_copies(&bin) {
        if let Err(e) = std::fs::remove_file(&f) {
            ui.say(&format!("Cannot delete {}: {e}", f.display()));
            ok = false;
        }
    }
    if let Some(d) = &dir {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let path = e.path();
            if !named(&e.file_name().to_string_lossy()) {
                continue;
            }
            if running_installed && renamed.as_deref() == Some(path.as_path()) {
                match delete_after_exit(std::process::id(), &path) {
                    Ok(()) => ui.say(&format!("{} is deleted once this command ends.", path.display())),
                    Err(m) => ui.say(&format!("Please {m}.")),
                }
            } else if let Err(err) = remove_soon(&path) {
                ui.say(&format!("Cannot delete {}: {err}", path.display()));
                ok = false;
            }
        }
        // never recursive: only an empty folder goes
        if std::fs::remove_dir(d).is_ok() {
            ui.say(&format!("Deleted {}.", d.display()));
        }
    }
    ui.say(&format!("Kept {} (your memory). To delete it: `rmdir /s /q \"{}\"`", c.home.dir.display(), c.home.dir.display()));
    ok
}
