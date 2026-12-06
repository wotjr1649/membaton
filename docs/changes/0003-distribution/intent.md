# 0003 Distribution, install and update: Intent

- Status: revision 7 (D0 results, U48); audit PASS (cycle 3), awaiting the user's approval. No product code until [status.md](status.md) records audit PASS.
- Opened from [U45](../../specs/decisions.md); successor of [0001](../0001-membaton-poc/status.md) (setup, autostart, doctor, uninstall, the real breakaway start, Codex cold-start timing) and [0002](../0002-summarizer-fallback/status.md) (three leftovers).

## Problem

MemBaton runs only as a debug build that a developer starts by hand. There is no release, no plugin anyone can install, no install location, no `setup`, `doctor`, `uninstall` or `autostart`, and no way to replace a running daemon with a newer one. [U39](../../specs/decisions.md) makes MemBaton a public tool that anyone installs on their own PC, and U41 to U44 decide how it is published, installed and updated. The 0001 contracts for setup and upgrade assumed a plugin generated per user with absolute paths and the user's hashed port written in; a published plugin is the same file for every user, so [U46](../../specs/decisions.md) fixes a default port and those contracts no longer fit.

## Outcome

1. A release on GitHub carries `membaton.exe`, its SHA-256 and a build attestation, built by a GitHub Actions workflow; both hosts' plugins are listed in `wotjr1649/marketplace`, pinned by tag and sha. Every push and release waits for the user.
2. The plugins hold no user path. Their hooks find `%LOCALAPPDATA%\membaton\bin\membaton.exe` at run time, never through PATH; a plugin installed before the exe installs it at the first session start. The Claude plugin carries the MCP entry `http://127.0.0.1:${MEMBATON_PORT:-43851}/mcp` (U46); the Codex entry, which needs the actual port, always comes from `setup`.
3. `membaton setup` is one stop: it installs or skips the exe; uses port 43851 or, where it is not usable, the next usable port up to 43950, stored as `daemon.port` with `MEMBATON_PORT` set after consent; adds the install folder to the user's PATH after consent ([U47](../../specs/decisions.md)); installs each detected host's plugin through the hosts' official commands after consent, or prints them, and prints the Codex MCP entry; guides the Codex `/hooks` approval, offers autostart, and ends by pointing to `membaton summarizer detect` until the 0007 wizard exists.
4. A newer plugin brings a newer exe: the first session start of that plugin starts a single upgrader that downloads, checks, swaps the exe and the Codex helper copies, hands the daemon over on the same port, and rolls back when the new daemon fails unless the schema has moved on. The exe never goes down a version; repeated starts and upgrades are stopped. `membaton update` runs the hosts' plugin update commands after consent.
5. `membaton doctor` reports install, update, host entries, port, auth, proxy, database and summarizer state; `membaton uninstall` removes what MemBaton installed (PATH entry and `MEMBATON_PORT` included) and keeps the data; `membaton autostart enable|disable` manages the logon start (D6).
6. The 0002 leftovers are fixed: the elevated `summarizer test` message for `claude` alone, the hookcli timing tests run alone, and rules stated twice in the specs kept in one place.

## Affected users and systems

- Anyone who installs MemBaton: their `%LOCALAPPDATA%\membaton\bin`, `~/.membaton`, HKCU Run and the user variables `Path` and `MEMBATON_PORT` (only with consent), and their Claude Code and Codex installations through the hosts' own plugin and MCP commands (only with consent).
- The user's GitHub repositories `wotjr1649/membaton` (workflow, releases, tags) and `wotjr1649/marketplace` (both catalogs); each push and release is the user's step.
- Existing specs: daemon, hosts, network-auth, scope-session, settings, cli, summarizer-backends, summarizer-runs, overview, and a new `distribution.md`.

## Constraints

- MemBaton never writes Claude Code or Codex configuration files; it runs their official commands only after consent ([U42](../../specs/decisions.md)).
- One Rust executable on native Windows 11; no second binary in the plugins; no new dependency for one download (System32 `curl.exe`, as the API backends use).
- Outbound traffic of MemBaton itself: the summarizer backend and the release download a plugin asks for ([U39](../../specs/decisions.md)); no background update check (U44).
- Code signing and winget stay deferred (U41); an unsigned exe can be blocked by Smart App Control or held by antivirus.
- Tests never touch the real `~/.membaton`, `%LOCALAPPDATA%\membaton`, HKCU Run or the user's host configuration (AGENTS.md).

## Decisions

This change relies on D6, D14, U4, U6, U16 (its hashed port replaced by U46), U17, U22, U24 and U39 to U48 in [decisions.md](../../specs/decisions.md). U46 and U47 answered this change's open questions.

## Acceptance criteria

- [ ] The host checks of plan step D0 are recorded and the spec agrees with them (or was revised and re-audited).
- [ ] Tests cover release.json validation, the plugin files (no user path or port, the byte-identical files, equal release.json copies), the hook launch lines, the bootstrap and its refusals, the Claude host-process rule, the port choice with `MEMBATON_PORT` and the helper's `--port env` check, the PATH entry, the swap with held files and its restore, the upgrade lock and guard, the handoff (a migrating daemon waited for, the port taken) and rollback with its schema limit, never downgrading, the start storm guard, `setup`, `update`, `autostart` and `uninstall` with fake host executables, and `doctor`.
- [ ] `scripts/run_breakaway_tests.py` and host-check set c8 pass on both hosts with the installed release build; the Codex cold start with the real daemon is measured.
- [ ] A first release is built by the workflow, its attestation verified, the plugins installed from the marketplace on both hosts on this PC, and an update from one release to the next observed with the handoff, all with the user's approval of each push and release, after change 0004 closes (U48).
- [ ] The 0002 leftovers are fixed.
- [ ] At closing, the proven contracts are in `docs/specs/` and new user decisions in `decisions.md`.

## Open questions

None. The four questions of revision 1 were answered: the port by U46, PATH by U47, the rules stated twice by the 0002 closing review ([spec](spec.md) section 10), and publication (the repository is public with an Apache-2.0 license).
