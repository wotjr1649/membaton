# 0004 Delivery guarantee: Spec

- Status: revision 1, for audit cycle 1.
- Relies on: [injection.md](../../specs/injection.md) (nonce, blocks, cursor and ack, host limits), [hosts.md](../../specs/hosts.md) (hook process, 1.5 s), [scope-session.md](../../specs/scope-session.md) (registration, host process), [summarizer-runs.md](../../specs/summarizer-runs.md) (Stop handling, ended host process), [storage.md](../../specs/storage.md) (schema, migrations), [U48](../../specs/decisions.md).

## 1. The host record

An injection is delivered when its nonce (the `<membaton-data nonce=…>` of injection.md) appears in one of these records of the session's transcript file, read as JSON lines; any other line, such as a tool result or the model's own text, never counts.

- Claude: a line whose `type` is `attachment`, whose `attachment.type` is `hook_additional_context`, whose `attachment.hookEvent` is `SessionStart` or `UserPromptSubmit`, and one of whose `attachment.content` strings holds the nonce.
- Codex: a line whose `type` is `response_item`, whose `payload` is a `message` with `role` `developer`, and one of whose `payload.content` items holds the nonce in `text` while the item at the same index of `payload.internal_chat_message_metadata_passthrough.content_item_metadata` has `provenance.hook` true.
- These shapes are readings of this PC's records (private evidence); neither host calls them a stable interface. The gate (section 6) reruns after host updates; a changed shape shows as lost deliveries, never as silent success.

## 2. The ledger

- Schema 3 adds a table `delivery`: `host`, `session_id`, `nonce` (key with both), `kind` (`start` or `prompt`), `attempt` (1 or 2), `served_ms`, `transcript_path` and `from_offset` (the file's length when served; 0 when absent), `state` (`pending`, `delivered`, `missed`, `resent`, `lost`, `unverifiable`), `shown` (0 or 1) and `text` (the injection as printed, kept only while the state is `pending` or `missed`). The migration follows storage.md (one `VACUUM INTO` backup).
- The daemon inserts one `pending` row whenever a session-start or prompt answer it returns holds a data block; the transcript path is the serving hook's `transcript_path`.
- A session-start answer with no data block still inserts a `start` row, `delivered` with no text, so section 3's rule sees that the session started.
- Rows older than 7 days are deleted at each check.

## 3. Check, send again, tell

- Check: 2 s after each Stop the daemon handles (Stop, Claude's `StopFailure`, Codex's `Interrupt`, as summarizer-runs.md lists them), in the background and never in a hook's path, it checks that session's `pending` rows served before that Stop: it reads the row's transcript from `from_offset` (from 0 when the file is shorter) to its end, at most 64 MiB. Found by section 1's rule: `delivered`. No path, or the file missing or unreadable: `unverifiable`. Else `missed` for attempt 1, `lost` for attempt 2. `delivered`, `lost` and `unverifiable` clear `text`.
- Send again: the prompt hook's answer starts with each `missed` row's text under a new nonce (both tags replaced), recorded as a new `pending` row with attempt 2, the old row becoming `resent`; then the delta, only while the whole answer stays within injection.md's host limit, else the delta waits (no seq, so no ack: injection.md's repeat rule).
- A session with no `start` row (registered by its prompt hook, or its session start never reached the daemon) gets the session-start injection of injection.md at its next prompt, recorded as a `start` row, before any delta and within the same limit.
- Tell: a prompt answer for a session with a `lost` row not yet `shown` carries the notice "MemBaton's memory did not reach this session after it was sent again (checked in the host's record). Run `membaton doctor`." as `systemMessage`, in the JSON form `{"systemMessage": …, "hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": …}}` (`additionalContext` only when there is text), and marks those rows `shown`. A session-start answer does the same with its own form (the 0003 notices, joined by a space).
- Doctor: one line for the last 7 days, `delivery: N served, D delivered, L lost, U unverifiable`: a warning when L > 0, naming the newest lost row's host and time; ok otherwise.

## 4. Unchanged

- The cursor and ack rules of injection.md stay: a delta's cursor moves by its ack, so a resent delta may show twice, and nothing is lost.
- A hook that fails still exits 0 and never blocks the host (hosts.md).

## 5. Codex's shared app-server

Replaces scope-session.md's Codex host process (the hook's nearest ancestor whose image name starts with `codex`) and so summarizer-runs.md's "host process has ended" for Codex: when that ancestor's full image path contains `\packages\app-server-daemon\` (compared without case), it is the shared daemon that runs every TUI session's hooks, and the session records no host process; it then counts as live, and its open turn ends by summarizer-runs.md's transcript rule. Hooks run there with that daemon's start-time environment; MemBaton reads no host variable that this changes, because the MCP client runs in the same process (a reading, checked by the gate's TUI runs).

## 6. Repetition gate

- `spikes/host-check/delivery-gate.py`, run by the agent in a herdr pane where Claude Code is logged in, with `MEMBATON_TEST_HOME`, a free `daemon.port`, Codex's test `CODEX_HOME` and a test project holding one checkpoint, so every start injection has a data block.
- Per host, 30 sessions each of startup, resume, clear and compact, in the TUI driven through herdr (`herdr pane` and `herdr agent` commands), with one short prompt after each start so a Stop follows.
- A session passes when, after its Stop, every `delivery` row of it is `delivered` and the gate's own reading of the host record (the same rule, implemented again in Python) finds each nonce; any `missed`, `lost` or `unverifiable` row, or a disagreement, fails the gate. The model's answer is never read.
- Results go to `artifacts/0004/` (private); status.md gets a summary.
