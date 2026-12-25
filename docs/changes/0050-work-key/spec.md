# 0050 A key for each work: Spec

A **work** is one row of the table `handoff`. Names of the code that already exist (document, entry, revision) stay.

1. **Schema 16** ([data model](../../specs/storage.md#data-model)). Four tables and the session change.
   1. `handoff`: `id INTEGER PRIMARY KEY` from `meta.next_seq`; `worktree_id` becomes an ordinary column that must be set. New and NULL until 0051: `branch`, `ended_ms`, and `ended_by` with the values `user` and `summarizer`. A check of the table allows `ended_ms` and `ended_by` only together.
   2. `handoff_item`: `work_id` instead of `worktree_id`, with the same cascade to `handoff(id)`. New: `basis`, `user` or `agent`, NULL when unknown.
   3. `handoff_rev`: `work_id` instead of `worktree_id`, primary key (`work_id`, `revision`).
   4. `handoff_event`: keeps its key (worktree, key) and gains `work_id`. An edit stores the work it was judged against, also when it changed nothing; NULL when there is none. The number has no reference and can outlive its work.
   5. `session.work_id REFERENCES handoff(id) ON DELETE SET NULL`: when a work is deleted, the database itself unbinds its sessions. `turn.work_id` has no reference: a turn keeps the number of a work that is gone, and since no number is given twice, it is never taken for a turn without a work. Nothing writes either in this change.
   6. `delivery` gets no column. A revision comes from the same sequence as every id and is never given twice, so a revision alone names its work.
2. **Migration**, in the one transaction and behind the one backup of every step.
   1. Each document becomes one work that is not ended, also an empty one. Its id is new: the ids follow each other from the present `next_seq`, in the order of the revisions, and `next_seq` is raised past them. Goal, authors, dates, expiries, `revision`, `base_rev` and `lapsed` stay.
   2. Entries keep their ids and all their values, with `basis` NULL. Revisions keep theirs. An event gets the work of its worktree.
   3. Sessions and turns stay without a work. 0051 binds the older ones by evidence when it first opens the database, so nothing is guessed here.
   4. New tables are filled, the old ones dropped and the new ones renamed, with foreign keys off as in schema 14. Before the commit the step compares the number of documents, entries, revisions and events with those before and runs the foreign key check. A difference rolls everything back. Known limit: a revision whose document does not exist is not copied and not counted; no path of the product leaves one.
   5. A new database runs the same step on empty tables.
3. **Indexes.**

   | Index | Serves |
   | --- | --- |
   | `handoff(worktree_id, revision)` | The works of a worktree, newest edit first. A revision orders also while `:now` stands still |
   | `handoff_item(work_id, id)` | The entries of a work; replaces the one by worktree |
   | `session(work_id)` where it is set | The unbinding of 1.5 |
   | `session(host_pid, host_ctime)` where the pid is set | The binding of a tool call, and `/clear` in 0051 |
   | `session(worktree_id)` where `pending_ms` is set | The hand-off mark, which scans every session today |
   | `memory(project_id, seq)` where the state is `active` and `seq > 0` | `memory_recall` without a query, which sorts the whole project today |

   1. The other indexes of the handoff tables are made again as they were.
   2. The last index does not help by itself: on the test database the planner stayed with the index by expiry and its sort. The list names the index in its statement, as other bounded reads of the product do.
      Its second condition is always true and keeps the other statements of the product off it: without it, statistics taken on an empty table made the planner scan it for the search of conflicts, and the load test failed.
   3. `memory_ckpt_worktree` and `memory_ckpt_branch` go; no read of the product uses them.
4. **Reads and writes.**
   1. Every read and edit first finds the work of its worktree, then goes on by its id. The work of a worktree is the one that is not ended; were there several, one that holds something live comes first, then the one with the greatest revision. No path fails because there are several.
   2. An edit creates a work only when the worktree has none that is not ended, looked up in the same immediate transaction that inserts it. An expired work is started again under its own id, as a document is today.
   3. What deletes text (memory off, forget, retirement and correction of an item, clear, purge, prune) reaches every work in its reach, ended ones included. Ending exists only from 0051 on, but the reach is settled here.
   4. The purge plan keeps its shape, (worktree, revision). Two works of one worktree would be two lines.
   5. Texts, tool shapes, golden files, hook answers, routes, the event ids of summaries and the API level do not change.
5. **When something fails.**

   | Case | Result |
   | --- | --- |
   | The process ends or a statement fails before the commit | Schema 15 as it was, with the backup beside it; the updater puts the old executable back, as for every step. The cause is in `hook.log`. Known limit: each failed attempt leaves a copy, which the old version neither shows nor deletes; the next version that opens the database does |
   | It ends after the commit | Schema 16 is whole; the next start goes on |
   | The new daemon fails after the commit | The new executable stays and the update names the backup, as today. Going back means the backup, and loses what was written since |
   | Two processes open the old database | The second finds schema 16 under the lock, changes nothing and removes its own backup |
   | An older executable meets schema 16 | It refuses the database and writes nothing. An older relay is not touched by it: it never opens the database |
   | A database that a build of 0051 has used, opened by a build of this change | The schema is the same, so it opens. 4.1 chooses the work; ended works are neither shown nor edited, and go when they expire |
   | The clock jumps during the update | Nothing here reads a clock but the name of the backup, which already takes the later of two times |

6. **Contracts to change.** [storage](../../specs/storage.md#data-model): the tables, the indexes, one paragraph for schema 16, "per worktree" where a key is meant in [handoff documents](../../specs/storage.md#handoff-documents), and the sentences on `memory_ckpt_worktree` in the schema 10 paragraph and in [work order](../../specs/storage.md#work-order). [knowledge](../../specs/knowledge.md#the-handoff): the sentence on T4 becomes "From T4 the document a session starts with is rendered from its work, which stays in the handoff's own tables and is no item ([U273](../../specs/decisions.md#u273))". What the same file says of `work` as a kind of item follows it: [units](../../specs/knowledge.md#units), [lifetimes](../../specs/knowledge.md#lifetimes), [scope](../../specs/knowledge.md#scope) and the table of stages. [evaluation](../../specs/evaluation.md#scenarios), E5: "From T4 the same holds for every work of the project, ended ones included", since an entry that says a forgotten item in other words stays, as today.
7. **Checks.**
   1. Seen failing first: the plan of the list has no temporary sort, with and without a filter by kind, before and after `ANALYZE`; the plan of the hand-off mark has no scan of `session`; the plan of the binding of a tool call uses the process.
   2. Migration, from a filled schema 15 made by the product's own steps: documents, entries, revisions and events are equal value by value but for the key; the new ids are above every number given before; the next number is above them; an empty and an expired document; an event without a document; a worktree with Korean text. A stop before each statement leaves a database whose dump is equal to the one before. A fresh database and a migrated one have the same tables and indexes. The step from schema 1 passes.
   3. An executable of schema 15 refuses the migrated database and leaves its bytes as they were.
   4. Each index of 3 is used by the read it is for, looked at in the plan with the product's own statement.
   5. Guards, each shown to fail without its condition:

      | Guard | Condition removed |
      | --- | --- |
      | Two edits at once in an empty worktree give one work | The lookup inside the transaction |
      | A row lost or orphaned in the step rolls back | The comparison before the commit |
      | `next_seq` stands above every work's id | The raise |
      | Deleting a work unbinds its sessions and leaves the number on its turns | `ON DELETE SET NULL` on the session; no reference on the turn |
      | The event of an edit, and of one that changed nothing, names the work | The write of 1.4 |
      | One of `ended_ms` and `ended_by` alone is refused | The check of the table |
      | Memory off, forget, clear, purge and prune reach an ended work, set by hand in the test | The reach of 4.3, one by one |
      | With two works set by hand the newer is read and edited; a newer one that is empty is not, nor an ended one | The two orders and the filter of 4.1 |

   6. The golden files, the digest of the tool shapes and the API level are the same bytes and number.
   7. All tests, Clippy and the load tests, since the database and the write path change. No start path changes, so the breakaway tests and c8 are not due.
