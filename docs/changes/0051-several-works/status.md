# 0051 Several works in one worktree: Status

- State: closed on 2026-12-26; opened on 2026-12-25 under [U273](../../specs/decisions.md#u273) and [U274](../../specs/decisions.md#u274), after 0050 was closed; see the [intent](intent.md), [spec](spec.md) and [plan](plan.md). Not released: the paid cases come first ([U265](../../specs/decisions.md#u265), [U275](../../specs/decisions.md#u275)), then 0050 and 0051 go out together, unless the owner decides otherwise.
- P0: the independent [U15](../../specs/decisions.md#u15) spec audit passed in its eighth round, before any product code.
- P1 (binding, start, prompt, `handoff_edit`): two reviews. Found and corrected, among others: a document answered without a second look at its authors, and shown items that were not recorded.
- P2 (ends, restores, privacy, command line): one review, accepted with minor findings.
- P3 (summarizer, quotes, instruction) and P4 (scripted scenarios) were reviewed together with the whole change by two views, for time. Found and corrected: a session that would have paid two calls for every summary after its work was ended, one task split in two works, a label that a model could copy into a text. The spec's 1.5, 4.2, 5.4, 5.7, 5.9 and 7 were amended for the findings.
- Checks: the whole suite ran once ([U276](../../specs/decisions.md#u276)). Two tests expected texts without the new labels and passed alone once corrected. Of the load tests four used the old form of a call and one passed its time limit only when run alone. Clippy has no warnings. c8 passed for both hosts, and `/clear` in a real Claude session carried its work on while a second one was live.
- Not run: an executable of 0050 on a database written by 0051 (a test writes what it would leave), and any summary by a real model.
- Next: the paid evaluation, as a change of its own.
