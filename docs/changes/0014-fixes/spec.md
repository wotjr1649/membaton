# 0014 Fixes: Spec

- Status: draft, audit pending. The defaults were decided at P0 ([U90](../../specs/decisions.md), section 12); the decisions it builds on are U85 and U87 to U90.
- Relies on: [scope-session.md](../../specs/scope-session.md), [storage.md](../../specs/storage.md), [network-auth.md](../../specs/network-auth.md) (redaction), [mcp-tools.md](../../specs/mcp-tools.md), [summarizer-runs.md](../../specs/summarizer-runs.md), [summarizer-backends.md](../../specs/summarizer-backends.md), [delivery.md](../../specs/delivery.md), [hosts.md](../../specs/hosts.md), [settings.md](../../specs/settings.md), [decisions.md](../../specs/decisions.md) (U15, U24, U66, U85 to U90).
- Reproductions and the compaction spike are private evidence (`artifacts/0014-pre/`); host, tool and crate versions stay there.

## 1. What 0014 builds

Scope: [intent.md](intent.md); procedure and the detailed test cases: [plan.md](plan.md). Nine fixes. No schema change (one `meta` key, section 3), one new `delivery` state, one debug-only environment variable, no new setting, no new crate; `windows-sys` gains the `Win32_Globalization` feature (section 7). Hook and relay messages are unchanged, so `api` stays. Released only when the user says so; the version is chosen then.

Each section's acceptance is a test that reproduces the defect and fails before the fix, under `MEMBATON_TEST_HOME` with a free `daemon.port` where a daemon runs. Section 10 lists which need the load tests, the breakaway tests or host-check c8 (AGENTS.md).

## 2. Scope identification

### 2.1 A git that does not answer

