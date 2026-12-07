# 0004 Delivery guarantee: Spec

- Status: revision 2 (cycle 1 pass 1 corrections), for audit cycle 1 pass 2.
- Relies on: [injection.md](../../specs/injection.md) (nonce, blocks, cursor and ack, host limits), [hosts.md](../../specs/hosts.md) (hook process, 1.5 s), [scope-session.md](../../specs/scope-session.md) (registration, host process), [summarizer-runs.md](../../specs/summarizer-runs.md) (Stop handling, stand-in Stop, ended host process), [storage.md](../../specs/storage.md) (schema, migrations, prune and its holds), [U48](../../specs/decisions.md).

## 1. The host record

An injection is delivered when one record of the session's transcript file, read as JSON lines, holds both its opening tag `<membaton-data nonce=N>` and its closing tag `</membaton-data nonce=N>` (injection.md) in one string. Only these records count; any other line, such as a tool result or the model's own text, never does.

- Claude: `type` `attachment`, `attachment.type` `hook_additional_context`, `attachment.hookEvent` `SessionStart` or `UserPromptSubmit`; the string is one of `attachment.content`.
- Codex: `type` `response_item`, `payload.type` `message`, `payload.role` `developer`; the string is the `text` of a `payload.content` item whose entry at the same index of `payload.internal_chat_message_metadata_passthrough.content_item_metadata` has `provenance.hook` true.
- These shapes are readings of this PC's records (private evidence); neither host calls them a stable interface. The gate (section 6) reruns after host updates; a changed shape shows as lost deliveries and their notice, never as silent success.

## 2. The ledger

