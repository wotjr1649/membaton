# 0019 Parser 7 records: Status

- State: closed on 2026-12-18 after [0.13.0](https://github.com/wotjr1649/membaton/releases/tag/v0.13.0) ([U219](../../specs/decisions.md#u219)) and installed verification. Opened under [U217](../../specs/decisions.md#u217). Independent [U15](../../specs/decisions.md#u15) spec audit PASS after one HOLD.
- Scope: [intent](intent.md), [spec](spec.md), [plan](plan.md). Claude `derived-from`, `call-started`, `file-history-delta`; Codex web search `other` and `findInPage` with a null `url`; parser 6 to 7.
- [U218](../../specs/decisions.md#u218): Claude lineage inherits exclusion ([scope-session](../../specs/scope-session.md#claude-lineage)); both structure-only checks of blocked lines are done.
- P1 (Claude records, lineage, parser 7) and P2 (Codex actions): red then green, full tests, Clippy and load tests passed; independent review ACCEPT each. See `artifacts/0019/` `p1-review.md` and `p2-review.md`.
- P3: synthetic backlog drains under the existing guards; remaining unknown kinds report a fixed code only. Whole-change review ACCEPT (`whole-review.md`).
- P4: contracts in [transcript](../../specs/transcript.md#claude-bookkeeping-records), [scope-session](../../specs/scope-session.md#claude-lineage) and [storage](../../specs/storage.md); review ACCEPT after one correction (`p4-review.md`).
- Release: version commit `7d2ecd4`, release manifests `aa815d8`, CI build, attestation and installer checks passed, both catalogs updated. Pre-upgrade backup passed its integrity check; update and doctor passed; plugins, exe and daemon report 0.13.0. Blocked sessions began draining after the update; a few now stop at parser 7 on other kinds. No temporary daily cap. See `artifacts/0019/release-attest.log`, `update.log` and `doctor.log`.
- Next: no change is open. Candidates: `due()` should not memoize database, missing or unreadable reads; the kinds now blocking at parser 7, after an owner-approved structure-only check.
