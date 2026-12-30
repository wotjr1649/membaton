# 0080 Codex summaries hold at 85 percent: Intent

Background summaries draw on the same Codex quota as the user's own work, and today MemBaton learns of a limit only by running into it, so a summary can take the last of it. The owner has settled that Codex summaries hold at 85 percent of its quota: the rest is left to the user's work, and summaries go to the next backend or wait ([U344](../../specs/decisions.md#u344)). Codex says how much is used before a call; Claude's token cannot read it, so `claude` goes over only at the limit, as today.

It also keeps most summaries from spending credits that the user has bought, which Codex uses by itself once a limit is reached.

A second, small thing from the use of 0.29.0: `membaton summarizer status` gives the age of the oldest waiting session, and a session whose turn still runs looks like a delay there ([0078](../0078-release-0-29-0/status.md)).

Not in this change: a setting for the share, a hold for another backend, a use of the quota of the user's other tools, a schema change, a paid call, a release.
