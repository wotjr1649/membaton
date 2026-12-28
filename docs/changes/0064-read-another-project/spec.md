# 0064 Read another project: Spec

A session may search one other project, read-only, when the user typed its name in that session, and a prompt that names one says so once ([U239](../../specs/decisions.md#u239), [U311](../../specs/decisions.md#u311), [U312](../../specs/decisions.md#u312)). The rules are those of [knowledge](../../specs/knowledge.md#scope); this spec settles what they leave open. No schema step, no API level, no instruction of the summarizer changes.

1. **Names.** A project's name is read from the path its `scope` row has: the folder that holds the last `.git` or `.membaton`; of any other path (a bare repository, a submodule) the last part, without a trailing `.git`. So a linked worktree has the name of its main one. Names are compared as [quotes](../../specs/transcript.md#typed-user-text) are (sanitized, NFC, lower case, one space for white space). One of one character never matches.
   1. A project **fits** a name when it is not the session's own, has the name and holds a live item of any [kind](../../specs/knowledge.md#units). One without a live item is not counted: there is nothing to read, and copies and removed folders would else make a name ambiguous.
   2. A legacy checkpoint is no item: it is neither counted nor given.
2. **The typed name.** It must stand in *typed user text* of the bound session's transcript, by the reader, the binding rules, the lineage judgment and the first-turn candidate of a quote.
   1. Its input must be an interactive one (the *strong evidence* column of [transcript](../../specs/transcript.md#typed-user-text)) and no chosen answer: what a program hands to `claude -p` or `codex exec` is not typed by the user.
   2. The typed spans of that input hold together at most `limits.standing_quote_text_max` characters, since a paste that the host does not wrap looks typed. A wrapped paste beside them is not counted.
   3. The borders are those of [knowledge](../../specs/knowledge.md#scope): the character before and the one after is no letter, digit, `_` or `-`, except that Hangul may follow a name that does not end in Hangul. A name inside a typed path thus counts.
   4. A name once found is kept for that session in the daemon's memory, so later calls do not read the file again; memory off, closing and the fit are judged at each call. The store holds at most 256 names and is emptied when full.
3. **`memory_recall` with `project`.** A new optional argument, a string.
   1. In this order, each a tool error of fixed words that never repeats what the caller sent: with `scope: worktree` it is refused; the typed text cannot be read; the name is not typed (ask the user to type it); it is the session's own project (leave the argument out); several open projects fit (ask the user; closing the others leaves one); only closed ones fit; none fits. So nothing about a project is said before its name is found typed.
   2. Then the search or the list of today runs on that project, with the kinds asked for less `checkpoint`. The answer is `{"project": <its folder's name>, "items": [...]}` with the entries of today. No cited file is read, so an item keeps its stored verification.
   3. The fit, the closing and memory off are judged on the connection that reads the items, after the transcript was read, with the session's binding as it was.
4. **A date on each entry.** Every result of `memory_recall`, of the own project too, has `date`, the UTC day of the time that `since` filters by.
5. **`memory_get`.** An id that the session's project does not hold, and that is a live item of a project that alone fits its own name and is open, is given when that name passes 2 and 3.3; the answer has `project` beside today's fields, and `holds` of its anchors is null. In every other case the answer is today's "not found", word for word, a refused, closed, shared or expired one too.
6. **What such a turn leaves.** An answer that gives an item of another project records it as [shown](../../specs/knowledge.md#forgetting) and sets `turn.quiet` on the session's newest held turn, in one transaction before it leaves; a failure fails the call. The column is there and unused, and its meaning is the needed one: the final answer of the turn is not stored, and no start shows the turn among the [recent turns](../../specs/injection.md#recent-turns-at-a-switch).
   1. A message typed while that turn runs gets a turn that is quiet as well (one held turn of the same identity is). An answer to the question tool in it is not captured, since the agent's question may hold what was read.
   2. The user's prompt stays and is summarized as today, without an answer. An answer that was stored before the read stays.
   3. The other project's row, times, verification and expiry do not change.
7. **The line at a prompt.** When the typed text of a main prompt, by 2.2 and 2.3 on the text the hook brings, names a project that alone fits and is open, the answer to that prompt ends with one line, if it has room under the host limit:

   ```text
   MemBaton: "<name>" is another project with <n> memories; memory_recall with project "<name>" searches them.
   ```

   1. Once for each session and project, kept in the daemon's memory, so a restart can bring it once more. At most one line a prompt, for the name that stands first.
   2. It holds no stored text, so it stands outside a data block, has no row in the [delivery ledger](../../specs/delivery.md) and is not sent again. It has a `metrics` row of its own point, `project_line`. A lookup that fails costs the line and never the answer.
8. **Closing.** `membaton project <close|open|status>` in a folder of the project. Closed, no session of another project reads it, from the next call on, and no line names it; its own sessions notice nothing. Open is the default. It is a `meta` row `project_closed_<project id>`, set by the memory route `project-reads`, which an older daemon refuses as unknown. Each action is idempotent and prints the state. A folder without a scope fails with exit 1.
9. **Fixed cost.** The prose of the tools stays within its [limits](../../specs/mcp-tools.md), which are used up: the text of `project` takes its room from the other parameter texts, whose meaning stays. The pinned digest of the schemas changes with the argument.
10. **Contracts.** [knowledge](../../specs/knowledge.md), [mcp-tools](../../specs/mcp-tools.md), [network-auth](../../specs/network-auth.md) (the model still reaches no other project by an argument alone), [scope-session](../../specs/scope-session.md) (ids of another project), [transcript](../../specs/transcript.md), [injection](../../specs/injection.md), [storage](../../specs/storage.md) (`quiet`, the `meta` key), [cli](../../specs/cli.md), [daemon](../../specs/daemon.md) (the route) and the README.
11. **Known limits.** What a session read stays in its context: a later turn can repeat it, and an agent can record it in its own project by its own call. Text that another program types into the terminal is typed text. Two projects of one name, or one with the name of the session's own, are told apart only by closing or renaming. The line can come in a non-interactive run, whose call is then refused. A project that moved has a new identity, as today.

## Tests

Seen failing first, over the served tools and for both hosts where the host matters:

- E6 without a typed name: no text of the other project in recall, detail, start, prompt or document; the refusal is the same whether the project exists or not.
- With it: typed with and without a Korean particle, in other case, decomposed, in a typed path, in a message typed while the agent works and in the user's own text of an answer. Only that project's items come, with name and date; a name that ends in Hangul takes no particle; a longer word around the name, `x-name` and `name_2` do not count.
- Refused: only in the call, in a wrapped paste, in a tool result, in a chosen answer, in the agent's text, in an input over the limit, in a non-interactive origin, in another session, in a fork; with memory off; closed, also between two calls after the name was kept; `scope: worktree`. Asked back when two open projects fit; one of them closed or without a live item, the other is read. The own name is refused.
- Detail by id: the same cases, each refusal byte for byte "not found"; an expired, a forgotten and a checkpoint row are not found; the work hint of `memory_get` stays.
- After a recall and after a detail: the turn's answer is not stored, also when a further message or a late Stop came; a question-tool answer in it is not captured; the next turn is as before; a recall without a result changes no turn; the start of another session and the input of the next summary hold none of the marked text, and with a stub that repeats its input no item and no entry does. A forget of the item consumes the waiting turns of the session.
- Nothing of the other project changes: its rows are equal before and after.
- The line: once for a session and project, none for a paste, the own name, a shared, closed or empty project or a second prompt, none when it has no room, none with memory off; the rest of the answer is byte for byte as without it.
- `close`, `open` and `status`, twice each, in a linked worktree and in a folder without a scope.
- E1, E2 and E3 with the fixture in another project, by the function the tool calls. The fixed cost inside its limits.
