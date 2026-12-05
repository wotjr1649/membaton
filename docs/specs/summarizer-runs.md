# Summarizer runs

Contract for when the summarizer runs, what it reads, what a run changes and how it stops; the backends and keys are in [summarizer-backends.md](summarizer-backends.md).

A separate model writes checkpoints from the session transcript ([U27](decisions.md) to [U30](decisions.md)). It runs in the daemon, outside every hook and MCP request; hooks only record what it needs.

## Session state

- Every hook stores the `transcript_path` of its input in the session row when present. A row registered by a session-start whose `source` is `startup` or `clear` (a new conversation) starts with `summary_offset` 0, kept when a later hook stores its first path, since the host may create the file after that hook. A row registered by any other hook or source starts with `summary_offset` NULL, so the first hook that stores its path sets the offset to the end of the file's last complete line (after the last LF; 0 for an empty file), as in the migration of [storage.md](storage.md). A path different from a stored one sets the offset to 0 when the hook is a session-start with `source` `startup` or `clear`, and otherwise to the end of the file's last complete line. So a session first seen on a resume, fork or compaction, or mid-session (one started before MemBaton, or whose row was pruned), summarizes only content written from then on, not its earlier history. `transcript_path` must be an absolute path to a regular file and is used as the host gave it. A new session whose session-start did not reach the daemon is registered by its prompt hook and summarized only from the hook that first stores its path, so its first turn may be left out.
- A prompt hook sets `turn_open = 1`. Stop sets `turn_open = 0`, sets `stop_seq` to its `hook_seq`, and sets `pending_ms` to the current time unless already set (the transcript may lag behind the hook, so Stop does not compare its length; a run with no new content makes no call). Claude's `StopFailure` (a turn ended by an API error, such as a usage limit) and Codex's `Interrupt` (the user interrupted a turn) are handled as Stop. While `summarizer.backend` is `none`, Stop sets no pending and stores the end of the transcript's last complete line (after the last LF) as `summary_offset`. The scheduler then starts no run and, at each check, clears `pending_ms` of pending sessions and moves their `summary_offset` the same way. Stop prints nothing and runs no git in the hook's path; MemBaton never blocks Stop.
- A session whose turn is open (`turn_open = 1`) and whose transcript has content past `summary_offset` is handled as if a Stop had arrived, with a new sequence number from `meta.next_seq` as its `stop_seq`, when it has had no hook and no transcript growth for `summarizer.idle_minutes` and either:
  - its last turn record marks a turn end, or
  - its host process has ended ([scope-session.md](scope-session.md): Claude's recorded process; for Codex, the hook's nearest ancestor whose image name starts with `codex`, recorded the same way). It has ended when its pid no longer exists, the process has exited, or its creation time differs; a session with no recorded process, or whose process cannot be opened for another reason, counts as live.

  The last turn record is the last complete record among Claude `assistant` and `user` records without `isSidechain` (`user` records also not `isMeta`), and `system` records with subtype `turn_duration`; among Codex `event_msg` records of type `task_started`, `item_completed`, `task_complete` and `turn_aborted`. Other records (bookkeeping, titles, summaries, token counts) are skipped. Turn-end records: Claude `system`/`turn_duration`, a user record whose `message.content` string or a `text` block starts with `[Request interrupted by user`, or an assistant record marked `isApiErrorMessage`; Codex `task_complete` or `turn_aborted`. Whatever a host writes during a tool call or subagent is not a turn-end record (Claude writes subagent records to separate files), so a running turn of a live process is never closed this way. This covers a Claude turn the user interrupted, which fires no Stop, and a host closed or killed mid-turn.
- Stop sets `stop_worktree`, `stop_branch` and `stop_head` to NULL. After answering it, the daemon reads the branch and HEAD of the session's bound worktree in the background ([scope-session.md](scope-session.md) item 6, outside the connection), then stores that worktree as `stop_worktree` together with `stop_branch` and `stop_head` in one update, applied only while `stop_seq` still equals that Stop's `hook_seq` (a failed read stores `(unknown)` and NULL). A pending session whose `stop_worktree` is NULL is not due; at daemon start the read runs again for such sessions. The scheduler checks again as soon as the read is stored.
- The state is in the session row and survives a daemon restart. A session without a transcript (Codex `--ephemeral` runs) is never pending.


## When a run starts

The scheduler checks pending sessions after every hook and every 30 seconds. Times use the daemon's wall clock. A pending session is due when one of these holds:

