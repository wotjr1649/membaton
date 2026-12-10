# 0014 Fixes: Spec

- Status: draft, revised after spec audits 1 and 2 (HOLD). Defaults decided at P0 ([U90](../../specs/decisions.md), section 12); built on U85 and U87 to U90.
- Relies on: [scope-session.md](../../specs/scope-session.md), [storage.md](../../specs/storage.md), [daemon.md](../../specs/daemon.md) (Schema), [network-auth.md](../../specs/network-auth.md) (redaction), [mcp-tools.md](../../specs/mcp-tools.md), [summarizer-runs.md](../../specs/summarizer-runs.md), [summarizer-backends.md](../../specs/summarizer-backends.md), [delivery.md](../../specs/delivery.md), [hosts.md](../../specs/hosts.md), [settings.md](../../specs/settings.md), [decisions.md](../../specs/decisions.md) (U15, U24, U66, U85 to U90).
- Reproductions and the compaction spike are private evidence (`artifacts/0014-pre/`); host, tool and crate versions stay there.

## 1. What 0014 builds

Scope: [intent.md](intent.md). Nine fixes. Schema 6 (section 3.2); one new `delivery` state; one debug-only environment variable; no new setting or crate; `windows-sys` gains `Win32_Globalization` (section 7). Hook and relay messages are unchanged, so `api` stays. Released only when the user says so; the version is chosen then.

Each fix is proven by a test that reproduces the defect first, under `MEMBATON_TEST_HOME` with a free `daemon.port`, on synthetic data that no message, log or artifact prints; [plan.md](plan.md) lists the cases and checks.

## 2. Scope identification

### 2.1 Only git's own answer decides

- **Defect.** `Scoper::identify` (`src/scope.rs`) reads every `Git::locate` failure as "not a repository": a slow or failing git in a repository below a `.membaton` marker yields the marker's scope, cached for the daemon's life and pinned to sessions registered then ([scope-session.md](../../specs/scope-session.md)), so writes and injections cross projects.
- **Fix.** `locate` runs `rev-parse` with `LC_ALL=C` and stderr captured (first 4 KiB) and has three outcomes:
  - repository: exit 0 with two non-empty lines;
  - not a repository: exit 128 with stderr starting `fatal: not a git repository`; or no git (the git path names no file, or spawn `NotFound`: the "no git" reading of `src/git.rs`, where marker scopes still work, U90);
  - no answer: everything else (past the limit, `safe.directory` and every other error, exit 0 with malformed output, any other start failure).
- Only "not a repository" goes on to the marker lookup. No answer gives no scope, caches nothing and removes the path's cache entry. Callers keep their no-scope paths: a registering hook registers nothing and logs `scope unknown: git did not answer` (a later hook registers the session, which gets the late start of [delivery.md](../../specs/delivery.md)); a memory command gets its no-project error. `Git::run` and its other callers (`state`, `branch`, git facts) keep their meaning; `src/git.rs`'s comment is corrected.

### 2.2 A boundary created after a lookup

- **Defect.** A found scope is cached per path string for the daemon's life, so a marker or repository created later in a cached folder is never seen by a new session opened with the same string, while an alias (`path\.`) sees it: one folder splits between projects by spelling (reproduced).
- **Fix.** A new session's registration (`scope::prepare` with `new`) and a memory command identify afresh: one fresh lookup per distinct path string, reused when the anchor and `cwd` are the same string. A fresh result replaces the entry; a fresh "none" removes it. Every lookup takes a generation number from one counter when it starts; per path string the cache keeps the generation of the last applied result, also after a removal, and a result (insert or removal) from an older generation is dropped. Later hooks of a registered session, `state` and `branch` use the cache; a registered session keeps its project. A removed marker gives the next boundary above (a parent marker or repository) or no scope.

## 3. `event_id`: redaction and digests

- **Defect.** `bad_event_id` (`src/policy.rs`) checks the form only; the id is stored in `memory.event_id`, and forget and purge copy it into an `event` tombstone that outlives the purge by `retention.grace` ([storage.md](../../specs/storage.md), Lifetime rules items 5 and 6). Redaction ([network-auth.md](../../specs/network-auth.md)) never sees it; the 64-hex daemon token is a valid id.

### 3.1 New writes

- The check shared by both write paths rejects an id that the topic key's redaction (entropy off, with the daemon token) would change: `event_id looks like a secret; use a non-secret id`, the value never echoed. No prefix is exempt; the summarizer's ids (`sum-` and 24 hex digits) pass by their form.
- One function maps an id to its tombstone key: `sha256:` and the 64 lowercase hex digits of SHA-256 of the id ; a key is a digest exactly when it is `sha256:` followed by 64 lowercase hex digits, 71 characters in all, which no valid id (at most 64) can be. Tombstone creation (forget, purge), the retransmission check and restore's tombstone deletion all use it, for both memory kinds and every cascaded row. Topic tombstones are unchanged.

