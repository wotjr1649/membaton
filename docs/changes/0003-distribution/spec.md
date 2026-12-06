# 0003 Distribution, install and update: Specification

- Status: draft revision 3 for audit cycle 1, revised after pass 1; not approved.
- Relies on the [specs](../../specs/) daemon, hosts, network-auth, scope-session, settings, cli, summarizer-backends, summarizer-runs and overview, and on decisions D6, D14, U4, U6, U16 (its hashed port replaced by U46), U17, U22, U24 and U39 to U47. Sections name what they replace or add at closing; new topics go to a new `docs/specs/distribution.md`. Of [0001](../0001-membaton-poc/spec.md)'s unproven contracts (sections 1 to 3, 13) it keeps only what it restates.
- Install folder `<LocalAppData>\membaton\bin`, holding "the exe" `membaton.exe`: hooks and `install.ps1` take LocalAppData from the `LOCALAPPDATA` variable, Rust code from the Known Folder, or with a test home (debug builds) `<test home>\install`, which tests also set as `LOCALAPPDATA`. `install.ps1` refuses, naming the cause, when `$env:LOCALAPPDATA` differs from `[Environment]::GetFolderPath('LocalApplicationData')` (its test-only `-InstallDir` replaces both); doctor reports a difference. Residual: a project's host configuration setting `LOCALAPPDATA` chooses the exe its hooks run (such configuration already runs code as the user).

## 1. Release

Adds: distribution.md (Release).

- Release `v<X.Y.Z>` (`Cargo.toml`'s version): `membaton.exe`, `membaton.exe.sha256`, a build-provenance attestation.
- Build: `.github/workflows/release.yml`, started only by the user (`workflow_dispatch` on `main`), GitHub-hosted Windows runner, actions pinned to commit SHAs, least permissions per job, no cache: `--locked` release build and tests, `--version` must name X.Y.Z, then hash, attestation and a draft release. It pushes nothing.
- Two commits: A sets the version and is built; the user's `scripts/release.py <X.Y.Z>` fetches the draft's files with `gh`, checks the hash and runs `gh attestation verify membaton.exe -R wotjr1649/membaton --signer-workflow wotjr1649/membaton/.github/workflows/release.yml --source-ref refs/heads/main`, and commits B on A changing only both `release.json`. The user pushes B, publishes the draft as tag `v<X.Y.Z>` on B (notes name A) and pushes both catalogs' `membaton` entry to `wotjr1649/marketplace`: `git-subdir`, path `plugin/claude` or `plugin/codex`, ref `v<X.Y.Z>`, sha B. `release.py` pushes nothing.
- `release.json`: `{"version": "X.Y.Z", "api": <daemon API>, "url": "https://github.com/wotjr1649/membaton/releases/download/vX.Y.Z/membaton.exe", "sha256": "<64 hex>"}`; valid only within 4 KB, `version` three numbers, `api` positive, `sha256` 64 lowercase hex, `url` exactly as built from `version`. Versions compare numerically by field.

## 2. Plugins

Adds: distribution.md (Plugins). Replaces: in overview.md (Host connection) "Recommended hooks: Claude uses the exec form …" and, in Tool approval, `mcp__membaton__*` with the plugin's `mcp__plugin_membaton_membaton__*`.

- `plugin/claude/`: `.claude-plugin/plugin.json` (name `membaton`, version X.Y.Z), `hooks/hooks.json`, `.mcp.json` (section 4), `scripts/install.ps1`, `release.json`. `plugin/codex/`: `.codex-plugin/plugin.json` (same name and version; it names the hooks file if H5 shows Codex needs it), `hooks/hooks.json`, `scripts/install.ps1`, `release.json`; no MCP entry.
- A release changes only the manifests' `version` and `release.json` (each update asks Codex for `/hooks` approval again, [U43](../../specs/decisions.md)); both `install.ps1` and both `release.json` are equal byte for byte; no user name, outside path or port but 43851.

## 3. Hook launch and first install

Replaces: hosts.md's opening command-hook sentence, "The parent of the hook process is the Claude process …" and item 4's exceptions; scope-session.md's "for Claude the parent process". Adds: distribution.md (Install).

- Each hook runs a fixed line in the host's hook shell: if the exe exists, `hook <host> <event>` with input and output unchanged; else session-start runs the bootstrap; exit 0 always, also when the exe cannot run. The plugin root is the environment variable `CLAUDE_PLUGIN_ROOT` or `PLUGIN_ROOT`, never Claude's `${CLAUDE_PLUGIN_ROOT}` text substitution.
  - Claude (string `command`, run by Git Bash, hosts.md): `m="$LOCALAPPDATA/membaton/bin/membaton.exe"; if [ -f "$m" ]; then "$m" hook claude <event> || true; fi`; session-start adds before `fi`: `elif [ -n "$CLAUDE_PLUGIN_ROOT" ]; then powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$CLAUDE_PLUGIN_ROOT/scripts/install.ps1" || true`. SessionStart (`startup|resume|clear|compact|fork`, as 0001) 10 s, UserPromptSubmit 5 s, Stop 5 s, StopFailure (`hook claude stop`) 5 s.
  - Codex (`commandWindows`, run by PowerShell; `command` holds the same text): `$m = "$env:LOCALAPPDATA\membaton\bin\membaton.exe"; try { if (Test-Path -LiteralPath $m) { & $m hook codex <event> } } catch {}; exit 0`; session-start adds inside `try`: `elseif ($env:PLUGIN_ROOT) { powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$env:PLUGIN_ROOT\scripts\install.ps1" }`. SessionStart 10 s, UserPromptSubmit 5 s, Stop 5 s, Interrupt (`hook codex stop`) 3 s.
- Claude's host process (session row, matched against the helper's list) is the hook's nearest ancestor whose image name is none of `bash.exe`, `sh.exe`, `cmd.exe`, `powershell.exe`, `pwsh.exe` (within `MAX_WALK`; none: logged); Codex's rule stays.
- Bootstrap (`install.ps1`, Windows PowerShell): UTF-8 `[Console]::OutputEncoding`; validates `release.json`; exits 0 without downloading when `membaton.exe` or any `membaton.old-*.exe` exists; deletes `membaton.*.download` older than 1 hour; downloads with System32 `curl.exe --max-time 7` to `membaton.<pid>.download`, checks its SHA-256, moves it to `membaton.exe` without overwriting (a file already there wins) and prints one JSON `systemMessage`: "MemBaton <version> was installed in %LOCALAPPDATA%\membaton\bin and starts with your next session; run `membaton.exe setup` there to finish." or "MemBaton could not be installed (<cause>); it tries again at the next session start." It deletes its download on failure, never starts the exe, exits 0; test-only `-Source <file>` replaces the download.
- The first session gets that notice, no injection; Codex runs nothing before `/hooks` approval.
- hosts.md item 4's exceptions: start-failure (section 8), update (section 7), proxy and summarizer notices.

