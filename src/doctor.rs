//! `membaton doctor` (0003 spec section 9): read only, no daemon needed (the database is opened read-only for
//! `integrity_check`); key names, never values. Each line is `[ok]`, `[warn]` or `[error]`; any error exits 1.

use crate::client::{self, Probe};
use crate::daemon::{self, LockState};
use crate::localtime::Zone;
use crate::release::{self, Release, Version};
use crate::setup::{self, Ctx};
use crate::summarizer::{backend, codex, detect, states};
use crate::{auth, port, settings, upgrade};
use rusqlite::OpenFlags;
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

/// Runs every check. `env` reads doctor's own environment (`MEMBATON_PORT`, `LOCALAPPDATA`, `CLAUDE_CONFIG_DIR`).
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
        }
        Err(e) => r.error("port", e),
    }
    port_var(c, env, &mut r);
    hosts(c, env, &mut r);
    for e in &loaded.errors {
        r.error("settings", format!("{e}; prune stops until it is fixed and the daemon restarted (`membaton daemon stop`)"));
    }
    for w in &loaded.warnings {
        r.warn("settings", w);
    }
    match crate::git::choose_git(crate::git::registry_install_path().as_deref(), s.git_path.as_deref()) {
        Some(g) => r.ok("git", g.display().to_string()),
        None => r.warn("git", "not found (neither Git for Windows' registry entry nor git.path): Git scopes are unavailable"),
    }
    // one zone snapshot for every time this report shows
    let zone = crate::localtime::Zone::detect();
    database(c, s, &zone, &mut r);
    backups(c, s, &zone, &mut r);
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
        match upgrade::exe_version(&live, upgrade::version_limit(&c.home)) {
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
    let leftovers: Vec<(String, PathBuf)> = [Some(dir.clone()), Some(upgrade::helper_dir(&c.home))]
        .into_iter()
        .flatten()
        .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(n, _)| (n.contains(".old-") && n.ends_with(".exe")) || n.ends_with(".download") || n.starts_with(upgrade::HELPER_PREFIX))
        .collect();
    // the process list only when an old exe is there to match
    let (images, unchecked) = if leftovers.iter().any(|(n, _)| old_exe(n)) { crate::proc::images() } else { (Vec::new(), 0) };
    let updating = upgrade::lock_held(&c.home);
    let mut rest = Vec::new();
    for (name, path) in &leftovers {
        let users = if old_exe(name) {
            images.iter().map(Path::new).filter(|i| i.file_name().is_some_and(|f| f.eq_ignore_ascii_case(name)) && upgrade::same_file(i, path)).count()
        } else {
            0
        };
        let aged = std::fs::metadata(path).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > Duration::from_secs(3600)));
        match leftover(name, users, unchecked, updating, !aged) {
            Some((true, t)) => r.ok("leftovers", format!("{name}: {t}")),
            Some((false, t)) => r.warn("leftovers", format!("{name}: {t}")),
            None => rest.push(name.as_str()),
        }
    }
    if leftovers.is_empty() {
        r.ok("leftovers", "none");
    } else if !rest.is_empty() {
        r.warn(
            "leftovers",
            format!(
                "{} (the daemon's hourly sweep removes an old exe once no session uses it, 0.1.x helper copies, and a download once it is an hour old; `membaton update` and setup also sweep)",
                rest.join(", ")
            ),
        );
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

/// A swap's renamed exe (not a 0.1.x helper copy).
fn old_exe(name: &str) -> bool {
    name.starts_with("membaton.") && name.contains(".old-") && name.ends_with(".exe")
}

/// One leftover's class (0016 spec 7): `Some((true, text))` an `[ok]`, `Some((false, text))` a `[warn]` of its own, `None` today's
/// warning. `users`: processes running an old exe as their image; `unchecked`: processes whose image could not be read;
/// `updating`: `upgrade.lock` is held; `young`: modified under an hour ago.
pub fn leftover(name: &str, users: usize, unchecked: usize, updating: bool, young: bool) -> Option<(bool, String)> {
    if old_exe(name) {
        return match (users, unchecked) {
            (0, 0) => None,
            (0, n) => Some((false, format!("may be in use ({n} processes could not be checked)"))),
            (n, _) => Some((true, format!("in use by {n} MemBaton processes; removed after they end"))),
        };
    }
    match name.ends_with(".download") {
        true if updating => Some((true, "an update is in progress".into())),
        true if young => Some((true, "removed once it is an hour old".into())),
        _ => None,
    }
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
        None => r.ok("autostart", "off: the daemon starts with the first session's hook; a first tool call may wait for it (`membaton autostart enable`)"),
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
        // every daemon start counts, updates included (0016 spec 6), so a full guard is not read as crashes
        r.error("daemon starts", format!("{}, updates included; no automatic start until the oldest is 10 minutes old", upgrade::STORM_CAUSE));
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
            let probe = client::probe(port, token, Instant::now() + Duration::from_secs(3));
            match &probe {
                Probe::Ok(h) if h.version == daemon::VERSION && h.api == daemon::API => r.ok("daemon", format!("pid {pid} on port {port}, version {} api {}", h.version, h.api)),
                Probe::Ok(h) => r.warn("daemon", format!("pid {pid} runs version {} api {}; this command is {} api {} (the next session start replaces an older one)", h.version, h.api, daemon::VERSION, daemon::API)),
                Probe::WrongProof(e) => r.error("daemon", format!("port {port} answers without the right proof ({e}): another program holds it, or the token changed")),
                Probe::NoAnswer(e) => r.error("daemon", format!("pid {pid} holds daemon.lock but does not answer on port {port} ({e}); end it with `taskkill /PID {pid}`, then run `membaton ensure`")),
            }
            if matches!(&probe, Probe::Ok(h) if h.elevated) {
                r.warn("daemon", "runs as administrator. Run `membaton daemon stop`; the next hook starts it unelevated (hook.log names a cause if that fails)");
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

/// `MEMBATON_PORT` has no reader any more (U56): a warning while it exists, in this terminal or as a user variable.
pub fn port_var_check(item: &str, v: Option<&str>, r: &mut Report) {
    if v.is_some() {
        r.warn(item, "is set, but MemBaton no longer reads it (the port is daemon.port in settings.json); `membaton setup` or `membaton update` deletes the user variable");
    }
}

fn port_var(c: &Ctx, env: &dyn Fn(&str) -> Option<String>, r: &mut Report) {
    port_var_check("MEMBATON_PORT (this terminal)", env(setup::PORT_VAR).as_deref(), r);
    if !c.home.test {
        port_var_check("MEMBATON_PORT (user variable)", setup::reg_read("Environment", setup::PORT_VAR).ok().flatten().map(|(v, _)| v).as_deref(), r);
    }
}

// ---- the hosts ----

/// The MemBaton plugin versions in a host's plugin cache (`<cache>\<marketplace>\membaton\<version>`) with their
/// folders, read only.
pub fn cached_plugins(cache: &Path) -> Vec<(Release, PathBuf)> {
    let mut v: Vec<(Release, PathBuf)> = std::fs::read_dir(cache)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|m| std::fs::read_dir(m.path().join("membaton")).into_iter().flatten().flatten())
        .filter_map(|d| release::read(&d.path().join("release.json")).ok().map(|r| (r, d.path())))
        .collect();
    v.sort_by_key(|(r, _)| r.version);
    v
}

/// The MemBaton plugin versions in a host's plugin cache, read only.
pub fn cached_releases(cache: &Path) -> Vec<Release> {
    cached_plugins(cache).into_iter().map(|(r, _)| r).collect()
}

fn plugin_item(item: &str, cache: &Path, r: &mut Report) {
    let current = Version::current();
    match cached_plugins(cache).last() {
        None => r.warn(item, format!("the MemBaton plugin is not in {} (`membaton setup` installs it)", cache.display())),
        // 0.1.x's MCP entry fails with this exe (0003 spec section 4)
        Some((rel, dir)) if !upgrade::has_relay(dir) => r.warn(item, format!("plugin {} in {} has no MCP relay entry; run `membaton update`", rel.version, dir.display())),
        Some((rel, _)) if rel.version > current => r.ok(item, format!("plugin {} (the exe {current} follows at the next session start)", rel.version)),
        Some((rel, _)) if rel.version == current || rel.api == daemon::API => r.ok(item, format!("plugin {}", rel.version)),
        Some((rel, _)) => r.warn(item, format!("plugin {} is older than MemBaton {current} and uses another api; run `membaton update`", rel.version)),
    }
}

fn hosts(c: &Ctx, env: &dyn Fn(&str) -> Option<String>, r: &mut Report) {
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
    // the table is read whether or not Codex is on PATH: a Codex found later would still run it
    if let Some(t) = setup::codex_table(&c.codex_home) {
        r.error("Codex config", setup::table_line(&t));
    }
    if codex::find_codex(path).is_none() {
        return r.ok("Codex", "not found on PATH");
    }
    plugin_item("Codex plugin", &c.codex_home.join("plugins").join("cache"), r);
    r.ok("Codex hooks", "if Codex asks, approve MemBaton's hooks in /hooks; until then MCP calls fail with session_not_registered");
}

// ---- the database and the summarizer ----

/// 0017 spec 9: the migration backups beside the database (count, bytes, oldest), when the daemon deletes one, and the sizes of the
/// Codex diagnostic database and sandbox logs in MemBaton's own Codex home, which Codex limits itself (never the user's Codex home).
/// Read only; every folder is checked whole before it is listed, and what could not be read or verified is counted, never dropped.
fn backups(c: &Ctx, s: &settings::Settings, zone: &Zone, r: &mut Report) {
    let secs = s.retention_backup.as_secs();
    let age = [(86_400, 'd'), (3_600, 'h')].into_iter().find(|(u, _)| secs.is_multiple_of(*u)).map_or_else(|| format!("{secs}s"), |(u, l)| format!("{}{l}", secs / u));
    let when = format!(
        "the daemon's hourly tick keeps only the newest backup and deletes it once its name time and its file time are both more than {age} old (`retention.backup`), after a prune that ran; a backup can still hold text forgotten or purged after it was made"
    );
    let partial = |t: &crate::backups::Tally| {
        if t.unverified + t.unreadable == 0 {
            String::new()
        } else {
            format!(" (plus {} files that could not be verified and {} entries that could not be read: the count is incomplete)", t.unverified, t.unreadable)
        }
    };
    let reason = |p: crate::backups::Problem| match p {
        crate::backups::Problem::Link => "a folder on the way is a link or not a folder",
        crate::backups::Problem::Unavailable => "a folder on the way cannot be opened (access or another error)",
    };
    match crate::backups::stock(&c.home.dir, "membaton.db") {
        Err(p) => r.warn("backups", format!("not checked: {}; {when}", reason(p))),
        Ok(t) if t.count + t.unverified + t.unreadable == 0 => r.ok("backups", format!("no migration backups; {when}")),
        Ok(t) => {
            let oldest = t.oldest_ms.map_or_else(String::new, |o| format!(", the oldest from {}", zone.at(o)));
            let line = format!("{} migration backups, {} bytes{oldest}{}; {when}", t.count, t.bytes, partial(&t));
            r.warn("backups", line);
        }
    }
    let kept = rusqlite::Connection::open_with_flags(c.home.dir.join("membaton.db"), OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .is_ok_and(|conn| meta(&conn, crate::core::BACKUP_CHECK_KEY).is_some());
    if kept {
        r.warn("backups", "kept: the daemon's database check failed, so none is deleted; a daemon that finds the database sound at its start clears this");
    }
    let l = crate::backups::codex_logs(&codex::codex_home(&c.home.dir));
    if let Some(p) = l.problem {
        r.warn("codex logs", format!("not fully checked in MemBaton's own Codex home: {}", reason(p)));
    }
    if l.db.count + l.db.unverified + l.sandbox.count + l.sandbox.unverified + l.sandbox.unreadable > 0 {
        let text = format!(
            "diagnostic database {} bytes in {} files{}; {} sandbox logs, {} bytes{}; in MemBaton's own Codex home; Codex limits them itself, so MemBaton deletes none",
            l.db.bytes, l.db.count, partial(&l.db), l.sandbox.count, l.sandbox.bytes, partial(&l.sandbox)
        );
        // a measurement that left a file or folder unverified is never shown as a verified total
        if l.problem.is_some() || l.db.unverified + l.sandbox.unverified + l.sandbox.unreadable > 0 {
            r.warn("codex logs", text);
        } else {
            r.ok("codex logs", text);
        }
    }
}

fn database(c: &Ctx, s: &settings::Settings, zone: &Zone, r: &mut Report) {
    let db = c.home.dir.join("membaton.db");
    if !db.is_file() {
        r.ok("database", "none yet");
        return mcp_eras(c, None, zone, r);
    }
    let conn = match rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX) {
        Ok(c) => c,
        Err(e) => {
            r.error("database", format!("cannot open read-only: {e}"));
            return mcp_eras(c, None, zone, r);
        }
    };
    match conn.query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0)) {
        Ok(v) if v == "ok" => r.ok("database", format!("integrity ok, schema {}", meta(&conn, "schema_version").unwrap_or_default())),
        Ok(v) => r.error("database", format!("integrity_check: {v}")),
        Err(e) => r.error("database", format!("integrity_check failed: {e}")),
    }
    mcp_eras(c, Some(&conn), zone, r);
    let now = auth::now_ms();
    let num = |k: &str| meta(&conn, k).and_then(|v| v.parse::<i64>().ok());
    // 0017 D3: a pending jump is forward while the wall clock it saw last is ahead of the high-water mark
    if let Some(since) = num("jump_since_ms") {
        let at = zone.at(since);
        if num("jump_last_w_ms").zip(num("high_water_ms")).is_some_and(|(w, hw)| w > hw) {
            r.warn("clock", format!("the clock jumped forward at {at}; recall uses the wall clock; nothing is deleted until the jump is accepted (an hour of use or `membaton prune`) and for 24 hours after"));
        } else {
            r.warn("clock", format!("the clock went back at {at}; times use the high-water mark until it catches up"));
        }
    }
    r.ok("last prune", num("last_prune_ms").map_or_else(|| "not yet".into(), |t| zone.at(t)));
    if let Some(until) = num("prune_hold_until_ms").filter(|&u| u > now) {
        r.warn("prune", format!("held until {} after a clock jump", zone.at(until)));
    }
    if meta(&conn, "scrub_cleanup").is_some() {
        r.warn("database", "a removed event id may remain in the database files; run `membaton prune`");
    }
    let list = s.summarizer.backends.clone().unwrap_or_default();
    for b in &list {
        let h = states::holds(&conn, b, s.summarizer.quota_hold_percent, now).unwrap_or_default();
        if let Some(cause) = h.stop {
            r.error("summarizer", format!("{b} is stopped: {cause}; fix it, then run `membaton summarizer test --backend {b}`"));
        }
        if let Some(until) = h.limit {
            let at = zone.at(until);
            r.warn("summarizer", h.reserve.map_or_else(|| format!("{b} reached its usage limit and is paused until {at}"), |n| format!("{b} holds at {n} percent of its quota until {at}, so that the rest is left to your own work")));
        }
    }
    // U139: the seven calendar dates ending today in the current zone (UTC while it cannot be read), read-only, counting the raw UTC timestamps in half-open ranges
    let days = zone.calendar_days(now, 7);
    let basis = zone.label(now);
    usage(&conn, &days, &basis, s.summarizer.max_output_tokens, r);
    waits(&conn, now, zone, r);
    turns(&conn, now, r);
    items(&conn, now, r);
    let week = now - 7 * 86_400_000;
    let last: Option<(i64, String, String)> = conn
        .query_row("SELECT at_ms, coalesce(backend,''), coalesce(outcome,'') FROM summary_log WHERE at_ms >= ?1 AND outcome IN ('failed','setup_error','limited') AND NOT (outcome='limited' AND latency_ms IS NULL) ORDER BY at_ms DESC LIMIT 1", [week], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .ok();
    if let Some((at, b, o)) = last {
        r.warn("summarizer", format!("last failure: {o} from {b} at {}", zone.at(at)));
    }
    let rejected: i64 = conn.query_row("SELECT count(*) FROM summary_log WHERE at_ms >= ?1 AND outcome='rejected'", [week], |row| row.get(0)).unwrap_or(0);
    if rejected > 0 {
        r.warn("summarizer", format!("{rejected} handoff edit(s) rejected in the last 7 days"));
    }
    let gone: i64 = conn.query_row("SELECT count(*) FROM summary_log WHERE at_ms >= ?1 AND outcome='source_gone'", [week], |row| row.get(0)).unwrap_or(0);
    if gone > 0 {
        r.warn("summarizer", format!("{gone} runs ended source_gone in the last 7 days (a source was forgotten during a run; the session retries later)"));
    }
    delivery(&conn, now, zone, r);
    outcomes(&conn, now, s, r);
    documents(c, &conn, now, r);
    room(&conn, now, s, r);
    knowledge(&conn, now, r);
    memory_counts(&conn, now, s, r);
    decisions_at(&conn, now, s, zone, r);
    standing_at(&conn, now, s, zone, r);
    counts(&conn, now, s, r);
    size(&db, s.warn_database_bytes(), s.warn_database_mib, r);
}

/// Reached calls and the known tokens by backend for the calendar date of today and for the seven calendar dates ending with it, in
/// the current zone (`days`, newest first, as half-open UTC ranges); a call whose input or output tokens are not known is counted apart,
/// never as zero. Beside them the parts of the tokens that a backend reports, the answers cut at the output limit, and those of Codex, which takes no
/// such limit, that are longer than `limit`.
fn usage(conn: &rusqlite::Connection, days: &[(i64, i64)], basis: &str, limit: u32, r: &mut Report) {
    let by_backend = |from: i64, to: i64| -> String {
        let rows: rusqlite::Result<Vec<String>> = conn
            .prepare(
                "SELECT coalesce(backend, '?'), count(*), coalesce(sum(in_tokens), 0), coalesce(sum(out_tokens), 0),
                        coalesce(sum(in_tokens IS NULL OR out_tokens IS NULL), 0), sum(cached_tokens), sum(written_tokens), sum(reasoning_tokens),
                        coalesce(sum(outcome = 'cut'), 0), coalesce(sum(backend = 'codex' AND out_tokens > ?3), 0)
                 FROM summary_log WHERE latency_ms IS NOT NULL AND at_ms >= ?1 AND at_ms < ?2 GROUP BY 1 ORDER BY 1",
            )
            .and_then(|mut st| {
                st.query_map([from, to, i64::from(limit)], |row| {
                    let (b, n, i, o, u): (String, i64, i64, i64, i64) = (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?);
                    let part = |k: usize, word: &str| row.get::<_, Option<i64>>(k).map(|t| t.map(|t| format!("{t} {word}")));
                    let parts: Vec<String> = [part(5, "of the input from a cache")?, part(6, "written to a cache")?, part(7, "of the output reasoning")?].into_iter().flatten().collect();
                    let parts = if parts.is_empty() { String::new() } else { format!(" ({})", parts.join(", ")) };
                    let more = |k: usize, text: &str| row.get::<_, i64>(k).map(|n| if n > 0 { format!(", {n} {text}") } else { String::new() });
                    let (cut, long) = (more(8, "cut at summarizer.max_output_tokens")?, more(9, "longer than summarizer.max_output_tokens, which Codex does not take")?);
                    Ok(format!("{b} {n} calls, {i} input and {o} output tokens known{parts}, {u} with unknown tokens{cut}{long}"))
                })?
                .collect()
            });
        match rows {
            Ok(v) if v.is_empty() => "no calls".into(),
            Ok(v) => v.join("; "),
            Err(_) => "unknown".into(),
        }
    };
    let (Some(&(from, to)), Some(&(week, _))) = (days.first(), days.last()) else {
        return r.ok("summarizer usage", "unknown (the current date cannot be placed)");
    };
    r.ok("summarizer usage", format!("today: {}. Last 7 calendar dates ({basis}): {}", by_backend(from, to), by_backend(week, to)));
}

/// The sessions with pending work and since when the oldest waits, the delayed ones and their next retry, policy holds and retries that wait on a
/// removed checkpoint: one aggregate over the sessions.
pub(crate) type WaitCounts = (i64, Option<i64>, i64, Option<i64>, i64, i64);
pub(crate) fn wait_counts(conn: &rusqlite::Connection, now: i64) -> rusqlite::Result<WaitCounts> {
    conn.query_row(
        "SELECT coalesce(sum(pending_ms IS NOT NULL), 0), min(pending_ms), coalesce(sum(retry_ms > ?1), 0), min(CASE WHEN retry_ms > ?1 THEN retry_ms END),
                coalesce(sum(hold_reason = 'policy'), 0), coalesce(sum(retry_reason = 'source_gone'), 0)
         FROM session WHERE pending_ms IS NOT NULL OR retry_ms IS NOT NULL OR hold_reason IS NOT NULL",
        [now],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
    )
}

/// Pending and delayed work, the oldest wait, the next retry, policy holds, retries that wait on a removed checkpoint, open circuits and usage
/// pauses (0018 spec 7, as 0022 amends it): one aggregate over the sessions and one read of the backend keys, never a row per session. Counts and
/// times only, no transcript text, provider output or credential.
pub fn waits(conn: &rusqlite::Connection, now: i64, zone: &Zone, r: &mut Report) {
    let counts = wait_counts(conn, now);
    let mut keys: Vec<(String, i64)> = Vec::new();
    let found: rusqlite::Result<()> = conn
        .prepare("SELECT k, v FROM meta WHERE k LIKE 'summary\\_breaker\\_%' ESCAPE '\\' OR k LIKE 'summary\\_limit\\_until\\_%' ESCAPE '\\'")
        .and_then(|mut st| {
            for row in st.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))? {
                let (k, v) = row?;
                let until = match k.strip_prefix("summary_breaker_") {
                    Some(_) => serde_json::from_str::<serde_json::Value>(&v).ok().and_then(|j| j["until"].as_i64()),
                    None => v.parse().ok(),
                };
                if let Some(u) = until.filter(|&u| u > now) {
                    keys.push((k, u));
                }
            }
            Ok(())
        });
    // a read that failed is unknown: never zero pending, never "none"
    let (Ok((pending, oldest, delayed, next, policy, gone)), Ok(())) = (counts, found) else {
        return r.warn("summarizer waits", "unknown: the sessions or the backend state cannot be read");
    };
    keys.sort();
    let list = |prefix: &str| {
        let v: Vec<String> = keys.iter().filter_map(|(k, u)| Some(format!("{} until {}", k.strip_prefix(prefix)?, zone.at(*u)))).collect();
        if v.is_empty() { "none".to_string() } else { v.join(", ") }
    };
    let wait = oldest.map_or_else(|| "none".to_string(), |t| format!("oldest {} min", (now - t).max(0) / 60_000));
    let text = format!(
        "{pending} pending ({wait}), {delayed} delayed (next retry {}); policy holds: {policy}; {gone} retrying after a removed checkpoint; open circuits: {}; usage pauses: {}",
        next.map_or_else(|| "none".to_string(), |t| zone.at(t)),
        list("summary_breaker_"),
        list("summary_limit_until_"),
    );
    if policy + gone > 0 || keys.iter().any(|(k, _)| k.starts_with("summary_breaker_")) {
        r.warn("summarizer waits", text);
    } else {
        r.ok("summarizer waits", text);
    }
}

