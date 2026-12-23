# 0039 Corrections in the handoff document: Spec

Rulings: [U245](../../specs/decisions.md#u245), [U251](../../specs/decisions.md#u251), [U253](../../specs/decisions.md#u253). No schema, setting, dependency or MCP tool change.

## 1. A goal can end

1. The [summarizer's answer](../../specs/summarizer-runs.md#output) gets one more required field, `goal_done` (boolean). With `goal_done: true` the document's goal ends when `goal` is blank as the model wrote it or, once cleaned, is that same goal. Any other goal text sets that goal, and `goal_done` is ignored. A goal that becomes blank only by the path check or the language rule keeps the document's goal, as today.
2. `skip: true` applies nothing, `goal_done` included, as today.
3. Ending a goal is an edit like any other: one revision with `goal_changed`; no goal text, author or expiry left; no other entry touched or renewed. It joins the payload of the [event key](../../specs/storage.md#handoff-documents) as an empty goal, distinct from none, so the same key with and without it is a conflict. Where the document has no live goal it changes nothing, and alone it never restarts an expired document. A document that then holds nothing is an empty one and is not carried; a session that had seen it is told by the existing line that another session cleared it.
4. An agent's `handoff_edit` stays as it is: an empty or absent `goal` changes nothing, a new one replaces the old.
5. The input's `Goal: (none)`, the rendering without a goal line, `handoff show`, `handoff clear` and `retention apply` stay as they are.

## 2. The prompt

The summarizer's instruction and the descriptions in its schema change in these points and no other:

- **goal** names the work the turns are on. It stays empty while they continue the document's goal. When they work toward something else (another change, task or investigation), it names that work, also when both serve the same project. An aside, such as a question answered in passing, leaves the goal as it is and does not end it.
- **goal_done** is true only when the turns or the git facts show that the goal's work is finished or abandoned and the turns start nothing new. `goal` is then empty. A finished step, commit or test inside the goal's work does not end it.
- **remove** takes an id only when the turns or the git facts show its item done, committed, wrong or abandoned, when the user has answered its question, or when an added item gives its new value. Its answer goes to `agreed` when it is a lasting choice. A changed value is one removal and one addition, never two values side by side, and the added item keeps, word for word, every other part of the old one that still applies. Every other item stays, word for word; an agreed item outlives the goal and its commits.
- **skip** is true only when there is nothing to add, nothing to remove and no goal to set or end.
- A `User:` entry that begins with `Question:` holds a question of the agent and the user's answer to it.

The schema's descriptions say the same as the instruction: `goal` "empty keeps it unless goal_done", `goal_done` "ends the document's goal", `remove` with the list above. The [golden files](../../specs/summarizer-runs.md#prompt-digest), the fixed sample and the stubs follow.

## 3. Answers of Claude's question tool

1. **Hook.** The Claude plugin gets a `PostToolUse` hook with the matcher `AskUserQuestion`: the [fixed line](../../specs/distribution.md#hook-launch-and-bootstrap) with `hook claude answer`, 5 seconds. It prints nothing. The process follows the [common steps](../../specs/hosts.md#common-to-hook-processes) with the watchdog of prompt and stop. It sends nothing for a subagent, for a session with memory off, for another `tool_name`, or when no answer is left by item 2.
2. **Text.** For each question of the tool's input, in order, whose answer in `tool_response.answers` (an object from question to string) is not blank: `Question: <question>` and on the next line `Answer: <answer>`; pairs are joined by one line break, and a question text that occurs twice is sent once. When the question is single-choice and the answer is exactly one of its labels with a description, ` (<description>)` follows the answer, because the label alone often does not say what was agreed. Options not chosen, headers and annotations are not sent. Any other shape gives nothing, and one line without content in `hook.log`.
3. **Route.** `/hook/answer` takes the shape of the prompt route with that text and the digest of `prompt_id`. Like an ack it does not register: an unknown session stays unknown, and `hook_seq`, `last_seen_ms`, the worktree, the transcript path and its position, the host process, `turn_open`, the [first-turn candidate](../../specs/transcript.md#first-turn-transcript-candidate), ledger rows, notices and other sessions' handoff marks stay as they are. It serves nothing. An older daemon answers 404 and the hook logs it, so the [API level](../../specs/daemon.md) stays 3.
4. **Capture.** The text becomes a row by the rules for [a message typed while the agent works](../../specs/summarizer-runs.md#capture): same identity, own limits, the stand-in close of the row before (with its pending mark and branch read), the same text once in a turn, the pause and exclusion. For the order guard it takes a generation of its own from `meta.next_seq` when the request arrives, and `turn_gen` becomes that. The capture reads the session's worktree and `turn_gen` in its own transaction; a session gone by then captures nothing, with one line without content. A row or a mark of the session must have the identity, a mark alone suffices; without one nothing is captured. The row stores no preserved spans, so a [conflict quote](../../specs/summarizer-runs.md#output) never rests on it, since a label is the agent's wording.
5. The [recent turns](../../specs/injection.md#recent-turns-at-a-switch) show such a row like any message, also in a session of the other host.
6. **Known limits**, stated in the contract:
   - Another plugin's hook can fill in the tool's answers, and the input does not show it. The text is data for the summary and never evidence; the [quote check](../../specs/transcript.md#typed-user-text) reads the transcript as before.
   - A declined question sends nothing. Codex sends none.
   - An answer under an identity that no row or mark has is not captured: that of a message Claude took up after an answer, of a prompt that was never captured, or one whose mark is gone.
   - An answer closes the row before it, so a run may take the prompt before the turn's end and the rest later.
   - With an answer row a turn has several rows, so the limits of [messages that share an identity](../../specs/summarizer-runs.md#capture) hold for it too, the Stop of a prompt that was never captured included.

## 4. Tests, seen failing first where the old code fails

- Goal: ended with a blank goal and with the same goal; not ended by a new goal beside `goal_done`, by `goal_done: false`, by a goal blank only after the path check or the language rule, by `skip`; no live goal; an expired document; the flag, one revision, the other entries and their expiries unchanged; the event replayed, and with and without the end; a summary under way is stale. The next start and prompt delta show no goal; when the end empties the document, another session gets the cleared line and the ending session nothing. An agent's edit with an empty goal and an added entry keeps the goal.
- Answers: one and several questions, a chosen label with and without a description, own text, several choices, a blank answer, a question given twice, a missing or ill-typed `answers`, another tool, a subagent, memory off, an excluded session, the pause, an unknown session, one deleted or moved to another worktree before the capture, no identity, an unknown identity, a mark alone, a secret in each part, an over-long text.
- Rows: an answer during a turn, two answers, an answer beside a typed message, one overtaken by the next prompt; the final answer on the newest row; the input in order; a Stop with an unannounced identity after such a turn; no conflict flag from an answer that quotes a standing decision; the recent turns.
- The session after an answer: every column named in 3.3 unchanged, and a quote that relies on the first-turn candidate still verified.
- The hook lines of the plugin in every shell form the suite runs, an exe without the event (exit 0, nothing shown) and a daemon without the route.
- [E4](../../specs/evaluation.md#scenarios), its part for this change, by script with a stubbed summarizer: after its next edit the old value is in no entry, in no start block and in no delta; the part that did not change is still there word for word.
- No log line, error or Debug output holds a question, an answer or a digest of it.

## 5. Checks

- `cargo test`, `cargo clippy --all-targets`; the load tests; the breakaway tests and host-check c8 for both hosts, since `src/hookcli.rs` and the plugin's hooks change ([process](../../specs/process.md#checks)).
- One live check on Claude Code with the debug build, a test home and only its hooks: a question answered by a choice and one by own text give rows in order (counts, states and synthetic text only).
- **The prompt itself, *paid*.** A script can show that a proposed correction is applied, not that a real model proposes it. Ten synthetic cases, five runs each with the old and the new prompt, on the first backend and model of the owner's settings, 100 calls:
  - Seven need a correction: the goal's work ends and nothing starts; it ends and other work starts; the goal is an earlier, finished change; a changed value; a rule of two parts of which one changes; an answered question; a turn that only finishes work.
  - Three must stay: the work goes on, with a side question in it; a step of it is committed and more follows; nothing to change.
  - Each case file names before the run the ids that must go, those that must stay, the goal outcome (kept word for word, ended, or a new goal with a named word; where the work ends and other work starts, only the new goal passes), and one word each of the old value, the new value and the unchanged part. A script judges the document after the edit. A call without a valid answer counts as a miss.
  - Marks on the new prompt: at most 3 of the 35 correction runs miss, that is, leave what must go, lack the new value or the unchanged part, or have another goal outcome; at most 1 of all 50 runs loses or rewords an entry that must stay, or sets or ends a goal that goes on. The old prompt's numbers are reported beside them.
  - It runs only with the owner's approval, asked with its calls and tokens. The decision that approves it records these marks as the paid part of E4. Without it, status says that it did not run.
  - A run that misses a mark is recorded as a miss in status. The prompt may then be corrected against its cases, and only a further approved run on ten new cases of the same kinds, fixed before it, with the same marks, can meet them.

## 6. Contracts

[summarizer-runs](../../specs/summarizer-runs.md) (Capture, Input, Output), [hosts](../../specs/hosts.md) (watchdog events, Turn fields, subagent events), [storage](../../specs/storage.md#handoff-documents) (Edit, Event keys, the turn row and `turn_gen` of the data model), [transcript](../../specs/transcript.md#first-turn-transcript-candidate) and [scope-session](../../specs/scope-session.md) (an answer does not register), [distribution](../../specs/distribution.md#hook-launch-and-bootstrap) (hook lines), [daemon](../../specs/daemon.md) (process list), [knowledge](../../specs/knowledge.md#the-handoff) (what of T2 is built) and [evaluation](../../specs/evaluation.md) (E4). README where it lists what is sent to the summarizer.

A release is not part of this change; the owner is asked at its end.
