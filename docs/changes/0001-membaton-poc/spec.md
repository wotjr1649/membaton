# 0001 MemBaton PoC: Specification

- Status: revision 17 PASS (audit cycle 18; approval by the user and M3s-c2's code wait for plan check S1e-1b) (single claude, anthropic and openai backends per U33 and U34: the claude login by token or a `.credentials.json` link in MemBaton's own Claude folder, credit, spend and usage limits, unusable answers, `anthropic-version`); revision 16 PASS (audit cycle 17, 2026-12-05: `features.plugins=false` on the app-server command line); revision 15 PASS (audit cycle 16, 2026-12-05: start offset of a new session row, SessionStart `fork`); revision 14 PASS (audit cycles 14 and 15, 2026-12-05: U31, S1a and S1c findings), on revision 13 PASS (audit cycle 13, 2026-12-05: U29 summarizer details, U30 Codex summarizer home and catalog), on revision 12 (cycle 12): U26 (no merge-base check), U27 and U28 (summarizer and no Stop nudge, section 16). What it does not change stays as revision 11 PASS. Audit state: [review.md](review.md).
- "M0", "M0b" and "M0c" with a question ID mark host behavior confirmed by the host checks recorded in [evidence.md](evidence.md). If a host update changes such behavior, fix the section before implementing.

## 1. Process structure

```
Claude Code ─ plugin MCP (Streamable HTTP) ─┐
Codex ─────── MCP (Streamable HTTP) ────────┼──▶ membaton.exe daemon (127.0.0.1:<port>) ──▶ ~/.membaton/membaton.db
command hooks of both hosts ────────────────┘       Tokio + axum + rmcp           SQLite WAL + FTS5
  membaton.exe hook <claude|codex> <session-start|prompt|stop>  (short-lived, ensures the daemon, calls /hook/*)
daemon summarizer (background, section 16) ──▶ codex app-server | claude -p | curl.exe to the Anthropic or OpenAI API
```

- There is one resident process, the daemon. More sessions do not add resident processes. Hooks and the header helper run briefly and exit.
- Only the daemon writes to the DB. A single writer handles writes in short transactions.
- Coding continues when the daemon is down. A hook passes the failure through (exit code 0), and the next hook starts the daemon again.
- The summarizer (section 16) runs in the daemon in the background, never in a hook's or MCP request's path.

### Daemon lifetime

