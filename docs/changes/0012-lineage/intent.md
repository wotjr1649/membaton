# 0012 Lineage: Intent

- Opened from [U71, U73, U77 and U78](../../specs/decisions.md) after 0011 closed; values in U79; split by U80, so freshness (deterministic state, incremental runs, catch-up, compaction hooks) is 0013 and read-time validation, per-item provenance and the restatement filter are 0014. Private inputs: `artifacts/0012/` (residual review, web research, analysis of the open questions), `artifacts/research/memory-review/`.
- Order (U80): source growth is bounded before 0013 makes runs more frequent.

## Problem

- **Inheritance gaps (residual review).** An agent checkpoint without sources replaces the summary it never merged, and the summary's corrections are superseded with it (RC3); a session with its own checkpoint ignores a newer handoff it was served whole (RC5); received handoffs are ordered by wall clock (RC6).
- **Source closures grow without bound.** Each write copies every ancestor, pruned ones included, so a lineage that runs across sessions and hosts holds n(n-1)/2 rows, and forget scans `memory_source` without a reverse index (RC4).
- **Forget is the only way to drop an outdated handoff.** Forgetting another session's old handoff hides every handoff derived from it, across sessions (R1, U78), and the MCP tool text offers forget for stale items.
- **A run whose source was forgotten repeats at every check** with no backoff, and doctor does not show it.

## Outcome

1. Inheritance: an agent checkpoint and the previous summary both go into the next summarizer call, which merges them (no correction is retired unmerged); a handoff served whole after the session's previous run is an input too and becomes a source (U80); receipt order is ledger order, not wall clock.
2. Provenance (U79): direct sources only, with a reverse index; ancestors and descendants by recursive query; a pruned middle row's parents linked to its children; forget, restore and purge reach the same rows as before; a load test of a long lineage with prune, forget, overlapping restore and purge.
3. Retire (U78, U79): `membaton retire <id>` and a `retire` option of MCP `memory_forget` mark an outdated checkpoint superseded without a cascade, restorable; the tool text says outdated means retire, wrong or secret means forget.
4. Forget with a cascade is two steps on every surface (U80): the first call changes nothing and returns the count, the ids and a token; the second passes the token and runs only while the affected set is unchanged.
5. `source_gone` retries with a backoff and is shown in doctor.

## Not in scope

- Freshness (0013, U80): deterministic state, incremental runs and the U79 trigger values, catch-up, compaction hooks and U73's start-block mark.
- 0014 (U80): read-time validation (U72), per-item provenance (U76), the restatement filter in shadow mode (U75).
