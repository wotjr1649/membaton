# Daemon

The contract for the MemBaton daemon process: what runs, how it is found, started, replaced and stopped, and what environment it gets.

```
Claude Code ─ plugin MCP (Streamable HTTP) ─┐
Codex ─────── MCP (Streamable HTTP) ────────┼──▶ membaton.exe daemon (127.0.0.1:<port>) ──▶ ~/.membaton/membaton.db
command hooks of both hosts ────────────────┘       Tokio + axum + rmcp           SQLite WAL + FTS5
  membaton.exe hook <claude|codex> <session-start|prompt|stop>  (short-lived, ensures the daemon, calls /hook/*)
daemon summarizer (background) ──▶ codex app-server | claude -p | curl.exe to the Anthropic or OpenAI API
```

- There is one resident process, the daemon. More sessions do not add resident processes. Hooks and the header helper run briefly and exit.
- Only the daemon writes to the DB. A single writer handles writes in short transactions.
- Coding continues when the daemon is down. A hook passes the failure through (exit code 0), and the next hook starts the daemon again.
- The summarizer ([summarizer-runs.md](summarizer-runs.md)) runs in the daemon in the background, never in a hook's or MCP request's path.

## Daemon lifetime

| Item | Contract |
| --- | --- |
| Single instance | Exclusive `LockFileEx` lock on one byte at offset 4096 of `~/.membaton/daemon.lock`. The daemon truncates the file and then writes `<pid>\n<port>\n` in ASCII from offset 0 in one write (a reader treats content that does not end in a newline, is empty, or is complete but malformed as a daemon still starting and retries), outside the locked byte, so other processes can read them while the lock is held; `ensure`, setup and doctor test the lock on the same byte and trust the pid and port only while that test fails (a free lock means they are stale). Readers request fewer than 4,096 bytes, so a read never overlaps the locked byte |
| Ensure (`ensure`) | Every hook and header helper performs it first. If the `/health` proof ([network-auth.md](network-auth.md)) is correct, it is done. If a response arrives with a wrong proof, it does not start a daemon and ends. This happens when another process uses the port, or when the token file changed after the daemon started. `ensure` does not create a new token file while `daemon.lock` is held (daemon running). If there is no response, it starts its own executable (`current_exe`) as the daemon with `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB | CREATE_NO_WINDOW` and sets the standard handles to NUL. If breakaway is refused, it does not start the daemon (a daemon started that way dies with the host on host exit; confirmed). session-start and the Claude header helper wait up to 3 seconds, and the Codex header helper up to 8 seconds, polling `/health` every 100 milliseconds; prompt and stop do not wait. The Codex header helper runs in a job that refuses breakaway (confirmed; Codex source), so on Codex only the hooks can start the daemon; the helper only waits. Codex runs the helper 2.3-5.2 seconds before SessionStart (measured) and stops it after 10 seconds. Codex builds the first turn's tool list after the SessionStart hook finishes, and that list includes a server that connects within 1 second (`mcp_optional_startup_grace_ms` default); with the 8-second wait the first turn had the tools in 3 of 3 cold-start runs (measured). That session is left without MemBaton tools if the helper's wait ends before the daemon answers (the gap plus the daemon's start time over 8 seconds) |
| Version | `/health` returns `version` and `api`; the level is 2 since the hook's ack carries `shown` rows ([hosts.md](hosts.md)). If `api` differs from the executable's, `ensure` starts a new daemon after an authenticated `/admin/shutdown`; the Codex helper copy never does ([network-auth.md](network-auth.md)) |
| Shutdown | `membaton daemon stop`. No idle shutdown. `daemon stop` and `daemon status` retry for up to 3 seconds while the daemon is still starting and print `not running` (exit 0) when there is no daemon. They check the `/health` proof before sending the master token |
| Schema | Forward-only migrations on `meta.schema_version`. One backup by `VACUUM INTO` is made before a migration |
| Process environment | `ensure` starts the daemon with a minimal environment. The user folders (`USERPROFILE`, `LOCALAPPDATA`, `APPDATA`, `TEMP`) are obtained through the Known Folder API, not from the host environment, and put in; `SystemRoot` and `windir` are obtained with `GetWindowsDirectoryW`; `PATH` holds only `%SystemRoot%\System32`. Hooks, the header helper and the CLI also locate `~/.membaton` through Known Folders. The git path is `cmd\git.exe` under `HKLM\SOFTWARE\GitForWindows\InstallPath`, otherwise the setting `git.path` (file only). This is so that one project's environment cannot change another project's git execution or data location. Summarizer child processes ([summarizer-backends.md](summarizer-backends.md)) get the same minimal environment, plus `CLAUDE_CODE_OAUTH_TOKEN` from `.env` for the `claude` backend |
| Notice markers | A hook that shows a notice once per session remembers it with a marker file `~/.membaton/state/<prefix><first 16 characters of SHA-256(host|session_id)>`: `notice-` for the start-failure notice, `proxy-` for the proxy notice ([network-auth.md](network-auth.md)). When it writes a marker, it deletes markers of both kinds older than 7 days |

- shortcut: The executable is a single console-subsystem binary.
