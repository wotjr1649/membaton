# 0025 Release evaluation: Status

- State: open on 2026-12-20 under [U229](../../specs/decisions.md#u229); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- Before opening, the owner chose the evaluation and its work models, and to remove the release script's leftover folder at its source.
- P0: the owner approved the plan and accepted 0016's partial measurement as its close; independent [U15](../../specs/decisions.md#u15) spec audit PASS on the second round (the first asked for the exception, a wider harness check, a release-script lifetime check and no host measurements in public text).
- P1 (0016 closed, `release.py` removes its temporary folder with an offline lifetime check run by the installer tests, the evaluation harness matched to the outcomes the product writes and to what completes a summary) passed step review on the second round; full suite and Clippy passed after it.
- P2: criteria declared before the run; the owner moved the Codex work model to Terra for cost. A dedicated evaluation home with reviewed hook trust was prepared; two attempts stopped before any paid call (home inventory, then a relative path the launcher refuses), and the third stopped after its first repetition on a changed home: the summarizer ran in fallback and wrote Codex's databases there, and the CLI added `cap_sid` and refreshed its model cache. The owner chose to fix the product as well ([U230](../../specs/decisions.md#u230)).
- P1b: independent [U15](../../specs/decisions.md#u15) audit of the amended spec PASS on the first round.
- P1b (the codex backend sets `CODEX_SQLITE_HOME` to MemBaton's Codex home; the harness accepts `cap_sid` and a refreshed model cache) passed step review on the third round (the first asked for a test through the real setup path and no host measurement in public text, the second for link-mode evidence, which the owner ran from an elevated terminal); full suite and Clippy passed after it.
- Next: P2, the evaluation run again.
