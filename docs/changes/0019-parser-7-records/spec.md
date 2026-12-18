# 0019 Parser 7 records: Spec

This amends [transcript](../../specs/transcript.md) (Claude and Codex bookkeeping records, web search extensions, parser version), the position rules of [summarizer runs](../../specs/summarizer-runs.md#what-a-run-changes) and the Claude lineage rule of [session exclusion](../../specs/scope-session.md#session-exclusion), under [U103](../../specs/decisions.md#u103), [U115](../../specs/decisions.md#u115), [U120](../../specs/decisions.md#u120), [U213](../../specs/decisions.md#u213), [U217](../../specs/decisions.md#u217) and [U218](../../specs/decisions.md#u218). Earlier rules hold unless replaced here. The exact-field, unique-key and opaque-data rules of the [Claude](../../specs/transcript.md#claude-bookkeeping-records) and [Codex](../../specs/transcript.md#codex-bookkeeping-records) bookkeeping sections apply to every record below: each listed field is required unless marked `?`, extra, missing or ill-typed fields make the record unknown, and a key repeated at the line level beside a new discriminator makes it ambiguous, whatever the spelling or order. For the records below the checked structural levels are the line, each `sessions` element and `backup`: a key repeated at any of them makes the record unknown, with or without a new discriminator, whatever the spelling or order (the line scan learns repeats at those levels, not only at the line, `payload`, `item` and `action`). [Plan](plan.md) names the verification for each section.

## 1. Scope and evidence

Parser 7 adds exactly: Claude `derived-from` (section 2), `call-started` (section 3) and `file-history-delta` (section 4), and two Codex web search action forms (section 6). Nothing joins `CLAUDE_LEFT` or any list by name alone. Every other unknown type, field, discriminator or variant keeps blocking the whole record.

The shapes were verified by the owner-approved read-only structure-only checks of [U218](../../specs/decisions.md#u218): field names, value kinds and fixed tag vocabularies of the blocked lines, no value. Their results are private; only field names, types and tag vocabularies appear here as contract values. The Claude writer is undocumented, so the rules are safety rules (exact shape, fail closed), not claims about meaning.

## 2. Claude `derived-from`

| Field | Rule |
| --- | --- |
| `type` | `derived-from` |
| `sessionId` | Nonempty string equal to the session being read |
| `v` | Integer `1` |
| `sessions` | Nonempty array, any length, of objects with exactly `type` equal to `claude_code_session`, nonblank string `id` and `via` equal to `clear` or `compact` |

The record is consumed whole: no text, files, quotes, conflict evidence, call or output. Its ids and `via` values are never logged, rendered, injected or stored; they are used only for section 5. Another value of `v` or `via`, an extra element field, a key repeated in an element or an empty array makes it unknown.

## 3. Claude `call-started`

Exactly: `type` equal to `call-started`; `sessionId` as in section 2; strings `timestamp`, `toolUseId`, `name`, `promptUuid`, `lastRowUuid`; object `input`.

`input` is checked as an object only: its keys and values are never read, summarized, quoted, rendered, hashed or logged, and an error path reports a fixed code only. The record is consumed whole and adds no tool line, file or failure text. A tool use is still judged only through its ordinary [assistant `tool_use` and `tool_result` blocks](../../specs/transcript.md#claude); an equal `toolUseId` or `name` never changes how they are read.

## 4. Claude `file-history-delta`

The host's file-backup bookkeeping. `file-history-snapshot` is skipped by name in `CLAUDE_LEFT` with no shape check; the delta is safe to skip under a strict shape, which is stricter than that precedent, and the snapshot rule stays unchanged. Exactly: `type` equal to `file-history-delta`; strings `messageId`, `snapshotMessageId`, `trackingPath`, `timestamp`; object `backup` with exactly `backupFileName` (string or null), unsigned integer `version`, strings `backupTime` and `realParentDir`, no key repeated in it. The record has no `sessionId`, so no owner check is possible and a `sessionId` field makes it unknown. It is accepted by shape alone because it is consumed without output. `trackingPath` and `realParentDir` are paths of the user's files: never read, never a modified file or evidence, never logged. The null `backupFileName` is the only value seen; a string is allowed as the natural other form and is as opaque.

## 5. Lineage and exclusion ([U218](../../specs/decisions.md#u218))

This replaces, for Claude only, the [U120](../../specs/decisions.md#u120) rule that no later record proves lineage; Codex's `forked_from_id` rule and the rule for every other record or text are unchanged.

- A `derived-from` that passes section 2 proves that its session continues the listed sessions. If any listed id is an excluded Claude session (the stored digest marker, else the local marker, never a query of the other session), this session is excluded at once for the rest of its life, whatever the `via`. Exclusion is one-way and its [boundary](../../specs/scope-session.md#session-exclusion) applies: cancel pending, retry and open-turn state, read no further text, call nothing and write nothing. A deliberate `/clear` after a memory-off session therefore stays off.
- Both readers of the transcript apply the judgment. The summarizer pass judges it before any call from this session, in the pass that meets the record and before the record is consumed. The [quote evidence reader](../../specs/transcript.md#typed-user-text) applies it when its window holds such a record for this session: a listed excluded id gives no evidence and switches the session off, and an unreadable marker gives no evidence; both report an existing fixed evidence code (no new code, no id). When a marker cannot be looked at, nothing is sent, the summarizer's record stays unconsumed (as for an unsure state) and it is judged again later.
- The exclusion is silent: it gives no acknowledgement, like the inheritance of a Codex copy.
- Lookups are bounded: a very long `sessions` list stays correct. Each element costs one digest lookup and at most one marker `stat`, and the database connection is not held across a `stat`.
- Ids are compared with markers only: never stored, logged or queried elsewhere. A record of another shape or session proves nothing and stays unknown. No other record, id or user text proves lineage.
- Limit, as for the other exclusion paths: what was served, dispatched, quoted or written to memory before either reader met the record cannot be recalled, and a session whose file never holds the record is not covered.

## 6. Codex web search

The envelope and item of [web search extensions](../../specs/transcript.md#web-search-extensions) hold unchanged, including `query` as a string that may be empty and `results` as an array of opaque values (their elements are never examined). The blocked lines used two action forms that parser 6 rejected. Replace the action table by:

| Action type | Fields alongside `type` |
| --- | --- |
| `openPage` | string `url` |
| `findInPage` | `url` a nonblank string or null, nonblank string `pattern` |
| `search` | `query` string or null and `queries` array of strings or null, at least one nonblank query across the two |
| `other` | none |

All listed keys are required, an `other` action carries only `type`, and any other action stays unknown ([host source](https://github.com/openai/codex/blob/main/codex-rs/ext/items/src/web_search.rs) declares more optional fields than were ever observed; none is added). Search `query`, action values and `results` stay out of summaries, quotes, logs, files and conflict evidence, and the original `WebSearch` item keeps its [ordinary rules](../../specs/transcript.md#codex). No other Codex kind is added by this change.

## 7. Parser version, re-judging, notices

- `PARSER` becomes 7, so a position blocked at parser 6 is read again at once, whatever its retry deadline ([runs](../../specs/summarizer-runs.md#what-a-run-changes)). Every reader that classifies a line (the summarizer's unknown-run count, its classification and the excerpt reader) receives the session id and the same rules. Sessions with an exclusion, a hold, a missing source or a retry for another reason are judged as before; an excluded session's transcript is never read by the re-judging.
- The re-read starts at the stored position and item. Eligible input before the next unknown record is processed exactly once and never replayed; consecutive records of these kinds are consumed in one pass; the position stops at the next unsupported line. A copied or mid-conversation session keeps its [restart at the end of its file](../../specs/summarizer-runs.md#what-a-run-changes).
- Notices follow [summary wait notices](../../specs/delivery.md#summary-wait-notices): a recheck of the same blocker keeps its episode and acknowledgement and shows nothing new, also across a restart; a session that moves on to a new blocker is told once; one that reaches the end ends its wait without a notice. The upgrade adds no notice kind and no recovery count.
- Doctor and logs keep fixed reason codes only: no id, session, tool name, input, path, query or lineage.
- Stored excerpt ranges of parser 6 stay valid under parser 7: the excerpt claim accepts a range stored under parser 6 as well as under the current parser (it required the current version). Parser 7 only consumes records that parser 6 never consumed, so no parser 6 range covers one: no earlier range yields more or different text, and a line parser 7 newly finds ambiguous makes its range give nothing. Ranges of parsers before 6 keep the rule they had. [Storage](../../specs/storage.md) schema and retention are unchanged.
- The upgrade can make every re-judged session due in one pass. The backlog drains under the existing daily cap, session limits and call guards, with no burst beyond them.

## 8. Skipped versus failing closed

| Case | Result |
| --- | --- |
| Whole valid record of sections 2 to 4 or a Codex action of section 6 | Consumed without output |
| `derived-from` or `call-started` with a wrong, empty or missing `sessionId` (another session's copy) | Unknown at that line |
| `file-history-delta` with a `sessionId` | Unknown |
| Missing, extra, ill-typed or repeated field, a key repeated at the line level, in a `sessions` element or in `backup`, any repeated key beside a new discriminator | Unknown |
| `v` other than 1, `via` other than `clear` or `compact`, empty or non-object `sessions`, `input` or `backup` not an object | Unknown |
| A Claude record in a Codex file and the reverse | Unknown |
| Partial last line, malformed JSON, over-limit line | As today: waits for the complete line or blocks |
| Listed id of an excluded Claude session | Session excluded without acknowledgement, by either reader (section 5) |
| Window holding such a record but an unreadable marker | No evidence, nothing sent |
| Excluded or copied session | No read |
| Any other unknown type, kind or action | Unknown, whole record |

## 9. Synthetic tests

Use synthetic transcripts with inert marker strings in every opaque value. The matrix in the [plan](plan.md#p1-claude-records-and-parser-7) covers each row above, dialogue before, between and after the records processed exactly once, positions at consecutive records and at the next unsupported line, restart and reopened parser 6 blocks, wait-notice identity, exclusion by lineage, excluded and copied sessions, and the absence of every marker from model input, logs, database columns, notices and doctor output.

## 10. Rulings

[U218](../../specs/decisions.md#u218) settles the lineage question (inheritance through a strictly shaped `derived-from`) and approved the two structure-only checks, which are done. No P0 question remains open. A shape outside sections 2 to 6, found later, needs its own amendment and audit.
