# 0014 Fixes: Spec

- Status: draft, audit pending. Section 10 lists the defaults the user confirms at P0; the decisions it builds on are U85, U87, U88 and U89.
- Relies on: [scope-session.md](../../specs/scope-session.md), [storage.md](../../specs/storage.md), [network-auth.md](../../specs/network-auth.md) (redaction), [mcp-tools.md](../../specs/mcp-tools.md), [summarizer-runs.md](../../specs/summarizer-runs.md), [delivery.md](../../specs/delivery.md), [hosts.md](../../specs/hosts.md), [settings.md](../../specs/settings.md), [distribution.md](../../specs/distribution.md) (Doctor), [decisions.md](../../specs/decisions.md) (U15, U24, U66, U85 to U89).
- Reproductions and the compaction spike are private evidence (`artifacts/0014-pre/`); host, tool and crate versions stay there.

## 1. What 0014 builds

Scope: [intent.md](intent.md); procedure: [plan.md](plan.md). Six fixes. No schema change (one `meta` key, section 3), one new `delivery` state, one debug-only environment variable, no new setting, no new crate; `windows-sys` gains the `Win32_Globalization` feature (section 7). Hook and relay messages are unchanged, so `api` stays. Released only when the user says so.

Each section ends with its acceptance: tests that reproduce the defect first (they fail before the fix), under `MEMBATON_TEST_HOME` with a free `daemon.port` where a daemon runs. Section 8 lists which item needs the load tests, the breakaway tests or host-check c8 (AGENTS.md).

## 2. Scope after a git that does not answer

- **Defect.** `Scoper::identify` (`src/scope.rs`) reads every `Git::locate` failure as "not a repository" and falls back to the marker lookup. A `git rev-parse` past its 2-second limit in a repository below a `.membaton` marker yields the marker's scope, cached under the path string and the worktree path until the daemon restarts; a session registered then keeps that `project_id` for its life ([scope-session.md](../../specs/scope-session.md), Session binding), so its writes and injections cross projects.
- **Fix.** `Git::locate` has three outcomes:
  - repository: git exited 0 with both lines;
  - not a repository: git exited non-zero (not a repository, `safe.directory`), or the git path names no file (spawn `NotFound`; the "no git" reading of `src/git.rs`, where only marker scopes exist);
  - no answer: git started but ran past its limit, or failed to start for another reason.
