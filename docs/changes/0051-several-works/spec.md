# 0051 Several works in one worktree: Spec

The tables are those of [0050](../0050-work-key/spec.md). A work is **live** when it is not ended, has not expired and holds a goal or an entry. A work that prune has deleted is **gone**. **Shown**: its document is in the input of a summary.

1. **Which work a session belongs to** ([session binding](../../specs/scope-session.md#session-binding)).
   1. It is decided at registration, at every session start, at a move to another worktree, which first takes the work from the session, and, by 3 alone, at a prompt of an unbound session. The first that fits:
      1. the session's own work, unless the user ended it;
      2. in Claude, after `/clear`: the work of the newest other session with the same process id and creation time and in the same worktree, when that is live;
      3. the one live work of the worktree, when there is exactly one. The session's open and waiting turns of this worktree without a work get it too.
   2. A session without a work, or whose work the user ended, is **unbound**. Its row keeps the id of an ended work, so the user's restore binds it again.
   3. Sessions from before are bound once, in one transaction, before a daemon of this build first serves; a key in `meta` says it is done. A session gets the work of its worktree when that has the revision the session has seen, or one that names the session. Its open and waiting turns get the work of their worktree by the same test. The marks of 1.5 stay.
   4. A session with memory off or unreadable gets no work and no list, and gives no work; for 1.1.2 no older session takes its place.
   5. A change of a session's work sets `doc_seen`, `doc_served` and `doc_owed` to 0 in the same transaction. Prune does so itself before it deletes a work. A binding by 1.1 then sets `doc_owed` to 1, so that the document comes whoever wrote it; a start that carries it sets it to 0.
   6. A turn keeps the work its session is bound to when the prompt is captured, or none, read in the transaction of the capture.
   7. By the state of a session's work:

      | Its work | Next start | Next edit without `work` | Next summary |
      | --- | --- | --- | --- |
      | live | its document | into it | into it |
      | cleared or emptied | the list of 2.2 | into it, any goal | shown as `(empty)`, into it |
      | expired | the list | begins it again under its id, as today | the same; once deleted, by 5.9 |
      | ended by the summarizer | the line of 2.3 | with another goal a new work, else it comes back | shown; an edit into it brings it back |
      | none yet, ended by the user, or gone | 1.1.2 or 1.1.3 | as unbound | earlier turns into the ended one, which stays ended, or by 5.9; later ones have none |
2. **Start** ([injection](../../specs/injection.md#session-start-and-right-after-compaction)), also a late one.
   1. With a document to show: the document as today, and when other works are live the line `Other live works here: N. handoff_edit without arguments lists them.`
   2. Without one, when works are live: a list in its place, budget and order of reduction. One line for each work, greatest revision first, at most five, then `N more`: the id, the goal (without one the first `next`, else `open`, else other entry) cut to 80 characters, the host and age of the last edit, and the branch when it is not the present one. A sentence before it says to open the user's one by `handoff_edit` and `work`, and to ask when in doubt. Code `handoff_none:choose`. For the marks of 1.5 a list takes a new number of the sequence.
   3. Bound to a work that the summarizer ended: one line with its id, its goal, its last day, and that the next edit brings it back; then the list.
   4. Recent turns and the count of turns not yet in the document ([recent turns](../../specs/injection.md#recent-turns-at-a-switch)): a bound session gets turns of its work and, while no other work is live, those without one; an unbound session gets only those without one. A source [counts as withheld](../../specs/injection.md#withheld-codes) only by those; one with others alone gives `elsewhere`.
   5. Every goal or entry shown outside its document (lists, the lines of 2.3 and 3) passes both looks at its author's memory state or is left out with its line. An entry of a conflicted or drifted item is not used.
3. **Prompt** ([delivery](../../specs/delivery.md#the-prompt-answer)). An end by another brings one line once, `Work <id> "<goal>" was ended.`, by the way of the cleared line; a restore brings the document. A missed document row is sent again only when its revision is one of the session's work; a missed list as it is then, while it has no live work.

   **An unbound session follows 1.1.3 at its prompt**, before the turn is captured, and is owed the document of that work. When several are live, or its own work is ended by the summarizer, expired or empty, it gets the list of 2.2 once, at the first prompt at which a work is live and `doc_seen` is below its `base_rev` or not above the revision of the work it had. The list binds nothing. The line of an end or a clearing comes first, if due. Known limits: a later change to the work it had, or its deletion, can bring the list once more; a restored work of others can go unannounced.
4. **`handoff_edit`** ([MCP tools](../../specs/mcp-tools.md)) gains one optional integer, `work`.

   | `work` | Session | Result |
   | --- | --- | --- |
   | absent | bound | By 1.7. A goal that differs, as stored, from a live goal of a live work is refused with both ways out: `work: <id>` rewords, `work: 0` begins another |
   | absent | unbound, works are live | A read binds to the one live work and answers it, or answers the list of several. An edit is refused with the list |
   | absent | unbound, none live | A read answers `(empty)`. An edit begins a work, always a new row |
   | 0 | any | Begins a work. Needs a goal. A live work of the worktree with the same stored goal is taken instead |
   | an id | any | Opens a work of this worktree that is live, or that the summarizer ended, which restores it; then the edit, in which a goal rewords |
   | any other number | any | Refused; for a work that the user ended it names `membaton handoff restore` |

   1. A refusal stores nothing and binds nothing. Binding and edit are one transaction.
   2. Every binding by this tool also moves the session's open turn. Of its waiting turns that have the work it leaves, those captured before another session began that work (number below its `base_rev`) have none from then on. A read that binds does as 1.1.3, and so does an edit by which an unbound session begins a work while none is live.
   3. The answer gains `work`; `others`, the list of 2.2, when other works are live; and on opening `recent`, the turns of 2.4 as a start limits them.
   4. A repeated `event_id` is looked up by its worktree before anything else. It answers with the document of the work it was made in and moves nothing, the session's document state included unless that work is its own. Without such a work it answers as a read that binds nothing. `work` joins the compared payload only when given.
   5. The tool says to use `work: 0` for another task.
   6. Known limits. A host with the old shape may not pass `work`: it can read first, else the next summary decides. A Claude sub-agent's call counts as its parent's and can move it. Turns taken while several works were live, and given to the one that was left, stay with it after `work: 0` until their summary; in doubt their text goes into it.
5. **Summary** ([what a run changes](../../specs/summarizer-runs.md#what-a-run-changes), [output](../../specs/summarizer-runs.md#output)).
   1. A group is contiguous turns with one Stop worktree and one work; a work of another worktree counts as none. Shown is the document of that work. The ten newest other live works follow as a list: id, and goal or entry as in 2.2. Turns without a work get the list only; with none live, `(empty)`.
   2. The answer gains the required integer `about`, which sorts first.

      | `about` | Result |
      | --- | --- |
      | The shown id, also when unsure, or a number that is not listed | Today's edit; a goal rewords. With no document shown it counts as 0 |
      | 0, with a goal | A work not listed. `remove` and `goal_done` act on the shown work; `goal` and `add` go into a new one, or into a live one with the same stored goal |
      | 0, without a goal | As the shown id; with none shown and something to add, a work without a goal |
      | Another listed id | Nothing is applied yet. The run calls once more with that document and without the list; there every number but 0 means that document |
   3. When the run calls again, the first call is logged with the outcome `other_work` and its tokens. An author's memory state that withholds that document ends the run as `failed`, with its wait. Language correction, check call and event id go by the final call only.
   4. When the edit goes into another work than the turns have at the outcome, the same transaction also moves, within that worktree:
      - the session, if it still has the work of the turns, or none when they have none;
      - its open and waiting turns that have the work of the turns;
      - each entry of the old work that the first answer names in `remove` and whose stored text it also adds, in the same section, compared before the path check. It keeps all but its work, and the copy is dropped. A [fresh entry](../../specs/summarizer-runs.md#fresh-entries) moves only when this session's agent wrote it. The old work's revision says that it removed something.

      Neither the session nor a turn moves when this session's agent began the work of the turns after the group's last turn. Any other entry stays; one named without a copy is removed by today's rules if the final call showed its document, else by a later summary. The revision that tells whether an entry is fresh is looked up among all works of the worktree, so a moved entry stays fresh. Known limits: an entry for B that is not named, or was written after the input was read, stays in A; a fresh one copied in other words stands in both; a done one that is copied goes to B.
   5. Into a work whose document the final call did not show, entries take free room only; one that finds none stays where it was, or is left out.
   6. A session moved to an existing work is owed its document at the next prompt. For a new work it counts as seen. An applied summary stores the branch of its last turn in the work it writes.
   7. What makes a run stale is read from the revisions of the shown work. Besides:
      - before an attempt that sends the list, each of its texts must still be stored as shown and its author's state be normal, else nothing is sent and the input is built again;
      - at the outcome those authors must still be normal, and a work that the turns did not have must be live;
      - when the final call showed no document and the edit would begin a work, no live work of the worktree may have begun since the input was built.
   8. Known limits. A group that ends A and begins B puts A's last additions into B. An answer that names another listed work loses the end of A. A work beyond the ten cannot be named.
   9. **When prune deletes a work, it settles its turns** in the same transaction. Closed ones captured before the work was ended are consumed without a summary; all others, also of a work that only expired, have no work from then on. A number without a row, which only a build of 0050 leaves, is not sent, and the next prune consumes it. Known limits: the knowledge items of consumed turns are lost; a turn captured while the clock ran ahead counts as captured after the end.
6. **End and restore** ([handoff documents](../../specs/storage.md#handoff-documents)).
   1. `goal_done` ends the shown work when, after the edit, no row of `open` or `next` is left and `lapsed` is 0. Goal and entries stay in the row. Otherwise only the goal ends.
   2. Prune deletes an ended work `retention.grace` after its expiry or its end, whichever comes first.
   3. A work that the summarizer ended is live again when a session bound to it edits it by `handoff_edit`, or a summary of turns that have it goes into it. Either must change something and not end it again.
   4. `handoff end` ends a live work or makes the summarizer's end final; either way the end is now. Only `handoff restore` undoes it.
   5. A restore changes no text and no expiry. A work in which nothing has stayed unexpired cannot be restored.
   6. End and restore write one revision each, with their actor and no flag.
7. **Who said it.** In a summary's `add`, `agreed` is a list of `{quote, text}`. When the quote passes the check of a conflict's quote, the entry's `basis` is `user`, otherwise `agent`. An entry of `handoff_edit` is always `agent`. Every document shows it after the id, outside the text that a model copies: `- [12] (user) text`; an older entry has none. It does not count in the section's limit; the instruction says that it is no part of the text, and a leading label in an added text is dropped. Known limits: an answer under 8 characters, and a user's decision that the agent recorded first, show `agent`.
8. **Instruction** ([input](../../specs/summarizer-runs.md#input)): the document is that of one work; `about`, with an aside and doubt meaning the shown id; an entry that belongs to the other work is named in `remove` and copied word for word into `add`; `goal_done` means that this work is finished, also when another begins; the quote of an `agreed` entry; and: a limit that the user set for one step ("for now", "in this fix") is an `agreed` entry at most, never an item.
9. **Privacy.**
   1. No deletion of text brings an ended work back or lengthens its time.
   2. The warning that a document may hold a copy, and the purge plan, count ended works. A work that is emptied loses its branch.
10. **Command line** ([cli](../../specs/cli.md#memory-commands)).
    1. `handoff list`: live works first, then ended ones with their last day and who ended them.
    2. `handoff show [--work ID]`: without the id the one live work, or the list of several.
    3. `handoff end ID`, `handoff restore ID`.
    4. `handoff clear --yes [--work ID]`: that work and its waiting turns; without the id the whole worktree, ended works included.
    5. The new forms use a new memory route, which an older daemon refuses.
11. **API level** ([daemon](../../specs/daemon.md#daemon-lifetime)) stays 3, since no route changes its meaning.
12. **A work that is ended during its summary** takes the result, by 1.7. For one cleared or purged the result is dropped and its turns are consumed.
13. **For the evaluation**, later: the harness reads the works from the database and counts `handoff_none:choose` and `other_work`.
14. **Contracts to change** besides those linked: injection (codes, labels), summarizer-runs (goal end, group, calls), storage (prune, the columns nothing wrote before), hosts (the source of a start), [network-auth](../../specs/network-auth.md) (goals of other works go to the backend), distribution (doctor counts ended works apart), evaluation (E10, U273), decisions, and [the handoff](../../specs/knowledge.md#the-handoff): a work needs no named boundary.
15. **Checks**, the summarizer stubbed.
    1. Seen failing first. B's summary keeps A's goal and entries; B's seventh `agreed` entry costs A none; B's end leaves A; B's edit brings nothing to A's session; an edit of B leaves A's result valid; B's turns are not in A's start; clearing one work leaves the other; a limit for one step has its sentence in the golden file.
    2. E10 by script, for each host and across both: A, B, A, B. From the second work on, a start of B holds nothing of A but its line, also after turns without a work, and opening A gives its `open` and `next` word for word and its unread turns.
    3. The rows of the tables in 1.7, 4 and 5.2; a call of the old shape in each state; the largest list and document in Korean within both hosts' budgets; the fixed cost.
    4. With one work, both hosts' starts are the same bytes as before but for the labels of 7.
    5. End, return by itself, restore and the last day, on a moved clock, for both ends; E4, E5 and E8 with the text in an ended work.
    6. The order of 12; an update rolled back to a build of 0050; the process ending before the commit, also between two calls; two sessions beginning the same work at once; a retry without an `event_id`; a work that begins, ends or is restored after a purge plan; and 5.3 with a document that cannot be shown.
    7. Guards, each shown to fail without its condition:

       | Guard | Condition removed |
       | --- | --- |
       | After a move to another worktree nothing goes into the work left | The loss in 1.1 |
       | Two Claude processes in one folder do not share a work after `/clear` | Process and creation time in 1.1.2 |
       | With two live works a session is unbound at its start and its prompt, and gets the list, once | "Exactly one" in 1.1.3; the number in 2.2 |
       | A session with memory off gives no work, and gets none and no list at a prompt | Each of the three in 1.4 |
       | After the update a session that made a document by summaries, and one that saw it, have its work, their open turns too, and are not sent it again | Each test, "open" and the marks in 1.3 |
       | A late acknowledgement of A leaves B unseen | The reset of 1.5 |
       | An entry of an excluded author, or of a drifted item, is in no list | Each of the two in 2.5 |
       | `work: 0` takes along the open turn; those from before another session began the work left have none, one of a third work keeps it, and their summary leaves the session where it is | "Open", `base_rev`, "another session" and "the work it leaves" in 4.2 |
       | A turn of another worktree gets no work, and its summary does not move the session | The worktree in 1.1.3 and in 5.4 |
       | A repeated event after a move changes no work and hides no edit | The lookup of 4.4; its last condition |
       | The agent's choice survives a later summary | The condition on the session in 5.4 |
       | An entry of A from the same group, not named, stays in A | The pair of `remove` and `add` in 5.4 |
       | Another agent's fresh entry stays in A | The writer in 5.4 |
       | A moved entry of an open turn is still fresh | "All works" in 5.4 |
       | No entry leaves a work that the call did not show | 5.5 |
       | After memory off in a listed goal's session no attempt sends it and no result is applied | Each of the two in 5.7 |
       | A turn from before the end of a deleted work is sent to no backend | The consumption in 5.9 |
       | One from after its end, or of a work that only expired, is summarized | The time in 5.9; "ended" there |
       | An ended work and its turns survive a clock that jumps ahead and comes back | Deletion and 5.9 in the prune only |
       | A session opened before the only work began gets its document, and the turn of that prompt its work | The prompt in 1.1; "before" in 3 |
       | What it did on B before goes into B and takes it along, also when it was bound during the run | The turns in 1.1.3; "at the outcome" in 5.4 |
       | A session whose work the summarizer ended gets the list for one live then, and for one begun later | Each of the two revisions in 3 |
       | So does one whose work expired, once, also after a removal in it | The revision of its work in 3; the number in 2.2 |
       | A list that the host dropped is sent again | The missed list in 3 |
       | A summary of A's turns brings A back though its session is on B | "Turns that have it" in 6.3 |
       | A work with an expired `next` entry, also a pruned one, is not ended | The row and `lapsed` in 6.1 |
       | A made-up quote, or one from pasted text or an agent, gives `agent` | The check of 7 |
       | An id of another worktree is refused | The worktree in 4 |
       | A deletion does not lengthen an ended work | 9.1 |
    8. All tests, Clippy, the load tests, and c8 for both hosts, in which `/clear` in Claude carries the work on.
