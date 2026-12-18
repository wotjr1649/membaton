# 0019 Parser 7 records: Status

- State: P1 implementation. Opened 2026-12-18 under [U217](../../specs/decisions.md#u217). Independent [U15](../../specs/decisions.md#u15) spec audit PASS on 2026-12-18 after one HOLD; P0 answered.
- Scope: [intent](intent.md), [spec](spec.md), [plan](plan.md). Claude `derived-from`, `call-started`, `file-history-delta`; two Codex web search actions; parser 6 to 7.
- [U218](../../specs/decisions.md#u218): lineage inherits exclusion for Claude (amends [U120](../../specs/decisions.md#u120)); both structure-only checks of blocked lines are done and their verified shapes are in the spec.
- First audit HOLD fixed: repeated keys in `sessions` elements and `backup`, lineage in the quote evidence reader, excerpt ranges of parser 6 stay valid, no frequency words. See `artifacts/0019/u15-audit.md`.
- Evidence is private in `artifacts/0019/`. No release, installation or paid run is authorized.
- P1 (Claude records, lineage exclusion, parser 7): red then green, full tests, Clippy and load tests passed; independent review ACCEPT after one added test. See `artifacts/0019/p1-worker.md` and `p1-review.md`.
- P2 (Codex `other` and `findInPage` with a null `url`): red then green, full tests, Clippy and load tests passed; independent review ACCEPT. See `p2-worker.md` and `p2-review.md`.
- P3: synthetic backlog drains under the existing daily cap, hourly guard and run bound; remaining unknown kinds report a fixed code only. Full tests, Clippy and load tests passed. Whole-change review ACCEPT. See `p3-worker.md` and `whole-review.md`.
- Next: P4 contracts, then the release question. Follow-up outside 0019: `due()` should not memoize database, missing or unreadable reads.
