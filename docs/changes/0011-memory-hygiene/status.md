# 0011 Memory hygiene: Status

- State: implemented and verified (H1 to H11) on 2026-12-09; release 0.5.2 (H12) waits for the user.
- Spec audit PASS (U15) after audits 1 and 2 and pass checks 2 and 3 (artifacts/0011/audit-1.md to audit-3.md); the restatement filter moved to 0012 (U75); defaults confirmed in U76.
- Roles: Claude subagents implemented; Codex reviewed each step: H1 accepted, H2 to H9 accepted after fixes for 6 major findings.
- H10: full cargo test and clippy clean; the load tests passed (6 tests).
- H11: on real Codex sessions in a test home, a second session started from the first's handoff (delivered, memory_id set), its summary named it as source, a resumed session superseded its previous summary, forget cascaded to the superseded row with the guidance line, and restore returned each row to its earlier state. Claude part not run (host-neutral logic; Claude records unit-tested).
- Evidence (private): `artifacts/0011/`, `artifacts/research/memory-review/`.
- Next action: release 0.5.2 when the user says so (H12), then the read-only real-PC check; H13 measurement queries at most 6 days apart from the release.