/// The turns dropped for age and the malformed skips of the last 7 days (0022 spec section 6): the sum of the turn counts of `dropped_old` rows (a
/// row without a count adds nothing) and the `skipped_malformed` rows; a failed read is unknown, never a zero.
fn turns(conn: &rusqlite::Connection, now: i64, r: &mut Report) {
    let got: rusqlite::Result<(i64, i64)> = conn.query_row(
        "SELECT coalesce(sum(CASE WHEN outcome = 'dropped_old' THEN dropped_turns END), 0), coalesce(sum(outcome = 'skipped_malformed'), 0) FROM summary_log WHERE at_ms > ?1",
        [now - 7 * 86_400_000],
        |row| Ok((row.get(0)?, row.get(1)?)),
    );
    match got {
        Ok((dropped, malformed)) => {
            let (turns, summaries) = (if dropped == 1 { "turn" } else { "turns" }, if malformed == 1 { "summary was" } else { "summaries were" });
            r.ok("summarizer turns", format!("In the last 7 days, {dropped} {turns} expired and {malformed} {summaries} skipped after repeated input or response errors."))
        }
        Err(_) => r.warn("summarizer turns", "unknown: the call ledger cannot be read"),
    }
}

/// What became of the items that summaries proposed in the last 7 days (0041 spec 7): counts alone, over the final-outcome rows that judged any.
fn items(conn: &rusqlite::Connection, now: i64, r: &mut Report) {
    let got: rusqlite::Result<[i64; 6]> = conn.query_row(
        "SELECT coalesce(sum(items_stored), 0), coalesce(sum(items_corrected), 0), coalesce(sum(items_unchanged), 0), coalesce(sum(items_refused), 0), count(items_stored),
                coalesce(sum(outcome = 'items_failed'), 0)
         FROM summary_log WHERE at_ms > ?1",
        [now - 7 * 86_400_000],
        |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?]),
    );
    match got {
        Ok([stored, corrected, unchanged, refused, calls, failed]) => {
            let failed = if failed > 0 { format!(", {failed} check calls failed") } else { String::new() };
            r.ok("items from summaries", format!("{stored} stored, {corrected} corrected, {unchanged} nothing new, {refused} refused, in {calls} calls{failed}"))
        }
        Err(_) => r.warn("items from summaries", "unknown: the call ledger cannot be read"),
    }
}

