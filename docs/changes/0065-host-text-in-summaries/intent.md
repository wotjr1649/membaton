# 0065 Host text in summaries: Intent

A summary is made in one way for both hosts: the same instruction, output schema, times and limits, with the backend, model and effort of the settings and not of the session's host. What goes in is not the same. A host can put text of its own into a prompt, and the capture keeps it as the user's words.

- Codex, connected to an editor, sets the open files and the selected text before the user's request. The capture cuts a prompt to its [field limit](../../specs/summarizer-runs.md#input) from the front and the end, so a long selection can also push the user's own words out.
- The [filter of host records](../../specs/summarizer-runs.md#harness-records) knows fewer tags than the [reader of typed text](../../specs/transcript.md#host-envelopes). A message of another session or agent that reaches the prompt hook would stand under `User:` on either host. Whether one does is not observed.

The owner wants the same result whichever host a session ran on, and the correction for both ([U313](../../specs/decisions.md#u313)):

- What the host added is left out before the prompt is cut and stored. The capture and the reader of typed text share one list of tags; the capture is the more careful one, since what it drops is lost. The summary, the [recent turns](../../specs/injection.md#recent-turns-at-a-switch) and the search for known items then follow.
- A control of the user on the first line, such as `memory off`, is read after that text is taken out ([U317](../../specs/decisions.md#u317)).
- What the summarizer sends gets one skeleton for every backend: an instruction in named parts with examples, an input in named parts, the schema. It is a contract, held by tests, with limits in tokens ([U314](../../specs/decisions.md#u314)).
- Fewer faulty summaries, shown by a paid measurement ([U315](../../specs/decisions.md#u315)).
- Every backend takes the effort the user sets, and the API backends cache the fixed part and end an answer at a limit.

What stays different, since Codex does not give it to a hook: a paste is not marked, and the answers of a question tool are not sent.

Not in this change without the owner's word: a paid run beyond those of [U316](../../specs/decisions.md#u316), a real call to an API, a release, the update of the owner's PC, a deletion, another default model or effort.
