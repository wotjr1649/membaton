# 0022 Turn digest: Intent

## Problem

The summarizer reads its input from the host transcripts. Every record kind a host adds stops summaries until MemBaton learns it (0019 and 0021 were such fixes), and a session that waits past `summarizer.skip_after` loses its pending work. Intermediate assistant text and tool lines make the input large and mostly restate what the repository and git already hold.

## Outcome

- The summarizer input is a per-turn digest built from hook fields: the typed user prompt (UserPromptSubmit `prompt`), the final answer (Stop `last_assistant_message`) and the git facts. It is redacted at capture, held in the database only until summarized, then deleted ([U221](../../specs/decisions.md#u221), [U223](../../specs/decisions.md#u223), [U226](../../specs/decisions.md#u226)).
- A new transcript record kind no longer stops summaries; the transcript is read only for lineage exclusion and the structure-only turn-end check.
- Waits older than checkpoint retention are dropped per turn; `summarizer.skip_after` and the open-turn size trigger are removed.
- A malformed answer is retried once, then skipped and counted.

## Boundaries

- No new hook, no failed-command input, no raw text stored, no new destructive command.
- Pending work captured before 0022 is consumed without a call at the first look under 0022 (lineage still judged); the release updates when doctor's pending count is at its floor.
- 0023 keeps: removal of `summarizer.daily_calls`, `session_calls_per_hour` and `open_turn_cap_percent`, the fixed breaker backoff, the reduction of session state columns and wait notices, removal of the unused transcript-input code, the flaky tests and the `due()` memoization ([U224](../../specs/decisions.md#u224), [U225](../../specs/decisions.md#u225)).
- Release only on the owner's word ([U95](../../specs/decisions.md#u95)).
- Real transcripts and the user's database are not read for this change; tracked files carry no counts, versions, paths or session data.