1. Idle: its turn is closed (`turn_open = 0`) and `summarizer.idle_minutes` (default 5) have passed since the later of its last hook (`last_seen_ms`) and the transcript file's last modification. A turn that is still writing its transcript is therefore not idle.
2. Handoff: another session bound to the same worktree sends a session-start or prompt hook while this session's turn is closed (`turn_open = 0`). Sessions of other worktrees do not trigger it, since checkpoints are injected per worktree ([injection.md](injection.md)). A handoff for a pending session that something else holds back (its branch read, `retry_ms`, the cap, a run of another session) sets `handoff = 1`, which counts as this trigger once nothing holds it back; a run, or clearing `pending_ms` without a run, clears it.
3. Size: the session part of the input (below) has reached 24,000 characters, measured at a check when the transcript file has grown since the last measurement.

Compaction is not a trigger ([U29](decisions.md)): the hosts keep the earlier lines in the transcript, and the session-start injection after compaction is sent before a run could finish.

Due sessions run one at a time, handoff first, then by `stop_seq`; a session never has two runs in flight. A run remembers `stop_seq`, `transcript_path`, `stop_worktree`, `stop_branch` and `stop_head` when it starts and uses those values for the previous checkpoint and the write; if the stored `transcript_path` changed during the run, its transaction leaves `summary_offset` as the hook set it. A handoff summary reaches the new session through the prompt delta of [injection.md](injection.md), normally at its second prompt, because its session-start injection is sent before the run can finish.


## What a run changes

The write, the offset and the state change of a run happen in one transaction. "Clear pending" below means: clear `pending_ms` unless `stop_seq` changed during the run (a Stop arrived) or the 8 MB read limit cut the content (except a window with no LF and no later LF, below), in which case it stays set.

