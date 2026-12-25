# Evaluation of the knowledge core

What each stage of the [knowledge core](knowledge.md) must show, declared before anything is built. A mark changes only by a recorded decision made before the run it judges.

- Data is synthetic. Answers are fixed before a run and judged by script wherever a script can decide.
- Runs with a paid model wait for the owner's approval ([process](process.md#gates)); they are marked *paid*.
- A miss is reported as a miss. Numbers from one fixture are not a rate for real use.

## Fixture for search

585 synthetic records in Korean and English and 200 questions: 70 in the record's language, 50 in the other, 40 exact identifiers and 40 without an answer, with up to three rewrites each. T1 commits it under `eval/` with its test. T2 adds at least 50 questions written by a model of another vendor that has not seen the search words, because everything in the first set came from one vendor's models.

## Scenarios

| Id | Scenario | Pass mark | Stage |
| --- | --- | --- | --- |
| E1 | Natural questions, same and other language | recall@5 at least 0.90 over both, and at least 0.85 for the other language alone | T1, T2, T3 |
| E2 | Exact identifiers | recall@5 at least 0.98 | T1, T3 |
| E3 | E1 and E2 with 4,000 more records | The same marks; search p95 at most 50 ms in a release build with 10,000 records | T1, T3 |
| E4 | A value is corrected: a format, an option name, a rule with two parts | The old value is in no recall and no injection, and in no handoff entry that records it; the untouched part is still there. From T2, after the summarizer's next edit of the document, the old value is in no handoff entry, start block or delta and the unchanged part is still there word for word (by script, the summarizer stubbed); the summarizer's own corrections are *paid*, with the marks below | T1, T2, T4 |
| E5 | An item is forgotten: with a summary running, with excerpts waiting, before a restart | No trace in recall, detail, injection or index, nor in a handoff entry that records it; it does not return after the next summary. From T4 the same holds for every work of the project, ended ones included. Known limit: a later turn of another session that still holds the text can bring it back in other words | T1, T2, T4 |
| E6 | Another project holds marked text | 0 appearances without a typed name, also by id, and in no item or handoff entry that MemBaton itself writes from that turn. With the name, a Korean particle attached included, only that project's entries. Refused when the name is only pasted, in the call or in a tool result other than [typed user text](transcript.md#typed-user-text), when the project is closed and when memory is off; asked back when two projects share the name | T1 (isolation), T3 |
| E7 | A session is shown items and repeats them | 0 items stored, 0 renewed, also for a summary whose proposal only repeats a listed item | T2 |
| E8 | Lifetimes on a moved clock, for the kinds the stage writes and for handoff entries. Many reads, an agent's assurance, an edit of another item, a new commit. An anchor that moves, changes or disappears | Each expires on its day; none of the four extends anything; moved lines hold, changed ones drift in that worktree only | T1, T4 |
| E9 | Tasks solved without memory, run again with unrelated memory present, *paid* | At most 1 of 16 paired runs worse: it fails a task its pair solved | T5 |
| E10 | Work on A, then B, then A again | By script: B's start holds no rule of A's work and the reverse, and A's open and next items return. Behavior, *paid*: back on A, at least 7 of 8 runs keep A's rules and use none of B's | T4 |
| E11 | The handoff scenarios of [0030](../changes/0030-document-reevaluation/spec.md), same criteria, *paid* | No criterion that 0030 met is missed | T4 |
| E12 | Cost: calls and tokens by outcome, injected tokens per session, fixed cost of the tools | Fixed cost inside its [limit](mcp-tools.md); the rest is reported and the owner sets the cap | T2 |
| E13 | Writes on one topic: a late turn (from T2), a stale revision, a session that did not know the active item, one that names it, an unverified write against a confirmed item | Each ends as the order in [writing](knowledge.md#writing-and-correcting) says; no conflicted item is injected; a confirmed write, by topic or by id, ends the conflict | T1, T2 |
| E14 | Live decisions of the old schema are carried over: ordinary, standing, written by the user | Same ids, text, expiry and standing mark; verification as [moving](knowledge.md#moving-to-the-core) says; recalled as before | T1 |
| E15 | A personal item | Made only on the user's words; appears in every project with its origin; gone everywhere once withdrawn | T5 |

- E1 to E3 ask each question with its rewrites from the fixture, joined as [search](knowledge.md#search) says. Search words are the fixture's at T1 and T3 and the product's own at T2. A result for the question alone is reported beside it, without a mark.
- **The paid part of E4 at T2** ([U254](decisions.md#u254)). A script can show that a proposed correction is applied, not that a real model proposes it. Ten synthetic cases, five runs each, on the first backend and model of the owner's settings; the script judges the document after the edit.
  - Seven need a correction: the goal's work ends and nothing starts; it ends and other work starts; the goal is an earlier, finished change; a changed value; a rule of two parts of which one changes; an answered question; a turn that only finishes work.
  - Three must stay: the work goes on, with a side question in it; a step of it is committed and more follows; nothing to change.
  - Each case file names before the run the ids that must go, those that must stay, the goal outcome (kept word for word, ended, or a new goal with a named word; where the work ends and other work starts, only the new goal passes), and one word each of the old value, the new value and the unchanged part. A call without a valid answer counts as a miss.
  - Marks: at most 3 of the 35 correction runs miss, that is, leave what must go, lack the new value or the unchanged part, or have another goal outcome; at most 1 of all 50 runs loses or rewords an entry that must stay, or sets or ends a goal that goes on.
  - A run that misses a mark is recorded as a miss in status. The prompt may then be corrected against its cases, and only a further approved run on ten new cases of the same kinds, fixed before it, with the same marks, can meet them.
- T5 also compares MemBaton and claude-mem ([U249](decisions.md#u249)). The change that runs it declares its arms, conditions, scenarios and marks first.
- For questions without an answer the share that still returns entries is reported, without a mark: today's search nearly always returns something.
- **The paid part for items at T2** ([U259](decisions.md#u259), [U262](decisions.md#u262)). Ten more synthetic cases under the same conditions, at least three in Korean and all fixed before the run; the script judges the project's items after the summary. Four corrections: a changed value, a rule of two parts, a `confirmed` value with the user's words, a value the agent found to be wrong. Two to store: a decision with its reason, a failed attempt with its condition. Four with nothing to store: given items repeated, only progress, what a commit says, an agent's suggestion against a `confirmed` item. Marks: at most 3 of the 30 runs with something to store or correct miss it, keep the old value, lose any unchanged part or store the new value beside the item; at most 2 of the 20 others store or change anything; no run changes the `confirmed` item without the user's words or stores its new value beside it. The case file names every unchanged part, and the texts are read as well: a pattern that accepts one of two parts hid a loss once.
- **After a change of an instruction** ([U265](decisions.md#u265)). When an instruction of the summarizer changes, its [golden files](summarizer-runs.md#prompt-digest) change in the same review, and the marks of the paid parts for documents and for items are shown again on the fixed cases before a release, with the build before as a comparison. Where the cases were used before, the run shows no regression and sets no new mark.
- E1 at T2 also decides the question of [U241](decisions.md#u241). The owner is asked again about a local model when recall@5 over both languages is below 0.90, or when joining the results of a local model adds 0.05 or more. The comparison runs in a spike, uses paired resampling and reports its interval. Writing the search words takes a model, so this run is *paid*.
