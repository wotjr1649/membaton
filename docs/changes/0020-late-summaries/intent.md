# 0020 Late summaries: Intent

## Why now

[0019](../0019-parser-7-records/status.md) released parser 7, and a large backlog of sessions that had been blocked became due at once. The owner's observations of 2026-12-18 (counts and times stay in private evidence):

- Pending sessions were summarized oldest first, so sessions with recent work waited behind old ones, and work that had waited for days was summarized as if it were current.
- Every checkpoint was stamped with the time it was written. Work from days earlier showed as written that day, kept its retention from that day and, having the greatest `seq`, ranked as the newest checkpoint of its worktree over checkpoints whose work was newer. The wait time was lost.
- [Doctor](../../specs/distribution.md#doctor) counted sessions that the parser upgrade made eligible again as delayed and showed a retry time that no longer applied.
- Unfinished tasks that nobody ever picked up stay protected for good, so the open-task list only grows.
- The summarizer's instruction and output schema have no record of which text a given call used, and the field limits are written twice.

The owner paused automatic summaries (`summarizer.daily_calls` 0) until a fix is installed ([U220](../../specs/decisions.md#u220)).

## Outcome

- A checkpoint keeps the time its work happened apart from the time it was written. Display, retention and every "newest" judgement that decides what is injected or treated as the current state use the work time, then `seq`.
- Pending sessions run most recent work first, after owed samples and handoffs.
- Pending work of a session whose latest activity (last hook or transcript change) is older than a new setting (default 24 hours) is consumed without a call, never bypassing lineage exclusion; a session active within the limit runs normally. This amends [U103](../../specs/decisions.md#u103).
- Doctor's delayed count and next retry leave out sessions that are eligible again, and show the skipped waits in fixed words; the wait notice uses the same predicate.
- Every summarizer call records a digest of its instruction and output schema; a golden test pins both; the field limits have one source.
- An open task nobody selected, renamed, grouped or continued (as far as the records show, deliveries being kept 7 days) is closed automatically when its head has had no successor for a new setting (default 7 days), and ordinary retention resumes.

## Direction, not scope

[U221](../../specs/decisions.md#u221) records the direction of change 0021, which opens after the 0020 release: a deterministic per-turn digest from hook fields replaces transcript parsing as the summarizer's input. Nothing of it is built or specified here.

## Boundaries

- Not done: compressed catch-up, any mark on late rows, a share for old backlog, and a repair of checkpoints already written late (they keep the write time as their work time).
- No change to summary quality, the instruction's wording, the run bound, the hourly guard or the daily cap.
- No release, installation or paid evaluation run without the owner's separate approval ([U95](../../specs/decisions.md#u95)). After an installation the owner removes the temporary `summarizer.daily_calls` 0 setting; MemBaton does not edit settings.
- Real transcripts are read only by owner-approved structure-only checks whose results stay in private evidence. Tracked files carry no counts, versions, paths or session data.
