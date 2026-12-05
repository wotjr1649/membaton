# 0001 MemBaton PoC: Specification (closed)

- Status: history. Revision 17 was the last approved revision; at the closing re-baselining its implemented contracts moved to [docs/specs/](../../specs/). This file keeps only the contracts not yet proven, under their original section numbers so that references to "spec section N" still find their owner. Successor changes restate the contracts they will prove; this file is not edited further.
- Section 15 (clarifications from building M1) was folded into the topic files.

## 1. Process structure

Implemented contracts: [docs/specs/daemon.md](../../specs/daemon.md)

Unproven (setup, autostart, doctor, upgrade, the start-failure notice and the management CLI are not built; the Codex cold-start timing is not measured):

| Install location | Fixed at `%LOCALAPPDATA%\Programs\membaton\membaton.exe`. Hooks and the plugin use this path, so Codex hooks are not re-approved |
| Autostart | `membaton autostart enable` registers `membaton.exe ensure` in HKCU Run and also starts the daemon right away. setup only prints this command |
| Start-failure notice | If session-start cannot confirm the daemon within 3 seconds, it emits one line. On both hosts it shows the user "MemBaton could not start its daemon. Run `membaton doctor`." as a JSON `systemMessage` (Codex docs: SessionStart `systemMessage` is shown as a UI warning. Claude shows it as `SessionStart:<source> says: …`, M0b B1, read on screen). Before emitting it, session-start names the cause when it can. Only while the `daemon.lock` test shows no daemon and nothing answers HTTP on the port, it test-binds `127.0.0.1:<port>` with `SO_EXCLUSIVEADDRUSE` (never `SO_REUSEADDR`) and closes it at once; the daemon retries a failed bind for up to 1 second, so a daemon starting at that moment does not lose its port to the test. If the port lies in an excluded range (section 2), the text is "MemBaton could not start its daemon: port <port> is reserved by Windows."; on WSAEADDRINUSE (10048), after one retry 200 milliseconds later (two session-starts may test at once), "… port <port> is in use by another program."; on WSAEACCES (10013) "… port <port> is held or denied by another program (error 10013)."; on any other bind error "… port <port> cannot be used (error <code>).". Each adds "Run `membaton setup` to choose another port." A successful test bind keeps the general text. It is shown once per session; since there is no daemon, the hook remembers it with a marker file `~/.membaton/state/notice-<first 16 characters of SHA-256(host|session_id)>`. |
| Ensure (`ensure`), unproven parts | doctor reports the cause and how to stop it, together with the pid in the lock file. [...] , or if the daemon needs more than about 4 seconds (derived from the 3-second session-start wait and the 1-second grace in the Codex source, not measured; M4 measures the real start time): session-start stops waiting after 3 seconds (and shows the start-failure notice although the daemon is still starting), and the tool list waits at most 1 second more; hook injection still works, and the tools appear from the next session. autostart keeps this rare; doctor and the docs describe the limit |
| Upgrade | Stop the daemon → rename the existing exe to `.old` → copy the new exe → `membaton setup codex --print` refreshes the helper copy in `~/.membaton/bin` → `ensure` |

- shortcut (the part about autostart): A console window may flash briefly at logon through HKCU Run. If that is a nuisance, add a separate windowless executable.
- Management CLI commands (except `daemon`, `setup`, `uninstall`, `doctor`) work through the daemon API after `ensure`. If there is no daemon, `doctor` opens the DB read-only and runs only `integrity_check`.

## 2. Network and authentication

Implemented contracts: [docs/specs/network-auth.md](../../specs/network-auth.md)

Unproven (setup and doctor are not built):

