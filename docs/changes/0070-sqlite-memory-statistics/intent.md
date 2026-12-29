# 0070 SQLite without memory statistics: Intent

The tests of old versions were not what makes the test run long ([0069 status](../0069-old-version-tests/status.md)): tests that make a database at the same time in one process hold each other up. One cause is found. SQLite counts the memory that it uses under one lock for the whole process, and every connection takes that lock at each allocation. MemBaton reads none of these counts, and SQLite's own list of recommended [compile-time options](https://www.sqlite.org/compile.html) turns them off.

The outcome: SQLite is built without them, in tests and in the product alike, and the whole test run is shorter ([U334](../../specs/decisions.md#u334)).

- What MemBaton stores, answers and shows stays as it is.
- The product is built as it is tested: no setting for tests alone.

Not in this change: other causes of slow tests, running the tests in several processes, other options of SQLite, a release.
