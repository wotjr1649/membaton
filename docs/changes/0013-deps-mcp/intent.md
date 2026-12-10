# 0013 Dependencies and MCP: Intent

- Opened from [U82](../../specs/decisions.md) while 0012 waits for its measurement; a small change (U66): one spec audit. Private analysis: `artifacts/0013-deps/analysis.md`.

## Problem

- **A pinned dependency is yanked.** `serde` is pinned to a version crates.io has yanked, so `cargo update` fails until the pin moves; `serde_json`, `rmcp` and `windows-sys` are behind their latest releases.
- **Nothing reports outdated or yanked dependencies.** The repository has no Dependabot configuration and no scheduled check; this one was found by hand.
- **Two MCP protocol eras coexist.** The daemon accepts the 2026-07-28 `server/discover` path and the `initialize` paths of 2025-11-25 (Claude) and 2025-06-18 (Codex) ([network-auth.md](../../specs/network-auth.md)). Codex reaches the 2026-07-28 path only with its under-development feature `mcp_2026_07_28`, which is off by default.

## Outcome

1. Every direct dependency at its latest release, exact pins kept, the lock file refreshed; full tests, clippy, the load tests, the breakaway tests and host-check c8 (`windows-sys` reaches the start paths).
2. `.github/dependabot.yml` (cargo and GitHub Actions, weekly) and a weekly scheduled workflow, read-only, SHA-pinned, that fails on a RustSec advisory or a yanked version.
3. MCP: 2026-07-28 is the primary path; an `initialize` era that no host sends is removed once a host check shows it; Codex's 2025-06-18 stays until Codex makes the feature stable.
4. Codex opt-in: after a spike in a test Codex home (the flag on: MemBaton's tools and session binding work, a 2025-only MCP server still works), `setup` and `update` offer once to run `codex features enable mcp_2026_07_28`, skip the offer when it is on, remember the answer; doctor shows the path in use and `codex features disable mcp_2026_07_28` to undo it.

## Not in scope

- Freshness (0014) and validation with per-item provenance (0015).
