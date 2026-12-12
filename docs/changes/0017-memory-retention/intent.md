# 0017 Memory retention and defects: Intent

- Opened on 2026-12-12 by [U99](../../specs/decisions.md#u99), which sets the scope; [U100](../../specs/decisions.md#u100) rules standing decisions, [U101](../../specs/decisions.md#u101) their retirement and [U102](../../specs/decisions.md#u102) the P0 answers (settings, cleanups, spikes, evaluation). It takes the 0017 slot that [U93](../../specs/decisions.md#u93) gave to freshness; [0016](../0016-process-ownership/status.md) is paused and still reads its carried measurements when due.
- Private inputs: the read-only analyses `artifacts/0016/next-dev-codex.md` and `next-dev-claude.md` (the measurements on the user's machine stay there) and the durable-decision research `artifacts/0016/durable-claude.md` and `durable-codex.md`.
- The lineage contracts of [0012](../0012-lineage/spec.md) are not yet in `docs/specs/` (0012 is paused until its P10); where [storage.md](../../specs/storage.md) still describes a transitive closure, the 0012 spec and the code are current, and this change builds on them.

## Problem

Knowledge the user still needs leaves memory without anyone seeing it go, and nothing short of a CLI command, which the user never runs, keeps a lasting decision.

- **Checkpoints go early.** The per-worktree limit evicts the oldest live checkpoint by `seq` whatever its branch, so in a busy worktree with many branches a branch left alone loses its last handoff, unrestorable, well before the 30-day lifetime (measurements in the private inputs).
- **Expiry is silent.** Doctor lists decisions only before they expire; nothing tells the user that a decision expired and is deleted 7 days later, or that a worktree's last handoff is gone. A project nobody opens never shows the `[expiring]` label.
- **Injection drops the decisions near expiry first.** Decision lines are sorted by `verified_ms`, newest first, and both the 15-line limit and the budget cut from the end, so the lines that would carry `[expiring]` go first.
- **Nothing renews a decision.** `verified_ms` moves only through the CLI or a HEAD change between two writes; an agent re-writing the same decision on the same HEAD gets a new revision with the old expiry, and the 365-day limit ends every chain. Lasting rules have no place that survives time.
- **Retirement is all or nothing.** A decision ends by supersession, forget or expiry; there is no "the user withdrew it" that stays restorable, and a decision copied into checkpoint `why` texts lives on there after it ends.
- **Defects** (each confirmed in the code): the summarizer's size trigger keeps a stale measured length after a transcript path change or shrink; doctor says "the clock went back" for a forward jump; `restore` judges the grace period from the state change while `list` and prune use `min(state change, expiry)`; the Codex backend's stdout queue has no bound; migration `.bak` backups keep the full memory text forever, forgotten and purged items included; logs in MemBaton's own Codex home grow without cleanup.

## Outcome

1. Checkpoint eviction keeps each branch's newest live checkpoint (U99 a).
2. Expiring and expired-within-grace decisions and a worktree's last handoff are shown to the user in a session-start notice the model does not receive, and in doctor, with no CLI command needed (U99 b).
3. Injection keeps decisions near expiry or due for re-verification ahead of the others, and a user's verified re-statement renews an ordinary decision (U99 c).
4. A decision the agent marks standing with the user's own words, verified by the daemon against what the user typed in the bound session, has no time expiry; nothing else can create, change, retire or restore one (U100).
5. A standing decision retires only by a new revision or the user's verified reversal; conflicts, drift and age only label it and tell the user; a retired one stays restorable for 90 days; checkpoints refer to standing decisions by id instead of copying them (U101).
6. The six defects above are fixed or decided by a test; old migration backups, and Codex logs that Codex itself neither rotates nor caps, are deleted automatically (U102).
7. Every new policy number is a user setting with a default (U102).

## Not in scope

- Asking the user anything, MCP elicitation, and any CLI command the outcome depends on (U100).
- The summarizer's daily cap (a user setting; doctor only reports how often it was reached).
- Freshness and validation (U71, U72), the four-condition comparison (U74), privacy tests and the backend wizard (U39), memory-poisoning defence beyond U100's guards (U45).
- Moving 0012's contracts into `docs/specs/` (0012's own close).
