# 0061 Finished works: Intent

A new session should go on from the handoff document of the work the user is on. On the owner's PC most starts now get a [list of works](../../specs/injection.md#works-beside-the-document) in the document's place: a start shows a document only when the session has a work or exactly one [work](../../specs/storage.md#handoff-documents) of the worktree is live, and works that are finished stay live beside the current one.

The owner chose this as the next change, before T3 ([U306](../../specs/decisions.md#u306)). It begins with an analysis that costs nothing:

- Why finished works stay live, and which of the known limits ([a work left](../../specs/summarizer-runs.md#a-work-left), [0057 spec](../0057-works-in-order/spec.md) 7) make up the most of it.
- How that and the list at a start depend on each other: whether a session that gets the list begins one more work.
- What each way to correct it would have changed on the works and starts on record.

The way to correct it is the owner's choice, made on the results: [U307](../../specs/decisions.md#u307), [spec](spec.md). Its audit and the code follow it.

Not in this change without the owner's word: a new instruction for the summarizer (its release needs a paid re-measurement, [evaluation](../../specs/evaluation.md)), any paid run, a release, the update of the owner's PC, a deletion of works on record, T3.
