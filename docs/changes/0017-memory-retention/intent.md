# 0017 Memory retention and defects

## Starting point

[U99](../../specs/decisions.md#u99) opened this change in the [U93](../../specs/decisions.md#u93) slot. [U100](../../specs/decisions.md#u100) and [U101](../../specs/decisions.md#u101) govern standing decisions and retirement. [U102](../../specs/decisions.md#u102) sets policy defaults, cleanup and host checks. [U105](../../specs/decisions.md#u105) changes promotion sources and limits and adds promotion on repeated statements. [0016](../0016-process-ownership/status.md) remains paused with its carried measurements.

[0018](../0018-memory-without-loss/status.md) shipped 0017 P1’s size, clock, restore, queue and cap-history fixes, and deferred its unused settings. Start from the released [storage](../../specs/storage.md), [summarizer](../../specs/summarizer-runs.md) and [delivery](../../specs/delivery.md) contracts. Keep the optional limits and safety checks of [U103](../../specs/decisions.md#u103) and [U104](../../specs/decisions.md#u104), branch protection, bounded reads and user-visible waits. The earlier audit covers only the pre-pause scope.

## Problem

- A host can name its transcript before creating it. The first tool call may then miss a complete user line that already exists, leaving a requested standing decision ordinary.
- A decision can expire and disappear during a project’s quiet period. A worktree can lose its last handoff without a warning. Even live decision lines near expiry are among the first lost when an injection is full.
- An agent repeating a decision on the same HEAD cannot renew it. An ordinary chain expires within 365 days even when the user wants a lasting rule. A memory read or a model repeating it proves nothing about the user’s intent.
- A user can reverse a rule. Forgetting its whole chain can also hide dependent work, while the old wording may survive in earlier checkpoints.
- A migration backup can keep memory from before a forget or purge. The user needs to know what remains on disk and when it goes.

## Outcome

1. Show nearby and recent expiries, including each worktree’s last handoff, at session start to the user and in doctor. Put ordinary decisions needing attention earlier within each trust group. Allow verified restatements to renew them within their chain limit.
2. Keep a lasting decision without time expiry when the agent supplies the user’s verified words and the required write guards. Also promote the same ordinary decision on verified statements in distinct interactive sessions over time. No question, elicitation or CLI command is required.
3. Enforce live and rolling project limits independently, with no session limit by default. Neither non-interactive nor overlong input promotes. Never count injected memory, recall, revisions, references or the summarizer’s words.
4. Require verified user evidence for a standing change, retirement or restoration. Show changes, conflicts, drift and age. Only the user’s verified reversal retires a decision. Preserve explicit forget and purge rules. Refer to live standing decisions by id in new summaries.
5. Explain and age out migration backups safely. Show the space used by MemBaton’s own Codex logs and respect Codex’s own maintenance. Make the policy thresholds configurable.
6. Honor the [U114](../../specs/decisions.md#u114) setting order on read and when another setting is saved. A duplicate representation can otherwise change retention, summary cost or standing limits.
7. Resume automatic summaries at supported Claude mode records and Codex web search extensions under [U115](../../specs/decisions.md#u115). Preserve unclassified input at its original position.

## Boundaries

No automatic extension from use, new model call for conflict detection, rewrite of existing checkpoint text, instruction-file edit, change to the released count defaults, or general freshness and validation work. [U72](../../specs/decisions.md#u72) follows this change. The four-condition comparison, broader privacy work, backend wizard and additional poisoning defenses remain separate.

Private evidence stays in `artifacts/0016/` (next-development and durable-decision reports) and `artifacts/0017/` (standing analyses, earlier audits and P1).
