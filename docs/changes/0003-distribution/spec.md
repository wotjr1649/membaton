# 0003 Distribution, install and update: Specification

- Status: draft revision 2 (U46, U47) for audit cycle 1; not approved.
- Relies on the [specs](../../specs/) daemon, hosts, network-auth, scope-session, settings, cli and summarizer-backends, and on decisions D6, U4, U6, U16 (its hashed port replaced by U46), U17, U22, U24 and U39 to U47. It states only what changes; each section names the text it replaces or adds at closing; new topics go to a new `docs/specs/distribution.md`. Of the unproven contracts of [0001](../0001-membaton-poc/spec.md) sections 1 to 3 and 13 it keeps only what it restates.
- "Install folder" is `<Known Folder LocalAppData>\membaton\bin`; "the exe" is `membaton.exe` there. With a test home (debug builds) it is `<test home>\install\bin`.

## 1. Release

Adds: distribution.md (Release).

- A release `v<X.Y.Z>` (`Cargo.toml`'s version) carries `membaton.exe`, `membaton.exe.sha256` (64 lowercase hex, a newline) and a build-provenance attestation of the exe (`gh attestation verify membaton.exe -R wotjr1649/membaton`).
- Build: `.github/workflows/release.yml`, started only by the user (`workflow_dispatch` on `main`), on a GitHub-hosted Windows runner: release build and `cargo test` (`--locked`), `--version` must name X.Y.Z, then hash, attestation and a draft release with both files. It pushes nothing.
- Two commits: A sets the version (`Cargo.toml`, manifests) and is built; the user's `scripts/release.py <X.Y.Z>` fetches the draft's files with `gh`, checks hash and attestation, and commits B on A changing only both `release.json`. The user pushes B, publishes the draft as tag `v<X.Y.Z>` on B (notes name A as the build commit) and pushes both catalogs' `membaton` entry to `wotjr1649/marketplace`: `git-subdir`, this repository, path `plugin/claude` or `plugin/codex`, ref `v<X.Y.Z>`, sha B. `release.py` prints these steps; it pushes nothing.
- `release.json`: `{"version": "X.Y.Z", "api": <daemon API>, "url": "https://github.com/wotjr1649/membaton/releases/download/vX.Y.Z/membaton.exe", "sha256": "<64 hex>"}`. Accepted only at most 4 KB, with `version` three dot-separated numbers, `api` a positive integer, `sha256` 64 lowercase hex and `url` exactly as built from `version`. Versions compare numerically, field by field.

## 2. Plugins

Adds: distribution.md (Plugins). Replaces: in overview.md (Host connection) "Recommended hooks: Claude uses the exec form …".

- `plugin/claude/`: `.claude-plugin/plugin.json` (name `membaton`, version X.Y.Z), `hooks/hooks.json`, `.mcp.json` (section 4), `scripts/install.ps1`, `release.json`. `plugin/codex/`: `.codex-plugin/plugin.json` (same name and version; it names the hooks file if Codex needs it named, D0), `hooks/hooks.json`, `scripts/install.ps1`, `release.json`. It holds an MCP entry only as section 4 says.
- A release changes only the manifests' `version` and `release.json` (so each update asks Codex users for `/hooks` approval again, [U43](../../specs/decisions.md)); other files change only when needed. Both `install.ps1` and both `release.json` are equal byte for byte.
- No plugin file holds a user name, a path outside the plugin or a port other than the default 43851.

## 3. Hook launch and first install

Replaces: in hosts.md the opening command-hook sentence, "The parent of the hook process is the Claude process …" and item 4's output exceptions; in scope-session.md "for Claude the parent process". Adds: distribution.md (Install).

- Each hook runs a fixed line in the host's hook shell: if `%LOCALAPPDATA%\membaton\bin\membaton.exe` (hook environment) exists, `hook <host> <event>` with input and output passed through unchanged; else session-start runs the bootstrap, the others exit 0.
  - Claude (`hooks/hooks.json`, string `command`, run by Git Bash, hosts.md): `m="$LOCALAPPDATA/membaton/bin/membaton.exe"; if [ -f "$m" ]; then "$m" hook claude <event>; fi`; session-start adds before `fi`: `elif [ -n "$CLAUDE_PLUGIN_ROOT" ]; then powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$CLAUDE_PLUGIN_ROOT/scripts/install.ps1"`. Events, args and timeouts as 0001 section 3: SessionStart (`startup|resume|clear|compact`) 10 s, UserPromptSubmit 5 s, Stop 5 s, StopFailure (`hook claude stop`) 5 s.
  - Codex (`hooks/hooks.json`, `commandWindows`, run by PowerShell, 0001 checks; `command` holds the same text): `$m = "$env:LOCALAPPDATA\membaton\bin\membaton.exe"; if (Test-Path -LiteralPath $m) { & $m hook codex <event> }`; session-start adds `elseif ($env:PLUGIN_ROOT) { powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$env:PLUGIN_ROOT\scripts\install.ps1" }`. SessionStart 10 s, UserPromptSubmit 5 s, Stop 5 s, Interrupt (`hook codex stop`) 3 s.
- Claude's host process (recorded in the session row, matched against the helper's list) is the hook's nearest ancestor whose image name is none of `bash.exe`, `sh.exe`, `cmd.exe`, `powershell.exe`, `pwsh.exe` (within `MAX_WALK`; none: logged, not recorded). Codex's rule is unchanged.
- Bootstrap (`install.ps1`, Windows PowerShell, part of Windows 11): validates the plugin's `release.json` (section 1); exits 0 if the exe exists; else downloads the URL (7-second limit) to `membaton.<pid>.download` in the install folder, checks its SHA-256, moves it to `membaton.exe` without overwriting (a file already there wins), and prints one JSON `systemMessage`: "MemBaton <version> was installed in %LOCALAPPDATA%\membaton\bin and starts with your next session; run `membaton.exe setup` there to finish." or "MemBaton could not be installed (<cause>); it tries again at the next session start." It deletes its download on failure, never starts the exe, exits 0; a test-only `-Source <file>` replaces the download.
- The first session sees that notice and no injection; its later hooks start the daemon and log the unregistered session. On Codex nothing runs before `/hooks` approval.
- hosts.md item 4 exceptions become: the start-failure (section 8), update (section 7), proxy and summarizer notices.

