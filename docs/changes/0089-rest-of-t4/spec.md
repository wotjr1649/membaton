# 0089 The rest of T4: Spec

Contracts: [storage](../../specs/storage.md), [knowledge](../../specs/knowledge.md), [mcp-tools](../../specs/mcp-tools.md), [cli](../../specs/cli.md), [search](../../specs/search.md), [injection](../../specs/injection.md).

A *checkpoint* is a row of `memory` with the kind `checkpoint`. An *item* is every other row.

## 1. Schema 21

**1.1 What goes.** The step from schema 20 deletes every checkpoint in any state, with its index row, and every row of `memory_source`, which only checkpoints ever had. Then it drops the table `memory_source` and the indexes `memory_ckpt_worktree`, `memory_ckpt_branch` and `memory_ckpt_session` where they exist.

**1.2 What stays.** Every item, entry, work, turn, session and tombstone, by id and content. `meta.next_seq` and the id sequence do not move, so no id is given twice. A handoff entry or goal whose `source_memory_id` or `goal_source` names a deleted checkpoint keeps its text and gets NULL there. The CHECK of `memory.kind` still allows the word, since taking it out would copy the whole table for nothing; no code writes it.

**1.3 Older databases.** A database of schema 1 to 19 runs its steps as they are, then this one. The steps stay unchanged, since they were tested as they are; what they alone still call is kept beside them and marked so.

**1.4 The usual frame.** The backup before a migration, one immediate transaction for all steps, the check of rows and foreign keys before the commit, and the refusal of a newer schema by an older executable are those of [storage](../../specs/storage.md). The step counts the items, entries and works before and after, and rolls back when one differs. The backup holds the checkpoints until it expires ([U371](../../specs/decisions.md#u371)); `update` says nothing more than for any schema change, and the release notes say what is deleted.

**1.5** A checkpoint that is under a forget within its grace goes too: `restore` of a root then brings back its items alone, and a root that was a checkpoint is not found.

## 2. Tools

- **`memory_recall`**: the schema loses the kind `checkpoint` and the parameter `scope`, whose only effect was on checkpoints. A session that began before the update has the old schema, and the arguments refuse unknown fields, so both are still taken and are not in the schema: `scope` of either value changes nothing, also beside `project`; `checkpoint` among other kinds is passed over, and alone it gives an empty answer, never every kind.
- **`memory_get`**: `relies_on`, the source titles and `sources_more` go. The id of a former checkpoint is `not found`.
- **`memory_forget`**: nothing outside the chain can be affected any more, so no plan is answered, and `confirm` leaves the schema; it is still taken and ignored. The answer keeps `forgotten`, `entries_removed` and `turns_consumed` and loses `cascade`.
- The [fixed cost](../../specs/mcp-tools.md) falls; its test gets the new digest and the new, lower bound.

## 3. Command line

- `forget`: no plan and no `--confirm` for a forget; giving `--confirm` without `--purge` is a usage error that says so. The purge keeps its plan and its token, which now cover the chain alone.
- `show` and `list` lose what they print for checkpoints; `Sources:` goes.
- The admin routes answer in the same way. The API level stays 3: a command line and a daemon of different versions already refuse each other or replace the daemon ([daemon](../../specs/daemon.md)).

## 4. Code that goes

The type `Checkpoint` and its rendering, descendants and dependents, the relink of sources at a prune, the trim of missing sources outside the old migration steps, the `worktree` filter of search, and every condition `kind <> 'checkpoint'` that is not needed to use an index. The indexes `item_title` and `item_body` and the trigger `memory_thread` keep their condition, and the queries that name them keep it with them. The prune, the retention plan and the daily deletion of expired rows stay for items.

What a forget must still reach is unchanged: the chain, entries that record it, copies ([0088 spec](../0088-rest-of-t2/spec.md) 1), waiting excerpts, tombstones.

## 5. E11

*Paid*; the owner approves it apart, after the code of this change is reviewed. The scenarios, the cell and the marks are those of [0052 spec](../0052-works-evaluation/spec.md) 4.3, unchanged; what judges is its script. Two runs of the cell: one with the summarizer Claude (`haiku`, `low`) and one with Codex (`gpt-6-luna`) at the effort of the owner's settings. The number of calls is set from 0052's harness before the owner is asked. A missed mark is told to the owner and T4 stays open for it; the removal of the checkpoints does not wait for it.

## 6. The load tests' speed

Windows slows a process that it takes for background work, and one bound of a second then fails on any code ([0088 status](../0088-rest-of-t2/status.md)). The load test program turns that off for its own process when it starts, by `SetProcessInformation` with `ProcessPowerThrottling`. No bound changes. Whether the daemon should do the same is a question of its own for the owner, with measurements, and not in this change.

## 7. Checks

By script, before the review:

1. A database of schema 20 with items, chains, conflicts, works, entries, waiting turns, tombstones and checkpoints in each state, some the source of an entry or a goal and some under a forget: after the step no checkpoint, source row or index of 1.1 is left, everything of 1.2 is equal row by row, the search finds each item as before and no checkpoint, and the integrity and foreign key checks pass.
2. The same from the oldest schema the tests build, and from 14.
3. A stop at each statement of the step leaves schema 20 whole; the next open completes it.
4. A second opener during the migration, as the present tests do.
5. An old call with `scope`, with `kinds: ["checkpoint"]`, with both kinds, and with `confirm` answers as section 2 says.
6. A forget of an item that a checkpoint relied on takes the chain and its entries in one step.
7. No text `checkpoint` is in a tool's schema, description or answer.

As the database's write paths change, the load tests run once after integration ([process](../../specs/process.md#checks)). A copy of the owner's database is not used; the test databases are built.

## 8. Contracts

At the close: storage (tables, lifetime rules, bounded reads), knowledge (status line, lines that say "until T4", Forgetting, Moving to the core), search, injection, mcp-tools, cli, README's lines on old checkpoints. Knowledge says of the task boundary what is built: a work has none that is named ([U273](../../specs/decisions.md#u273)), and E10 is met ([U309](../../specs/decisions.md#u309)), which is what the plan of 0032 asked of T4. Decision lines that describe the checkpoints' reading get the id that ended it.