### 3.2 Existing data and schema 6

When the daemon opens the database, in this order:

1. **Identify** without writing: no `meta` table is a fresh database, created with the schema 6 DDL (nothing to scrub); a `schema_version` of 1 to 6 is supported; any other version is refused with no scrub, backup or write, as today.
2. **Scrub** (supported versions; `tombstone` and `memory.event_id` exist since schema 1), at every open, idempotent, in one immediate transaction: every `event` tombstone whose key is not a digest gets the digest of its whole key (a raw id that starts `sha256:` included); if the digest row already exists in the same project the larger `until_ms` stays; other projects never merge. Every `memory.event_id` the new check rejects becomes NULL (its retransmission is rejected anyway). A scrub that changed a row sets `meta.scrub_cleanup` = `1` in the same transaction (a schema 1 to 5 `meta` table holds it as well).
3. **Cleanup**: while `meta.scrub_cleanup` is `1`, `policy::finish_delete` (FTS optimize, `wal_checkpoint(TRUNCATE)` with its busy check); only a complete cleanup clears the key, so a crash or a reader blocking the WAL leaves it set and the next open or `membaton prune` retries. While it is set, doctor warns "a removed event id may remain in the database files; run `membaton prune`". `secure_delete` is on, so committed deletions leave no free pages.
4. **Migration to schema 6** (forward-only, [daemon.md](../../specs/daemon.md); from 1 to 5 through the existing chain), after steps 2 and 3, so its single `VACUUM INTO` backup holds no scrubbed value: `delivery` is rebuilt with `abandoned` in its state `CHECK`, every column and `rowid` (the receipt numbers, `session.recv_rowid`) copied as is, `next_seq` never lowered; the version checked again inside the write transaction. A failed migration rolls back to the old schema; the committed scrub stays. An older executable refuses schema 6, so no older writer adds raw ids again.

Backups made before 0014 and host transcripts may still hold such values; [storage.md](../../specs/storage.md) already says these cannot be erased.

## 4. Transcript path on a Codex resume