## 4. Port and MCP entries

Replaces: in network-auth.md the per-user port bullet (U16's hashed port), the per-user port and range 41000-48999 of its setup bullet, and the Claude form of the helper's `--port` check; in settings.md the `daemon.port` default; the 0001 plugin MCP block. Adds: distribution.md (Port).

- The effective port is `daemon.port`, else `43851` ([U46](../../specs/decisions.md)); a test home still needs `daemon.port`.
- Claude: `plugin/claude/.mcp.json` holds `{"mcpServers": {"membaton": {"type": "http", "url": "http://127.0.0.1:${MEMBATON_PORT:-43851}/mcp", "headersHelper": "\"%LOCALAPPDATA%\\membaton\\bin\\membaton.exe\" mcp-headers --host claude --port env"}}}`. Claude expands `${VAR:-default}` in the URL (Claude Code docs, "Environment variable expansion") and runs the helper through `cmd.exe`, which expands `%LOCALAPPDATA%` to the fixed path. With `--port env` the helper takes the URL's port from its own environment, `MEMBATON_PORT` when set (not all digits: `Bearer invalid`), else 43851, and compares it with the effective port as the numeric `--port <n>` does today. Setup prints the `permissions.allow` entry for the plugin's tools.
- Codex: a plugin MCP entry only if H2 shows Codex passing the four `http_headers_helper_env_vars` from the plugin layer and starting the helper copy directly (its parent check); the spec then states it. Otherwise setup adds network-auth.md's `[mcp_servers.membaton]` with the actual port (URL, absolute helper-copy path, the four variables, `default_tools_approval_mode = "approve"`): by `codex mcp add` after consent if H2 shows it writes every key, else printed for `~/.codex/config.toml`.
- Setup's port (network-auth.md checks unchanged): a usable stored `daemon.port` is kept; else 43851 when it passes; else the next passing port in 43851-43950, stored as `daemon.port`; none: setup stops and says so. When the effective port is not 43851, setup asks to set the user variable `MEMBATON_PORT` to it (HKCU `Environment`, then a `WM_SETTINGCHANGE` broadcast); when it is 43851, to delete a differing one. Without consent it prints the command. Hosts started earlier keep the old value until restarted from a new terminal; setup says so.

## 5. `membaton setup`

Replaces: in settings.md "MemBaton writes the file only when `membaton summarizer test` stores an executable path" (setup also stores `daemon.port`); in cli.md the command list. Adds: distribution.md (Setup), restating 0001 section 2's setup rules (no port change while a daemon runs on another port; the helper copy by temporary file and rename; only `mcp-headers-codex-<digits>.exe` of other ports deleted; `bin` with the token's ACL).

