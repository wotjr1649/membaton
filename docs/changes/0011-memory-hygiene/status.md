# 0011 Memory hygiene: Status

- State: released as 0.5.2 and, with the residual fix (U77), as 0.5.3 on 2026-12-09; H13 report open.
- Spec audit PASS (U15) after audits 1 and 2 and pass checks 2 and 3 (artifacts/0011/audit-1.md to audit-3.md); the restatement filter moved to 0012 (U75); defaults confirmed in U76.
- Roles: Claude subagents implemented; Codex reviewed each step: H1 accepted, H2 to H9 accepted after fixes for 6 major findings.
- H10: full cargo test and clippy clean; the load tests passed (6 tests).
- H11: on real Codex sessions in a test home, a second session started from the first's handoff (delivered, memory_id set), its summary named it as source, a resumed session superseded its previous summary, forget cascaded to the superseded row with the guidance line, and restore returned each row to its earlier state. Claude part not run (host-neutral logic; Claude records unit-tested).
- Evidence (private): `artifacts/0011/`, `artifacts/research/memory-review/`.
- Release: workflow passed on its first run; release.py verified hash, installer and attestation; marketplace updated. Two intermittent kill tests were fixed in the test helper first (an exited process kept by another handle).
- Real PC (read only): `update` moved both plugins and the exe to 0.5.2; doctor: daemon 0.5.2, database schema 4 with integrity ok, the `.v3-*.bak` backup present, no decisions line (none due).
- Residual review (U77, private `artifacts/0012/`): a task notification or shell output quoting its own tag entered as user text; fixed in the parser with boundary tests, Codex ACCEPT after two rounds (two regressions of the first fix caught); two elevation assertions narrowed for the no-symlink fallback; full `cargo test` and clippy clean. Real PC since 0.5.2: 16 summaries, all with sources, 0 H13 violations.
- Release 0.5.3: workflow passed on its first run; release.py verified hash, installer and attestation; marketplace updated.
- Next action: the user runs `membaton update`; then the H13 report (23 summarizer checkpoints so far, threshold 20), close 0011 (spec section 12) and open 0012 (U77).
