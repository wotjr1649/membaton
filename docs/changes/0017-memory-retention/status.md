# 0017 Memory retention and defects: Status

- State: building after [0018](../0018-memory-without-loss/status.md) released and closed under [U93](../../specs/decisions.md#u93). 0016 retains two carried measurements.
- Scope: [intent](intent.md), [spec](spec.md) and [plan](plan.md). [U99](../../specs/decisions.md#u99)–[U102](../../specs/decisions.md#u102) as amended by [U103](../../specs/decisions.md#u103)–[U105](../../specs/decisions.md#u105).
- Original audit 4 PASS on 2026-12-12 covered only the pre-pause plan. Revised full [U15](../../specs/decisions.md#u15) audit 5 HOLD, audit 6 PASS on 2026-12-14 after limiting the additional source restrictions to promotion. See `artifacts/0017/audit-6.md`.
- Released baseline: schema 7, optional count limits, 498 of 500 estimated fixed tokens (451 MCP and 47 preface). Keep this ceiling.
- P1: settings from section 2, D2, D3, F5, the bounded Codex stdout queue, doctor cap history and Codex log research. Backend launch tests use real executables and daemon tests use the test Git budget. Full checks and load tests passed, no new WOW64 event 1109. Independent review ACCEPT after correcting the outer memory CLI test deadline. Evidence in `artifacts/0017/p1-resume.md` and `artifacts/0017/p1-recheck.md`.
- 0018 shipped the fixes and deferred the unused P1 settings. Recheck Codex log maintenance at P7. Only 0017 P8 host spikes and one evaluation are approved under [U102](../../specs/decisions.md#u102), with notice first. Release and installation need separate approval.
- P2: revised settings and examples, ordinary priority, within-grace decision reads and doctor warnings on schema 7. Full tests, Clippy and load checks passed. Estimated fixed cost remains 498 of 500. Independent review ACCEPT. See `artifacts/0017/p2-worker.md` and `p2-review.md`.
- P2 test follow-up: removed reference cycles in summarizer fixtures. Reproduced the teardown failure and verified normal cleanup on the corrected tree. Earlier residuals, final checks and independent ACCEPT are recorded in `artifacts/0017/p2-lab-inventory.md`, `p2-clean-worker.md` and `p2-clean-review.md`.
- Next, P3 schema 8 migration and session-start expiry and handoff notices.
