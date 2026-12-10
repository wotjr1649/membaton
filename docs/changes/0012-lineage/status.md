# 0012 Lineage: Status

- State: open; spec audit PASS (U15) on 2026-12-10 after audits 1 to 3 (HOLD: 4, then 2, then 1 major, each fixed) and audit 4 (PASS, no findings); private reports `artifacts/0012/audit-1.md` to `audit-4.md`.
- Scope: [intent.md](intent.md), [spec.md](spec.md), [plan.md](plan.md) (U78, U79, U80); freshness is 0013, validation and per-item provenance 0014.
- Roles: a Claude subagent wrote the spec and plan; Codex audited.
- P0: the defaults of spec section 9 confirmed by the user (U81).
- P1 schema 5: migration with backup, newest-first reduction, missing-source cleanup, `next_seq` raise, recursive queries; full cargo test (572 passed), clippy clean, load tests 6 passed; Codex ACCEPT after one test gap was closed (review-P1.md).
- P2 direct provenance: direct-only writes, recursive eligibility, forget and purge reach, prune relink with topic anchors; full cargo test (578 passed), clippy clean, load tests 6 passed; Codex ACCEPT after one test gap was closed (review-P2.md).
- P3 inherited inputs: S, up to 3 agent rows and a newly received handoff merged; durable receipt numbers from `next_seq`; `recv_rowid` on written and skip; full cargo test (595 passed), clippy clean, load tests 6 passed; Codex ACCEPT after one test gap was closed (review-P3.md).
- P4, P5 retire and two-step forget (fixed-cost total 498 of 500) and P6 `source_gone` backoff with the doctor line: Codex ACCEPT with no findings (review-P4-5.md, review-P6.md); merged: full cargo test 611 passed, 0 failed, clippy clean.
- P7: four new load tests within the spec 9 bounds (2,000-checkpoint lineage: forget, restore and purge at most 151 ms, eligibility at most 7 ms; the 2,257,140-row schema 4 closure migrated, backup included, in 26.5 to 37.6 s of 120 s); all 10 load tests, full cargo test (611) and clippy pass; Codex ACCEPT after two test fixes (review-P7.md).
- P8 (test home, real Codex sessions, summarizer stub; `codex-check.ps1 -Set p8`): a 0.5.3 schema 4 home migrated to schema 5 with its backup; RC3 and RC5 merged into one summary with direct sources and `recv_rowid`; retire and restore; CLI and MCP forget each planned, then confirmed with the token, and restored: all PASS. Claude part not run (host-neutral logic). Evidence: `artifacts/0012/p8-evidence.md`.
- P9 release 0.6.0: workflow passed on its first run; release.py verified hash, installer and attestation; published; marketplace updated (`artifacts/0012/release-0.6.0.md`).
- Real PC (read only) after `update`: exe, daemon and both plugins 0.6.0; schema 5, integrity ok; the `.v4-*.bak` backup present; source rows 678 in the backup, 94 live over the same 94 checkpoints.
- Next action: P10 measurement (spec 7) at 20 summarizer checkpoints or 2 weeks after the release, then close 0012 and open 0013 freshness.
