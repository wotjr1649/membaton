# Transcript records

The [summarizer](summarizer-runs.md#capture) takes its text from hooks. Its transcript reads check [lineage](summarizer-runs.md#lineage-scan) and the [structure of the last turn](summarizer-runs.md#paths-and-closure). Delivery and [standing quotes](#typed-user-text) retain their own strict checks. Classify each complete line as a JSON object with a string `type`. An unknown discriminator, invalid required field or malformed sibling makes the record unknown. Exclusions contribute no text or file evidence. Never log or inject bookkeeping contents. [The parser](../../src/summarizer/transcript.rs) defines the shapes below. The parser version is 9. It covers the Claude mode and Codex web search records ([U115](decisions.md#u115)), two further Codex records ([U213](decisions.md#u213)), three Claude records and two Codex web search actions ([U217](decisions.md#u217), [U218](decisions.md#u218)), the Claude `api-request-blob` in any message shape ([U224](decisions.md#u224)) and the Claude `session-owner` and `data-flow-incomplete` records with the optional members of `data-flow-records` and `derived-from`.

## Unknown records

The [lineage scan](summarizer-runs.md#lineage-scan) consumes unknown, malformed and ambiguous complete records. They supply no text, and only a Claude `derived-from` record takes part in [lineage](scope-session.md#claude-lineage). Record `format_unknown` once per session, safe label and reason, as `format_unknown: a transcript record of kind <label> (<reason>) was consumed`. The log never contains a payload, a value, a path or an id.

1. An empty complete line, any other line that is not one complete object or a line lacking a required string discriminator gets `malformed`. Repeated discriminators get `ambiguous`.
2. Use `type` for Claude and `type:payload_type` for Codex, joining the outer and payload `type` values.
3. Allow only `[A-Za-z0-9_.:-]{1,64}` unchanged by [redaction](network-auth.md), including the daemon token. Otherwise use `unnamed`. Use only the session, the resulting label and the reason for deduplication. Their digests in [storage](storage.md#data-model) (one of the session, one of the label with its reason) suppress repeats across restarts and are cleared with the session. Never store the raw unknown kind.
4. A Claude line that is a `derived-from` record is always labelled `derived-from`, with the reason `repeated key` when an object in it repeats a key ([U248](decisions.md#u248)). `malformed`, `ambiguous` and `unnamed` have no reason.
5. The reason is the parser's fixed code, such as `sessionId`, `type` or `content`. For a kind whose exact fields the parser lists, `record` is replaced by the first misfit in the order of that list: `missing <field>`, `field <field>` (another type or value) or `extra <name>`. `<field>` is a name from the parser's list, with its path in a nested object (`sessions.via`). `<name>` is the first further member in the record's order, written only when it has 1 to 32 ASCII letters or underscores and [redaction](network-auth.md) leaves it as it is; otherwise the reason is `extra` alone.

## Ordinary messages

These are classification rules for transcript readers. Only the [hook digest](summarizer-runs.md#input) supplies the session part of a summary. In Codex message and tool-result arrays and Claude tool-result arrays, `text`, `Text`, `input_text` and `output_text` elements require string `text`. Exclude `image`, `localImage`, `input_image`, `output_image`, `skill`, `mention`, `document`, `thinking` and `redacted_thinking` only without a `text` field. Missing or null tool-result content gives no text.

### Claude

- Check side-chain, metadata, compact-summary and API-error flags on `user` and `assistant` messages as booleans or absent/null. Leave out side chains, metadata or compact-summary user records, API-error assistant records and the housekeeping types in `CLAUDE_LEFT`.
- Require `message.content` as a string or block array. Keep string `text` on text blocks. For assistant `tool_use` require a string name and object, absent or null input. For user `tool_result` check the optional boolean or null `is_error` and validate the string or array content. Keep failure text and require a string `filePath` on `toolUseResult` with `structuredPatch`. Skip ordinary thinking, redacted thinking, image and document blocks.
- Only in a user `tool_result.content` array, a [tool reference](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-search-tool) with exactly `type: "tool_reference"` and a nonblank string `tool_name` contributes no text. Validate all other elements as usual.

### Codex

- Require an object payload for `event_msg`, `response_item`, `session_meta`, `turn_context` and `compacted`. Only `event_msg` with `payload.type` equal to `item_completed` contributes content. The other four wrappers, the known events in `CODEX_EVENTS` and completed items in `CODEX_ITEMS_LEFT` are exclusions.
- Check `payload.item.type`. `UserMessage` and `AgentMessage` take a string or checked content array. `CommandExecution` takes `command` or `cmd` as a string or string array. If present and non-null, `exit_code` must be an integer and `status` and `aggregated_output` must be strings. Keep failure output for a nonzero exit or a failed status without a code.
- `FileChange` takes `changes` as an object keyed by path or an array with a string `path` per entry. `McpToolCall` requires string `server` and `tool`. Check optional non-null arguments and result as objects, `isError` as a boolean if non-null and content as for tool results. Keep error text.

## Typed user text

Use these checks for [standing-decision quotes](storage.md#standing-decisions) over MCP and for the [name of another project](#typed-project-name). Read the bound session’s normalized transcript path outside the connection. Recheck host, session, project, binding and path in the write transaction, or for a project's name on the connection that reads its items. A changed binding or failed read supplies no evidence. [Digest conflicts](summarizer-runs.md#output) use only the preserved spans that stay in a sent `User:` entry.

| Host | Typed user text | Strong evidence | Never |
| --- | --- | --- | --- |
| Claude | The first three sources [below](#the-users-words-for-claude), with validated flags and block shapes | `entrypoint` exactly `cli` on the matching record | Metadata, compact summaries, side chains, other attachments, messages whose `origin.kind` is another than `human`, [host envelopes](#host-envelopes) (even incomplete), other tool results, images, other non-user messages and request copies. SDK and print runs are weak |
| Codex | Completed `UserMessage` items of `event_msg` `item_completed`, typed text entries | First complete `session_meta` with a matching `payload.id` and `payload.originator` `codex-tui` or `Codex Desktop` | [Host envelopes](#host-envelopes), what the editor's context puts before the user's words, preambles, `response_item`, compaction, `HookPrompt`, ordinary message echoes, other items and block types. `codex_exec` is weak |

- Read the whole file forward on one handle, in complete UTF-8 lines from its start to the last LF present when it was opened. Of a file over 256 MiB only the last 256 MiB are read, less a partial first line, and a line over 8 MiB gives nothing. Kept from one line to the next are only the distinct lineage ids, the newest strong match, the newest other match after it and the newest chosen answer, each with its input, the question tool's calls not yet answered and what Codex attribution needs. Check Codex's first line separately, within its first 8 MiB. A missing, conflicting or unknown origin is weak. Every [`derived-from`](#claude-bookkeeping-records) record read, whatever its shape, is judged under [Claude lineage](scope-session.md#claude-lineage), all of them together before any evidence counts. A mismatched session id, copied history of another session, a file of a host-identified fork or a record with malformed siblings gives no evidence; unrecognized input is `format_unknown`.
- Typed spans are validated independently of summary rendering, on both hosts: host markers, injected memory and ambiguous or incomplete tags are no evidence, well-formed injected blocks and pasted wrappers are removed with the separated spans kept distinct, and all user text blocks of one input are counted together before any cutting. A pasted wrapper is what Claude Code writes around a longer paste, in a user message or a queued one: `<pasted_content id="X">`, the text and `</pasted_content id="X">`, X not empty and without `"`, `<`, `>` or a line break. It ends at the first closing tag with its own id, whatever stands inside. An unclosed one, one closed by another id only, an id that opens twice in one input, a stray closing tag or any other spelling of the tag makes the whole input ambiguous. Accepted residual: a paste that the host does not wrap cannot be told from typing.
- <a id="host-envelopes"></a>A host puts text of others into a user message, and only its tags tell it from typing: reminders, commands and their output, what an editor, a terminal or a browser shows or has selected, what another session, an agent or a channel wrote, and on Codex the answer to a question beside the agent's words for it. `HOST_TAGS` in `src/evidence.rs` lists them; a whole envelope is left out, an incomplete one makes the input ambiguous. A tag counts by its whole name, so `<channel-list>` is typed text. Codex sets the editor's open files and selected text before the user's words, under `# Context from my IDE setup:` and up to the heading `## My request for Codex:`: only what follows the last such heading is typed, and nothing when it is missing. The capture of a prompt uses the same list, with [narrower rules](summarizer-runs.md#text-of-the-host-in-a-prompt). Accepted residual: for a quote, a tag that a host adds later looks typed until the list knows it; so does Codex's reply that quotes a question as `> ` lines.
- A quote is sanitized, NFC-normalized, lowercased and whitespace-collapsed like the text it is matched against. It must be 8–300 Unicode scalars, unchanged by redaction, and a contiguous substring of one span of an input, never across redaction, a removed span, a block boundary or a partial line. Of several matches the newest strong one is preferred, else the newest that is no chosen answer, else the newest chosen answer.
- <a id="typed-project-name"></a>The name of [another project](knowledge.md#another-project) is looked for by the same reader, binding, copy and lineage rules, first-turn candidate included, with a match of its own. It counts in an input with strong evidence that is no chosen answer and whose typed spans have together at most `limits.standing_quote_text_max` characters, since a paste the host does not wrap looks typed; a wrapped paste beside them is not counted. What an element encloses within one typed span, from `<x` to the last `</x>` whatever x is, is not looked at, so a tag the list does not know gives no name either. The length bounds of a quote do not apply, each piece that redaction leaves is looked at by itself, and any one such input is enough. Each call reads the transcript again: nothing is kept, and nothing is logged. A session whose host names no origin the table knows cannot read another project.
- Failures of a quote log only a fixed code: `unbound`, `no_transcript`, `unreadable`, `format_unknown`, `too_short`, `too_long`, `redacted`, `not_found`, `weak_source`. Doctor counts them; no quote, path, identifier or digest is logged.

### The user's words for Claude

[U247](decisions.md#u247). A quote may stand in four places. Each text passes the checks above, and the flags and `sessionId` of every record used are checked as for a `user` record.

| Source | Record | Strong |
| --- | --- | --- |
| A typed message | A `user` record with string content or user text blocks | By the table above |
| A message typed while the agent works | `attachment` whose `attachment` has `type` `queued_command`, `commandMode` `prompt`, `origin.kind` `human`, `humanTurn` true and no true `isMeta`; the text is `prompt`, a string or blocks under the rules of a user message | As a typed message |
| The user's own text in an answer | An answer to a question without `multiSelect` that equals none of its option labels | As a typed message |
| A chosen answer | Any other answer. To a `multiSelect` question the host joins labels and own text into one string, which cannot be told apart, so every such answer is a chosen one | Never |

- An answer is a string member of `toolUseResult.answers` in a `user` record that meets all of these, else the record gives nothing: its content holds one `tool_result`, not an error, and that names a `tool_use` block called exactly `AskUserQuestion` in an earlier `assistant` record of the same session, with no other `tool_use` block of that id in the session's own records between the two; the `input` of that call has no `answers`, since a caller could have filled them in; `permissionDecision` has `decision` `accept` and `source` `user_temporary`, by which the host says a person answered; and the member's key is the text of a question in that `input`. The labels and `multiSelect` are read from there, never from the result. An answer whose question text stands twice in the call, or whose question has a `multiSelect` other than absent or false, or no list of options that all have a string `label`, is a chosen one.
- Each answer is an input of its own: its length and digest are those of the answer string. A queued `prompt` is one input, as a user message is.
- Questions, headers, option descriptions, `annotations` and the `tool_result` text are never evidence. Neither is the result of any other tool, also when it has the same members.
- Only what is listed decides. Other members of these records are not examined, among them `isVirtual`, `madeBy`, `turnCompanion`, `typed` and a block's `caller`: calls made from inside another tool carry them.
- *Typed user text* is the first three sources. A chosen answer is a verified quote that is never strong and is not typed user text; [storage](storage.md#standing-decisions) says what it may do.

Accepted residual. Observed: `accept` with `user_temporary` means a person answered; `origin.kind` `human` with `humanTurn` marks the user's words; `prompt` holds them. Assumed, not observed: answers the calling agent fills in show in the recorded `input`. A hook (from any settings, plugin or skill) or an SDK permission callback can supply the answers without asking. They do not show in the recorded `input`; only the `user_temporary` source keeps them out, which was not observed for them. A host change could pass other text as the user's. Such a hook or program already runs with the user's rights. Text another program types into the host's input, such as a terminal multiplexer, cannot be told from the user's typing, for typed and queued messages alike.

### First-turn transcript candidate

[U116](decisions.md#u116). A host can name its transcript before creating it. With no stored path, a registered session-start or prompt hook may nominate its own normalized absolute path when that file does not exist yet; malformed, inaccessible or conflicting paths are refused. The daemon keeps at most one in-memory candidate per live session, tied to that registration's hook sequence and binding. A newer registration supersedes it, even without a path; acknowledgements and [question-tool answers](summarizer-runs.md#answers) do not register; Stop, session deletion and restart end it. No directory is searched and no path is inferred from a tool argument, another session or a delivery. A quoted write uses the candidate only while the stored path stays absent and only if it is a local regular file with no link or reparse point in its ancestry, no other session stores or offers the same path, and ownership is positive (for Codex a matching first metadata record). One open file serves validation and reading, complete lines only, outside the database lock; ambiguous ownership, missing or partial input and an observed replacement give no evidence. The write transaction rechecks source, exact path and hook generation. A session first seen inside a conversation (resume, fork, compaction) never reads a candidate as its own first path. Nothing waits for a flush, persists the path or promotes retroactively.

## Claude bookkeeping records

These exclusions use exact outer fields. Require the named type, nonempty string `sessionId` and the fields below. A question mark marks an optional field. Field types are strings unless otherwise specified. Reject missing, extra or ill-typed fields as unknown. Check the shape of opaque data without using its values. Never render the envelope or its contents.

| Type | Other fields |
| --- | --- |
| `api-request-route` | `provider`, `credential` (opaque) |
| `api-request-shape` | `shapeHash`, `timestamp`, `version`, `shape` object with `system` and `tools` arrays |
| `api-request-blob` ([U224](decisions.md#u224)) | `hash` and object `message`, whose members are not validated and never read. `sessionId` is not compared with the session being read (see below) |
| `api-request` | `id`, `timestamp`, `version`, `querySource`, `shapeHash`, `requestDigest`, `base?`, objects `params` and `thread`, boolean `echoWireToolInputs`, nonnegative integer `keep`, string array `tail`, object array `cacheControl` |
| `data-flow-records` | integer `v`, object array `records`, boolean `snapshot?`, object `delta?` |
| `data-flow-incomplete` | integer `v`, array `codes` (never examined) |
| `session-owner` | `accountUuid`, `organizationUuid` (never read, logged or stored) |
| `atis-latch` | `atis` |
| `repl-mode` | boolean `replMode` ([U115](decisions.md#u115)) |
| `tools-used` | string array `tools` |
| `cost-state` | object `modelUsage`, boolean `hasUnknownModelCost`, numbers `startTime`, `totalCostUSD`, `totalAPIDuration`, `totalAPIDurationWithoutRetries`, `totalDuration`, `totalLinesAdded`, `totalLinesRemoved` and `totalToolDuration` |
| `derived-from` ([U218](decisions.md#u218)) | integer `v` equal to 1, `sessions` nonempty array, of any length, of objects with exactly `type` equal to `claude_code_session`, nonblank string `id`, nonblank string `via` (no rule reads it) and string `started?` |
| `call-started` ([U217](decisions.md#u217)) | `timestamp`, `toolUseId`, `name`, `promptUuid`, `lastRowUuid` and object `input` |
| `file-history-delta` ([U217](decisions.md#u217)) | No `sessionId`, and one makes the record unknown. `messageId`, `snapshotMessageId`, `trackingPath`, `timestamp` and object `backup` with exactly string or null `backupFileName`, unsigned integer `version` and strings `backupTime` and `realParentDir` |

For the three records above and `api-request-blob`, `sessionId` of `derived-from` and `call-started` must equal the session being read (another session's copy is unknown), and a key repeated at the line, in a `sessions` element or in `backup` makes the record unknown, whatever the spelling or order. Each is consumed whole with no text, file, quote, call or output. Never read, log, render, store or hash `input`, `trackingPath` or `realParentDir`. The ids and `via` are never logged, rendered, injected or stored; the ids serve only the [lineage judgment](scope-session.md#claude-lineage), which compares each through its exclusion digest. A `derived-from` of another session or of any other shape is unknown here and is still judged by the ids it holds ([U248](decisions.md#u248)). The [quote evidence reader](#typed-user-text) counts `session-owner` and `data-flow-incomplete` as known non-user records. A tool use is still judged only through its ordinary assistant `tool_use` and user `tool_result` blocks, whatever `toolUseId` or `name` a `call-started` carries. `file-history-snapshot` stays skipped by name in `CLAUDE_LEFT`.

An `api-request-blob` line has exactly `type`, `sessionId`, `hash` and `message` ([U224](decisions.md#u224), [0021 spec](../changes/0021-request-blob/spec.md)); a missing, extra or ill-typed member makes it unknown. It is consumed without being read, and a copied or forked history may carry another session's record, so its nonempty string `sessionId` is not compared. A key repeated at the line level, even a repeated `type` naming another record, makes it unknown like the three records above. It is consumed whole with no text, file, quote, call or output. Never extract, log, render, inject, store, hash on its own or use as an identifier the values of `hash` and `message`; an error path reports a fixed code only. The [quote evidence reader](#typed-user-text) counts the type as a known non-user record.

## Codex bookkeeping records

Exclude only the following [rollout](https://github.com/openai/codex/blob/main/codex-rs/history/src/rollout_payload.rs) variants under their exact discriminators. Each [line](https://github.com/openai/codex/blob/main/codex-rs/history/src/lib.rs#L644-L649) has a nonblank string `timestamp`, optional unsigned 64-bit integer `ordinal`, `type` and object `payload`. In these shapes require exactly the listed fields, allowing omissions marked `?`. Strings must be nonblank unless specified. Opaque objects are checked as objects only. Do not extract, log or inject any of this data. Classify mixed and malformed shapes as [unknown](#unknown-records).

- [`world_state`](https://github.com/openai/codex/blob/main/codex-rs/protocol/src/protocol.rs#L3534-L3549) has boolean `full` and opaque object `state`.
- [`token_usage_record`](https://github.com/openai/codex/blob/main/codex-rs/protocol/src/protocol.rs#L2472-L2507) has strings `thread_id`, `turn_id`, `session_id`, `root_turn_id`, `response_id`, `model?` and objects `usage`, `turn_token_usage`, `thread_token_usage`. Each object has nonnegative signed 64-bit integers `input_tokens`, `cached_input_tokens`, `cache_write_input_tokens?`, `output_tokens`, `reasoning_output_tokens`, `total_tokens`.
- `event_msg` with payload `type` equal to [`thread_settings_applied`](https://github.com/openai/codex/blob/main/codex-rs/protocol/src/protocol.rs#L2401-L2471) has string `thread_id?` and object `thread_settings` alongside that type. Validate the snapshot against the field matrix below.

| Shape | Fields |
| --- | --- |
| String | `model`, `model_provider_id`, `cwd`, `approvals_reviewer`, `requested_approvals_reviewer?`, `service_tier?`, `reasoning_effort?`, `reasoning_summary?`, `personality?` |
| String or object with only the opaque object `granular` | `approval_policy` |
| Opaque object | `permission_profile`, `collaboration_mode`, `active_permission_profile?` |
| Array of strings | `runtime_workspace_roots?`, `disabled_plugin_ids?`, `spawn_environment_ids?` |
| Object with only string `inherited_service_tier?` | `spawn_service_tier_override?` |
| Object with only unsigned 64-bit integers `assistant_record_bytes?`, `user_record_bytes?` | `guardian_retention?` |

Under [U213](decisions.md#u213), apply the same exact envelope and unique-key rules to these two records. Do not consume actual inter-agent messages under these rules.

- `inter_agent_communication_metadata` has exactly one payload field, a boolean `trigger_turn`.
- A completed `clock.sleep` extension uses the same completion payload as [web search](#web-search-extensions). Its item has exactly `type` equal to `Extension`, `kind` equal to `clock.sleep`, nonblank string `id` and unsigned 64-bit integer `durationMs`. Mixed kinds and fields remain unknown.

### Web search extensions

Under [U115](decisions.md#u115) and [U217](decisions.md#u217), exclude a completed [web search](https://github.com/openai/codex/blob/main/codex-rs/ext/items/src/web_search.rs) only with the [Codex envelope](#codex-bookkeeping-records) above and these exact fields. Require unique structural fields at every checked level of this shape and in the Claude mode record, including discriminators. Leave the contents of opaque results unexamined. Never take text, file changes, decisions or quote evidence from either record.

- Outer `type` is `event_msg`. The payload has `type` equal to `item_completed`, strings `thread_id` and `turn_id`, unsigned 64-bit integers `started_at_ms` and `completed_at_ms`, and object `item`.
- The item has `type` equal to `Extension`, [`kind`](https://github.com/openai/codex/blob/main/codex-rs/ext/items/src/lib.rs) equal to `web.search`, a nonblank string `id`, string `query` (possibly empty), object `action` and an array `results` of opaque JSON values.
- The action has `type` and exactly the fields in its row. All listed keys are required. Leave any other extension or action unknown. Continue to treat the original `WebSearch` item under the [ordinary rules](#codex).

| Action type | Fields alongside `type` |
| --- | --- |
| `openPage` | string `url` |
| `findInPage` | `url` a nonblank string or null, and nonblank string `pattern` |
| `search` | `query` string or null and `queries` array of strings or null, with at least one nonblank query across the two fields |
| `other` | none: the action carries only `type` |

Null is allowed only where the table says so. No other optional action field of the host's source is added.
