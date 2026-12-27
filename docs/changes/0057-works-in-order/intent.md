# 0057 Works in order: Intent

When several sessions use one worktree, their [works](../../specs/storage.md#handoff-documents) get mixed up: a summary ends, renames or empties a work that another session is still on, and that session is then moved to a third one.

The cause: a summary is an edit made from the past, by a session whose tie to the work may be only a default, and the program applies it as if the owner of the work made it now. It does not look at when the turns happened, at whether the session leads the work or only visits it, and it takes "done" for a fact although it is one session's claim.

- Waiting summaries run newest session first ([U220](../../specs/decisions.md#u220)). That was right for separate checkpoints; since [U234](../../specs/decisions.md#u234) they edit one document, and a late one overwrites what came after it.
- A new session is put on the only live work ([U268](../../specs/decisions.md#u268)) with every right over it, also a reviewer beside the session that does the work.

Knowledge items already refuse a correction from an older source ([items](../../specs/summarizer-runs.md#items)); documents do not. Other tools keep a record for each session and never edit a shared one, or let only the holder of a task close it. The owner chose to bring both ideas, order and standing, to the document ([U301](../../specs/decisions.md#u301)) and not to rebuild it from records of each session.

Not in this change: a model that says "done" too early for its own session, another instruction for the summarizer, a paid evaluation (asked for apart if wanted), T3.
