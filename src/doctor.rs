//! `membaton doctor` (0003 spec section 9): read only, no daemon needed (the database is opened read-only for
//! `integrity_check`); key names, never values. Each line is `[ok]`, `[warn]` or `[error]`; any error exits 1.

use crate::client::{self, Probe};
use crate::daemon::{self, LockState};
use crate::release::{self, Release, Version};
use crate::scope::Host;
use crate::setup::{self, Ctx};
use crate::summarizer::{backend, codex, detect};
use crate::{auth, port, proxy, settings, upgrade};
use rusqlite::OpenFlags;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Report {
    pub lines: Vec<String>,
    pub errors: usize,
}

impl Report {
    fn ok(&mut self, item: &str, text: impl AsRef<str>) {
        self.lines.push(format!("[ok] {item}: {}", text.as_ref()));
    }
    fn warn(&mut self, item: &str, text: impl AsRef<str>) {
        self.lines.push(format!("[warn] {item}: {}", text.as_ref()));
    }
    fn error(&mut self, item: &str, text: impl AsRef<str>) {
        self.errors += 1;
        self.lines.push(format!("[error] {item}: {}", text.as_ref()));
    }
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
}

/// Runs every check. `env` reads doctor's own environment (`MEMBATON_PORT`, `LOCALAPPDATA`, the proxy variables,
/// `CLAUDE_CONFIG_DIR`).
pub fn doctor(c: &Ctx, env: &dyn Fn(&str) -> Option<String>) -> Report {
    let mut r = Report::default();
    let loaded = settings::load_from_env(&c.home.dir);
    let s = &loaded.settings;
    let effective = daemon::effective_port(&c.home, s);
    install(c, env, &mut r);
    update_state(c, &mut r);
    let token = token(c, &mut r);
    let running = daemon_state(c, token.as_deref(), &mut r);
    match effective {
        Ok(p) => {
            match running {
                Ok(running) => port_item(p, running, &mut r),
                Err(()) => r.ok("port", format!("{p}, not tested while the daemon starts")),
            }
            port_var(c, p, env, &mut r);
            hosts(c, p, env, &mut r);
        }
        Err(e) => r.error("port", e),
    }
    proxy_items(c, env, &mut r);
    for e in &loaded.errors {
        r.error("settings", format!("{e}; prune stops until it is fixed"));
    }
    for w in &loaded.warnings {
        r.warn("settings", w);
    }
    match crate::git::choose_git(crate::git::registry_install_path().as_deref(), s.git_path.as_deref()) {
        Some(g) => r.ok("git", g.display().to_string()),
        None => r.warn("git", "not found (neither Git for Windows' registry entry nor git.path): Git scopes are unavailable"),
    }
    database(c, s, &mut r);
    summarizer(c, s, &mut r);
    log_items(c, &mut r);
    // where Path may lack the install folder, commands name the installed exe by its full path (spec 5)
    for l in &mut r.lines {
        *l = setup::full_commands(l, &c.home);
    }
    r
}

// ---- install ----

fn norm(p: &str) -> String {
    p.trim().trim_end_matches(['\\', '/']).to_lowercase()
}

fn install(c: &Ctx, env: &dyn Fn(&str) -> Option<String>, r: &mut Report) {
    let dir = match upgrade::install_dir(&c.home) {
        Ok(d) => d,
        Err(e) => return r.error("exe", e),
    };
    let live = dir.join(upgrade::EXE);
    let olds: Vec<PathBuf> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| {
        let n = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        n.starts_with("membaton.old-") && n.ends_with(".exe")
    }).collect();
    if !live.is_file() {
        match olds.last() {
            Some(o) => r.error("exe", format!("{} is missing but {} is there: an update was cut off; rename it back to membaton.exe, or run `membaton setup`", live.display(), o.display())),
            None => r.warn("exe", format!("{} is not installed; run `membaton setup`", live.display())),
        }
    } else {
        match upgrade::exe_version(&live) {
            Ok(v) if v == format!("membaton {}", daemon::VERSION) => r.ok("exe", format!("{v} at {}", live.display())),
            Ok(v) => r.warn("exe", format!("{} reports {v:?}; this command is membaton {}", live.display(), daemon::VERSION)),
            Err(e) => r.error("exe", format!("{} does not run: {e}", live.display())),
        }
        if setup::record_path(&c.home).is_file() {
            r.ok("setup", "the setup record exists");
        } else {
            r.warn("setup", "the exe is installed but setup is not finished; run `membaton setup`");
        }
    }
    let leftovers: Vec<String> = [Some(dir.clone()), Some(upgrade::helper_dir(&c.home))]
        .into_iter()
        .flatten()
        .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| (n.contains(".old-") && n.ends_with(".exe")) || n.ends_with(".download") || (n.starts_with("mcp-headers-codex-") && n.ends_with(".tmp")))
        .collect();
    if leftovers.is_empty() {
        r.ok("leftovers", "none");
    } else {
        r.warn("leftovers", format!("{} (the next update or `membaton setup` removes them)", leftovers.join(", ")));
    }
    use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;
    match (env("LOCALAPPDATA"), daemon::known_folder(&FOLDERID_LocalAppData, "LocalAppData")) {
        (Some(v), Ok(k)) if norm(&v) == norm(&k.to_string_lossy()) => r.ok("LOCALAPPDATA", "equals the Known Folder"),
        (v, Ok(k)) => r.error("LOCALAPPDATA", format!("{:?} differs from the Known Folder {}: hooks run the exe under LOCALAPPDATA", v.unwrap_or_default(), k.display())),
        (_, Err(e)) => r.error("LOCALAPPDATA", e),
    }
    if c.home.test {
        r.ok("Path", "not checked with a test home");
        r.ok("autostart", "not checked with a test home");
        return;
    }
    let read = |k: &str, n: &str| setup::reg_read(k, n).ok().flatten().map(|(v, _)| v);
    path_item(read("Environment", "Path").as_deref(), &dir, r);
    autostart_item(read(setup::RUN_KEY, setup::RUN_VALUE).as_deref(), &live, r);
}

