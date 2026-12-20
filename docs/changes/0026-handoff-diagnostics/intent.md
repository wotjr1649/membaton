# 0026 Handoff diagnostics: Intent

## Problem

- The 0025 evaluation of 0.16.0 met none of its declared criteria in either direction although MemBaton on beat off in both ([0025 status](../0025-release-evaluation/status.md)). One on session per direction received no injection although its checkpoint was written, no checkpoint carried the order decision, and the immediate switch (now) did worst.
- Nothing records why a session received no checkpoint, so a missed handoff is invisible until an evaluation counts it.
- An injected checkpoint does not say whether newer turns are still waiting to be summarized, so the next host cannot tell a current handoff from a stale one; at an immediate switch the summary is not written yet and the next host starts without the other host's latest work.
- The evaluation harness broke five times on files a new Codex CLI writes into its home, cannot show which Codex model a work turn used, and gates runs on a Claude Code minimum version.

## Outcome

- The two misses of 0025 are explained from evidence, and each product defect among them is fixed with a regression test.
- Every injection records, as fixed codes and counts, why it carried no checkpoint, and `membaton doctor` shows those counts.
- An injected checkpoint says how many closed turns of its worktree are not yet summarized; at a session start right after the other host's work, the unsummarized recent turns are injected at once, bounded and without an LLM call.
- The harness no longer gates on CLI versions, tolerates CLI-internal files in its Codex home while still refusing anything that can hold conversation or credentials, and records each Codex work turn's model.

## Out of scope

- The living handoff document, the retirement of checkpoint chains and task numbers, and the contract cleanup: change 0027, as the owner decided before this change ([U231](../../specs/decisions.md#u231)).
- A release and a paid evaluation run: each needs the owner's word.
