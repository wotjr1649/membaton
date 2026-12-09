# 0010 Elevated terminals and a question-free update: Status

- State: closed (2026-12-09). Released as 0.5.0 (sections 1 to 9) and 0.5.1 (sections 10 to 12).
- Shipped: no command refuses an elevated terminal, only another or a service account (the account check); `update` asks nothing and `--yes` is a no-op; an elevated process starts the daemon and the upgrader with the user's unelevated token, falling back to elevated with a warning (`/health` `elevated`, session-start and doctor warnings); `update` compares with the catalogs and says "up to date"; setup and uninstall ask nothing when nothing would change; two intermittent test failures fixed.
- Audits (private reports): sections 1 to 9: 1 HOLD, 2 PASS; sections 10 to 12: 3 HOLD, two pass audits, PASS (U15). Every finding applied and its diff checked.
- Checks: full `cargo test`, clippy, the load tests (6 passed), the breakaway script (38 binaries) and host-check c8 on both hosts pass. Real PC: the 0.5.0 and 0.5.1 installers run from an elevated shell, the 0.5.1 daemon unelevated with no window, a second `update` printing only the up-to-date line, a delta line in Claude, a Codex resume and no /hooks re-approval.
- Contracts moved: distribution.md, summarizer-backends.md, hosts.md, cli.md, network-auth.md, daemon.md, settings.md and README.md; user decisions U61 and U62 in [decisions.md](../../specs/decisions.md).
- Next action: resume 0009 (B13).
