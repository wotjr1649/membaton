# 0069 Tests of old versions: Spec

No contract changes: every schema that [storage](../../specs/storage.md) names is still taken up to the present one.

1. **What is looked at.** The tests of the steps between schemas and of rows of old forms: 118 on main found by name and then read, and three more that upgrade a database under another name (in `eval.rs`, `works.rs` and `db.rs`), which stay. Some of the 118 only have such a name and test today's behaviour. The time of each is measured once with eight tests at a time; the numbers stay in private evidence. Together they take about a thirteenth of the summed time of all tests, so this change makes the tests fewer rather than the whole run much shorter.
2. **When a test goes.** A test, or a part of one, goes only when each of its assertions still fails in a named test that stays, for the same defect of the product code. In doubt it stays.
3. **What stays, as it is today.** This change takes none of it away and adds nothing.
   1. For each step from one schema to the next, the tests that its rows and values are kept or changed as [storage](../../specs/storage.md) says.
   2. One open from each of the schemas 1 to 11 with one backup and the columns and indexes of a new database; for 12 to 19 the test of each step, with a comparison of its own.
   3. The failures (starting from 4 on) and the races of simultaneous openers (from 5 to 14, not from each). They share the one transaction, but each starts from another form of the database.
   4. Every test of an old form of row that the product still meets.
   5. Not covered today either: a failure of the step from 19 to 20 in a real open, a race from 15 on, and the value that the step to 19 gives to old revisions. They are told to the owner, not mended here.
4. **Proof.** For each test that goes and each check that moves, the defect that it caught is planted in the product code, one at a time, and the test that stays is seen to fail; then the code is as before. The record of it is private evidence.
5. **The list** that 2 leaves, asked for in this form:
   1. *Deleted:* `db::a_fresh_database_is_schema_12_without_the_dropped_session_columns_and_index`. `db::schema_10_migrates_to_12_dropping_the_columns_and_index_and_keeping_the_kept_state` makes its shape check with the same helper and against a new database; `db::a_fresh_database_has_the_schema_11_turn_tables_the_legacy_column_and_their_indexes` holds the place of the column `legacy`. The version of a new database, here and in 3 and 4, and its missing backup are held by `db::a_fresh_database_has_the_schema_7_columns_and_indexes`.
   2. *Deleted:* `notices::a_schema_7_database_migrates_to_8_after_one_backup`, which is the seventh round of `db::every_earlier_schema_reaches_12_in_one_open_with_one_backup`.
   3. *Moved into another test:* `notices::a_fresh_database_is_schema_8_with_the_standing_and_notice_tables`, whose five exact table counts go to `db::a_fresh_database_has_the_schema_8_tables_columns_and_indexes`, before its first write.
   4. *Moved into another test:* `db::a_fresh_database_has_the_schema_10_columns_and_no_checkpoint_index_in_work_order`, whose type check of `prompt_sha` goes to `db::a_fresh_schema_11_summary_log_ends_with_the_nullable_dropped_turns_integer`, before its insert, and which has the place of that column already; `db::a_fresh_database_has_no_task_objects_and_neither_checkpoint_index_that_no_read_uses` holds the missing task table and the missing index.
   5. *Made smaller:* `db::every_earlier_schema_reaches_12_in_one_open_with_one_backup` compares its eleven rounds with one new database, in a folder of its own that has no backup, instead of eleven. Each round keeps its own folder, upgrade and count of backups.
   6. *Made smaller:* `db::memory_delta_is_one_partial_index_of_active_decisions_after_a_fresh_open_and_every_upgrade` gives its whole look at a new database to the test of 5 and keeps its ten upgrades and openings again; its name ends in `after_every_upgrade` from now on.
6. **Approval.** The owner gets the names, what each said, which test says it from now on and what is saved. Nothing is deleted before the answer.
7. **Support.** The owner is asked, apart from 6, whether databases of the oldest schemas are still taken up. A yes to an end would be a change of the product with its own spec.
