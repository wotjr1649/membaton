# 0021 Request blob: Intent

## Why now

[0020](../0020-late-summaries/status.md) was released as 0.14.0. Claude sessions held at parser 7 stop at an `api-request-blob` record, a copy of the request the host sends (its system or user text), which the parser has accepted since parser 2 only with a `message.content` block array. An owner-approved structure-only check ([U223](../../specs/decisions.md#u223); results private) found the blocking records carry string content: a system message with an `output_config` object, or a user message.

Under the [stale wait](../../specs/summarizer-runs.md#stale-wait) ([U220](../../specs/decisions.md#u220)) a blocked session idle past `summarizer.skip_after` (24 hours) has its pending work consumed without a summary, so a temporary parser block becomes a permanent loss. Until the fix is installed the owner keeps a local `skip_after` of 30 days.

## Outcome

- Parser 8 leaves out a Claude `api-request-blob` record by its top-level shape ([U224](../../specs/decisions.md#u224)), so a session blocked only by such records resumes at once after the upgrade, summarizes the dialogue after them exactly once and stops again only at a record that is still unknown.
- `summarizer.skip_after` defaults to 30 days, equal by default to checkpoint retention, so a block no longer turns into a loss within a day. Change 0022 removes the setting ([U224](../../specs/decisions.md#u224)).
- The request copy never reaches a summary, quote, log, notice or doctor output.

## Boundaries

- No other record kind; every other unknown kind keeps blocking until 0022 ([U223](../../specs/decisions.md#u223)).
- No change to the stale-wait mechanics beyond the default, and no repair of sessions already skipped (their transcripts are untouched).
- No schema, start-path, evidence-code or backend change.
- Release as 0.14.1 only on the owner's word ([U95](../../specs/decisions.md#u95)); the owner gave it on condition of the whole-change review ACCEPT and passing checks.
- Real transcripts are read only by owner-approved structure-only checks whose results stay in ignored `artifacts/`. Tracked files carry no counts, versions, paths or session data.
