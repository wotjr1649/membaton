# 0041 Knowledge items by the summarizer: Intent

## Problem

- Knowledge lasts only when an agent decides to record it, and agents seldom do. What a session settled or found out at some cost lives for 30 days in one worktree's handoff document, if there, and then is gone.
- An item that a later conversation made wrong stays as it was unless an agent corrects it, so an old value is injected as a live decision.
- Every upgrade that changes the database format leaves a full copy for 30 days, and text the user has forgotten since stays readable in it ([U145](../../specs/decisions.md#u145)).

## Outcome

- The summary of a turn also stores the few claims a later session of the project needs, corrects the item a new value replaces instead of adding beside it, and stores nothing it was itself shown.
- A decision the user confirmed gives way only to the user's own words ([U257](../../specs/decisions.md#u257)). What a session's summaries stored goes when that session turns memory off ([U258](../../specs/decisions.md#u258)).
- One recovery copy exists after a format change, for seven days ([U256](../../specs/decisions.md#u256)).
- What each summary stored, corrected or refused is counted, so that the owner can set a cap after 14 days of use ([U243](../../specs/decisions.md#u243)).

The second change of stage T2 ([knowledge](../../specs/knowledge.md), [plan](../0032-general-memory/plan.md#stages-after-this-change)).

## Out of scope

- Search words for items that lack them, and the re-measurement of E1: the next change of T2.
- The cost report and the cap, 14 days after this is in use.
- `work` items and the handoff as a view of items (T4), allow-listed sources and personal items (T5).
- A change of what a session start shows. An unverified decision is injected as today.
- A setting that turns the items off. An empty backend list or memory off stops them with the summaries.
