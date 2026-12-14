# 0017 Memory retention and defects: Status

- State: building after [0018](../0018-memory-without-loss/status.md) released and closed under [U93](../../specs/decisions.md#u93). 0016 retains two carried measurements.
- Scope: [intent](intent.md), [spec](spec.md) and [plan](plan.md). [U99](../../specs/decisions.md#u99)–[U102](../../specs/decisions.md#u102) as amended by [U103](../../specs/decisions.md#u103)–[U105](../../specs/decisions.md#u105).
- Original audit 4 PASS on 2026-12-12 covered only the pre-pause plan. Revised full [U15](../../specs/decisions.md#u15) audit 5 HOLD, audit 6 PASS on 2026-12-14 after limiting the additional source restrictions to promotion. See `artifacts/0017/audit-6.md`.
- Released baseline: schema 7, optional count limits, 498 of 500 estimated fixed tokens (451 MCP and 47 preface). Keep this ceiling.
- 0018 shipped the fixes and deferred the unused P1 settings. Recheck Codex log maintenance at P7. Only 0017 P8 host spikes and one evaluation are approved under [U102](../../specs/decisions.md#u102), with notice first. Release and installation need separate approval.
- P1 and P2 passed full checks, load tests and independent review. See `artifacts/0017/p1-recheck.md` and `p2-review.md`. Summarizer fixture cleanup and earlier residuals are covered in `p2-clean-review.md` and `p2-lab-inventory.md`.
- P3 brought schema 8, version guards, expiry and handoff notices, receipts and event cleanup. The unwrapped build was repeated under `tether` and hook cleanup fixed. Full and load checks passed. Independent review ACCEPT in `artifacts/0017/p3-recheck.md`.
- [U114](../../specs/decisions.md#u114) added [P3a](spec.md#file-order). Independent U15 amendment audit PASS on 2026-12-14. Settings now use the last value in file order, including `null` for defaults. Full and load checks passed. Independent review ACCEPT. See `artifacts/0017/u114-audit.md` and `p3a-review.md`. Include the compatibility note at release.
- P4 [schema 8](spec.md#53-schema-8) index for decision history: independent U15 amendment audit PASS on 2026-12-14. See `artifacts/0017/p4-index-audit.md`.
- P4: implemented quote verification, standing writes, repetition, limits, retirement and restoration. Corrected binding, grace, conflict responses, history lookup, repeated forget and diagnostic output. Full, load and fixed-cost checks passed. Independent review ACCEPT after CHANGES. See `artifacts/0017/p4-review.md`, `p4r-worker.md` and `p4r-review.md`.
- Next, implement P5.
