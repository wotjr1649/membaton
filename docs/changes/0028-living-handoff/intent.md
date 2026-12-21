# 0028 Living handoff document: Intent

## Problem

- Neither evaluation (0025, 0027) met its declared criteria as a whole in either direction (leakage and the trap count passed; claude-codex now passed in 0027). In all 64 on and now repetitions no checkpoint carried the user's order decision; in the on cells the order reached the next host only when the first host's agent had recorded a decision (claude-codex 6 of 6 against 0 of 2, codex-claude 4 of 4 against 0 of 4). Each summary rewrites the checkpoint from scratch, and a detail it leaves out once is gone ([0027 status](../0027-handoff-reevaluation/status.md)).
- A start carries no checkpoint body; the handoff reaches the next session only through a typed "continue", a task number, a selection and a pending recheck ([U122](../../specs/decisions.md#u122), [U232](../../specs/decisions.md#u232)). The 0025 misses came from that machinery (a finished checkpoint belongs to no task), and the immediate switch (now) depended on a second prompt.
- The freshness mark appeared in all claude-codex now texts and in none of the codex-claude ones; the cause is not known.
- Task numbers, chains, groups, protection, idle closure, outcome codes and the finished block make up about a third of the policy and injection code and most of the contract text, and the session-start hook shows over a hundred open tasks nobody picked.

## Outcome

- Each worktree has one living handoff document that both hosts edit: the summarizer edits it from closed turns, an agent edits it through one MCP tool, and the user can show or clear it. An edit adds or removes items by id; nothing in it disappears unless an edit removes it or a section limit drops its oldest item, so a detail written once stays.
- The document has a section for the details the user decided for this work (orders, formats, names, limits), kept through the injection's reduction.
- Every session start in the worktree carries the document with its freshness mark, beside 0026's recent turns of other sessions, and a prompt carries it again when another session changed it, so neither a typed request nor a task choice is needed to receive a handoff.
- Checkpoint chains, task numbers and their controls, outcome codes, the finished block, session analysis and timelines are retired from code, contracts and decisions; a schema 13 migration seeds each document from the worktree's newest checkpoint and keeps the old checkpoints readable until their own expiry.
- Decisions, standing decisions, sessions, turns and their capture, the delivery ledger, metrics, search and session exclusion keep their contracts except where they name a retired feature.

## Out of scope

- A paid evaluation run and a release: each needs the owner's word ([U95](../../specs/decisions.md#u95)).
- Changing the summarizer backends, models or the turn digest ([U226](../../specs/decisions.md#u226)).
- A per-item history of document text, documents shared across worktrees, and the comparison with other products ([U12](../../specs/decisions.md#u12)).
