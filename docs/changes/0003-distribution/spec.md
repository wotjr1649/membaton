# 0003 Distribution, install and update: Specification

- Status: revision 6, audit PASS (cycle 2 pass 2); approved by the user.
- Relies on the [specs](../../specs/) each section names and on decisions D6, D14, U4, U6, U16 (port replaced by U46), U17, U22, U24 and U39 to U47. Sections name what they replace or add at closing; new topics go to a new `distribution.md`. Of [0001](../0001-membaton-poc/spec.md)'s unproven contracts (sections 1 to 3, 13) it keeps only what it restates.
- Install folder `<LocalAppData>\membaton\bin` with "the exe" `membaton.exe`: hooks and `install.ps1` read LocalAppData from `LOCALAPPDATA`, Rust code from the Known Folder, or with a test home (debug builds) `<test home>\install`, which tests also set as `LOCALAPPDATA`. `install.ps1` refuses with the cause when `$env:LOCALAPPDATA` differs from `[Environment]::GetFolderPath('LocalApplicationData')` (its test-only `-InstallDir` replaces both). Residual: a project's host configuration setting `LOCALAPPDATA` picks the exe its hooks run.

## 1. Release

Adds: distribution.md (Release).

- Release `v<X.Y.Z>` (`Cargo.toml`'s version): `membaton.exe`, `membaton.exe.sha256` (64 lowercase hex, newline), a build-provenance attestation.
- Build: `.github/workflows/release.yml`, started only by the user (`workflow_dispatch` on `main`), GitHub-hosted Windows runner, actions pinned to commit SHAs, least permissions per job, no cache: `--locked` release build and tests, `--version` must name X.Y.Z, then hash, attestation and a draft release with both files. It pushes nothing.
- Two commits: A sets the version and is built; the user's `scripts/release.py <X.Y.Z>` fetches the draft's files, checks the hash, runs `gh attestation verify membaton.exe -R wotjr1649/membaton --signer-workflow wotjr1649/membaton/.github/workflows/release.yml --source-ref refs/heads/main`, and commits B on A changing only both `release.json`. The user pushes B, publishes the draft as tag `v<X.Y.Z>` on B (notes name A; `release.py` pushes nothing) and pushes both catalogs' `membaton` entry to `wotjr1649/marketplace` (`git-subdir`, path `plugin/claude` or `plugin/codex`, ref `v<X.Y.Z>`, sha B).
- `release.json`: `{"version": "X.Y.Z", "api": <daemon API>, "url": "https://github.com/wotjr1649/membaton/releases/download/vX.Y.Z/membaton.exe", "sha256": "<64 hex>"}`; valid only within 4 KB, `version` three numbers, `api` positive, `sha256` 64 lowercase hex, `url` exactly as built from `version`. Versions compare numerically by field.

## 2. Plugins

Adds: distribution.md (Plugins). Replaces: in overview.md (Host connection) "Recommended hooks: Claude uses the exec form …" and, in Tool approval, `mcp__membaton__*` with the plugin's `mcp__plugin_membaton_membaton__*`.

- `plugin/claude/`: `.claude-plugin/plugin.json` (name `membaton`, version X.Y.Z), `hooks/hooks.json`, `.mcp.json` (section 4), `scripts/install.ps1`, `release.json`. `plugin/codex/`: `.codex-plugin/plugin.json` (same name and version; it names the hooks file if H5 shows Codex needs it), `hooks/hooks.json`, `scripts/install.ps1`, `release.json`; no MCP entry.
- A release changes only the manifests' `version` and `release.json` (each update asks Codex for `/hooks` approval again, [U43](../../specs/decisions.md)); both `install.ps1` and both `release.json` are equal byte for byte; no user name, outside path or port but 43851.

## 3. Hook launch and first install

Replaces: hosts.md's opening command-hook sentence, "The parent of the hook process is the Claude process …" and item 4's exceptions; scope-session.md's "for Claude the parent process". Adds: distribution.md (Install).

- Each hook runs a fixed line in the host's hook shell: the exe if it exists (`hook <host> <event>`, input and output unchanged), else for session-start the bootstrap; exit 0 always. The plugin root is the environment variable `CLAUDE_PLUGIN_ROOT` or `PLUGIN_ROOT`, never Claude's `${CLAUDE_PLUGIN_ROOT}` text substitution.
  - Claude (string `command`, Git Bash): `m="$LOCALAPPDATA/membaton/bin/membaton.exe"; if [ -f "$m" ]; then "$m" hook claude <event> || true; fi`; session-start adds before `fi`: `elif [ -n "$CLAUDE_PLUGIN_ROOT" ]; then powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$CLAUDE_PLUGIN_ROOT/scripts/install.ps1" || true`. SessionStart (`startup|resume|clear|compact|fork`, as 0001) 10 s, UserPromptSubmit 5 s, Stop 5 s, StopFailure (`hook claude stop`) 5 s.
  - Codex (`commandWindows`, run by PowerShell; `command` holds the same text): `$m = "$env:LOCALAPPDATA\membaton\bin\membaton.exe"; try { if (Test-Path -LiteralPath $m) { & $m hook codex <event> } } catch {}; exit 0`; session-start adds inside `try`: `elseif ($env:PLUGIN_ROOT) { powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$env:PLUGIN_ROOT\scripts\install.ps1" }`. SessionStart 10 s, UserPromptSubmit 5 s, Stop 5 s, Interrupt (`hook codex stop`) 3 s.
- Claude's host process (session row, matched against the helper's list) is the hook's nearest ancestor whose image name is none of `bash.exe`, `sh.exe`, `cmd.exe`, `powershell.exe`, `pwsh.exe` (within `MAX_WALK`; none: logged, not recorded); Codex's rule stays.
- Bootstrap (`install.ps1`, Windows PowerShell): UTF-8 `[Console]::OutputEncoding`; validates `release.json`; exits 0 without downloading when `membaton.exe` exists or a `membaton.old-<ms>.exe` whose name's `<ms>` (Unix milliseconds) is under 1 hour old; deletes `membaton.*.download` older than 1 hour; downloads with System32 `curl.exe -fL --proto =https --proto-redir =https --max-time 7` to `membaton.<pid>.download`, checks its SHA-256, moves it to `membaton.exe` without overwriting, prints one JSON `systemMessage`: "MemBaton <version> was installed in %LOCALAPPDATA%\membaton\bin and starts with your next session; run `membaton.exe setup` there to finish." or "MemBaton could not be installed (<cause>); it tries again at the next session start." It deletes its download on failure, never starts the exe, exits 0; test-only `-Source <file>` replaces the download.
- The first session gets that notice, no injection; its later hooks start the daemon and log the unregistered session. Codex runs nothing before `/hooks` approval.
- hosts.md item 4's exceptions: install (section 3), start-failure (section 8), update (section 7), proxy and summarizer notices.