/// The live items by kind over all projects (0034 spec 9). `item_title` holds the active items alone, so no checkpoint row is read;
/// "conflicted" is worked out as a read does it: the other item is active and unexpired.
pub const KNOWLEDGE_SQL: &str = "SELECT m.kind, count(*), sum(m.words IS NULL),
       sum(EXISTS(SELECT 1 FROM memory o WHERE o.id = m.conflict_id AND o.state = 'active' AND o.expires_ms > ?1))
     FROM memory m INDEXED BY item_title WHERE m.kind <> 'checkpoint' AND m.state = 'active' AND m.expires_ms > ?1 GROUP BY m.kind";

/// The projects whose live agent items reach `?2`, the largest first, with their names.
pub const ITEM_COUNTS_SQL: &str = "SELECT c.n, coalesce(sc.display_path, c.p) FROM
       (SELECT project_id p, count(*) n FROM memory INDEXED BY item_title WHERE kind <> 'checkpoint' AND trust = 'agent' AND state = 'active'
          AND expires_ms > ?1 GROUP BY project_id HAVING count(*) >= ?2 ORDER BY n DESC, p LIMIT ?3) c
     LEFT JOIN scope sc ON sc.id = c.p AND sc.kind = 'project' ORDER BY c.n DESC, c.p";

