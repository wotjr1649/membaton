//! The home files (0003 spec section 6a, U54): `README.md` and `settings.example.json`, written by setup and
//! `update`, only when their content differs; `.env`, created by setup only when absent. MemBaton never reads the first two and never writes into an
//! existing `.env`.

use crate::{ensure, upgrade};
use serde_json::json;
use std::path::Path;

pub const README: &str = "\
# MemBaton home

This folder holds MemBaton's data for Claude Code and Codex. MemBaton rewrites this README and
settings.example.json at each `membaton setup` and `membaton update`; do not edit them.

- `settings.json`: your settings; only the keys you change. `membaton setup` stores `daemon.port` and
  `membaton summarizer test` stores executable paths; nothing else writes it.
- `settings.example.json`: every setting at its default (`null` where there is none), for reference. MemBaton
  never reads it.
- `.env`: the summarizer's keys (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN`), one
  `NAME=value` per line. `membaton setup` creates it once, with comment lines only and access for your account
  only; MemBaton never writes into it.
- `token`: the secret the hooks, the MCP relay and the daemon share. Created by setup or the first hook;
  never share it.
- `membaton.db` (with `-wal` and `-shm`): the memory database. Written by the daemon.
- `daemon.lock`, `upgrade.lock`: held by the running daemon and by setup, `update`, the upgrader and
  uninstall.
- `logs/`: `hook.log` and the daemon's logs; `membaton doctor` reads them.
- `state/`: the setup record, update and start records, and the summarizer's working folders. Written by
  MemBaton.
- `bin/`: only from MemBaton 0.1.x (header helper copies); setup and `update` delete it.

The program itself is `%LOCALAPPDATA%\\membaton\\bin\\membaton.exe`, updated by `membaton update` and at
session start.

To remove MemBaton: close Claude Code and Codex, then run `membaton uninstall`. It removes the program, the
plugins, the autostart entry and the Path entry, and keeps this folder. `membaton uninstall --purge` also
deletes this folder for good, after its own question: the memory database, the token, the keys in .env and
the logs.
";

/// Every key of settings.md's table at its default, nested; `null` where there is none.
pub fn example() -> serde_json::Value {
    json!({
        "retention": {"checkpoint": "30d", "decision": "90d", "grace": "7d", "standing_grace": "90d", "backup": "30d", "task_idle": "7d"},
        "inject": {
            "session_start": {"max_tokens": 1200, "decisions": 15, "other_worktrees": 3},
            "prompt_delta": {"max_items": 3},
            "stale": {"reverify_after": "60d", "promote_before_expiry": "14d", "standing_review_after": "180d", "handoff_before_expiry": "7d"}
        },
        // the caps default to unlimited (null); an explicit number is a limit. The standing project cap is 30 and never unlimited
        "limits": {
            "decisions_per_project": null, "checkpoints_per_worktree": null, "warn_checkpoints_per_worktree": 10000, "warn_decisions_per_project": 1000, "warn_database_mib": 512,
            "standing_per_project": 30, "standing_per_session": null, "standing_per_project_window": 30, "standing_window": "24h",
            "standing_quote_text_max": 2000, "standing_repeat_sessions": 2, "standing_repeat_gap": "24h"
        },
        "daemon": {"port": null},
        "git": {"path": null},
        "metrics": {"enabled": true},
        "summarizer": {
            "backends": [],
            "cross_vendor": false,
            "codex": {"model": "gpt-6-luna", "effort": "low"},
            "claude": {"model": "haiku"},
            "anthropic": {"model": "claude-haiku-5-5", "effort": "low"},
            "openai": {"model": "gpt-6-luna", "effort": "low"},
            "idle_minutes": 5,
            "daily_calls": null,
            "timeout_seconds": 120,
            "session_calls_per_hour": 20,
            "breaker_failures": 3,
            "breaker_first_minutes": 5,
            "breaker_second_minutes": 15,
            "breaker_later_minutes": 60,
            "stuck_retry_minutes": 360,
            "limit_retry_minutes": 60,
            "open_turn_chars": 10000,
            "open_turn_interval_minutes": 10,
            "open_turn_cap_percent": 80,
            "skip_after": "24h",
            "codex_path": null,
            "claude_path": null
        }
    })
}

pub const ENV: &str = "\
# MemBaton's summarizer keys (membaton summarizer detect explains which backend needs which).
# To set one, remove its leading \"# \" and add the value after \"=\". MemBaton never writes into this file.
# ANTHROPIC_API_KEY=
# OPENAI_API_KEY=
# CLAUDE_CODE_OAUTH_TOKEN=
";

/// The two files whose content in `home` differs from what MemBaton writes, with that content.
pub fn pending(home: &Path) -> Vec<(&'static str, String)> {
    let example = serde_json::to_string_pretty(&example()).unwrap_or_default() + "\n";
    [("README.md", README.to_string()), ("settings.example.json", example)].into_iter().filter(|(name, body)| std::fs::read(home.join(name)).ok().as_deref() != Some(body.as_bytes())).collect()
}

/// `README.md` and `settings.example.json`, each by temporary file and rename, only when its content differs; the names
/// written.
pub fn write(home: &Path) -> Result<Vec<&'static str>, String> {
    let mut written = Vec::new();
    for (name, body) in pending(home) {
        let path = home.join(name);
        std::fs::create_dir_all(home).and_then(|()| upgrade::write_atomic(&path, body.as_bytes())).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        written.push(name);
    }
    Ok(written)
}

/// `.env` with comment lines only and a user-only ACL, when absent; false when it existed (left as it is).
pub fn create_env(home: &Path) -> Result<bool, String> {
    let path = home.join(".env");
    match ensure::create_private(&path, ENV.as_bytes()) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(format!("cannot create {}: {e}", path.display())),
    }
}
