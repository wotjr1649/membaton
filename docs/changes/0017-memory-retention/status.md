# 0017 Memory retention and defects: Status

- State: building (opened 2026-12-12 by U99).
- Scope: [intent.md](intent.md), [spec.md](spec.md), [plan.md](plan.md); rulings [U99](../../specs/decisions.md#u99) (scope), [U100](../../specs/decisions.md#u100) (standing decisions from the user's verified words), [U101](../../specs/decisions.md#u101) (retirement), [U102](../../specs/decisions.md#u102) (P0 answers: caps and grace as settings, cleanups, spikes and evaluation approved).
- Inputs (private): `artifacts/0016/next-dev-codex.md`, `next-dev-claude.md`, `durable-claude.md`, `durable-codex.md`.
- Fixed-cost gate measured by `tests/fixed_cost.rs` on 2026-12-12: 498 of 500 (mcp 451, preface 47); 0017 changes parameter documents only.
- Spec audit: PASS (audit 4 of 4, Codex, 2026-12-12); audits 1 to 3 FAIL, all folded in (reports private in `artifacts/0017/`).
- 0016 is paused and still reads its carried measurements when due.
- Next action: P1 (settings of spec 2; defects D2, D3, F5; the R4 test; the doctor cap count; Codex log rotation sources).