/// The user `Path` value (as read, entries expanded here) against the install folder.
pub fn path_item(value: Option<&str>, dir: &Path, r: &mut Report) {
    let d = dir.to_string_lossy();
    if value.is_some_and(|v| v.split(';').any(|e| norm(&setup::expand(e)) == norm(&d))) {
        r.ok("Path", format!("{d} is on your user Path"));
    } else {
        r.warn("Path", format!("{d} is not on your user Path; `membaton setup` adds it"));
    }
}

/// The HKCU Run `MemBaton` value against the installed exe.
pub fn autostart_item(value: Option<&str>, live: &Path, r: &mut Report) {
    let want = setup::run_value(live);
    match value {
        None => r.ok("autostart", "off; a daemon start of over about 4 seconds leaves a session's first turn without tools (`membaton autostart enable`)"),
        Some(v) if v == want => r.ok("autostart", format!("on: {v}")),
        Some(v) => r.warn("autostart", format!("HKCU Run MemBaton is {v:?}, not {want:?}; run `membaton autostart enable`")),
    }
}

fn update_state(c: &Ctx, r: &mut Report) {
    let g = upgrade::read_guard(&c.home);
    match (&g.target, g.outcome.as_deref()) {
        (Some(t), Some("updated")) => r.ok("update", format!("{t} updated")),
        (Some(t), Some(o)) => {
            let backup = g.backup.as_deref().map(|b| format!("; database backup {b}")).unwrap_or_default();
            r.warn("update", format!("{t} {o}: {}{backup}", g.cause.as_deref().unwrap_or("no cause recorded")));
        }
        (Some(t), None) => r.warn("update", format!("{t}: tried {} time(s), no outcome recorded", g.attempts.len())),
        _ => r.ok("update", "none tried"),
    }
    if upgrade::lock_held(&c.home) {
        r.warn("update", "upgrade.lock is held: an update, setup or uninstall runs");
    }
    let now = auth::now_ms();
    let recent = upgrade::read_starts(&c.home.dir.join("state").join("starts")).into_iter().filter(|&t| t <= now && now - t < 600_000).count();
    if recent >= 5 {
        r.error("daemon starts", format!("{}; no start until the oldest is 10 minutes old. Check hook.log for why the daemon ends", upgrade::STORM_CAUSE));
    } else {
        r.ok("daemon starts", format!("{recent} in the last 10 minutes"));
    }
}

