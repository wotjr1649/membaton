# 0017 Memory retention and defects

- State: P9 release checks. [Plan](plan.md), [spec](spec.md), [decisions](../../specs/decisions.md#u99).
- Independent [U15](../../specs/decisions.md#u15) PASS for the spec and amendments through [U215](../../specs/decisions.md#u215). Whole-change ACCEPT. See `artifacts/0017/` reports `u215-status-history.md`, `u215-preflight.md` and `u215-whole.md`.
- Includes retention, decision review, task continuity, session exclusion, local time, exact identifier recall, matching previews and parser 6. [Experimental filters](retrieval.md) failed quality checks and are excluded.
- Full tests, lint, load, breakaway where applicable and both hosts’ c8 checks passed. Three elevated cases remain unverified. See `u203-all213.log`, `u203-lint213.log`, `u205-final.md` and `u207-live-review.md`.
- Preserve the session exclusion and launcher timing failures, later passing runs, and slower indexed reads on new databases. No causal claim about total load time.
- U210 stopped before a call. U211 stopped during the study. U212 and U214 failed before recovery. The evaluator now prepares a private temporary directory. See `u211-review.md` and U212–U215 results.
- U215 passed isolation, both rehearsals and one live Codex summary. A separate session with backends disabled recovered the exact synthetic fact. No retry.
- Next: clean checkout checks, verified release, [U216](../../specs/decisions.md#u216) local backup, update and doctor, then P10. The paired study remains deferred pending separate authorization. U184 still holds competitive trials.
