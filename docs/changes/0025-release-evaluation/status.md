# 0025 Release evaluation: Status

- State: open on 2026-12-20 under [U229](../../specs/decisions.md#u229); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- Before opening, the owner chose the evaluation and its work models, and to remove the release script's leftover folder at its source.
- P0: the owner approved the plan and accepted 0016's partial measurement as its close; independent [U15](../../specs/decisions.md#u15) spec audit PASS on the second round (the first asked for the exception, a wider harness check, a release-script lifetime check and no host measurements in public text).
- P1 (0016 closed, `release.py` removes its temporary folder with an offline lifetime check run by the installer tests, the evaluation harness matched to the outcomes the product writes and to what completes a summary) passed step review on the second round; full suite and Clippy passed after it.
- Next: P2, criteria declared, then the owner's evaluation run.