// ---- token and ACLs ----

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Whether the file's DACL allows only the current user (a missing DACL allows everyone).
pub fn user_only(path: &Path) -> Result<bool, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce};
    let me = port::user_sid().map_err(|e| format!("cannot read the user SID: {e}"))?;
    // SAFETY: the descriptor owns the DACL and is freed once; each ACE pointer comes from GetAce within its count.
    unsafe {
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = std::ptr::null_mut();
        let rc = GetNamedSecurityInfoW(wide(&path.to_string_lossy()).as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), &mut dacl, std::ptr::null_mut(), &mut sd);
        if rc != 0 {
            return Err(format!("cannot read the ACL of {}: error {rc}", path.display()));
        }
        let mut only = !dacl.is_null();
        if only {
            for i in 0..u32::from((*dacl).AceCount) {
                let mut ace = std::ptr::null_mut();
                if GetAce(dacl, i, &mut ace) == 0 {
                    continue;
                }
                if (*(ace as *const ACE_HEADER)).AceType != 0 {
                    continue; // only access-allowed entries grant anything
                }
                let sid = std::ptr::addr_of!((*(ace as *const ACCESS_ALLOWED_ACE)).SidStart) as *mut std::ffi::c_void;
                let mut s = std::ptr::null_mut();
                if ConvertSidToStringSidW(sid, &mut s) == 0 {
                    only = false;
                    continue;
                }
                let n = (0..).take_while(|&k| *s.add(k) != 0).count();
                if String::from_utf16_lossy(std::slice::from_raw_parts(s, n)) != me {
                    only = false;
                }
                LocalFree(s.cast());
            }
        }
        LocalFree(sd);
        Ok(only)
    }
}

/// `strict`: another account's access is an error (files MemBaton protects itself), else a warning (`.env`, made by the user).
fn acl_item(item: &str, path: &Path, strict: bool, r: &mut Report) {
    match user_only(path) {
        Ok(true) => r.ok(item, format!("{} is readable by you only", path.display())),
        Ok(false) if strict => r.error(item, format!("{} can be read by other accounts; it should allow only you", path.display())),
        Ok(false) => r.warn(item, format!("{} can be read by other accounts (often SYSTEM and Administrators, inherited from the folder); allow only yourself", path.display())),
        Err(e) => r.error(item, e),
    }
}

fn token(c: &Ctx, r: &mut Report) -> Option<String> {
    let path = auth::token_path(&c.home.dir);
    if !path.exists() {
        r.warn("token", "missing; the first daemon start creates it");
        return None;
    }
    let t = auth::read_token(&c.home.dir);
    match &t {
        Ok(_) => acl_item("token", &path, true, r),
        Err(e) => r.error("token", format!("invalid ({e}): hosts get 401; stop the daemon and delete the token file, then run `membaton ensure`")),
    }
    let bin = upgrade::helper_dir(&c.home);
    if bin.is_dir() {
        acl_item("bin", &bin, true, r);
    }
    t.ok()
}

// ---- the daemon and the port ----

/// The running daemon's port, when one holds `daemon.lock` with a port; `Err(())` while one starts.
fn daemon_state(c: &Ctx, token: Option<&str>, r: &mut Report) -> Result<Option<u16>, ()> {
    match daemon::read_lock(&c.home.dir) {
        Ok(LockState::Free) => {
            r.ok("daemon", "not running (hooks and `membaton ensure` start it)");
            Ok(None)
        }
        Ok(LockState::Starting) => {
            r.warn("daemon", "starting or migrating its database (daemon.lock is held without a port)");
            Err(())
        }
        Ok(LockState::Running { pid, port }) => {
            match client::probe(port, token, Instant::now() + Duration::from_secs(3)) {
                Probe::Ok(h) if h.version == daemon::VERSION && h.api == daemon::API => r.ok("daemon", format!("pid {pid} on port {port}, version {} api {}", h.version, h.api)),
                Probe::Ok(h) => r.warn("daemon", format!("pid {pid} runs version {} api {}; this command is {} api {} (the next session start replaces an older one)", h.version, h.api, daemon::VERSION, daemon::API)),
                Probe::WrongProof(e) => r.error("daemon", format!("port {port} answers without the right proof ({e}): another program holds it, or the token changed")),
                Probe::NoAnswer(e) => r.error("daemon", format!("pid {pid} holds daemon.lock but does not answer on port {port} ({e}); end it with `taskkill /PID {pid}`, then run `membaton ensure`")),
            }
            Ok(Some(port))
        }
        Err(e) => {
            r.error("daemon", format!("cannot read daemon.lock: {e}"));
            Ok(None)
        }
    }
}

fn port_item(p: u16, running: Option<u16>, r: &mut Report) {
    if let Some(rp) = running
        && rp != p
    {
        r.error("port", format!("the daemon runs on {rp} but the effective port is {p}; run `membaton daemon stop`, then `membaton ensure`"));
    }
    if let Some((a, b)) = port::excluded_ranges().into_iter().find(|(a, b)| (*a..=*b).contains(&p)) {
        return r.error("port", format!("{p} is reserved by Windows ({a}-{b}); run `membaton setup` to choose another port"));
    }
    let (start, count) = port::dynamic_range();
    if (u32::from(start)..u32::from(start) + count).contains(&u32::from(p)) {
        r.warn("port", format!("{p} is in the dynamic port range ({start}-{}); another program may take it", u32::from(start) + count - 1));
    }
    if running.is_some() {
        return r.ok("port", format!("{p}"));
    }
    match port::test_bind(p) {
        Ok(()) => r.ok("port", format!("{p} is free")),
        Err(e) if e.raw_os_error() == Some(10048) => r.error("port", format!("{p} is in use by another program; run `membaton setup` to choose another port")),
        Err(e) if e.raw_os_error() == Some(10013) => r.error("port", format!("{p} is held or denied by another program (error 10013); run `membaton setup` to choose another port")),
        Err(e) => r.error("port", format!("{p} cannot be used ({e}); run `membaton setup` to choose another port")),
    }
}

