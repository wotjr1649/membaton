# 0003 Distribution, install and update: Intent

- Status: revision 12 (U53 to U56: MCP through a stdio relay, home files, update and uninstall); revision 7 had audit PASS (cycle 3) and the user's approval. No product code for a revision until [status.md](status.md) records its audit PASS.
- Opened from [U45](../../specs/decisions.md); successor of [0001](../0001-membaton-poc/status.md) (setup, autostart, doctor, uninstall, the real breakaway start, Codex cold-start timing) and [0002](../0002-summarizer-fallback/status.md) (three leftovers).

## Problem

MemBaton runs only as a debug build that a developer starts by hand. There is no release, no plugin anyone can install, no install location, no `setup`, `doctor`, `uninstall` or `autostart`, and no way to replace a running daemon with a newer one. [U39](../../specs/decisions.md) makes MemBaton a public tool that anyone installs on their own PC, and U41 to U44 decide how it is published, installed and updated. The 0001 contracts for setup and upgrade assumed a plugin generated per user with absolute paths and the user's hashed port written in; a published plugin is the same file for every user, so [U46](../../specs/decisions.md) fixes a default port and those contracts no longer fit. The first real install showed MCP over HTTP needing per-host entries, ports and header helpers; [U53](../../specs/decisions.md) moves both hosts to a stdio relay inside the same exe.

## Outcome

1. A release on GitHub carries `membaton.exe`, its SHA-256 and a build attestation, built by a GitHub Actions workflow; both hosts' plugins are listed in `wotjr1649/marketplace`, pinned by tag and sha. Every push and release waits for the user.
2. The plugins hold no user path or port. Their hooks find `%LOCALAPPDATA%\membaton\bin\membaton.exe` at run time, never through PATH; a plugin installed before the exe installs it at the first session start. Both plugins' `.mcp.json` start that exe as a stdio MCP relay (U53), which answers tool discovery itself, checks the daemon's `/health` proof and forwards to the daemon over loopback with a derived credential; no MCP URL holds a port, no Codex `config.toml` block is printed, and the Codex helper copies are gone and `mcp-headers` is a stub that only answers `Bearer invalid` (0.1.x leftovers are cleaned up or reported).
3. The one-line installer runs first and hands over to `membaton setup` ([U51](../../specs/decisions.md)), or to `update` once MemBaton is set up. Setup shows its plan and asks once ([U52](../../specs/decisions.md)): it installs or skips the exe; uses port 43851 or, where it is not usable, the next usable port up to 43950, stored as `daemon.port`, the only port source (`MEMBATON_PORT` is retired and deleted, [U56](../../specs/decisions.md)); writes the home files `README.md`, `settings.example.json` and a comment-only `.env` ([U54](../../specs/decisions.md)); adds the install folder to the user's PATH ([U47](../../specs/decisions.md)); installs each detected host's plugin through the hosts' official commands; guides the Codex `/hooks` approval, offers autostart, and ends with a summary pointing to `membaton summarizer detect` until the 0007 wizard exists.
4. A newer plugin brings a newer exe: the first session start of that plugin starts a single upgrader that downloads, checks, swaps the exe, hands the daemon over on the same port, and rolls back when the new daemon fails unless the schema has moved on. The exe never goes down a version; repeated starts and upgrades are stopped. `membaton update` ([U55](../../specs/decisions.md)) shows setup's plan screen, updates the plugins, then downloads, checks (SHA-256, attestation when `gh` is signed in) and swaps the exe with the daemon handoff, and ends with a summary.
5. `membaton doctor` reports install, update, plugins and relay entries, 0.1.x leftovers (a Codex `[mcp_servers.membaton]` table, `MEMBATON_PORT`, helper copies), port, auth, home files, database and summarizer state; `membaton uninstall` shows its plan and asks proceed or cancel, removes what MemBaton installed (PATH entry, Run value and plugins included), names Claude's `permissions.allow` entry, and keeps `~/.membaton` unless `--purge` is confirmed by its own question; `membaton autostart enable|disable` manages the logon start (D6).
6. The 0002 leftovers are fixed: the elevated `summarizer test` message for `claude` alone, the hookcli timing tests run alone, and rules stated twice in the specs kept in one place.

## Affected users and systems

- Anyone who installs MemBaton: their `%LOCALAPPDATA%\membaton\bin`, `~/.membaton`, HKCU Run, the user variable `Path` and a leftover `MEMBATON_PORT` (only with consent), and their Claude Code and Codex installations through the hosts' own plugin commands (only with consent).
- The user's GitHub repositories `wotjr1649/membaton` (workflow, releases, tags) and `wotjr1649/marketplace` (both catalogs); each push and release is the user's step.
- Existing specs: daemon, hosts, network-auth, scope-session, settings, cli, summarizer-backends, summarizer-runs, overview, and a new `distribution.md`.

## Constraints

- MemBaton never writes Claude Code or Codex configuration files; it runs their official commands only after consent ([U42](../../specs/decisions.md)).
- One Rust executable on native Windows 11; no second binary in the plugins; no new dependency for one download (System32 `curl.exe`, as the API backends use).
- Outbound traffic of MemBaton itself: the summarizer backend and the release download a plugin asks for ([U39](../../specs/decisions.md)); no background update check (U44).
- Code signing and winget stay deferred (U41); an unsigned exe can be blocked by Smart App Control or held by antivirus.
- Tests never touch the real `~/.membaton`, `%LOCALAPPDATA%\membaton`, HKCU Run or the user's host configuration (AGENTS.md).

## Decisions

This change relies on D6, D14, U4, U6, U16 (its hashed port replaced by U46), U17, U24 and U39 to U56 in [decisions.md](../../specs/decisions.md) (U22's Codex version gate goes with the helper, U46's `MEMBATON_PORT` with U56). U46, U47 and U56 answered this change's open questions.

## Acceptance criteria

- [ ] The host checks of plan step D0 are recorded and the spec agrees with them (or was revised and re-audited).
- [ ] Tests cover release.json validation, the plugin files (no user path or port, the byte-identical files, equal release.json copies, both relay entries), the hook launch lines, the bootstrap and its refusals, the Claude host-process rule, the relay (local discovery answers, proof per connection, headers, errors, no forwarding to an impostor), the port choice, the home files, the PATH entry, the swap with held files and its restore, the upgrade lock and guard, the handoff (a migrating daemon waited for, the port taken) and rollback with its schema limit, never downgrading, the start storm guard, the installer's handover, `setup`, `update`, `autostart` and `uninstall` (with `--purge`) with fake host executables, and `doctor`.
- [ ] `scripts/run_breakaway_tests.py` and host-check set c8 pass on both hosts with the installed release build, MCP through the relay; the relay's real-host checks pass (first-turn tools on a cold start, session binding, exit with the host, an impostor on the port, a leftover Codex table); the Codex cold start with the real daemon is measured.
- [ ] A Windows Sandbox run shows uninstall complete: no Run value, `Path` entry, `MEMBATON_PORT` or install folder left, and neither host lists the plugin.
- [ ] A first release is built by the workflow, its attestation verified, the plugins installed from the marketplace on both hosts on this PC, and an update from one release to the next observed with the handoff, all with the user's approval of each push and release, after change 0004 closes (U48).
- [ ] The 0002 leftovers are fixed.
- [ ] At closing, the proven contracts are in `docs/specs/` and new user decisions in `decisions.md`.

## Open questions

None. The four questions of revision 1 were answered: the port by U46, PATH by U47, the rules stated twice by the 0002 closing review ([spec](spec.md) section 10), and publication (the repository is public with an Apache-2.0 license).