- (port bullet, setup's part) setup does not change the port while the daemon runs on another one (the port in `daemon.lock`, section 1); it asks for `membaton daemon stop` first. It stores the result as `daemon.port` and writes it into the host snippets. After that the port never changes on its own; doctor repeats the checks and names setup as the fix.
- (/health bullet, last sentence) doctor reports when the stored `daemon.port` differs from the port in MemBaton's generated Claude plugin or the running daemon's port (`daemon.lock`).
- (header helper bullet, last sentences) A snippet whose URL was left on the old port while its helper line was updated by hand would still send it; doctor compares the port in the URL and in the helper file name of the `membaton` entry in `~/.codex/config.toml` (read only) with the effective port, and checks that the entry lists the four variables.
- (Codex helper bullet, setup's and doctor's part) So setup copies `membaton.exe` to `~/.membaton/bin/mcp-headers-codex-<port>.exe`; an executable whose file name has this form acts as `mcp-headers --host codex --port <port>`. When setup moves the port it deletes the other copies, so a snippet left on an old port names a missing helper and Codex sends no credential. Codex releases without `http_headers_helper_env_vars` are not supported; setup and doctor check `codex --version` against the first release that has it (evidence.md). setup writes the copy to a temporary file in `~/.membaton/bin` and renames it, warns when an existing copy is in use and, if replacing it fails, keeps the old copy, reports it and exits with a non-zero code; it deletes only files named `mcp-headers-codex-<digits>.exe` there, and gives `bin` the token file's user-only ACL; doctor compares each copy's SHA-256 with the installed executable.
- (token bullet, last sentence) doctor distinguishes the 401 cause (file missing, value mismatch, helper failure).
- (proxy "Residual" bullet) Of the sentence ending "hides the proxy variables from the copy": "doctor reads only `~/.codex/config.toml`"; and of the sentence ending "reach that proxy": "doctor warns when a system proxy is set (`ProxyEnable`, `AutoConfigURL` or `AutoDetect` under Internet Settings, or a WinHTTP proxy) and when `features.respect_system_proxy` is true in `~/.codex/config.toml` (read only)."
  - doctor reports an uncovered setting in its own environment and a Windows system proxy (`netsh winhttp show proxy`, and `ProxyEnable` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings`).
- (threat model, residual risk bullet, last sentence) The per-user port and setup's port checks reduce accidental collisions, and doctor detects them.

## 3. Host integration contract

Implemented contracts: [docs/specs/hosts.md](../../specs/hosts.md)

The unproven parts: the plugin, hooks and Codex snippets that `setup` is to print or write, and the start-failure notice.

### Common to hook processes (item 4, whose start-failure notice is not built)

4. A failure does not block the host. It ends with exit code 0 and logs to `~/.membaton/logs/hook.log`. The only output exceptions are the start-failure notice of section 1, the proxy notice of section 2 and the summarizer notices of section 16.

### Claude Code: local plugin

- `membaton setup claude` creates the plugin (including a local marketplace) in MemBaton's own folder `~/.membaton/claude-plugin/` and prints the install commands (`claude plugin marketplace add …`, `claude plugin install …`). It does not edit Claude settings files directly. The executable path and the port are put in as absolute values at generation time. The plugin is copied into the Claude cache at install, so the exe is not located through a `${CLAUDE_PLUGIN_ROOT}` relative path.
- Plugin MCP server

```json
{"type": "http", "url": "http://127.0.0.1:<port>/mcp",
 "headersHelper": "<cmd form of the exe> mcp-headers --host claude --port <port>"}
```

  - The command line holds no value the user or model can set. If the project path were put in as `${CLAUDE_PROJECT_DIR}`, Claude would substitute it before running the shell, so a legitimate folder name containing a single quote would allow command injection (proven in bash and pwsh).
  - (Header helper command form, the rest of the bullet "Claude runs the header helper through `cmd.exe`".) setup therefore writes the cmd form `"C:\…\membaton.exe"`, whose only path is the install path setup decided, and rejects a path that contains any of `&`, `(`, `)`, `^`, `%`, `"`, `;`, `,`, `@`, `<`, `>`, `|`, `!` or `=`. If rejected, setup suggests a different install path.
- Plugin hooks (`hooks/hooks.json`, exec form `command` + `args`)

| Event | args | timeout |
| --- | --- | --- |
| SessionStart(`startup|resume|clear|compact|fork`) | `["hook","claude","session-start"]` | 10 s |
| UserPromptSubmit | `["hook","claude","prompt"]` | 5 s |
| Stop | `["hook","claude","stop"]` | 5 s |
| StopFailure | `["hook","claude","stop"]` | 5 s |

- The exec form runs without a shell, so paths with spaces or Korean are safe (M0 confirmed).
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

## 4. Work scope and session binding

Implemented contracts: [docs/specs/scope-session.md](../../specs/scope-session.md)

Unproven (doctor is not built): in the Claude bullet of "Session binding", after "this is logged in `hook.log`": "; doctor reports it from the recent log."

## 5. Data model

Implemented contracts: [docs/specs/storage.md](../../specs/storage.md)

None.

## 6. Lifetime rules

Implemented contracts: [docs/specs/storage.md](../../specs/storage.md)

- Item 1: the list of recall paths also names `export`: "(search, id lookup, injection, delta, checkpoint source check, export)". The only ways to see forgotten rows are the CLI management paths (`list --forgotten`, `inspect`, `restore`).
- Item 6, second bullet, first clause: "Then the daemon briefly stops all of its own read connections and runs FTS5 `optimize` and `wal_checkpoint(TRUNCATE)`." (the library runs `optimize` and the checkpoint; stopping the daemon's own read connections is not built).
- Item 7 heading: "prune (at daemon start and then once an hour; CLI)". In the jump state record: "doctor warns."
- Item 9, second sentence: "Existing records are recomputed only by an explicit command that has gone through `membaton retention apply --dry-run`."

- Items 5 and 6 of the forget rules ([storage.md](../../specs/storage.md)) name the CLI commands `membaton restore <forget_root_id>` and `forget --purge`; the policy functions are built, the commands are not.

## 7. Checkpoint contract

Implemented contracts: [docs/specs/injection.md](../../specs/injection.md)

- "Basis: ... the rejection rate is recorded in M6." (the measured rejection rate)
- "Period views (daily, weekly) are built when checkpoints are queried grouped chronologically. No summary is stored separately."

## 8. Injection contract

Implemented contracts: [docs/specs/injection.md](../../specs/injection.md)

- "This is calibrated in M6 against the actual `input_tokens` difference."
- "Inject only into the main agent."

## 9. MCP tools

Implemented contracts: [docs/specs/mcp-tools.md](../../specs/mcp-tools.md)

None.

## 10. Settings contract

Implemented contracts: [docs/specs/settings.md](../../specs/settings.md)

- (Keys bullet) `$schema` points to `~/.membaton/settings.schema.json` generated with schemars.
- (Test-only variables) `MEMBATON_TEST_CLOCK_OFFSET_MS` ([settings.md](../../specs/settings.md)): its use in the M5 expiry test, and accepting a jump under the jump rule with `membaton prune`.
- (Test-only variables, under `MEMBATON_TEST_HOME`) `autostart` is refused when this variable is set (because it uses HKCU).

## 11. Search

Implemented contracts: [docs/specs/search.md](../../specs/search.md)

- Lindera is added as a cargo feature only if bigram falls short of the predefined criterion in the M5 evaluation (plan.md M5).
- (Verb conjugation bullet) "This is a known limitation and is measured in M5." The limitation itself is in search.md; the M5 measurement is not done.

## 12. Security

Implemented contracts: [docs/specs/network-auth.md](../../specs/network-auth.md)

None.


Unproven text of the groups B sections. Section 15 items for these sections were all implemented and moved into the specs.

## 13. CLI

Implemented contracts: [docs/specs/cli.md](../../specs/cli.md)

Built: `daemon run|stop|status`, `hook`, `mcp-headers`, `ensure`, `summarizer test`. Everything else below is unbuilt (the `settings` library has `set`, and the policy layer has `prune`, but no `config` or `prune` command is wired).

`daemon run|stop|status`, `hook <claude|codex> <session-start|prompt|stop>`, `mcp-headers --host <claude|codex> --port <port>`, `ensure`, `autostart enable|disable`, `status`, `search`, `list [--forgotten]`, `inspect`, `decision add`, `forget [--purge]`, `restore`, `prune [--dry-run]`, `retention apply [--dry-run]`, `config get|set`, `export --json`, `summarizer test`, `doctor`, `setup claude`, `setup codex --print`, `uninstall --print`

- `setup claude` writes only `~/.membaton/claude-plugin/` and `daemon.port` in `~/.membaton/settings.json`, and prints the install commands. `setup codex --print` writes only the helper copy in `~/.membaton/bin` (it acts as `mcp-headers --host codex --port <port>`, section 2) and `daemon.port`, and prints the Codex snippets; it never edits Codex's configuration.
- `doctor` checks: daemon response and `/health` proof, version match, port excluded ranges, dynamic range and occupant, token file and `bin` ACLs, 401 cause, proxy variables in its own environment and a Windows system proxy, the Codex release (`http_headers_helper_env_vars`), the Codex helper copy (present, SHA-256 equal to the installed executable), the `membaton` entry in `~/.codex/config.toml` (read only: URL port, file-name port, the four variables, `features.respect_system_proxy`), settings file errors, prune stop and clock warning, DB `integrity_check`, HKCU Run registration, install path, git path, and the summarizer (backend, model, executable paths, the `.env` keys present, its ACL and its age when a Claude token is present, the Codex and Claude login links, calls today against the cap, the last failure, a usage-limit pause, `rejected` runs in the last 7 days, `format_unknown`).
- `uninstall --print` only prints the HKCU Run removal, the Claude plugin removal commands, instructions to remove the Codex hook and MCP configuration snippets, and the command to delete `~/.membaton`.

## 14. What must be preserved

Implemented contracts: [docs/specs/hosts.md](../../specs/hosts.md)

- (First bullet, last sentence) The user installs the Claude plugin with the printed commands.


## 16. Summarizer

Implemented contracts: [docs/specs/summarizer-runs.md](../../specs/summarizer-runs.md), [docs/specs/summarizer-backends.md](../../specs/summarizer-backends.md)

Everything in section 16 is built (M3s-a to M3s-c3) and covered by tests or recorded real runs, except the following, which stays here as unproven text. Each quoted sentence was left out of the specs files, or shortened there.

- Doctor (M4, not built), left out of the specs files:
  - Session state / Input: "A run that finds no known record in more than 64 KB of new content logs `format_unknown`, which doctor reports."
  - Codex login: "When the link cannot be made (no `auth.json` there, as with a keyring login, or no symbolic-link privilege), the backend runs in that recorded home, and doctor and the test output say so."
  - Keys: "Only `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `CLAUDE_CODE_OAUTH_TOKEN` are read; doctor lists other names as ignored."
  - Keys: "doctor warns when its ACL grants anyone but the user, as for the token file. A token from `claude setup-token` lasts one year: doctor warns when `CLAUDE_CODE_OAUTH_TOKEN` is present and `.env` was last modified more than 330 days ago."
  - Keys: "Values never appear in logs, `summary_log`, error text or doctor output; doctor names only which keys are present."
  - Notices: "No backend, shown once per host (doctor keeps reporting it)".
- Codex turn end, unverified: "This covers a Claude turn the user interrupted, which fires no Stop, a Codex turn that failed if Codex ends it with `task_complete` or `turn_aborted` (unverified), and a host closed or killed mid-turn."
- Codex failed turn, not observed: "The failed turn's shape (`Turn.error` with `codexErrorInfo`) comes from the app-server schema; no failed turn has been observed."
- Claude token refresh through the link (plan check S1e-1b, deferred): "that a token refresh writes `.credentials.json` through the link is unobserved (plan check S1e-1b)". A link that the refresh replaces reopens the choice of [U34](../../specs/decisions.md) option C.
- Claude CLI error results, not observed: "Observed so far is only the expired-login result (`api_error_status` null, `Failed to authenticate`); the 400, 401, 403 and 429 statuses, `Not logged in` and the subtype are unobserved for the CLI, and the M3s-c2 real run and later failures record them". The classification of those results is built and tested against a fake executable only.
- Real-host checks of the Codex `Interrupt` hook and host-process recording ([summarizer-runs.md](../../specs/summarizer-runs.md); M4, `setup codex --print` not built): Esc on the real Codex, and a `taskkill /F` of the real `codex.exe` during a tool call.