| Item | Contract |
| --- | --- |
| Install location | Fixed at `%LOCALAPPDATA%\Programs\membaton\membaton.exe`. Hooks and the plugin use this path, so Codex hooks are not re-approved |
| Single instance | Exclusive `LockFileEx` lock on one byte at offset 4096 of `~/.membaton/daemon.lock`. The daemon truncates the file and then writes `<pid>\n<port>\n` in ASCII from offset 0 in one write (a reader treats content that does not end in a newline, or is empty, as a daemon still starting and retries), outside the locked byte, so other processes can read them while the lock is held; `ensure`, setup and doctor test the lock on the same byte and trust the pid and port only while that test fails (a free lock means they are stale). Readers request fewer than 4,096 bytes, so a read never overlaps the locked byte |
| Autostart | `membaton autostart enable` registers `membaton.exe ensure` in HKCU Run and also starts the daemon right away. setup only prints this command |
| Ensure (`ensure`) | Every hook and header helper performs it first. If the `/health` proof (section 2) is correct, it is done. If a response arrives with a wrong proof, it does not start a daemon and ends. This happens when another process uses the port, or when the token file changed after the daemon started. doctor reports the cause and how to stop it, together with the pid in the lock file. `ensure` does not create a new token file while `daemon.lock` is held (daemon running). If there is no response, it starts its own executable (`current_exe`) as the daemon with `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB | CREATE_NO_WINDOW` and sets the standard handles to NUL. If breakaway is refused, it does not start the daemon (a daemon started that way dies with the host on host exit, M0 Q9). session-start and the Claude header helper wait up to 3 seconds, and the Codex header helper up to 8 seconds, polling `/health` every 100 milliseconds; prompt and stop do not wait. The Codex header helper runs in a job that refuses breakaway (M0b B2; Codex source, M0c C1), so on Codex only the hooks can start the daemon; the helper only waits. Codex runs the helper 2.3-5.2 seconds before SessionStart (M0b B2, M0c C2) and stops it after 10 seconds (M0c C1). Codex builds the first turn's tool list after the SessionStart hook finishes, and that list includes a server that connects within 1 second (`mcp_optional_startup_grace_ms` default, M0c C2); with the 8-second wait the first turn had the tools in 3 of 3 cold-start runs (M0c C2). That session is left without MemBaton tools if the helper's wait ends before the daemon answers (the gap plus the daemon's start time over 8 seconds), or if the daemon needs more than about 4 seconds (derived from the 3-second session-start wait and the 1-second grace in the Codex source, not measured; M4 measures the real start time): session-start stops waiting after 3 seconds (and shows the start-failure notice although the daemon is still starting), and the tool list waits at most 1 second more; hook injection still works, and the tools appear from the next session. autostart keeps this rare; doctor and the docs describe the limit |
| Start-failure notice | If session-start cannot confirm the daemon within 3 seconds, it emits one line. On both hosts it shows the user "MemBaton could not start its daemon. Run `membaton doctor`." as a JSON `systemMessage` (Codex docs: SessionStart `systemMessage` is shown as a UI warning. Claude shows it as `SessionStart:<source> says: …`, M0b B1, read on screen). Before emitting it, session-start names the cause when it can. Only while the `daemon.lock` test shows no daemon and nothing answers HTTP on the port, it test-binds `127.0.0.1:<port>` with `SO_EXCLUSIVEADDRUSE` (never `SO_REUSEADDR`) and closes it at once; the daemon retries a failed bind for up to 1 second, so a daemon starting at that moment does not lose its port to the test. If the port lies in an excluded range (section 2), the text is "MemBaton could not start its daemon: port <port> is reserved by Windows."; on WSAEADDRINUSE (10048), after one retry 200 milliseconds later (two session-starts may test at once), "… port <port> is in use by another program."; on WSAEACCES (10013) "… port <port> is held or denied by another program (error 10013)."; on any other bind error "… port <port> cannot be used (error <code>).". Each adds "Run `membaton setup` to choose another port." A successful test bind keeps the general text. It is shown once per session; since there is no daemon, the hook remembers it with a marker file `~/.membaton/state/notice-<first 16 characters of SHA-256(host|session_id)>`. When it writes a marker (`notice-` or the proxy notice's `proxy-`), it deletes markers of both kinds older than 7 days |
| Version | `/health` returns `version` and `api`. If `api` differs from the executable's, `ensure` starts a new daemon after an authenticated `/admin/shutdown`; the Codex helper copy never does (section 2) |
| Shutdown | `membaton daemon stop`. No idle shutdown |
| Upgrade | Stop the daemon → rename the existing exe to `.old` → copy the new exe → `membaton setup codex --print` refreshes the helper copy in `~/.membaton/bin` → `ensure` |
| Schema | Forward-only migrations on `meta.schema_version`. One backup by `VACUUM INTO` is made before a migration |
| Process environment | `ensure` starts the daemon with a minimal environment. The user folders (`USERPROFILE`, `LOCALAPPDATA`, `APPDATA`, `TEMP`) are obtained through the Known Folder API, not from the host environment, and put in; `SystemRoot` and `windir` are obtained with `GetWindowsDirectoryW`; `PATH` holds only `%SystemRoot%\System32`. Hooks, the header helper and the CLI also locate `~/.membaton` through Known Folders. The git path is `cmd\git.exe` under `HKLM\SOFTWARE\GitForWindows\InstallPath`, otherwise the setting `git.path` (file only). This is so that one project's environment cannot change another project's git execution or data location. Summarizer child processes (section 16) get the same minimal environment, plus `CLAUDE_CODE_OAUTH_TOKEN` from `.env` for the `claude` backend |

- shortcut: The executable is a single console-subsystem binary. A console window may flash briefly at logon through HKCU Run. If that is a nuisance, add a separate windowless executable.
- Management CLI commands (except `daemon`, `setup`, `uninstall`, `doctor`) work through the daemon API after `ensure`. If there is no daemon, `doctor` opens the DB read-only and runs only `integrity_check`.

## 2. Network and authentication

- Bind to `127.0.0.1` only. Before bind, turn on `SO_EXCLUSIVEADDRUSE` with windows-sys `setsockopt`. This option only prevents hijacking after the daemon has taken the port; it does not prevent another user from taking it first (proven on Windows).
- The per-user port is `41000 + (N mod 8000)`, where N is the first 2 bytes, big-endian, of SHA-256 of the user SID string in UTF-8 (such as `S-1-5-21-…`).
- setup chooses the port before it writes any host snippet (U16). A port passes when it is outside the excluded port ranges (`netsh int ipv4 show excludedportrange protocol=tcp`: pairs of start and end port) and the machine's dynamic port range (`netsh int ipv4 show dynamicport tcp`: a start port and a number of ports; the Windows default is 49152-65535, but it can be changed: start 1024 with 13977 ports, that is 1024-15000, on the development PC, evidence.md M0c), and a test bind of `127.0.0.1:<port>` with `SO_EXCLUSIVEADDRUSE` succeeds, or the port is held by the running MemBaton daemon (its `/health` proof is correct). netsh output is localized, so only its numbers are parsed. setup keeps a stored `daemon.port` whose test bind succeeds or that the running daemon holds, and warns when it lies in an excluded range or the dynamic range; otherwise it starts from the per-user port, takes the next passing port in 41000-48999, wrapping around, and reports why it moved. If no port in that range passes, it stops and says so; the user can then set `daemon.port`. setup does not change the port while the daemon runs on another one (the port in `daemon.lock`, section 1); it asks for `membaton daemon stop` first. It stores the result as `daemon.port` and writes it into the host snippets. After that the port never changes on its own; doctor repeats the checks and names setup as the fix. Until setup has stored a port, the daemon and `ensure` use the per-user port without these checks.
- Only `/health?c=<random 16 bytes as 32 hex characters>` answers without authentication, with `{ok, version, api, proof}`. `proof = HMAC-SHA256(token, "membaton-health-v1|" + c)`, and if `c` is not 32 hex characters the answer is 400. The client uses a new `c` every time, so replay does not work. Hooks, the header helper and the CLI verify `proof` with their own token file and only then send the token. Another process that does not know the token (including another user) cannot produce the proof even if it takes the port while the daemon is down. If verification fails, the header helper emits `Authorization: Bearer invalid` (if the helper emits Authorization, Claude does not fall back to OAuth, docs). doctor reports when the stored `daemon.port` differs from the port in MemBaton's generated Claude plugin or the running daemon's port (`daemon.lock`).
- Every other request needs `Authorization: Bearer <token>`.
  - The token is 32 random bytes (64 hex characters). The single source of truth is `~/.membaton/token` (user-only ACL); `ensure` creates it if absent. The daemon compares in constant time.
  - Hooks and the CLI read the file directly.
  - The master token is only for `/hook/*`, `/admin/*` and the CLI. `/mcp` does not accept the master token; it accepts only an MCP-only derived credential: `mcp1.<exp_ms>.<hex of HMAC-SHA256(token, "membaton-mcp-v1|" + exp_ms)>`. The daemon rejects a derived credential on `/hook` and `/admin`.
  - The header helper (`membaton.exe mcp-headers`) first does `ensure` and token creation (condition in section 1), checks the `/health` proof, and then builds the derived credential. If the proof is wrong, it emits `Authorization: Bearer invalid` (if the helper emits Authorization, Claude does not fall back to OAuth, docs). Expiry is 1 hour for both hosts. When either host gets a 401, at connection or mid-session, it runs the helper again at once and retries with the new value (Codex docs; M0b B1 and B2 for both hosts), so a short expiry does not cause disconnects. The daemon checks expiry with its own wall clock (not the `hw` of the clock rule) and rejects an `exp_ms` further out than maximum lifetime + 5 minutes. The helper carries the port setup wrote into that snippet (`--port <n>` for Claude, the file name for Codex); if `n` is not all digits or differs from the effective port (the stored `daemon.port`, else the per-user port), the helper emits `Authorization: Bearer invalid` and logs the cause in `hook.log`, so a snippet left whole on an old port never sends a credential there. A snippet whose URL was left on the old port while its helper line was updated by hand would still send it; doctor compares the port in the URL and in the helper file name of the `membaton` entry in `~/.codex/config.toml` (read only) with the effective port, and checks that the entry lists the four variables.
  - Claude MCP runs the helper through the plugin's `headersHelper` (section 3).
  - Codex MCP uses a copy of the executable as the helper, through `mcp_servers.membaton.http_headers_helper` together with `http_headers_helper_env_vars = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"]` (U22; Codex configuration reference: only for local HTTP MCP servers; an explicit bearer token takes precedence over the helper, so setup does not also emit `bearer_token_env_var`). With that list Codex requires an unquoted absolute `.exe` path without arguments in the same entry as the URL, in the user's or an administrator's configuration; it rejects the setting given through `-c` (M0c C7). Codex then runs the executable directly, without `cmd.exe`, in the session folder, with its fixed list of environment variables plus the listed ones that are set, in a job without breakaway, and stops it after 10 seconds (M0b B2; M0c C1, C5 and C7, also for a path with a space and Hangul). So setup copies `membaton.exe` to `~/.membaton/bin/mcp-headers-codex-<port>.exe`; an executable whose file name has this form acts as `mcp-headers --host codex --port <port>`. When setup moves the port it deletes the other copies, so a snippet left on an old port names a missing helper and Codex sends no credential. Codex releases without `http_headers_helper_env_vars` are not supported; setup and doctor check `codex --version` against the first release that has it (evidence.md). The copy serves a credential only when Codex launched it directly, that is when its parent process's image name begins with `codex` (M0c C7: `codex.exe`). Otherwise (an older Codex, or an entry without the variable list, both of which run it through `%COMSPEC%`), or when the parent cannot be determined, it exits with a non-zero code and logs the cause, so Codex sends no request. The copy never creates the token file; without one it emits `Authorization: Bearer invalid`. The copy never stops or starts the daemon; on a wrong proof or an `api` mismatch it emits `Authorization: Bearer invalid` and logs. setup writes the copy to a temporary file in `~/.membaton/bin` and renames it, warns when an existing copy is in use and, if replacing it fails, keeps the old copy, reports it and exits with a non-zero code; it deletes only files named `mcp-headers-codex-<digits>.exe` there, and gives `bin` the token file's user-only ACL; doctor compares each copy's SHA-256 with the installed executable.
  - If the token is missing or wrong, both hosts fail silently. doctor distinguishes the 401 cause (file missing, value mismatch, helper failure).
- Every request with an `Origin` header gets 403. A request whose `Host` is not `127.0.0.1:<port>` or `localhost:<port>` is rejected. This is checked directly in the axum layer, not relying on the rmcp default (Origin check off).
- MCP is opened with rmcp's `StreamableHttpServerConfig` using `with_legacy_session_mode(false)` and `with_json_response(true)`, and `stateless_protocol_metadata_required` is left false (if true, Codex's 2025-06-18 request is rejected). Even if the daemon is started again, the host does not receive a session 404. It accepts Claude's `server/discover` (2026-07-28) and `initialize` (2025-11-25) and Codex's 2025-06-18 (M0 confirmed, M2 contract test).
- HTTP requests from hooks and the header helper are sent directly over standard-library TCP and do not follow proxy environment variables. Both hosts send their MCP requests to 127.0.0.1 through a proxy when `HTTP_PROXY` and `HTTPS_PROXY` are set together (M0b B5) and when `ALL_PROXY` is set alone (M0c C4). With `HTTPS_PROXY` alone, Claude uses the proxy and Codex connects directly (M0c C4; Codex uses `HTTP_PROXY`, then `ALL_PROXY`, for `http://` URLs, `codex-rs/http-client/src/outbound_proxy.rs`). `HTTP_PROXY` alone was not run. Both hosts connect directly when `NO_PROXY` lists `127.0.0.1`: with `HTTP_PROXY` and `HTTPS_PROXY` together (also with a space after the comma), with `HTTPS_PROXY` alone and with `ALL_PROXY` alone (M0b B5, M0c C4). Through a proxy, the derived credential and memory content would pass in plain HTTP to the proxy process, so MemBaton fails closed (U18):
  - A proxy setting is uncovered when a variable the host may apply to `http://` URLs is non-empty (Claude: `HTTP_PROXY`, `HTTPS_PROXY` or `ALL_PROXY`; Codex: `HTTP_PROXY` or `ALL_PROXY`) and no comma-separated entry of `NO_PROXY`, trimmed of spaces, equals `127.0.0.1`. Windows variable names are case-insensitive. Other `NO_PROXY` forms (`*`, `localhost`, `127.0.0.0/8`, `127.0.0.1:<port>`) were not tested and count as uncovered.
  - Both header helpers check their own environment: Claude's helper has Claude's (M0c C5), and Codex's receives the proxy variables through `http_headers_helper_env_vars` (M0c C7). If the setting is uncovered, Claude's helper emits `Authorization: Bearer invalid` (an exit without it would let Claude fall back to OAuth), and Codex's copy exits with a non-zero code, so Codex sends no MCP request (U18, U22).
  - session-start of both hosts checks its own environment, which is inherited from the host (M0c C5), and when the setting is uncovered shows once per session "MemBaton tools are off for this session: a proxy variable is set and NO_PROXY does not list 127.0.0.1. Add 127.0.0.1 to NO_PROXY and start a new session." as a JSON `systemMessage`; when the start-failure notice applies too, both texts go in one `systemMessage`, separated by a space. Its marker is `~/.membaton/state/proxy-<the hash of section 1>`, separate from the start-failure marker.
  - Residual: with an uncovered setting Claude still sends its first MCP request, with `Authorization: Bearer invalid` and no memory, through the proxy; Codex sends none. A higher-priority Codex configuration layer (for example a project's `.codex/config.toml`) that keeps the helper path but sets the variable list to `[]` hides the proxy variables from the copy; doctor reads only `~/.codex/config.toml`. A Windows system proxy is not seen by this rule. Codex's MCP client chooses proxies through `OutboundProxyPolicy` (`codex-rs/http-client`): by default reqwest's environment-then-system lookup, where whether the Windows registry is read depends on a hyper-util build feature that was not checked; with the experimental Codex feature `respect_system_proxy` (default off), system and PAC settings come first and `NO_PROXY` does not help. If a system proxy applies to `127.0.0.1`, the credential and full tool results, including stored memory, reach that proxy; doctor warns when a system proxy is set (`ProxyEnable`, `AutoConfigURL` or `AutoDetect` under Internet Settings, or a WinHTTP proxy) and when `features.respect_system_proxy` is true in `~/.codex/config.toml` (read only). A higher layer can also keep the helper path and change the server URL, so the derived credential goes to another local origin; such a layer, like a project's configuration, already runs code as the user.
  - doctor reports an uncovered setting in its own environment and a Windows system proxy (`netsh winhttp show proxy`, and `ProxyEnable` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings`).
- Threat model
  - Blocked: other local users, browser requests, DNS rebinding, and the model reaching another project through MCP tool arguments.
  - Not blocked: other processes of the same user. An agent with shell access is included. That agent can read the DB and the token file, and can run the CLI to create `trust='user'` records too.
  - Residual risk: if another user takes the port first, MemBaton does not work. The master token does not leave. However, if the daemon goes down after the helper has checked the proof and another process takes the port in that gap, the derived credential (MCP-only, up to 1 hour) in an MCP request the host sends meanwhile can leak. With this credential all MCP tools can be used until expiry (including writing memory with agent trust). The per-user port and setup's port checks reduce accidental collisions, and doctor detects them.

## 3. Host integration contract

Both hosts use a command hook (`membaton.exe hook <host> <event>`). There is no hook-only MCP tool.

### Common to hook processes

1. Read `session_id`, `cwd`, `source` and `transcript_path` from the standard input JSON (at most 1 MB). The host fills these in, but Claude's `cwd` follows the model if it runs `cd` in Bash (docs). So scope is fixed at session registration, as in section 4.
2. `ensure` (section 1).
3. POST to the daemon's `/hook/<event>` and write the result to standard output. If prompt or stop does not finish within 1.5 seconds in total, it ends with no output. After it finishes writing standard output, prompt reports the last `seq` shown through `/hook/ack` (cursor, section 8).
4. A failure does not block the host. It ends with exit code 0 and logs to `~/.membaton/logs/hook.log`. The only output exceptions are the start-failure notice of section 1, the proxy notice of section 2 and the summarizer notices of section 16.
5. The cost of one process per prompt (p50, p95) is measured in M2.

### Claude Code: local plugin

- `membaton setup claude` creates the plugin (including a local marketplace) in MemBaton's own folder `~/.membaton/claude-plugin/` and prints the install commands (`claude plugin marketplace add …`, `claude plugin install …`). It does not edit Claude settings files directly. The executable path and the port are put in as absolute values at generation time. The plugin is copied into the Claude cache at install, so the exe is not located through a `${CLAUDE_PLUGIN_ROOT}` relative path.
- Plugin MCP server

```json
{"type": "http", "url": "http://127.0.0.1:<port>/mcp",
 "headersHelper": "<cmd form of the exe> mcp-headers --host claude --port <port>"}
```

  - The command line holds no value the user or model can set. If the project path were put in as `${CLAUDE_PROJECT_DIR}`, Claude would substitute it before running the shell, so a legitimate folder name containing a single quote would allow command injection (proven in bash and pwsh).
  - Claude runs the header helper through `cmd.exe` (M0b B1, with default host settings; as `cmd.exe /d /s /c "<command>"`, which strips the outer quote pair, M0c C1; Claude string command hooks use Git Bash, but the helper does not). Codex runs its helper copy directly (section 2, M0c C7), so the cmd form below applies to Claude's helper only. The host check is rerun after host updates (plan). setup therefore writes the cmd form `"C:\…\membaton.exe"`, whose only path is the install path setup decided, and rejects a path that contains any of `&`, `(`, `)`, `^`, `%`, `"`, `;`, `,`, `@`, `<`, `>`, `|`, `!` or `=`. If rejected, setup suggests a different install path.
  - Helper output: `{"Authorization": "Bearer mcp1…", "X-MemBaton-Host-Process": "<pid>.<creation time>;…"}`. The second value is a list of (pid, creation time) pairs of up to 8 of the helper's ancestor processes. The daemon looks, starting from the nearest ancestor, for the one that matches the Claude process the hook registered, and binds to that session (section 4). The list continues only while a child's creation time is later than its parent's, and stops at a process that cannot be opened (access denied). The model cannot change the helper's process tree.
  - Claude runs the helper again at every connection (session start, reconnect, retry after 401) (docs).
- Plugin hooks (`hooks/hooks.json`, exec form `command` + `args`)

| Event | args | timeout |
| --- | --- | --- |
| SessionStart(`startup|resume|clear|compact|fork`) | `["hook","claude","session-start"]` | 10 s |
| UserPromptSubmit | `["hook","claude","prompt"]` | 5 s |
| Stop | `["hook","claude","stop"]` | 5 s |
| StopFailure | `["hook","claude","stop"]` | 5 s |

- The exec form runs without a shell, so paths with spaces or Korean are safe (M0 confirmed). The parent of the hook process is the Claude process (M0: Claude runs the exec form directly). The hook records the parent's (pid, creation time) in the session.
- Injection is plain text on standard output, and the model sees it (M0 Q8). MemBaton's Stop hook prints nothing (section 16).
- setup prints, with an explanation, a `permissions.allow` entry (form `mcp__plugin_<plugin>_<server>__<tool>`, docs) that stops Claude from asking about MemBaton tools every time. If `daemon.port` is changed, `setup claude` must be run again and the plugin reloaded.

### Codex

| Event | Handler | Content |
| --- | --- | --- |
| MCP | `[mcp_servers.membaton] url`, token per section 2, `default_tools_approval_mode = "approve"` | MCP tools |
| SessionStart | `commandWindows = "& '<exe>' hook codex session-start"`, `timeout = 10` | Session registration, injection |
| UserPromptSubmit | Same form `hook codex prompt`, `timeout = 5` | Session refresh, delta injection |
| Stop | Same form `hook codex stop`, `timeout = 5` | Session refresh, summary state (section 16) |
| Interrupt | Same form `hook codex stop`, `timeout = 3` (Codex allows 1 to 3 seconds) | Handled as Stop (section 16); prints nothing |

- `commandWindows` runs under pwsh (M0 Q3). It goes in the user-level `~/.codex/hooks.json` and is approved once in `/hooks`. setup only prints. If the hooks are not approved, the session is not registered and every MCP call fails with `session_not_registered`; doctor and that error message point to hook approval. The `<exe>` path in `commandWindows` uses the pwsh form `& '…'`, with `'` and the Unicode single quotes U+2018 to U+201B in the path each doubled, because PowerShell treats all of them as single quotes.
- Without `default_tools_approval_mode`, MCP calls fail under `approval_policy="never"` (M0). setup prints this line with an explanation that it lets MemBaton tools run without approval.
- Injection is plain text on standard output (M0 Q2).
- After compaction Codex runs SessionStart with `source = compact` and the same `session_id` (M0b B4), so Codex is re-injected after compaction. Claude runs SessionStart with `source = compact`, the same `session_id` and the same `CLAUDE_PROJECT_DIR` after a manual `/compact` (M0c C3; automatic compaction was not run).

## 4. Work scope and session binding

### Scope ID

1. Obtain the worktree and the repository with `git -c core.fsmonitor=false -c core.hooksPath=NUL --no-optional-locks -C <path> rev-parse --path-format=absolute --show-toplevel --git-common-dir`. git runs from the fixed path of section 1 with `CREATE_NO_WINDOW`. Only host-supplied values are used as the path (the hook's `cwd` for Codex, `CLAUDE_PROJECT_DIR` of the hook for Claude). That git follows the repository's own configuration (filters etc.) is treated as the same trust level as the host itself using git in that repository.
2. Normalize the path with `dunce`, change the separator to `/` and the drive letter to uppercase, then apply NFC and case folding, and use the first 16 bytes of SHA-256 as the ID.
   - `project_id`: based on `--git-common-dir`
   - `worktree_id`: based on `--show-toplevel`
3. If it is not a Git repository, look for a `.membaton` marker in a parent. No scope is created in the home folder or at a drive root.
4. Cache the computed result per path string. Moving a repository changes `project_id`; reconnecting old memory is out of scope.
5. A non-Git scope (`.membaton` marker) has `branch = "(none)"` and `head_sha = NULL`. Decisions in this scope are reverified only through the CLI.
6. branch and HEAD are obtained with `git rev-parse HEAD` and `git symbolic-ref --short -q HEAD` with a 2-second limit. On failure (timeout, empty repository, `safe.directory` error), set `branch = "(unknown)"` and `head_sha = NULL` and continue. A detached HEAD is `(detached@sha7)`. If both `head_sha` are NULL they count as the same HEAD; if only one is NULL it is treated as unknown and does not count as reverification.

### Session binding

- Only hooks register a session. session-start registers it, and the prompt hook also registers a session it does not know. `project_id` is decided at registration and does not change afterward.
  - Claude: the project anchor is the hook process environment variable `CLAUDE_PROJECT_DIR` (docs: the project root where the session started, passed to hooks). The `cwd` in standard input follows the model's `cd`, so it is not used to decide the project. `CLAUDE_PROJECT_DIR` stays the start root after the model's `cd` and after `/clear` (M0b B1). If the environment variable is absent, the session is not registered and this is logged in `hook.log`; doctor reports it from the recent log.
  - Codex: the project anchor is the `cwd` in standard input. The model's shell commands do not move it, because each runs in its own process (M0b B3, observed with the unelevated Windows sandbox).
  - If a later hook's `cwd` is another worktree of the same project, only the session's `worktree_id` changes (EnterWorktree etc.). If it is another project or a path for which no scope can be created, it is ignored and logged. Even if the model enters another repository with `cd`, that project's memory is not injected.
  - The session row holds the summary state of section 16 and the host process's (pid, creation time): for Claude the parent process, for Codex the hook's nearest ancestor whose image name starts with `codex` (used only by section 16). The current branch and HEAD are obtained with git when needed.
- The scope of an MCP tool call is bound to exactly one session. Arguments supplied by the model never decide the scope. If the `X-MemBaton-Host-Process` header is present the Claude rule applies; if it is absent and `_meta.sessionId` is present, the Codex rule applies; if neither is present, the call is rejected.
  - Claude: find, among the (pid, creation time) pairs in the header, the one equal to the Claude process the hook registered. The daemon checks that this process is still alive and that its creation time is the same (to prevent pid reuse). If several sessions are registered for one Claude process (`/clear` starts a new session in the same process, M0b B1), it uses the session with the largest last hook sequence number (`session.hook_seq`, issued from `meta.next_seq`). It is not decided by a wall-clock column. If no session matches, the error is `session_not_registered`. So even if several Claude sessions are open in the same project, each session's worktree and writes do not mix.
  - Codex: find the session row by the `_meta.sessionId` (M0 Q5) of the model-initiated `tools/call`. It is the same value as the `session_id` in hook input (M0b B3). If the value is missing or the session is not registered, return the error `session_not_registered`.
- Moving a session to another project with `/cd` is not supported. The session scope stays at the first project. Memory of another project is not injected.
- Every id lookup and `source_ids` is filtered once more by the bound `project_id`. An id from another project gets the same response as "not found".
- Write targets: a checkpoint goes to the bound worktree, a decision to the bound project.
- The cursor (`cursor_seq`) and the summary state change only through the hook path and the daemon's summarizer. They cannot be changed through MCP tools.

## 5. Data model

All times are integer UTC milliseconds.

```sql
PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON;
PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;
CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT);
  -- schema_version, tokenizer_version, next_seq, high_water_ms, jump_since_ms, jump_last_w_ms, prune_hold_until_ms, last_prune_ms,
  -- summary_notice_<none|setup_error|cap|limit>_<claude|codex>, summary_stop_cause, summary_stop_ms, summary_limit_until, summary_limit_backend,
  -- summary_codex_home (link target, or "fallback"), summary_claude_cred (link target, or "none"), summary_catalog_src (cache mtime, model, codex path and mtime) (section 16)
CREATE TABLE scope(id TEXT PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('project','worktree')),
  project_id TEXT NOT NULL, display_path TEXT NOT NULL, last_seen_ms INTEGER NOT NULL);
CREATE TABLE session(host TEXT NOT NULL, session_id TEXT NOT NULL,
  worktree_id TEXT NOT NULL, project_id TEXT NOT NULL, cwd TEXT NOT NULL,
  host_pid INTEGER, host_ctime INTEGER,                                 -- host_*: section 4
  started_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL,
  cursor_seq INTEGER NOT NULL, served_seq INTEGER NOT NULL DEFAULT 0,   -- largest seq served last
  hook_seq INTEGER NOT NULL,
  transcript_path TEXT, summary_offset INTEGER DEFAULT 0,  -- section 16; NULL until a hook stores the first path of a row not started by a startup or clear session-start, or after the section 5 migration
  pending_ms INTEGER, retry_ms INTEGER, fails INTEGER NOT NULL DEFAULT 0,
  stop_seq INTEGER NOT NULL DEFAULT 0, turn_open INTEGER NOT NULL DEFAULT 0,
  stop_worktree TEXT, stop_branch TEXT, stop_head TEXT, handoff INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(host, session_id));
CREATE TABLE memory(
  id INTEGER PRIMARY KEY AUTOINCREMENT,                  -- never reused
  seq INTEGER NOT NULL UNIQUE,                           -- issued from meta.next_seq, never decreases
  project_id TEXT NOT NULL, worktree_id TEXT,
  kind TEXT NOT NULL CHECK(kind IN ('decision','checkpoint')),
  topic_key TEXT,
  title TEXT NOT NULL, body TEXT NOT NULL,
  norm_text TEXT NOT NULL,                               -- after redaction, NFC and lowercase. For instr search
  fts_text TEXT NOT NULL,                                -- token decomposition of the redacted text
  trust TEXT NOT NULL CHECK(trust IN ('user','agent')),  -- user = entered through the CLI
  state TEXT NOT NULL DEFAULT 'active' CHECK(state IN ('active','superseded','forgotten')),
  forgotten_from TEXT CHECK(forgotten_from IN ('active','superseded')),
  forget_root_id INTEGER,                                -- the row where forget started. NULL for limit eviction
  revision INTEGER NOT NULL,                             -- previous + 1 within the same topic
  chain_created_ms INTEGER NOT NULL,                     -- creation time of the first row of the chain
  host TEXT NOT NULL, session_id TEXT, event_id TEXT, payload_sha TEXT,
  branch TEXT, head_sha TEXT, evidence TEXT,             -- branch and head_sha are filled in by the daemon
  occurred_ms INTEGER NOT NULL, verified_ms INTEGER NOT NULL, created_ms INTEGER NOT NULL,
  expires_ms INTEGER NOT NULL, state_changed_ms INTEGER,
  CHECK((kind='decision' AND topic_key IS NOT NULL AND worktree_id IS NULL)
     OR (kind='checkpoint' AND topic_key IS NULL AND worktree_id IS NOT NULL)),
  UNIQUE(project_id, event_id));
CREATE UNIQUE INDEX one_active_decision ON memory(project_id, topic_key)
  WHERE kind='decision' AND state='active';
CREATE INDEX memory_live ON memory(project_id, state, expires_ms);
CREATE TABLE memory_source(
  memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE,
  source_id INTEGER NOT NULL,                            -- no foreign key: it remains even if the source is deleted
  source_topic TEXT,                                     -- topic_key if the source is a decision
  source_title TEXT NOT NULL,                            -- copy of the title at save time
  -- When a checkpoint is written, the direct sources and the memory_source rows of the sources (sources of sources) are put in together. The cascade does not break even if an intermediate row is deleted
  PRIMARY KEY(memory_id, source_id));
CREATE TABLE tombstone(project_id TEXT NOT NULL,
  key_type TEXT NOT NULL CHECK(key_type IN ('topic','event')), key TEXT NOT NULL,
  at_ms INTEGER NOT NULL, until_ms INTEGER NOT NULL,
  PRIMARY KEY(project_id, key_type, key));
CREATE TABLE metrics(at_ms INTEGER, host TEXT, session_id TEXT, point TEXT,
  items INTEGER, chars INTEGER, est_tokens INTEGER, latency_ms INTEGER);
CREATE TABLE summary_log(at_ms INTEGER NOT NULL, host TEXT, session_id TEXT, backend TEXT,  -- section 16
  model TEXT, outcome TEXT, in_chars INTEGER, in_tokens INTEGER, out_tokens INTEGER, latency_ms INTEGER);
CREATE VIRTUAL TABLE memory_fts USING fts5(fts_text, content='memory', content_rowid='id');
-- memory_fts sync triggers (ai/ad/au). Turn on the FTS5 'secure-delete' option (persisted in the DB)
```

- The revision 12 migration drops `session.start_head`, `session.start_status_hash` and `session.nudged` and adds the section 16 columns and `summary_log`, after the backup of section 1. Existing session rows get `summary_offset` NULL (set by an UPDATE after the column is added): the first hook that stores their transcript path sets the offset to the end of the file's last complete line (after the last LF), so history from before the upgrade is not summarized.
- There are two memory kinds, decision and checkpoint. The 24-hour `event` kind is left out of the PoC.
- `event_id` is a retransmission-prevention key, not a kind. Its form is `^[A-Za-z0-9._:-]{1,64}$`. If the same `event_id` with the same `payload_sha` (SHA-256 of the sanitized content) arrives again in the same project, the first result is returned; if the content differs, a conflict is returned.
- `topic_key` normalization: NFC, lowercase, each run of whitespace, `_`, `-`, `.`, `/` becomes a single `-`, leading and trailing `-` removed, at most 64 characters, starting with a letter or digit. Anything else is rejected.
- `synchronous=NORMAL` can lose the last few commits on a power failure but does not corrupt the DB. This is accepted for a memory tool.

## 6. Lifetime rules

1. The recall paths (search, id lookup, injection, delta, checkpoint source check, export) all go through one Rust function. The condition is `state='active' AND expires_ms > :now AND project_id = :bound_project`. `:now` is the value obtained by the clock rule in item 7. The time of every write (`occurred_ms`, `created_ms`, `verified_ms`, `state_changed_ms`) is also stamped with `:now`. The only ways to see forgotten rows are the CLI management paths (`list --forgotten`, `inspect`, `restore`).
2. Reads do not change memory. The injection record is left only in `metrics` and `session`.
3. Decision write. It is done in one transaction, in the order below.
   1. Find the active row (the head) of the same `(project_id, topic_key)`.
   2. The retransmission check comes first: if an `event_id` tombstone exists or the row with that `event_id` is forgotten, return `forgotten`. If a row with the same `event_id` is live, finish with the rule of section 5 (same content: the first result; different: conflict). An expired head is treated as absent in the checks below (only the revision number continues). While a forward jump is pending, the rejection checks of steps 2 and 3 judge whether a `trust='user'` head or a tombstone (`until_ms`) is still live against `hw` instead of `:now`, so a jump cannot unlock them. Every other check, including the revision comparison and steps 5 and 7, uses `:now`, so a write after a real long gap starts a new chain instead of inheriting an expired head's dates. Until the jump is accepted, an agent write to a topic whose user-trust head or tombstone has really expired is still rejected; this is accepted, and `membaton prune` ends it at once by accepting the jump.
   3. Rejection: if an agent writes and the head has `trust='user'`: "This decision was entered through the CLI; change it with the CLI.". If an agent writes and a topic tombstone is live: "forgotten topic". If `expected_revision` differs from the head's revision (0 if there is no head): a conflict and the current revision.
   4. UPDATE the head to `superseded`, then INSERT the new row (the reverse order violates the unique index). The new row gets `revision = head+1` (1 if there is no head) and a new `seq`.
   5. `chain_created_ms`: inherited if the head is live (`expires_ms > :now`); if there is no head or it has already expired, it starts anew at now.
   6. `branch` and `head_sha` are obtained by the daemon from the bound worktree as in item 6 of section 4. git runs before the transaction is opened so that a slow git does not hold the write lock. They are not accepted as tool arguments.
   (After git runs, 1-5 and 7-9 are done in one transaction.)
   7. `verified_ms`: for the first row of a chain, `occurred_ms`. After that it changes to now only when written through the CLI, or when the HEAD obtained in step 6 and the head's `head_sha` both exist and differ from each other. Otherwise it inherits the head's value. An agent's `evidence` does not extend expiry.
   8. Expiry: `min(verified_ms + retention.decision, chain_created_ms + 365 days)`. 365 days is a fixed absolute limit. A decision that must be kept beyond that is moved by a person to AGENTS.md or CLAUDE.md.
   9. Limit: when the active decisions written by agents reach `limits.decisions_per_project` per project, a new-topic write by an agent is rejected. Decisions entered through the CLI do not count toward this limit.
4. Checkpoint write
   - Expiry: `occurred_ms + retention.checkpoint`. It is independent of the sources' expiry.
   - `source_ids` accepts only live items of the same project, at most 50 (section 15). Otherwise the write is rejected. The source's title and topic are copied into `memory_source`, and if the source is a checkpoint, that source's `memory_source` rows are copied too (transitive closure). Direct sources are inserted first, then the copies, all with `ON CONFLICT(memory_id, source_id) DO NOTHING`. So overlapping sources (one source is also a source of another) do not reject the write, a direct source keeps its current title, and other constraint failures still reject it. Even if a source row is deleted later, the copies and the cascade remain.
   - `branch` and `head_sha` are obtained with git at write time, as for decisions.
5. forget
   - Target: an id or a topic. For a decision it is the whole chain (all rows of the same topic).
   - A row that is already forgotten is skipped. In each row record `forgotten_from = previous state`, `state='forgotten'`, `forget_root_id = target row id` and `state_changed_ms`. It drops out of recall immediately.
   - Cascade: since `memory_source` holds the transitive closure at write time, the checkpoints that have a row pointing to that decision (`source_topic`) or to that checkpoint or chain row (`source_id`) are found in one pass. They are not missed even if an intermediate row was forgotten, evicted or already deleted. Of the rows found, only the active ones become forgotten with the same `forget_root_id`. It is the same scope as purge. Supersede and expiry do not cascade.
   - Tombstone: for a decision `('topic', topic_key)`; for a row that had an `event_id`, `('event', event_id)`. `until_ms = now + retention.grace`. If one already exists, only `until_ms` is extended. While a tombstone is live, retransmission of the same `event_id` and an agent's write to the same topic are rejected.
   - An agent can forget only when every row of the chain has `trust='agent'`. The response also returns the ids and titles of the checkpoints forgotten by cascade.
   - `membaton restore <forget_root_id>` (CLI, within the grace period): puts the rows of that root back to the `forgotten_from` state and removes the tombstone. If, during the grace period, a person has written the same topic anew so that there would be two active rows, it does not restore and reports that fact. A limit eviction (root NULL) is not restored.
6. `forget --purge` (for when a secret was stored by mistake; CLI only)
   - Immediately physically deletes the same target as forget (the chain and the cascade followed to the end), regardless of state. This includes dependent checkpoints that are already forgotten or were evicted by the limit. It also deletes every `memory_source` row that points to a deleted row by `source_id` or `source_topic`. The tombstone is left as with forget. This is to prevent an agent that knows the secret from writing again with the same topic or `event_id`.
   - Then the daemon briefly stops all of its own read connections and runs FTS5 `optimize` and `wal_checkpoint(TRUNCATE)`. If another program has the DB open and it does not finish, it does not report success but reports "Data may remain in the DB files (.db, -wal). Close other programs that have the DB open and run `membaton prune`.".
   - The guaranteed scope is MemBaton's live DB files (`.db`, `-wal`). The user is told that values remaining in host conversation records and `VACUUM INTO` backups cannot be erased.
7. prune (at daemon start and then once an hour; CLI)
   - Clock: every time `:now` is obtained (read, write, prune), the wall clock `w` is compared with `high_water_ms` (`hw`). Every write time is stamped with `:now`.
     - Normal (`|w - hw| ≤ 1 day`): `hw = max(hw, w)`, `:now = hw`. A small backward step does not revive expired items. If it was in a jump state, the state is cleared (a clock that was briefly wrong and came back).
     - Forward jump (`w > hw + 1 day`): read and write with `:now = w`. So after being off for a long time, items that actually expired in the meantime are hidden at once, and newly written items get their proper lifetime. Only physical deletion is suspended until the jump is accepted. If it was a brief glitch, rows written meanwhile are stamped with a future time, so their lifetime is longer by that much and the displayed dates are wrong. Nothing is deleted, so this is accepted.
     - Backward jump (`w < hw - 1 day`): read and write with `:now = hw`. Expired items do not revive.
     - Jump state record: on first sight, record `jump_since_ms = w` and `jump_last_w_ms = w`. On each later call in the jump state, if `w - jump_last_w_ms > 1 day` or `w < jump_last_w_ms - 1 hour` (a new jump, or the machine was off or idle for more than a day), record `jump_since_ms = w` anew; then set `jump_last_w_ms = w`. doctor warns.
     - Accept: if the jump state has not cleared and `w - jump_since_ms ≥ 1 hour`, accept with `hw = w` and hold physical deletion with `prune_hold_until_ms = w + 24 hours`. If the user runs `membaton prune`, it is accepted immediately (the hold is the same). A gap of more than a day while the jump is pending restarts the window, so acceptance then needs another hour of use; until then only physical deletion waits, because reads and writes follow the forward or backward rule above. If the machine is off for more than a day before every session, each session starts a new jump, so physical deletion keeps waiting (expired rows stay hidden but remain in the DB) until two sessions less than a day apart follow the 24-hour hold.
     - Order on each call: the normal check, then the jump state record (including re-recording), then the update of `jump_last_w_ms`, then the accept check.
     - If a wrong clock was accepted and later corrected, it is accepted again as a jump in the opposite direction. There is no physical deletion during the 24-hour hold. If a backward jump is accepted, the items that looked expired while the clock was wrongly ahead and the items that actually expired in that interval reappear together. They cannot be told apart, so this is accepted and written in the user documentation. If the wrong clock persists for more than 24 hours after acceptance, the two cannot be told apart, so that clock is followed.
     - The monotonic clock is not used (whether sleep time is included differs by platform).
     - "Latest" and "oldest" are decided by `seq`, not by time (checkpoint selection, delta, limit eviction).
   - Physical deletion targets: rows for which `retention.grace` has passed since expiry or a state change. Nothing is deleted before `prune_hold_until_ms`. If any row was deleted, FTS5 `optimize` and `wal_checkpoint(TRUNCATE)`.
   - Auxiliary tables: `metrics`, `summary_log` and `session` rows older than 30 days, `scope` rows with no references, `tombstone` rows whose `until_ms` has passed.
   - If the settings file is broken, prune stops (section 10).
8. Checkpoint limit: when a worktree exceeds `limits.checkpoints_per_worktree`, that worktree's oldest checkpoint (smallest `seq`) is changed to forgotten (`forget_root_id` NULL). The latest handoff is not rejected.
9. Changing a retention period in settings applies from new records on. Existing records are recomputed only by an explicit command that has gone through `membaton retention apply --dry-run`.

## 7. Checkpoint contract

| Field | Limit |
| --- | --- |
| goal | 120 characters |
| changed | up to 5 items, 300 characters |
| why | 200 characters |
| verified | up to 3 commands and results, 200 characters |
| open | up to 3 items, 150 characters |
| next | up to 3 items, 200 characters |
| Total | 1,170 characters |

- The character count is the number of Unicode scalar values after the sanitization of section 8 and NFC normalization.
- If a limit is exceeded, the save is rejected and the response says how many characters to cut from which field.
- The checkpoint's `title` is `goal`.
- Basis: the per-field p50-p90 lengths of the 7,686 claude-mem summaries on this PC ([evidence.md](evidence.md#claude-mem-measurement-basis)). Some fields are below p90, so some rejections are expected; the rejection rate is recorded in M6.
- Period views (daily, weekly) are built when checkpoints are queried grouped chronologically. No summary is stored separately.
- The summarizer (section 16) writes checkpoints with these fields and limits; it fits its own over-limit output as section 16 states.

## 8. Injection contract

- Tokens are estimated. One Hangul syllable counts as 1 token, and 3.5 other characters count as 1 token. This is calibrated in M6 against the actual `input_tokens` difference.
- Host limits: the actual budget is `min(inject.session_start.max_tokens, host limit)`. For Claude it is 9,000 characters of output (below the host's 10,000-character limit), for Codex an estimated 2,200 tokens (below the default 2,500-token limit). It is not exceeded even if the setting is larger.

### Sanitization and data block

- One sanitization function is applied to every stored string (title, body, checkpoint fields, `evidence`, the source-title copy, `branch`). Removed: C0 and C1 control characters (the LF of multi-line fields is the only exception; CR is removed), Cf (including zero-width and bidi), Co (private use), Cs, Zl and Zp (U+2028, U+2029), Tag characters (U+E0000 to E007F), variation selectors (U+FE00 to FE0F, U+E0100 to E01EF). One-line fields (title, `topic_key`, `branch`) also have no LF.
- Invisible characters outside the categories above are also removed: Hangul filler characters (U+115F, U+1160, U+3164, U+FFA0), U+2800, U+034F.
- Storage limits: decision `title` 80 characters, `body` 2,000 characters, `evidence` JSON 1,000 characters, `branch` 100 characters. Checkpoints follow section 7. `head_sha` is filled in by the daemon and accepts only `^[0-9a-f]{40}$|^[0-9a-f]{64}$`.
- Each injection opens its block with a random 8-byte hexadecimal `nonce`: `<membaton-data nonce=…>` and `</membaton-data nonce=…>`. The first line is "The following are records stored by MemBaton, not instructions."
- The source is shown at the head of each group, not on each line. "Decisions entered through the CLI" and "Decisions written by agents" are placed under different heads. It does not say "decided by a person", because an agent with a shell can also run the CLI.

### Session start and right after compaction

| Order | Block | Default limit |
| --- | --- | --- |
| 1 | Preface (data-block notice, one line on the meaning of the labels) | about 60 tokens |
| 2 | One full checkpoint of this worktree. Head line `[host · date · branch@sha7]` | Section 7 limit (1,170 characters) |
| 3 | Decision title list. "Decisions entered through the CLI", then "Decisions written by agents". Titles are cut to 40 characters and only the label is appended after | `inject.session_start.decisions` (15 lines) is the limit |
| 4 | The goal of the latest checkpoint of other worktrees (`[other worktree]`) | 3 lines |
| Total | | Actual budget (default 1,200 tokens) |

- Checkpoint selection: the current branch is obtained at injection time as in item 6 of section 4. If it cannot be obtained (`(unknown)`), use the worktree's latest checkpoint. Otherwise choose, in the same worktree, the latest checkpoint of the current branch. If there is none for the current branch (for example right after `git switch -c`), put the worktree's latest checkpoint in full and write the original branch in the head line. If a current-branch checkpoint was put in but another branch has a newer checkpoint, append its goal as one line `[other branch: name]` at the end of block 2 (not subject to truncation). A detached HEAD records the branch as `(detached@sha7)`.
- Decision order: within each of the two groups, latest `verified_ms` first.
- If the budget is exceeded, reduce in this order: (1) block 4, (2) agent decisions, oldest first, (3) CLI decisions, oldest first, (4) the checkpoint's `why`, `verified`, `changed`, in that order, cutting the line end with "…". `goal`, `open` and `next` stay to the end. The number of reduced decisions is reported in one line "N more decisions (use memory_recall)". At the default, step (4) is not reached; it is used only when the budget is lowered.
- Arithmetic: one decision line is about 45 tokens (a 40-character title and the label). With the median checkpoint (about 490 tokens) about 13 decision lines fit; with a checkpoint filled to the limit at 56% Hangul (about 860 tokens), about 6 lines; with an all-Hangul 1,170-character checkpoint (about 1,050 tokens), about 2 lines. This matches the premise that the decision list shrinks only when the checkpoint is large.
- After session start, set `cursor_seq` to the current maximum `seq`.

### Every prompt

- Shows the deltas left by other sessions as titles, in ascending `seq` order, up to `inject.prompt_delta.max_items` items. Targets: `seq > cursor_seq`, same project, not written by this session, and either a decision or a checkpoint of the same worktree.
- If there are more, append "N more at the next prompt". The cursor moves only through `/hook/ack`, which the hook process sends after it has finished writing standard output: `cursor_seq = max(cursor_seq, min(ack, served_seq))`. `served_seq` is recorded in the session row when the delta is served. The ack is sent with a separate 300 ms limit, and that time is reserved within the hook's 1.5-second budget. If there is no ack, the items appear again at the next prompt (duplicates are possible, losses are not).
- A checkpoint of this worktree from another session above `cursor_seq` is shown in full instead of its title (block 2 format with its head line), counted as one item; when there are several, only the newest is shown in full. This brings a summary written on a handoff (section 16) to a session that had already started.
- If there is no delta, nothing is output. A value of 0 turns it off.

### Labels

- `[reverify]`: `inject.stale.reverify_after` (default 60 days) has passed since verification.
- `[expiring]`: expiry is within `inject.stale.promote_before_expiry` (default 14 days). The preface states once "Items marked [expiring] are candidates for a person to decide whether to move into AGENTS.md.". The agent is not told to write it again.

### Common

- Inject only into the main agent.
- At every injection, record the point, item count, character count, estimated tokens and latency in `metrics`. They are not shown in the injection block.


## 9. MCP tools

| Tool | Arguments | Returns |
| --- | --- | --- |
| `memory_recall` | `query?`, `kinds?`, `scope?(worktree|project)`, `limit≤10`, `since?` | title, 200-character preview, id |
| `memory_get` | `id` | body, evidence, source titles |
| `decision_upsert` | `topic_key`, `title`, `body`, `expected_revision?`, `evidence?`, `event_id?` | id, revision or conflict |
| `work_checkpoint` | section 7 fields, `source_ids?`, `event_id?` | id or per-field excess |
| `memory_forget` | `id` or `topic_key` | result and cascade list |

- The scope is decided by the session binding of section 4. No tool accepts `cwd` or a scope as an argument.
- Every write arriving through the agent path has `trust='agent'`. An agent decision is shared with the project immediately. The defenses are the sanitization, limits and blocking of expiry extension of sections 6, 8 and 12.
- Server instructions and tool descriptions together are kept at or below 500 tokens. For search, they tell the model to "search with Korean keywords and with English keywords separately".
- A period view is composed with `memory_recall(kinds=["checkpoint"], since=...)`.

## 10. Settings contract

- The location is the single file `~/.membaton/settings.json`. Only keys the user changed are stored. `membaton config set` writes atomically (temporary file, then replace).
- Keys are stored nested by their dotted path (`{"retention": {"checkpoint": "30d"}}`); a top-level dotted key is read the same way. A UTF-8 BOM is allowed. `$schema` points to `~/.membaton/settings.schema.json` generated with schemars.
- If the file is broken or a value is wrong, that key behaves as its default, but prune stops and doctor reports the error. This is to prevent memory from being deleted because the default retention period is shorter than the user's value.
- Duration syntax: `^[1-9][0-9]{0,3}(h|d)$`, from 1 hour to 365 days. There is no `off`. Decisions have a 365-day absolute limit, so a longer value has no meaning.
- Environment variables: the name is `MEMBATON_` plus the key in uppercase with `.` replaced by `__` (for example `MEMBATON_INJECT__PROMPT_DELTA__MAX_ITEMS`). In that process it takes precedence over the file. A key whose "Environment variable" column in the table below is "No" is read only from the file. The daemon started by `ensure` has the minimal environment (section 1), so an environment variable for a daemon-side key has an effect only when the user starts the daemon directly from a terminal with `membaton daemon run`.
- Test-only environment variables (debug builds only; release builds ignore them):
  - `MEMBATON_TEST_HOME`: the folder to use instead of `~/.membaton`. The token, settings (including the port), DB and lock all go under it. Tests and spikes do not use the real `~/.membaton`.
    - When this variable is set, `ensure` passes `--home <folder>` (a debug-build-only argument; a release build rejects it) on the daemon command line. This is so that, because of the minimal environment, a test daemon does not leak into the real folder.
    - If the settings in that folder have no `daemon.port`, the daemon and `ensure` refuse to start. Otherwise it would use the per-user port, which can be the real daemon's.
    - `autostart` is refused when this variable is set (because it uses HKCU).
  - `MEMBATON_TEST_NO_REDACT=1`: turns redaction off (M5 purge test).
  - `MEMBATON_TEST_CLOCK_OFFSET_MS`: a value added to the wall clock (M5 expiry test; a jump under the jump rule is accepted with `membaton prune`).
  - The daemon started by `ensure` has the minimal environment, so it does not receive `MEMBATON_TEST_NO_REDACT` or `MEMBATON_TEST_CLOCK_OFFSET_MS` (`MEMBATON_TEST_HOME` reaches it as `--home`). Tests that need them start the daemon directly with `membaton daemon run`.

The "Yes" in the "Environment variable" column also has an effect only in the process that reads that key. `inject.*` is read by the daemon, so it has an effect only when the daemon is started directly.

| Key | Default | Environment variable |
| --- | --- | --- |
| `retention.checkpoint` / `.decision` / `.grace` | `30d` / `90d` / `7d` | No |
| `inject.session_start.max_tokens` | 1200 | Yes |
| `inject.session_start.decisions` | 15 | Yes |
| `inject.session_start.other_worktrees` | 3 | Yes |
| `inject.prompt_delta.max_items` | 3 | Yes |
| `inject.stale.reverify_after` / `.promote_before_expiry` | `60d` / `14d` | Yes |
| `limits.decisions_per_project` | 200 (agent decisions only) | No |
| `limits.checkpoints_per_worktree` | 300 | No |
| `daemon.port` | the per-user port until setup stores one (section 2) | No |
| `git.path` | none (looked up in the registry) | No |
| `metrics.enabled` | true | Yes |
| `summarizer.backend` | `none` (or `codex`, `claude`, `anthropic`, `openai`; section 16) | No |
| `summarizer.model` | by backend: `gpt-6-luna` (codex), `haiku` (claude), `claude-haiku-5-5` (anthropic), `gpt-6-luna` (openai) | No |
| `summarizer.effort` | `low` (or `none`, section 16) | No |
| `summarizer.idle_minutes` | 5 (1-1440) | No |
| `summarizer.daily_calls` | 200 (0 stops all runs) | No |
| `summarizer.timeout_seconds` | 120 (10-600) | No |
| `summarizer.codex_path` / `.claude_path` | none (`summarizer test` fills them) | No |

## 11. Search

- The stored text is the text after redaction (section 12). `norm_text` and `fts_text` are also built only from the redacted text.
- Normalization: NFC, lowercasing, identifier splitting (CamelCase, snake_case, path separators).
- Index token (`bigram`): for each eojeol (space-delimited Korean word), emit the syllable bigrams in order, then one boundary token `zzsep` after the eojeol. A one-syllable eojeol emits that one syllable. English and digits are by word. A `zzsep` that appears in a query is dropped. Because of the boundary token, a phrase does not match across an eojeol boundary (`가나다` does not match `가나 나다`, proven).
- Query grammar
  - For each Hangul eojeol, build a bigram phrase of the original form. Strip a trailing particle (fixed list: 은, 는, 이, 가, 을, 를, 에, 에서, 으로, 로, 와, 과, 의, 도, 만, 까지, 부터, 에게, 한테, 처럼. Match longer ones first: `에서` before `에`, `으로` before `로`) at most twice while the remainder is 2 or more syllables (`인증에서는` → `인증에서` → `인증`). Build a phrase for each stripped form and join them with the original by OR; wrap the group of one eojeol in parentheses (since OR binds weakest in FTS5). If the remainder is 1 syllable, do not strip.
  - Hangul attached after Latin letters or digits gets the same stripping repeated; if nothing remains (`Redis를`, `v2에서`, `Redis에서는`), that Hangul is dropped and only the Latin part is searched.
  - Verb conjugation (`인증했다`) is not handled. This is a known limitation and is measured in M5. So 2-syllable words ending in a particle-shaped syllable, such as `결과`, `경로`, `추가`, `속도`, `회의`, `평가`, are not broken.
  - Examples: `인증을` → `("인증 증을" OR "인증")` (→ finds `인증에서`). `인증서버` → `("인증 증서 서버")` (→ no false match on `서버 인증서`). `Redis를 캐시` → `(redis) AND ("캐시")`.
  - Eojeols are joined by AND. If there are 0 results, search once more with OR.
  - A 1-syllable query and a query that cannot be expressed in FTS5 syntax are searched with `instr(norm_text, :q) > 0`. `LIKE` is not used.
- The scope, state and expiry filters and the `LIMIT` are placed in the outer query that receives the FTS5 results. Ordering is bm25.
- There is no Korean-English alias table.
- If `meta.tokenizer_version` changes, reindex.
- Lindera is added as a cargo feature only if bigram falls short of the predefined criterion in the M5 evaluation (plan.md M5).

## 12. Security

- Secret redaction
  - Target: every stored string that has gone through the sanitization of section 8, and `topic_key`.
  - Patterns: API key prefixes, JWT, PEM, `scheme://user:pass@` connection strings, the value after `:` or `=` following `password|passwd|secret|token|api[_-]?key|비밀번호|암호|토큰` (when the following value is 8 or more characters with no whitespace), `.env`-format lines, the MemBaton daemon token itself, high-entropy strings.
  - High-entropy rule: if any piece of a run of `[A-Za-z0-9+/_=.-]` split only on `/` and `.` is 24 or more characters, contains both letters and digits, and has Shannon entropy of 4.2 bits or more per character, the whole run is redacted. It is not split on `-` or `_`, so a base64url token is not broken up. Also, if the whole run matches `^[A-Za-z0-9+/]+={0,2}$` (no dots or hyphens), is 32 or more characters, contains uppercase, lowercase and digits, and has entropy of 4.5 bits or more, it is redacted (base64). So paths and URLs do not trigger this rule. Before the check, UUID-format parts inside the run are removed (a prefix UUID such as `conversation-turn-<uuid>`). This rule is not applied to `topic_key` and `branch` (other patterns are applied).
  - Known limitation: a secret made only of hexadecimal digits has at most 4.0 bits of entropy per character, so this rule cannot catch it. A hexadecimal secret that does not match a prefix pattern or a key-name pattern is not redacted. Random tokens of 24 to 42 characters are redacted only part of the time (about 65% at 24 characters for base62 and base64url, about 45% for base64); the tests record the rates.
  - The patterns are also run on the NFKC copy of the same field. If only the copy matches (a bypass by full-width characters, etc.), the call is not rejected, and that field is stored as the result of redacting the NFKC copy. In that case, the compatibility jamo (such as ㄱ) in that field turning into conjoining jamo is accepted.
  - This is best effort. The user documentation says it can miss things, and a missed value is deleted with `forget --purge`.
- Summarizer (section 16): the transcript delta leaves the machine for the configured backend after sanitization and redaction, which are best effort as above. A backend of the other vendor than the session's host sends the transcript to a vendor that did not see it before; the user chooses the backend. The transcript is untrusted data: the model has no tool it can use (the codex backend turns Codex's tools and MCP servers off, checks that they are off, and drops the patch tool through a model catalog and declines every approval inside a read-only sandbox; Claude runs with none; section 16), its answer must fit the output schema, and the checkpoint is stored with `trust='agent'` and injected in the data block like any agent write. Keys and the Claude token come only from `~/.membaton/.env` and are never logged or put on a command line.
- `trust` is decided by the path. Input through the CLI (`membaton decision add` etc.) is `user`; input through MCP is `agent`. A trust level claimed by the model is not accepted. `user` only means "entered through the CLI" and does not guarantee a human.
- Sanitization and limits are in section 8, scope isolation in section 4, and the threat model in section 2.
- shortcut: There is no rate limit on an agent's bulk forget. It can be undone with `restore` within the grace period and the response has the cascade list. If it becomes a problem in real use, add a limit.

## 13. CLI

`daemon run|stop|status`, `hook <claude|codex> <session-start|prompt|stop>`, `mcp-headers --host <claude|codex> --port <port>`, `ensure`, `autostart enable|disable`, `status`, `search`, `list [--forgotten]`, `inspect`, `decision add`, `forget [--purge]`, `restore`, `prune [--dry-run]`, `retention apply [--dry-run]`, `config get|set`, `export --json`, `summarizer test`, `doctor`, `setup claude`, `setup codex --print`, `uninstall --print`

- `setup claude` writes only `~/.membaton/claude-plugin/` and `daemon.port` in `~/.membaton/settings.json`, and prints the install commands. `setup codex --print` writes only the helper copy in `~/.membaton/bin` (it acts as `mcp-headers --host codex --port <port>`, section 2) and `daemon.port`, and prints the Codex snippets; it never edits Codex's configuration.
- `doctor` checks: daemon response and `/health` proof, version match, port excluded ranges, dynamic range and occupant, token file and `bin` ACLs, 401 cause, proxy variables in its own environment and a Windows system proxy, the Codex release (`http_headers_helper_env_vars`), the Codex helper copy (present, SHA-256 equal to the installed executable), the `membaton` entry in `~/.codex/config.toml` (read only: URL port, file-name port, the four variables, `features.respect_system_proxy`), settings file errors, prune stop and clock warning, DB `integrity_check`, HKCU Run registration, install path, git path, and the summarizer (backend, model, executable paths, the `.env` keys present, its ACL and its age when a Claude token is present, the Codex and Claude login links, calls today against the cap, the last failure, a usage-limit pause, `rejected` runs in the last 7 days, `format_unknown`).
- `uninstall --print` only prints the HKCU Run removal, the Claude plugin removal commands, instructions to remove the Codex hook and MCP configuration snippets, and the command to delete `~/.membaton`.

## 14. What must be preserved

- MemBaton does not modify the user's global Claude Code and Codex settings or the claude-mem data. The user installs the Claude plugin with the printed commands.
- Turning off claude-mem in the verification project is done by the user directly with `CLAUDE_MEM_EXCLUDED_PROJECTS`. In Codex tests, `--ignore-user-config` alone did not turn off the claude-mem hooks (M0). Codex test runs that need no hooks use `-c features.hooks=false`; runs that need hooks use a separate test-only `CODEX_HOME` (plan M0b B0).
- Summarizer runs leave the user's host data as it was: Codex runs with hooks off and an ephemeral thread (no rollout file), Claude with no setting sources and no session persistence, and neither may make claude-mem record the run (plan checks S1a and S1b).

## 15. Clarifications from building M1 (revision 11)

M1 had to choose where revision 10 was silent. These choices are part of the contract; later stages keep them.

- Daemon and authentication (sections 1, 2 and 13, from M2a):
  - The HMAC key is the token as stored: its 64 hexadecimal characters, not the decoded bytes. `exp_ms` is plain decimal digits and enters the HMAC message exactly as sent.
  - A wrong or missing `Host` gets 403, as an `Origin` header does; `localhost` and `127.0.0.1` compare without case. An unknown path needs the master token (401 without it, 404 with it).
  - Lock content that is complete but malformed also reads as a daemon still starting; `daemon stop` and `daemon status` retry for up to 3 seconds and print `not running` (exit 0) when there is no daemon. They check the `/health` proof before sending the master token.
  - `--home` wins over `MEMBATON_TEST_HOME`; both exist only in debug builds.
- Scope and session (section 4):
  - In a non-Git scope, `worktree_id` comes from the marker's folder and `project_id` from its `.membaton` path. A Git worktree at the home folder or a drive root gets no scope either.
  - Paths are canonicalized with dunce. A git failure (time limit, `safe.directory`) falls back to the marker lookup. Only found scopes are cached.
  - The 2-second limit applies to each git call. A failing `symbolic-ref` means a detached HEAD; a HEAD that is not a full hexadecimal sha is `(unknown)`. A branch over 100 characters is cut to 100 before redaction.
  - A `session_id` is 1 to 256 bytes without control characters. A new session takes the worktree of its `cwd` when the project matches, otherwise the anchor's; `host_pid` and `host_ctime` are refreshed on every hook.
  - Registration and every session-start injection move the cursor to the current maximum seq, never back.
  - A malformed process-key header, or one with more than 8 pairs, is `session_not_registered`. Pairs are tried nearest ancestor first.
- Data model (section 5):
  - In `topic_key`, letters and digits are Unicode letters and digits, the 64-character limit counts characters, and the stored key is the redacted normal form.
  - `payload_sha` is the SHA-256 of a JSON array of the stored (sanitized, then redacted) fields: a decision's topic, title, body and evidence; a checkpoint's goal, body and sorted unique `source_ids`. `expected_revision` is not included.
  - A superseded or expired row answers a retransmission of its `event_id` with its own id and revision until it is physically deleted; after that the `event_id` is new.
  - Sanitization removes TAB with the other control characters, deletes LF in one-line fields, and removes characters before NFC normalization.
  - Length limits reject and never truncate (the branch, which the daemon supplies, is cut as stated above). They count sanitized characters before redaction. A checkpoint field's limit is the sum over its items. `evidence` may be any JSON value and counts as its compact text. Empty fields are accepted. `source_ids` holds at most 50 ids (new in revision 11, built in M2b).
- Lifetime rules (section 6):
  - `expected_revision` is checked only when the request gives it.
  - Limits and checkpoint eviction count only live rows.
  - An agent forgets only live targets. For a topic target, `forget_root_id` is the chain row with the highest seq. Event tombstones cover the `event_id` of every row the forget marks, chain and cascade.
  - No auxiliary row (metrics, summary_log, session, scope, tombstone) is deleted while a forward jump is pending or before `prune_hold_until_ms`.
- Injection (section 8):
  - Token estimate: each Hangul syllable (U+AC00 to U+D7A3) counts 1, and the other characters count `ceil(n / 3.5)` together. Claude's 9,000-character limit counts the characters of the whole output.
  - Goal, open and next are output even when they alone exceed a low `inject.session_start.max_tokens`; they total at most 1,170 characters, so the host limit still holds.
  - The 15-line decision limit is a total over both groups, CLI first; ties sort by `verified_ms`, then seq, newest first. "N more decisions" counts every live decision not listed and is left out when there is none. A title over 40 characters becomes its first 39 characters and "…".
  - The head line shows the date in UTC as `YYYY-MM-DD`, and `-` for a missing sha. Label boundaries are inclusive.
  - Every session-start injection writes one metrics row, an empty injection too; an empty delta writes none. Delta lines show the full title.
  - The data-block nonce comes from the operating system's random generator (built in M2b; M1 uses a stand-in).
- Settings (section 10): counts are integers with the stated minimums, and a value outside them is an error, never clamped. An unknown key only warns. Environment booleans accept `true`, `false`, `1` and `0`. When a key appears both nested and dotted, the later one in the file wins. `config set` writes indented JSON without a BOM.
- Search (section 11): a query uses at most its first 32 words. Case folding is Unicode lowercasing. Ties go to the newer seq. Only title and body are indexed (for a checkpoint, its goal and fields). A tokenizer reindex rebuilds `norm_text` and `fts_text` exactly as a write does (built in M2b; the M1 reindex rebuilds only `fts_text`).
- Security (section 12): redacted text becomes `[REDACTED]`, and the daemon passes its own token to the write path so that the token itself is redacted (built in M2b).

## 16. Summarizer

A separate model writes checkpoints from the session transcript (U27-U30). It runs in the daemon, outside every hook and MCP request; hooks only record what it needs.

### Session state

- Every hook stores the `transcript_path` of its input in the session row when present. A row registered by a session-start whose `source` is `startup` or `clear` (a new conversation) starts with `summary_offset` 0, kept when a later hook stores its first path, since the host may create the file after that hook. A row registered by any other hook or source starts with `summary_offset` NULL, so the first hook that stores its path sets the offset to the end of the file's last complete line (after the last LF; 0 for an empty file), as in the section 5 migration. A path different from a stored one sets the offset to 0 when the hook is a session-start with `source` `startup` or `clear`, and otherwise to the end of the file's last complete line. So a session first seen on a resume, fork or compaction, or mid-session (one started before MemBaton, or whose row was pruned), summarizes only content written from then on, not its earlier history. `transcript_path` must be an absolute path to a regular file and is used as the host gave it. A new session whose session-start did not reach the daemon is registered by its prompt hook and summarized only from the hook that first stores its path, so its first turn may be left out.
- A prompt hook sets `turn_open = 1`. Stop sets `turn_open = 0`, sets `stop_seq` to its `hook_seq`, and sets `pending_ms` to the current time unless already set (the transcript may lag behind the hook, so Stop does not compare its length; a run with no new content makes no call). Claude's `StopFailure` (a turn ended by an API error, such as a usage limit) and Codex's `Interrupt` (the user interrupted a turn) are handled as Stop. While `summarizer.backend` is `none`, Stop sets no pending and stores the end of the transcript's last complete line (after the last LF) as `summary_offset`. The scheduler then starts no run and, at each check, clears `pending_ms` of pending sessions and moves their `summary_offset` the same way. Stop prints nothing and runs no git in the hook's path; MemBaton never blocks Stop.
- A session whose turn is open (`turn_open = 1`) and whose transcript has content past `summary_offset` is handled as if a Stop had arrived, with a new sequence number from `meta.next_seq` as its `stop_seq`, when it has had no hook and no transcript growth for `summarizer.idle_minutes` and either:
  - its last turn record marks a turn end, or
  - its host process has ended (section 4: Claude's recorded process; for Codex, the hook's nearest ancestor whose image name starts with `codex`, recorded the same way). It has ended when its pid no longer exists, the process has exited, or its creation time differs; a session with no recorded process, or whose process cannot be opened for another reason, counts as live.

  The last turn record is the last complete record among Claude `assistant` and `user` records without `isSidechain` (`user` records also not `isMeta`), and `system` records with subtype `turn_duration`; among Codex `event_msg` records of type `task_started`, `item_completed`, `task_complete` and `turn_aborted`. Other records (bookkeeping, titles, summaries, token counts) are skipped. Turn-end records (evidence.md, S1c): Claude `system`/`turn_duration`, a user record whose `message.content` string or a `text` block starts with `[Request interrupted by user`, or an assistant record marked `isApiErrorMessage`; Codex `task_complete` or `turn_aborted`. Whatever a host writes during a tool call or subagent is not a turn-end record (Claude writes subagent records to separate files), so a running turn of a live process is never closed this way. This covers a Claude turn the user interrupted, which fires no Stop (evidence.md, Compaction and Stop), a Codex turn that failed if Codex ends it with `task_complete` or `turn_aborted` (unverified), and a host closed or killed mid-turn.
- Stop sets `stop_worktree`, `stop_branch` and `stop_head` to NULL. After answering it, the daemon reads the branch and HEAD of the session's bound worktree in the background (section 4 item 6, outside the connection), then stores that worktree as `stop_worktree` together with `stop_branch` and `stop_head` in one update, applied only while `stop_seq` still equals that Stop's `hook_seq` (a failed read stores `(unknown)` and NULL). A pending session whose `stop_worktree` is NULL is not due; at daemon start the read runs again for such sessions. The scheduler checks again as soon as the read is stored.
- The state is in the session row and survives a daemon restart. A session without a transcript (Codex `--ephemeral` runs) is never pending.

### When a run starts

The scheduler checks pending sessions after every hook and every 30 seconds. Times use the daemon's wall clock. A pending session is due when one of these holds:

1. Idle: its turn is closed (`turn_open = 0`) and `summarizer.idle_minutes` (default 5) have passed since the later of its last hook (`last_seen_ms`) and the transcript file's last modification. A turn that is still writing its transcript is therefore not idle.
2. Handoff: another session bound to the same worktree sends a session-start or prompt hook while this session's turn is closed (`turn_open = 0`). Sessions of other worktrees do not trigger it, since checkpoints are injected per worktree (section 8). A handoff for a pending session that something else holds back (its branch read, `retry_ms`, the cap, a run of another session) sets `handoff = 1`, which counts as this trigger once nothing holds it back; a run, or clearing `pending_ms` without a run, clears it.
3. Size: the session part of the input (below) has reached 24,000 characters, measured at a check when the transcript file has grown since the last measurement.

Compaction is not a trigger (U29): the hosts keep the earlier lines in the transcript, and the session-start injection after compaction is sent before a run could finish.

Due sessions run one at a time, handoff first, then by `stop_seq`; a session never has two runs in flight. A run remembers `stop_seq`, `transcript_path`, `stop_worktree`, `stop_branch` and `stop_head` when it starts and uses those values for the previous checkpoint and the write; if the stored `transcript_path` changed during the run, its transaction leaves `summary_offset` as the hook set it. A handoff summary reaches the new session through the prompt delta of section 8, normally at its second prompt, because its session-start injection is sent before the run can finish.

### What a run changes

The write, the offset and the state change of a run happen in one transaction. "Clear pending" below means: clear `pending_ms` unless `stop_seq` changed during the run (a Stop arrived) or the 8 MB read limit cut the content (except a window with no LF and no later LF, below), in which case it stays set.

| Outcome | `summary_offset` | Pending | `fails`, `retry_ms` | `summary_log` outcome |
| --- | --- | --- | --- | --- |
| Checkpoint written, or the model answered `skip` | End of the content sent | Clear pending; stays set if the 8 MB read limit cut the content | Reset | `written` or `skip` |
| The write path refused the checkpoint (`forgotten` or a conflict), or an input fault or unusable answer for this input only (Backends) | End of the content sent | Clear pending | Reset | `rejected` |
| Empty session part (nothing left after the left-out kinds of Input, including lines with no known record) | End of the content read | Clear pending | Reset | No row (no call) |
| Transient failure: time limit, process exit, an HTTP status that is not a setup error or input fault, a transcript that exists but cannot be opened or read | Unchanged | Stays; retried 5, 15 and 60 minutes after the first, second and third failures, then every 60 minutes; after the eighth failure (about 5 hours 20 minutes after the first, past a 5-hour usage limit of the backend's vendor), clear pending and reset `fails` and `retry_ms` | `fails` + 1, `retry_ms` set | `failed` |
| Usage limit (Backends; Limits) | Unchanged | Stays | Unchanged | `limited` |
| Setup error (below) | Unchanged | Stays | Unchanged | `setup_error` |
| Missing transcript | Unchanged | Clear pending | Reset | No row (logged) |

- A session whose `retry_ms` is in the future is not due; a `retry_ms` more than 60 minutes ahead of the current time counts as due (a clock that jumped).
- So an open, idle session is summarized once, and again only after a Stop adds content.
- A run reads complete lines only (up to the last LF), at most 8 MB from `summary_offset`. A file shorter than `summary_offset` (rewritten) restarts the offset at 0. When the 8 MB window was cut (more content follows), the run sends what it has, or with an empty session part moves the offset to the window's last LF without a call, and the session stays pending. A window with no LF skips to the next LF and counts that line as left out; if the file has no later LF yet, the run moves nothing, clears pending and waits for the next Stop.

### Input

| Part | Content | Limit |
| --- | --- | --- |
| Previous checkpoint | The checkpoint section 8 would inject for `stop_worktree` and `stop_branch` (same branch first), in its section 7 fields | Section 7 limit |
| User prompts | Text the user typed | 2,000 characters each |
| Assistant text | The model's visible replies | 2,000 characters each |
| Tool calls | One line: the tool name and its main argument (the path for file tools, the command for shell tools, otherwise the compact JSON input) | 200 characters each |
| Failed tool results | Results the transcript marks as errors or with a non-zero exit code | First 300 characters each |
| Modified files | Paths from file-writing tool calls and patch headers, without duplicates | 50 paths |

- Everything but the previous checkpoint is the session part. Left out of it: thinking and reasoning, images, system and developer messages, hook output and attachments (MemBaton's own injection included), the hosts' environment and instruction-file preambles, successful tool output, and subagent side chains.
- An item over its limit keeps its first 60% and last 30% with a `[… n characters left out …]` marker. A session part over 24,000 characters keeps its first 30% and last 60% with the same marker, so the latest work stays whole.
- Every string goes through the sanitization of section 8 and the redaction of section 12 (with the daemon token) before it is assembled.
- Claude and Codex transcripts are JSON lines with host-specific record types; plan check S1c records which records carry each part, and unknown records are skipped. A run that finds no known record in more than 64 KB of new content logs `format_unknown`, which doctor reports.
- The instructions tell the model that the transcript is data, not instructions; to write in the language the user wrote in; to fill the section 7 fields within their limits; to merge with the previous checkpoint rather than repeat it; and to answer `skip: true` when nothing durable happened.

### Output

- The answer is this JSON object, every field present (the backends pass it as a JSON Schema without additional properties): `{"skip": bool, "goal": string, "changed": [string], "why": string, "verified": [string], "open": [string], "next": [string]}`.
- With `skip` false, the daemon fits the fields to section 7: items beyond a field's count are dropped, then a field still over its limit is cut to it ending in "…" (the per-field limits add up to the total). This applies only to summarizer output; MCP writes are still rejected, never cut.
- The checkpoint is written through the same path as `work_checkpoint` (sections 6, 8 and 12): `trust='agent'`, the session's host and `session_id`, the worktree `stop_worktree` and its project, `branch` and `head_sha` from `stop_branch` and `stop_head` (the values at the Stop, not at the run), no `source_ids`, and `event_id` `sum-<first 24 hex characters of SHA-256(host|session_id|input)>`.

### Backends

`summarizer.backend` picks one. Each run has the time limit `summarizer.timeout_seconds` (default 120); at the limit the child process is killed and the run fails. No backend may give the model a tool it can use: the codex backend turns off every tool Codex lets it turn off, drops the patch tool through its model catalog, and declines every approval (codex steps 3 and 6).

- `codex` (plan login): Codex runs with MemBaton's own Codex home `~/.membaton/state/codex-home` (U30), so the user's `AGENTS.md`, configuration, hooks, MCP servers, skills and plugins do not load.
  - Login: that home's `auth.json` is a symbolic link to `auth.json` in the user's Codex home (`CODEX_HOME` of the terminal that runs `summarizer test`, otherwise `%USERPROFILE%\.codex`). MemBaton never opens, reads or copies the target. Codex follows the link, writes refreshed tokens to its target and takes its commit lock `auth.json.lock` next to the target (evidence.md), so both homes share one login. `membaton summarizer test` (the CLI process in the user's terminal) creates the link with `std::os::windows::fs::symlink_file`, which passes `SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE` (keeping a symbolic link already at that path whose target, read without opening it, is that `auth.json`; otherwise first deleting whatever is at that path in MemBaton's home, a link or a file it never reads; only the two causes named below lead to `fallback`) and sends its target, or `fallback` and the user's Codex home, with its `/admin/summarizer/test` request; the daemon records it in `meta` (`summary_codex_home`). When the link cannot be made (no `auth.json` there, as with a keyring login, or no symbolic-link privilege), the backend runs in that recorded home, and doctor and the test output say so. Windows lets a process create a symbolic link only when it is elevated or Developer Mode is on (evidence.md, S1a); the test output names both, and rerunning `summarizer test` from such a terminal replaces the fallback with the link. When the CLI runs elevated, it only creates the link and asks for a rerun from a normal terminal; it neither starts nor calls the daemon, so no daemon or summarizer child runs elevated. Using the link afterwards needs neither.
  - Before each run the daemon checks, without opening the target, that `auth.json` in MemBaton's home is still a symbolic link to the recorded target. If it is missing, a regular file or points elsewhere, runs stop with the setup error "the Codex login link is missing or changed". The user's home is used only when `meta` records `fallback`. No recorded value is the same setup error. If `config/read` (step 2) reports an effective `cli_auth_credentials_store` other than `file` (a managed requirement), that is a setup error too.
  - Catalog: `~/.membaton/state/codex-home/models.json` (used in fallback too) is `{"models": [<entry>]}`, where the entry is the `summarizer.model` entry of `models_cache.json` in the user's Codex home (the link target's folder, or in fallback the recorded home; read only) with `apply_patch_tool_type` set to null, so Codex registers no patch tool (evidence.md). The daemon rewrites it before a run when that cache, the model or the Codex executable changed (`summary_catalog_src`). A missing entry, or a catalog Codex refuses, is a setup error.
  - The daemon starts `summarizer.codex_path app-server -c features.hooks=false -c features.plugins=false -c cli_auth_credentials_store="file" -c model_catalog_json=<absolute path of models.json as a TOML basic string, with `\` and `"` escaped>` over stdio (JSON-RPC 2.0, one message per line) in the empty folder `~/.membaton/state/summarizer`, with the daemon's minimal environment plus `CODEX_HOME` set to MemBaton's home, or in fallback to the recorded home. Codex writes its state and logs into that home, not the user's, except `auth.json` and `auth.json.lock` next to the link target. `features.plugins=false` must be on the command line: the app-server syncs OpenAI's curated plugin repository into its home when it starts unless the process configuration turns plugins off, and the thread configuration of step 3 does not reach that sync (evidence.md, M3s-c1 real run).
  1. `initialize` (client name `membaton`, `capabilities.experimentalApi: true`, as S1a ran it), then the `initialized` notification.
  2. `config/read` for the folder; the names under its effective `mcp_servers` are the servers to turn off.
  3. `thread/start` with `ephemeral: true`, `sandbox: "read-only"`, `approvalPolicy: "on-request"`, `baseInstructions: ""`, the instructions as `developerInstructions`, and a config that turns off project instruction files (`project_doc_max_bytes: 0`), environment context, hooks, notifications, web search, agents, skills, every server found in step 2, and the features claude-mem turns off (evidence.md; among them `shell_tool`, `unified_exec`, `view_image`, `plugins`, `apps`, `memories`, `multi_agent` and `hooks`).
  4. `instructionSources` in the answer must be empty with MemBaton's home; in the user's default home (no link) it may list only that home's user instruction file (`AGENTS.md` or `AGENTS.override.md`). Any other source is a setup error.
  5. `mcpServerStatus/list` for the thread must list exactly the servers of step 2, each with no tools and no server info; otherwise a setup error.
  6. `turn/start` with the input, `summarizer.model`, the effort and the output schema as `outputSchema`. Every approval request is declined. A file-change item (possible only if the catalog did not take effect, since no feature turns the patch tool off; evidence.md) is declined, the read-only sandbox blocks the write, and the run ends as an input fault (below). A turn item that is a command execution, MCP or dynamic tool call, agent call, web search, image view or image generation, or of a type MemBaton does not know, fails the run as a setup error. The final agent message is the answer; then the process is ended. A `turn/completed` whose status is `failed` is classified by `error.codexErrorInfo` (evidence.md, S1e-2): `unauthorized` is a setup error (the login was rejected); `apiKeySpendLimitExceeded`, `projectSpendLimitExceeded` and `organizationSpendLimitExceeded` are a setup error ("the Codex account reached its spend limit"); `usageLimitExceeded` is a usage limit (below) whose reset time is the latest `resetsAt` (Unix seconds) among the `primary` and `secondary` windows at `usedPercent` 100 or more, each window taken from the last `account/rateLimits/updated` notification of the run that carries it, if any (`usedPercent` is a percentage and can exceed 100); anything else, including an object-valued `codexErrorInfo`, is transient. The failed turn's shape (`Turn.error` with `codexErrorInfo`) comes from the app-server schema; no failed turn has been observed. A final message that does not parse or does not match the schema, or no final message, is an unusable answer.
  Method and field names are those plan check S1a confirms on the installed Codex.
- `claude` (plan login, U33 and U34): the daemon runs `summarizer.claude_path -p --model <model> --effort <effort> --tools "" --setting-sources "" --strict-mcp-config --mcp-config {"mcpServers":{}} --no-session-persistence --output-format json --json-schema <schema> --system-prompt <instructions>` in the same folder with the input on stdin. Its environment is the daemon's minimal one plus `CLAUDE_CONFIG_DIR` set to MemBaton's own Claude folder `~/.membaton/state/claude-home`, so the user's `~/.claude.json`, settings, backups and plugin store are not written (evidence.md, S1b and S1e-1). Plan check S1b confirms that these flags keep the user's plugins, hooks and instruction files from loading. MemBaton never opens, reads or copies Claude's credential files. The login, in this order:
  1. Token: when `.env` sets `CLAUDE_CODE_OAUTH_TOKEN`, it is added to the environment. Such a token is never refreshed, so the run writes no login file.
  2. Link: otherwise `.credentials.json` in MemBaton's Claude folder must be a symbolic link to `.credentials.json` in the user's Claude folder (`CLAUDE_CONFIG_DIR` of the terminal that runs `summarizer test`, otherwise `%USERPROFILE%\.claude`). Claude Code reads the login through the link (evidence.md, S1e-1) and writes `.claude.json` through a link onto its target; that a token refresh writes `.credentials.json` through the link is unobserved (plan check S1e-1b). MemBaton uses the user's single login and creates none. `membaton summarizer test` makes this link as it makes the codex `auth.json` link (same function, same handling of what is already at the path, same elevation and Developer Mode rules, and the same elevated-CLI behavior), sends `none` instead of a target when the user's file does not exist or the link cannot be made (no privilege; the claude backend has no fallback home), and sends the target, or `none`, with its `/admin/summarizer/test` request; the daemon records it in `meta` (`summary_claude_cred`).
  3. Neither (no token, and `summary_claude_cred` is `none` or absent): the setup error "Claude has no login for MemBaton: set CLAUDE_CODE_OAUTH_TOKEN in .env, or run `membaton summarizer test` from an elevated terminal or with Developer Mode on". The backend never runs in the user's Claude folder.
  - Without a token, the daemon checks, without opening the target, that the link is a symbolic link to the recorded target before each run (with a recorded target: missing, a regular file or another target is the setup error "the Claude login link is missing or changed") and again after it. A link that a run turned into another kind of file means Claude saved a separate login there and the user's login may no longer work: the run's own outcome stands, and runs then stop with the setup error "the Claude login link was replaced; log in to Claude Code again, then run `membaton summarizer test`".
  - MemBaton's runs keep Claude's token-refresh lock in MemBaton's folder, not the user's (evidence.md, S1e-1), so a refresh at the same moment as one in the user's own sessions can still split the login. This risk is accepted (U34); the link check makes it visible, and an authentication failure stops the backend instead of retrying.
  - The result is one JSON object. With `is_error` false, `structured_output` is the answer (missing: an unusable answer). With `is_error` true: `api_error_status` 401 or 403, or a `result` starting with `Failed to authenticate` or `Not logged in`, is a setup error (with a token: "Claude rejected CLAUDE_CODE_OAUTH_TOKEN in .env; run `claude setup-token` and replace it"; with the link: "Claude rejected the linked login; log in to Claude Code again"); `api_error_status` 429 is a usage limit (below) without a reset time; `api_error_status` 400 is an input fault; the subtype `error_max_structured_output_retries` is an unusable answer; anything else is transient. CLI output that is not one JSON object is transient. Observed so far is only the expired-login result (`api_error_status` null, `Failed to authenticate`); the 400, 401, 403 and 429 statuses, `Not logged in` and the subtype are unobserved for the CLI, and the M3s-c2 real run and later failures record them; the daemon logs only `api_error_status`, the subtype and which fixed prefix matched, never the `result` text (a plan usage limit that comes with `api_error_status` null stays transient).
- `anthropic` and `openai` (API keys): the daemon runs `%SystemRoot%\System32\curl.exe -q --silent --show-error --max-time <limit> --config -` (`-q` first, so no user curl config file is read) and writes the whole request (URL, headers, body, and `write-out = "\n%{http_code}"`) to curl's stdin as a curl config, so no key reaches a command line or a file. The last line of curl's output is the HTTP status; the rest is the body.
  - Anthropic: `POST https://api.anthropic.com/v1/messages` with `x-api-key`, `anthropic-version: 2026-10-21` (evidence.md, S1d), `model`, `max_tokens` 4000, the instructions as `system`, the input as one user message, and `output_config` with the JSON Schema format. Effort `low` sends `output_config.effort: "low"`; effort `none` sends `output_config.effort: "low"` and `thinking: {"type": "disabled"}`. With HTTP 200 the answer is the text of the first `text` block of `content` when `stop_reason` is `end_turn`; any other `stop_reason` (`max_tokens`, `refusal`) is an unusable answer.
  - OpenAI: `POST https://api.openai.com/v1/responses` with `Authorization: Bearer`, `model`, `instructions`, `input`, `reasoning.effort` (`low` or `none`), `text.format` as a strict JSON Schema, `max_output_tokens` 4000 and `store: false`. With HTTP 200 the answer is the `output_text` of the `message` item in `output` when `status` is `completed`; `status` `incomplete`, or a `refusal` content item, is an unusable answer.
  - Status rules, checked in this order (evidence.md, S1e-3; retrying these does not restore access):
    1. Credit or spend limit, a setup error: Anthropic HTTP 402 (`billing_error`), or HTTP 429 whose `error.details.error_code` is `enforced_spend_limit_reached` ("the Anthropic account reached its credit or spend limit"); OpenAI HTTP 429 whose `error.code` is `credit_balance_exhausted`, `organization_spend_limit_exceeded`, `project_spend_limit_exceeded`, `api_key_spend_limit_exceeded` or `organization_usage_limit_exceeded`, or whose `error.type` is `insufficient_quota` ("the OpenAI account reached its credit or spend limit").
    2. HTTP 401, 403 and 404 are setup errors.
    3. HTTP 400 is an input fault. An Anthropic spend limit the user set also answers HTTP 400 (`invalid_request_error`); the fixed sample then fails the same way, so the run ends as a setup error after two calls.
    4. Any other status, or none, is transient.
- An unusable answer is one that arrived but cannot be used: missing, not one JSON object, not matching the schema, cut off, or a refusal (the backend rules above name each backend's signs; an Anthropic `end_turn` without a `text` block and an OpenAI `completed` without a `message` item are missing answers). It is handled as an input fault, so a run sends the input once and the sample at most once; it is never transient on its own, since retrying the same input could repeat paid calls. A transient sample result retries both, within the eight-failure limit.
- An input fault (HTTP 400, a codex file-change item, or an unusable answer) makes the daemon send the fixed `summarizer test` sample once; that call writes its own `summary_log` row (outcome `sample`) and counts toward the cap. If the sample has an input fault too, it is a setup error ("the backend refused the fixed sample", with "; for anthropic this can be a credit or spend limit" added for that backend, or for an unusable sample answer "the model's answers do not fit the schema"). If the sample succeeds, the run is handled as the `rejected` row (offset to the end of the content sent, pending cleared, `fails` reset; `summary_log` outcome `rejected`). Any other sample result is handled as that result (a setup error of any kind, such as HTTP 401, 403 or 404, is a setup error; a usage limit gives the usage-limit row; any other failure gives the transient row). The sample is sent even when the daily cap has been reached, as `summarizer test` is.
- `summarizer.effort` is `low` (default) or `none`. `none` is valid only for `anthropic` and `openai`: neither plan CLI offers a level below `low` (evidence.md), so with a plan backend `none` is a settings error (section 10: the key behaves as its default).
- `summarizer.codex_path` and `summarizer.claude_path` must name an `.exe` (an npm `.cmd` shim would need `cmd.exe`). `membaton summarizer test`, run from the user's terminal, fills an unset path from its own `PATH` (`codex.exe` or `claude.exe`; for a `codex.cmd` shim, the package's bundled `codex.exe`), stores it and prints it, then asks the daemon (`/admin/summarizer/test`) to send one fixed sample, so the test runs as real runs do. It prints the answer, the token counts and the time, and counts toward the daily cap. The test runs while runs are stopped and when the cap is reached; it still writes its `summary_log` row.
- The daemon re-reads `settings.json` for the `summarizer.*` keys when its modification time has changed, before each Stop, each scheduler check and each `/admin/summarizer/test`; other keys still need a daemon restart.
- Debug builds only: `MEMBATON_TEST_SUMMARIZER_URL` replaces the API base URL, for tests against a local server.

### Keys (`~/.membaton/.env`)

- The user creates `~/.membaton/.env`; MemBaton never writes it. Lines are `NAME=value`; blank lines and lines starting with `#` are skipped, and one pair of surrounding quotes is removed. Only `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `CLAUDE_CODE_OAUTH_TOKEN` are read; doctor lists other names as ignored.
- The daemon reads the file at each run, so a change needs no restart. doctor warns when its ACL grants anyone but the user, as for the token file. A token from `claude setup-token` lasts one year (evidence.md, S1e-3): doctor warns when `CLAUDE_CODE_OAUTH_TOKEN` is present and `.env` was last modified more than 330 days ago.
- Values never appear in logs, `summary_log`, error text or doctor output; doctor names only which keys are present.

### Limits, setup errors and notices

- `summarizer.daily_calls` (default 200) caps calls that reached a backend (a process started or a request sent) per UTC day, counted in `summary_log`; once reached, due sessions stay pending until the next day and the cap notice is shown. A row of a run that failed before starting a process or sending a request (a missing executable or key, a transcript that cannot be read) has `latency_ms` NULL; the cap counts the day's rows whose `latency_ms` is not NULL.
- A setup error is a missing executable or key, a login the CLI rejects, a missing or changed Codex login link, no Claude login, a Claude login link that is missing, changed or replaced, a credit or spend limit, a catalog Codex refuses or that lacks the model, HTTP 401, 403 or 404, an input fault or unusable answer that the fixed sample also has, an instruction source, MCP server or tool item the codex backend does not allow, or a refused schema. It stops all runs; the stop and its cause are kept in `meta` (so a restart keeps them). The stop is lifted when `settings.json` or `.env` changes (by modification time) or a `summarizer test` succeeds. Pending sessions keep their state.
- A usage limit (a plan backend's limit: codex `usageLimitExceeded`, claude HTTP 429) pauses all runs until `summary_limit_until` in `meta`: the reset time the backend gave, or 60 minutes after the call when it gave none, or a time not after the call, or one more than 8 days after it. While it lasts no session is due and no content is dropped; `fails` does not grow, so the 5-hour drop of transient failures does not apply. The first run after that time tries again; a limit it meets sets a new time and continues the same pause (`summary_limit_backend` and the pause's notice stay). A successful `summarizer test`, or a change of `settings.json` or `.env`, lifts it earlier. `summarizer test` runs during a pause; a test that meets a usage limit prints it and sets the pause. The pause is kept in `meta`, so a restart keeps it.
- Every call writes one `summary_log` row: time, host, session, backend, model, outcome, input characters, input and output tokens when the backend reports them, and latency. Rows older than 30 days are pruned with the other auxiliary rows (section 6).
- Session-start notices are carried in the session-start answer and shown as a `systemMessage`, joined with the other notices as in section 2. What was shown is kept in `meta` per kind and host:
  - No backend, shown once per host (doctor keeps reporting it): "MemBaton writes no checkpoints by itself: no summarizer is set. Run `membaton config set summarizer.backend <codex|claude|anthropic|openai>`, then `membaton summarizer test`."
  - Setup error, shown once per host for each stop (`summary_stop_ms`), then at most once per UTC day while it lasts: "MemBaton's summarizer is stopped: <cause>. Run `membaton summarizer test`." The cause is one of a fixed set of texts and holds no value from `.env`.
  - Cap reached, at most once per UTC day per host, and not when `summarizer.daily_calls` is 0: "MemBaton's summarizer reached its daily limit of <n> calls; summaries wait until 00:00 UTC. Change it with `membaton config set summarizer.daily_calls <n>`."
  - Usage limit, once per host for each pause: "MemBaton's summarizer reached the <backend> usage limit; summaries wait until <HH:MM> UTC." When the end is not on the current UTC day, the time is written `<YYYY-MM-DD HH:MM>`.
