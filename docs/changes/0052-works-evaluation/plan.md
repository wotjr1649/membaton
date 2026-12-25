# 0052 Evaluation of several works: Plan

Follow [process](../../specs/process.md). 0051 is closed and not released; its paid cases are run here. Evidence, versions, times and the declaration stay in ignored `artifacts/0052/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan; the changed rules of [evaluation](../../specs/evaluation.md) (spec 8). The owner approved runs, caps and stops ([U275](../../specs/decisions.md#u275)) | Independent [U15](../../specs/decisions.md#u15) audit PASS in [status](status.md) |
| P1 | Case runner and case files (spec 2); harness with E10 (spec 5) | Self-checks seen failing first; right and wrong stubs on 0051's build, wrong ones marked in every run; E10 and E11 once with fake hosts on that build; patterns tried on another author's wordings (spec 1.5); review ACCEPT, committed |
| P2 | Drafts on development cases; the instruction frozen | When its text changed: golden files read line by line, the affected tests and Clippy, review ACCEPT, a new build |
| P3 | The last release on the four limit cases, then the declaration with hashes and the judged runs (spec 2) | Every mark met, else stop |
| P4 | Declaration of E10, then its runs (spec 3) | Every mark met, else stop |
| P5 | Declaration of E11, then its runs (spec 4) | Every mark met, else stop |
| P6 | Private report, marks in words and counts in status, contracts updated, homes removed with the owner's approval | Review ACCEPT, in which a second reader checks every judgment; closed |

- P1 reaches no provider.
- The last release answers the limit cases as a debug build of its tag, since only that takes a test home. Its database has one document for each worktree: the runner writes the case's one work into it by the columns that are there, the stub and the model answer in its own schema, and the judge reads that document as the work. The mark on typed rules is not judged there, since the old schema has no quote.
- The whole suite runs once, at the end of the change and before its push; until then the affected tests and Clippy ([U276](../../specs/decisions.md#u276)).
- P3 to P5 use one build, named by commit and hash. During a run nothing builds or changes the checkout, the plugin or the hosts.
- After a miss no later step starts before the owner has decided. A correction of the product is a change of its own.
