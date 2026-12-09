# 0011 Memory hygiene: Status

- State: closed on 2026-12-10; released as 0.5.2 and, with the residual fix (U77), as 0.5.3.
- Spec audit PASS (U15) after audits 1 and 2 and pass checks 2 and 3; the restatement filter moved to 0013 (U75, U77); defaults confirmed in U76.
- Roles: Claude subagents implemented; Codex reviewed each step and the residual fix (ACCEPT after fixes).
- H10: full cargo test and clippy clean; the load tests passed. H11: on real Codex sessions in a test home, a received handoff was named as source, a resumed session superseded its previous summary, forget cascaded with the guidance line and restore returned each row; Claude part not run (host-neutral logic, unit-tested).
- Releases 0.5.2 and 0.5.3: workflows passed on their first run; release.py verified hash, installer and attestation; marketplace updated; the real PC runs 0.5.3 (doctor: daemon and both plugins 0.5.3, schema 4, integrity ok).
- H13 (real PC, read only, ids and counts; the query passed a 12-case synthetic fixture first): 37 summarizer checkpoints since 0.5.2, all with a source (20 own, 17 received), 0 violations, 0 unknowns; no dropped or cut items, no `source_gone` or rejected runs; 1 active checkpoint per session and worktree for every session since 0.5.2 (older sessions keep their piles until expiry).
- Contracts moved into docs/specs/ as spec section 12 lists; Codex reviewed the move.
- Evidence (private): `artifacts/0011/` (h13-report.md, review-close.md), `artifacts/0012/` (residual review).
- Next action: open 0012 freshness (U77, U78) from `artifacts/0012/draft-intent.md`; its four open questions go to the user before the spec.