/// One line of counts, never a title, a topic or a body.
fn knowledge(conn: &rusqlite::Connection, now: i64, r: &mut Report) {
    let rows: rusqlite::Result<Vec<(String, i64, i64, i64)>> = conn
        .prepare(KNOWLEDGE_SQL)
        .and_then(|mut st| st.query_map([now], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect());
    let Ok(rows) = rows else {
        return r.warn("knowledge", "unknown: the items cannot be read");
    };
    let total: i64 = rows.iter().map(|x| x.1).sum();
    if total == 0 {
        return r.ok("knowledge", "no live items");
    }
    let kinds: Vec<String> = ["decision", "fact", "lesson", "reference", "preference"]
        .iter()
        .filter_map(|k| rows.iter().find(|x| x.0 == *k).map(|x| format!("{k} {}", x.1)))
        .collect();
    let (bare, conflicted): (i64, i64) = (rows.iter().map(|x| x.2).sum(), rows.iter().map(|x| x.3).sum());
    let items = if total == 1 { "item" } else { "items" };
    let share = (bare * 100 + total / 2) / total;
    r.ok("knowledge", format!("{total} live {items}: {}; {bare} without search words ({share}%); {conflicted} conflicted", kinds.join(", ")));
}

/// 0044 spec 7: over the last 7 days and per host, the sessions that started, how many of them searched or opened memory and what a start
/// cost, with those seen for 15 minutes or more by their `session` row counted apart (0059 spec 4); then how many live facts, lessons and
/// references were given to a session, a lower bound since `item_shown` rows go with their session. Counts only, and none of them says that
/// memory changed anything.
fn memory_counts(conn: &rusqlite::Connection, now: i64, s: &settings::Settings, r: &mut Report) {
    const ITEM: &str = "memory counts";
    // one pass over the metrics rows: an `mcp:` row counts 1 item for any answer that is not a tool error (mcp-tools.md)
    let sessions = || -> rusqlite::Result<Vec<(String, [i64; 6])>> {
        conn.prepare(
            "SELECT host, count(*), sum(opened), sum(tokens), sum(starts), sum(long), sum(long AND opened) FROM
              (SELECT m.*, coalesce(s.last_seen_ms - s.started_ms >= 900000, 0) long FROM
               (SELECT host, session_id, sum(point = 'session_start') starts, sum(CASE WHEN point = 'session_start' THEN est_tokens ELSE 0 END) tokens,
                  max(point <> 'session_start' AND items = 1) opened
                FROM metrics WHERE at_ms >= ?1 AND session_id IS NOT NULL AND point IN ('session_start', 'mcp:memory_recall', 'mcp:memory_get')
                GROUP BY host, session_id HAVING starts > 0) m
               LEFT JOIN session s ON s.host = m.host AND s.session_id = m.session_id)
             GROUP BY host",
        )?
        .query_map([now - 7 * 86_400_000], |row| Ok((row.get(0)?, [row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?])))?
        .collect()
    };
    let started = if s.metrics_enabled {
        sessions().map(|rows| {
            let of = |(host, name): (&str, &str)| match rows.iter().find(|x| x.0 == host) {
                None => format!("{name} 0 sessions started"),
                Some(&(_, [n, opened, tokens, starts, long, used])) => format!(
                    "{name} {n} {} started, {opened} of them searched or opened memory{}, {} estimated tokens at a start on average",
                    if n == 1 { "session" } else { "sessions" },
                    if long > 0 { format!(", {long} of them were seen for 15 minutes or more, {used} of these searched or opened memory") } else { String::new() },
                    (tokens + starts / 2) / starts
                ),
            };
            format!("last 7 days: {}", [("claude", "Claude"), ("codex", "Codex")].map(of).join("; "))
        })
    } else {
        Ok("the sessions of the last 7 days are not recorded while metrics.enabled is off".into())
    };
    let given: rusqlite::Result<(i64, i64)> = conn.query_row(
        "SELECT coalesce(sum(EXISTS(SELECT 1 FROM item_shown s WHERE s.memory_id = m.id AND s.title_only = 0)), 0), count(*) FROM memory m INDEXED BY item_title
         WHERE m.kind <> 'checkpoint' AND m.kind IN ('fact', 'lesson', 'reference') AND m.state = 'active' AND m.expires_ms > ?1",
        [now],
        |row| Ok((row.get(0)?, row.get(1)?)),
    );
    match (started, given) {
        (Ok(started), Ok((given, live))) => r.ok(ITEM, format!("{started}. {given} of {live} live facts, lessons and references were given to a session (a lower bound).")),
        _ => r.warn(ITEM, "unknown: the metrics or the items cannot be read"),
    }
}

/// Live agent items per project at or above `limits.warn_decisions_per_project`: one grouped read, at most 5 named and the rest
/// counted. A warning writes and deletes nothing.
fn counts(conn: &rusqlite::Connection, now: i64, s: &settings::Settings, r: &mut Report) {
    const SHOWN: usize = 5;
    let (item, limit, key, what) = ("item count", s.warn_decisions_per_project, "limits.warn_decisions_per_project", "live agent items in");
    let rows: rusqlite::Result<Vec<(i64, String)>> = conn
        .prepare(ITEM_COUNTS_SQL)
        .and_then(|mut st| st.query_map(rusqlite::params![now, limit, (SHOWN + 1) as i64], |row| Ok((row.get(0)?, row.get(1)?)))?.collect());
    let Ok(rows) = rows else {
        return r.warn(item, format!("unknown: the live count cannot be read (warning at {limit}, `{key}`)"));
    };
    if rows.is_empty() {
        return;
    }
    let named: Vec<String> = rows.iter().take(SHOWN).map(|(n, name)| format!("{n} {what} {name}")).collect();
    let more = if rows.len() > SHOWN { "; and more" } else { "" };
    r.warn(item, format!("{}{more} (warning at {limit}, `{key}`); nothing is deleted or stopped at this size", named.join("; ")));
}

/// A project of the documents line: its path, then its live, bare, expired and ended works.
type Documents = (String, i64, i64, i64, i64);

/// The handoff documents that hold anything, per project: live, live with nothing open or next, and expired, at most 5 projects named
/// (0028 spec 8); and the worktrees whose live document is withheld because the memory state of one of its authors cannot be read (spec 1),
/// judged without adopting a marker or writing anything. Counts only: no goal, item or session is shown.
fn documents(c: &Ctx, conn: &rusqlite::Connection, now: i64, r: &mut Report) {
    const SHOWN: usize = 5;
    const HOLDS: &str = "(h.goal <> '' OR EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id))";
    // a live document can hold only rows that are expired and not yet pruned: it counts as neither live nor expired
    // an ended work is counted apart (0051 spec 14)
    const LIVE: &str = "(h.ended_ms IS NULL AND h.expires_ms > ?1 AND ((h.goal <> '' AND coalesce(h.goal_expires_ms, h.expires_ms) > ?1)
        OR EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id AND coalesce(i.expires_ms, h.expires_ms) > ?1)))";
    let rows: rusqlite::Result<Vec<Documents>> = conn
        .prepare(&format!(
            "SELECT coalesce(s.display_path, h.project_id) AS p, coalesce(sum({LIVE}), 0),
                    coalesce(sum({LIVE} AND NOT EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id AND i.section IN ('open', 'next')
                      AND coalesce(i.expires_ms, h.expires_ms) > ?1)), 0),
                    coalesce(sum(h.ended_ms IS NULL AND h.expires_ms <= ?1), 0), coalesce(sum(h.ended_ms IS NOT NULL), 0)
             FROM handoff h LEFT JOIN scope s ON s.id = h.project_id AND s.kind = 'project'
             WHERE {HOLDS} GROUP BY h.project_id ORDER BY p, h.project_id LIMIT ?2"
        ))
        .and_then(|mut st| st.query_map(rusqlite::params![now, (SHOWN + 1) as i64], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?.collect());
    match rows {
        Err(_) => r.warn("handoff documents", "unknown: the documents cannot be read"),
        Ok(v) if v.is_empty() => r.ok("handoff documents", "none"),
        Ok(v) => {
            let named: Vec<String> = v
                .iter()
                .take(SHOWN)
                .map(|(p, live, bare, old, ended)| {
                    let ended = if *ended > 0 { format!(", {ended} ended") } else { String::new() };
                    format!("{p}: {live} live ({bare} with no open or next items), {old} expired{ended}")
                })
                .collect();
            let more = if v.len() > SHOWN { "; and more projects" } else { "" };
            r.ok("handoff documents", format!("{}{more}", named.join("; ")));
        }
    }
    // the authors of the live documents, once each: a marker that cannot be looked at withholds every document it wrote into
    let authors: rusqlite::Result<Vec<(String, String, String)>> = conn
        .prepare(
            "SELECT h.worktree_id, h.goal_host, h.goal_session FROM handoff h WHERE h.ended_ms IS NULL AND h.expires_ms > ?1 AND h.goal <> '' AND h.goal_session IS NOT NULL
                AND coalesce(h.goal_expires_ms, h.expires_ms) > ?1
             UNION SELECT h.worktree_id, i.host, i.session_id FROM handoff h JOIN handoff_item i ON i.work_id = h.id
              WHERE h.ended_ms IS NULL AND h.expires_ms > ?1 AND i.session_id IS NOT NULL AND coalesce(i.expires_ms, h.expires_ms) > ?1",
        )
        .and_then(|mut st| st.query_map([now], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect());
    let Ok(authors) = authors else {
        return r.warn("handoff documents", "unknown: the authors of the documents cannot be read");
    };
    let mut state: std::collections::HashMap<(String, String), bool> = std::collections::HashMap::new();
    let mut withheld: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (worktree, host, session) in authors {
        let unsure = match state.get(&(host.clone(), session.clone())) {
            Some(u) => *u,
            None => {
                let u = crate::exclusion::peek(conn, &c.home.dir, &host, &session).map_or(true, |s| s == crate::exclusion::State::Unsure);
                state.insert((host, session), u);
                u
            }
        };
        if unsure {
            withheld.insert(worktree);
        }
    }
    if !withheld.is_empty() {
        r.warn(
            "handoff documents",
            format!("{} worktree(s) hold a live document that is withheld: the memory state of one of its authors cannot be read now (a session's marker cannot be looked at); it is carried again once the state is known", withheld.len()),
        );
    }
}

/// The entries that left a handoff document for space in the last 7 days, by section (0044 spec 2.3): the items of the
/// `fit:dropped:<section>` rows. No line when none left.
fn room(conn: &rusqlite::Connection, now: i64, s: &settings::Settings, r: &mut Report) {
    const POINT: &str = "fit:dropped:";
    if !s.metrics_enabled {
        return r.warn("handoff room", "metrics.enabled is off: entries that leave a handoff document for space are not recorded");
    }
    let rows: rusqlite::Result<Vec<(String, i64)>> = conn
        .prepare("SELECT point, sum(items) FROM metrics WHERE at_ms >= ?1 AND point LIKE 'fit:dropped:%' GROUP BY 1")
        .and_then(|mut st| st.query_map([now - 7 * 86_400_000], |row| Ok((row.get(0)?, row.get(1)?)))?.collect());
    let Ok(rows) = rows else {
        return r.warn("handoff room", "unknown: the metrics cannot be read");
    };
    let parts: Vec<String> = crate::handoff::Section::ALL
        .iter()
        .filter_map(|x| rows.iter().find(|(p, _)| p.strip_prefix(POINT) == Some(x.name())).map(|(_, n)| format!("{} {n}", x.name())))
        .collect();
    if parts.is_empty() {
        return;
    }
    let text = format!("entries that left a handoff document for space in the last 7 days: {}", parts.join(", "));
    if rows.iter().any(|(p, _)| p.strip_prefix(POINT) == Some(crate::handoff::Section::Agreed.name())) {
        r.warn("handoff room", format!("{text}; save lasting decisions as items (ask the agent to record them with decision_upsert), which do not leave for space"));
    } else {
        r.ok("handoff room", text);
    }
}

/// The logical sizes of the database file and its WAL together against `limits.warn_database_mib` (inclusive). A missing WAL is
/// zero; a file that cannot be measured makes the size unknown, which is reported, never guessed.
fn size(db: &Path, limit: u64, mib: u32, r: &mut Report) {
    let len = |p: &Path, absent_is_zero: bool| match std::fs::metadata(p) {
        Ok(m) if m.is_file() => Some(m.len()),
        Err(e) if absent_is_zero && e.kind() == std::io::ErrorKind::NotFound => Some(0),
        _ => None,
    };
    let wal = db.with_file_name("membaton.db-wal");
    let (Some(main), Some(log)) = (len(db, false), len(&wal, true)) else {
        return r.warn("database size", "unknown: the database file or its WAL cannot be measured");
    };
    let text = format!("{} bytes (database {main}, WAL {log}), warning from {mib} MiB (`limits.warn_database_mib`)", main + log);
    if main + log >= limit {
        r.warn("database size", format!("{text}; nothing is deleted or stopped at this size"));
    } else {
        r.ok("database size", text);
    }
}

/// At most this many projects, and this many rows of each, are named by one doctor visibility line.
const CAP: usize = 5;

/// One project's first rows of a visibility selection: (id, worktree path, expiry).
type Group = (String, Vec<(i64, Option<String>, i64)>);

/// A visibility selection (the relation of ids, project, worktree and expiry of `policy`) as its count, the first `CAP` display names
/// and the first `CAP` rows of each of those, so what is held is at most CAP x CAP short tuples however many rows qualify; never a title or
/// body. `p` holds the relation's named parameters.
fn grouped(conn: &rusqlite::Connection, relation: &str, p: &[(&str, &dyn rusqlite::ToSql)]) -> rusqlite::Result<(i64, Vec<Group>)> {
    let from = format!("FROM ({relation}) m LEFT JOIN scope s ON s.id = m.project_id AND s.kind = 'project' LEFT JOIN scope w ON w.id = m.worktree_id");
    let name = "coalesce(s.display_path, m.project_id)";
    let total: i64 = conn.query_row(&format!("SELECT count(*) {from}"), p, |row| row.get(0))?;
    let names: Vec<String> = conn
        .prepare(&format!("SELECT {name} AS d {from} GROUP BY d ORDER BY d LIMIT {CAP}"))?
        .query_map(p, |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut each = conn.prepare(&format!(
        "SELECT m.id, coalesce(w.display_path, m.worktree_id), m.expires_ms {from} WHERE {name} = :group ORDER BY m.project_id, m.expires_ms, m.id LIMIT {CAP}"
    ))?;
    let mut groups = Vec::new();
    for n in names {
        let mut q: Vec<(&str, &dyn rusqlite::ToSql)> = p.to_vec();
        q.push((":group", &n));
        let rows = each.query_map(q.as_slice(), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        groups.push((n, rows));
    }
    Ok((total, groups))
}

/// The groups as "project: entry, entry" joined by "; " and the "+n more" tail, each entry made by `entry`.
fn named(total: i64, groups: &[Group], entry: &dyn Fn(i64, Option<&str>, i64) -> String) -> String {
    let mut shown = 0;
    let mut projects: Vec<String> = Vec::new();
    for (name, rows) in groups {
        shown += rows.len();
        projects.push(format!("{name}: {}", rows.iter().map(|(id, wt, at)| entry(*id, wt.as_deref(), *at)).collect::<Vec<_>>().join(", ")));
    }
    let more = if (shown as i64) < total { format!("; +{} more", total - shown as i64) } else { String::new() };
    format!("{}{more}", projects.join("; "))
}

/// Active decisions that expire within `inject.stale.promote_before_expiry` or were verified `reverify_after` ago, both
/// inclusive as injection labels them (0011 spec section 8), then those that expired within `retention.grace` (0017 spec 4): ids,
/// dates and display paths, never a title or body.
pub fn decisions(conn: &rusqlite::Connection, now: i64, s: &settings::Settings, r: &mut Report) {
    decisions_at(conn, now, s, &Zone::detect(), r);
}

/// `decisions` with the zone snapshot of the whole report.
fn decisions_at(conn: &rusqlite::Connection, now: i64, s: &settings::Settings, zone: &Zone, r: &mut Report) {
    let (soon, old, grace) = (crate::policy::ms(s.stale_promote_before_expiry), crate::policy::ms(s.stale_reverify_after), crate::policy::ms(s.retention_grace));
    if let Ok((total, groups)) = grouped(conn, crate::policy::EXPIRING_OR_OLD_DECISIONS, &[(":now", &now), (":soon", &soon), (":old", &old)])
        && total > 0
    {
        r.warn(
            "decisions",
            format!(
                "{total} near expiry or due for re-verification (inject.stale settings); re-add them or move what must stay to AGENTS.md or CLAUDE.md, then open one with `membaton show <id>` in its project. {}",
                named(total, &groups, &|id, _, at| format!("{id} (expires {})", zone.date(at)))
            ),
        );
    }
    if let Ok((total, groups)) = grouped(conn, crate::policy::EXPIRED_DECISIONS, &[(":now", &now), (":grace", &grace)])
        && total > 0
    {
        r.warn(
            "decisions",
            format!(
                "{total} expired within the grace period (retention.grace); each can still be read until it is deleted, and writing its topic again starts a new chain. {}",
                named(total, &groups, &|id, _, at| format!("{id} (expired {}, deleted from {})", zone.date(at), zone.date(at.saturating_add(grace))))
            ),
        );
    }
}

/// Standing decisions (0017 spec 8): live rows against `limits.standing_per_project`, projects at the rolling-window limit (its cutoff from
/// the clock rule as `policy::admission` reads it, so a pending clock jump never moves it), the per-session promotion limit as it applies,
/// and the flagged rows: the number of distinct decisions, the count per reason, and bounded examples with id, kind, date and, of a drift
/// only, the stored (redacted) path. A conflict's detail is a digest of the user's words and is never selected; no title, body or quote
/// is either. Every query is one aggregate or a `LIMIT CAP` read, whatever the number of rows; a failed read prints nothing wrong.
pub fn standing(conn: &rusqlite::Connection, now: i64, s: &settings::Settings, r: &mut Report) {
    standing_at(conn, now, s, &Zone::detect(), r);
}

/// `standing` with the zone snapshot of the whole report.
fn standing_at(conn: &rusqlite::Connection, now: i64, s: &settings::Settings, zone: &Zone, r: &mut Report) {
    use settings::Cap;
    let (limit, window_limit) = (i64::from(s.standing_per_project), i64::from(s.standing_per_project_window));
    let cutoff = crate::policy::rate_now(conn, now).map(|n| n.saturating_sub(crate::policy::ms(s.standing_window)));
    let live: rusqlite::Result<(i64, i64, i64)> = conn.query_row(
        "SELECT coalesce(sum(n), 0), count(*), coalesce(sum(n >= ?1), 0) FROM
           (SELECT count(*) AS n FROM memory INDEXED BY standing_order WHERE standing = 1 AND state = 'active' GROUP BY project_id)",
        [limit],
        |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
    );
    let windowed = cutoff.and_then(|cutoff| {
        conn.query_row(
            "SELECT count(*) FROM (SELECT project_id FROM standing_event INDEXED BY standing_rate WHERE kind IN ('added', 'restored') AND at_ms > ?1 GROUP BY project_id HAVING count(*) >= ?2)",
            [cutoff, window_limit],
            |x| x.get::<_, i64>(0),
        )
    });
    let session = match s.standing_per_session {
        Cap::Off => Ok(("no per-session promotion limit".to_string(), false)),
        Cap::Invalid => Ok(("limits.standing_per_session is invalid, so promotions to standing are blocked".to_string(), true)),
        Cap::Limit(l) => conn
            .query_row("SELECT count(*) FROM session WHERE standing_promotions >= ?1", [i64::from(l)], |x| x.get::<_, i64>(0))
            .map(|n| (format!("{n} session(s) at limits.standing_per_session ({l} promotions)"), n > 0)),
    };
    if let (Ok((rows, projects, full)), Ok(busy), Ok((session, session_full))) = (live, windowed, session) {
        let stopped = if s.standing_policy_invalid { "; a standing limit setting is invalid, so promotions to standing and restores of retired standing decisions are blocked (edits of live standing decisions are not)" } else { "" };
        if rows > 0 || busy > 0 || session_full || !stopped.is_empty() {
            let text = format!(
                "{rows} live in {projects} project(s); {full} at limits.standing_per_project ({limit}); {busy} at limits.standing_per_project_window ({window_limit} new or restored in the window); {session}{stopped}"
            );
            if full + busy > 0 || session_full || !stopped.is_empty() {
                r.warn("standing decisions", text);
            } else {
                r.ok("standing decisions", text);
            }
        }
    }
    let by_kind: rusqlite::Result<Vec<(String, i64)>> = conn
        .prepare(
            "SELECT f.kind, count(DISTINCT f.memory_id) FROM decision_flag f JOIN memory m ON m.id = f.memory_id
             WHERE m.standing = 1 AND m.state = 'active' GROUP BY f.kind ORDER BY f.kind",
        )
        .and_then(|mut st| st.query_map([], |x| Ok((x.get(0)?, x.get(1)?)))?.collect());
    let rows: rusqlite::Result<i64> = conn.query_row(
        "SELECT count(DISTINCT f.memory_id) FROM decision_flag f JOIN memory m ON m.id = f.memory_id WHERE m.standing = 1 AND m.state = 'active'",
        [],
        |x| x.get(0),
    );
    // one example per decision and kind, from one deterministic flag row: the earliest (time, worktree) of that kind, so a drift's date and
    // path belong together; the detail is read for a drift only (a conflict's is a digest of the user's words)
    type Example = (i64, String, i64, Option<String>);
    let examples: rusqlite::Result<Vec<Example>> = conn
        .prepare(
            "SELECT f.memory_id, f.kind, f.at_ms, CASE WHEN f.kind = 'drift' THEN f.detail END
             FROM decision_flag f JOIN memory m ON m.id = f.memory_id
             WHERE m.standing = 1 AND m.state = 'active'
               AND f.worktree_id = (SELECT g.worktree_id FROM decision_flag g WHERE g.memory_id = f.memory_id AND g.kind = f.kind ORDER BY g.at_ms, g.worktree_id LIMIT 1)
             ORDER BY f.at_ms, f.memory_id, f.kind LIMIT ?1",
        )
        .and_then(|mut st| st.query_map([CAP as i64], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?)))?.collect());
    if let (Ok(kinds), Ok(examples), Ok(rows)) = (by_kind, examples, rows)
        && rows > 0
    {
        // examples are (decision, kind) pairs, so the pairs are what the omitted count is taken from
        let pairs: i64 = kinds.iter().map(|k| k.1).sum();
        let reasons = kinds.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ");
        let named: Vec<String> = examples
            .iter()
            .map(|(id, kind, at, path)| match path {
                Some(p) => format!("{id} ({kind} since {}, {p})", zone.date(*at)),
                None => format!("{id} ({kind} since {})", zone.date(*at)),
            })
            .collect();
        let more = if (named.len() as i64) < pairs { format!("; +{} more flags", pairs - named.len() as i64) } else { String::new() };
        r.warn(
            "standing decisions",
            format!("{rows} flagged to re-verify; by reason: {reasons}; re-verify each with decision_upsert (only a verified user withdrawal retires a standing decision), then open one with `membaton show <id>` in its project. {}{more}", named.join(", ")),
        );
    }
}

/// The delivery ledger of the last 7 days (0004 section 3); nothing before the daemon migrated the database.
fn delivery(conn: &rusqlite::Connection, now: i64, zone: &Zone, r: &mut Report) {
    let week = now - crate::delivery::KEEP;
    let rows: rusqlite::Result<Vec<(String, bool, i64)>> = conn
        .prepare("SELECT state, transcript_path IS NOT NULL, count(*) FROM delivery WHERE served_ms >= ?1 GROUP BY 1, 2")
        .and_then(|mut st| st.query_map([week], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect());
    let Ok(rows) = rows else { return };
    let count = |f: &dyn Fn(&str, bool) -> bool| rows.iter().filter(|(s, p, _)| f(s, *p)).map(|r| r.2).sum::<i64>();
    let served = count(&|_, _| true);
    let [d, m, l, u, p, a] = ["delivered", "missed", "lost", "unverifiable", "unchecked", "abandoned"].map(|s| count(&|x, _| x == s));
    let missing = count(&|x, path| x == "unverifiable" && path);
    let n = |cond: &str, at: i64| conn.query_row(&format!("SELECT count(*) FROM delivery WHERE served_ms >= ?1 AND {cond}"), [week, at], |row| row.get::<_, i64>(0));
    r.ok("delivery", format!("{served} served, {d} delivered, {m} missed, {l} lost, {u} unverifiable ({missing} with a missing file), {p} unchecked, {a} abandoned. A retry after partial output may repeat memory."));
    if l > 0
        && let Ok((host, at)) = conn.query_row("SELECT host, served_ms FROM delivery WHERE state='lost' ORDER BY served_ms DESC LIMIT 1", [], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
    {
        r.warn("delivery", format!("{l} injection(s) did not reach their session after being sent again; the newest: {host} at {}", zone.at(at)));
    }
    if missing > 0 {
        r.warn("delivery", format!("{missing} check(s) found the session's transcript file missing or unreadable"));
    }
    if n("state='missed' AND served_ms < ?2", now - crate::policy::DAY).unwrap_or(0) > 0 {
        r.warn("delivery", "a missed injection of an active session is older than 24 hours: it waits to be sent again");
    }
    let stale = n("state='pending' AND due_ms < ?2", now - 10 * 60_000).unwrap_or(0);
    if stale > 0 {
        r.warn("delivery", format!("{stale} injection(s) due over 10 minutes ago are still unchecked: is the daemon running?"));
    }
}

/// The starts of the last 7 days that carried no handoff document, per host and closed code (injection.md, handoff_none codes):
/// event counts of `metrics` rows, not a success rate; a host or code with none is not listed.
fn outcomes(conn: &rusqlite::Connection, now: i64, s: &settings::Settings, r: &mut Report) {
    let week = now - crate::delivery::KEEP;
    let rows: rusqlite::Result<Vec<(String, String, i64)>> = conn
        .prepare("SELECT host, point, count(*) FROM metrics WHERE at_ms >= ?1 AND point LIKE 'handoff_none:%' GROUP BY 1, 2")
        .and_then(|mut st| st.query_map([week], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect());
    let Ok(rows) = rows else { return };
    let per_host = |host: &str| -> String {
        let parts: Vec<String> = crate::inject::NONE_CODES
            .iter()
            .filter_map(|code| rows.iter().find(|(h, p, _)| h == host && p.strip_prefix(crate::inject::NONE_POINT) == Some(code)).map(|(_, _, n)| format!("{code} {n}")))
            .collect();
        if parts.is_empty() { format!("{host}: none") } else { format!("{host}: {}", parts.join(", ")) }
    };
    r.ok("injection", format!("starts that carried no handoff document in the last 7 days (event counts, not a success rate): {}; {}", per_host("claude"), per_host("codex")));
    // the starts that had to withhold recent turns of other sessions (injection.md, Recent turns at a switch): shown only when any happened
    let withheld: rusqlite::Result<Vec<(String, String, i64)>> = conn
        .prepare("SELECT host, point, count(*) FROM metrics WHERE at_ms >= ?1 AND point LIKE 'recent_withheld:%' GROUP BY 1, 2")
        .and_then(|mut st| st.query_map([week], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect());
    if let Ok(rows) = &withheld
        && !rows.is_empty()
    {
        let per_host = |host: &str| -> String {
            // rows written before 0048 carry the one code `unjudged`
            let parts: Vec<String> = std::iter::once(&"unjudged")
                .chain(crate::recent::WITHHELD_CODES.iter())
                .filter_map(|code| rows.iter().find(|(h, p, _)| h == host && p.strip_prefix(crate::recent::WITHHELD_POINT) == Some(*code)).map(|(_, _, n)| format!("{code} {n}")))
                .collect();
            if parts.is_empty() { format!("{host}: none") } else { format!("{host}: {}", parts.join(", ")) }
        };
        r.ok("injection", format!("starts that withheld recent turns of other sessions in the last 7 days (event counts): {}; {}", per_host("claude"), per_host("codex")));
    }
    if !s.metrics_enabled {
        r.warn("injection", "metrics.enabled is off: no outcome code is recorded, so the counts above stop growing");
    }
}

/// One `mcp` line per host from `mcp_era_<host>` (0013 spec section 5), chosen by `has_initialize()` (10.1), each followed
/// by the host's newest refused version, if any (10.3); a stored value or a refusal cause is never printed raw.
fn mcp_eras(c: &Ctx, conn: Option<&rusqlite::Connection>, zone: &Zone, r: &mut Report) {
    let log = log_tail(c);
    let week_ago = crate::hooklog::line(auth::now_ms() - 7 * 86_400_000, "", "", "");
    let list = crate::mcp::supported().iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", ");
    for (key, host, name) in [("mcp_era_claude", "claude", "Claude Code"), ("mcp_era_codex", "codex", "Codex")] {
        let stored = conn.and_then(|c| meta(c, key));
        let era = stored
            .as_deref()
            .and_then(|v| v.split_once(' '))
            .filter(|(v, t)| crate::mcp::is_supported(v) && !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|(v, t)| Some((v, zone.date(t.parse().ok()?))));
        match era {
            None => r.ok("mcp", format!("{name}: no MemBaton tool call observed yet")),
            Some((v, d)) if !crate::mcp::protocol_version(v).has_initialize() => {
                r.ok("mcp", format!("{name}'s last observed MemBaton tool call used MCP {v} (recorded {d})"))
            }
            Some((v, d)) if name == "Codex" => r.warn(
                "mcp",
                format!(
                    "Codex's last observed MemBaton tool call used MCP {v} (recorded {d}). Possible causes: Codex's mcp_connection_sharing feature is off (in your Codex config or by a Codex default), the session reused an older connection, or another Codex fallback condition (such as Windows process containment). MemBaton works on both. If sharing is off, you may run `codex features enable mcp_connection_sharing` and start a new Codex session; for the other causes that may not change the version. MemBaton changes no Codex setting."
                ),
            ),
            Some((v, d)) => r.warn("mcp", format!("{name}'s last observed MemBaton tool call used MCP {v} (recorded {d}), a version Claude Code did not use with MemBaton in its checks; MemBaton works on both.")),
        }
        let tag = format!(" {host} mcp-refused ");
        let Some(l) = log.lines().rev().find(|l| l.contains(&tag) && *l >= week_ago.as_str()) else { continue };
        // the date shown is the logged instant (the line's UTC timestamp) in the current zone; the version in the cause is a protocol revision date, never converted
        let Some(date) = l.get(..20).and_then(crate::localtime::log_instant).map(|t| zone.date(t)) else { continue };
        let cause = l.split_once(&tag).map_or("", |(_, c)| c.trim());
        let v = crate::mcp::refusal_cause(cause);
        let newest = crate::mcp::supported().last().map_or("", |s| s.as_str());
        if v == "not-a-date" {
            r.warn("mcp", format!("{name} asked for an MCP version that is not a date on {date}."));
        } else if v > newest {
            r.warn("mcp", format!("{name} asked for MCP {v} on {date}, which this MemBaton does not support (it serves {list}; the host may have retried with one); a MemBaton release built for it adds it, so run `membaton update` later."));
        } else {
            r.warn("mcp", format!("{name} asked for MCP {v} on {date}, a version this MemBaton does not serve (it serves {list})."));
        }
    }
}

fn meta(conn: &rusqlite::Connection, k: &str) -> Option<String> {
    conn.query_row("SELECT v FROM meta WHERE k=?1", [k], |row| row.get(0)).ok()
}

fn summarizer(c: &Ctx, s: &settings::Settings, r: &mut Report) {
    let sm = &s.summarizer;
    match &sm.backends {
        Err(_) => {} // reported with the settings errors
        Ok(l) if l.is_empty() => r.warn("summarizer", "no backend is listed, so nothing is captured while the list is empty; run `membaton summarizer detect`"),
        Ok(l) => r.ok("summarizer", l.iter().map(|b| format!("{b} ({})", sm.model(b))).collect::<Vec<_>>().join(", ")),
    }
    // 0023 section 2: a removed `daily_calls` of 0 or an invalid value still stops every call
    if sm.leftover_daily_stop && sm.backends.as_ref().is_ok_and(|l| !l.is_empty()) {
        r.error("summarizer", crate::summarizer::wait::LEFTOVER_TEXT);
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

/// Causes in the recent `hook.log`: the MCP relay's last failure, unbound Claude sessions and
/// transcripts of unknown format.
/// The last 256 KB of `hook.log`, read as lossy UTF-8 (the log is bounded by rotation, but read only its end).
fn log_tail(c: &Ctx) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let mut bytes = Vec::new();
    if let Ok(mut f) = std::fs::File::open(c.home.dir.join("logs").join("hook.log")) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(256 * 1024)));
        let _ = f.read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn log_items(c: &Ctx, r: &mut Report) {
    let text = log_tail(c);
    let lines: Vec<&str> = text.lines().rev().take(500).collect();
    let week_ago = crate::hooklog::line(auth::now_ms() - 7 * 86_400_000, "", "", "");
    if let Some(l) = lines.iter().find(|l| l.contains(" mcp-relay ") && **l >= week_ago.as_str()) {
        let cause = l.splitn(4, ' ').nth(3).unwrap_or("");
        r.warn("MCP relay", format!("the last relay failure: {cause}"));
    }
    let unbound = lines.iter().filter(|l| l.contains("no Claude host process") && **l >= week_ago.as_str()).count();
    if unbound > 0 {
        r.warn("sessions", format!("{unbound} Claude hook(s) in the recent log found no host process, so their sessions are not bound"));
    }
    // 0017 spec 8: failed quote checks of the last 7 days by their fixed code, as the bounded tail counts them (`<time> <host> quote <code>`)
    let quotes: Vec<String> = crate::evidence::CODES
        .iter()
        .filter_map(|code| {
            let n = lines.iter().filter(|l| **l >= week_ago.as_str() && { let mut f = l.splitn(4, ' ').skip(2); f.next() == Some("quote") && f.next() == Some(code) }).count();
            (n > 0).then(|| format!("{code} {n}"))
        })
        .collect();
    if !quotes.is_empty() {
        r.warn("standing decisions", format!("quote checks failed in the recent log: {}", quotes.join(", ")));
    }
    let unknown: Vec<&&str> = lines.iter().filter(|l| crate::summarizer::consumed_unknown_entry(l)).collect();
    if !unknown.is_empty() {
        // a lineage record that is not whole may hold the only link to a session with memory off (U248)
        let lineage = format!("{}derived-from ", crate::summarizer::CONSUMED_UNKNOWN);
        let off = if unknown.iter().any(|l| l.contains(&lineage)) { " A session that continues one with memory off may have stayed on." } else { "" };
        r.warn("summarizer", format!("The parser consumed unknown records without stopping summaries. Recent format_unknown entries (one per session, label and reason) = {}.{off}", unknown.len()));
    }
}
