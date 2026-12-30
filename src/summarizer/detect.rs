//! `membaton summarizer detect` (0002 section 6): what each backend needs, whether it is ready, and a suggested
//! `summarizer.backends`. It changes nothing: it writes no file, setting, `meta` row or link, starts no process,
//! makes no network connection and needs no daemon. In the user's Codex home it only asks whether a file exists,
//! without opening it; the user's Claude folder plays no part (U38). From MemBaton's home it reads `settings.json`
//! and the key names in `.env`.

use super::api::Api;
use super::{backend, claude, codex};
use crate::settings;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Developer Mode: `AllowDevelopmentWithoutDevLicense` under `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock`
/// is not 0 (read only, 64-bit view).
pub fn developer_mode() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_SUBKEY_WOW6464KEY, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, name) = (wide("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModelUnlock"), wide("AllowDevelopmentWithoutDevLicense"));
    let (mut v, mut n) = (0u32, 4u32);
    // SAFETY: one DWORD read into a u32 of the size passed.
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY, std::ptr::null_mut(), (&raw mut v).cast(), &mut n) == 0 && v != 0 }
}

/// The state of a login link in MemBaton's home, read without following it.
pub fn link_state(link: &Path, target: &Path) -> &'static str {
    if codex::is_link_to(link, target) {
        "a link to that file"
    } else if std::fs::symlink_metadata(link).is_err() {
        "missing"
    } else {
        "something else"
    }
}

/// The executable: the setting when set, else the `summarizer test` lookup on `PATH`.
fn exe_line(setting: Option<&str>, found: Option<PathBuf>, key: &str) -> (bool, String) {
    match (setting, found) {
        (Some(p), _) if Path::new(p).is_file() => (true, format!("  executable: {p} ({key})")),
        (Some(p), _) => (false, format!("  executable: {p} ({key}) does not exist")),
        (None, Some(p)) => (true, format!("  executable: {} (found on PATH; `membaton summarizer test` stores it)", p.display())),
        (None, None) => (false, format!("  executable: none on PATH, and {key} is not set")),
    }
}

/// The report. `can_link`: this terminal is elevated or Developer Mode is on.
pub fn report(home: &Path, user_codex_home: &Path, path_var: Option<&OsStr>, can_link: bool) -> String {
    let s = settings::load(home, &|_| None).settings.summarizer;
    let keys = backend::read_env(home);
    let has = |name: &str| keys.get(name).is_some();
    let yes = |b: bool| if b { "yes" } else { "no" };
    let mut out = Vec::new();
    let mut ready = Vec::new();

    out.push("codex:".to_string());
    let (exe, line) = exe_line(s.codex_path.as_deref(), codex::find_codex(path_var), "summarizer.codex_path");
    out.push(line);
    let auth = user_codex_home.join("auth.json");
    if codex::exists_unopened(&auth) {
        out.push(format!("  {} exists", auth.display()));
    } else {
        out.push(format!("  {} does not exist: the backend would run in {} if Codex is logged in another way", auth.display(), user_codex_home.display()));
    }
    out.push(format!("  MemBaton's auth.json link: {}", link_state(&codex::codex_home(home).join("auth.json"), &auth)));
    out.push(format!("  ready: {} (detect cannot see a Codex login held outside auth.json; `membaton summarizer test` confirms it)", yes(exe)));
    if exe {
        ready.push("codex");
    }

    out.push("claude:".to_string());
    let (exe, line) = exe_line(s.claude_path.as_deref(), claude::find_claude(path_var), "summarizer.claude_path");
    out.push(line);
    // the token is the only Claude login (U38)
    let token = has("CLAUDE_CODE_OAUTH_TOKEN");
    if token {
        out.push("  .env names CLAUDE_CODE_OAUTH_TOKEN: yes".into());
    } else {
        out.push("  .env names CLAUDE_CODE_OAUTH_TOKEN: no; run `claude setup-token` and add CLAUDE_CODE_OAUTH_TOKEN to .env".into());
    }
    let claude_ready = exe && token;
    out.push(format!("  ready: {}", yes(claude_ready)));
    if claude_ready {
        ready.push("claude");
    }

    for (b, key) in [("anthropic", "ANTHROPIC_API_KEY"), ("openai", "OPENAI_API_KEY")] {
        out.push(format!("{b}:"));
        out.push(format!("  .env names {key}: {}", yes(has(key))));
        out.push(format!("  ready: {}", yes(has(key))));
        if has(key) {
            ready.push(b);
        }
    }

    out.push(format!(
        "This terminal {} create symbolic links (it must be elevated, or Developer Mode must be on).",
        if can_link { "can" } else { "cannot" }
    ));
    match &s.backends {
        Ok(l) => out.push(format!("summarizer.backends: {}", serde_json::to_string(l).unwrap_or_default())),
        Err(reason) => out.push(format!("summarizer.backends is invalid: {reason}")),
    }
    // per vendor, its ready backends with the plan backend first
    let lists: Vec<Vec<&str>> = [["claude", "anthropic"], ["codex", "openai"]].iter().map(|v| v.iter().copied().filter(|b| ready.contains(b)).collect::<Vec<_>>()).filter(|v| !v.is_empty()).collect();
    if lists.is_empty() {
        out.push("No backend is ready yet.".into());
    }
    for l in &lists {
        out.push(format!("Suggested: \"summarizer\": {{\"backends\": {}}}", serde_json::to_string(l).unwrap_or_default()));
    }
    if lists.iter().flatten().any(|b| Api::parse(b).is_some()) {
        out.push("An API backend costs money for each summary. Set a monthly limit with the vendor first: MemBaton cannot see whether there is one.".into());
    }
    if lists.len() == 2 {
        out.push("A list that combines both vendors also needs \"cross_vendor\": true.".into());
    }
    out.push("Set it in ~/.membaton/settings.json, then run `membaton summarizer test`.".into());
    out.join("\n")
}
