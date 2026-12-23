# 0039 Corrections in the handoff document: Status

- State: open; opened on 2026-12-23 as the first change of stage T2, on the owner's word ([U251](../../specs/decisions.md#u251), [U252](../../specs/decisions.md#u252)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the causes are confirmed in the code, by counts of the owner's use and, for the question tool, with a test session on Claude Code. The owner ruled what of questions and answers is captured and where it goes ([U253](../../specs/decisions.md#u253)). The independent spec audit ([U15](../../specs/decisions.md#u15)) is PASS in its third round; the first two were HOLD (4 major and 9 minor, then 1 major and 4 minor), all taken into the spec.
- P1: a goal can end and the prompt asks for corrections (spec 1 and 2), tests seen failing first. The approved paid run of 2026-12-23 ([U254](../../specs/decisions.md#u254)) **missed both marks**: 7 of 35 corrections missed (limit 3) and 2 wrong changes in 50 runs (limit 1). The old prompt missed 19 and made none. The prompt was corrected against the failed cases; that text has not run with a real model yet. Tests and Clippy pass; the step review is ACCEPT.
- P2: answers of Claude's question tool are captured with a hook of their own (spec 3), tests seen failing first. Tests and Clippy pass; the step review is ACCEPT (2 minor, fixed).
- P3: the full, load and breakaway tests, Clippy, c8 for both hosts and the live check on Claude Code pass. The breakaway script ran two release-only measurements in a debug build, where they fail or may fail; it now leaves them out as it does the Korean one.
- P4: the review of the whole change is ACCEPT (3 minor, taken).
- Next: the owner's word on the further paid run and on a release.
