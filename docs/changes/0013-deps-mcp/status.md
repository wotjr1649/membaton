# 0013 Dependencies and MCP: Status

- State: closed on 2026-12-10 (U88), without the two-week measurement.
- Scope: [intent.md](intent.md).
- Built: every direct dependency at its newest with exact pins and a refreshed lock; Dependabot (cargo, GitHub Actions) and the weekly read-only RustSec audit; MCP versions derived from rmcp (2025-06-18 and 2026-07-28 today) with the daemon guard, the conformance gate and its tripwire; the per-host era in `meta` and doctor's `mcp` lines; refused versions logged and shown by doctor; forwarded JSON-RPC errors passed through.
- Checks: full tests, clippy, load tests, breakaway tests and host-check c8 for both hosts PASS; era spikes as expected (Claude through discover at 2026-07-28; Codex 2026-07-28 with sharing on, 2025-06-18 off); two code reviews' findings fixed and accepted. Evidence private (`artifacts/0013-deps/`).
- Released twice (the MCP change, then the U85 follow-up); the audit workflow's manual run passed.
- Measured (spec 7): Claude Code recorded at MCP 2026-07-28 on the user's PC; Codex not observed yet; no scheduled audit run and no Dependabot pull request yet.
- Contracts moved: [storage.md](../../specs/storage.md) (the `mcp_era_*` keys), [network-auth.md](../../specs/network-auth.md) (versions, guard, gate, refusals, relay paths, pass-through), [distribution.md](../../specs/distribution.md) (dependency rule, Dependabot, audit, doctor's `mcp` lines); decisions U82 to U85 and U88.
- Next action: open 0014 (correctness and security fixes, U85) from the private `artifacts/0014-pre/synthesis.md`, carrying two checks: doctor's Codex era line after a real Codex MemBaton tool call, and the first scheduled `audit.yml` run read from the Actions tab.
