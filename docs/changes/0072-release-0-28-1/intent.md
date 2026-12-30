# 0072 Release 0.28.1: Intent

- **Why.** [0070](../0070-sqlite-memory-statistics/status.md) and [0071](../0071-summarizer-defects/status.md) are on main and in no release. Installed copies can lose a paid summary when the daemon stops, attach a summary to a work on the word of a document that has changed, and leave out the notice that text went to another vendor.
- **What.** v0.28.1 is published with both catalogs pinned to it, and the owner's PC is updated to it ([U338](../../specs/decisions.md#u338)).
- **Not in it.** Any other change of behavior. What the owner chose to follow gets changes of its own: the test gaps of 0069, the other summarizer defects, a trial of a separate call for the user's rules.
