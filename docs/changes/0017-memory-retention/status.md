# 0017 Memory retention and defects: Status

- State: closed on 2026-12-18 after [0.12.0](https://github.com/wotjr1649/membaton/releases/tag/v0.12.0) and installed verification. [Plan](plan.md), [spec](spec.md); the folder is now a record.
- Independent [U15](../../specs/decisions.md#u15) PASS for the spec and amendments through [U215](../../specs/decisions.md#u215). Whole-change ACCEPT. See `artifacts/0017/` reports `u215-status-history.md`, `u215-preflight.md` and `u215-whole.md`.
- Includes retention, decision review, task continuity, session exclusion, local time, exact identifier recall, matching previews and parser 6. [Experimental filters](retrieval.md) failed quality checks and are excluded.
- Full tests, lint, load, breakaway where applicable and both hosts’ c8 checks passed. Three elevated cases remain unverified. See `u203-all213.log`, `u203-lint213.log`, `u205-final.md` and `u207-live-review.md`.
- Preserve the session exclusion and launcher timing failures, later passing runs, and slower indexed reads on new databases. No causal claim about total load time.
- U210 stopped before a call. U211 stopped during the study. U212 and U214 failed before recovery. The evaluator now prepares a private temporary directory. See `u211-review.md` and U212–U215 results.
- U215 passed isolation, both rehearsals and one live Codex summary. A separate session with backends disabled recovered the exact synthetic fact. No retry.
- P9: CI first failed on Windows short temporary paths; a test-only fix passed review and CI. Released v0.12.0. [U216](../../specs/decisions.md#u216) backup, update and doctor passed after one failed executable replacement. See `u215-ci-review.md` and `u215-deployed.md`.
- P10: contracts moved into `docs/specs/` and decisions relinked; independent review ACCEPT after one round of corrections. See `p10-worker.md` and `p10-review.md`.

## Release scope
- Shipped as above. Deferred: the 64-cell paired study (separate authorization) and U184 competitive trials. Excluded: retrieval experiments under U187–U201.
- Next: propose parser 7 as a new change for sessions blocked on transcript record formats parser 6 does not support. It needs the user's agreement and a U15 spec audit. 0016 stays paused.