pub fn port_var_check(item: &str, p: u16, v: Option<&str>, r: &mut Report) {
    match v {
        Some("") => r.error(item, "is empty: Claude's MCP URL then has no port; delete it or set it to the port"),
        Some(v) if v == p.to_string() => r.ok(item, v),
        Some(v) => r.error(item, format!("is {v:?} but daemon.port is {p}; run `membaton setup`")),
        None if p == port::DEFAULT => r.ok(item, "not set (43851)"),
        None => r.error(item, format!("not set, but daemon.port is {p}: Claude uses 43851; run `membaton setup`")),
    }
}

fn port_var(c: &Ctx, p: u16, env: &dyn Fn(&str) -> Option<String>, r: &mut Report) {
    port_var_check("MEMBATON_PORT (this terminal)", p, env(setup::PORT_VAR).as_deref(), r);
    if !c.home.test {
        port_var_check("MEMBATON_PORT (user variable)", p, setup::reg_read("Environment", setup::PORT_VAR).ok().flatten().map(|(v, _)| v).as_deref(), r);
    }
}

fn proxy_items(c: &Ctx, env: &dyn Fn(&str) -> Option<String>, r: &mut Report) {
    let vars: Vec<(String, String)> = upgrade::PROXY_VARS.iter().filter_map(|k| env(k).map(|v| (k.to_string(), v))).collect();
    for (host, name) in [(Host::Claude, "Claude Code"), (Host::Codex, "Codex")] {
        if proxy::uncovered_in(host, vars.clone()) {
            r.warn("proxy", format!("this terminal's proxy variables are not covered for {name}: add 127.0.0.1 to NO_PROXY, or MemBaton's tools are off in sessions started from it"));
        }
    }
    let respect = std::fs::read_to_string(c.codex_home.join("config.toml")).is_ok_and(|t| respects_system_proxy(&t));
    system_proxy_items(&system_proxy(), respect, r);
}

/// What Windows' proxy settings hold, as read (spec section 9).
#[derive(Debug, Default, Clone)]
pub struct SystemProxy {
    /// The current user's proxy server and its bypass list.
    pub server: Option<String>,
    pub bypass: Option<String>,
    pub script: bool,
    pub detect: bool,
    /// WinHTTP's default proxy (`netsh winhttp set proxy`).
    pub winhttp: bool,
}

/// The system-proxy lines: a warning only for what a host may use for MemBaton's requests. Only a bypass entry
/// equal to `127.0.0.1` counts (an HTTP-client matcher bug applied no wildcard or `<local>` to an IP address).
pub fn system_proxy_items(p: &SystemProxy, respect: bool, r: &mut Report) {
    let item = "system proxy";
    if p.server.is_some() {
        let bypassed = p.bypass.as_deref().is_some_and(|b| b.split(|c: char| c == ';' || c.is_whitespace()).any(|e| e.trim() == "127.0.0.1"));
        if bypassed {
            r.ok(item, "a proxy server is set; its bypass list names 127.0.0.1");
        } else {
            r.warn(item, "a proxy server is set and its bypass list does not name 127.0.0.1 (<local> and patterns do not count): Codex may send MemBaton's credential and tool results through it when no proxy variable is set; add 127.0.0.1 to the bypass list");
        }
    }
    for (set, what) in [(p.script, "a configuration script"), (p.detect, "automatic proxy detection")] {
        if set && respect {
            r.warn(item, format!("{what} is set and Codex's features.respect_system_proxy is true: Codex then chooses a proxy for MemBaton's requests from it, and NO_PROXY does not help"));
        } else if set {
            r.ok(item, format!("{what} is set; no host uses it for MemBaton's requests while Codex's features.respect_system_proxy is off"));
        }
    }
    if p.winhttp {
        r.ok(item, "a WinHTTP default proxy is set; no host uses it for MemBaton's requests");
    }
    if p.server.is_none() && !p.script && !p.detect && !p.winhttp {
        r.ok(item, "none");
    }
}

