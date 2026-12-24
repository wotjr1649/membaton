# 0044 Handoff defects: Intent

## Problem

- A review of the product against current research and its own use (2026-12-24, private evidence) found defects in the handoff that a user cannot see:
  - The summarizer's input tells the user's words from the agent's by a label at the start of a line only. A line in an answer or in pasted text that begins with `User:` reads like a prompt of the user, so text the agent read can end as something the user agreed to. [Research](https://arxiv.org/abs/2610.29869) reports this in agents whose input is built the same way. The recent turns shown to a session already indent such lines; this input does not.
  - A full section of the document drops its oldest entries. That includes `agreed`, what the user decided, and nothing tells anyone; which section lost entries is not recorded either.
  - A session that takes over is not told that the branch or commit changed since the document was written.
- A query in the singular misses the plural and the reverse, and items of a Korean talk are sometimes stored in English.
- The hosts keep a memory of their own that MemBaton's corrections do not reach, and no user document says so.

## Outcome

- Each of these is corrected or, for the last, explained, and the summarizer shows no regression against its declared marks.
- Doctor shows how much of the memory reaches sessions, as counts ([U267](../../specs/decisions.md#u267)).

## Out of scope

- One document for many sessions of a worktree: the next stage, T4, which the owner placed before T3 ([U263](../../specs/decisions.md#u263)).
- The handoff evaluation the owner approved ([U264](../../specs/decisions.md#u264)): its own change, after this one.
- Reading, changing or importing the memory of a host.
- The two costs of [U266](../../specs/decisions.md#u266): the next change.