- **Defect.** `summarizer::on_hook` compares transcript paths byte for byte; Codex names the same rollout `\\?\C:\...` on resume ([hosts.md](../../specs/hosts.md), Resume), so the resume reads as a changed path, `summary_offset` jumps to the end and the pending turn is never summarized.
- **Fix.** One function gives the path form: a leading `\\?\` is removed only before a drive letter (`\\?\X:\`); `\\?\UNC\`, other namespaces and plain paths stay as given; a relative path is not used ([delivery.md](../../specs/delivery.md) today strips every prefix but `\\?\UNC\`). `delivery::Record::of` and `on_hook` use it before comparing and storing; when the daemon opens the database an idempotent update applies it to stored `session.transcript_path` values.

## 5. An unfinished last line

- **Defect.** `transcript::read_window` stops at the last LF; the run consumes the complete lines and clears `pending_ms`, and `Window::Nothing` clears it too. When the host completes the line later, a closed session has no trigger left ([summarizer-runs.md](../../specs/summarizer-runs.md), When a run starts).
- **Fix.** A run whose read leaves an unfinished last line (bytes after the window's end, or after the offset, without an LF, and no 8 MB cut) moves the offset as today but keeps `pending_ms` when the transcript's modification time, read with the window, is within `summarizer.idle_minutes` before the run's start; an unreadable time counts as old. The idle rule makes the session due again. Otherwise `pending_ms` clears as today. No call is made while no complete line lies past the offset or the parsed part is empty. The existing guards stay: a Stop during the run keeps pending, a changed path keeps the hook's offset, an 8 MB cut keeps pending.
- Limit: an idle-triggered run sees a file unchanged for `idle_minutes`, so a line completed even later waits for the next Stop (freshness, 0016).

## 6. Delivery judgment

### 6.1 The older Codex record shape

`delivery::record_strings` counts the item at index i when `content_item_metadata[i].provenance.hook` is true or, only when the record has no `content_item_metadata` (absent or null), when `content_item_kinds[i]` is `hooks.additional_context`. A record with metadata never falls back to the kinds. Type, role and both tags in one string are unchanged ([hosts.md](../../specs/hosts.md), What each host records). The VS Code-bundled Codex is verified with fixtures only (U90).

### 6.2 `abandoned`

- The scheduler sets `abandoned` in one statement on rows still `missed` (start or prompt) whose session has no hook for 24 hours (`last_seen_ms` at most now minus 24 hours) or no session row, so a hook or resend in between wins. An `abandoned` row is never sent again; a later resume gets a block, since the newest start row is not `delivered` ([injection.md](../../specs/injection.md), A resumed session).
- Doctor's line adds `A abandoned` after `P unchecked`, without a warning; the warning for a `missed` row older than 24 hours reads "a missed injection of an active session is older than 24 hours: it waits to be sent again".

### 6.3 Claude subagent hooks

- Observed (private spike): a subagent's automatic compaction runs SessionStart (`compact`) with the parent's `session_id` and main `transcript_path` plus `agent_id`; its output goes to the subagent's own transcript (`subagents/agent-<agent_id>.jsonl`), which the check never reads. A subagent's failure fires `StopFailure` with `agent_id`. Main-session compaction delivered on the first attempt.
- **Fix** (`src/hookcli.rs`, U89). A Claude hook whose input has a non-empty string `agent_id`, on session-start (any `source`) or stop (Stop, `StopFailure`), sends nothing to the daemon (no ensure, request or update check): it appends `subagent <event>: not handled` to `hook.log` (no id) and prints nothing. Codex input is unchanged.

## 7. Memory language (U87)

- **Rule.** Model-written memory (`trust='agent'`: summarizer checkpoints, MCP `decision_upsert` and `work_checkpoint`) is in English or the user's language. `decision add` (the user's own) is not checked.
- **The user's language.** At daemon start: `GetUserDefaultLocaleName` (a returned length of 0 is a failure) gives the locale name; `GetLocaleInfoEx` with that name and `LOCALE_SENGLISHLANGUAGENAME` its English name. Debug builds: `MEMBATON_TEST_LOCALE` replaces it; release builds ignore it ([settings.md](../../specs/settings.md)). A failure, or English, means English only. No setting.
- **Scripts.** A character counts for its Unicode Script property value (Latin, Hangul, Han, Hiragana, Katakana, Cyrillic, and so on, each its own script); Common, Inherited and Unknown are not counted. The values come from a static table generated from one Unicode version's `Scripts.txt` and committed as a data file whose first line names that version (a contract value; the generator is a committed script run with `python -B -I`). A newer Unicode version is taken only by a change that regenerates the table and reruns the fixtures. The evaluation's former Unicode-name heuristic is not followed: the evaluation is moved to this table at P10.
- **Allowed.** Latin plus, by language subtag (script names as in the Script property): `ko` Hangul; `ja` Hiragana, Katakana and Han; `zh` Han; `ru`, `uk`, `be`, `bg`, `mk`, `kk`, `ky`, `mn` and `sr` (unless the name holds `Latn`) Cyrillic; `el` Greek; `hy` Armenian; `he` Hebrew; `ar`, `fa`, `ur` Arabic; `hi`, `mr`, `ne` Devanagari; `th` Thai. Any other subtag allows Latin only; a language is added by a table row.
- **Check.** The unit is one memory as it would be stored, after redaction and fitting: title and body together (a checkpoint's goal and its JSON body). It violates when one script outside the allowed ones has 3 or more characters. Limit: a third language in Latin script is not detected.
- **Instruction.** Summarizer instruction item 5 ([summarizer-runs.md](../../specs/summarizer-runs.md), Input) becomes "Prose in English or <language>: <language> when the user wrote in it, otherwise English; never another language. Identifiers, paths, commands, error strings and tool names verbatim" (English only: "Prose in English; …"). The `decision_upsert` and `work_checkpoint` descriptions add "Write in English or the user's language; another language is rejected."
- **MCP write.** Rejected before storage: `write in English or <language>; found <script> letters` (no text echoed).
- **Summarizer answer** (U90). A violating usable answer gets one corrective call to the same backend, with the note "Your answer used <script> letters; answer again in English or <language>.", only when the existing before-call checks allow a call (the backend still listed and available, the daily cap not reached). The applied answer, if it still violates, has every item (`goal`, `why`, each list item) holding a character of a violating script left out (list items dropped, `goal` and `why` empty) and is fitted and written as usual. Every reached call writes a `summary_log` row and counts toward the cap.

| Branch | Applied answer | Final-outcome row | Other row |
| --- | --- | --- | --- |
| No corrective call allowed | The first | The first call's | None |
| Corrective answer usable, not `skip` | The second | The second call's | The first call: `language` |
| Corrective answer `skip` or unusable | The first | The first call's | The second call: `language` |
| Corrective call failed (`failed`, `limited`, a setup error) | The first | The first call's | The second call: its failure outcome, with its backend effects (stop, pause) only; no fallback to another backend in this run, and later runs use the normal backend selection |

- The final-outcome row carries the run's real result (`written`, `rejected`, `source_gone`), and the session's offset, pending, `fails` and `retry_ms` follow it as in [summarizer-runs.md](../../specs/summarizer-runs.md) (What a run changes). Every rule that today reads a run's first row reads this row instead: the `recv_rowid` advance, the `source_gone` streak, the vendor episode's end and the evaluation's completion count. No rule keys off `language` rows or the corrective call's failure row, apart from that failure's backend stop or pause.
- A non-replay write with items left out adds the `metrics` row `fit:language` (items only, while `metrics.enabled`); `hook.log` gets `language: <script>, <n> items left out`. Stored memory is not rewritten.

## 8. `settings.json` writes

- **Defect.** `settings::set` (`src/settings.rs`) merges without a lock through one fixed `settings.json.tmp`: `setup` (`daemon.port`) and `summarizer test` (`codex_path`, `claude_path`) at once can lose a key or break each other's temporary file.
- **Fix.** `set` holds an exclusive lock on `settings.json.lock` in the home, a file kept (never deleted) and opened without inheritance, taken as `daemon::hold` does (`LockFileEx`, fail immediately) and retried every 50 ms up to a monotonic 5-second deadline, then `settings.json is being changed by another MemBaton command; try again` with the file unchanged. The lock covers read, merge, write and replace, and is released when its handle drops. The temporary file is `settings.json.<pid>.tmp`. Only `set` takes it (no deadlock with `upgrade.lock`); older executables and hand edits are not serialized.

## 9. An empty `.env` key

- **Defect.** `parse_env` (`src/summarizer/backend.rs`) keeps `KEY=` as present: an empty token or key is sent (a counted, failing call) and `detect` reports the backend ready, against [summarizer-backends.md](../../specs/summarizer-backends.md) (Keys).
- **Fix.** A value that is empty after trimming and removing surrounding quotes counts as absent.

## 10. Checks

Full `cargo test` and `cargo clippy --all-targets` after every step; the load tests after database changes (sections 2 to 7 but 6.3), besides targeted migration, restore, WAL and race tests; for 6.3 (`src/hookcli.rs`) the breakaway tests and c8 outside `jobrun` (U24) and `compact_spike.py`.

## 11. Measurement after release

Read only on the user's PC after `membaton update`; outputs are ids, states and counts (a local script may read text and print counts only).

1. Doctor: no `missed` row of a session silent for 24 hours; the `abandoned` count; no scrub-cleanup warning.
2. Ledger, 7 days after the update: Claude `start` rows with `source` `compact` that were `resent`, at most 5% (before: about a third, private evidence).
3. Schema 6; no `session.transcript_path` starting `\\?\X:\`; every `event` tombstone key in the exact digest form; `meta.scrub_cleanup` not set.
4. Handoff evaluation (U86, U87's settings, 8 pairs per direction, criteria declared first): 0 leaks, 0 negative items acted on, 0 secrets in the database, 0 third-language rows; `on` success at most 1 of 8 below the private baseline per direction. It is the baseline that opens the summary-quality change (U89).
5. U88: the Codex era line was observed at 0013's close ([0013 status](../0013-deps-mcp/status.md)); the first scheduled `audit.yml` run is read from the Actions tab.

## 12. Decided at P0

[U90](../../specs/decisions.md), with the user's rulings within it after spec audits 1 and 2 ([status.md](status.md)).

## 13. Contracts changed at closing

- [scope-session.md](../../specs/scope-session.md) Work scope item 4: the three outcomes; fresh lookups.
- [storage.md](../../specs/storage.md): schema 6, the scrub and `meta.scrub_cleanup`, the `event_id` rule, digest tombstone keys (forget, purge, restore), `fit:language`, the `language` log outcome; the memory-language rule, the script data file and its Unicode version, the allowed table and the locale (owner). [daemon.md](../../specs/daemon.md) Schema: scrub before the backup.
- [mcp-tools.md](../../specs/mcp-tools.md): the two rejections and the description sentence.
- [summarizer-runs.md](../../specs/summarizer-runs.md): Session state (the path form), What a run changes (the unfinished line), Input item 5, Output (the corrective call, `language` outcome, left-out items).
- [summarizer-backends.md](../../specs/summarizer-backends.md) Keys: an empty value is absent.
- [delivery.md](../../specs/delivery.md): the path form, `abandoned`, the scheduler, doctor's line and warning; [distribution.md](../../specs/distribution.md) Doctor: the scrub-cleanup warning.
- [hosts.md](../../specs/hosts.md): the Codex legacy shape; After compaction: the subagent observation and the `agent_id` rule.
- [settings.md](../../specs/settings.md): the lock of `set`, `MEMBATON_TEST_LOCALE`.