## 4. Port and MCP entries

Replaces: network-auth.md's "per-user port" (opening, U16's hash bullet, setup bullet with 41000-48999, residual) and, in its header-helper bullet, "the port setup wrote into that snippet", `--port <n>` and "(the stored `daemon.port`, else the per-user port)"; hosts.md's `--port <port>`; settings.md's `daemon.port` default and test-home bullet; the 0001 plugin MCP block. Adds: distribution.md (Port); in network-auth.md's residual: after a handoff whose port another process took, hosts send it derived credentials (up to 1 hour).

- The effective port is `daemon.port`, else `43851` ([U46](../../specs/decisions.md)); a test home still needs `daemon.port`.
- Claude: `plugin/claude/.mcp.json` holds server `membaton`, `"type": "http"`, URL `http://127.0.0.1:${MEMBATON_PORT:-43851}/mcp` and the `headersHelper` line (JSON-escaped in the file) `if exist "%LOCALAPPDATA%\membaton\bin\membaton.exe" ("%LOCALAPPDATA%\membaton\bin\membaton.exe" mcp-headers --host claude --port env || echo {"Authorization": "Bearer invalid"}) else echo {"Authorization": "Bearer invalid"}`, so Claude always gets Authorization. With `--port env` the helper takes the URL's port from `MEMBATON_PORT` when set and non-empty (not all digits: `Bearer invalid`), else 43851, and compares it with the effective port as `--port <n>` does. Setup prints the `permissions.allow` entry.
- Codex: setup always provides network-auth.md's `[mcp_servers.membaton]` with the actual port and `default_tools_approval_mode = "approve"`, by `codex mcp add` after consent if H2 shows it writes every key, else printed.
- Setup's port (network-auth.md checks): a usable stored `daemon.port` is kept; else 43851 if it passes; else the next passing port up to 43950, stored as `daemon.port`; none: setup stops. Effective port not 43851: setup asks to set the user variable `MEMBATON_PORT` to it; 43851: to delete a differing one; without consent it prints the command; hosts started earlier need a new terminal, which it says.
- User variables (`MEMBATON_PORT`, `Path`) are written in HKCU `Environment`, then announced by `SendMessageTimeout(HWND_BROADCAST, WM_SETTINGCHANGE, "Environment")` with `SMTO_ABORTIFHUNG`. With a test home, setup and uninstall print the Run, `Path` and `MEMBATON_PORT` changes instead of making them.