/// The current user's proxy settings and WinHTTP's default proxy, read with WinHTTP's documented calls.
fn system_proxy() -> SystemProxy {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::Networking::WinHttp::{WINHTTP_ACCESS_TYPE_NAMED_PROXY, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_PROXY_INFO, WinHttpGetDefaultProxyConfiguration, WinHttpGetIEProxyConfigForCurrentUser};
    let text = |p: windows_sys::core::PWSTR| {
        // SAFETY: a non-null string WinHTTP returned, NUL-terminated
        (!p.is_null()).then(|| unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(p, (0..).take_while(|&k| *p.add(k) != 0).count())) })
    };
    let mut out = SystemProxy::default();
    // SAFETY: each call fills the struct passed; every string it returns is freed once with GlobalFree.
    unsafe {
        let mut ie = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
        if WinHttpGetIEProxyConfigForCurrentUser(&mut ie) != 0 {
            out.server = text(ie.lpszProxy).filter(|s| !s.is_empty());
            out.bypass = text(ie.lpszProxyBypass);
            out.script = !ie.lpszAutoConfigUrl.is_null();
            out.detect = ie.fAutoDetect != 0;
            for p in [ie.lpszAutoConfigUrl, ie.lpszProxy, ie.lpszProxyBypass].into_iter().filter(|p| !p.is_null()) {
                GlobalFree(p.cast());
            }
        }
        let mut info = WINHTTP_PROXY_INFO::default();
        if WinHttpGetDefaultProxyConfiguration(&mut info) != 0 {
            out.winhttp = info.dwAccessType == WINHTTP_ACCESS_TYPE_NAMED_PROXY;
            for p in [info.lpszProxy, info.lpszProxyBypass].into_iter().filter(|p| !p.is_null()) {
                GlobalFree(p.cast());
            }
        }
    }
    out
}

/// `features.respect_system_proxy = true` in Codex's `config.toml` (a `[features]` table or the dotted key).
pub fn respects_system_proxy(text: &str) -> bool {
    let mut section = String::new();
    for line in text.lines().map(|l| strip_comment(l).trim()) {
        if line.starts_with('[') {
            section = line.trim_matches(['[', ']']).trim().to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        if (section == "features" && k.trim() == "respect_system_proxy") || (section.is_empty() && k.trim() == "features.respect_system_proxy") {
            return v.trim() == "true";
        }
    }
    false
}

// ---- the hosts ----

/// The MemBaton plugin versions in a host's plugin cache (`<cache>\<marketplace>\membaton\<version>`), read only.
pub fn cached_releases(cache: &Path) -> Vec<Release> {
    let mut v: Vec<Release> = std::fs::read_dir(cache)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|m| std::fs::read_dir(m.path().join("membaton")).into_iter().flatten().flatten())
        .filter_map(|d| release::read(&d.path().join("release.json")).ok())
        .collect();
    v.sort_by_key(|r| r.version);
    v
}

fn plugin_item(item: &str, cache: &Path, r: &mut Report) {
    let current = Version::current();
    match cached_releases(cache).last() {
        None => r.warn(item, format!("the MemBaton plugin is not in {} (`membaton setup` installs it)", cache.display())),
        Some(rel) if rel.version > current => r.ok(item, format!("plugin {} (the exe {current} follows at the next session start)", rel.version)),
        Some(rel) if rel.version == current || rel.api == daemon::API => r.ok(item, format!("plugin {}", rel.version)),
        Some(rel) => r.warn(item, format!("plugin {} is older than MemBaton {current} and uses another api; run `membaton update`", rel.version)),
    }
}

/// A TOML line without its comment: a `#` outside a basic or literal string.
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        match (quote, ch) {
            (Some('"'), '\\') if !escaped => {
                escaped = true;
                continue;
            }
            (Some(q), c) if c == q && !escaped => quote = None,
            (None, '"' | '\'') => quote = Some(ch),
            (None, '#') => return &line[..i],
            _ => {}
        }
        escaped = false;
    }
    line
}

