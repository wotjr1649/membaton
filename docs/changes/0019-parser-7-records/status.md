# 0019 Parser 7 records: Status

- State: P1 implementation. Opened 2026-12-18 under [U217](../../specs/decisions.md#u217). Independent [U15](../../specs/decisions.md#u15) spec audit PASS on 2026-12-18 after one HOLD; P0 answered.
- Scope: [intent](intent.md), [spec](spec.md), [plan](plan.md). Claude `derived-from`, `call-started`, `file-history-delta`; two Codex web search actions; parser 6 to 7.
- [U218](../../specs/decisions.md#u218): lineage inherits exclusion for Claude (amends [U120](../../specs/decisions.md#u120)); both structure-only checks of blocked lines are done and their verified shapes are in the spec.
- First audit HOLD fixed: repeated keys in `sessions` elements and `backup`, lineage in the quote evidence reader, excerpt ranges of parser 6 stay valid, no frequency words. See `artifacts/0019/u15-audit.md`.
- Evidence is private in `artifacts/0019/`. No release, installation or paid run is authorized.
- Next: P1 by the implementer with failing regressions first, then independent review.