## 5. `membaton setup`

Replaces: settings.md's "MemBaton writes the file only when …" (setup stores `daemon.port`); cli.md's command list; hosts.md's "does not modify the user's global … settings" (U42). Adds: distribution.md (Setup), restating 0001 section 2's setup rules (no port change while a daemon runs on another; helper copy by temporary file and rename; only `mcp-headers-codex-<digits>.exe` deleted; `bin` with the token's ACL).

- Refused elevated; with `upgrade.lock` held after 1 s of retries, setup and uninstall stop: "an update is running; try again later" (exit 1). Consents are `y`/`N` console questions; without a console: no, with the command printed.
- Steps: (1) The exe: none installed, or the running file is newer: install it by section 7's swap and handoff under `upgrade.lock` (copying itself); else skip, naming the kept version. (2) Port and `MEMBATON_PORT` (section 4), the token and the Codex helper copy. (3) PATH ([U47](../../specs/decisions.md)), after consent: append the install folder to the user `Path` unless an entry equals it (case-insensitive, expanded), keeping the value type: `%LOCALAPPDATA%\membaton\bin` in `REG_EXPAND_SZ` (also when created), expanded otherwise; hooks never use PATH. (4) Each host `summarizer detect` finds (Codex only if its release has `http_headers_helper_env_vars`, [U22](../../specs/decisions.md), else said): if its plugin list lacks `membaton`, ask, then add the marketplace `wotjr1649/marketplace` and install the plugin; for Codex the MCP entry of section 4 and "Start Codex, open /hooks and approve the MemBaton hooks; Codex asks again after each MemBaton update." (5) Autostart (section 6) after consent. (6) End with "Next: choose a summarizer. Run `membaton summarizer detect`." (until 0006).
- Each step reports what it did or skipped; a failed host command does not stop setup (exit 1).

## 6. Autostart and uninstall

Adds: distribution.md (Autostart, Uninstall), restating 0001 sections 1 (Autostart, its shortcut) and 10.

- `membaton autostart enable`: HKCU `Software\Microsoft\Windows\CurrentVersion\Run` value `MemBaton` = `"<exe>" ensure`, then `ensure`; `disable` deletes it. Refused with a test home or elevated.
- `membaton uninstall` (refused elevated; holds `upgrade.lock`): renames the exe to `membaton.old-<ms>.exe`, then stops the daemon; deletes the Run value, setup's PATH entry and `MEMBATON_PORT`; after consent per host runs the plugin uninstall command (it prints that a plugin left installed reinstalls the exe); prints the Codex `config.toml` lines and marketplace removal commands; deletes the helper copies and the install folder's named files, then the folder if empty (never recursively); a detached `cmd.exe` deletes the running exe's one quoted file after its pid ends (a path with `%` or `!` is named instead). It keeps `~/.membaton` and prints the command that deletes it.

## 7. Update and handoff

Replaces: in daemon.md the Version row and, in the Ensure row, "it starts its own executable (`current_exe`)". Adds: distribution.md (Update).

