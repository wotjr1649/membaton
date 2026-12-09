# 0012 Lineage: Status

- State: open; spec audit PASS (U15) on 2026-12-10 after audits 1 to 3 (HOLD: 4, then 2, then 1 major, each fixed) and audit 4 (PASS, no findings); private reports `artifacts/0012/audit-1.md` to `audit-4.md`.
- Scope: [intent.md](intent.md), [spec.md](spec.md), [plan.md](plan.md) (U78, U79, U80); freshness is 0013, validation and per-item provenance 0014.
- Roles: a Claude subagent wrote the spec and plan; Codex audited.
- P0: the defaults of spec section 9 confirmed by the user (U81).
- P1 schema 5: migration with backup, newest-first reduction, missing-source cleanup, `next_seq` raise, recursive queries; full cargo test (572 passed), clippy clean, load tests 6 passed; Codex ACCEPT after one test gap was closed (review-P1.md).
- P2 direct provenance: direct-only writes, recursive eligibility, forget and purge reach, prune relink with topic anchors; full cargo test (578 passed), clippy clean, load tests 6 passed; Codex ACCEPT after one test gap was closed (review-P2.md).
- Next action: P3 (inherited inputs), then P4 to P6, each reviewed by Codex.
