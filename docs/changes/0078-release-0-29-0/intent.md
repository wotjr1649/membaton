# 0078 Release 0.29.0: Intent

- **Why.** [0074](../0074-summarizer-defects-2/status.md) and [0077](../0077-backend-states/status.md) are on main and in no release. Installed copies can lose the stop of a backend and call it again, go on to a paid backend with an outcome that does not hold, and tell the user that summaries continue with a backend that is itself held back.
- **What.** v0.29.0 is published with both catalogs pinned to it, and the owner's PC is updated to it ([U345](../../specs/decisions.md#u345)).
- **Not in it.** Any other change of behavior. The monthly cap of an API and the hold of Codex at 85 percent ([U344](../../specs/decisions.md#u344)) get changes of their own. The answer that [U346](../../specs/decisions.md#u346) asks for, whether an API tells what was spent and what is left, is given to the owner before the change of the cap.