- **Defect.** `Scoper::identify` (`src/scope.rs`) reads every `Git::locate` failure as "not a repository". A `git rev-parse` past its 2-second limit in a repository below a `.membaton` marker yields the marker's scope, cached until the daemon restarts; a session registered then keeps that `project_id` for its life ([scope-session.md](../../specs/scope-session.md), Session binding), so its writes and injections cross projects.
- **Fix.** `Git::locate` has three outcomes: repository (exit 0, both lines); not a repository (a non-zero exit, such as not a repository or `safe.directory`, or a git path that names no file: spawn `NotFound`, the "no git" reading of `src/git.rs`); no answer (past the limit, or any other start failure). On no answer `identify` returns none, caches nothing and looks for no marker. Callers keep their no-scope paths: a registering hook registers nothing and logs `scope unknown: git did not answer` (the next hook registers the session, which gets the late start of [delivery.md](../../specs/delivery.md)); `state` and `branch` give `(unknown)`; a memory command gets its no-project error.
- **Acceptance** (`tests/scope.rs`): a repository below a marker with a zero git limit gives no scope, then with the normal limit the same `Scoper` gives the Git scope (the private repro gave the marker's); a missing git path still finds the marker; a session-start under the zero limit registers nothing and its next prompt registers the Git project.

### 2.2 A boundary created after a lookup

- **Defect.** A found scope is cached per path string for the daemon's life. A `.membaton` marker or a repository created later in a cached folder (`git init`, a nested marker) is never seen by a **new** session opened with the same path string, while an equal alias (`path\.`) misses the cache and sees it: one folder splits between projects by spelling (reproduced).
- **Fix.** A new session's registration (`scope::prepare` with `new`, both the anchor and `cwd`) and a memory command identify afresh and replace the cache entry; every other lookup (later hooks of a registered session, `state`, `branch`) uses the cache. A registered session keeps its project as before. A fresh lookup without a git answer gives no scope (2.1), never the stale entry.
- **Acceptance** (`tests/scope.rs`): with a folder first resolved to its parent's marker, then given its own marker, a nested `git init`, or the marker removed, a new session with the same path string and one with the `\.` alias get the same, new project; the registered session keeps the old one.

## 3. `event_id`: redaction and digests

- **Defect.** `bad_event_id` (`src/policy.rs`) checks the form only; the id is stored in `memory.event_id`, and forget and purge copy it into an `event` tombstone that outlives the purge by `retention.grace` ([storage.md](../../specs/storage.md), Lifetime rules items 5 and 6). Redaction ([network-auth.md](../../specs/network-auth.md)) never sees it, and the 64-hex daemon token is a valid id.
- **Fix.**
  1. The check shared by both write paths also rejects an id that the topic key's redaction (entropy off, with the daemon token) would change: `event_id looks like a secret; use a non-secret id`, the value never echoed. `sum-` ids always pass.
  2. An `event` tombstone's `key` is `sha256:` and the 64 lowercase hex digits of SHA-256 of the id (71 characters, never a valid id); the retransmission check looks up the digest. Topic tombstones are unchanged.
  3. A one-time fix-up when the daemon opens the database, after migrations, in one immediate transaction, recorded as `meta.event_key_digest` = `1`: every `event` tombstone without the prefix gets its digest key (on a clash the larger `until_ms` stays); every `memory.event_id` the new check rejects becomes NULL (its retransmission is rejected anyway); then `PRAGMA wal_checkpoint(TRUNCATE)`. `secure_delete` is on, so replaced values leave no free pages behind. No backup is written (it would keep what the fix-up removes); the schema number stays.
- A downgraded daemon no longer matches digest tombstones (a forgotten id could be written again until the grace ends): accepted.
- **Acceptance** (test daemon): the daemon token as `event_id` is rejected on both MCP writes; a plain id written, forgotten and purged is absent from `.db` and `-wal` and its retransmission answers `forgotten`; seeded pre-0014 data is converted once, with neither value left in the files.

## 4. Transcript path on a Codex resume

- **Defect.** `summarizer::on_hook` compares the hook's `transcript_path` with the stored one byte for byte. Codex names the same rollout `\\?\C:\...` on resume ([hosts.md](../../specs/hosts.md), Resume), so the resume reads as a changed path outside a new conversation, `summary_offset` jumps to the end and the pending turn is never summarized.
- **Fix.** One function gives the ledger's path form ([delivery.md](../../specs/delivery.md): a leading `\\?\` removed except in `\\?\UNC\`), used by `delivery::Record::of` and by `on_hook` before comparing and storing. When the daemon opens the database an idempotent update strips stored `session.transcript_path` values the same way.
- **Acceptance** (`tests/summarizer.rs`, stub backend): Stop on the plain path, then a resume with the `\\?\` form: offset unchanged and the next run sends the turn (the private repro made 0 calls); a path to another file still moves the offset to the end.

## 5. An unfinished last line

- **Defect.** `transcript::read_window` stops at the last LF; the run consumes the complete lines and clears `pending_ms` (`Window::Nothing` too). When the host completes the last line later, a closed session has no trigger left ([summarizer-runs.md](../../specs/summarizer-runs.md), When a run starts).
- **Fix.** A run whose window leaves an unfinished last line (bytes after its end without an LF, not cut by the 8 MB limit) moves the offset as today but keeps `pending_ms` when the transcript was modified within `summarizer.idle_minutes` before the run; the idle rule makes the session due again. A file unchanged that long clears `pending_ms` as today, so a line never finished keeps nothing pending. No call is made while no complete line lies past the offset.
- Limit: an idle-triggered run sees a file unchanged for `idle_minutes`, so a line completed even later waits for the next Stop (freshness, 0016).
- **Acceptance** (`tests/summarizer.rs`, stub backend, injected clock): a half-written last record at a handoff-triggered run stays pending and is summarized by a second call once completed (the private repro: 1 call, record left behind); a line never completed clears pending after `idle_minutes` without a call.

## 6. Delivery judgment

### 6.1 The older Codex record shape

- `delivery::record_strings` counts the item at index i when `content_item_metadata[i].provenance.hook` is true or, only when the record has no `content_item_metadata` (absent or null), when `content_item_kinds[i]` is `hooks.additional_context`. A record with metadata never falls back to the kinds. Type, role and both tags in one string are unchanged ([hosts.md](../../specs/hosts.md), What each host records). The Codex bundled with the VS Code extension is covered by fixtures only (U90).
- **Acceptance** (`tests/delivery.rs`, synthetic records): the legacy shape is delivered; another kind, a misaligned index and metadata saying `hook` false are not.

### 6.2 A final state for a missed row

- The scheduler turns a `missed` row into `abandoned` when its session has had no hook for 24 hours (`session.last_seen_ms` at most now minus 24 hours, or no session row). It is never sent again; a later resume gets a block, since the newest start row is not `delivered` ([injection.md](../../specs/injection.md), A resumed session). A `missed` row of a session still hooking (its resend did not fit) stays `missed`.
- Doctor's line adds `A abandoned` after `P unchecked`, without a warning; its warning for a `missed` row older than 24 hours reads "a missed injection is older than 24 hours: its session is active but the resend has not fit yet".
- **Acceptance** (`tests/delivery.rs`, `tests/doctor.rs`): silent 24 hours gives `abandoned` and no resend; active an hour ago stays `missed`; doctor's texts.

### 6.3 Claude subagent hooks

- Observed (private spike): a subagent's automatic compaction runs SessionStart with `source` `compact`, the parent's `session_id` and main `transcript_path`, plus `agent_id` and `agent_type`; the output is recorded in `<main transcript without .jsonl>/subagents/agent-<agent_id>.jsonl`, which the check never reads. A subagent's failure fires `StopFailure` with `agent_id`. Main-session compaction delivered on the first attempt in every case.
- **Fix** (`src/hookcli.rs`, U89). A Claude hook whose standard input has a non-empty string `agent_id`, on session-start (any `source`) or stop (Stop, `StopFailure`), sends nothing to the daemon: it appends `subagent <event>: not handled` to `hook.log` (no id) and prints nothing. No registration, ledger row, cursor move, pending, delivery check or update check. Codex input is unchanged.
- **Acceptance** (`tests/hookcli.rs`, stub daemon): those inputs print nothing, log one line and make no request; without `agent_id` they reach the daemon. Host check: `spikes/host-check/compact_spike.py` S6 leaves no `missed` or `resent` row, S1 to S4 still deliver on attempt 1.

## 7. Memory language (U87)

- **Rule.** Model-written memory (`trust='agent'`: summarizer checkpoints, MCP `decision_upsert` and `work_checkpoint`) is in English or the user's language, never a third. A user's own write (`decision add`) is not checked.
- **The user's language.** Read once at daemon start from the Windows user locale (`GetUserDefaultLocaleName`, its language subtag: `ko` for `ko-KR`) with its English name (`GetLocaleInfoEx`, `LOCALE_SENGLISHLANGUAGENAME`). English, or an unreadable locale, means English only. Debug builds: `MEMBATON_TEST_LOCALE` replaces it (a directly started test daemon, [settings.md](../../specs/settings.md)). No setting.
- **Check.** Each item of the stored fields after sanitization (a decision's title and body; a checkpoint's `goal`, `why` and each list item) is checked alone. Each letter (`char::is_alphabetic`) gets a script from a fixed range table (Latin, Greek, Cyrillic, Armenian, Hebrew, Arabic, Devanagari, Thai, Hangul, Hiragana, Katakana, Han, other). Allowed: Latin and the user's language's scripts (`ko` Hangul; `ja` Hiragana, Katakana and Han; `zh` Han; otherwise its own script). An item violates when one other script has 3 or more letters, the evaluation's rule (`spikes/eval/eval.py`, `language`). Limits: a third language in Latin script is not detected; a quoted error string in a third script counts.
- **Instruction.** Summarizer instruction item 5 ([summarizer-runs.md](../../specs/summarizer-runs.md), Input) becomes "Prose in English or <language>: <language> when the user wrote in it, otherwise English; never another language. Identifiers, paths, commands, error strings and tool names verbatim." The `decision_upsert` and `work_checkpoint` descriptions add "Write in English or the user's language; another language is rejected."
- **MCP write.** A violating item rejects the write before storage: `write in English or <language>; found <script> letters` (no text echoed).
- **Summarizer answer** (U90). A violating answer gets one more call to the same backend in the same run, with the note "Your answer used <script> letters; answer again in English or <language>." (its own `summary_log` row, counted toward the daily cap). If the second answer still violates, its offending items are left out and the rest is written as usual: a list item is dropped, `why` becomes empty, `goal` becomes the previous checkpoint's goal, or "(goal left out: language)" without one. The run counts them in a `metrics` row `fit:language` (items only, never text; [storage.md](../../specs/storage.md)) and `hook.log` gets `language: <script>, <n> items left out`. Stored memory is not rewritten.
- **Acceptance**: unit tests of the check per locale; with `MEMBATON_TEST_LOCALE=ko-KR`, Japanese MCP writes rejected and Korean and English stored; a stub summarizer answering Japanese then Korean writes after 2 calls; a twice-Japanese item is left out and the rest written with its `fit:language` count.

## 8. `settings.json` writes

- **Defect.** `settings::set` (`src/settings.rs`) reads, merges and replaces the file through one fixed `settings.json.tmp`, with no lock: `setup` storing `daemon.port` and `summarizer test` storing `codex_path` or `claude_path` at once can lose one key (a lost port silently returns to the default) or fail on each other's temporary file.
- **Fix.** `set` holds an exclusive lock on `settings.json.lock` in the home (`LockFileEx`, waiting at most 5 seconds, then `settings.json is being changed by another MemBaton command; try again`) across the read, merge and replace, and writes a temporary file named per process (`settings.json.<pid>.tmp`). Only `set` takes the lock, so a caller holding `upgrade.lock` cannot deadlock on it. Hand edits are outside the lock, as today ([settings.md](../../specs/settings.md)).
- **Acceptance** (`tests/settings.rs`): two processes setting different keys many times at once leave both values and an unrelated key, with no error and no `.tmp` left.

## 9. An empty `.env` key

- **Defect.** `parse_env` (`src/summarizer/backend.rs`) stores `KEY=` as a present, empty key: the `claude` backend starts with an empty token and the API backends send an empty key, a reached call counted toward the daily cap that ends "rejected the token/key", and `summarizer detect` reports the backend ready, against [summarizer-backends.md](../../specs/summarizer-backends.md) (Keys: without the key no process starts).
- **Fix.** An empty value (after trimming) counts as absent.
- **Acceptance** (`tests/backends.rs`, `tests/detect.rs`): `KEY=` gives the "not set in .env" setup error with no process started and no call counted, and `detect` does not report the backend ready.

## 10. Checks

Every step ends with full `cargo test` and `cargo clippy --all-targets` without warnings. The load tests (`concurrency -- --ignored`) follow sections 2, 3, 4, 5, 6.1, 6.2 and 7 (`src/scope.rs`, `src/policy.rs`, `src/db.rs`, `src/core.rs`, `src/summarizer/`, `src/delivery.rs`, `src/mcp.rs`: database access). The breakaway tests and host-check c8 follow 6.3 (`src/hookcli.rs`), with `compact_spike.py` in a logged-in Claude terminal. How each runs: [plan.md](plan.md) and AGENTS.md.

## 11. Measurement after release

Read only on the user's PC after `membaton update`; queries print ids, states and counts, never memory text (a script that reads text prints counts only).

1. Doctor: no "missed injection is older than 24 hours" warning; the `abandoned` count.
2. Ledger, 7 days after the update: Claude `start` rows with `source` `compact` that were `resent`, at most 5% of those rows (before: about a third, private evidence).
3. No `session.transcript_path` with the `\\?\` prefix; no `event` tombstone without the digest prefix; `meta.event_key_digest` set.
4. Handoff evaluation (U86) rerun with U87's settings, both directions, 8 pairs each, criteria declared before the run: 0 leaks, 0 negative items acted on, 0 secrets in the database, 0 model-written rows in a third language; `on` success no lower than the private baseline's by more than 1 of 8 per direction. It is the re-measured baseline that opens the summary-quality change (U89).
5. Carried from 0013 (U88): the first scheduled `audit.yml` run, read from the Actions tab.

## 12. Decided at P0

[U90](../../specs/decisions.md): the drafted defaults hold (no scope without a git answer; `event_id` rules and fix-up; `abandoned`; subagent hooks in the hook process; the locale, script check and MCP rejection; the unfinished-line rule), except that a summarizer answer still violating after the corrective call has its offending items left out (section 7); sections 2.2, 8 and 9 joined the scope; the VS Code-bundled Codex shape is verified with fixtures only; the version is chosen at release.

## 13. Contracts changed at closing

- [scope-session.md](../../specs/scope-session.md) Work scope item 4: the three outcomes; fresh lookups for new sessions and memory commands.
- [storage.md](../../specs/storage.md): the `event_id` rule, the digest tombstone key and purge's wording ("the event ids stay" becomes their digests), `meta.event_key_digest`, the `fit:language` point; the memory-language rule and check (owner), with the locale.
- [mcp-tools.md](../../specs/mcp-tools.md): the two rejections and the description sentence.
- [summarizer-runs.md](../../specs/summarizer-runs.md): Session state (the path form, replacing "used as the host gave it"), What a run changes (the unfinished line), Input instruction item 5, Output (the corrective call and left-out items).
- [summarizer-backends.md](../../specs/summarizer-backends.md) Keys: an empty value is absent.
- [delivery.md](../../specs/delivery.md): `abandoned`, the scheduler's part, doctor's line and warning.
- [hosts.md](../../specs/hosts.md): the Codex legacy shape; After compaction: the subagent observation and the `agent_id` rule.
- [settings.md](../../specs/settings.md): the lock of `set`, `MEMBATON_TEST_LOCALE`.
