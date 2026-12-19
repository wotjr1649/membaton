# 0022 Turn digest: Plan

Follow [process](../../specs/process.md) and [decisions](../../specs/decisions.md#u94). One Cargo command at a time under `tether`, isolated debug homes (`MEMBATON_TEST_HOME`), free ports, synthetic transcripts and hook inputs with inert marker strings. Machine evidence stays in ignored `artifacts/0022/`. The change touches the database, write paths and tick (load tests) and `src/hookcli.rs` (breakaway tests and host-check c8 for both hosts).

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Plan review ACCEPT; rulings [U226](../../specs/decisions.md#u226); this spec; independent audit | Record the audit PASS in [status](status.md) before any product code |
| P1 | Sections 1, 2 and 7: request fields, capture, turns, marks, schema 11 | Red tests first; step review ACCEPT |
| P2 | Sections 3 and 4: groups, snapshots, input, instruction and golden files, conflicts, malformed rule, holds, lineage-only scan, unknown labels, D3 consumption | Red tests first; step review ACCEPT |
| P3 | Sections 5 and 6 and the contracts; doctor and notices | Step review ACCEPT |
| P4 | Checks: `cargo test --no-fail-fast`, `cargo clippy --all-targets`, `cargo test --test concurrency -- --ignored`, `python -I scripts/run_breakaway_tests.py`, host-check c8 both hosts with the answer item | All pass with no warnings; whole-change review ACCEPT; push the integrated result |
| P5 | Close; release only on the owner's word ([distribution](../../specs/distribution.md#release)) | Backup, update at the pending floor, doctor |

## Verification by section

- Fixtures: the summarizer test fixtures move to synthetic hook prompt, answer and identity; tests of removed paths (size trigger, `open_turn_chars`, skip_after, transcript input) are replaced by tests of the new behavior, never deleted unreplaced; strict-parser tests for MCP standing quotes and older excerpts stay.
- 1: subagent signals never reach a turn; excluded, switched and unconfirmed sessions store nothing; `[]` stores nothing and clears; control forms (Analyze, control only, continue plus work, rolled-back selection); filter order; a secret across the cut boundary; Unicode at the cut; embedded block removal; seams recorded; no text in logs; over-limit stdin; prompt and answer just below the limit, heavy JSON escaping, long environment and control fields, the exact body limit and one byte over; slow stdin and the watchdog.
- 2: redelivered prompt; prompt after consumption (mark); Stop with and without identity; Stop matching no row; StopFailure; Interrupt; continued turn replacing the answer; prompt while open; stand-in then late Stop; the anchor with the prompt record written before and after the hook; guard changes; attribution: A closes, B closes, then A's read; a worktree move before the read; restart with several rows lacking attribution; a late same-identity Stop keeping the first attribution.
- 3: groups across a task switch and a worktree move; snapshot invalidated by a late answer, a drop and an exclusion before dispatch, before retry and at apply; exact deletion with newer and open rows kept; a reached call invalidated after dispatch keeps its log, latency, cap and backend effects once, one invalidated before dispatch is no call; budget order and marker; left-out rows consumed; conflict quote inside, across a seam and in a left-out prompt; no `memory_range`; malformed twice, once then valid, unit dissolved, restart between; transient failures not counted; policy hold across appends and restart; golden digest.
- 4: unknown, malformed and ambiguous records consumed; identifier, secret-shaped and invalid labels; log once; lineage marker found, unreadable and of another shape; D3 for open, NULL-path, NULL-position (judged from byte 0: normal completion at E, an excluding lineage record, an unreadable marker moving nothing, a hook and a restart racing), missing-source, at-end, split, held, faulted and blocked sessions, a hook arriving before the first look, several windows and a restart between, a digest retry unit coexisting, completed once, never touching turns, and no digest call before completion.
- 5: drop per turn with newer kept, during pause and circuit, clock rule, mark kept, log and doctor.
- 6: removed keys warn only; no open-turn call.
- 7: fresh 11; every older version to 11; concurrent openers; failure rollback; preserved rows.
- c8: the isolated home enables capture (a test backend in `summarizer.backends` and `summarizer.daily_calls` 0, the pause 0022 keeps, so no idle or handoff run consumes the rows before they are read; a handoff leaves them in place); a codeword final answer reaches its turn row paired with its main prompt on both hosts; a null answer gives prompt only; a Claude subagent's Stop never reaches the main row.

## Contracts at P3

[summarizer runs](../../specs/summarizer-runs.md) (session state, triggers, stale wait replaced, input table and rules, instruction, outcomes), [transcript](../../specs/transcript.md) (role of the parser, unknown records), [storage](../../specs/storage.md) (schema 11, turns, marks, excerpt ranges of digest checkpoints, lifetime), [settings](../../specs/settings.md), [hosts](../../specs/hosts.md) (request fields, coverage), [delivery](../../specs/delivery.md#summary-wait-notices), [doctor](../../specs/distribution.md#doctor).
