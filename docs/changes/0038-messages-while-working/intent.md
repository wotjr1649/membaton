# 0038 Messages typed while the agent works: Intent

## Problem

- What the user types while the agent works never reaches the summarizer. Both hosts send the message to the prompt hook at once, under the identity of the turn that is running ([hosts](../../specs/hosts.md#turn-fields)), and [capture](../../specs/summarizer-runs.md#capture) takes a known identity for the same prompt delivered again and drops it. This was seen on both hosts with test sessions, and the owner's transcripts hold several hundred such messages.
- So a correction or a decision made in the middle of a task is missing from the handoff document, the recent turns and, later, the items the summarizer proposes. Finished or withdrawn work can stay in the document because the words that ended it were lost.
- On Claude Code a message taken up only after the running answer is answered under an identity that no prompt hook ever announced. That answer is dropped as well.

[0036](../0036-user-words/status.md) made such messages count as evidence for a quote. It reads the transcript, a different path, and does not mend this one.

## Outcome

- Every message the user types becomes a turn of its own in the order typed, and an answer stands with the newest message it covers. The same prompt delivered twice is still stored once. The [spec](spec.md) names the limits.
- The fix is released as 0.18.2 and installed on the owner's machine before stage T2 ([U252](../../specs/decisions.md#u252)).

## Out of scope

- What the summarizer does with its input: the handoff corrections and the items of stage T2.
- Reading transcripts for turns, and messages already lost.
