# 0089 The rest of T4: Spec

Contracts: [storage](../../specs/storage.md), [knowledge](../../specs/knowledge.md), [mcp-tools](../../specs/mcp-tools.md), [cli](../../specs/cli.md), [search](../../specs/search.md), [injection](../../specs/injection.md).

A *checkpoint* is a row of `memory` with the kind `checkpoint`. An *item* is every other row.

## 1. Schema 21

**1.1 What goes.** The step from schema 20 deletes every checkpoint in any state, with its index row, and every row of `memory_source`, which only checkpoints ever had, and the rows of `item_shown`, `item_anchor`, `decision_attest` and `decision_flag` that name a checkpoint: no writer makes one, but foreign keys are off in a migration, so nothing would take them along and the check at the end would refuse the database. Then it drops the table `memory_source` and the indexes `memory_ckpt_worktree`, `memory_ckpt_branch` and `memory_ckpt_session` where they exist.

**1.2 What stays.** Every item, entry, work, turn, session and tombstone, by id and content. `meta.next_seq` and the id sequence do not move, so no id is given twice. A handoff entry or goal whose `source_memory_id` or `goal_source` names a deleted checkpoint keeps its text and gets NULL there. Scope rows that only checkpoints named go at the next prune by its own rule. The CHECK of `memory.kind` still allows the word, since taking it out would copy the whole table for nothing; no code writes it.

**1.3 Older databases.** A database of schema 1 to 19 runs its steps as they are, then this one. The steps stay unchanged, since they were tested as they are; what they alone still call is kept beside them and marked so (4). The tests of steps 1 to 20 keep every assertion: they migrate to schema 20 through an entry for tests that stops before step 21, as the `stop` of `migrate_16` does, the fresh database that they compare with is made at 20 by the same entry, and 7.2 starts from their result. A fresh database runs step 21 too.

