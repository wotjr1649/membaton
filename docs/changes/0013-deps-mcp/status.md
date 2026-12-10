# 0013 Dependencies and MCP: Status

- State: open (U82); released as 0.7.0 on 2026-12-10 (P7); the real-PC check and the measurement remain.
- Scope: [intent.md](intent.md).
- Done outside the change at the user's request: the local Rust toolchain updated (rustc, cargo and rustup at the latest stable; versions in private evidence).
- Spikes (U83, private `artifacts/0013-deps/`): Codex era matrix on the installed Codex with its tagged source, an independent source read by Codex, and a real Claude Code in a herdr pane; scripts kept in `spikes/host-check/` (flag-check, era-check).
- spec.md and plan.md drafted; defaults confirmed (U84); Dependabot security updates turned on in the repository settings.
- P1-P4: dependencies at newest (exact pins, lock refreshed), MCP versions 2025-06-18 and 2026-07-28 only with the daemon guard, the per-host era in `meta` and doctor's `mcp` lines, Dependabot and the weekly audit workflow. Code review: CHANGES (initialize after discover carried a stale header), fixed and ACCEPTed; the spec now says `initialize` is forwarded without the header.
- P5: full tests, clippy, load tests, breakaway tests and host-check c8 for both hosts PASS (rerun after the relay fix). P6: Claude reached MemBaton only through discover; Codex recorded 2026-07-28 with sharing on and 2025-06-18 with it off, doctor [ok]/[warn] as spec 5; evidence private.
- P7: v0.7.0 published (built from the version commit, installer and attestation verified), marketplace entries updated; the audit workflow passed its manual run; Dependabot alerts none.
- Real PC (read only) after the user's update: exe, daemon and both plugins 0.7.0, schema 5, Claude Code recorded at MCP 2026-07-28 after a plugin reload; Codex not observed yet.
- U85 follow-up: spec section 10 audit 2 PASS on 2026-12-10 after one re-check (private `artifacts/0013-deps/audit-2*.md`).
- P10 (derived list, conformance gate, refused versions in doctor, error pass-through): code review CHANGES (a test gap) fixed and ACCEPTed. P11: full tests, clippy, load tests, breakaway and c8 for both hosts PASS; a relay sent 2099-01-01 shows doctor's refused-version line.
- Next action: P12 release 0.7.1 when the user says; then P8 and close. The user checks the account's Actions notification settings.
