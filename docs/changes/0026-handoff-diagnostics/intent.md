# 0026 Handoff diagnostics: Intent

## Problem

- The 0025 evaluation of 0.16.0 met none of its declared criteria in either direction although MemBaton on beat off in both ([0025 status](../0025-release-evaluation/status.md)). One on session per direction received no injection although its checkpoint was written, no checkpoint carried the order decision, and the immediate switch (now) did worst.
- Nothing records why a session received no checkpoint, so a missed handoff is invisible until an evaluation counts it.
- An injected checkpoint does not say whether newer turns are still waiting to be summarized, so the next host cannot tell a current handoff from a stale one; at an immediate switch the summary is not written yet and the next host starts without the other host's latest work.
- The evaluation harness broke five times on files a new Codex CLI writes into its home, cannot show which Codex model a work turn used, and gates runs on a Claude Code minimum version.

## Outcome

- Each 0025 miss has a diagnosis that separates what the evidence shows from what stays unexplained; each product or harness defect found is fixed with a regression test, and a miss the contracts intend goes to the owner as a scope question.
- An injection that was due a checkpoint and carried none records why as a fixed code, and `membaton doctor` shows those counts.
- An injected checkpoint says how many closed turns of its worktree are not yet summarized; at a session start right after another session's work, its unsummarized recent turns that already passed the summarizer's own eligibility judgment are injected at once as labelled past excerpts, bounded, best effort and without an LLM call, and a start that had to withhold them is counted.
- The harness no longer gates on CLI versions but checks the credential scrub by function, tolerates CLI-internal files in its Codex home without letting anything survive between repetitions, and records each Codex work turn's model.

## Out of scope

- The living handoff document, the retirement of checkpoint chains and task numbers, and the contract cleanup: change 0027, as the owner decided before this change ([U231](../../specs/decisions.md#u231)).
- A release and a paid evaluation run: each needs the owner's word.
