# 0032 General long-term knowledge: Status

- State: closed on 2026-12-22; opened the same day on the owner's word; see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- Owner rulings on the opening questions and the defect timing: the intent, and [U238](../../specs/decisions.md#u238) to [U245](../../specs/decisions.md#u245).
- P0: the owner approved the intent, spec and plan on 2026-12-22, with the lifetimes of spec 7 and the verification rule of spec 6. Each later stage is opened separately.
- P1 and P2 done: [overview](../../specs/overview.md) rewritten, [knowledge](../../specs/knowledge.md) and [evaluation](../../specs/evaluation.md) new, decisions compressed with their full rows in [the history](../../specs/decisions-history.md). The embedding probe was run, recorded in private evidence and removed; vector deletion and an extension for vectors were not tried, because no vector index is built.
- P3: independent [U15](../../specs/decisions.md#u15) audit PASS on the second round, its 14 minor corrections applied and checked. The first round (8 major, 13 minor) put the three core defects back at T1 and T2 as the owner had ruled, closed ways for a forgotten item or another project's memory to come back, and moved several wordings of a search to T1.
- P4 done: pushed to main. No product code was written; `cargo test` and clippy were not run, since no source changed.
- Next: the small defect change of [U245](../../specs/decisions.md#u245), then stage T1, each when the owner opens it.
