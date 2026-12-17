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

## Continuity and efficiency

[U117](../../specs/decisions.md#u117) as amended by [U119](../../specs/decisions.md#u119) extends this change in the following order after the [offline comparison](spec.md#offline-comparison) checks. These are product requirements for subsequent design and audit. Earlier passes do not cover these changes.

1. [Session exclusion](session-exclusion.md) before the first turn or for the rest of an existing session. Users can start separately without reintroducing excluded spans.
2. Keep verified standing decisions and the latest unfinished state of each independent task available across sessions. [Task continuity](task-continuity.md) governs selective delivery, corrections, control of parallel work and read-only analysis with or without a handoff document.
3. [Local time](local-time.md) for CLI, doctor, notices, daily limits and reminders, with one reset even after travel or clock changes.
4. Improve [retrieval and history](retrieval.md) with task and provenance in FTS5. Stay with rusqlite, direct SQL and measured Rust optimizations. Consider local embeddings separately only after documented semantic misses. Evaluate [supplemental English search](retrieval.md#supplemental-english-search) while preserving original evidence and existing results.
5. Under [U146](../../specs/decisions.md#u146), test short user terminology alongside exact code names on synthetic summaries, including the cost of retaining both names and a missing-word alternative. Keep existing goals, attempts, reasons and symbols. Measure explicit terminology, paraphrases, unrelated results, latency, response and storage cost separately. [U148](../../specs/decisions.md#u148) keeps present summarization. If mixed search loses for this reason in the competitive pilot, first test missing words without increasing the summary length or displacing the goal, recorded failures, reasons or identifiers. Recheck retrieval and cost before changing the product. [U149](../../specs/decisions.md#u149) compares the original wording to a single technical query drafted without the answer, on the two existing sets of paraphrases. Report gains, misses and costs separately. Under [U150](../../specs/decisions.md#u150), if a pilot loss instead comes from query wording, first test guidance to keep exact identifiers and use short technical terms for the description within the [existing budget](spec.md#compact-tool-descriptions). No extra call or database change. Keep the twenty competitive cells and product unchanged.
6. Apply [the development condition](comparison.md#scope) under [U144](../../specs/decisions.md#u144). Defer general work, including project-wide deletion and an HTML interface, while preparing evidence or resolving demonstrated losses. [P8k](comparison.md#pilot-collection) connects measurements to the existing comparison under [the authorized limits](comparison.md#pilot-operating-limits).

## Deferred backup direction

[U145](../../specs/decisions.md#u145) is a future design decision. Keep the current implementation and [0017 backup checks](spec.md#9-backup-and-log-cleanup) in force. On resumption, skip full snapshots on unchanged formats and on simple changes proven reversible. Announce one recovery copy before a change that transforms existing memories, including schema 7 to 9. If another copy would be needed, warn in advance. After successful migration and a verified healthy start, keep at most the latest recovery copy for at most seven days. Defer cleanup on failure or uncertainty. Preserve the file-ownership and time checks. Define and audit safe transition rules for older backups before implementation. No existing data is to be moved or removed by P8j.

## Boundaries

No automatic extension from use, new model call for conflict detection, rewrite of existing checkpoint text, instruction-file edit, change to the released count defaults, or general freshness and validation work. [U72](../../specs/decisions.md#u72) follows this change. The full [U74](../../specs/decisions.md#u74) four-condition study (including combined use), broader privacy work, backend wizard and additional poisoning defenses remain separate.

Private evidence stays in `artifacts/0016/` (next-development and durable-decision reports) and `artifacts/0017/` (standing analyses, earlier audits and P1).