- Check: after its output, session-start reads the plugin root's `release.json` (invalid or absent: logged). Newer than the exe: unless the guard blocks, it starts `<exe> upgrade <release.json path>` detached like the daemon, plus its own `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` for `curl.exe` (breakaway refused: logged). Equal: nothing. Older: no download; if its `api` differs from the exe's, session-start adds "The MemBaton plugin <version> is older than MemBaton <version>; run `membaton update`." to its `systemMessage`.
- Upgrader (internal `upgrade`): holds `~/.membaton/upgrade.lock` (as `daemon.lock`; held after 1 s of retries: exit). Guard `state/upgrade.json` (target, attempts, outcome, cause): a target at most once per 10 minutes, 3 times in all; reset by a newer target, `update` or `setup`. Download with System32 `curl.exe -fL --proto =https --proto-redir =https --max-filesize 64M --max-time 300` to `membaton.<ms>.download`; SHA-256 must match and `--version` name the target; then swap and handoff.
- Swap (upgrader, setup): open the new file once exclusively, then rename `membaton.exe` to `membaton.old-<ms>.exe` and the new file in; likewise each helper copy, from a temporary copy beside it. An open or rename refused (sharing violation, access denied) is retried every 500 ms up to 20 s; a failure restores all renamed so far. Sweep (files in use skipped): `*.old-*.exe` in both folders, and downloads and temporary copies older than 1 hour, by the upgrader or setup after recording its outcome, and at daemon start only while `upgrade.lock` is free.
- `ensure` reads `upgrade.lock` once it finds `daemon.lock` free, just before starting; while it is held (upgrader, setup, uninstall) it starts no daemon (cause "an update is running").
- Handoff: first wait while `daemon.lock` is held and still empty (migrating or binding), whoever holds it, up to 10 minutes, never ending that process. Then read `meta.schema_version` read-only; if a daemon answers with a correct proof, `/admin/shutdown` and wait up to 10 s for a free `daemon.lock` (else start nothing, swap back: `failed`, "the running daemon did not stop"). Start the daemon as `ensure` does (inheriting only NUL, not `upgrade.lock`), keeping its handle, with a bind retry of up to 10 s (internal argument; other starts: 1 s); wait again while the lock is held and empty (same cap). A lock freed without a port fails the check once the process ends (waited on through the handle up to 10 s, then its exit code read); once it shows the port, wait up to 10 s for `/health` with a correct proof and the target version.
- Rollback when that check fails: stop the new daemon (`/admin/shutdown`, or end its pid if its image is the exe and it holds the lock with the port without answering). If `schema_version` changed, keep the new exe and record the backup's path; else swap the old exe and copies back and start the old daemon. A daemon still migrating at either wait's cap is left running (nothing further done), the new exe and copies stay, nothing starts: `failed_after_migration`, "the migration still runs". A bind refused as in use (WSAEACCES 10013 or WSAEADDRINUSE 10048 after the retry; the daemon logs "bind refused: <code>" to `hook.log` and exits with code 3, read through the handle) swaps back (unless `schema_version` changed) but starts no daemon: `failed`, "port <port> is in use (connections still closing, or another program); the next session start retries; run `membaton setup` if it stays in use". Outcomes (`updated`, `rolled_back`, `failed`, `failed_after_migration`) go to `upgrade.json` and `hook.log`; until one is `updated` or a daemon of the target version answers, session-start adds "MemBaton could not update to <version>: <cause>. Run `membaton doctor`." to its `systemMessage`.
- Versions never go down: nothing installs an older exe or replaces a newer daemon.
- `ensure` starts the exe (`current_exe` with a test home or when the exe does not exist). On an `api` mismatch it replaces the daemon only when it runs as the exe and the daemon's `version` is older; else it starts nothing, naming both versions. Start storm guard: `state/starts` keeps the last 10 start times, replaced atomically (temporary file and rename under `state/starts.lock`; unreadable: empty); after 5 within 10 minutes no start until the oldest is 10 minutes old (section 8).
- `membaton update`: after consent per host, runs its marketplace and plugin update commands (H5), resets the guard and prints that the exe follows at the next session start. No background check.

## 8. Start-failure notice

Adds: hosts.md (Common to hook processes), restating 0001 section 1's start-failure notice whole. A start storm gives "MemBaton could not start its daemon: it was started 5 times in 10 minutes. Run `membaton doctor`."

## 9. `membaton doctor`

Adds: distribution.md (Doctor), cli.md; restates 0001 sections 1 (start cause, how to stop it with the lock's pid, cold-start limit), 2, 3 (pointing to hook approval), 4, 13 and 16's doctor items, without the Claude login link (U38) and the generated plugin.

- Read only, no daemon needed (read-only `integrity_check`); key names, never values; exit 1 on an error. Items: those restated, plus exe, daemon and plugin versions (host caches, read only); `LOCALAPPDATA` against the Known Folder; leftover `*.old-*.exe` and downloads; `upgrade.json`, start storm; `MEMBATON_PORT` (user variable, own environment) against `daemon.port`; the PATH entry; the summarizer list, models, stops and pauses.

## 10. 0002 leftovers

Adds: in summarizer-backends.md (`summarizer test`, elevated bullet) the message below. Replaces: the second statement of each rule below.

- An elevated `summarizer test` without `codex` prints "From an elevated terminal only the codex login link is made; nothing was tested. Run `membaton summarizer test` from a normal terminal." (exit 0, as today).
- The two timing tests of `tests/hookcli.rs` move to `tests/hook_timing.rs` and run alone.
- Rules stated twice keep one file, linked from the other: a successful `summarizer test` lifting stops and pauses in summarizer-runs.md (Limits); when `summarizer.*` keys are re-read in summarizer-backends.md.

## 11. Proof this change needs

Host checks H1 to H6 ([plan](plan.md) D0) observe this spec's host assumptions before code (0001 evidence is reference only); a differing result revises the spec first.