- Refused elevated. Each consent is a `y`/`N` console question; without a console the answer is no and the command is printed.
- Steps: (1) The exe: none installed, or the running file is newer: install it by section 7's swap and handoff (copying itself); else skip, naming the version kept. (2) Port and `MEMBATON_PORT` (section 4), the token and the Codex helper copy. (3) PATH ([U47](../../specs/decisions.md)), after consent: append `%LOCALAPPDATA%\membaton\bin` to the user `Path` in HKCU `Environment` (its value type kept) when no entry equals it, case-insensitively after expansion, then broadcast `WM_SETTINGCHANGE`; hooks never use PATH. (4) For each host whose executable `summarizer detect` finds: if the host's plugin list lacks `membaton`, ask, then add the marketplace `wotjr1649/marketplace` and install the plugin with the host's commands (Claude's brings its MCP entry); for Codex the MCP entry of section 4. Codex: print "Start Codex, open /hooks and approve the MemBaton hooks; Codex asks again after each MemBaton update." (5) Autostart (section 6) after consent. (6) End with "Next: choose a summarizer. Run `membaton summarizer detect`." (the U40 wizard replaces this in 0006).
- Each step prints what it did or skipped; a failed host command is reported and setup goes on (exit 1).

## 6. Autostart and uninstall

Adds: distribution.md (Autostart, Uninstall), restating 0001 sections 1 (Autostart, its shortcut) and 10.

- `membaton autostart enable`: HKCU `Software\Microsoft\Windows\CurrentVersion\Run` value `MemBaton` = `"<exe>" ensure`, then `ensure`; `disable` deletes the value. Refused with a test home or when elevated.
- `membaton uninstall` (refused elevated): stops the daemon; deletes the Run value; removes setup's PATH entry and `MEMBATON_PORT`; after consent per host runs the plugin uninstall command; prints the Codex `config.toml` lines to delete and the marketplace removal commands (it may hold other plugins); deletes the helper copies and the install folder, the running exe by a detached `cmd.exe` once it ends. It keeps `~/.membaton` (memory, settings, `.env`, token, logs) and prints the command that deletes it.

## 7. Update and handoff

Replaces: in daemon.md the Version row and, in the Ensure row, "it starts its own executable (`current_exe`)". Adds: distribution.md (Update).

