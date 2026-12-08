# 0005 Lifetime and evaluation: Spec

- Status: closed on 2026-12-08; revision 5 had audit PASS (cycle 1) and an adversarial review applied. Its contracts now live in the specs it relies on, which describe the built behaviour; this file stays as the change's record.
- Relies on: [storage.md](../../specs/storage.md) (lifetime rules 1 to 9), [network-auth.md](../../specs/network-auth.md) (master token, trust by path, redaction), [scope-session.md](../../specs/scope-session.md) (scope identification), [daemon.md](../../specs/daemon.md) (ensure, version and `api`), [cli.md](../../specs/cli.md), [settings.md](../../specs/settings.md) (`retention.*`, prune stop, test-only variables), [search.md](../../specs/search.md), [injection.md](../../specs/injection.md) (preface, labels), [distribution.md](../../specs/distribution.md) (setup, update, uninstall's `--purge` question, sweep, doctor), [D4](../../specs/decisions.md), [U43](../../specs/decisions.md), [U45](../../specs/decisions.md), [U54](../../specs/decisions.md), [U56](../../specs/decisions.md), [U58](../../specs/decisions.md), [U59](../../specs/decisions.md).

## 1. What 0005 builds, drops or defers

From [0001's spec](../0001-membaton-poc/spec.md) (sections 6, 10, 11 and 13) and status, and the real-PC findings of 2026-12-08 (U59):

| Item | 0005 | Reason |
| --- | --- | --- |
| `decision add`, `forget [--purge]`, `restore`, `prune` | Builds (section 2) | U59 names them; storage.md and `PURGE_INCOMPLETE` already point to them |
| `list [--forgotten]` | Builds as `list [--all]` | Forget, restore and purge take ids and forget roots that only a management path shows (storage.md item 1); `--all` also shows expired rows not yet pruned, which a purge may need |
| `retention apply [--dry-run]` | Builds (section 5) | U45 adds it to 0005 |
| `prune --dry-run` | Drops | The rows prune deletes are already hidden from recall and past `retention.grace`, and the daemon prunes hourly anyway (section 3) |
| `status` | Drops | `daemon status` and `doctor` cover it |
| `search`, `inspect`, `export --json` | Defers to the read-only dashboard (0009, U58) | Not lifetime gaps; agents search through `memory_recall` |
| `config get\|set` | Drops | No change owns it (U40's wizard is `summarizer setup`); `settings.json` is edited by the user |
| `$schema` and `settings.schema.json` (0001 section 10) | Drops | U54's `settings.example.json` replaced it |
| Prune at daemon start and hourly | Builds (section 3) | Fact: `policy::prune` is called only by tests |
| Pausing the daemon's own read connections during purge | Drops | The daemon has one connection behind a mutex (`src/core.rs`); purge runs on it, so it has no other connection to pause; other programs are handled by the incomplete message (section 4) |
| `MEMBATON_TEST_CLOCK_OFFSET_MS` expiry test, a jump accepted by `membaton prune` | Builds (section 7) | 0001 settings item |
| Korean search evaluation and the Lindera criterion; verb conjugation measured | Builds the evaluation (section 7) | 0001 search items; Lindera itself only by the user's decision |
| Redaction and purge evaluation | Builds (section 7) | 0001 status |
| `PURGE_INCOMPLETE` naming a missing command | Fixed by building `prune` and section 4 | U59 |
| Preface line on `[expiring]` and AGENTS.md | Builds the removal (section 6) | U59, U58 |
| Codex `/hooks` wording; leftover-exe sweep | Builds (section 6, section 3) | U59 |
| Search latency found by section 7 (the planner re-ran the FTS match per memory row) | Builds the fix: the FTS match drives the join (`CROSS JOIN`), with a query-plan test; section 7 measured again | 0005 evaluation, user decision |
| Real-use measurement | None | 0006 (U58, U59) |
| 0001 sections 7 and 8: checkpoint rejection rate, period views, token calibration, "inject only into the main agent" | None | 0001 status hands them to real-use measurement, now 0006 |
| 0001 item 7: doctor warns in the jump state | Already built | `src/doctor.rs` clock and prune lines |

- storage.md item 3.8 ("moved by a person to AGENTS.md or CLAUDE.md") stays: it restates D4 for people and is no report of candidates.
- After release, the first prune deletes the real database's four forgotten test memories once `retention.grace` has passed since their forget; nothing is done to them by hand.

## 2. Memory commands

- All go through the running daemon: the CLI runs `ensure` ([daemon.md](../../specs/daemon.md)), proves `/health` and sends the master token from the token file ([network-auth.md](../../specs/network-auth.md)) to new routes `POST /admin/memory/<op>` with a JSON body. An unknown `<op>` answers 400. A 404 with the token means the daemon lacks the routes: the CLI prints "the running daemon <version> has no memory commands; run `membaton daemon stop`, then try again" (exit 1). The routes change no hook or relay message, so `api` stays.
- Trust is `user` by path; host `cli`, no session. Text passes the write path's sanitization and redaction with the daemon's own token, as MCP writes do.
- The project (amends [scope-session.md](../../specs/scope-session.md) item 1, which names only host-supplied paths): the body carries the CLI's current folder, the one path a person supplies; the daemon identifies its scope by the same rules (Git, `.membaton` marker, home folder and drive root refused) and records the scope rows as registration does, without a session. No scope: "no MemBaton project here (no Git repository or .membaton marker)" (exit 1). `prune` and `retention apply` act on the whole database and need no project.
- Exit codes: 0 on success, 1 on any refusal or failure, with the cause on one line. Titles are printed cut as injection cuts them.

Commands:

- `membaton decision add <topic> <title> <body>`, or `-` as `<body>` to read it from standard input (keeps the body out of shell history): `policy::write_decision` with `trust='user'`, no `event_id` or `expected_revision`; git state read from the identified scope's worktree path, not from its database row (storage.md item 3.6). Prints the id, the normalized topic and the revision. Rejections: an invalid topic (storage.md's `topic_key` form) and a field over its limit (title 80, body 2,000 characters, `src/sanitize.rs`). User decisions do not count toward `limits.decisions_per_project`.
- `membaton list [--all]`: the project's rows newest `seq` first, one line each: id, kind, state, trust, revision, expiry (UTC date), title. Without the flag the rows recall sees (storage.md item 1); with it every row still in the database, a forgotten row adding its `forget_root_id` (or "evicted" when NULL) and "restorable until <UTC date>" (`min(state_changed_ms, expires_ms) + retention.grace`, when prune may delete it) or "not restorable".
- `membaton forget <id>` or `membaton forget --topic <topic>`: `policy::forget` with `trust='user'`. Prints the root id, the forgotten ids, the cascade (ids and titles) and "restore with `membaton restore <root>` until <UTC date>". Not found: exit 1.
- `membaton restore <forget_root_id>`: `policy::restore`, limited to the current project (a root of another project answers not found; the library gains this check). Prints the restored ids, or the outcome's reason (not found, grace over, a new active decision on the topic) with exit 1.
- `membaton forget --purge <id>` or `--purge --topic <topic>`:
  - Plan: the daemon returns, without deleting, every row purge would delete (the chain and all dependent checkpoints in any state, storage.md item 6) with ids, kinds, states and titles; the CLI prints them (without a console, ids, kinds and states only, so an agent's shell does not copy the titles into its transcript), then "Values in host conversation records and in backups cannot be erased", naming each `membaton.db.v<n>-<ms>.bak` beside the database, and, when the target has a topic or event ids, "The topic key and event ids stay in tombstones until <UTC> to block re-writes". The id form is preferred: a `--topic` argument stays in shell history.
  - Question: its own "Delete these rows permanently? [y/N]", as uninstall's `--purge` question (U56): only `y` proceeds; `--yes` and `MEMBATON_YES=1` do not answer it; without a console nothing is deleted (exit 1).
  - Delete: the request carries the planned ids; the daemon deletes only when the set it computes in the delete transaction equals them, else answers "the rows changed since the plan; run the command again" and deletes nothing (exit 1). Prints the deleted ids; when the file cleanup could not finish, `PURGE_INCOMPLETE` (exit 1).
- `membaton prune`: section 4.
- `membaton retention apply [--dry-run]`: section 5.

## 3. Prune and sweep tick

- One function, the tick, runs prune with `accept = false` on the daemon's connection under the mutex, then the sweep. The daemon calls it once right after it starts serving and then every hour; tests call it directly with a given wall clock.
- Settings: the daemon keeps the result of its start load, errors included. Prune, from the tick and from `membaton prune`, runs only when that start load had no error and the file, reloaded only to check it, loads without error and with the same `retention.*`; otherwise it stops (settings.md: memory is never deleted by values other than the user's) with "settings error" (adding "fix it, then run `membaton daemon stop`" when the start load had it; doctor's settings line names the restart too) or "settings.json changed since the daemon started; run `membaton daemon stop`". Deletion uses the daemon's loaded values, the same grace that dates "restorable until".
- Clock: the tick never records or accepts a jump. When the wall clock is more than a day from `high_water_ms` it skips prune without calling the clock rule, so acceptance still needs an hour of use (storage.md item 7).
- It logs to `hook.log` when prune deleted rows ("prune: deleted <n> rows"), failed, or could not finish the file cleanup, and when a hold or a stop begins or ends (not on every tick while it lasts).
- Sweep: the tick takes `upgrade.lock` without waiting and, while holding it, runs `upgrade::sweep`, as at daemon start; when the lock is held it skips the sweep. So an old exe kept in use by a session's relay goes at the first tick after that session ends.
- The file cleanup after deleting memory or tombstone rows (FTS5 `optimize`, `wal_checkpoint(TRUNCATE)`) runs with a busy timeout of 200 ms instead of 5 s, restored to 5 s on every path, errors included, so a reader in another program blocks hooks at most that long; a blocked cleanup counts as incomplete.

## 4. `membaton prune` and purge completion

- `membaton prune` runs `policy::prune` with `accept = true` (storage.md item 7: a pending jump is accepted at once, with the 24-hour hold).
- Change: with `accept = true` the file cleanup runs on every path, including a stop by settings and a hold, before prune returns, deleting nothing itself; so it finishes what an earlier incomplete purge left. The tick keeps today's rule (only after deleting rows).
- Output, after "accepted a clock jump of <±N days>" when one was accepted, each followed by "file cleanup complete" or "file cleanup incomplete: close other programs that have the DB open and run `membaton prune` again" (exit 1): the settings stop of section 3 (exit 1); "held until <UTC> after a clock jump; nothing deleted" (exit 0); or "deleted <n> rows" (exit 0).

## 5. `retention apply`

- storage.md item 9 stands: a changed retention applies to new records. 0001's second sentence ("recomputed only by an explicit command that has gone through `retention apply --dry-run`") is met by the plan shown before the question in the same run, which is the same information; `--dry-run` remains for looking without a question.
- It recomputes `expires_ms` of every active row whose `expires_ms > :now` (expired, superseded and forgotten rows are untouched, so nothing revives) by the write rules of storage.md items 3.8 and 4. A result at or before `:now` is stored as `:now`: the row is hidden at once and physically deleted after `retention.grace`. There is no undo: a later apply never touches it again.
- Refusals (exit 1): a pending clock jump or an active `prune_hold_until_ms` ("the clock jumped; run `membaton prune` and try again after <UTC>"); a broken settings file or wrong value; `retention.*` in the file differing from the values the daemon loaded at start, which new writes use ("settings.json changed since the daemon started; run `membaton daemon stop`, then try again").
- Plan, then question: per kind the number of rows whose expiry gets earlier, later, and hidden at once. `--dry-run` prints it and stops (exit 0). Otherwise its own "Apply? [y/N]", answered as purge's (`--yes` does not answer it: rows hidden by it cannot be brought back); the request carries the plan's counts, and the daemon applies it in one transaction only when its recount equals them (else "the rows changed since the plan; run the command again", exit 1), then prints the counts.

## 6. Wording and doctor

- Preface ([injection.md](../../specs/injection.md), printed with each injection that has items): the line "Items marked [expiring] are candidates for a person to decide whether to move into AGENTS.md." is removed (`src/inject.rs` `PREFACE`); the label line stays. injection.md's `[expiring]` bullet loses its preface sentence.
- Codex `/hooks` (narrows U43's "each plugin update needs one approval" under U59; no cause is claimed): setup's summary and distribution.md's setup step 4: "Start Codex, open /hooks and approve the MemBaton hooks; approve them again whenever Codex asks." Update's plan line for Codex: "at once; approve the hooks in /hooks if Codex asks". Update's summary: "- If Codex asks, open /hooks and approve the MemBaton hooks again." Doctor: "if Codex asks, approve MemBaton's hooks in /hooks; until then MCP calls fail with session_not_registered". distribution.md's lines on the plugin release and on `update` say "approval again when Codex asks".
- Doctor's leftovers warning: "<names> (the daemon's hourly sweep removes an old exe once no session uses it, 0.1.x helper copies, and a download once it is an hour old; `membaton update` and setup also sweep)". distribution.md's sweep points gain the tick.
- Doctor gains one database line labelled `last prune`: "<UTC>" or "not yet" (ok), from `meta.last_prune_ms`.

## 7. Evaluations

Criteria are declared here, before measurement. Each runs on debug builds with `MEMBATON_TEST_HOME` and a free `daemon.port`, the daemon started directly with `membaton daemon run` so the test variables reach it (settings.md). Questions are not driven: tests call the admin routes over HTTP with the test token, and the CLI's question is tested through setup's `Ui` test double. "Hidden" and "deleted" are read with a read-only SQL query on the test database.

- Lifetime: `decision add`, `forget` with a cascade to a checkpoint citing it, `list --all`, `restore`, and an agent's MCP write to the forgotten topic rejected. Pass: each outcome as storage.md items 3 and 5 state.
- Expiry canary: at offset 0 write a checkpoint and a decision; with the daemon stopped, the test inserts by SQL a `metrics` row with `at_ms` 31 days old and a `tombstone` whose `until_ms` has passed. Restart with `MEMBATON_TEST_CLOCK_OFFSET_MS` at +31 days: the start tick skips prune (clock more than a day off; no jump recorded; the seeded rows stay); `membaton prune` accepts it (hold). The checkpoint is hidden and still present. Advance in steps of at most 12 hours, restarting each time, past the hold: the seeded rows go; the checkpoint stays (its expiry plus grace is day 37). Jump to +38 days, accept with `membaton prune`, step past the hold: the checkpoint is deleted, the decision present. Repeat at +91 days (decision hidden, present) and +98 days (deleted). Pass: every state as stated.
- Purge with redaction off (`MEMBATON_TEST_NO_REDACT=1`): 20 distinct random fake secrets stored as decision titles and bodies, each cited by an MCP checkpoint, and one more as a topic key. Positive control first: each secret's unique 8-byte fragment is found in the `.db` or `-wal` bytes. After the purge of each: 0 hits for every title and body fragment; the topic secret (its normalized key) is, by SQL, only in `tombstone` until its `until_ms`, and the file bytes hold it before and have 0 hits after that and `membaton prune`. Separately: a connection of the test holding an open read transaction (`BEGIN; SELECT`) makes the purge answer incomplete, and after it closes `membaton prune` reports the cleanup complete, also while a hold is active.
- Redaction on: 20 fake secrets in the deterministic formats of [network-auth.md](../../specs/network-auth.md) (prefix patterns and key-name values, ten each), stored through `decision add` and through MCP. Pass: each write succeeded and its stored text holds `[REDACTED]`, and 0 hits for every fragment in the files, with no purge. Random high-entropy tokens keep their rate checks in `tests/redact.rs`. The Korean records below, stored through the write path, contain no `[REDACTED]`.
- Korean search:
  - Topics: at least 100 English subjects taken from this repository's `git log` subjects and the first clause of each decisions.md row (`git log` alone has too few distinct ones), no two sharing a key noun phrase (such as several "0003 status:" lines), chosen and fixed by the session before any record exists: `eval/korean-topics.json`.
  - Records: one subagent writes one Korean decision or checkpoint per topic in MemBaton's stored shape: `eval/korean-records.json`.
  - Queries: a second subagent, given only the English topics (never the records), writes at least 60 Korean queries as a user would ask, each naming one topic and holding no ASCII token of it (ids such as "U59", file and function names), at least 15 with a conjugated verb (`했다`, `하는`) and at least 15 with a particle: `eval/korean-queries.json`. A query's correct set is exactly its topic's record.
  - The session writes both files from the subagents' answers and commits them before the first measurement; they are not edited after it.
  - A test stores the records through `policy`'s write path and runs `search` (bigram) and the `instr` baseline: recall@5 (share of queries whose record is in the first 5), the false-match rate (share of first-5 hits that are not the record), and p95 latency in a release build with the set grown synthetically to 10,000 records (target 50 ms or less, recorded). The conjugated-verb subset's recall@5 is reported separately and is no verdict (search.md's known limit).
  - Verdict by overall bigram recall@5: 0.85 or higher, Lindera is not built. Below it, the session labels each bigram miss, before computing anything from the labels: morphological (the record holds the query word's stem in another form), ranking (the same form, ranked below 5) or else lexical; labels go to private evidence; the Lindera question goes to the user only when recall@5 counting lexical misses as hits is still below 0.85, since no analyser fixes another word. Otherwise the numbers are recorded and Lindera is not built.

## 8. Contracts changed at closing

cli.md (the commands), storage.md (prune at start and hourly, its settings and clock conditions; `prune` finishing the cleanup; item 6 naming the tombstones' copy of topic and event ids; item 9 gains `retention apply`), scope-session.md (the CLI's folder as a person-supplied path), daemon.md (the tick, the admin memory routes), injection.md (preface), distribution.md (wording, sweep points, doctor items), search.md (the measured result), settings.md (the canary's use of the offset), decisions.md (U43 marked narrowed by U59, recording the observation that Codex kept the hooks trusted across one update).
