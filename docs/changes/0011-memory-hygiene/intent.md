# 0011 Memory hygiene: Intent

- Status: drafting; revised after spec audit 1 ([status.md](status.md)).
- Opened from [U68](../../specs/decisions.md) (the order after 0010), [U69](../../specs/decisions.md) and the inheritance and supersession part of [U72](../../specs/decisions.md); [U74](../../specs/decisions.md) keeps it before 0012, and [U75](../../specs/decisions.md) moves the write-time restatement filter out of it. A review of the real memory on this PC on 2026-12-09 (private) found the causes below.

## Problem

- **Forgotten text lives on.** The summarizer's previous-checkpoint input is the worktree's latest live checkpoint, whoever wrote it ([summarizer-runs.md](../../specs/summarizer-runs.md), Input), and its write carries no `source_ids`, so `memory_source` holds no row for a summarizer checkpoint and forget and purge ([storage.md](../../specs/storage.md)) cannot follow it. Test checkpoints that the user forgot (#126, #127) had already been merged into #128 and #144, which stayed live and were injected. Forget also leaves a superseded descendant untouched, which a later run could pick up again.
- **A parallel session's checkpoint is inherited.** A session summarizes on top of a newer checkpoint of another session that it never saw, so one session's test goal or stale open items spread to the next.
- **Handoffs pile up.** Only a summary supersedes an earlier summary. All 54 agent checkpoints stayed live beside 27 summaries written within 5 minutes after them, so one handoff was stored twice.
- **Harness records pass as user text.** In this project's Claude transcripts, 21 task notifications (median 5,800 characters, holding a whole subagent result), 5 shell inputs and 5 shell outputs reach the summarizer as "User:" items; the summarizer is told to record the user's corrections.
- **Decisions restate documents.** `decision_upsert` has no criterion, and the 7 active decisions on this PC restate one project's spec; they expire after 90 days while the document stays.
- **Expiry is silent for the person.** The `[expiring]` and `[reverify]` labels go to the model only; doctor and `list` flag nothing.
- **Drops are invisible.** The summarizer's output fitting drops items beyond a field's count or cuts text with no trace, and can leave an item that is only "…".
- **Codex fallback.** Without the login link the summarizer's Codex runs in the user's home and loads the user's `AGENTS.md` as instructions; the contract does not say so.

## Outcome

1. The previous checkpoint of a run is this session's own latest eligible live checkpoint (agent or automatic) or, when it has none, the handoff the session received whole, never a newer checkpoint of a parallel session. The written checkpoint records it as its source. Forget and purge reach every descendant, superseded ones included, and no checkpoint is written on a source with a forgotten ancestor, at selection or in the write transaction.
2. A session's next summary supersedes that session's earlier agent and automatic checkpoints of the same worktree, never another session's.
3. Complete host records leave the summarizer's input or become one tool line; a well-formed MemBaton data block pasted into a conversation is removed; typed text that only resembles either is kept.
4. The `decision_upsert` description says to record only what instruction files, documents and code do not already state; the fixed-cost gate still passes.
5. `membaton doctor` names the decisions near expiry or due for re-verification, by the injection labels' own rule; nothing is injected.
6. The summarizer's dropped items are counted as metrics; an item cannot become only "…".
7. The Codex fallback's loading of the user's `AGENTS.md` is documented and printed by `summarizer test`.
8. Release 0.5.2 only after the user says so; the effect is measured after it with numbers only.

## Not in scope

- The write-time restatement filter of [U68](../../specs/decisions.md) (73% of new checkpoint lines restated the repository at 0009's closing): moved to 0012 by [U75](../../specs/decisions.md), to be calibrated prospectively in shadow mode on the fields left to the summarizer.
- Everything else of [U71](../../specs/decisions.md) and [U73](../../specs/decisions.md) (change 0012): deterministic state moved out of the model, incremental runs, the offset and middle-loss fix, read-time validation, compaction and the first prompt.
- The correction memory of [U70](../../specs/decisions.md) and any user-wide memory.
- Selective deletion of single items inside a derived checkpoint; changing lifetimes (30 and 90 days); the rule skip (stays off, [U68](../../specs/decisions.md)).
- Schema changes beyond the one column of [spec.md](spec.md) section 2.