- On no answer `identify` returns none, caches nothing and does not look for a marker. Callers keep their no-scope paths: a registering hook registers nothing and logs `scope unknown: git did not answer` (the next hook registers the session, which then gets the late start injection of [delivery.md](../../specs/delivery.md)); a worktree move of a registered session is ignored and logged as today; `state` and `branch` give `(unknown)`; a memory command gets its no-project error.
- Not changed: a found scope stays cached (the stale-boundary finding is out of scope, [intent.md](intent.md)).
- **Acceptance** (`tests/scope.rs`): a repository below a marker, `Git` with a zero time limit: `identify` returns none; with the normal limit the same `Scoper` then returns the Git scope (the private repro gave the marker's); a git path that does not exist still finds the marker scope; the existing marker, refusal and cache tests pass. Registration: a session-start under the zero limit registers nothing; its next prompt with a working git registers the session under the Git project.

## 3. `event_id`: redaction and digests

- **Defect.** `bad_event_id` (`src/policy.rs`) checks the form only; the id is stored in `memory.event_id`, and forget and purge copy it into an `event` tombstone that lives `retention.grace` after the purge ([storage.md](../../specs/storage.md), Lifetime rules items 5 and 6). Redaction ([network-auth.md](../../specs/network-auth.md)) never sees it, and the 64-hex daemon token is a valid id.
- **Fix.**
  1. The check shared by both write paths also rejects an id that the topic key's redaction (entropy off, with the daemon token) would change: `Rejected("event_id looks like a secret; use a non-secret id")`, the value never echoed. The summarizer's `sum-` ids always pass.
  2. An `event` tombstone's `key` is `sha256:` and the 64 lowercase hex digits of SHA-256 of the id (71 characters, so never a valid id); the retransmission check looks up the digest. Topic tombstones are unchanged (topic keys are redacted already).
  3. A one-time fix-up when the daemon opens the database, after migrations, in one immediate transaction, recorded as `meta.event_key_digest` = `1`: each `event` tombstone without the `sha256:` prefix gets its digest key (on a clash the larger `until_ms` is kept); each `memory.event_id` the new check rejects becomes NULL (a retransmission of that id is rejected anyway, so no replay protection is lost); then `PRAGMA wal_checkpoint(TRUNCATE)`. `secure_delete` is on ([storage.md](../../specs/storage.md)), so replaced values do not stay in free pages. It writes no backup, since a backup would keep what it removes; the schema number does not change.
- An older daemon after a downgrade no longer matches digest tombstones (a forgotten id could be written again until the grace ends): accepted.
- **Acceptance** (test daemon, MCP and CLI): `work_checkpoint` and `decision_upsert` with the test home's daemon token as `event_id` are rejected with that message and store nothing; a plain id written, forgotten and purged leaves its bytes neither in the `.db` nor the `-wal`, and its retransmission answers `forgotten` while the tombstone lives; a database seeded through SQL with a raw `event` tombstone and a token-shaped `event_id` (pre-0014 data) has, after one daemon start, the digest key with the same `until_ms`, NULL in the row, neither value in `.db` or `-wal`, the `meta` key set, and a second start changes nothing.

## 4. Transcript path on a Codex resume

- **Defect.** `summarizer::on_hook` compares the hook's `transcript_path` with the stored one byte for byte. Codex names the same rollout `\\?\C:\...` on resume ([hosts.md](../../specs/hosts.md), Resume), so the resume start reads as a changed path outside a new conversation, `summary_offset` moves to the end of the file and the pending turn is never summarized.
- **Fix.** One function gives the path form of the ledger ([delivery.md](../../specs/delivery.md): a leading `\\?\` removed except in `\\?\UNC\`); `delivery::Record::of` and `on_hook` both use it, before comparing and storing. When the daemon opens the database, an idempotent update strips the prefix the same way from stored `session.transcript_path` values.
- **Acceptance** (`tests/summarizer.rs`, stub backend): a Codex session started with `C:\...\rollout.jsonl`, one turn and its Stop (pending, offset 0); a resume session-start with the `\\?\` form leaves `transcript_path` and `summary_offset` unchanged, and the next run sends that turn (one call, one checkpoint; the private repro made 0 calls); a stored prefixed path is rewritten at daemon start and a later plain hook keeps the offset; a path to another file still moves the offset to the end.

## 5. An unfinished last line

- **Defect.** `transcript::read_window` stops at the last LF; the run consumes the complete lines and clears `pending_ms` (`Window::Nothing` clears it too). When the host completes the last line afterwards, a closed session has no trigger left: no Stop comes, its turn is closed and it is not pending ([summarizer-runs.md](../../specs/summarizer-runs.md), When a run starts).
- **Fix.** A run whose window leaves an unfinished last line (bytes after the window's end without an LF, not cut by the 8 MB limit) moves the offset as today but keeps `pending_ms` when the transcript was modified within `summarizer.idle_minutes` before the run; the session is due again by the idle rule and a later run reads the completed line. A file unchanged for `idle_minutes` clears `pending_ms` as today, so a line the host never finishes does not keep a session pending. No backend call is made while no complete line lies past the offset (as today).
- Limit: an idle-triggered run sees a transcript unchanged for `idle_minutes`, so a line completed even later waits for the session's next Stop (freshness, 0016).
- **Acceptance** (`tests/summarizer.rs`, stub backend, injected clock): one complete user record and half an assistant record, Stop, then another session's hook (handoff trigger): one call, pending kept, offset after the complete line; the line completed and the clock past `idle_minutes`: a second call with the completed record, pending cleared (the private repro: 1 call, record left after the offset); a line never completed: the run after `idle_minutes` clears pending with no call.

## 6. Delivery judgment

### 6.1 The older Codex record shape

- `delivery::record_strings` counts the content item at index i when `content_item_metadata[i].provenance.hook` is true or, only when the record has no `content_item_metadata` (absent or null), when `content_item_kinds[i]` is `hooks.additional_context`. A record with metadata never falls back to the kinds, so a non-hook provenance is never overridden. Type, role and both tags in one string are unchanged ([hosts.md](../../specs/hosts.md), What each host records).
- **Acceptance** (`tests/delivery.rs`, synthetic records): the legacy shape with both tags in the hook item is delivered; another kind, a kind at another index than the tags, and a record whose metadata says `hook` false with the hook kind are not.

### 6.2 A final state for a missed row

- The scheduler's check turns a `missed` row into `abandoned` when its session has had no hook for 24 hours (`session.last_seen_ms` at most now minus 24 hours, or no session row). It is never sent again; a later resume of that session gets a block, since its newest start row is not `delivered` ([injection.md](../../specs/injection.md), A resumed session). A `missed` row of a session still hooking (its resend did not fit) stays `missed`.
- Doctor's line adds `A abandoned` after `P unchecked`, without a warning. Its warning for a `missed` row older than 24 hours, which now means a session still hooking whose resend has not fit, reads "a missed injection is older than 24 hours: its session is active but the resend has not fit yet".
- **Acceptance** (`tests/delivery.rs`, `tests/doctor.rs`): a `missed` start row whose session's last hook is 24 hours old becomes `abandoned`; one whose session hooked an hour ago stays `missed`; an `abandoned` row is not rendered at a later prompt; the doctor line's text, no warning for `abandoned` rows and the new warning text.

### 6.3 Claude subagent hooks

- Observed (private spike): a subagent's automatic compaction runs SessionStart with `source` `compact`, the parent's `session_id` and main `transcript_path`, plus `agent_id` and `agent_type`; Claude Code records the hook output in `<main transcript without .jsonl>/subagents/agent-<agent_id>.jsonl`, which the check never reads. A subagent's failure fires `StopFailure` with `agent_id`. Main-session compaction delivered on the first attempt in every case.
- **Fix** (`src/hookcli.rs`, U89). A Claude hook whose standard input has a non-empty string `agent_id`, for session-start (any `source`) or stop (Stop, `StopFailure`), sends no request to the daemon: it appends `subagent <event>: not handled` to `hook.log` (no id) and prints nothing. So it registers nothing, writes no ledger row, moves no cursor, sets no pending, runs no delivery check and no update check. Codex input is unchanged.
- **Acceptance** (`tests/hookcli.rs`): the hook process under a test home with a stub daemon: a compact session-start with `agent_id` prints nothing, writes one `hook.log` line and makes no request; a Stop and a `StopFailure` with `agent_id` likewise; the same inputs without `agent_id` reach the daemon as today. Host check: `spikes/host-check/compact_spike.py` rerun in a terminal where Claude Code is logged in: case S6 (subagent auto-compaction) leaves no `missed` or `resent` row and its `hook.log` lines, and S1 to S4 still deliver on attempt 1.

## 7. Memory language (U87)

- **Rule.** Model-written memory (`trust='agent'`: summarizer checkpoints and the MCP `decision_upsert` and `work_checkpoint`) is in English or the user's language, never a third. A user's own write (`decision add`) is not checked.
- **The user's language.** Read once at daemon start from the Windows user locale (`GetUserDefaultLocaleName`; its language subtag, `ko` for `ko-KR`) with its English name (`GetLocaleInfoEx`, `LOCALE_SENGLISHLANGUAGENAME`). English, or a locale that cannot be read, means English only. Debug builds: `MEMBATON_TEST_LOCALE` replaces it (a directly started test daemon, [settings.md](../../specs/settings.md)). No setting.
- **Check.** Over the stored fields after sanitization (a decision's title and body, a checkpoint's goal and every item), each letter (`char::is_alphabetic`) gets a script from a fixed range table (Latin, Greek, Cyrillic, Armenian, Hebrew, Arabic, Devanagari, Thai, Hangul, Hiragana, Katakana, Han, other). Allowed: Latin and the scripts of the user's language (`ko` Hangul; `ja` Hiragana, Katakana and Han; `zh` Han; a Cyrillic-, Greek-, Arabic- or other-script language its script). A write violates when one script outside them has 3 or more letters: the evaluation's rule (`spikes/eval/eval.py`, `language`). Limits: a third language in the Latin script is not detected; a quoted error string in a third script counts.
- **Instruction.** Item 5 of the summarizer instruction ([summarizer-runs.md](../../specs/summarizer-runs.md), Input) becomes "Prose in English or <language>: <language> when the user wrote in it, otherwise English; never another language. Identifiers, paths, commands, error strings and tool names verbatim." The `decision_upsert` and `work_checkpoint` descriptions add "Write in English or the user's language; another language is rejected."
- **On violation.** An MCP write is rejected before storage: `write in English or <language>; found <script> letters` (no text echoed). A summarizer answer gets one more call to the same backend in the same run, with the instruction and the note "Your answer used <script> letters; answer again in English or <language>." (its own `summary_log` row, counted toward the daily cap); a second violation ends the run `rejected` ([summarizer-runs.md](../../specs/summarizer-runs.md), What a run changes: offset to the end of the content sent, pending cleared) with `language: <script>` in `hook.log`. Stored memory is not rewritten.
- **Acceptance**: unit tests of the check (Korean and English mixed pass for `ko`; 3 Kana letters fail for `ko` and pass for `ja`; 2 stray letters pass; Latin only for `en`); a test daemon with `MEMBATON_TEST_LOCALE=ko-KR`: a Japanese `work_checkpoint` and `decision_upsert` are rejected, Korean and English stored; a stub summarizer answering Japanese then Korean writes one checkpoint after 2 calls; Japanese twice ends `rejected` with no checkpoint.

## 8. Checks

Every step ends with full `cargo test` and `cargo clippy --all-targets` without warnings.

| Section | Load tests (`concurrency -- --ignored`) | Breakaway tests and host-check c8 | Host check |
| --- | --- | --- | --- |
| 2 scope | yes (`src/scope.rs`) | no | none |
| 3 `event_id` | yes (`src/policy.rs`, `src/db.rs`, `src/core.rs`) | no | none |
| 4, 5 summarizer | yes (`src/summarizer/mod.rs` opens the database) | no | none |
| 6.1, 6.2 delivery | yes (`src/delivery.rs`) | no | none |
| 6.3 subagent hooks | no | yes (`src/hookcli.rs`) | `compact_spike.py` S6 (logged-in Claude terminal) |
| 7 language | yes (`src/mcp.rs`, `src/policy.rs`) | no | the handoff evaluation after release (section 9) |

How each runs (outside `jobrun`, logged-in terminals, test `CODEX_HOME`): [plan.md](plan.md) and AGENTS.md.

## 9. Measurement after release

Read only on the user's PC after `membaton update`; queries print ids, states and counts, never memory text (a script that reads text prints counts only).

1. Doctor: no "`missed` row older than 24 hours" warning; the `abandoned` count.
2. Ledger, 7 days after the update: Claude `start` rows with `source` `compact` that were `resent`, at most 5% of those rows (before: about a third, private evidence).
3. No `session.transcript_path` with the `\\?\` prefix; no `event` tombstone without the digest prefix; `meta.event_key_digest` set.
4. Handoff evaluation (U86) rerun with U87's settings, both directions, 8 pairs each, criteria declared before the run: 0 leaks, 0 negative items acted on, 0 secrets in the database, 0 model-written rows in a third language; the `on` cell's success no lower than the private baseline's by more than 1 of 8 per direction. Its results are the re-measured baseline that opens the summary-quality change (U89).
5. Carried from 0013 (U88): the first scheduled `audit.yml` run, read from the Actions tab.

## 10. Defaults the user confirms at P0

1. A git without an answer gives no scope for that call (no marker fallback), rather than the marker uncached.
2. `event_id`: rejected by the topic key's redaction; digest tombstones; rejected stored ids set to NULL by a fix-up without a backup.
3. The state name `abandoned` and its 24-hour no-hook rule.
4. Subagent hooks are handled in the hook process alone, recorded in `hook.log` only, for every `agent_id` session-start, not only `compact`.
5. Language: the Windows user locale with no setting; the script check; MCP rejection; one corrective summarizer call, then `rejected` (that window's content is dropped) rather than writing with the offending items removed.
6. The unfinished-line rule bounded by `summarizer.idle_minutes`, with no new column.

## 11. Contracts changed at closing

- [scope-session.md](../../specs/scope-session.md) Work scope item 4: the three outcomes; no marker fallback without an answer.
- [storage.md](../../specs/storage.md): the `event_id` rule (the redaction check), the tombstone key digest and purge's wording ("the event ids stay" becomes their digests), `meta.event_key_digest`; the memory-language rule and its check (owner), with the locale.
- [mcp-tools.md](../../specs/mcp-tools.md): the two rejections and the description sentence.
- [summarizer-runs.md](../../specs/summarizer-runs.md): Session state (the path form, replacing "used as the host gave it"), What a run changes (the unfinished line, the language retry), Input instruction item 5.
- [delivery.md](../../specs/delivery.md): the `abandoned` state, the scheduler's part, doctor's line and warning.
- [hosts.md](../../specs/hosts.md): the Codex legacy shape; After compaction: the Claude subagent observation and the `agent_id` rule.
- [settings.md](../../specs/settings.md): `MEMBATON_TEST_LOCALE`.
- [decisions.md](../../specs/decisions.md): the P0 outcomes.
