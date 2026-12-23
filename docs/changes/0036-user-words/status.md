# 0036 The user's words and Claude's new records: Status

- State: closed on 2026-12-23; opened the same day on the owner's word (the causes of `not_found` and `format_unknown`, before stage T2); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0 done: the causes are found by read-only looks the owner approved. The owner ruled on lineage by id, the question tool's answers, claude-mem and U144, and on including the document clean-up. The independent [U15](../../specs/decisions.md#u15) spec audit gave PASS on the second round (the first: one major finding, a chosen option restoring a standing decision, and eighteen minor ones; the second: five minor ones; all corrected before this line).
- P1 done: the record shapes, lineage by id, the reasons in the log and doctor's sentence; step review ACCEPT on the first round (two minor findings, corrected).
- P3 written beside it: the decisions, evaluation, overview and search wording; it is reviewed with the whole change.
- P2 done: the user's words from queued messages and the question tool, the whole transcript read, the tool text; the measured time is well inside its mark; step review ACCEPT on the first round (five minor findings, corrected).
- P4 done: `cargo test`, `cargo clippy --all-targets` and the load tests passed once on the integrated tree; the review of the whole change gave ACCEPT (four minor findings: three document wordings and one comment, corrected; the affected tests and Clippy ran again).
- P5 done: pushed to main. The rulings are U247 to U249 in [decisions](../../specs/decisions.md#u247).
- Not released: installed copies keep both defects until the next release. A question-tool answer, a message typed while the agent works and words before the last 8 MiB of a transcript give no evidence there, and an excluded session's lineage in a shape unknown to them is not followed.
- Not known: whether a message typed while the agent works also reaches the summarizer; the host's documentation does not say.
- Next: the owner chooses between a patch release and stage T2 of [0032's plan](../0032-general-memory/plan.md#stages-after-this-change).
