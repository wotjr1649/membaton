# 0015 Summary quality: Status

- State: spec draft; P0 decided (U92); spec audit pending.
- Scope: [intent.md](intent.md), [spec.md](spec.md), [plan.md](plan.md); opened by U91 as the summary-quality change of U89.
- Inputs: the root-cause report of the 0014 evaluation rerun (private, `artifacts/0015-summary/rootcause.md`) and the evaluation design and results (private, `artifacts/eval/`).
- Finding: 0 of 32 checkpoints carried the order decision; injection shows decision titles cut to 40 characters and never a body; Codex A stored the order in 16 of 16 bodies, Claude A in 11 of 16; B failed wherever the order was neither shown nor recalled.
- P0 (U92) kept every drafted default (spec 3 to 7): D1 a 240-character body preview on each decision line, dropped before lines under budget pressure; D2 standing decisions in `why`, raised to 400, and turn-scoped stop orders left out; D3 `decision_upsert` parameter documents only, fixed-cost gate unchanged (498 of 500); D4 ids and a `memory_get` hint out of scope; D5 the same evaluation on the candidate build before release, criteria 1 to 7 as before plus diagnostic columns.
- Carried from 0014: its spec 11 items 2 and 3 (7 days after its update) and the first scheduled `audit.yml` run (spec 9).
- Next action: spec audit (Codex) against U92; no product code before its PASS.