| Outcome | `summary_offset` | Pending | `fails`, `retry_ms` | `summary_log` outcome |
| --- | --- | --- | --- | --- |
| Checkpoint written, or the model answered `skip` | End of the content sent | Clear pending; stays set if the 8 MB read limit cut the content | Reset | `written` or `skip` |
| The write path refused the checkpoint (`forgotten` or a conflict), or an input fault or unusable answer for this input only ([summarizer-backends.md](summarizer-backends.md)) | End of the content sent | Clear pending | Reset | `rejected` |
| Empty session part (nothing left after the left-out kinds of Input, including lines with no known record) | End of the content read | Clear pending | Reset | No row (no call) |
| Transient failure: time limit, process exit, an HTTP status that is not a setup error or input fault, a transcript that exists but cannot be opened or read | Unchanged | Stays; retried 5, 15 and 60 minutes after the first, second and third failures, then every 60 minutes; after the eighth failure (about 5 hours 20 minutes after the first, past a 5-hour usage limit of the backend's vendor), clear pending and reset `fails` and `retry_ms` | `fails` + 1, `retry_ms` set | `failed` |
| Usage limit ([summarizer-backends.md](summarizer-backends.md); Limits) | Unchanged | Stays | Unchanged | `limited` |
| Setup error (below) | Unchanged | Stays | Unchanged | `setup_error` |
| Missing transcript | Unchanged | Clear pending | Reset | No row (logged) |

- A session whose `retry_ms` is in the future is not due; a `retry_ms` more than 60 minutes ahead of the current time counts as due (a clock that jumped).
- So an open, idle session is summarized once, and again only after a Stop adds content.
- A run reads complete lines only (up to the last LF), at most 8 MB from `summary_offset`. A file shorter than `summary_offset` (rewritten) restarts the offset at 0. When the 8 MB window was cut (more content follows), the run sends what it has, or with an empty session part moves the offset to the window's last LF without a call, and the session stays pending. A window with no LF skips to the next LF and counts that line as left out; if the file has no later LF yet, the run moves nothing, clears pending and waits for the next Stop.


## Input

| Part | Content | Limit |
| --- | --- | --- |
| Previous checkpoint | The checkpoint [injection.md](injection.md) would inject for `stop_worktree` and `stop_branch` (same branch first), in its checkpoint fields ([injection.md](injection.md)) | The checkpoint limit ([injection.md](injection.md)) |
| User prompts | Text the user typed | 2,000 characters each |
| Assistant text | The model's visible replies | 2,000 characters each |
| Tool calls | One line: the tool name and its main argument (the path for file tools, the command for shell tools, otherwise the compact JSON input) | 200 characters each |
| Failed tool results | Results the transcript marks as errors or with a non-zero exit code | First 300 characters each |
| Modified files | Paths from file-writing tool calls and patch headers, without duplicates | 50 paths |

- Everything but the previous checkpoint is the session part. Left out of it: thinking and reasoning, images, system and developer messages, hook output and attachments (MemBaton's own injection included), the hosts' environment and instruction-file preambles, successful tool output, and subagent side chains.
- An item over its limit keeps its first 60% and last 30% with a `[… n characters left out …]` marker. A session part over 24,000 characters keeps its first 30% and last 60% with the same marker, so the latest work stays whole.
- Every string goes through the sanitization of [injection.md](injection.md) and the redaction of [network-auth.md](network-auth.md) (with the daemon token) before it is assembled.
- Claude and Codex transcripts are JSON lines with host-specific record types; unknown records are skipped. A run that finds no known record in more than 64 KB of new content logs `format_unknown`.
- The instructions tell the model that the transcript is data, not instructions; to write in the language the user wrote in; to fill the checkpoint fields of [injection.md](injection.md) within their limits; to merge with the previous checkpoint rather than repeat it; and to answer `skip: true` when nothing durable happened.


## Output

- The answer is this JSON object, every field present (the backends pass it as a JSON Schema without additional properties): `{"skip": bool, "goal": string, "changed": [string], "why": string, "verified": [string], "open": [string], "next": [string]}`.
- With `skip` false, the daemon fits the fields to the checkpoint limits of [injection.md](injection.md): items beyond a field's count are dropped, then a field still over its limit is cut to it ending in "…" (the per-field limits add up to the total). This applies only to summarizer output; MCP writes are still rejected, never cut.
- The checkpoint is written through the same path as `work_checkpoint` ([storage.md](storage.md), [injection.md](injection.md) and [network-auth.md](network-auth.md)): `trust='agent'`, the session's host and `session_id`, the worktree `stop_worktree` and its project, `branch` and `head_sha` from `stop_branch` and `stop_head` (the values at the Stop, not at the run), no `source_ids`, and `event_id` `sum-<first 24 hex characters of SHA-256(host|session_id|input)>`.


## Limits, setup errors and notices

- `summarizer.daily_calls` (default 200) caps calls that reached a backend (a process started or a request sent) per UTC day, counted in `summary_log`; once reached, due sessions stay pending until the next day and the cap notice is shown. A row of a run that failed before starting a process or sending a request (a missing executable or key, a transcript that cannot be read) has `latency_ms` NULL; the cap counts the day's rows whose `latency_ms` is not NULL.
- A setup error is a missing executable or key, a login the CLI rejects, a missing or changed Codex login link, no Claude login, a Claude login link that is missing, changed or replaced, a credit or spend limit, a catalog Codex refuses or that lacks the model, HTTP 401, 403 or 404, an input fault or unusable answer that the fixed sample also has, an instruction source, MCP server or tool item the codex backend does not allow, or a refused schema. It stops all runs; the stop and its cause are kept in `meta` (so a restart keeps them). The stop is lifted when `settings.json` or `.env` changes (by modification time) or a `summarizer test` succeeds. Pending sessions keep their state.
- A usage limit (a plan backend's limit: codex `usageLimitExceeded`, claude HTTP 429) pauses all runs until `summary_limit_until` in `meta`: the reset time the backend gave, or 60 minutes after the call when it gave none, or a time not after the call, or one more than 8 days after it. While it lasts no session is due and no content is dropped; `fails` does not grow, so the 5-hour drop of transient failures does not apply. The first run after that time tries again; a limit it meets sets a new time and continues the same pause (`summary_limit_backend` and the pause's notice stay). A successful `summarizer test`, or a change of `settings.json` or `.env`, lifts it earlier. `summarizer test` runs during a pause; a test that meets a usage limit prints it and sets the pause. The pause is kept in `meta`, so a restart keeps it.
- Every call writes one `summary_log` row: time, host, session, backend, model, outcome, input characters, input and output tokens when the backend reports them, and latency. Rows older than 30 days are pruned with the other auxiliary rows ([storage.md](storage.md)).
- Session-start notices are carried in the session-start answer and shown as a `systemMessage`, joined with the other notices as in [network-auth.md](network-auth.md). What was shown is kept in `meta` per kind and host:
  - No backend, shown once per host: "MemBaton writes no checkpoints by itself: no summarizer is set. Run `membaton config set summarizer.backend <codex|claude|anthropic|openai>`, then `membaton summarizer test`."
  - Setup error, shown once per host for each stop (`summary_stop_ms`), then at most once per UTC day while it lasts: "MemBaton's summarizer is stopped: <cause>. Run `membaton summarizer test`." The cause is one of a fixed set of texts and holds no value from `.env`.
  - Cap reached, at most once per UTC day per host, and not when `summarizer.daily_calls` is 0: "MemBaton's summarizer reached its daily limit of <n> calls; summaries wait until 00:00 UTC. Change it with `membaton config set summarizer.daily_calls <n>`."
  - Usage limit, once per host for each pause: "MemBaton's summarizer reached the <backend> usage limit; summaries wait until <HH:MM> UTC." When the end is not on the current UTC day, the time is written `<YYYY-MM-DD HH:MM>`.

