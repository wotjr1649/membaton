# 0013 Dependencies and MCP: Intent

- Opened from [U82](../../specs/decisions.md) while 0012 waits for its measurement; a small change (U66): one spec audit. Private analysis: `artifacts/0013-deps/analysis.md`.

## Problem

- **A pinned dependency is yanked.** `serde` is pinned to a version crates.io has yanked, so `cargo update` fails until the pin moves; `serde_json`, `rmcp` and `windows-sys` are behind their latest releases.
- **Nothing reports outdated or yanked dependencies.** The repository has no Dependabot configuration and no scheduled check; this one was found by hand.
- **Two MCP protocol eras coexist.** The daemon accepts the 2026-07-28 `server/discover` path and the `initialize` paths of 2025-11-25 (Claude) and 2025-06-18 (Codex) ([network-auth.md](../../specs/network-auth.md)). Spikes (U83) showed Claude never uses `initialize` with MemBaton and Codex reaches 2026-07-28 through its default connection sharing, falling back to 2025-06-18 when sharing is off, when a legacy connection is reused, or under another Codex fallback condition.

## Outcome

1. Every direct dependency at its latest release, exact pins kept, the lock file refreshed; full tests, clippy, the load tests, the breakaway tests and host-check c8 (`windows-sys` reaches the start paths).
2. `.github/dependabot.yml` (cargo and GitHub Actions, weekly) and a weekly scheduled workflow, read-only, SHA-pinned, that fails on a RustSec advisory or a yanked version.
3. MCP (U83): 2026-07-28 is the default; the 2025-11-25 Claude claims and every other advertised legacy version are removed; `initialize` stays only at 2025-06-18 for Codex sessions without connection sharing or with a reused legacy connection.
4. The era each host actually negotiated is recorded and shown by doctor, with the reason and the official Codex command when Codex is on 2025-06-18; the Claude and Codex era spikes are kept as reruns after host updates. No Codex setting is offered or changed.

5. Follow-up before closing (U85, 0.7.1): the supported list derived from rmcp (its versions without `initialize`, plus 2025-06-18), conformance tests for every advertised version, refused versions shown by doctor, and a forwarded HTTP 400 JSON-RPC error passed through unchanged by the relay.

## Not in scope

- Defect fixes (0014, 0015), freshness (0016), validation with per-item provenance (0017).
