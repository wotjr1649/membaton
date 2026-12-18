# 0019 Parser 7 records: Intent

## Why now

[0017](../0017-memory-retention/status.md) closed with parser 6. After release, sessions still stop with `format_unknown` ([U103](../../specs/decisions.md#u103), [U115](../../specs/decisions.md#u115), [U213](../../specs/decisions.md#u213)), and the summary-wait notice tells their users that summaries are delayed by transcript records MemBaton does not recognize. Owner-approved structure-only checks of the blocked lines ([U218](../../specs/decisions.md#u218); results private) found:

- Claude `derived-from`: the lineage record of a session continued from earlier ones after a clear or compaction.
- Claude `call-started`, whose `input` object is the raw tool input.
- Claude `file-history-delta`: file backup bookkeeping without a session id.
- Codex: every blocked session holds a completed web search whose action is a form parser 6 does not accept.

## Outcome

- A session blocked only by these records resumes at once after the parser upgrade, processes the real dialogue after them exactly once and stops again only at a record that is still unknown.
- A Claude session that continues an excluded session is itself excluded, so parser 7 cannot newly summarize an excluded conversation's continuation ([U218](../../specs/decisions.md#u218), amending [U120](../../specs/decisions.md#u120)).
- No notice is repeated for the same wait, and a new blocker is told once.
- Tool input, search queries and results, backup paths and lineage ids never reach a summary, quote, log or notice.

## Boundaries

- A record is never allowed by name alone: every shape has exact fields, types, owner where one exists, unique keys and allowed values, and anything else stays blocked, as in [U115](../../specs/decisions.md#u115).
- No claim that every blocked session recovers; other unknown kinds stay unknown and are reported by fixed code only.
- No transcript spool, new backend, change to summary quality, retention or settings. No release, installation or paid evaluation run without separate approval ([U95](../../specs/decisions.md#u95)).
- Real transcripts are read only by owner-approved structure-only checks whose results stay in ignored `artifacts/0019/`. Tracked files carry no counts, versions, paths or session data.
