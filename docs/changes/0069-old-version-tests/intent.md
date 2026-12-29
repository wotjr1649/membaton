# 0069 Tests of old versions: Intent

MemBaton opens a database of every schema from 1 on and has tests for each step, written one change after another. Many repeat what a newer one says too. The owner wants them looked through, the slowest first, and wants to be asked then whether an old version loses its support ([U326](../../specs/decisions.md#u326), [U331](../../specs/decisions.md#u331)).

The outcome: fewer tests of old versions, with no defect that one of them caught passing unseen, and an answer to the question of support.

- Tests that repeat each other go, or become smaller. Each one is named to the owner, who approves the list before anything is deleted.
- Whether support ends is a question of its own. Without the owner's word it stays as it is.

Not in this change: product code, unless the owner ends the support of a schema; other slow tests; a release.
