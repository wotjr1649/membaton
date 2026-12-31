# 0088 The rest of T2: Spec

Contracts: [knowledge](../../specs/knowledge.md), [storage](../../specs/storage.md#handoff-documents) (Copies), [items](../../specs/summarizer-runs.md#items), [MCP tools](../../specs/mcp-tools.md), [CLI](../../specs/cli.md#memory-commands), [evaluation](../../specs/evaluation.md). The owner's rulings: [U360](../../specs/decisions.md#u360), [U368](../../specs/decisions.md#u368). No schema, API level, setting or instruction changes.

## 1. Copies in other words

**1.1 When.** In the transaction, and right after the entries that record a row have followed it or gone ([storage](../../specs/storage.md#handoff-documents), Copies): when a write by anyone supersedes an item with another body, when an item is retired, and when one is forgotten or purged. A write stored aside, one that stores nothing, an expiry, a settling, a restore and memory off look for no copy.

**1.2 Where.** The entries of `agreed` and `tried` that record no item, in every work of the project, ended ones included. The goal, `changed`, `open` and `next` hold tasks and are left alone. Nothing is stored about a likeness: an entry that is no copy at that moment stays as it was, and what is injected does not depend on it.

**1.3 A copy.** An entry *says* an item when, with words and numbers as [Items](../../specs/summarizer-runs.md#items) rules 2 and 5 define them:

- it has at least three different words;
- at least 60 of 100 of its different words are words of the item's title or body;
- each number in it stands whole in the title or body.

**1.4 After a correction** an entry goes only when it says the old item and holds the old value:

- The words of the old body and those of the new one are aligned by a longest common subsequence. A *place* is a run of old words between two aligned ones (or an end) with the new words that stand between the same two. It counts when it has one to six old words and at least one new one: a longer one is a rewording, one without new words a loss, and neither says which value changed.
- A side is *held* by an entry when at least half of the side's own words, those that the other side lacks, are in it, each equal or [alike](../../specs/summarizer-runs.md#check-call), and, where they have numbers, at least one of these stands whole in it. A side without a word of its own is not held.
- The entry goes when it holds the old side of a place and not the new side.

So an entry that restates only an unchanged part stays, and so does one that already has the new value.

**1.5 After a retirement or a forget** an entry goes when it says one of the retired or forgotten rows, superseded ones of the chain included.

**1.6 How.** As the entries that record the row: one revision to a document, by the writer of the change, no restore. `entries_removed` of a forget counts them; the note on documents that may hold copies stays, since a copy can be missed. A plan of a forget does not count them, as it does not count the others.

**1.7 Known limits.** A copy in another language, one that shares fewer words, one under three words and one whose item was reworded as a whole stay. An entry that goes takes with it what it said beside the item, up to four words of ten. A wrong correction of an item now also takes the copies that were still right.

## 2. Search words from agents

`words` becomes a required field in the schema of `decision_upsert`, with its text as it is. The daemon still takes a call without it, since a session that began before the update has the old schema, and stores the item without words. The CLI's `--words` stays optional. Nothing fills the words of an item that lacks them ([U368](../../specs/decisions.md#u368)); doctor goes on showing their share.

## 3. Until when an item held

`membaton show` of a superseded item that was not retired prints `since <local time> until <local time>, replaced by <id>` in the place of `since <local time>`: the source time and the id of the row that replaced it, which is the row of its chain with the next higher revision that is not stored aside. Without such a row the line stays as it is. `memory_get` does not change: its `until` is the time of deletion.

## 4. What shows that 1 works

Free of paid runs, judged by script. A *case* is an item, what happens to it (a correction with the new text, a retirement or a forget) and entries of other works, each marked as one that must go or must stay.

- **Cases to build with:** at least 20, by one author.
- **Sealed cases:** at least 60 entries that must go and 90 that must stay, about half in Korean, by an author who sees neither this section nor the code, only what a case is and that copies are worded as a colleague would. At least 40 of those that must stay are close: the unchanged part of the corrected item, the new value already there, another rule on the same subject with the same number, a rule of two parts. A second reader checks each mark; one in doubt is dropped before the run. They are fixed by hash and run once, on the finished code.
- **Marks:** at most 1 of the entries that must stay goes, and at least half of those that must go do. When a mark is missed the rule does not ship and the owner is asked.
- **On real wording:** the answers of 0086's proof are at hand. One reader names, for 200 `agreed` entries drawn by a seed from states that hold an item, the item that says the same, if any, and whether the entry holds a rule that this item lacks. The share of true copies that 1.3 finds, and of other entries that it takes for copies, is reported to the owner without a mark.

The cases stay in the repository as a test.

## 5. E1 at T2

*Paid*; the owner approves it apart, once the harness has run from freeze to count with fakes and is reviewed.

- **Questions.** 60 records are drawn from the fixture by a seed; a model of another vendor sees their titles and bodies, never search words, and writes one question to each, 35 in the record's language and 25 in the other, each with three rewrites. A second reader drops a question that its record does not answer and adds every other record that answers it. At least 50 must be left.
- **Words.** For the 585 records the first backend and model of the owner's settings writes `words` under the sentence of the product's instruction on them, word for word, 15 records to a call and no question in sight. A call that fails or leaves out a record is asked again once; a record without words then has none.
- **Marks**, with these words and today's search: recall@5 at least 0.90 over the natural questions of both languages, on the 120 old and the new ones together and on the new ones alone; at least 0.85 on those in the other language, old and new together; [E2](../../specs/evaluation.md#scenarios) as it stands. The result with the fixture's words and the result of the question alone are reported beside them.
- **[U241](../../specs/decisions.md#u241).** The owner is asked again about a local model when the first mark is missed. Joining a model's results can add 0.05 only where recall@5 is 0.95 or less: above that no model is run. From 0.90 to 0.95 the spike with local models, which has to download them, is asked for apart.

It says how the product's words serve search, not how good they are inside a whole summary, where the model has more to do.

## 6. Verdicts

Status names the test and the result of each T2 scenario of [evaluation](../../specs/evaluation.md#scenarios): E4 (its script, with 1 in it; the paid part stands as met by 0039 and 0041, no instruction having changed here), E5, E7, E13, and E1 and E2 by 5. E12: the fixed cost has its test; the report of 14 days and the cap ([U243](../../specs/decisions.md#u243)) come on or after 2027-01-07 as a dated act of their own, and the change may close before it.

## 7. Contracts

At the close: storage (Copies) takes 1; knowledge gets the source columns as the form of `derived_from` and no relation between items, "until" as the time of the replacement, words asked of agents instead of filled later, and the program instead of the summarizer as the one that finds copies; mcp-tools takes 2, cli takes 3, evaluation the marks of 4 and the questions of 5.

## 8. Checks

As [process](../../specs/process.md#checks) says. The database's write paths change, so the load tests run once after integration.
