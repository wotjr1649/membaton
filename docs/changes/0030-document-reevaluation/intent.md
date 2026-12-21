# 0030 Living handoff document re-evaluation: Intent

## Problem

- Neither paid evaluation (0025, 0027) met its declared criteria as a whole; no checkpoint carried the owner's order decision ([0027 status](../0027-handoff-reevaluation/status.md)). Change 0028 replaced checkpoint chains with one living handoff document per worktree, with an `agreed` section for the owner's orders, carried at every start ([0028 status](../0028-living-handoff/status.md)); 0029 removed its seed ([U236](../../specs/decisions.md#u236)).
- Whether real models store the order in `agreed` and carry it to the other host is verified only by synthetic tests. Whether the injected document goes stale (items the work has already overtaken) is not measured.

## Outcome

- One evaluation of the current main with the settings and criteria of 0025 and 0027, declared before the run, so each criterion compares with both; the results, the document diagnostics and the limits are reported to the owner, who then decides on a release ([U235](../../specs/decisions.md#u235)).
- The run waits for its own approval; this change prepares it (criteria, settings, repetitions, expected cost, stop conditions) and runs it only after that approval.

## Out of scope

- Product behavior changes, whatever the evaluation shows (a later change takes them up), and a release.
- Fixing staleness: this run is the baseline. The root fixes (a task boundary that closes the previous task's `open` and `next`, reconciliation of items against recent turns and git, superseding `agreed` items, invalidation instead of deletion, item age) and a task-switch scenario belong to a later change with its own evaluation.
- The comparison with other products ([U12](../../specs/decisions.md#u12)).
