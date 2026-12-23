//! Plugin folders (0003 spec sections 2 to 4): fixed hook lines and MCP entry, no user data.

use crate::common;

use membaton::release;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin")
}

fn read(rel: &str) -> Vec<u8> {
    std::fs::read(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn json_of(rel: &str) -> Value {
    serde_json::from_slice(&read(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() { files(&p, out) } else { out.push(p) }
    }
}

const CLAUDE_EXE: &str = r#"m="$LOCALAPPDATA/membaton/bin/membaton.exe"; if [ -f "$m" ]; then "$m" hook claude "#;
const CODEX_EXE: &str = r#"$m = "$env:LOCALAPPDATA\membaton\bin\membaton.exe"; try { if (Test-Path -LiteralPath $m) { & $m hook codex "#;

fn claude(event: &str, timeout: u64) -> Value {
    json!([{"hooks": [{"type": "command", "command": format!("{CLAUDE_EXE}{event} || true; fi"), "timeout": timeout}]}])
}

fn codex(event: &str, timeout: u64) -> Value {
    let line = format!("{CODEX_EXE}{event} }} }} catch {{}}; exit 0");
    json!([{"hooks": [{"type": "command", "command": line, "commandWindows": line, "timeout": timeout}]}])
}

#[test]
fn manifests_carry_the_crate_version() {
    for m in ["claude/.claude-plugin/plugin.json", "codex/.codex-plugin/plugin.json"] {
        let v = json_of(m);
        assert_eq!(v["name"], "membaton", "{m}");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"), "{m}");
        assert!(v.get("hooks").is_none() && v.get("mcpServers").is_none(), "{m}: no hooks or MCP key");
    }
}

#[test]
fn copies_are_equal_byte_for_byte_and_release_json_is_valid() {
    for f in ["release.json", "scripts/install.ps1"] {
        assert_eq!(read(&format!("claude/{f}")), read(&format!("codex/{f}")), "{f}");
    }
    release::parse(&read("claude/release.json")).unwrap();
}

#[test]
fn claude_hooks_are_the_spec_lines() {
    let start = format!(
        "{CLAUDE_EXE}session-start || true; elif r=\"$(printenv CLAUDE_PLUGIN_ROOT)\" && [ -n \"$r\" ]; then powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"$r/scripts/install.ps1\" || true; fi"
    );
    let want = json!({"hooks": {
        "SessionStart": [{"matcher": "startup|resume|clear|compact|fork", "hooks": [{"type": "command", "command": start, "timeout": 10}]}],
        "UserPromptSubmit": claude("prompt", 5),
        "Stop": claude("stop", 5),
        "StopFailure": claude("stop", 5),
        "PostToolUse": [{"matcher": "AskUserQuestion", "hooks": claude("answer", 5)[0]["hooks"]}],
    }});
    assert_eq!(json_of("claude/hooks/hooks.json"), want);
}

#[test]
fn codex_hooks_are_the_spec_lines() {
    let start = format!(
        "{CODEX_EXE}session-start }} elseif ($env:PLUGIN_ROOT) {{ powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"$env:PLUGIN_ROOT\\scripts\\install.ps1\" }} }} catch {{}}; exit 0"
    );
    let want = json!({"hooks": {
        "SessionStart": [{"hooks": [{"type": "command", "command": start, "commandWindows": start, "timeout": 10}]}],
        "UserPromptSubmit": codex("prompt", 5),
        "Stop": codex("stop", 5),
        "Interrupt": codex("stop", 3),
    }});
    assert_eq!(json_of("codex/hooks/hooks.json"), want);
}

/// The spec's relay line (0003 spec section 4, U53) for a host.
fn relay_line(host: &str) -> String {
    format!(r"cd /d !LOCALAPPDATA!\membaton\bin && .\membaton.exe mcp-relay --host {host}")
}

#[test]
fn mcp_entries_are_the_spec_relay_lines() {
    for host in ["claude", "codex"] {
        let mut want = json!({"mcpServers": {"membaton": {"command": "cmd.exe", "args": ["/d", "/v:on", "/c", relay_line(host)]}}});
        if host == "codex" {
            // Codex asks before each plugin tool call unless the entry declares this (U57)
            want["mcpServers"]["membaton"]["default_tools_approval_mode"] = json!("approve");
        }
        assert_eq!(json_of(&format!("{host}/.mcp.json")), want, "{host}");
    }
}

/// A fake `membaton.exe` (this test binary) under a `LOCALAPPDATA` with a space and Hangul, and one with characters
/// cmd treats as syntax: the line run as `cmd.exe /d /v:on /c` must start it.
#[test]
fn the_relay_line_starts_the_exe_under_any_localappdata() {
    let t = common::TempDir::new("mcp-line");
    let exe = std::env::current_exe().unwrap();
    for (i, name) in ["a b 한글", "x & ( ) ^ ' $ % ; ! y"].into_iter().enumerate() {
        let las = t.path().join(format!("{i}{name}"));
        let bin = las.join("membaton").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // the test binary prints its test list for `--list`; the line's arguments follow as a filter
        std::fs::copy(&exe, bin.join("membaton.exe")).unwrap();
        let line = relay_line("claude").replace("mcp-relay --host claude", "--list --exact no_such_test");
        let out = std::process::Command::new("cmd.exe").args(["/d", "/v:on", "/c", &line]).env("LOCALAPPDATA", &las).current_dir(t.path()).output().unwrap();
        assert!(out.status.success(), "{name}: {out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("0 tests"), "{name}: {out:?}");
    }
}

#[test]
fn no_plugin_file_holds_user_data_a_root_variable_or_another_port() {
    let mut all = Vec::new();
    files(&root(), &mut all);
    assert_eq!(all.len(), 10, "{all:?}");
    let user = std::env::var("USERNAME").unwrap_or_default();
    for p in all {
        let text = String::from_utf8(std::fs::read(&p).unwrap()).unwrap();
        let lower = text.to_lowercase();
        assert!(!text.contains("$CLAUDE_PLUGIN_ROOT") && !text.contains("${CLAUDE_PLUGIN_ROOT}"), "{p:?}");
        let b = text.as_bytes();
        // A drive letter standing alone (not the end of a URL scheme such as "https:/").
        let drive = b.windows(4).any(|w| !w[0].is_ascii_alphanumeric() && w[1].is_ascii_alphabetic() && w[2] == b':' && (w[3] == b'\\' || w[3] == b'/'));
        assert!(!drive, "{p:?}: drive path");
        assert!(!lower.contains("\\users\\") && !lower.contains("/users/"), "{p:?}: user folder");
        if user.len() > 2 {
            assert!(!lower.contains(&user.to_lowercase()), "{p:?}: user name");
        }
        // the relay reads the port from the home; no plugin file names one, nor a test home
        assert!(!text.contains("127.0.0.1") && !lower.contains("localhost") && !text.contains("--home"), "{p:?}: port or home");
    }
}
