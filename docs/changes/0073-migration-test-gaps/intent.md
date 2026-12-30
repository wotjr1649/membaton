# 0073 Migration test gaps: Intent

0069 looked through the tests of old schemas and named three things that none of them covers ([0069 spec](../0069-old-version-tests/spec.md) 3.5). The owner wants them covered ([U339](../../specs/decisions.md#u339)).

The outcome: a defect in the newest steps between schemas, which every user's database takes at an update, is caught by a test when it breaks the way back after a failure, the race of several openers, or the value given to old revisions.

Not in this change: product code, unless a new test finds a defect; tests that go; a release.
