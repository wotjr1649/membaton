# 0069 Tests of old versions: Spec

No contract changes: every schema that [storage](../../specs/storage.md) names is still taken up to the present one.

1. **What is looked at.** The tests of the steps between schemas and of rows of old forms, found by name and then read: 118 on main. The time of each is measured once with eight tests at a time; the numbers stay in private evidence. Together they take about a thirteenth of the summed time of all tests, so this change makes the tests fewer rather than the whole run much shorter.
2. **When a test goes.** A test, or a part of one, goes only when each of its assertions still fails in a named test that stays, for the same defect of the product code. In doubt it stays.
3. **What always stays.**
   1. For each step from one schema to the next, a test that its rows and values are kept or changed as [storage](../../specs/storage.md) says.
   2. One test that every older schema reaches the present one in one open, with one backup and the form of a new database.
   3. A failure and a race of simultaneous openers, each for the oldest and the newest way through the steps, and for each step that has a way to fail or to race of its own.
   4. Every test of an old form of row that the product still meets.
4. **Proof.** For each test that goes, the defect that it caught is planted in the product code, one at a time, and the test that stays is seen to fail; then the code is as before. The record of it is private evidence.
5. **The list** that 2 leaves, asked for in this form:
   1. *Deleted:* `db::a_fresh_database_is_schema_12_without_the_dropped_session_columns_and_index`, whose shape check `db::schema_10_migrates_to_12_dropping_the_columns_and_index_and_keeping_the_kept_state` makes with the same helper and against a new database, while `db::a_fresh_database_has_the_schema_7_columns_and_indexes` holds the version and the missing backup of a new one; and `notices::a_schema_7_database_migrates_to_8_after_one_backup`, which is the seventh round of `db::every_earlier_schema_reaches_12_in_one_open_with_one_backup`.
   2. *Made smaller:* `db::every_earlier_schema_reaches_12_in_one_open_with_one_backup` compares its eleven rounds with one new database instead of eleven; `db::memory_delta_is_one_partial_index_of_active_decisions_after_a_fresh_open_and_every_upgrade` hands its look at a new database to that one; `notices::a_fresh_database_is_schema_8_with_the_standing_and_notice_tables` becomes a part of `db::a_fresh_database_has_the_schema_8_tables_columns_and_indexes`.
   3. *Stays:* everything else. The tests of a failure or a race at one step share the one transaction, but each starts from another form of the database and says what its own step leaves behind.
6. **Approval.** The owner gets the names, what each said, which test says it from now on and what is saved. Nothing is deleted before the answer.
7. **Support.** The owner is asked, apart from 6, whether databases of the oldest schemas are still taken up. A yes to an end would be a change of the product with its own spec.
