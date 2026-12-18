# 0020 Late summaries: Spec

This amends [summarizer runs](../../specs/summarizer-runs.md) (order of runs, a stale wait, instruction and limits), [storage](../../specs/storage.md) (schema, checkpoint write, lifetime items 4 and 8, tasks), [injection](../../specs/injection.md#session-start-and-right-after-compaction) (start index), [delivery](../../specs/delivery.md#summary-wait-notices) (handoff notice, wait notice), [settings](../../specs/settings.md) and [doctor](../../specs/distribution.md#doctor), under [U103](../../specs/decisions.md#u103), [U106](../../specs/decisions.md#u106), [U117](../../specs/decisions.md#u117), [U122](../../specs/decisions.md#u122), [U125](../../specs/decisions.md#u125), [U126](../../specs/decisions.md#u126), [U129](../../specs/decisions.md#u129), [U133](../../specs/decisions.md#u133), [U218](../../specs/decisions.md#u218) and [U220](../../specs/decisions.md#u220). Earlier rules hold unless replaced here. [Plan](plan.md) names the verification of each section.

## 1. Work time

- **Columns.** `memory.occurred_ms` is the time the checkpoint's work happened (the work time, W); `created_ms` is the time it was written; a checkpoint's `verified_ms` equals W.
- **Source.** For a summarizer write, W is the `timestamp` of the last record, in the range the piece consumes, that holds an eligible item, read as an RFC 3339 instant from the record's own top-level string and nowhere else. It is never logged, rendered, sent or stored beyond W; classification and the parser version do not change. A missing or unreadable time falls back to the session's `pending_ms` when set, else to the run's start.
- **Bounds.** W is never after the clock rule's `:now` at the write (a future record time counts as `:now`) and never before the larger of one hour before the session row's `started_ms` and the work time of the session's own newest live summary of this worktree, so one session's checkpoints stay in order; bounds that cross give the upper one. A bound only moves W, it never rejects a write.
- **Why the record time.** It is exact per piece. The Stop time is not stored (only `stop_seq`), covers only the last Stop of a backlog and does not exist for an open-turn run. `pending_ms` marks the first Stop of the whole wait and so understates every later piece of a long backlog; it stays only the fallback.
- **Row.** `occurred_ms` is W, `created_ms` is `:now`, `expires_ms` is `max(W + retention.checkpoint, :now)` (`retention apply` already computes it from `occurred_ms`); a row whose work-time deadline has passed is written already past expiry (hidden at once, deleted by prune after the grace). A held (unfinished) checkpoint keeps its protected expiry and stores that deadline in `task.head_expires_ms`. `state_changed_ms`, `chain_created_ms`, supersession and forget times stay write times. The event id, payload hash and replay rules do not include W.
- **Unchanged.** `work_checkpoint` (MCP) has no work-time field: its W is `:now`. Decisions are unchanged. The head line's date, the `since` filter, task timeline dates and the ranked search order (`max(verified_ms, occurred_ms)`) already read `occurred_ms` and now show and sort by W.
- **Not done.** Rows written before this change keep the write time in both columns; no repair is made.

## 2. Newest and oldest

Write order (`seq`) stays the clock of "what changed since you looked" and of one session's own chain. Work order (`occurred_ms`, then `seq`) is the clock of "which work is newer" wherever the answer decides what is injected or what the current state is:

| Use | Decision |
| --- | --- |
| Start index, newest open tasks | Work order |
| Handoff notice and its doctor line (newest live checkpoint per worktree) | Work order; its expiry is work-based |
| "Previous session" analysis ([search](../../specs/search.md#history-and-analysis)) | Work order |
| Task head and continuation | A write takes over a head only when W is not before the head's `occurred_ms`; otherwise it is written as an ordinary row (not held, no task) and the head stays |
| Count eviction ([storage](../../specs/storage.md#lifetime-rules) item 8) | Work order: each branch protects its greatest (`occurred_ms`, `seq`), eviction takes the least; the row this write inserted is not evicted by it; held heads stay protected |
| Own previous checkpoint S, agent rows A, supersession up to S ([runs](../../specs/summarizer-runs.md#previous-checkpoint)) | `seq`: one session writes in position order |
| Received handoff R | Receipt number: delivery time |
| Prompt delta and cursors, `list`, `memory_recall` without a query, prune and relinking, task timeline order | `seq`: change feed, record order and ancestry are write order; displayed dates are W |

**Schema step.** The bounded reads need an index in work order, so the change is one schema step, schema 10 (section 7). It is the simplest correct way: re-ranking the newest rows by `seq` fails exactly in a backlog drain, where many late rows sit above the newest work; marks on late rows add state to clean up; an age rule is not exact. The step drops and recreates `memory_ckpt_worktree` with `occurred_ms` before `seq` in each of its two groups (held and ordinary); readers order by `occurred_ms DESC, seq DESC` and merge the groups in that order. Rows written before the change have equal write and work time, so their order is unchanged.

## 3. Order of runs

[Runs](../../specs/summarizer-runs.md#when-a-run-starts) replaces "owed sample, handoffs, then `stop_seq` order" for pending work by: owed samples as today (oldest first); then handoffs by `stop_seq` descending; then the other pending sessions by `stop_seq` descending, so the most recent work runs first in both groups. A prompt or a non-compact session start marks the other pending, closed-turn sessions of its worktree as owed handoffs, so in a busy worktree most of a backlog is in the handoff group; newest first there writes first the checkpoint a new session receives, which since [2](#2-newest-and-oldest) is the newest by work time. Open turns without pending work follow as today.

- `stop_seq` is a counter, so recency does not depend on the clock.
- At each check the order is that of the pending sessions not yet examined in this round, new arrivals included, by the rule above; a session runs once per round and the round ends when that set is empty. So a newer `stop_seq` and a new handoff go ahead of the old tail. Accepted consequence: under a cap, a steady stream of new arrivals can push an older session past `skip_after`, and it is then skipped without a call. The 300 candidates and 100 pieces per check, the hourly guard, the breakers and the daily cap are unchanged.

## 4. Stale wait

- **Setting.** `summarizer.skip_after`: duration, default `24h` (section 6).
- **When.** A pending, closed-turn session is **stale** when its latest activity, the later of its last hook (`last_seen_ms`) and the transcript's last modification (the clock the idle trigger uses), is at least the setting old. A session active within the setting runs normally however long its pending work has waited, so recent work is never dropped. It is judged where a run could start: when a session is examined in a round (a usable backend and a daily cap not reached), after the exclusion gate of [session exclusion](../../specs/scope-session.md#session-exclusion) and before `ready` and `due`. So a pause, stop, circuit or list error keeps waits as they are, and when runs resume the stale ones are skipped, not called. Blocked (format or missing source), held, faulted, split and retrying sessions are judged the same way; a clock before the latest activity is never stale. Staleness is judged only when `policy::peek_now` gives a value (the wall clock within a day of the high-water mark, no jump pending), and with that value; otherwise the session is not judged at that look.
- **Action.** Nothing is sent. The position moves to the end of the last complete line (as the opt-out of [session state](../../specs/summarizer-runs.md#session-state) does); `pending_ms`, handoff, item (kept when the position does not move, as for a missing source), record digest, split, retry, block, fault and hold state, the failure count, the open-input attribution and the read-only-answer mark are cleared. The end E of the skip is fixed at the judgment (the last complete line then). The lineage scan covers exactly [position, E), and the guarded update (host, session, project, path, position as the run's `finish` checks) applies only while `hook_seq`, `stop_seq`, `turn_open = 0` and the transcript length at E are unchanged since the judgment, and never moves past E. After any change (a prompt hook, an open turn, a Stop, or an append without a hook) the skip is abandoned and the session is judged again, so a resumed session's new turn is never consumed. A session whose handoff is owed (`handoff = 1`) is skipped like any other: the new session then receives no handoff. No checkpoint, no `memory_range`, no task, receipt, supersession or `metrics` change is written. It writes one `summary_log` row with outcome `skipped_stale`, no backend and no latency (so it counts toward no cap, guard or vendor episode) and one `hook.log` line naming the session id only.
- **Lineage is still judged.** The skipped range is read in the usual windows (at most the per-look windows, resuming at the next look; scan state in memory only) and every line that holds the literal `derived-from` or a backslash-u escape (`\u`) is classified by the ordinary rules, so the skip never classifies less than a run would. A [Claude lineage](../../specs/scope-session.md#claude-lineage) record that lists an excluded session excludes this one (the boundary applies, nothing moves); a marker that cannot be looked at moves nothing and the session is judged again at the next look; a record of another shape proves nothing. Without this a skip would pass the only record that proves lineage. The Codex copy header is judged by the gate before the skip.
- **Forgotten events and exclusion.** The skip sends and writes nothing, so no forgotten-event, tombstone or consent rule can be bypassed. A `policy` hold is consumed unsent; restoring the event later cannot bring the skipped input back. An excluded session is never examined past the gate and gets no log line.
- **Doctor.** The waits item shows "<n> stale waits skipped in the last 7 days", counts of `skipped_stale` rows, fixed words ([section 5](#5-doctor-and-the-wait-notice)).
- **Amendment.** For waits past the setting the order and no-loss rule of [U103](../../specs/decisions.md#u103) does not hold: that input is never summarized. The transcript is untouched.

## 5. Doctor and the wait notice

- **Eligible again.** A session whose retry is in the future and whose block is of format or missing source (`block_len` set) is eligible again when its `block_parser` differs from the current parser or its transcript's length differs from `block_len`. One shared function in the summarizer states this; `ready()` adds only the replaced-record digest check on top.
- **Doctor.** The delayed count and the next retry cover the other sessions only; the line gains "<n> eligible again". Doctor stats at most 200 transcripts; blocks past that count as delayed. A same-length replacement is found by the daemon only.
- **Wait notice.** The "future retry" cause ([delivery](../../specs/delivery.md#summary-wait-notices)) uses the same function (the notice's row also reads `block_len` and `block_parser`), so a session that is eligible again names no retry cause.
- Fixed words only: no ids, paths or transcript text.

## 6. Settings

| Key | Default | Rules |
| --- | --- | --- |
| `summarizer.skip_after` | `24h` | Duration as in [settings](../../specs/settings.md) (a whole number and `h` or `d`, 1 hour to 365 days), file only, read live like the other `summarizer.*` keys |
| `retention.task_idle` | `7d` | Same syntax, file only; a `retention.*` key, so the [prune guard](../../specs/storage.md#lifetime-rules) (settings error, change since start) also stops the closing of section 8 |

There is no `off`; 365 days turns each rule off in practice. An invalid value falls back to its default and doctor reports it like other settings errors. Both go in the [settings](../../specs/settings.md) table.

## 7. Schema 10

One migration, after the usual backup ([storage](../../specs/storage.md#data-model)), supported versions 1 to 10, a fresh database created at 10: (a) `memory_ckpt_worktree` recreated as in section 2; (b) `summary_log.prompt_sha TEXT` (section 9); (c) `task.touched_ms INTEGER` (section 8), backfilled with `created_ms` for tasks that have a name, a group, a `delivery` row with `source = 'task'` naming the task, or a session whose `task_id` is the task. Owner ruling of 2026-12-18: a selection known only from deliveries older than their 7-day retention, and no longer a current selection, is not counted, so such a task can close automatically; closing is not deletion. No row, id, receipt or position changes. An older executable refuses the newer schema; returning to it means restoring the pre-upgrade backup ([U216](../../specs/decisions.md#u216)).

## 8. Idle tasks

- **User-touched** is the one new fact `task.touched_ms`, set to `:now` when a user renames or groups the task, or selects it by a control or by an automatic selection ([first-line controls](../../specs/hosts.md#first-line-controls)): the selection control, a single open task chosen on "continue", and the handoff recheck. A selection counts only when it is served: the touch is written in `src/inject.rs` after `task_block` has placed the block, past the point where `revert` can undo the selection. Not touches: ungroup, split, analyze, timeline, detail, and a continuation by goal and proven input. The field is never cleared.
- **Rule.** An open task (`closed_ms` null) with `touched_ms` null whose active held head has `occurred_ms + retention.task_idle <= :now` (no successor for that long) is closed as an explicit closure is ([tasks](../../specs/storage.md#tasks) End of protection): the head returns to ordinary retention with its own deadline, raised to `:now` when it has passed. Nothing is deleted or forgotten.
- **When.** In the daemon tick, after a prune that ran (so its settings, hold and clock rules apply), in pages of 200 task ids until none is left, each page its own short transaction. Existing open tasks fall under the rule from the first tick after the installation. A line in `hook.log` tells how many were closed. No notice is shown.
- User-touched tasks keep their protection until the user closes them. This amends the protection of [U122](../../specs/decisions.md#u122) and [U136](../../specs/decisions.md#u136) for tasks nobody touched.

## 9. Prompt management

- **One limit source.** The checkpoint field limits (goal, changed, why, verified, open, next: counts and characters) become one constant table in `sanitize`, used by `check_checkpoint` (MCP rejection), by `fit()` (summarizer fitting) and to build the sentence "Fill the fields within their limits" of the instruction. The instruction text stays byte for byte as shipped.
- **Digest.** Every row the summarizer writes for a call (a run's call, a corrective call, a fixed sample, the explicit `summarizer test` row written by `setup.rs` outside `LogRow`) carries `prompt_sha`: the first 16 hex characters of SHA-256 over the instruction after language substitution, a NUL byte and the compact JSON of the output schema. The language corrective call appends the `core.language.note` to its input; every form of that note and the fixed sample text are pinned in the golden files too, so the digest plus the files cover the whole prompt. Rows of no call (`skipped_stale`, rule skips) and rows from before the change hold NULL. It is stored, never shown, never logged.
- **Golden test.** The whole instruction (English and each language form the [language rule](../../specs/storage.md#memory-language) can produce, by example) and the output schema are pinned in files under `tests/`; a change needs an edit of those files in the same review. A second test proves the digest changes with one character of either.
- [Injection](../../specs/injection.md#checkpoint-contract) remains the contract for the limit values.

## 10. Synthetic tests

Synthetic transcripts and databases only, inert marker strings in every opaque value, `Lab` helpers of `tests/summarizer.rs`. The [plan](plan.md) matrix covers each section: W from record times, fallbacks, bounds and clock jumps; every reader of section 2 with a drain of late rows above the newest work; run order; stale skip in each session state with lineage, exclusion, forgotten events and a Stop during it; doctor and notice predicates; the migration from each older version; digests and the golden files; idle closing with each touch, the clock and settings guards and a restart.

## 11. Resolved questions

Rulings of 2026-12-18 on the questions of the spec worker:

1. A stale session is judged by its latest activity (section 4), not by the first unsummarized Stop.
2. A pause, stop, circuit or list error keeps waits until runs resume (section 4).
3. The age cutoff for rows whose work is older than retention is left to change 0021, which drops waits older than checkpoint retention ([U221](../../specs/decisions.md#u221)); until then such a row is written already past expiry (section 1).
4. Idle task closure shows no notice (section 8).
5. The private probes of [0019](../0019-parser-7-records/status.md) show a top-level `timestamp` string on Codex records and on the probed Claude records; synthetic fixtures are enough, no new structure check is planned, and the fallback chain of section 1 stays.
6. The settings have no `off`; 365 days is effectively off (section 6).
7. The doctor stat cap of 200 files and the one-hour lower bound of W are accepted.
8. Skips are counted as events in `summary_log`, which prunes after 30 days.