**1.4 The usual frame.** The backup before a migration, one immediate transaction for all steps, the check of rows and foreign keys before the commit, and the refusal of a newer schema by an older executable are those of [storage](../../specs/storage.md). The step counts the items, entries and works before and after, and rolls back when one differs; the statistics are refreshed after it. The backup holds the checkpoints until it expires ([U371](../../specs/decisions.md#u371)); `update` says nothing more than for any schema change, and the release notes say what is deleted.

**1.5** A checkpoint that is under a forget within its grace goes too: `restore` of a root then brings back its items alone, and a root that was a checkpoint is not found.

## 2. Tools

- **`memory_recall`**: the schema loses the kind `checkpoint` and the parameter `scope`, whose only effect was on checkpoints. A session that began before the update has the old schema, and the arguments refuse unknown fields, so both are still taken and are not in the schema: `scope` of either value changes nothing, also beside `project`; `checkpoint` among other kinds is passed over, and alone it gives an empty answer, never every kind.
- **`memory_get`**: `relies_on`, the source titles and `sources_more` go, and its description names body and evidence. The id of a former checkpoint is `not found`.
- **`memory_forget`**: nothing outside the chain can be affected any more, so no plan is answered, and `confirm` leaves the schema; it is still taken and ignored. The answer keeps `forgotten`, `entries_removed`, `turns_consumed` and the note on copies in documents, and loses `cascade`; the description names the chain and no dependents.
- The [fixed cost](../../specs/mcp-tools.md) falls; its test gets the new digest and, new, a bound on the estimated tokens of the whole catalog at what it then measures. The bounds on prose stay.

## 3. Command line

- `forget`: no plan and no `--confirm` for a forget; giving `--confirm` without `--purge` is a usage error that says so. The purge keeps its plan, its question and the check that the planned rows are still the same, which now cover the chain alone. A daemon from before the update can still answer a forget with a plan: the command then says that nothing was forgotten and that the daemon is to be stopped, and ends with exit code 1.
- `show` and `list` lose what they print for checkpoints; `Sources:` goes. The waits line of doctor loses the retries after a removed checkpoint, whose reason nothing writes any more.
- The admin routes answer in the same way; the forget's answer also loses `cascade` and `superseded`. The API level stays 3, so a command line of another version still talks to the daemon ([daemon](../../specs/daemon.md)): the admin forget takes `confirm` and ignores it, as `memory_forget` does.

## 4. Code that goes

The rendering of checkpoints, descendants and dependents, the relink of sources at a prune, the trim of missing sources outside the old migration steps, the `worktree` filter of search, the checkpoint branch of `reindex_if_stale`, condition 7 of the [rule skip](../../specs/summarizer-runs.md) (a live checkpoint of the session; 8 keeps its number), and every condition `kind <> 'checkpoint'` that is not needed to use an index. The indexes `item_title` and `item_body` and the trigger `memory_thread` keep their condition, and the queries that name them keep it with them. The prune, the retention plan and the daily deletion of expired rows stay for items.

What the migration steps 5, 9 and 13 call stays beside them, marked as theirs: `reduce_closures`, `trim_missing_sources`, `protect_legacy` with the parse and `unfinished` of `Checkpoint`, `eligible_source`, `ANCESTORS`, `hold`, `new_task` and `RELEASE_13`.

What a forget must still reach is unchanged: the chain, entries that record it, copies ([0088 spec](../0088-rest-of-t2/spec.md) 1), waiting excerpts, tombstones.

## 5. E11

*Paid*; the owner approves it apart, after the code of this change is reviewed. The scenarios, the cell and the marks are those of [0052 spec](../0052-works-evaluation/spec.md) 4.3, unchanged; what judges is its script. Two runs of the cell: one with the summarizer Claude (`haiku`, `low`) and one with Codex (`gpt-6-luna`, `high`), the default of both ([U365](../../specs/decisions.md#u365)). The number of calls is set from 0052's harness before the owner is asked. A missed mark is told to the owner and T4 stays open for it; the removal of the checkpoints does not wait for it.

## 6. The load tests' speed

Windows slows a process that it takes for background work, and one bound of a second then fails on any code ([0088 status](../0088-rest-of-t2/status.md)). The load test program turns that off for its own process when it starts, by `SetProcessInformation` with `ProcessPowerThrottling`. The program checks the result of the call, prints it and stops when it fails. No bound changes. One run in ten was still over the bound of memory off with it, on main's code as on 0088's: a miss in the one run of this change is told to the owner with its time, and is not run again until it passes. Whether the daemon should do the same is a question of its own for the owner, with measurements, and not in this change.

## 7. Checks

By script, before the review:

1. A database of schema 20 with items, chains, conflicts, works, entries, waiting turns, tombstones and checkpoints in each state, some the source of an entry or a goal and some under a forget: after the step no checkpoint, source row or index of 1.1 is left, everything of 1.2 is equal row by row but for the two columns that 1.2 clears, the search finds each item as before, the integrity and foreign key checks pass and so does the `integrity-check` of the full-text index against the table, and its tables, indexes and triggers are those of a fresh database; each of the four tables of 1.1 held one row that named a checkpoint. A restore of each forgotten root then brings its items back, and a root that was a checkpoint is not found.
2. The same from the oldest schema the tests build, and from 14.
3. A stop at each statement of the step leaves schema 20 whole; the next open completes it.
4. A second opener during the migration, as the present tests do.
5. An old call with `scope`, with `kinds: ["checkpoint"]`, with both kinds, and with `confirm` answers as section 2 says.
6. A forget of an item that a checkpoint relied on takes the chain and its entries in one step.
7. No text `checkpoint`, `source` of a row or `dependents` is in a tool's schema, description or answer.
8. On the command line and the admin routes: `forget` of an item in one step, `--confirm` without `--purge` refused, a purge plan of the chain alone, an admin forget with `confirm`, `show` without `Sources:`, doctor's waits line.

As the database's write paths change, the load tests run once after integration ([process](../../specs/process.md#checks)). A copy of the owner's database is not used; the test databases are built.

## 8. Contracts

At the close: storage (tables, lifetime rules, bounded reads), delivery and distribution (their asides on checkpoints), summarizer-runs (rule skip), knowledge (status line, lines that say "until T4", Forgetting, Moving to the core), search, injection, mcp-tools, cli, README's lines on old checkpoints. Knowledge says of the task boundary what is built: a work has none that is named ([U273](../../specs/decisions.md#u273)), and E10 is met ([U309](../../specs/decisions.md#u309)), which is what the plan of 0032 asked of T4. Decision lines that describe the checkpoints' reading get the id that ended it.
