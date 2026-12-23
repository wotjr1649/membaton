# 0036 The user's words and Claude's new records: Spec

Rulings of 2026-12-23, recorded as U247 to U249 (section 8): the user's words include queued messages and the question tool's answers; a lineage record of any shape is judged by the ids it holds; the order of U144 ends and claude-mem stays on until T5; this change also cleans up the documents. No schema, setting or dependency changes. The shapes below were verified by the approved structure-only looks; the evidence is private.

## 1. Record shapes (parser 9)

| Claude record | Change |
| --- | --- |
| `data-flow-records` | Also object `delta?` |
| `derived-from` | An element of `sessions` also has string `started?`, and `via` is any nonblank string: no rule reads it ([Claude lineage](../../specs/scope-session.md#claude-lineage), "whatever `via`") |
| `session-owner` | New: exactly strings `accountUuid` and `organizationUuid` beside `type` and a nonempty `sessionId`. The values are never read, logged or stored |
| `data-flow-incomplete` | New: exactly integer `v` and array `codes`, never examined |

The two new kinds are consumed whole without output, like the other bookkeeping records, and count as known in the quote reader. Everything else about these records stays exact.

## 2. Lineage by id

Both readers judge every complete line of a Claude transcript that parses as an object whose `type` is `derived-from`.

1. A whole record of this session gives the ids of its `sessions`, as now.
2. Any other one (another shape, another session's record, a repeated key) gives every string value that stands in the line, at any depth and in every occurrence of a repeated key, that is a [valid session id](../../specs/scope-session.md) and not this session's own. Another session's `sessionId` is one of them: a transcript holding a copy of an excluded session's record continues that session.
3. Each distinct id is looked up as now: one digest lookup, then at most one marker `stat`, within a line of at most 8 MiB. An excluded one switches this session off for good. A marker that cannot be looked at holds the summarizer's scan and fails the quote with `unreadable`. Otherwise a record of item 2 is consumed as unknown, labelled `derived-from`, and stops nothing ([U223](../../specs/decisions.md#u223)).
4. No id is stored, logged or queried elsewhere, and no other record kind proves lineage.

"Whose `type` is" means any top-level occurrence of `type`, so a repeated one hides nothing.

Limits:

- A host that writes ids in another form escapes this, and doctor's warning (section 6) is what is left.
- Item 2 relies on a transcript holding `derived-from` records only of its own session and of sessions it continues, as every record observed did.
- A record read before the upgrade is met again only when the [source judgment](../../specs/summarizer-runs.md#source-judgment) reads that session from byte 0 (a conversation that began here and was not rebased); a call may come first.

## 3. Why a record was unknown

The log line becomes `format_unknown: a transcript record of kind <label> (<reason>) was consumed`. Labels keep their rules, except that a line of section 2 is always labelled `derived-from`, with the reason `repeated key` when it has one; `malformed`, `ambiguous` and `unnamed` have no reason.

- The reason is the parser's fixed code (`sessionId`, `type`, `content` and so on).
- For a kind whose exact fields the parser lists, `record` is replaced by the first misfit in the order of that list: `missing <field>`, `field <field>` (another type or value) or `extra <name>`. `<field>` is a name from the parser's own list, with its path in a nested object (`sessions.via`).
- `<name>` is the first further member in the record's order. It is written only when it has 1 to 32 ASCII letters or underscores and [redaction](../../specs/network-auth.md) leaves it as it is; otherwise the reason is `extra` alone. It is a name of the host's format, as the label is. No value is ever logged.
- One line is written per session, label and reason. The stored digest covers both; a label without a reason keeps its present digest. A label logged before the upgrade is therefore logged once more, with its reason, when its record is judged again.

## 4. What counts as the user's words (Claude)

A quote may stand in four places. Each text passes the present checks (host tags, injected blocks, redaction, length, normalization), and the flags and `sessionId` of every record used are checked as for a `user` record.

| Source | Record | Strong |
| --- | --- | --- |
| A typed message | As now | As now |
| A message typed while the agent works | `attachment` whose `attachment` has `type` `queued_command`, `commandMode` `prompt`, `origin.kind` `human`, `humanTurn` true and no true `isMeta`; the text is `prompt`, a string or blocks under the rules of a user message | As a typed message |
| The user's own text in an answer | An answer (below) to a question without `multiSelect` that equals none of its option labels. To a `multiSelect` question the host joins labels and own text into one string, which cannot be told apart, so that is a chosen answer | As a typed message |
| A chosen answer | Any other answer | Never |

- **An answer** is a string member of `toolUseResult.answers` in a `user` record that meets all of these; else the record gives nothing:
  - its content holds one `tool_result`, not an error, and that names a `tool_use` block called exactly `AskUserQuestion` in an earlier `assistant` record of the same session;
  - the `input` of that call has no `answers`, since a caller could have filled them in;
  - `permissionDecision` has `decision` `accept` and `source` `user_temporary`: the host says a person answered;
  - the member's key is the text of a question in that `input`. The labels and `multiSelect` are read from there, never from the result.
- Each answer is an input of its own: its length and digest are those of the answer string. A queued `prompt` is one input, as a user message is.
- Questions, headers, option descriptions, `annotations` and the `tool_result` text are never evidence. Neither is the result of any other tool, also when it has the same members.
- A chosen answer is a verified quote that is never strong. It verifies and renews an item and serves a change, demotion, reversal, forget or conflict as [storage](../../specs/storage.md#standing-decisions) allows any verified quote. It makes nothing standing and is no repeat evidence: `standing: true` with it ends as a weak quote does today (`weak_source`), a `preference` included. It does not restore a retired standing decision either, since that makes one standing: the write is refused and changes nothing. The rejection names `weak_source` and says that a chosen option does not restore a standing decision and that words the user typed do. Other weak quotes keep what they may do today.
- *Typed user text*, for a project name typed by the user (T3), means the first three rows.
- Only what is listed decides. Other members of these records are not examined, among them `isVirtual`, `madeBy`, `turnCompanion`, `typed` and a block's `caller`: calls made from inside another tool carry them.

What this rests on, named in the contract as an accepted residual:

- Observed: `accept` with `user_temporary` means a person answered; `origin.kind` `human` with `humanTurn` marks the user's words; `prompt` holds them. Assumed, not observed: answers the calling agent fills in show in the recorded `input`. A hook (from any settings, plugin or skill) or an SDK permission callback can supply the answers without asking. They do not show in the recorded `input`; only the `user_temporary` source keeps them out, which was not observed for them. A host change could pass other text as the user's. Such a hook or program already runs with the user's rights.
- Text another program types into the host's input, such as a terminal multiplexer, cannot be told from the user's typing, for typed and queued messages alike.

## 5. How far a quote is looked for

- The whole transcript is read forward on one handle, from its start to the last LF present when it was opened. Of a file over 256 MiB only the last 256 MiB are read, less a partial first line. A line over 8 MiB gives nothing. Kept from one part to the next are only the distinct lineage ids, the best match so far with its input, the question tool's calls not yet answered and what Codex attribution needs.
- All lineage records read are judged together before any evidence counts. The newest strong match is preferred, else the newest match that is not a chosen answer, else the newest chosen answer.
- Codex attribution and origin rules are unchanged and now see the whole file. The checks of the path, the handle, a file that got shorter and the write transaction stay.
- A release build answers a quote on a 256 MiB transcript within 5 s on an otherwise idle machine, measured once.

## 6. Doctor and tool text

- The warning counts entries "one per session, label and reason". When one is of kind `derived-from`, it adds: "A session that continues one with memory off may have stayed on." Doctor still prints no label.
- The parameter text of `user_quote` asks for the exact characters the user typed or chose, still without asking the user for them, inside the [fixed cost](../../specs/mcp-tools.md).

## 7. Contracts

| File | Edit |
| --- | --- |
| `transcript.md` | Parser 9 and the table rows of section 1; the reason of section 3 in Unknown records; Typed user text by sections 4 and 5, the residual included; the note on `derived-from` of another session |
| `scope-session.md` (Claude lineage), `summarizer-runs.md` (Lineage scan) | Section 2; "a record of another shape proves nothing" goes |
| `storage.md` (Standing decisions: Evidence, Standing topic), `knowledge.md` (State and verification), `mcp-tools.md` | A chosen answer verifies, is never strong and restores no standing decision; the text of `user_quote` |
| `knowledge.md` (Scope), `evaluation.md` (E6) | For a project name, "a tool result" becomes "a tool result other than [typed user text](../../specs/transcript.md#typed-user-text)" |
| `distribution.md` (Doctor) | The unit of the count and the added sentence |

## 8. Documents

New lines in `decisions.md`:

- U247: The user's words are what they typed, a message sent while the agent works and their own text answering a single-choice question of the host's question tool included. An option they chose there, or any answer to a multiple-choice question, verifies, renews, changes and removes an item but never makes or restores a standing one. Any other tool's output still proves nothing. Amends U100 and U242.
- U248: A Claude `derived-from` record of any shape excludes its session when it holds an excluded session's id; one that holds none stops nothing, and doctor warns. Amends U218.
- U249: The order of U144 (all claude-mem wins before general features) has ended. claude-mem stays on beside MemBaton until T5 compares the two; until then findings from real use carry its influence. The change that runs T5 declares arms and conditions first. Amends U12 and U144, supersedes U74.

| Line | Edit |
| --- | --- |
| U100, U218, U242 | Name the amending id where their text changes |
| U12, D12 | "until 0006's comparison" becomes "until T5 compares the two (U249)"; the criteria for replacing it are named without M6 |
| U117, U144 | The 30 wins stay the condition of a superiority claim; the order is removed (U249) |
| U74 | To Superseded by U249: 0006 was never opened; corrections came with the core, the comparison is T5's |
| U121 | "a target of 180 or less" becomes the limit in force, at most 300, by link to [mcp-tools](../../specs/mcp-tools.md) |
| U145 | General development has resumed (U238), so the policy is due and still open; nothing authorizes deleting existing copies |
| U64 | Keying by origin URL stays undecided; it no longer waits for 0006 |
| U93, U45, U60 | Validation and per-item origin came with T1 (0034); the rest of U39 and U45 stays undecided; the order lives in [0032's plan](../0032-general-memory/plan.md#stages-after-this-change) |
| U72, U75 | Links to [knowledge](../../specs/knowledge.md); the rule stays |
| U237, U245 | What 0033 did is done; the rest is named with its stage: corrections at T2, the switch scenario as E10 at T4 |
| Open judgments | Unmarked targets are declared before the run that judges them, as [evaluation](../../specs/evaluation.md) says, not after 0006 |

`evaluation.md` gains one bullet: T5 compares MemBaton and claude-mem (U249); the change that runs it declares arms, conditions, scenarios and marks first. `overview.md`: "M6 compares MemBaton with the same method" names T5 instead. `search.md`: "real memory is measured separately (0006)" becomes "real memory was not measured". `storage.md`: the open order's step 4 says "below 14", and a new database starts at schema 14. `distribution.md` (Release): the attestation command also has `--source-digest <commit A>`. No rule changes but U247 to U249.

## 9. Tests

Synthetic transcripts with marker strings, written first and seen to fail on the old code where they show a defect:

- **Shapes.** Each form of section 1 is consumed without a log line; one missing, one ill-typed and one extra member each stay unknown. A Codex file holding them stays unknown.
- **Lineage, both readers.** An unknown `derived-from` (new member, `v` 2, `via` not a string, ids moved to another member, a repeated key with the id only in its first occurrence, a repeated `type`, another session's record, another session's record of an excluded session) with an excluded id excludes before any call, shows nothing at a start and gives no quote; with none it is consumed, labelled and the summary runs; with an unreadable marker it waits. This session's own id alone changes nothing. An excluded id in any other record kind changes nothing.
- **Reason.** Each form of section 3, a name of 33 letters, one with a digit, one redaction changes; two reasons of one kind in one session give two lines, a repeat and a restart none; a label stored by the old digest is logged once more. No marker reaches the log, the database or doctor. Doctor adds its sentence for `derived-from`, a repeated key included, and for no other kind.
- **Words.** Each source verifies with its strength. No evidence from: a queued notification, a queued peer message, `humanTurn` absent, `isMeta` true, a side chain, another session's record; an answer whose call is another tool's, missing, of another session or carries `answers`; another `source` or `decision`; an error; two `tool_result` blocks; an answer before its call; a key that is no question; a description, a header, a note; an MCP result with the same members. Labels and `multiSelect` that differ between the result's `questions` and the call follow the call. The observed virtual shapes (`isVirtual`, `madeBy`, `turnCompanion`, `caller`) verify like the plain ones. Two answers in one record are two inputs, and one over the length limit is weak. A chosen answer renews an ordinary item, retires a standing one with its pair, never promotes, alone or as a repeat, and does not restore a retired standing decision, with the rejection's text checked; own text promotes and restores. A quote that matches a chosen answer and an older weak typed message restores.
- **Reach.** Words before the last 8 MiB verify, with the call and its answer in different parts; a line over 8 MiB between them hides neither; beyond 256 MiB nothing; an excluded lineage anywhere in what is read refuses the quote, also one that stands after the words. A Codex input before the last 8 MiB verifies, and one of another conversation still does not.

Assertions that state the old rule change, each named in the step report with its reason; the known ones are the parser's version and the shape matrix of `p1_` in `tests/suite/summarizer.rs`, with its cases of another session's record and of `v` 2; the repeated discriminator and the log lines of `tests/suite/digest.rs`; the lineage windows, the 8 MiB window and the two Codex cases beside it in `tests/suite/evidence.rs`; and the doctor lines that say "one per session and label".
