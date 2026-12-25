# 0051 Several works in one worktree: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`; evidence in ignored `artifacts/0051/`. 0050 is built; this change opens next.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan | Independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product code |
| P1 | Spec 1 to 4 and 11 with their contracts: binding, start, prompt, `handoff_edit` | Tests seen failing first; guards shown to fail without their condition; affected tests |
| P2 | Spec 6, 9 and 10: ends, restores, privacy, command line | The same |
| P3 | Spec 5, 7 and 8: the summarizer and its instruction | The same; the golden files read line by line in the review of this step |
| P4 | Spec 15.2, 15.6 and 15.8, one review of the whole change by two views, one of them on privacy and mixing | ACCEPT; pushed and closed |
| Later | The paid cases, E10 and E11, as a change of their own | The owner approves runs and marks first. No release before the summarizer's cases have passed ([U265](../../specs/decisions.md#u265)) |

- Between P1 and P3 a summary still takes every group for its session's work. Nothing is released in between.
- P3 can be judged alone: P1 and P2 change no byte of the instruction.
