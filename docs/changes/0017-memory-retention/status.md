# 0017 Memory retention and defects: Status

- State: building after [0018](../0018-memory-without-loss/status.md) released and closed under [U93](../../specs/decisions.md#u93). 0016 retains two carried measurements.
- Scope: [intent](intent.md), [spec](spec.md) and [plan](plan.md). [U99](../../specs/decisions.md#u99)–[U102](../../specs/decisions.md#u102) as amended by [U103](../../specs/decisions.md#u103)–[U105](../../specs/decisions.md#u105).
- Original audit 4 PASS on 2026-12-12 covered only the pre-pause plan. Revised full [U15](../../specs/decisions.md#u15) audit 5 HOLD, audit 6 PASS on 2026-12-14 after limiting the additional source restrictions to promotion. See `artifacts/0017/audit-6.md`.
- Released baseline: schema 7, optional count limits, 498 of 500 estimated fixed tokens (451 MCP and 47 preface). Keep this ceiling.
- P1: settings from section 2, D2, D3, F5, the bounded Codex stdout queue, doctor cap history and Codex log research. Backend launch tests use real executables and daemon tests use the test Git budget. Full checks and load tests passed, no new WOW64 event 1109. Independent review ACCEPT after correcting the outer memory CLI test deadline. Evidence in `artifacts/0017/p1-resume.md` and `artifacts/0017/p1-recheck.md`.
- 0018 shipped the fixes and deferred the unused P1 settings. Recheck Codex log maintenance at P7. Only 0017 P8 host spikes and one evaluation are approved under [U102](../../specs/decisions.md#u102), with notice first. Release and installation need separate approval.
- Next, P2 settings, ordinary decision priority, within-grace reads and doctor warnings on schema 7. Private evidence in `artifacts/0017/`.
