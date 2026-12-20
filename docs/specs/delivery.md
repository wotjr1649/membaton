# Delivery

The contract for knowing that an injection reached its host session, and for what MemBaton does when it did not: the ledger of served data blocks, the check against the host's own record, sending again, and the notice ([U48](decisions.md#u48)). What the host writes is in [hosts.md](hosts.md); the injection itself is in [injection.md](injection.md).

## What counts as delivered

- An injection is delivered when one record of the session's transcript file, read as JSON lines, holds both its opening tag `<membaton-data nonce=N>` and its closing tag `</membaton-data nonce=N>` ([injection.md](injection.md)) in one string, and the record is a host record of hook output ([hosts.md](hosts.md)). Any other line, such as a tool result or the model's own text, never counts, and the model's answer is never read. Whether the model uses delivered context is not guaranteed here.
- A changed record shape shows as lost deliveries and their notice, never as silent success ([hosts.md](hosts.md)).

## The ledger

- Each data block the daemon serves gets one row in the `delivery` table ([storage.md](storage.md)); the row holds no memory text: a block sent again is rendered from live memory, so forget and purge ([storage.md](storage.md)) apply to it unchanged. A session-start or prompt answer without a block gets no row, the resume exception included: a session-start whose `source` is `resume` is answered with no block and no row when the newest `start` row of that session is `delivered` for the same transcript ([injection.md](injection.md), A resumed session).
- Every insertion, including a late start or resend, allocates `delivery.rowid` explicitly from `meta.next_seq` in the serving transaction. This receipt number orders handoffs for the [summarizer](summarizer-runs.md#previous-checkpoint). It survives schema migration and is never reused after prune. Memory sequences may therefore have gaps.
- `memory_id` (nullable, no foreign key): the id of a checkpoint that the block carried whole, set after the fitting and only when the final text holds every stored field of it uncut. That is block 2 of a session-start injection (a normal start, a late start and a start sent again) when no cap of the reduction's step 5 ([injection.md](injection.md)) shortened `why`, `verified` or `changed` (`goal`, `open` and `next` are never cut); and the newest checkpoint of a delta, which is rendered whole ([injection.md](injection.md), Every prompt), also in a delta sent again. Every other row has NULL: no checkpoint, one-line checkpoints only, a checkpoint past `max_items`, a start that cut a field, a row written before schema 4. So a start that showed part of a handoff never makes it "received" by the summarizer ([summarizer-runs.md](summarizer-runs.md), Previous checkpoint). The column holds an id, never text; a purged checkpoint's id names no row and is skipped.
- A block that supplies the requested state of a selected task ([task selection](hosts.md#first-line-controls)) has `source` `task` and its `task_id`. It is sent again only while that task is still the session's eligible selection. A preview, a history read or an analysis never gives a whole delivery.
- `kind`: `start` (a session-start injection; `source` is the start hook's `source`, NULL when it was served by a prompt hook) or `prompt` (a delta, `from_seq` the cursor when served and `upto_seq` the served seq). `attempt` is 1, or 2 for a block sent again.
- A row is inserted `pending`, in the transaction that serves the answer, with the serving hook's `transcript_path` (only an absolute path, in the path form of [summarizer-runs.md](summarizer-runs.md), Session state; else none) and that file's length then (0 when the file is absent), read before the connection is taken.
- `due_ms`, the time from which a row may be checked: a row served by a prompt hook (a delta, a block sent again, a late start) is due when served, since the host writes its record at the start of that turn; a row served by a session-start hook is due when the same session's next prompt hook arrives, and stays NULL until then.
- `start_served` (session row, [storage.md](storage.md)) is 1 once a session-start answer, with or without a block, or a late start has been served, and 0 for a session registered by its prompt hook.
- `state`:

| State | Meaning |
| --- | --- |
| `pending` | Served, not yet checked |
| `delivered` | Found in the host's record |
| `missed` | Not found at the first attempt: it is sent again at the session's next prompt, unless it becomes `abandoned` |
| `resent` | A `missed` row whose block was sent again (the new row has `attempt` 2) |
| `lost` | Not found after being sent again |
| `unverifiable` | Cannot be checked: no path was recorded, or its file is missing or unreadable at the check |
| `unchecked` | A `start` row never due 24 hours after it was served (the session never had a prompt) |
| `withdrawn` | A `missed` row with nothing of it still live when sent again (forgotten, purged or expired) |
| `abandoned` | A `missed` row (start or prompt) whose session has had no hook for 24 hours or has no session row; it is never sent again |

- `shown` is 0 or 1: whether the notice for a `lost` row was written to the user (below).
- Rows older than 7 days are deleted with the auxiliary rows ([storage.md](storage.md)).

## The check

- It runs in the background, never in a hook's path and never holding the database connection while reading a file.
- When: 2 seconds after each Stop the daemon handles (Stop, Claude's `StopFailure`, Codex's `Interrupt`) and after each stand-in Stop ([summarizer-runs.md](summarizer-runs.md)), on that session's due `pending` rows served before that Stop; and at each 30-second scheduler check, on rows due at least 60 seconds earlier; a long summarizer pass also runs that check between its runs once 30 seconds have passed since the last one. The 2 seconds are a reading that both hosts have written the turn's input records by then; a late write shows as `missed` and a duplicate, not as a loss.
- What: it reads the row's file from `from_offset` (from 0 when the file is shorter) to its end, at most 64 MiB, and applies the rule above. Found: `delivered`. No path, or a file that is missing or unreadable: `unverifiable` (doctor counts a missing file apart). Otherwise `missed` for attempt 1 and `lost` for attempt 2.
- The scheduler also turns a `start` row not due 24 hours after it was served into `unchecked`, and, in one statement, a `missed` row of a session whose `last_seen_ms` is at most 24 hours before now, or that has no session row, into `abandoned`, so a hook or a resend in between wins. A later resume of that session gets a block, since its newest `start` row is not `delivered` ([injection.md](injection.md), A resumed session).

## The prompt answer

All parts go into one answer within the host limit of [injection.md](injection.md), counted on the whole printed output including the notice; the parts, joined by a line feed, are, in this order:

1. A late start injection, when `start_served = 0` (the session was registered by its prompt hook, or its session-start never reached the daemon): the session-start injection of [injection.md](injection.md), recorded as a `start` row with `source` NULL, moving the cursor as a session start does. The prompt answer runs no git.
2. Each `missed` row, oldest first, rendered again from live memory under a new nonce: a `start` row as the session-start injection now; a `prompt` row as the delta items with `from_seq < seq <= upto_seq` that are still live, whatever their number. It is recorded as a `pending` row with attempt 2 and the old row becomes `resent`, or `withdrawn` when nothing of it is still live. The cursor and `served_seq` do not move.
3. The delta of [injection.md](injection.md), with no seq (so no ack) when it does not fit. At a valid continue or selection the answer first carries the selected task's latest eligible checkpoint, even one older than the cursor, never again as a delta item; later deltas expand only the newest eligible update of the selected task. Cursors never pass unsent applicable work, and a retry or selection change never sends an unrelated, deleted or ineligible result. With no other part in the answer it shrinks to the most items that fit, at least one, so a delta too large for the host limit does not stall the session.

- A start part is also within `inject.session_start.max_tokens`, and is rendered with the budget left after the earlier parts and the notice ([injection.md](injection.md) reduction order). A part that does not fit stays where it is (a `start_served = 0` session, a `missed` row, the delta) and waits for a later prompt, when the notice is gone.
- Count the daemon’s notices, including [summary waits](#summary-wait-notices), in the host budget before fitting memory. Hook-local start failure, install, setup and update notices remain separate.

## The notice

- An answer for a session with `lost` rows not yet `shown` carries "MemBaton's memory did not reach this session after it was sent again (checked in the host's record). Run `membaton doctor`." as `systemMessage`: at a prompt in the JSON form `{"systemMessage": …, "hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": …}}` (`additionalContext` only with text); at a session start joined with the other notices under [summary wait notices](#summary-wait-notices).
- The answer lists those rows. The hook sends them as `shown` in its ack after writing its output ([hosts.md](hosts.md); prompt and session-start alike), and only that ack sets `shown`, so a hook killed before writing shows the notice again next time.
- The cursor and ack rules of [injection.md](injection.md) stay: a delta's cursor moves by its ack, so a delta sent again may show twice, and nothing is lost.

## Session-start notices

[U99](decisions.md#u99) and [U100](decisions.md#u100). A session-start `systemMessage` tells the user, never the model or memory, what is about to leave memory and what changed in the standing decisions. It shows at most three titles per kind, each cut to 40 characters, then the exact omitted count, shrinks to counts when space is short, and reserves its room before memory is fitted. Doctor uses the same selections ([doctor](distribution.md#doctor)).

| Kind | Scope | Content |
| --- | --- | --- |
| `expiry` | host and project | Active ordinary decisions that expire within `inject.stale.promote_before_expiry` or expired within `retention.grace` |
| `handoff` | host and worktree | Per worktree the newest live checkpoint in [work order](storage.md#work-order), its expiry the work-based one (only when none is live, the newest active one that expired within grace), if it expires within `inject.stale.handoff_before_expiry` or has expired |
| `standing` | host and project | The project's `standing_event` rows above the host's mark, counted by kind, with titles, plus counts folded earlier (`held`) |

- `notice_seen` holds, per host, scope and kind, the mark of what the user was shown: for `expiry` and `handoff` the identity of the [notice day](cli.md#local-time) of the answer, so each shows at most once per notice day; for `standing` the last event number. A host's first session in a project sets the standing mark without showing history.
- Receipt. In the transaction that builds the answer the daemon writes one `notice_issued` row per shown part (host, session, kind, scope and the exact mark counted) with its id from `meta.next_seq`, and adds `notice1:<id>` to `lost` (a namespace no ledger nonce or `wait1:` receipt has). The hook acknowledges it in `shown` only after its output was written, like [wait receipts](#summary-wait-notices). The daemon applies a receipt only if its row exists for the acknowledging host and session: it raises that host's mark to the row's mark (never lowers it), clears `held` when the mark reaches `held_upto`, and deletes the row. Malformed, unknown, foreign or duplicate receipts change nothing; a pruned or missing one shows the notice again, so duplicates are possible and losses are not. Neither memory nor model context receives a notice.
- Prune, in one transaction and this order: (1) fold the `standing_event` rows older than 30 days: each `notice_seen` row of their project whose mark is below them adds their count to `held` and their greatest seq to `held_upto` (the notice then says "and <n> earlier changes" without titles); (2) delete them; (3) delete `notice_issued` rows older than 7 days; (4) delete a `notice_seen` row of a scope with no memory row only when fully acknowledged: an `expiry` or `handoff` row always, a `standing` row only when `held` is 0 and no event of its project lies above its mark. The standing notice is built even for a project with no memory row, so pending counts (ids and counts only) show at its next start, also after a lost output, a prune or a restart.
- Events never cascade: a deleted row appears as `#<id> (deleted)`, and no title, quote or digest survives a purge in the notice path.

## Summary wait notices

- At session start or prompt, tell the user about a [summary wait](summarizer-runs.md#what-a-run-changes) in `systemMessage` only. Keep it out of memory, model context and delivery rows. Explain when work can resume or what needs attention without transcript text, provider payloads or credentials. This requires no model call.
- Consider the affected host and session with pending, held or retrying work. An empty or absent backend list is the owner's own pause ([U227](decisions.md#u227)): no wait notice is printed and no episode ends because of it. Choose the first applicable cause in order of bad file or backend list (a leftover `summarizer.daily_calls` stop included: reason `setting`, [limits](summarizer-runs.md#limits-setup-errors-and-notices)), policy hold, future retry, then all listed backends stopped or usage-paused. The reasons are `setting`, `hold_policy`, `transient`, `circuit`, `source_gone`, `cap_invalid` and `backend:…`. A [policy hold](summarizer-runs.md#what-a-run-changes) refers to the affected turns. Explain that restoring the event or removing those turns ends the hold. Include each applicable backend cause in the last case. At start suppress host notices already covered by this episode, including an acknowledged one.
- Keep an episode per session with `wait_id` from `meta.next_seq` and its reason. End it on recovery, progress or reason change. When retention removes the last work behind a wait, end its episode in the drop transaction. A surviving open turn that closes later can then start a new episode. An episode whose work is gone, and an episode of a reason that no longer exists (`daily`, `hourly` or `pause`, from before 0023), ends at the next sweep or hook, also under an empty list. Under an empty or absent list `issue` and `sweep` print nothing and keep `wait_id`, `wait_reason` and `wait_ack_id`, so a restored list continues the same episode and its acknowledgement. Recheck on hooks and scheduler passes. Acknowledgement suppresses repeats across restarts. There is no daily reminder of a long episode.
- Reserve notice space before fitting data. At start join other summarizer notices, the lost notice and then the wait. At prompt allow room for the lost notice too. Issue `wait1:<id>` in `lost` only for a wait that fits. A notice is owed while the episode differs from the acknowledged id.
- The [hook](hosts.md) returns receipts in `shown` only after successful output, including notice-only and resume-skip answers. Separate `wait1:` receipts before processing ledger nonces. Record `wait_ack_id` only for the matching host, session and current episode. Ignore malformed, duplicate or stale receipts; a receipt of the form before 0023, `wait1:<id>:<day>`, is malformed and is consumed without effect, so at most one notice repeats after the upgrade. Until acknowledged, retry at the next eligible hook. A lost ack can repeat a warning and never changes memory delivery.

## Doctor

- For the last 7 days: `delivery: S served, D delivered, R missed, L lost, U unverifiable (M with a missing file), P unchecked, A abandoned`, with a warning line when L > 0 (naming the newest lost row's host and time), when M > 0, when a `missed` row is older than 24 hours ("a missed injection of an active session is older than 24 hours: it waits to be sent again"), and when rows due over 10 minutes ago are still `pending`; an `abandoned` row raises none; otherwise ok. The line ends with "A retry after partial output may repeat memory." ([U119](decisions.md#u119)).
