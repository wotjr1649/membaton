# 0020 Late summaries: Plan

Follow [process](../../specs/process.md) and [decisions](../../specs/decisions.md#u94). One Cargo command at a time, attached under `tether` with a limit of about twice the expected time, isolated debug homes (`MEMBATON_TEST_HOME`) and free ports. Each code step starts with failing regressions (red first, then green) and ends with warning-free `cargo test --no-fail-fast`, `cargo clippy --all-targets`, the ignored concurrency suite (`cargo test --test concurrency -- --ignored`, 3,600 s limit: the change touches the database, the write path and the tick) and independent review to ACCEPT. The start path is untouched, so no breakaway or c8 check; if a step touches it, add them under [process](../../specs/process.md#checks). Synthetic transcripts and databases only, with inert marker strings in every opaque value; machine evidence stays in private evidence. No release, installation or paid evaluation run without the owner's separate approval ([U95](../../specs/decisions.md#u95)).

| Step | Deliverable | Additional gate |
| --- | --- | --- |
| P0 | [U220](../../specs/decisions.md#u220) and [U221](../../specs/decisions.md#u221) recorded; this change written; independent audit of the spec until PASS | Record the PASS in [status](status.md) before any product code |
| P1 | Schema 10 and work time ([spec 1, 7](spec.md#1-work-time)) | Red tests first; review ACCEPT |
| P2 | Work-order readers, continuation guard, eviction ([spec 2](spec.md#2-newest-and-oldest)) | Same |
| P3 | Order of runs ([spec 3](spec.md#3-order-of-runs)) | Same |
| P4 | Stale wait ([spec 4, 6](spec.md#4-stale-wait)) | Same |
| P5 | Eligible again: doctor and wait notice ([spec 5](spec.md#5-doctor-and-the-wait-notice)) | Same |
| P6 | Prompt management ([spec 9](spec.md#9-prompt-management)) | Same |
| P7 | Idle tasks ([spec 8](spec.md#8-idle-tasks)) | Same |
| P8 | Whole-change review to ACCEPT | Synthetic backlog drain under a small daily cap |
| P9 | Close (below) | Release only on the owner's word |

## P1 Schema 10 and work time

`src/db.rs` (`MIGRATE_10`, version 10, fresh database, the supported-version list, the migration backup path of the earlier steps); `CheckpointInput` gets an optional work time that only the summarizer supplies (`finish` in `src/summarizer/mod.rs`); `store_checkpoint` and `insert` in `src/policy.rs` stamp `occurred_ms`, `created_ms` and `verified_ms` separately (today one `:now` fills all three) and compute expiry and the task deadline from W; `assemble` reports the last eligible record's `timestamp` (classification unchanged, no parser bump).

- Migration from every older version to 10 and a fresh database: the index (`EXPLAIN QUERY PLAN` of the readers uses it), `summary_log.prompt_sha`, `task.touched_ms` with its backfill from names, groups, task deliveries and current session selections; a second opener migrates once; an unsupported version is refused before a backup is named; the refused older executable case.
- W from the last eligible record of a piece, Claude and Codex; a piece ending inside a record; split pieces each with their W; an open-turn run; agent `work_checkpoint` (W is `:now`); decisions unchanged.
- Bounds and fallbacks: missing, malformed, offset-form and far-future timestamps; a time before `started_ms` minus an hour; before the own previous summary's W; crossing bounds; `pending_ms` and run-start fallbacks; forward and backward clock jumps.
- Row: columns, expiry from W, a W older than retention (born past expiry, hidden, pruned after grace), a held head's `task.head_expires_ms`, replay of an event id, `retention apply` after the change, ranked search and the head line showing W.
- Leakage: marker strings in timestamps and record fields never reach model input, logs, columns beyond W, notices or doctor.

## P2 Work-order readers

`newest_live_in_worktree`, `HANDOFFS`/`HANDOFFS_IN` (`src/policy.rs`), `open_newest` and `analysis_of` (`src/taskctl.rs`), `evict`, `cont_valid`/`store_checkpoint`.

- For each work-order row of the spec 2 table: a drain of rows written later than the newest work (more rows than any read window) must not outrank it: start index, handoff notice and doctor line, previous-session analysis, eviction (finite cap; the new row survives; held heads protected; each branch keeps its newest work).
- Guard: a write that proves it continues a head with newer work becomes an ordinary row and leaves the head; an equal W continues.
- Unchanged by test: S/A selection and supersession of one session, the delta and its cursor, `list` order and pages, the task timeline, receipt numbers. Plan tests of the load suite still show the named indexes in use.

## P3 Order of runs

`next_key` in `src/summarizer/mod.rs`. Samples unchanged; handoffs and then the other pending sessions each by `stop_seq` descending (whole-change review finding 1); each session once per round (examined set); at each check the sessions not yet examined in this round, new arrivals included, re-ordered so a newer `stop_seq` and a new handoff go first; the 300 and 100 bounds, the hourly guard and the cap unchanged; the open-turn group unchanged.

## P4 Stale wait

`summarizer.skip_after` in `src/settings.rs` and the settings table; the judgement in `next_due`, the scan and the guarded update next to `clear_for_none`/`reset_position`.

- States: pending, blocked (format_unknown, source_missing), held (policy and input), faulted (range and sample), split, retrying, owed handoff (`handoff = 1`: skipped, the new session gets none), each just under and over the limit; latest activity by hook only, by transcript modification only and by both (the later counts); a session active within the limit with old pending work runs normally; a clock before the latest activity; open turns never.
- When: judged only where a run could start (paused cap, stopped backend, open circuit, list error keep the wait; resumption skips); the examination limit; the setting changed live.
- Safety: nothing sent or written (no checkpoint, range, task, receipt, supersession, metrics row); one `skipped_stale` row with NULL latency that no cap, guard or episode counts; one log line with the session id only; marker strings absent everywhere else.
- Lineage: a `derived-from` that lists an excluded session in the skipped range, first, middle and last, either `via`, past one window, excludes the session and moves nothing; an unreadable marker moves nothing and is judged again; a record of another shape or session proves nothing; excluded and Codex-copy sessions are never examined past the gate; the scan resumes across looks and restarts from the start.
- Forgotten events: a policy hold past the limit is consumed unsent; a later restore revives nothing; tombstones untouched.
- Races (red first): the end E fixed at the judgment and the scan limited to [position, E); during a multi-look scan a prompt hook, an open turn, a Stop, and an append without a hook (length at E changed) each abandon the skip, move nothing past E and judge again, so the new turn is summarized; a path change or a rewrite during the scan; an unfinished last line; a position at the end of the file.
- Clock: no judgment without a `peek_now` value; a forward jump, a pending jump and a jump accepted later never skip a recently active session, and the value used is the one `peek_now` gave.

## P5 Eligible again

The shared function in `src/summarizer/` used by `ready()`, `src/doctor.rs` `waits()` and `src/summarizer/wait.rs`. Parser-upgraded, length-changed and still-blocked sessions in the delayed count, the next retry and the notice's cause; more than 200 blocked files; an unreadable file; the "eligible again" and skipped words; read-only, no ids or text in doctor.

## P6 Prompt management

`src/sanitize.rs` limit table used by `check_checkpoint`, `fit()` and the instruction builder in `src/summarizer/mod.rs`; `prompt_sha` set where the call rows are built (`LogRow`) and in the explicit `summarizer test` row in `src/summarizer/setup.rs` (written outside `LogRow`).

- Golden files pin the whole instruction (English and each language form), the schema, every form of the corrective call's `core.language.note` and the fixed `SAMPLE`; the instruction text equals the shipped text byte for byte; the digest changes with one character of either; every call row (run, corrective, sample, explicit test) carries it, rows of no call hold NULL; MCP rejection and `fit()` agree on every limit boundary.

## P7 Idle tasks

`retention.task_idle`; `touched_ms` set in `src/taskctl.rs` (rename, grouping) and in `src/inject.rs` for a selection, after `task_block` has placed the block and `revert` can no longer apply; the closing function in `src/policy.rs` called from `Core::tick` after a prune that ran.

- Touches: each of select, rename, group, a single open task chosen on "continue" and the handoff recheck sets it for good, only when served (a selection reverted by `revert` leaves it null; once the block is placed it is never cleared); ungroup, split, analyze, timeline, detail and a goal continuation do not; the backfill covers names, groups, `delivery` rows with `source = 'task'` and a current `session.task_id`, and not a selection known only from deliveries past their 7-day retention; a selection by another session counts.
- Closing: an untouched open task with a head idle past the setting closes like an explicit closure (ordinary retention, deadline raised to now when passed, nothing deleted); a touched one never; a task with a successor is judged by its new head; pages of 200 with many tasks; existing tasks closed at the first tick; the settings stop, a clock more than a day off and a prune hold skip it; the log line; no notice.

## P8 Whole change

Whole-change review. A synthetic backlog (hundreds of sessions in a few worktrees, mixed ages) drains under a small daily cap, recent first, sessions idle past the limit skipped without calls, no burst past the guards, rows ordered by work time in every reader; an arrival and a handoff during a capped drain run before the old tail and no session runs twice in a round; the drain keeps the handoff marks the hooks set and still runs the newest Stop first; a load case with a few thousand pending sessions records one check's duration and the longest hook wait (private numbers).

## P9 Close

- Move the proven rules into [summarizer-runs](../../specs/summarizer-runs.md), [storage](../../specs/storage.md), [injection](../../specs/injection.md), [delivery](../../specs/delivery.md), [settings](../../specs/settings.md), [distribution](../../specs/distribution.md#doctor) and [decisions](../../specs/decisions.md); review to ACCEPT; `status.md` names the next action, change 0021 ([U221](../../specs/decisions.md#u221)).
- Operation, with the owner. Release only on the owner's word ([distribution](../../specs/distribution.md#release)). After the installation the owner removes the temporary `summarizer.daily_calls` 0 setting; confirm by doctor that the daily setting reads as intended. The first tick closes the untouched old tasks.
- Rows written late before the fix are not repaired.