/// The `[mcp_servers.membaton]` table and `features.respect_system_proxy` of Codex's `config.toml`, line by line.
pub fn codex_entry_check(text: &str, p: u16) -> Vec<(bool, String)> {
    let mut section = String::new();
    let (mut url, mut helper, mut vars, mut seen, mut respect) = (None, None, None, false, false);
    for line in text.lines().map(|l| strip_comment(l).trim()) {
        if line.starts_with('[') {
            section = line.trim_matches(['[', ']']).trim().to_string();
            seen |= section == "mcp_servers.membaton";
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match (section.as_str(), k) {
            ("mcp_servers.membaton", "url") => url = Some(v.trim_matches('"').to_string()),
            ("mcp_servers.membaton", "http_headers_helper") => helper = Some(v.trim_matches(['"', '\'']).replace("\\\\", "\\")),
            ("mcp_servers.membaton", "http_headers_helper_env_vars") => vars = Some(v.to_string()),
            ("features", "respect_system_proxy") => respect = v == "true",
            ("", "features.respect_system_proxy") => respect = v == "true",
            _ => {}
        }
    }
    let mut out = Vec::new();
    if !seen {
        out.push((false, "no [mcp_servers.membaton] entry in config.toml; `membaton setup` prints it".to_string()));
        return out;
    }
    let want = format!("http://127.0.0.1:{p}/mcp");
    match url {
        Some(u) if u == want => out.push((true, format!("url {u}"))),
        u => out.push((false, format!("url is {:?}, not {want}", u.unwrap_or_default()))),
    }
    let file_port = helper.as_deref().and_then(|h| Path::new(h).file_name().map(|n| n.to_string_lossy().into_owned())).and_then(|n| n.strip_prefix("mcp-headers-codex-")?.strip_suffix(".exe").map(String::from));
    match file_port {
        Some(fp) if fp == p.to_string() => out.push((true, format!("helper for port {fp}"))),
        fp => out.push((false, format!("http_headers_helper names port {:?}, not {p}", fp.unwrap_or_default()))),
    }
    let all = vars.as_deref().is_some_and(|v| upgrade::PROXY_VARS.iter().all(|n| v.contains(&format!("\"{n}\""))));
    out.push((all, if all { "the four proxy variables are listed".into() } else { "http_headers_helper_env_vars must list HTTP_PROXY, HTTPS_PROXY, ALL_PROXY and NO_PROXY".into() }));
    if respect {
        out.push((false, "features.respect_system_proxy is true: Codex then sends MCP requests through a system proxy, which NO_PROXY does not stop".into()));
    }
    out
}

fn hosts(c: &Ctx, p: u16, env: &dyn Fn(&str) -> Option<String>, r: &mut Report) {
    let path = c.path_var.as_deref();
    match crate::summarizer::claude::find_claude(path) {
        None => r.ok("Claude Code", "not found on PATH"),
        Some(_) => {
            let cfg = env("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| daemon::profile_dir().ok().map(|d| d.join(".claude")));
            if let Some(cfg) = cfg {
                plugin_item("Claude Code", &cfg.join("plugins").join("cache"), r);
            }
        }
    }
    let Some(exe) = codex::find_codex(path) else {
        return r.ok("Codex", "not found on PATH");
    };
    let out = upgrade::exe_version(&exe).unwrap_or_default();
    match out.split_whitespace().last().and_then(Version::parse) {
        Some(v) if v >= setup::CODEX_MIN => r.ok("Codex", format!("{v}")),
        v => r.error("Codex", format!("{} lacks http_headers_helper_env_vars; update Codex to {} or later", v.map(|v| v.to_string()).unwrap_or_else(|| "(version unknown)".into()), setup::CODEX_MIN)),
    }
    plugin_item("Codex plugin", &c.codex_home.join("plugins").join("cache"), r);
    r.ok("Codex hooks", "approve MemBaton's hooks in /hooks after each update; until then MCP calls fail with session_not_registered");
    let bin = upgrade::helper_dir(&c.home);
    let copy = bin.join(format!("mcp-headers-codex-{p}.exe"));
    let live = upgrade::install_dir(&c.home).map(|d| d.join(upgrade::EXE)).ok();
    let sha = |f: &Path| std::fs::read(f).ok().map(|b| Sha256::digest(&b).to_vec());
    match (sha(&copy), live.as_deref().and_then(sha)) {
        (None, _) => r.error("Codex helper", format!("{} is missing; run `membaton setup`", copy.display())),
        (Some(a), Some(b)) if a == b => r.ok("Codex helper", copy.display().to_string()),
        (Some(_), Some(_)) => r.error("Codex helper", format!("{} differs from the installed exe; run `membaton setup`", copy.display())),
        (Some(_), None) => r.warn("Codex helper", format!("{} exists but no exe is installed to compare it with", copy.display())),
    }
    for other in upgrade::helper_copies(&bin).into_iter().filter(|f| *f != copy) {
        r.warn("Codex helper", format!("{} names another port; `membaton setup` deletes it", other.display()));
    }
    match std::fs::read_to_string(c.codex_home.join("config.toml")) {
        Ok(t) => {
            for (ok, text) in codex_entry_check(&t, p) {
                if ok { r.ok("Codex config", text) } else { r.error("Codex config", text) }
            }
        }
        Err(_) => r.error("Codex config", format!("{} cannot be read; `membaton setup` prints the entry", c.codex_home.join("config.toml").display())),
    }
}

// ---- the database and the summarizer ----

fn database(c: &Ctx, s: &settings::Settings, r: &mut Report) {
    let db = c.home.dir.join("membaton.db");
    if !db.is_file() {
        return r.ok("database", "none yet");
    }
    let conn = match rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX) {
        Ok(c) => c,
        Err(e) => return r.error("database", format!("cannot open read-only: {e}")),
    };
    match conn.query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0)) {
        Ok(v) if v == "ok" => r.ok("database", format!("integrity ok, schema {}", meta(&conn, "schema_version").unwrap_or_default())),
        Ok(v) => r.error("database", format!("integrity_check: {v}")),
        Err(e) => r.error("database", format!("integrity_check failed: {e}")),
    }
    let now = auth::now_ms();
    let num = |k: &str| meta(&conn, k).and_then(|v| v.parse::<i64>().ok());
    if let Some(since) = num("jump_since_ms") {
        r.warn("clock", format!("the clock went back at {} UTC; times use the high-water mark until it catches up", crate::summarizer::utc(since)));
    }
    if let Some(until) = num("prune_hold_until_ms").filter(|&u| u > now) {
        r.warn("prune", format!("held until {} UTC after a clock jump", crate::summarizer::utc(until)));
    }
    let list = s.summarizer.backends.clone().unwrap_or_default();
    for b in &list {
        if let Some(cause) = meta(&conn, &format!("summary_stop_cause_{b}")) {
            r.error("summarizer", format!("{b} is stopped: {cause}; fix it, then run `membaton summarizer test --backend {b}`"));
        }
        if let Some(until) = num(&format!("summary_limit_until_{b}")).filter(|&u| u > now) {
            r.warn("summarizer", format!("{b} reached its usage limit and is paused until {} UTC", crate::summarizer::utc(until)));
        }
    }
    let day = now - now.rem_euclid(86_400_000);
    let calls: i64 = conn.query_row("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL AND at_ms >= ?1", [day], |row| row.get(0)).unwrap_or(0);
    r.ok("summarizer calls", format!("{calls} today of {} (UTC day)", s.summarizer.daily_calls));
    let week = now - 7 * 86_400_000;
    let last: Option<(i64, String, String)> = conn
        .query_row("SELECT at_ms, coalesce(backend,''), coalesce(outcome,'') FROM summary_log WHERE at_ms >= ?1 AND outcome IN ('failed','setup_error','limited') ORDER BY at_ms DESC LIMIT 1", [week], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .ok();
    if let Some((at, b, o)) = last {
        r.warn("summarizer", format!("last failure: {o} from {b} at {} UTC", crate::summarizer::utc(at)));
    }
    let rejected: i64 = conn.query_row("SELECT count(*) FROM summary_log WHERE at_ms >= ?1 AND outcome='rejected'", [week], |row| row.get(0)).unwrap_or(0);
    if rejected > 0 {
        r.warn("summarizer", format!("{rejected} checkpoint(s) rejected in the last 7 days"));
    }
    delivery(&conn, now, r);
}

