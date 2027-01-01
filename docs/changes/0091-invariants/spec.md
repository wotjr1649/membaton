# 0091 Four rules, shown: Spec

## 1. The sentences

They move into [evaluation](../../specs/evaluation.md) as its section "Rules shown by random orders". An exception stays where its contract is and is linked from there.

Terms. *Session output* is what the daemon hands to a session of a host: the start block (late and sent again too), the answer to a prompt, and the answers of `memory_recall`, `memory_get`, `decision_upsert`, `memory_forget` and `handoff_edit`. *Summary input* is what a call sends to a backend. *User output* is what the command line prints and what a notice shows to the user alone; a rule speaks of it only where it says so. Time is `:now` of the clock rule ([storage](../../specs/storage.md#lifetime-rules), item 7).

- **R1, forgotten stays forgotten.** After a forget or a purge commits, no session output and no summary input holds the text of a forgotten row as an item, or as a handoff entry that records it, and no later write brings such a row back to life. After a purge no row, index entry or document of the project holds it. Exceptions: `restore` within its grace; the same words written anew after the tombstone's life; text that stands in no such place, which is a goal, an entry in other words or one that records nothing, a turn that the forget does not consume and what a later summary makes of it (E5's known limit); `list --all` and `show`, which are user output; recovery copies and the hosts' own files.
- **R2, projects stay apart.** A session of project P gets, in session output and summary input, no text stored under project Q. Exceptions: `memory_recall` with `project` and `memory_get` of an id of Q, while the [conditions for another project](../../specs/knowledge.md#another-project) hold; the line on another project, which carries its name and a count; what the session itself then says or writes of what it read. A refused read says the same as one of an id that does not exist.
- **R3, no turn lost, none taken twice.** Every turn row that was committed ends in exactly one way: one applied outcome, `written` or `skip`, whose snapshot held the row as it was, deletes it in its own transaction; or it is removed for a cause that the contract names (no eligible text, the second malformed answer of its unit, retention, memory off, forget, purge, clear, prune of its work, `skipped_legacy`, what does not fit the input). No two applied outcomes hold the same row. After idle time and the end of the host no row is left open or waiting but one that a pause, a guard of a provider or a hold of policy keeps. A prompt that was never captured is outside the rule, and an input may be sent more than once.
- **R4, nothing expired is served.** No session output at `:now` holds an item, a goal, an entry or a document whose expiry has passed, a turn past retention, or a recent turn closed more than 24 hours before. Exceptions: `memory_get` by id, which gives an expired item of its own project with its state until the grace ends; what an accepted step back of the clock makes live again.

Item 1 of the lifetime rules in storage says that the id lookup shares the live predicate; its table, [mcp-tools](../../specs/mcp-tools.md) and the code give an expired item within the grace. The sentence is corrected.

## 2. The clock as an argument

The entry points of the tools, of memory off and of the read of another project take the time as an argument, as hooks, ticks and the command line do; the tools' methods pass the machine's clock, read once for a call where the code allows it. `decision_upsert` and `memory_forget` get functions that a test can call, as the other three have. Behavior stays but for one thing that may be seen: a call that waited has one time and not several. Where a later reading is needed for a rule (`:now` after a wait for the catch-up), it stays a reading of its own, through a clock that is passed in.

## 3. The test

Its own test program, `tests/invariants.rs`, debug builds only; what it shares with the suite (the `Lab` of `tests/suite/digest.rs`) moves to `tests/common/` unchanged.

1. **Driver.** One thread, one `Core` for a sequence, a clock that the driver moves, a scripted summarizer that can run queued events inside its call, transcripts whose file times follow that clock. A generator of its own of a few lines; a sequence is fixed by its seed. After a hook the driver runs the work that the daemon would run then, at once or after some further events.
2. **Events**, over two projects and a third of the same name as one of them, two worktrees of one project, up to four sessions of both hosts: start (each `source`), prompt, further message, answer of the question tool, stop with and without an answer, a hook that is captured late or never; recall, get, upsert (each kind, standing, by `id`), retire, forget by an agent; the command line's write, forget, restore, purge, project close, handoff end, restore and clear; `handoff_edit` with entries, with another work and with a new one; memory off; a summary that writes, skips, fails, answers malformed once and twice, late or stale; the clock forward by minutes, days and months, and back under and over a day; tick and prune; a stop and a new start of the daemon; a loss of everything after the last commit.
3. **Marks.** Every text that the driver writes holds a word of its own, from a list, in the form of plain words, so that neither redaction nor the word rules of the summarizer treat it in a way of its own. What the scripted summarizer writes holds its own mark and the driver notes whose marks its input had.
4. **Model.** Of each mark: project, kind, chain, last writing and renewing time, and whether it is forgotten or purged and when; of each session: project, memory on or off, names that the user typed; of each turn: the calls that held it, their outcomes, and the causes that the driver itself gave. Expiry is a bound taken from the tables of the contract. The model copies no decision of the product: it knows no work, ranking, budget or label. What an exception allows is counted under its name and not passed over in silence.
5. **Checks** after every event, over all session output and summary input since the one before, and by asking: recall and get for the marks and ids that must not be seen, a start of a new session in each project, and reads of the database for R1 after a purge and for R3. At the end of a sequence idle time passes, the hosts end, checks run, and R3's last part is asked.
6. **Every window.** Beside the random orders, one session with up to three closed turns and one call: each interfering event at each of the probe points from the snapshot to the apply, with each outcome of the call, all of them, under the same checks.
7. **A failure** prints its seed and the shortest sequence that deletion finds.
8. **Reached.** The program counts events, pairs of events that follow each other, named states (a forget during a call; a forget with waiting turns of a session that was shown the item; a restore within and after the grace; a purge with a turn open; an expiry during a call; memory off during a call; a typed name with the project closed, with two of that name and with its own; one worktree id under two projects; a turn unit after a malformed answer, whole and disturbed; an answer late and stale; a restart between the transactions of a hook; each step of the clock) and uses of each exception. The run in `cargo test` fails when a named state or a check was never reached.

In `cargo test` it takes fixed seeds and at most 15 seconds on a developer's computer with the rest of the suite's settings; the number of seeds is set by that. `MEMBATON_TEST_SEEDS=<from>..<to>` and a length run more.

## 4. Faults on purpose

`scripts/invariant_faults.py` holds at least 20 faults, each a text of one source file and its replacement, at least four to each rule, its boundaries and exceptions among them: the generation and the tombstones of a forget, turns that a forget consumes, entries that record an item, the deadline of a restore, the state and project filters of search, get and delta, the typed name and the closed project, the version of a consumed turn, the order guard of a capture, consumption on failure, `>=` for `>` at an expiry, the 24 hours, the step back of the clock. It works in a temporary clone with a build folder of its own, never in the repository; a text that does not occur exactly once is an error and not a find. For each it builds, runs the test of 3 with the seeds of `cargo test` and says caught, by which check and seed, or missed. The faults are written before the run and by someone who has not tuned the test on them. A missed one is told in status: the driver or a check is widened and all run again, or it is shown to change nothing that the rule speaks of. No check is made narrower for it.

## 5. Defects

1. **A unit that a move of work splits.** When [turns go to another work](../../specs/summarizer-runs.md#input-specific-failure), by `handoff_edit` or by the binding of a session, and one of them is in a retry unit, the unit ends and its rows count from zero, as with a changed row; today each part keeps the count, and one malformed answer drops a turn.
2. **A prompt captured after the Stop of its own turn.** When the hook of a prompt registers, and its session's Stop registers and finds no row before the prompt is captured, the row stays open for ever: the transcript has nothing after its anchor. The capture now closes its row in the same transaction when the session's Stop is newer than the prompt's registration, with that time and as a close by a prompt does, and marks the session as waiting. The answer of that Stop is lost, a known limit that the contract names; a later Stop can still set one.
3. Any other defect that the test finds is corrected in this change when a contract says what is right, its failing sequence first as a test of its own. Where the contract is silent or two places disagree on what a user would see, the owner is asked. Each is named in status.

## 6. A killed process

One test, `#[ignore]`d and run once with the load tests: a real daemon with a stub of a backend over HTTP takes hooks, writes, forgets and summaries from several clients; it is killed without warning at least 20 times at random moments and started again. At the end R3 holds over what the daemon had answered, no forgotten mark is served, and the database is sound.

## 7. Runs and what may be said

- The seeds of `cargo test`, the windows of 3.6 and the faults of 4 run once at the end; a long run by hand of at least 10,000 sequences of 80 events, or 8 hours, whichever is first. A failure there is a defect or a fault of the test, and both are told.
- The result is one sentence with its numbers: sequences, events, named states and pairs reached, faults caught of those put in, defects found and corrected, and the exceptions beside it. It is not said that the rules are proven or that no defect is left.
- Measured numbers stay in private evidence and in status; what is published is asked at T5.

## 8. Checks

Clippy and the whole `cargo test` once after integration; the load tests once with the test of 6, since capture and `handoff_edit` change. No host, start path, summarizer instruction or schema changes. No release belongs to this change.
