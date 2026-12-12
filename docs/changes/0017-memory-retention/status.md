# 0017 Memory retention and defects: Status

- State: paused after P1 under [U103](../../specs/decisions.md#u103). Change 0018 runs next.
- Scope: [intent.md](intent.md), [spec.md](spec.md), [plan.md](plan.md); rulings [U99](../../specs/decisions.md#u99) (scope), [U100](../../specs/decisions.md#u100) (standing decisions from the user's verified words), [U101](../../specs/decisions.md#u101) (retirement), [U102](../../specs/decisions.md#u102) (P0 answers: caps and grace as settings, cleanups, spikes and evaluation approved).
- Inputs (private): `artifacts/0016/next-dev-codex.md`, `next-dev-claude.md`, `durable-claude.md`, `durable-codex.md`.
- Fixed-cost gate measured by `tests/fixed_cost.rs` on 2026-12-12: 498 of 500 (mcp 451, preface 47); 0017 changes parameter documents only.
- Spec audit: PASS (audit 4 of 4, Codex, 2026-12-12); audits 1 to 3 FAIL, all folded in (reports private in `artifacts/0017/`).
- 0016 is paused and still reads its carried measurements when due.
- P1: settings from section 2, D2, D3, F5, the bounded Codex stdout queue, doctor cap history and Codex log research. Backend launch tests use real executables and daemon tests use the test Git budget. Full checks and load tests passed, no new WOW64 event 1109. Independent review ACCEPT after correcting the outer memory CLI test deadline. Evidence in `artifacts/0017/p1-resume.md` and `artifacts/0017/p1-recheck.md`.
- Audit 4 covers the original scope only. P1 retains its audited defaults. Check the installed Codex log policy again at P7.
- Next action: resume after 0018 is released and closed. Reconcile with [U103](../../specs/decisions.md#u103), [U104](../../specs/decisions.md#u104) and [U105](../../specs/decisions.md#u105), including schema and fixed cost. Complete a full spec re-audit to PASS before P2.