- Schema 3 adds the table `delivery` and the column `session.start_served` (0 or 1). The migration follows storage.md (one `VACUUM INTO` backup) and sets `start_served = 1` on every existing session, so none gets a second start injection.
- `delivery` columns: `host`, `session_id`, `nonce` (the key with both), `kind` (`start` or `prompt`), `source` (the start hook's `source`; NULL for `prompt`), `attempt` (1 or 2), `served_ms`, `due_ms` (NULL until checkable), `transcript_path` and `from_offset` (the serving hook's `transcript_path` and that file's length when served, 0 when absent), `from_seq` and `upto_seq` (for `prompt`: the cursor when served and `served_seq`), `state` (`pending`, `delivered`, `missed`, `resent`, `lost`, `unverifiable`, `unchecked`, `withdrawn`) and `shown` (0 or 1). It holds no memory text: a resend renders it again from live memory, so forget and purge (storage.md) apply to it unchanged; storage.md's "the injection record is left only in metrics and session" gains "and the delivery ledger (nonces and seq bounds, no text)".
- Inserted: one `pending` row whenever a session-start or prompt answer holds a data block, inside the transaction that serves it. A session-start answer, with or without a block, also sets `start_served = 1`.
- `due_ms`: a `prompt` row is due when served (its record is written at its turn's start); a `start` row when the same session's next prompt hook arrives.
- Deletion: rows older than 7 days, with storage.md's auxiliary rows and under the same holds (no deletion while a forward jump is pending or before `prune_hold_until_ms`).

## 3. Check, send again, tell

- Check: in the background, never in a hook's path and never holding the database connection while reading a file. It runs 2 s after each Stop the daemon handles (Stop, Claude's `StopFailure`, Codex's `Interrupt`), after each stand-in Stop of summarizer-runs.md, and at each 30-second scheduler check for rows due at least 60 s earlier. It reads the row's file from `from_offset` (from 0 when the file is shorter) to its end, at most 64 MiB. Found by section 1's rule: `delivered`. No path: `unverifiable`. A path whose file is missing or unreadable: `unverifiable` too, counted apart by doctor. Else `missed` for attempt 1, `lost` for attempt 2. A `start` row not due 24 h after it was served (the session never had a prompt) becomes `unchecked`.
- Answer order at a prompt, all within injection.md's host limit counted on the whole printed output (for Claude its characters including the JSON form and escapes, for Codex its estimated tokens): (1) a late start injection, when `start_served = 0` (the session was registered by its prompt hook, or its session-start never reached the daemon): injection.md's session-start injection, recorded as a `start` row with `source` NULL, moving the cursor as a session start does; (2) each `missed` row, oldest first, rendered again from live memory under a new nonce (`start`: the session-start injection now; `prompt`: the delta items with `from_seq < seq ≤ upto_seq` still live), recorded as a `pending` row with attempt 2 and the old row becoming `resent`, or `withdrawn` when nothing of it is still live; a row that does not fit stays `missed` for the next prompt; (3) the delta, only if it fits, else it waits (no seq, so no ack: injection.md's repeat rule). Each part fits alone, since each was within the limit when first served.
- Tell: an answer for a session with `lost` rows not yet `shown` carries the notice "MemBaton's memory did not reach this session after it was sent again (checked in the host's record). Run `membaton doctor`." as `systemMessage`: at a prompt in the JSON form `{"systemMessage": …, "hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": …}}` (`additionalContext` only with text), at a session start with the 0003 notices joined by a space. The answer lists those rows; the hook sends them in its ack after writing its output (prompt and session-start alike), and only that ack sets `shown`, so a hook killed before writing shows the notice again next time.
- Doctor, for the last 7 days: `delivery: S served, D delivered, L lost, U unverifiable (M with a missing file), P unchecked`, plus a warning line when L > 0 (naming the newest lost row's host and time), when M > 0, or when rows due over 10 minutes ago are still `pending`; otherwise ok.

## 4. Unchanged

- The cursor and ack rules of injection.md stay: a delta's cursor moves by its ack, so a resent delta may show twice, and nothing is lost.
- A hook that fails still exits 0 and never blocks the host (hosts.md).

## 5. Codex's shared app-server

- Replaces scope-session.md's Codex host process (the hook's nearest ancestor whose image name starts with `codex`) for TUI sessions: when that ancestor's full image path contains `\packages\app-server-daemon\` (compared without case), it is the shared daemon that runs every TUI session's hooks, and the session records no host process.
- Replaces summarizer-runs.md's "host process has ended" for sessions with no recorded host process: an open turn with content past the offset and no hook and no transcript growth for 12 times `summarizer.idle_minutes` is handled as a stand-in Stop, like an ended host process.
- Reading, not checked by the gate: TUI hooks run with that daemon's start-time environment, and MemBaton reads no host variable whose difference matters there, because the MCP client runs in the same process.

## 6. Repetition gate

- `spikes/host-check/delivery-gate.py`, run by the agent in a herdr pane where Claude Code is logged in, with `MEMBATON_TEST_HOME`, a free `daemon.port`, Codex's test `CODEX_HOME` and a test project holding one checkpoint. Before it starts, it stops that test home's daemon and any Codex app-server daemon whose image lies under the test `CODEX_HOME`, then starts both under its own environment.
- Per host, 30 sessions each of startup, resume, clear and compact, in the TUI driven through herdr's pane commands: startup by starting the host; resume by `claude --resume <id>` and `codex resume <id>`; clear and compact by `/clear` and `/compact`. Before each session's prompt the gate writes one decision as another session (registered through the daemon's hook endpoint with the test token, written through MCP), so each prompt carries a delta.
- A session passes when exactly one `start` row has the intended `source` (for Claude its record's `hookEvent` is `SessionStart`), it has at least one `prompt` row, every row is `delivered`, and the gate's own reading of the host record (section 1 implemented again in Python) finds each nonce. A session with no row in the test database, or any other state, or a disagreement, fails the gate. The model's answer is never read.
- Forced loss, per host: 5 sessions where the hook drops its first data-block output, and 2 where it drops both the first and the resend, through a debug-build-only file `test-drop` in the test home (the count of outputs to drop; release builds ignore it). They pass when the rows go `missed`, `resent`, `delivered`, or `missed`, `resent`, `lost` with the notice shown (Claude: an `attachment` of type `hook_system_message`; Codex: the notice text on the pane's screen) and `shown = 1`.
- Results go to `artifacts/0004/` (private); status.md gets a summary.
