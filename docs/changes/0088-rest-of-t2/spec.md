# 0088 The rest of T2: Spec

Contracts: [knowledge](../../specs/knowledge.md), [storage](../../specs/storage.md#handoff-documents) (Copies), [items](../../specs/summarizer-runs.md#items), [MCP tools](../../specs/mcp-tools.md), [CLI](../../specs/cli.md#memory-commands), [evaluation](../../specs/evaluation.md). The owner's rulings: [U360](../../specs/decisions.md#u360), [U368](../../specs/decisions.md#u368). No database schema, API level, setting or instruction changes.

## 1. Copies in other words

A guess removes no entry with a rule that the old item held and the new one lacks. What an entry says beside the item may go with it, at most four words of ten (1.8). What the rule cannot tell stays, as today.

**1.1 When.** In the transaction, and right after the entries that record a row have followed it or gone ([storage](../../specs/storage.md#handoff-documents), Copies): when a write supersedes a live item with another body, when an item is retired, and when one is forgotten. A confirmed write that ends a conflict supersedes two rows; each is compared with the new one. A write stored aside, one that stores nothing, a refused one, an expiry, a settling, a restore and memory off look for no copy, and a purge leaves no document.

**1.2 Where.** The unexpired entries of `agreed` and `tried` that record no item, in every unexpired document of the project, those of ended works included. The goal, `changed`, `open` and `next` hold tasks and are left alone. No likeness is stored, and what is injected does not depend on one.

**1.3 An entry says an item** when, with words and numbers as [Items](../../specs/summarizer-runs.md#items) rules 2 and 5 define them:

- it has at least three different words;
- at least 60 of 100 of its different words are words of the item's title or body;
- each number in it stands whole in the title or body.

The two numbers, three and 60, are set on the cases to build with (4) and written into status before the sealed cases are run; whoever sets them has not seen those. They may only rise.

**1.4 The places of a correction.** The words of the old body and those of the new one are aligned by a longest common subsequence; where two are equally long, the one that drops the old word first. A *place* is a run of old words between two aligned ones (or an end) with the new words that stand between the same two. A side's *own* words are its different words that the other side lacks; the old side's leave out those of at most three bytes that hold no digit. A place counts when it has one to six old words, an own word among them, and at least one new word: a longer run is a rewording, one without new words a loss, and a short old word (`and`, one syllable) says no value.

A word *is in* a text when a word there is equal or [alike](../../specs/summarizer-runs.md#check-call); one that holds a number, when a word of the text, by rule 2, holds that number whole with the same character after it within the word, or none after it in both: `30g씩` is in `30g`, `2시` is not in `2번`, and `5만` is in `5만 원`, since rule 2 takes `만` off both. A text *holds* a side when the side has an own word, at least half of its own words are in the text and, where some hold numbers, at least one of these.

**1.5 After a correction** an entry goes only when all of this is true:

1. It says the old item.
2. It holds the old side of a place that counts, and not the new side.
3. Every word that it shares with the old title and body, other than those of that place's old side and short ones, is in the new title or body too. So an entry that also holds a rule which the new item dropped stays, and so does one that holds two corrected values.
4. No live item of another chain says it by 1.3.
5. Its [position](../../specs/summarizer-runs.md#fresh-entries) is not later than the source of the write: for a summary the close of its group's last turn. What was said after the correction is not undone by it, however late the summary runs.
6. Where its basis is `user`, the correction is the user's too: a CLI write, a `confirmed` new row, or a summary in whose group one typed span of one `User:` entry that was sent holds the new side of that place and one of the two aligned words around it in the new body, short ones aside: `chase them after 7 days` for `after 14 days` that became `after 7 days`, not `fix the 7 failing tests`. What an agent found out, or a model made of it, removes no rule of the user. This follows the rule for items, that an unverified write does not replace the user's words.

**1.6 After a retirement or a forget** an entry goes when it says one of the item rows that are retired or forgotten, superseded ones of the chain included, and 1.5.4 holds. An entry whose basis is `user` goes on a retirement, which needs the user's words, and on a forget by the CLI, not on a forget by an agent, which needs none.

**1.7 How.** As the entries that record the row: one revision to a document, by the writer of the change, no restore. `entries_removed` of a forget counts them; the note on documents that may hold copies stays, since a copy can be missed. The plan of a forget does not count them, as it does not count the others. The cost: a session at work on such a document gets it whole at its next prompt, as after every edit by another, and keeps the old one in its context.

**1.8 Known limits.**

- Copies that stay: one in another language; one that shares fewer words or has under three; an old value of one short word (`two`); a number followed by another character (`14-day` for `14 days`); one that holds two corrected values; a value of more than six words, or an item reworded as a whole; a new body so short that every old word is found again in it (`after 7 days instead of 14 days`); a correction of the title alone; an entry of the user after a correction that the user did not say, or said without the item's own word next to the value (`make it 2`, or that word with another ending), and after an agent's forget; one that a second item with the old value still says.
- An entry that goes takes with it what it said beside the item, at most four words of ten. On the real wording of 4 none of the four entries that hold a rule beside the copy came near the 60.
- An entry with the same number and another unit (`3시간` for `3시`, `5도` for `5만`) can count as holding the value.
- A summary that misreads a value which the user did type removes the user's entry too, as [U257](../../specs/decisions.md#u257) accepts for the item. So does a typed span that holds the value and the word beside it in another sense (`after the 7 tests pass`), which is rare.
- A rule of the user that was meant for one work alone goes when the user gives another value for the same words in another work, as the item itself is then corrected for the whole project.

## 2. Search words from agents

`words` becomes a required field in the schema of `decision_upsert`, with its text as it is. The daemon still takes a call without it, since a session that began before the update has the old schema, and stores the item without words. The CLI's `--words` stays optional. Nothing fills the words of an item that lacks them ([U368](../../specs/decisions.md#u368)); doctor goes on showing their share.

## 3. Until when an item held

`membaton show` of a superseded item prints `since <local time> until <local time>, replaced by <id>` in the place of `since <local time>`: the source time and the id of the row whose write superseded it. That is the row of its chain with a higher revision that is neither aside nor forgotten and was recorded at the moment when this one's state changed, the lowest such revision; and the shown item had not expired by that moment: its expiry is later. Without such a row (retired, expired and settled, restored, the replacement deleted) the line stays as it is. `memory_get` does not change: its `until` is the time of deletion.

## 4. What shows that 1 works

Free of paid runs, judged by script. A *case* is an item, what happens to it (a correction with the new text, a retirement or a forget) and entries of other works. An entry must **go** when what it says is the old value, alone or with what the corrected item still says, or, after a retirement or a forget, what the item said. It must **stay** when it does not say the old value, or says it together with a rule that the old item held and the new one lacks.

- **Cases to build with:** at least 20, by one author, with every shape that the audit of this spec found.
- **Sealed cases:** at least 60 entries that must go and 90 that must stay, about half in Korean, in cases of which at least three of four are corrections. Of those that must stay at least 12 each are: an unchanged part of the corrected item; the new value already there; another rule on the same subject with the same value; the old value together with a rule that the old item held and the new item lacks. Entries that hold the old value and a rule which no item held are a group of their own, at least 10, reported without a mark.
- **Who.** Agents of the working session write and check them, on the owner's plan, with no call to Codex or an API. The author's brief gives what a case is, the two definitions above, the kinds and their numbers, and that entries are worded as a colleague would note them, not as the item is. The author and the second reader work without this section, section 1, the code and the build cases. The reader checks each mark against the definitions; one in doubt is dropped, but none for being mixed.
- **The run** holds fixed what a case does not say: every entry has the basis `agent` and an earlier position, the correction is an agent's, the documents are live and the project has no other item.
- **Once.** They are fixed by hash and run on the finished code after its review. A change of the code of 1 after that needs new sealed cases.
- **Marks:** at most 1 of the entries that must stay goes, and at least half of those that must go do. When a mark is missed the rule does not ship and the owner is asked.
- **On real wording:** one reader has named, for 200 `agreed` entries drawn by a seed from the answers of 0086's proof, the item of the same answer that says the same, if any, and whether the entry holds a rule that this item lacks. The share of copies that the product's 1.3 finds, and of other pairs that it takes for copies, is told to the owner without a mark.

The cases stay in the repository as a test. What only the code's surroundings decide (1.5.4 to 1.5.6, ended works, expiry, the order in the outcome) has tests of its own.

## 5. E1 at T2

*Paid*; the owner approves it apart, once the harness has run from freeze to count with fakes and is reviewed. The vendor of the fixture's texts is recorded with the harness first. Asked for: 39 calls for the words and at most 39 repeats, at most 6 for the questions, and the second reader, who is an agent of the session.

- **Questions.** 60 records are drawn from the fixture by a seed. A model of another vendor than that of the fixture and of the words' writer sees their titles and bodies, never search words, and writes one question to each, 35 in the record's language and 25 in the other, each with three rewrites. A second reader drops a question that its record does not answer, adds every other record that answers it, and drops one with more than five. At least 50 must be left. As in the fixture, a question scores the share of its records among the first five.
- **Words.** For the 585 records the first backend and model of the owner's settings writes `words` under the sentence of the summarizer's instruction on them, word for word, with Korean as the user's language, 15 records to a call and no question in sight. A call that fails or leaves out a record is asked again once; a record without words then has none.
- **Marks**, with these words and today's search: recall@5 at least 0.90 over the natural questions of both languages, on the 120 old and the new ones together and on the new ones alone; at least 0.85 on those in the other language, old and new together. Reported beside them: the identifiers (E2), the fixture's words, and the question alone.
- **[U241](../../specs/decisions.md#u241)**, judged on old and new together. The owner is asked again about a local model when the first mark is missed. Joining a model's results can add 0.05 only where recall@5 is 0.95 or less: above that no model is run. From 0.90 to 0.95 the spike with local models, which has to download them, is asked for apart.

It says how the product's words serve search. It does not say how good they are inside a whole summary, where the model has more to do, nor how good those are that agents write under 2.

## 6. Verdicts

Status names the test and the result of each T2 scenario of [evaluation](../../specs/evaluation.md#scenarios):

- E4 by its script, with 1 in it; E5, E7 and E13 by theirs; E1 by 5.
- E4's paid parts, for documents and for items: their own marks were met by the instructions of 0039 and 0041. Later ones missed one or another ([0044](../0044-handoff-defects/status.md), [0052](../0052-works-evaluation/status.md), [0053](../0053-codex-tools-and-step-orders/status.md)), each told to the owner. They were not run on today's instruction, which 0065 wrote; [U330](../../specs/decisions.md#u330) let its runs stand in for one release. What judged today's instruction is 0086's proof, 160 sealed cases of twenty kinds, corrections among them, by other marks. Whether that stands in for them, or they are run again (paid), is asked with the run of 5. Until then status says "not judged on the current instruction".
- E12: the fixed cost has its test. The report of 14 days and the cap ([U243](../../specs/decisions.md#u243)) come on or after 2027-01-07, 14 days after the first version whose summaries write items came into use, as a dated act of their own.

The change may close before E12's report; T2 is then open for it, and for E1 and E4's paid parts when the owner has not ruled on them or not approved a run.

## 7. Contracts

At the close: storage (Copies) takes 1. Knowledge says of `derived_from` that it is an item's source columns, with no relation between items, and so in Forgetting that nothing derived goes; "until" as the time of the replacement; words asked of agents instead of filled later; and the program instead of the summarizer as the one that finds copies. Mcp-tools takes 2, cli takes 3, evaluation the marks of 4 and the questions of 5.

## 8. Checks

As [process](../../specs/process.md#checks) says. The database's write paths change, so the load tests run once after integration.
