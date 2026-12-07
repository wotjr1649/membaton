# Daemon

The contract for the MemBaton daemon process: what runs, how it is found, started, replaced and stopped, and what environment it gets.

```
Claude Code ─ plugin MCP relay (stdio ▶ HTTP) ─┐
Codex ─────── plugin MCP relay (stdio ▶ HTTP) ─┼──▶ membaton.exe daemon (127.0.0.1:<port>) ──▶ ~/.membaton/membaton.db
command hooks of both hosts ───────────────────┘       Tokio + axum + rmcp           SQLite WAL + FTS5
  membaton.exe hook <claude|codex> <session-start|prompt|stop>  (short-lived, ensures the daemon, calls /hook/*)
daemon summarizer (background) ──▶ codex app-server | claude -p | curl.exe to the Anthropic or OpenAI API
```

- There is one resident process, the daemon. Each host session adds one MCP relay process (`mcp-relay`, about 1.5 MiB private memory), which holds no data and ends with its session ([network-auth.md](network-auth.md), MCP relay). Hooks run briefly and exit.
- Only the daemon writes to the DB. A single writer handles writes in short transactions.
- Coding continues when the daemon is down. A hook passes the failure through (exit code 0), and the next hook starts the daemon again.
- The summarizer ([summarizer-runs.md](summarizer-runs.md)) runs in the daemon in the background, never in a hook's or MCP request's path.

## Daemon lifetime

| Item | Contract |
| --- | --- |
| Single instance | Exclusive `LockFileEx` lock on one byte at offset 4096 of `~/.membaton/daemon.lock`. The daemon truncates the file and then writes `<pid>\n<port>\n` in ASCII from offset 0 in one write (a reader treats content that does not end in a newline, is empty, or is complete but malformed as a daemon still starting and retries), outside the locked byte, so other processes can read them while the lock is held; `ensure`, setup and doctor test the lock on the same byte and trust the pid and port only while that test fails (a free lock means they are stale). Readers request fewer than 4,096 bytes, so a read never overlaps the locked byte |
| Ensure (`ensure`) | Every hook performs it first (the MCP relay never starts the daemon). If the `/health` proof ([network-auth.md](network-auth.md)) is correct, it is done. If a response arrives with a wrong proof, it does not start a daemon and ends. This happens when another process uses the port, or when the token file changed after the daemon started. `ensure` does not create a new token file while `daemon.lock` is held (daemon running). If there is no response, it reads `upgrade.lock` and starts nothing while it is held (cause "an update is running"; [distribution.md](distribution.md), Update); otherwise it starts the exe `%LOCALAPPDATA%\membaton\bin\membaton.exe` (its own executable, `current_exe`, with a test home or without the exe) as the daemon with `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB | CREATE_NO_WINDOW` and sets the standard handles to NUL. If breakaway is refused, it does not start the daemon (a daemon started that way dies with the host on host exit; confirmed). session-start waits up to 3 seconds, polling `/health` every 100 milliseconds; prompt and stop do not wait. The relay answers `tools/list` itself, so a cold start has the tools on the first turn while the daemon still starts. Start storm guard: `state/starts` holds the last 10 start times, replaced atomically (temporary file and rename under `state/starts.lock`; unreadable: empty); after 5 within 10 minutes, no start until the oldest is 10 minutes old (its notice: [hosts.md](hosts.md)) |
| Version | `/health` returns `version` and `api`; the level is 2 since the hook's ack carries `shown` rows ([hosts.md](hosts.md)). On an `api` mismatch `ensure` replaces the daemon (authenticated `/admin/shutdown`, then a start) only when it runs as the exe and the daemon's `version` is older; otherwise it starts nothing, naming both versions, so the exe never replaces a newer daemon. Releases replace it through the upgrader ([distribution.md](distribution.md), Update) |
| Shutdown | `membaton daemon stop`. No idle shutdown. `daemon stop` and `daemon status` retry for up to 3 seconds while the daemon is still starting and print `not running` (exit 0) when there is no daemon. They check the `/health` proof before sending the master token |
| Schema | Forward-only migrations on `meta.schema_version`. One backup by `VACUUM INTO` is made before a migration |
| Process environment | `ensure` starts the daemon with a minimal environment. The user folders (`USERPROFILE`, `LOCALAPPDATA`, `APPDATA`, `TEMP`) are obtained through the Known Folder API, not from the host environment, and put in; `SystemRoot` and `windir` are obtained with `GetWindowsDirectoryW`; `PATH` holds only `%SystemRoot%\System32`. Hooks, the MCP relay and the CLI also locate `~/.membaton` through Known Folders. The git path is `cmd\git.exe` under `HKLM\SOFTWARE\GitForWindows\InstallPath`, otherwise the setting `git.path` (file only). This is so that one project's environment cannot change another project's git execution or data location. Summarizer child processes ([summarizer-backends.md](summarizer-backends.md)) get the same minimal environment, plus `CLAUDE_CODE_OAUTH_TOKEN` from `.env` for the `claude` backend |
| Notice markers | A hook that shows a notice once per session remembers it with a marker file `~/.membaton/state/<prefix><first 16 characters of SHA-256(host|session_id)>`: `notice-` for the start-failure notice ([hosts.md](hosts.md)). When it writes a marker, it deletes such markers, and 0.1.x's `proxy-` markers, older than 7 days |

- shortcut: The executable is a single console-subsystem binary.
