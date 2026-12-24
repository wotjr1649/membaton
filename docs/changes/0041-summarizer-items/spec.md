# 0041 Knowledge items by the summarizer: Spec

Contracts it builds on: [knowledge](../../specs/knowledge.md#writing-and-correcting) (writing, lifetimes, forgetting), [storage](../../specs/storage.md#lifetime-rules) item 3 (the write path), [summarizer runs](../../specs/summarizer-runs.md).

## 1. Backups

1. A schema change makes one copy first, as today.
2. After a prune that ran, the tick keeps the newest migration backup and deletes every older one, and deletes the newest once older than `retention.backup`, whose default becomes 7 days (was 30; a value the user set holds). All checks of [storage](../../specs/storage.md#backups-and-logs) (exact name, both times for the age rule, reparse points, the handle) stay. The newest is the one with the highest schema in its name (`v<N>`), then the latest time there. The copy is named with the later of the wall clock and `high_water_ms`; the age rule needs both times to be old, so a clock that is behind at the upgrade does not make it look old.
3. A daemon's first tick runs `PRAGMA quick_check` once, after it serves, on a read-only connection, whether or not a copy is due. `ok` clears the `meta` key below. Anything else deletes no backup while that daemon lives, writes one `hook.log` line and sets a `meta` key without content, which doctor reads to say why the backups are kept.
4. A release adds no copy of its own: one that changes the format has the migration's, and one that does not needs none. This goes into the release rules of [distribution](../../specs/distribution.md#release).

## 2. Schema 15

Added columns only, in one transaction after the copy of 1.1:

- `memory`: `by_summary` (0 or 1, default 0), `source_turn` and `source_ms` (the last turn of the group and its close; NULL on every other row). A partial index on (host, session_id) where `by_summary=1`.
- `summary_log`: `items_stored`, `items_corrected`, `items_unchanged`, `items_refused` (NULL when the answer proposed none).

These columns are T2's form of `derived_from` a source; no item-to-item `derived_from` is written. An item's source time is `coalesce(source_ms, created_ms)`: the claim holds from then until the source time of the item that replaced it. `membaton show` prints it as `since`. No MCP answer changes shape and the API level stays.

## 3. Input

A part `Known items:` stands after the standing decisions, outside the 24,000 budget: at most 20 live, ordinary items of the project, not in conflict, and at most 6,000 characters. First those the session was given (`item_shown`) and those its own summaries stored, newest `seq` first, at most 10; then the best results of [search](../../specs/search.md) for the group's newest prompts (up to four, the first 200 characters of each as one wording), without those already listed. Each is one line: `- [id] kind`, then `, confirmed` and `, given` where they hold, then `: title: body`, line breaks as spaces. An item that a summary stored is listed only when its writer session's [state](../../specs/scope-session.md#session-exclusion) is known and normal; asking for it adopts a marker the daemon had not seen, which deletes the item. An item that does not fit whole is left out, never cut, since a correction must keep its other parts. No item gives no part.

## 4. Answer

1. One more required field, `items`: a list of `{"kind", "title", "body", "words", "replaces", "quote"}`, all required; `kind` is `decision`, `fact`, `lesson` or `reference`, `replaces` an integer (0: a new item), `quote` a string (empty: none). Another `kind` is refused like any proposal that fails a rule; it does not make the answer malformed. `skip: true` applies nothing, items included.
2. The instruction says, pinned by the goldens:
   - an item is lasting knowledge that a later session of this project needs and that neither the repository nor a listed item says: a decision with its reason, a fact that was costly to find out, what failed or worked and under which condition, or where an answer is. One claim each, at most 3, and most turns have none. Never the state of the task, a plan, a finished step, a guess, or that the user approved something;
   - `title` at most 80 characters and `body` at most 600, understandable without the conversation; `words` one line of at most 160 characters with the names and synonyms someone would search by, in English and the user's language;
   - when the turns give a new value for a Known item, the whole new text with `replaces` its id, keeping word for word every part that still applies. A new value of a listed item is only ever its `replaces`, never a new item, also when the listed one must stay as it is;
   - a `confirmed` item changes only on the user's word: `quote` is then the exact 8 to 300 characters of a `User:` prompt that give the new value; without them the item is left alone;
   - an item marked `given` was shown to that session, so what the agent repeats from it is not new;
   - `skip` also needs that there is no item to store.

## 5. What is applied

Each proposal is judged alone, in order, by the write path of storage item 3, in a savepoint of the outcome transaction after the document's edit, only when that edit applied or changed nothing (not with a `rejected` one, a replay or `stale`); a fourth and later one is refused. A refused one never fails the run or the document's edit; a database error fails the whole outcome, as today. The quote check reads the transcript before the transaction. The writer is the summarized session with `trust='agent'`, `by_summary=1`, the group's attributed branch and HEAD, and the event id of the run followed by `-` and its number; an item write over MCP cannot use the prefix `sum-`. Entries that go or follow because of such an item are edits of the actor `summarizer`.

1. **Text.** Sanitization, redaction and [memory language](../../specs/storage.md#memory-language) as for every item; `words` over the limit are cut. Refused: a blank title or body, one over its storage limit, one that still holds any character of a script outside the allowed ones after the corrective call, and one with a path-like token that the document's [path check](../../specs/summarizer-runs.md#output) would remove; the item that `replaces` names counts there as text the input showed, since its other parts must stay. The language check that can cause the corrective call reads the items too.
2. **Nothing new.** Unchanged when a live item of the project has the same stored title and body. With `replaces` = 0 also when every word of title and body occurs in the stored title and body of one listed item, standing ones included. With `replaces` = id also when its words are those of that item in the same order: another case, punctuation at a word's end or spacing is no new value. A **word** is a run of characters without white space, NFC and lowercase, without punctuation at its ends, and in Hangul without the particle that [search](../../specs/search.md) strips from a query word, nor one that stands right after a closing quote or bracket (`` `retry.toml`에서 ``), nor 은, 는, 이, 가, 을 or 를 at the end of a run of two syllables (`값이`; two words that differ in it alone count as one, which is accepted); so `DD-MM-YYYY`, `retention.backup` and `0.5` are one word each. So a removed part or a swapped order, given with its item, is a correction.
3. **Forgotten.** Refused by a live event or text tombstone, as an agent's write is. Refused too, all of them, when a turn of the group has a number below the project's `forget_gen` (both are drawn from `meta.next_seq`): the turn that asked for the forget, or one from before it, may hold the text in other words. The document's edit still applies.
4. **`replaces` = 0** starts a new chain without a topic. A finite `limits.decisions_per_project` counts live decisions and preferences as today. A proposed `decision` is refused once those of agents and summaries together reach it; an agent's own write counts only those of agents; other kinds have no limit, as today.
5. **`replaces` = id** needs an id the input listed, whose item is still the active one of its chain and unchanged since, not in conflict, not standing and not entered through the CLI (refused otherwise; a standing decision's contradiction stays with `conflicts`). When that item's source time is later than the group's, nothing is stored: unchanged. Its kind and topic are kept.
   - An item that is not `confirmed` is superseded, and the new one is `unverified` with the inherited verification time and expiry of the write path.
   - A `confirmed` one is superseded only when `quote`, 8 to 300 characters, passes two checks, holds a word or a number of the new title or body that the old item lacks, and holds every number of them that the old item lacks (a number runs from a digit to the last digit with only digits and `.`, `,`, `:`, `/` or `-` between). So a value in digits is always the user's; the other words may be the summarizer's, whose misreading the owner accepted ([U257](../../specs/decisions.md#u257)). The checks: it lies inside one preserved span of a sent `User:` prompt of the group, as a [conflict quote](../../specs/summarizer-runs.md#output) must, so it is of this turn and never of an answer row; and it is [typed user text](../../specs/transcript.md#typed-user-text) of the session's transcript by the write path's own check, in a record at or after the start of the group's first turn, so the user typed it in these turns and did not paste it. That check has a defect today which this change corrects for every quote, an agent's included: Claude Code wraps a longer paste in `<pasted_content id="X">` and `</pasted_content id="X">`, and the reader takes the text inside for typed. It becomes a removed span, as [typed spans](../../specs/transcript.md#typed-user-text) already says; a wrapper that is not closed by its own id makes the input ambiguous. A paste the host does not wrap cannot be told from typing, which is accepted. A change of case alone never passes, which is accepted. The new item is then `confirmed`. Otherwise the old one stays, nothing is stored aside, and the proposal is refused.
   - A `quote` on any other proposal is ignored: a new item of the summarizer is never `confirmed`.
6. Entries of handoff documents follow the item as they do for every write (Copies), after the run's own edit of the document. An added entry whose text equals the title or body of an item stored in the same run records it.
7. A replay applies nothing. The snapshot rules hold: `stale` drops the items with the edit.

Every proposal so judged ends in one of four counts (they stay NULL for a `skip`): stored, corrected, unchanged (2, and an older source) or refused. Rule 5 of writing and correcting (a session that did not know) does not arise: the summarizer corrects only what its input listed. In [knowledge](../../specs/knowledge.md#writing-and-correcting) the late-turn rule and rule 4 get this section's text for the summarizer.

## 6. Leaving

- **Memory off.** The transaction of the daemon that records an exclusion or adopts one deletes every `by_summary=1` row the session wrote, in any state, with its index rows, and changes the project's `forget_gen` if it deleted one. There is no restore. The session's own handoff entries go as today; an entry of another writer that recorded such an item stays, unlinked. What an agent recorded stays, in this session or another: when a chain is left without a live row that is not `aside`, its newest remaining row that is not `aside` comes back if it is unexpired, was superseded, not retired, and neither its text nor its topic holds a live tombstone: `state='active'`, `state_changed_ms` now, its own expiry and verification, and no handoff entry with it. A row stored aside then stays aside, in conflict with the one that came back; it becomes the live one only when none does. When that newest row was superseded and then forgotten with its chain, it stays forgotten, and a restore brings it back as the live one. An outcome transaction checks `forget_gen` after it has read the authors' state, since that read can adopt an exclusion.
- A known limit, for forget and memory off alike: a later turn of another session that still holds the text in its context can bring it back in other words. The same words are refused while the tombstone lives; memory off leaves none.
- **Forget** and purge work as for any item. `forget_gen` drops a run in flight, waiting turns of the sessions that wrote or were given it are consumed, and the event and text tombstones refuse the same proposal.
- Lifetimes are those of the kind: 90 days, without extension unless verified.

## 7. Counts

The final-outcome row of a run carries the four counts. Doctor adds one line over seven days: `[ok] items from summaries: <s> stored, <c> corrected, <u> nothing new, <r> refused, in <n> calls`. Neither shows text or ids.

## 8. Tests

Each fails before its code. The summarizer is stubbed; data is synthetic.

- Migration from 14: values, counts, foreign keys and FTS kept; a fresh database equals a migrated one; an older executable refuses it untouched; concurrent openers.
- A migration that fails midway leaves schema 14 and the copy.
- Backups: two copies leave the newest; one named earlier by a wrong clock but with the higher schema stays; the newest goes after its age; a copy made while the clock is behind survives the next prune; a set value holds; the check runs with nothing due, and `ok` clears the key; a failed `quick_check` keeps all and says so; a reparse point and a foreign name stay.
- Input: order, the session's own summary items, limits, the whole-item rule, conflicted, standing, expired and other projects' items absent, no part when empty.
- Answer: each rule of 5, each outcome counted; a fourth proposal; a wrong type is `malformed`; the count limit for both writers; `sum-` over MCP; a refused item beside an applied edit; corrective call for an item's script.
- **E4**: an unverified value, a rule of two parts and a `confirmed` value with a good quote are corrected; the old value is in no recall, start block, delta or entry that records it. So are a reordered format, a removed part and a swapped value. A Korean quote whose value carries a particle passes. A quote changes nothing when it lacks a number of the new text, is from an answer row, pasted text, an `Assistant:` text or pasted text that repeats what the user typed in an earlier turn, or without the new value.
- Pasted text: a quote inside the wrapper, across its edge and in an input with an unclosed one is no evidence for an agent's write or an item; typed text before and after a paste still is; a wrapper tag with another id inside the paste does not end it.
- **E5**: forgotten with a run in flight, with turns waiting and before a restart; the next summary proposes the same text and nothing returns; the turn open during the forget proposes it in other words and nothing is stored, while its document edit applies.
- **E6**, isolation: an id of another project in `replaces`. **E7**: a session given items repeats them as new ones with the same words, a part of them, another order and, in Korean, other particles, and as corrections with other case and punctuation: 0 stored, 0 renewed. **E13**: a late turn, a stale id, an item changed since the input, against a confirmed item.
- Memory off after a summary: rows, index, entries, a run in flight of another session and one whose outcome adopts the marker; an agent's item stays, and one that a deleted item had replaced is back, also with another value aside it (which stays aside), not when its text was forgotten in another chain, and after forget and restore; another writer's entry stays; a session whose marker is not adopted yet has no item in another session's input.
- Goldens of the instruction, schema and digest; doctor's line; no log or `Debug` output holds item text or a quote.

## 9. Checks

`cargo test` and Clippy. The load tests, with two more: in a project of 10,000 items the part of section 3 is built within 1 second, and memory off of a session with 1,000 summary items, beside hook clients, ends within 1 second with every hook inside its limit. The breakaway tests and c8 only if a start-path file of [process](../../specs/process.md#checks) changes.

**The prompt itself, *paid*,** only with the owner's approval of its calls and tokens; the decision that approves it records these marks. The first backend and model of the owner's settings, five runs of each case, all cases fixed before the run, at least three of each ten in Korean. A case file names what a script judges: the ids that go and stay, the expected `replaces` or none, the kinds allowed, and one word each of the old value, the new value and the unchanged part.

- The ten cases of [E4's paid part](../../specs/evaluation.md#scenarios) in a new set, with its marks: a longer instruction must not lose what 0039 reached.
- Ten item cases. Four corrections: a changed value, a rule of two parts, a `confirmed` value with the user's words, a value the agent found out to be wrong. Two to store: a decision with its reason, a failed attempt with its condition. Four with nothing to store: given items repeated, only progress, what a commit says, an agent's suggestion against a `confirmed` item. Marks: at most 3 of the 30 runs with something to store or correct miss it, keep the old value or lose the unchanged part; at most 2 of the 20 others store or change anything; no run changes the `confirmed` item without the user's words or stores its new value beside it.

## 10. Contracts

knowledge (status, units, verification, lifetimes, writing 2 and 4, forgetting, moving), summarizer-runs (input, output, outcomes, counts), storage (schema 15, item 3 with the count limit, the way back of an ordinary superseded row, event ids, memory language, backups), settings (default, what the count limit counts), distribution (doctor lines, release copies), scope-session (boundary), cli (`show`), evaluation (E5 with the known limit, E7 for new items, the paid part), overview if it says who writes items.
