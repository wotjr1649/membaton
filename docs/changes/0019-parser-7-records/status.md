# 0019 Parser 7 records: Status

- State: contracts moved; awaiting the owner's release decision, then installed verification and close. Opened 2026-12-18 under [U217](../../specs/decisions.md#u217). Independent [U15](../../specs/decisions.md#u15) spec audit PASS after one HOLD.
- Scope: [intent](intent.md), [spec](spec.md), [plan](plan.md). Claude `derived-from`, `call-started`, `file-history-delta`; Codex web search `other` and `findInPage` with a null `url`; parser 6 to 7.
- [U218](../../specs/decisions.md#u218): Claude lineage inherits exclusion ([scope-session](../../specs/scope-session.md#claude-lineage)); both structure-only checks of blocked lines are done.
- P1 (Claude records, lineage, parser 7) and P2 (Codex actions): red then green, full tests, Clippy and load tests passed; independent review ACCEPT each. See `artifacts/0019/` `p1-review.md` and `p2-review.md`.
- P3: synthetic backlog drains under the existing guards; remaining unknown kinds report a fixed code only. Whole-change review ACCEPT (`whole-review.md`).
- P4: contracts in [transcript](../../specs/transcript.md#claude-bookkeeping-records), [scope-session](../../specs/scope-session.md#claude-lineage) and [storage](../../specs/storage.md); review ACCEPT after one correction (`p4-review.md`).
- Release note: with the default `summarizer.daily_calls` off, the parser 6 backlog drains right after the upgrade, bounded only by the run bound and the hourly guard; a temporary daily cap before the upgrade is an option.
- Next: the owner's release decision. Follow-up outside 0019: `due()` should not memoize database, missing or unreadable reads.