/// The delivery ledger of the last 7 days (0004 section 3); nothing before the daemon migrated the database.
fn delivery(conn: &rusqlite::Connection, now: i64, r: &mut Report) {
    let week = now - crate::delivery::KEEP;
    let rows: rusqlite::Result<Vec<(String, bool, i64)>> = conn
        .prepare("SELECT state, transcript_path IS NOT NULL, count(*) FROM delivery WHERE served_ms >= ?1 GROUP BY 1, 2")
        .and_then(|mut st| st.query_map([week], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect());
    let Ok(rows) = rows else { return };
    let count = |f: &dyn Fn(&str, bool) -> bool| rows.iter().filter(|(s, p, _)| f(s, *p)).map(|r| r.2).sum::<i64>();
    let served = count(&|_, _| true);
    let [d, m, l, u, p] = ["delivered", "missed", "lost", "unverifiable", "unchecked"].map(|s| count(&|x, _| x == s));
    let missing = count(&|x, path| x == "unverifiable" && path);
    let n = |cond: &str, at: i64| conn.query_row(&format!("SELECT count(*) FROM delivery WHERE served_ms >= ?1 AND {cond}"), [week, at], |row| row.get::<_, i64>(0));
    r.ok("delivery", format!("{served} served, {d} delivered, {m} missed, {l} lost, {u} unverifiable ({missing} with a missing file), {p} unchecked"));
    if l > 0
        && let Ok((host, at)) = conn.query_row("SELECT host, served_ms FROM delivery WHERE state='lost' ORDER BY served_ms DESC LIMIT 1", [], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
    {
        r.warn("delivery", format!("{l} injection(s) did not reach their session after being sent again; the newest: {host} at {} UTC", crate::summarizer::utc(at)));
    }
    if missing > 0 {
        r.warn("delivery", format!("{missing} check(s) found the session's transcript file missing or unreadable"));
    }
    if n("state='missed' AND served_ms < ?2", now - crate::policy::DAY).unwrap_or(0) > 0 {
        r.warn("delivery", "a missed injection is older than 24 hours: no prompt has come since to send it again");
    }
    let stale = n("state='pending' AND due_ms < ?2", now - 10 * 60_000).unwrap_or(0);
    if stale > 0 {
        r.warn("delivery", format!("{stale} injection(s) due over 10 minutes ago are still unchecked: is the daemon running?"));
    }
}

fn meta(conn: &rusqlite::Connection, k: &str) -> Option<String> {
    conn.query_row("SELECT v FROM meta WHERE k=?1", [k], |row| row.get(0)).ok()
}

fn summarizer(c: &Ctx, s: &settings::Settings, r: &mut Report) {
    let sm = &s.summarizer;
    match &sm.backends {
        Err(_) => {} // reported with the settings errors
        Ok(l) if l.is_empty() => r.warn("summarizer", "no backend is listed; run `membaton summarizer detect`"),
        Ok(l) => r.ok("summarizer", l.iter().map(|b| format!("{b} ({})", sm.model(b))).collect::<Vec<_>>().join(", ")),
    }
    for (key, v) in [("summarizer.codex_path", &sm.codex_path), ("summarizer.claude_path", &sm.claude_path)] {
        if let Some(p) = v
            && !Path::new(p).is_file()
        {
            r.error(key, format!("{p} is not a file"));
        }
    }
    let env_path = c.home.dir.join(".env");
    if env_path.exists() {
        let keys = backend::read_env(&c.home.dir);
        r.ok(".env", format!("keys present: {}", if keys.present().is_empty() { "none".to_string() } else { keys.present().join(", ") }));
        if !keys.ignored.is_empty() {
            r.warn(".env", format!("ignored names: {}", keys.ignored.join(", ")));
        }
        acl_item(".env", &env_path, false, r);
        let age = std::fs::metadata(&env_path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if keys.get("CLAUDE_CODE_OAUTH_TOKEN").is_some() && age.is_some_and(|a| a > Duration::from_secs(330 * 86_400)) {
            r.warn(".env", "it is over 330 days old and holds CLAUDE_CODE_OAUTH_TOKEN, which lasts one year: run `claude setup-token` again");
        }
    }
    if sm.backends.as_ref().is_ok_and(|l| l.iter().any(|b| b == "codex")) {
        let link = codex::codex_home(&c.home.dir).join("auth.json");
        r.ok("codex login link", format!("{}: {}", link.display(), detect::link_state(&link, &c.codex_home.join("auth.json"))));
    }
}

/// Causes in the recent `hook.log`: the header helpers' failures (a 401's cause), unbound Claude sessions and
/// transcripts of unknown format.
fn log_items(c: &Ctx, r: &mut Report) {
    use std::io::{Read, Seek, SeekFrom};
    // the last 256 KB, read as lossy UTF-8 (the log is bounded by rotation, but read only its end)
    let mut bytes = Vec::new();
    if let Ok(mut f) = std::fs::File::open(c.home.dir.join("logs").join("hook.log")) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(256 * 1024)));
        let _ = f.read_to_end(&mut bytes);
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().rev().take(500).collect();
    let week_ago = crate::hooklog::line(auth::now_ms() - 7 * 86_400_000, "", "", "");
    if let Some(l) = lines.iter().find(|l| l.contains(" mcp-headers ") && **l >= week_ago.as_str()) {
        let cause = l.splitn(4, ' ').nth(3).unwrap_or("");
        r.warn("MCP 401", format!("the last header helper failure: {cause}"));
    }
    let unbound = lines.iter().filter(|l| l.contains("no Claude host process")).count();
    if unbound > 0 {
        r.warn("sessions", format!("{unbound} Claude hook(s) in the recent log found no host process, so their sessions are not bound"));
    }
    let unknown = lines.iter().filter(|l| l.contains("format_unknown")).count();
    if unknown > 0 {
        r.warn("summarizer", format!("{unknown} run(s) in the recent log found no known record in the transcript (format_unknown)"));
    }
}