## 4. Port and MCP entries

Replaces: "per-user port" in network-auth.md (opening, its bullet with U16's hash, the setup bullet with range 41000-48999, the residual) and settings.md (`daemon.port` default, test-home bullet); Claude's `--port <n>` in network-auth.md (header helper) and hosts.md; the 0001 plugin MCP block. Adds: distribution.md (Port); in network-auth.md's residual: after a handoff whose port another process took, hosts send it derived credentials (up to 1 hour).

- The effective port is `daemon.port`, else `43851` ([U46](../../specs/decisions.md)); a test home still needs `daemon.port`.
- Claude: `plugin/claude/.mcp.json` holds server `membaton`, `"type": "http"`, URL `http://127.0.0.1:${MEMBATON_PORT:-43851}/mcp` and the `headersHelper` line (JSON-escaped in the file) `if exist "%LOCALAPPDATA%\membaton\bin\membaton.exe" ("%LOCALAPPDATA%\membaton\bin\membaton.exe" mcp-headers --host claude --port env) else echo {"Authorization": "Bearer invalid"}`: Claude always gets an Authorization header (network-auth.md). Claude expands `${VAR:-default}` in the URL (docs, "Environment variable expansion"); `cmd.exe` expands `%LOCALAPPDATA%`. With `--port env` the helper takes the URL's port from `MEMBATON_PORT` when set and non-empty (not all digits: `Bearer invalid`), else 43851, and compares it with the effective port as `--port <n>` does. Setup prints the `permissions.allow` entry.
- Codex: setup always provides network-auth.md's `[mcp_servers.membaton]` with the actual port (URL, absolute helper-copy path, the four variables, `default_tools_approval_mode = "approve"`): by `codex mcp add` after consent if H2 shows it writes every key, else printed for `~/.codex/config.toml`; the plugin has none (it could hold only 43851).
- Setup's port (network-auth.md checks): a usable stored `daemon.port` is kept; else 43851 if it passes; else the next passing port up to 43950, stored as `daemon.port`; none: setup stops. Effective port not 43851: setup asks to set the user variable `MEMBATON_PORT` to it; 43851: to delete a differing one; without consent it prints the command, and it says hosts started earlier need a new terminal.
- User variables (`MEMBATON_PORT`, `Path`) are written in HKCU `Environment`, then announced by `SendMessageTimeout(HWND_BROADCAST, WM_SETTINGCHANGE, "Environment")` with `SMTO_ABORTIFHUNG`.

## 5. `membaton setup`

Replaces: settings.md's "MemBaton writes the file only when `membaton summarizer test` stores an executable path" (setup stores `daemon.port`); cli.md's command list; hosts.md's "does not modify the user's global Claude Code and Codex settings" (official commands after consent, U42). Adds: distribution.md (Setup), restating 0001 section 2's setup rules (no port change while a daemon runs on another; helper copy by temporary file and rename; only `mcp-headers-codex-<digits>.exe` deleted; `bin` with the token's ACL).

- Refused elevated. Each consent is a `y`/`N` console question; without a console it is no and the command is printed.
- Steps: (1) The exe: none installed, or the running file is newer: install it by section 7's swap and handoff under `upgrade.lock` (copying itself); else skip, naming the version kept. (2) Port and `MEMBATON_PORT` (section 4), the token and the Codex helper copy. (3) PATH ([U47](../../specs/decisions.md)), after consent: append the install folder to the user `Path` unless an entry equals it (case-insensitive, expanded), keeping the value type: `%LOCALAPPDATA%\membaton\bin` in `REG_EXPAND_SZ` (also when created), expanded otherwise; hooks never use PATH. (4) For each host `summarizer detect` finds (Codex only if its release has `http_headers_helper_env_vars`, [U22](../../specs/decisions.md); else setup says so): if its plugin list lacks `membaton`, ask, then add the marketplace `wotjr1649/marketplace` and install the plugin; for Codex the MCP entry of section 4 and "Start Codex, open /hooks and approve the MemBaton hooks; Codex asks again after each MemBaton update." (5) Autostart (section 6) after consent. (6) End with "Next: choose a summarizer. Run `membaton summarizer detect`." (the U40 wizard replaces this in 0006).
- Each step reports what it did or skipped; after a failed host command setup goes on (exit 1).

## 6. Autostart and uninstall

Adds: distribution.md (Autostart, Uninstall), restating 0001 sections 1 (Autostart, its shortcut) and 10.

- `membaton autostart enable`: HKCU `Software\Microsoft\Windows\CurrentVersion\Run` value `MemBaton` = `"<exe>" ensure`, then `ensure`; `disable` deletes it. Refused with a test home or elevated.
- `membaton uninstall` (refused elevated; holds `upgrade.lock`): renames the exe aside first, so hooks cannot restart the daemon, then stops it; deletes the Run value, setup's PATH entry and `MEMBATON_PORT`; after consent per host runs the plugin uninstall command (a plugin left installed reinstalls the exe at its next session start, which it prints); prints the Codex `config.toml` lines and marketplace removal commands; deletes the helper copies and the install folder's named files, then the folder if empty (never a recursive delete). A detached `cmd.exe` deletes the running exe's one quoted file after its pid ends; a path with `%` or `!` is named instead. It keeps `~/.membaton` (memory, settings, `.env`, token, logs) and prints the command that deletes it.

## 7. Update and handoff

Replaces: in daemon.md the Version row and, in the Ensure row, "it starts its own executable (`current_exe`)". Adds: distribution.md (Update).

- Check: after its output, session-start reads `release.json` in the plugin root (invalid or absent: logged). Newer than the exe: unless the guard blocks, it starts `<exe> upgrade <release.json path>` detached as `ensure` starts the daemon, adding its own `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` for `curl.exe` (breakaway refused: logged). Equal: nothing. Older: no download; when its `api` differs from the exe's, session-start adds "The MemBaton plugin <version> is older than MemBaton <version>; run `membaton update`." to its `systemMessage`.
- Upgrader (internal `upgrade`): holds `~/.membaton/upgrade.lock` (as `daemon.lock`; held: exit). Guard `state/upgrade.json` (target, attempts, outcome, cause): a target at most once per 10 minutes and 3 times in all; a newer target, `update` or `setup` resets it. Download with System32 `curl.exe` (HTTPS only, 64 MiB, 300 s) to `membaton.<ms>.download`; SHA-256 must match and `--version` name the target; then swap and handoff.
- Swap (upgrader, setup): open the new file once exclusively, then rename `membaton.exe` to `membaton.old-<ms>.exe` and the new file in; likewise each helper copy, from a temporary copy beside it. An open or rename refused by a sharing violation or access denial is retried every 500 ms for up to 20 s; a failure restores all renamed so far. Sweep (files in use skipped): `*.old-*.exe` in both folders, and downloads and temporary copies older than 1 hour, by the upgrader after recording its outcome and at daemon start only while `upgrade.lock` is free.
- Handoff: read `meta.schema_version` read-only; if a daemon answers with a correct proof, `/admin/shutdown` and wait up to 10 s for a free `daemon.lock`; start the exe as the daemon with a bind retry of up to 10 s (an internal argument; other starts keep 1 s). While its pid holds `daemon.lock` without a port (migrating after its backup), wait up to 10 minutes, never ending it; once the lock shows the port, wait up to 10 s for `/health` with a correct proof and the target version. A hook's `ensure` starting the new exe meanwhile gives the same result; starts while `upgrade.lock` is held do not count toward the start storm.
- Rollback when that check fails: stop the new daemon (`/admin/shutdown`, or end its pid if its image is the exe and it holds the lock with the port but does not answer; one still migrating at the cap is left running, `failed`). If `schema_version` changed, keep the new exe and record the cause with the backup's path (the old exe refuses other schemas); otherwise swap the old exe and copies back and start the old daemon. A bind refused as in use: `failed`, "port <port> was taken by another program; run `membaton setup`". Outcomes (`updated`, `rolled_back`, `failed`, `failed_after_migration`) go to `upgrade.json` and `hook.log`; while the latest is not `updated`, session-start adds "MemBaton could not update to <version>: <cause>. Run `membaton doctor`." to its `systemMessage`.
- Versions never go down: nothing installs an older exe or replaces a newer daemon.
- `ensure` starts the exe (`current_exe` with a test home or when the exe does not exist). On an `api` mismatch it replaces the daemon only when it runs as the exe and the daemon's `version` is older; otherwise it starts nothing and its cause names both versions. Start storm guard: `state/starts` keeps the last 10 start times, replaced atomically (temporary file and rename under `state/starts.lock`; unreadable: empty); after 5 within 10 minutes no start until the oldest is 10 minutes old (cause "the daemon was started 5 times in 10 minutes").
- `membaton update`: after consent per host, runs its marketplace and plugin update commands (H5) and resets the guard; the exe follows at the next session start. No background check.

## 8. Start-failure notice

Adds: hosts.md (Common to hook processes), restating 0001 section 1's start-failure notice whole. A start storm gives "MemBaton could not start its daemon: it was started 5 times in 10 minutes. Run `membaton doctor`."

## 9. `membaton doctor`

Adds: distribution.md (Doctor), cli.md; restates 0001 sections 2, 4, 13 and 16's doctor items, without the Claude login link (U38) and the generated plugin.

- Read only, no daemon needed (then a read-only `integrity_check`); key names, never values; exit 1 on an error. Items: those restated, plus exe, daemon and plugin versions (host caches, read only); `LOCALAPPDATA` against the Known Folder; leftover `*.old-*.exe` and downloads; `upgrade.json`, start storm; `MEMBATON_PORT` (user variable, own environment) against `daemon.port`; the PATH entry; the summarizer list, models, stops and pauses.

## 10. 0002 leftovers

Adds: in summarizer-backends.md (`summarizer test`, elevated bullet) the message below. Replaces: the second statement of each rule below.

- An elevated `summarizer test` without `codex` prints "From an elevated terminal only the codex login link is made; nothing was tested. Run `membaton summarizer test` from a normal terminal." (exit 0, as today).
- The two timing tests of `tests/hookcli.rs` move to `tests/hook_timing.rs` and run alone.
- The two rules stated twice (0002 closing review) keep one file each, linked from the other: a successful `summarizer test` lifting its backend's stop and pause in summarizer-runs.md (Limits); when `summarizer.*` keys are re-read in summarizer-backends.md.

## 11. Design choices

- Rejected: a local build (no workflow identity for the attestation); the exec form or PATH for hooks (a per-user path; PATH is absent before setup); a launcher in the plugin (a second executable); install or upgrade inside the hook (download, scan and start exceed its limit). Two commits: the hash follows a non-reproducible build. `--port env`: the docs do not list `headersHelper` for expansion.

## 12. Proof this change needs

Host checks H1 to H6 ([plan](plan.md) D0) observe, before code, what this spec assumes of the hosts (0001 evidence is reference only); a differing result revises the spec first. Tests cover the rest.
