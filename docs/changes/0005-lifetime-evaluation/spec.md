# 0005 Lifetime and evaluation: Spec

- Status: revision 1 (draft for audit cycle 1).
- Relies on: [storage.md](../../specs/storage.md) (lifetime rules 1 to 9), [network-auth.md](../../specs/network-auth.md) (master token, trust by path, redaction), [scope-session.md](../../specs/scope-session.md) (scope identification), [daemon.md](../../specs/daemon.md) (ensure, version and `api`), [cli.md](../../specs/cli.md), [settings.md](../../specs/settings.md) (`retention.*`, prune stop, test-only variables), [search.md](../../specs/search.md), [injection.md](../../specs/injection.md) (preface, labels), [distribution.md](../../specs/distribution.md) (setup, update, sweep, doctor), [U43](../../specs/decisions.md), [U45](../../specs/decisions.md), [U58](../../specs/decisions.md), [U59](../../specs/decisions.md), [D4](../../specs/decisions.md).

## 1. What 0005 builds, drops or defers

From [0001's spec](../0001-membaton-poc/spec.md) (sections 6, 10, 11 and 13) and status, and the real-PC findings of 2026-12-08 (U59):

| Item | 0005 | Reason |
| --- | --- | --- |
| `decision add`, `forget [--purge]`, `restore`, `prune` | Builds (section 2) | U59 names them; storage.md and `PURGE_INCOMPLETE` already point to them |
| `list [--forgotten]` | Builds | Forget, restore and purge take ids and forget roots that only a management path shows (storage.md item 1) |
| `retention apply [--dry-run]` | Builds (section 5) | U45 adds it to 0005 |
| `prune --dry-run` | Drops | The daemon prunes hourly anyway (section 3), so a dry run of the manual command protects nothing |
| `status` | Drops | `daemon status` and `doctor` cover it |
| `search`, `inspect`, `export --json` | Defers to the read-only dashboard (0009, U58) | Browsing is not a lifetime gap; agents search through `memory_recall`; purge prints what it deletes (section 2) |
| `config get\|set` | Defers to the wizard (0007) | Settings are a user-edited file; no lifetime rule needs a command |
| Prune at daemon start and hourly | Builds (section 3) | Fact: `policy::prune` is called only by tests |
| Pausing the daemon's own read connections during purge | Drops | The daemon has one connection behind a mutex (`src/core.rs`); purge runs on it, so it has no other connection to pause; other programs are handled by the incomplete message (section 4) |
| `MEMBATON_TEST_CLOCK_OFFSET_MS` expiry test, a jump accepted by `membaton prune` | Builds (section 7) | 0001 settings item |
| Korean search evaluation and the Lindera criterion; verb conjugation measured | Builds the evaluation (section 7) | 0001 search items; Lindera itself only by the user's decision |
| Redaction and purge evaluation | Builds (section 7) | 0001 status |
| `PURGE_INCOMPLETE` naming a missing command | Fixed by building `prune` and section 4 | U59 |
| Preface line on `[expiring]` and AGENTS.md | Builds the removal (section 6) | U59, U58 |
| Codex `/hooks` wording; leftover-exe sweep | Builds (section 6) | U59 |
| Real-use measurement | None | 0006 (U58, U59) |

- storage.md item 3.8 ("moved by a person to AGENTS.md or CLAUDE.md") stays: it restates D4 for people and is no report of candidates.
- After release, the first prune deletes the real database's four forgotten test memories once `retention.grace` has passed since their forget; nothing is done to them by hand.

## 2. Memory commands

- All go through the running daemon: the CLI runs `ensure` ([daemon.md](../../specs/daemon.md)), proves `/health` and sends the master token from the token file ([network-auth.md](../../specs/network-auth.md)) to new routes `POST /admin/memory/<op>` with a JSON body; the daemon answers JSON and the CLI prints it. A route the daemon lacks answers 404 with the token: the CLI prints "the running daemon <version> has no memory commands; run `membaton daemon stop`, then try again" (exit 1). The routes change no hook or relay message, so `api` stays.
- Trust is `user` by path; host `cli`, no session. Text passes the write path's sanitization and redaction with the daemon's own token, as MCP writes do.
- The project: the body carries the CLI's current folder; the daemon identifies its scope by the hook rules of [scope-session.md](../../specs/scope-session.md) (Git, `.membaton` marker, home folder and drive root refused) and records the scope rows as registration does, without a session. No scope: "no MemBaton project here (no Git repository or .membaton marker)" (exit 1). `prune` and `retention apply` act on the whole database and need no project.
- Exit codes: 0 on success, 1 on any refusal or failure, with the cause on one line.

Commands:

- `membaton decision add <topic> <title> <body>`: `policy::write_decision` with `trust='user'`; git state from the scope's worktree (storage.md item 3.6). Prints the id, the normalized topic and the revision. Rejections print storage.md's text (topic form, conflict). User decisions do not count toward `limits.decisions_per_project`.
- `membaton list [--forgotten]`: the project's rows newest `seq` first, one line each: id, kind, trust, revision, expiry (UTC date), title cut as injection cuts it. Without the flag the rows recall sees (storage.md item 1); with it the forgotten rows, each with its `forget_root_id` (or "evicted" when NULL) and "restorable until <UTC date>" (`state_changed_ms + retention.grace`) or "not restorable".
- `membaton forget <id>` or `membaton forget --topic <topic>`: `policy::forget` with `trust='user'`. Prints the root id, the forgotten ids, the cascade (ids and titles) and "restore with `membaton restore <root>` until <UTC date>". Not found: exit 1.
- `membaton restore <forget_root_id>`: `policy::restore`, limited to the current project (a root of another project answers not found; the library gains this check). Prints the restored ids, or the outcome's reason (not found, grace over, a new active decision on the topic) with exit 1.
- `membaton forget --purge <id>` or `--purge --topic <topic>`: first a plan from the daemon without deleting: every row purge would delete (the chain and all dependent checkpoints in any state, storage.md item 6) with ids, kinds, states and titles, then "Values in host conversation records and in backups cannot be erased", naming each `membaton.db.v<n>-<ms>.bak` beside the database. Then its own question "Delete these rows permanently? [y/N]": only `y` proceeds; `--yes` or `MEMBATON_YES=1` ([cli.md](../../specs/cli.md)) answer it; without a console and without them nothing is deleted (exit 1). The purge then deletes what matches at that moment and prints the deleted ids. When the file cleanup could not finish it prints `PURGE_INCOMPLETE` (exit 1).
- `membaton prune`: section 4.
- `membaton retention apply [--dry-run] [--yes]`: section 5.

## 3. Prune and sweep timer

- The daemon runs prune once right after it starts serving and then every hour, on its connection under the mutex, with `accept = false`. Each run loads the settings file as the daemon does at start, so a broken file or wrong value stops that run (settings.md) and doctor keeps reporting it.
- Each run logs to `hook.log` only when it deleted rows ("prune: deleted <n> rows"), was held by a clock jump, stopped, failed, or could not finish the file cleanup.
- The same hourly tick sweeps leftover exes (`upgrade::sweep`) when `upgrade.lock` is free, as at daemon start, so an old exe kept in use by a session's relay goes within an hour after that session ends.

## 4. `membaton prune` and purge completion

- `membaton prune` runs `policy::prune` with `accept = true` (storage.md item 7: a pending jump is accepted at once, with the 24-hour hold).
- Change: a run with `accept = true` always runs FTS5 `optimize` and `wal_checkpoint(TRUNCATE)`, even when it deletes nothing, so it finishes what an earlier incomplete purge left. The timer's runs keep today's rule (only after deleting rows).
- Output: "settings error: prune stopped; run `membaton doctor`" (exit 1); "held until <UTC> after a clock jump"; or "deleted <n> rows" with "file cleanup complete" or `PURGE_INCOMPLETE`'s first sentence and "Close other programs that have the DB open and run `membaton prune` again." (exit 1).

## 5. `retention apply`

- storage.md item 9 stands: a changed retention applies to new records. `retention apply` recomputes `expires_ms` of every active row whose `expires_ms > :now` (expired, superseded and forgotten rows are untouched, so nothing revives) by the write rules: a decision `min(verified_ms + retention.decision, chain_created_ms + 365 days)`, a checkpoint `occurred_ms + retention.checkpoint`. A result at or before `:now` is stored as `:now`: the row is hidden at once and physically deleted only after `retention.grace`, never by the next prune.
- The daemon reads the settings file afresh for this command. If it is broken or has a wrong value, or its `retention.*` differ from the values the daemon loaded at start (which new writes use), it refuses: "settings.json changed since the daemon started; run `membaton daemon stop`, then try again" (exit 1).
- Plan, then question: per kind the number of rows whose expiry gets earlier, later, and hidden at once. `--dry-run` prints it and stops (exit 0). Otherwise "Apply? [y/N]", answered as purge's question is; then one transaction applies it and prints the counts.

## 6. Wording and doctor

- Preface ([injection.md](../../specs/injection.md)): the line "Items marked [expiring] are candidates for a person to decide whether to move into AGENTS.md." is removed (`src/inject.rs` `PREFACE`); the label line stays. injection.md's `[expiring]` bullet loses its preface sentence.
- Codex `/hooks` (amends U43's "each plugin update needs one approval" under U59; no cause is claimed): setup's summary and distribution.md's setup step 4: "Start Codex, open /hooks and approve the MemBaton hooks; approve them again whenever Codex asks." Update's plan line for Codex: "at once; approve the hooks in /hooks if Codex asks". Update's summary: "- If Codex asks, open /hooks and approve the MemBaton hooks again." Doctor: "if Codex asks, approve MemBaton's hooks in /hooks; until then MCP calls fail with session_not_registered". distribution.md lines on the plugin release and on `update` say "approval again when Codex asks".
- Doctor's leftovers warning: "<names> (the daemon removes them within an hour once no session uses them; `membaton update` and setup also do)". distribution.md's sweep points gain the hourly tick.
- Doctor gains one database line: "last prune <UTC>" or "prune has not run yet" (ok), from `meta.last_prune_ms`.

## 7. Evaluations

Criteria are declared here, before measurement. Each runs on debug builds with `MEMBATON_TEST_HOME` and a free `daemon.port`, the daemon started directly with `membaton daemon run` so the test variables reach it (settings.md).

- Lifetime on a real daemon: through the CLI, `decision add`, `forget` (with a cascade to a checkpoint citing it), `list --forgotten`, `restore`, and the agent-write rejection on a forgotten topic. Pass: each outcome as storage.md items 3 and 5 state.
- Expiry canary: write a checkpoint and a decision, restart the daemon with `MEMBATON_TEST_CLOCK_OFFSET_MS` 31 days ahead, run `membaton prune` (the jump is accepted, the hold starts), then advance the offset in steps of at most 12 hours, restarting each time, past the 24-hour hold. Pass: the checkpoint is hidden after 30 days and deleted only once the hold and `retention.grace` have passed; the decision follows at 90 days by the same steps; no auxiliary row is deleted while the jump is pending.
- Purge with redaction off (`MEMBATON_TEST_NO_REDACT=1`): 20 distinct random fake secrets stored through `decision add` and through MCP checkpoints citing them. Positive control first: each secret's unique 8-byte fragment is found in the `.db` or `-wal` bytes. After `forget --purge --yes` of each: 0 hits for every fragment. Separately: a read connection held open by the test makes purge print `PURGE_INCOMPLETE` (exit 1), and after it closes `membaton prune` reports the cleanup complete.
- Redaction on: the same 20 secrets in formats [network-auth.md](../../specs/network-auth.md) claims to catch (prefix patterns, key-name values, high-entropy of 43 or more characters), stored through both paths. Pass: 0 hits for every fragment in the files, with no purge. And the Korean evaluation records below, stored through the write path, contain no `[REDACTED]`.
- Korean search:
  - Records: at least 120 Korean decisions and checkpoints in MemBaton's stored shape, written by one subagent from this repository's Git history and `docs/changes/*/status.md` (its real work topics), each with an id and a short topic label: `eval/korean-records.json`.
  - Queries: at least 60, written by a second subagent given only the topic labels, never the bodies, each with its correct ids; at least 15 use a conjugated verb (`했다`, `하는`) and at least 15 a particle: `eval/korean-queries.json`. Both files are committed before the first measurement and not edited after it.
  - Measured by a test that stores the records through `policy`'s write path and runs `search` (bigram) and the `instr` baseline: recall@5 (share of queries with a correct id in the first 5), the false-match rate (share of first-5 hits not correct), and p95 latency with the set grown synthetically to 10,000 records (target 50 ms or less, recorded). The conjugated-verb subset's recall@5 is reported separately.
  - Verdict by bigram recall@5 only: 0.85 or higher, Lindera is not built. Below it, 0005 records the numbers and stops for the user's decision (Lindera is a new dependency).
  - Reading: agent-written records stand in for real ones, which 0006 measures.

## 8. Contracts changed at closing

cli.md (the commands), storage.md (prune at start and hourly; `prune` finishing the cleanup; `retention apply` replacing item 9's second clause), daemon.md (the timer, the admin memory routes), injection.md (preface), distribution.md (wording, sweep points, doctor items), search.md (the measured result), settings.md (the canary's use of the offset), decisions.md (U43 marked amended by U59).
