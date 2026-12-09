# 0012 Freshness: Intent

- Opened from [U71, U73, U77 and U78](../../specs/decisions.md) after 0011 closed. Private inputs: `artifacts/0012/` (residual review, web research), `artifacts/research/memory-review/`.

## Problem

- **A long session's handoff is old.** The summarizer runs after a turn ends and an idle wait (summarizer-runs.md); a turn that stays open for hours, or a session that is killed, leaves the handoff at its last run. SessionEnd cannot carry a run: both hosts give it 1 to 1.5 s and skip it when the terminal closes (web-hooks-incremental.md).
- **The middle of a long window is lost.** An input over 24,000 characters keeps its first 30% and last 60%, and the offset then moves past all of it (U71).
- **The model writes what code knows.** Branch, HEAD, touched and uncommitted paths are restated by the summarizer; every vendor's compaction scores worst on this artifact trail (Factory, web-methods.md), and restatement stayed at 73% (U68).
- **Compaction drops the handoff.** Nothing asks Claude's compaction to keep corrections and open work, and neither host gets the prepared memory back after it (U73).
- **Inheritance gaps (residual review).** An agent checkpoint without sources replaces the summary it never merged, and the summary's corrections are superseded with it (RC3); a session with its own checkpoint ignores a newer handoff it was served whole (RC5); received handoffs are ordered by wall clock (RC6).
- **Source closures grow without bound.** Each write copies every ancestor, pruned ones included, so a lineage that runs across sessions and hosts holds n(n-1)/2 rows, and forget scans memory_source without a reverse index (RC4). More frequent runs make this worse.
- **Forget is the only way to drop an outdated handoff.** Forgetting another session's old handoff hides every handoff derived from it, across sessions (R1, U78).

## Outcome (to be sized in spec)

1. Code records the deterministic state of a run (branch, HEAD, uncommitted and touched paths, commits since the previous checkpoint, activity time) and renders it into the handoff; the summarizer writes only intent, rejected approaches and why, corrections, open questions and the next step.
2. Runs are incremental: during an open turn, by input size or a maximum wait, one run per session at a time; the input is processed in order and the offset moves only past what was sent, so no middle is lost. Input with no change, or only harness records, makes no call.
3. Catch-up: at daemon start and session start, a session whose transcript grew past its offset is run before its next injection when cheap, otherwise marked.
4. Compaction: Claude's PreCompact prints a fixed keep-instruction and raises the session's run priority; Codex's PreCompact only raises it (its output is ignored); SessionStart with source compact injects the prepared handoff on both hosts, each checked in a test home first.
5. Inheritance: an agent checkpoint and the previous summary are both inputs until merged (no correction is retired unmerged); a handoff served whole after the session's previous run is an input too; receipt order is by ledger order, not wall clock.
6. Closure bound: a measured limit on memory_source per checkpoint that keeps forget and purge reach (for example, a lineage root id instead of a copied ancestor list), with a reverse index; a load test of a long lineage with prune, forget, overlapping restore and purge.
7. Retire (U78): `membaton retire <id>` and a `retire` option of MCP `memory_forget` mark an outdated checkpoint superseded without a cascade; `forget` prints the number of checkpoints it will hide and asks before it runs on a console.
8. Cost stays bounded: per-session minimum interval, the daily cap, no repeated summarize jobs, source_gone with a backoff and shown in doctor.

## Not in scope

- Read-time validation (U72), per-item provenance (U76) and the restatement filter (U75): 0013 (U77).
- The correction memory of U70; the paired comparison 0006.

## Decided (U79)

- Triggers: 10,000 characters or 20 minutes during an open turn, at most one run per session per 10 minutes; in-turn runs stop at 80% of the daily cap.
- Merge: the agent checkpoint and the previous summary go into the next summarizer call together.
- Provenance: direct sources with a reverse index; recursive descendants; a pruned middle row's parents are linked to its children.
- Retire: CLI `membaton retire <id>` and a `retire` option of MCP `memory_forget`; no new tool.
