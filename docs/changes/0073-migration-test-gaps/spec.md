# 0073 Migration test gaps: Spec

No contract changes; the tests hold what [storage](../../specs/storage.md) says of the steps between schemas. All are in `tests/suite/db.rs`, on the databases of schemas 15 to 19 that its helpers make.

1. **A step that fails when the database is opened.** The step from 19 to 20 is stopped in a real open: a column that it adds last is there already, so what it did before has to go back. The open fails; the database is as it was, row for row and object for object, at its schema; the recovery copy stays; and once the cause is gone, the next open reaches the present schema. The steps from 17 to 18 and from 18 to 19 have no such test either (0069 did not name them); they are two more rows of the same test, each stopped at an object that is there already.
2. **Several openers at once.** Four openers of one database, from each of the schemas 15 to 19: every one succeeds, the database is at the present schema with the rows that it had, and one recovery copy of the old schema is left.
3. **The value for old revisions.** The step to 19 counts every revision that is there as one that wrote (`handoff_rev.wrote = 1`). The test of that step says so, with the number of revisions, which is not zero.
4. **Proof.** The tests pass on the code as it is, so each is seen to fail once for a planted defect of the product code, one at a time, and the code is then as before (private evidence): the failure of a step swallowed, and the steps before it kept, for 1; the spare copies not removed, for 2; the other default, for 3.
5. **Checks.** The `db::` tests and Clippy; then the whole `cargo test` once. Product code and helpers of other tests do not change, so no load, breakaway or host check. No paid call.