- Check: after its output, session-start reads `release.json` in `CLAUDE_PLUGIN_ROOT` or `PLUGIN_ROOT` (invalid or absent: logged). Newer than the exe: unless the guard blocks, it starts `<exe> upgrade <release.json path>` detached as `ensure` starts the daemon (breakaway refused: logged). Equal: nothing. Older: no download; when its `api` differs from the exe's, session-start adds "The MemBaton plugin <version> is older than MemBaton <version>; run `membaton update`." to its `systemMessage`.
- Upgrader (internal `upgrade`): holds `~/.membaton/upgrade.lock` (as `daemon.lock`; held: exit). Guard in `~/.membaton/state/upgrade.json` (target, attempts, outcome, cause): a target is tried at most once per 10 minutes and 3 times in all; a newer target, `update` or `setup` resets it. It downloads with System32 `curl.exe` (HTTPS only, redirects too, at most 64 MiB, 300 s) to a temporary file in the install folder; SHA-256 must match and `<file> --version` name the target; then swap and handoff.
- Swap (also setup's): `membaton.exe` renamed to `membaton.old-<ms>.exe` and the new file renamed in; likewise each helper copy, from a temporary copy beside it. A rename refused by a sharing violation or access denial is retried every 500 ms for up to 20 s; a failure restores everything renamed so far. `*.old-*.exe` in both folders are deleted (files in use skipped) after every swap and at daemon start.
- Handoff: read `meta.schema_version` read-only; if a daemon answers with a correct proof, `/admin/shutdown` and wait up to 10 s for a free `daemon.lock`; start the exe as the daemon on the same port (bind and migration as today); wait up to 10 s for `/health` with a correct proof and the target version. A hook's `ensure` starting the new exe meanwhile gives the same result.
- Rollback when that check fails: stop the new daemon (`/admin/shutdown`, or end the pid in `daemon.lock` if its image is the exe and it does not answer); if `schema_version` changed, keep the new exe and record the cause with the backup's path; otherwise swap the old exe and copies back and start the old daemon. Outcomes (`updated`, `rolled_back`, `failed`, `failed_after_migration`) go to `upgrade.json` and `hook.log`; while the latest is not `updated`, session-start adds "MemBaton could not update to <version>: <cause>. Run `membaton doctor`." to its `systemMessage`.
- Versions never go down: nothing installs an older exe; `ensure` (below) never replaces a newer daemon.
- `ensure` starts the exe (`current_exe` with a test home or when the exe does not exist). On an `api` mismatch it replaces the daemon only when it runs as the exe and the daemon's `version` is older than its own; otherwise it starts nothing and its cause names both versions. Start storm guard: starts are kept in `~/.membaton/state/starts` (the last 10); after 5 within 10 minutes `ensure` starts none until the oldest is 10 minutes old (cause "the daemon was started 5 times in 10 minutes").
- `membaton update`: after consent per host, runs its marketplace and plugin update commands (D0), resets the guard, and says the exe follows at the next session start. No background check.

## 8. Start-failure notice

Adds: hosts.md (Common to hook processes), restating 0001 section 1's start-failure notice whole (texts, test bind, causes, `notice-` marker). A start storm (section 7) gives "MemBaton could not start its daemon: it was started 5 times in 10 minutes. Run `membaton doctor`."

## 9. `membaton doctor`

Adds: distribution.md (Doctor), cli.md; restates 0001 sections 2, 4, 13 and 16's doctor items, without the Claude login link (U38) and the generated plugin.

- Changes nothing, needs no daemon (then `integrity_check` on a read-only database); key names, never values; exit 1 on an error item.
- Items: daemon answer and proof; exe, daemon and plugin versions (host caches, read only); install folder, `LOCALAPPDATA` against the Known Folder, `*.old-*.exe`; `upgrade.json`, start storm; port (stored, effective, ranges, occupant, `daemon.lock`); token and `bin` ACLs, 401 cause; proxies; Codex release; helper copies' SHA-256; the Codex entry in `config.toml` (read only: ports, the four variables, `respect_system_proxy`); `MEMBATON_PORT` (user variable and own environment) against `daemon.port`; the PATH entry; settings errors, prune stop, clock; HKCU Run; git path; unmatched Claude sessions in `hook.log`; the summarizer items of 0001 section 16 and the list, models, paths, stops and pauses.

## 10. 0002 leftovers

Replaces: in summarizer-backends.md the elevated `summarizer test` bullet's message; the two rules stated twice below.

- An elevated `summarizer test` without `codex` prints "From an elevated terminal only the codex login link is made; nothing was tested. Run `membaton summarizer test` from a normal terminal." (exit 0, as today).
- The two timing tests of `tests/hookcli.rs` (`with_no_daemon_prompt_and_stop_end_within_1_5_seconds_with_no_output`, `hook_latency_of_codex_prompt`) move to `tests/hook_timing.rs` and run alone.
- The two rules stated twice (0002 closing review) each keep one file, linked from the other: that a successful `summarizer test` lifts that backend's stop and pause stays in summarizer-runs.md (Limits) and summarizer-backends.md (`summarizer test`) links to it; when the `summarizer.*` keys are re-read stays in summarizer-backends.md and summarizer-runs.md (Runs) links to it.

## 11. Design choices

- GitHub Actions (chosen), not a local build: the attestation needs the workflow's identity. Two commits per release: the hash exists only after a build that is not reproducible.
- Hooks in each host's shell, resolving `LOCALAPPDATA` at run time (chosen). Rejected: the exec form (an absolute path differs per user), PATH (absent before setup and in hosts started earlier, no bootstrap; U47), a launcher in the plugin (a second executable).
- `--port env` for Claude's helper (chosen): the docs name URL, command, args, env and headers for expansion, not `headersHelper`, so the helper reads `MEMBATON_PORT` itself; if H2 shows `headersHelper` expanded, `--port ${MEMBATON_PORT:-43851}` may replace it.
- Bootstrap in Windows PowerShell (chosen): on every Windows 11, with JSON, hashing and download. Rejected: cmd with `curl.exe` and `certutil` (no JSON parser).
- No daemon in the installing session; a detached upgrader after session-start (chosen): download, scan and daemon start exceed the 10-second hook limit, and a session-start stopping its own daemon would lose its registration.
- Rollback ruled by a `schema_version` change during the handoff (chosen), not a schema table: the old exe refuses other schemas (`src/db.rs`).
- Two plugin folders (chosen): both hosts read `hooks/hooks.json` and need different lines.

## 12. Proof this change needs

0001 evidence is reference only. Before code, host checks H1 to H6 ([plan](plan.md) D0) observe the hook lines, the MCP entries, the bootstrap time, the same-port bind after shutdown with live connections (if the 1-second bind retry fails, handoff starts get a longer one), the plugin commands and Codex's approval rule; a differing result revises the spec first. Tests cover the rest; the user runs the Claude checks and every push and release.
