# 0034 Knowledge items: Spec

Builds stage T1 of [knowledge](../../specs/knowledge.md), which holds the rules, the rulings of [U246](../../specs/decisions.md#u246) included; this file says how they are built. "Item" means a row of any kind but `checkpoint`.

## 1. Store: schema 14

The `memory` table stays the one store: ids, standing rules, delivery and search already stand on it. Its `CHECK`s cannot be altered, so the migration builds the table again, after the usual single backup and in the usual one write transaction with the version rechecked:

- `PRAGMA foreign_keys` is set off and read back before the transaction begins (inside one it has no effect, and dropping the parent would empty the child tables), and set on again on every path. A fresh database takes the same way.
- Create the new table, copy every row with its id and values, drop the old one, rename the new one, carry the `AUTOINCREMENT` value, make the indexes and triggers again. Before the commit the row counts of `memory_source`, `decision_attest` and `decision_flag` equal those before, and `foreign_key_check` is empty.
- No row and no existing column is dropped. `tombstone` is built again in the same way for its new key type.

| Where | New |
| --- | --- |
| `memory.kind` | also `fact`, `lesson`, `reference`, `preference`; an item may have no topic; `standing=1` needs a topic and the kind `decision` or `preference`, and a `preference` is always standing |
| `memory` | `words` (search words or NULL); `verification` (`confirmed`, `anchored`, `unverified`); `thread` (the chain: the id of its first row; NULL on a checkpoint); `aside` (1: stored beside the active item in a conflict); `conflict_id` (the other item, no foreign key) |
| `item_anchor` | `memory_id` (cascade), number, `path`, `lines`, `sha`, `first_sha` |
| `item_shown` | key `(host, session_id, memory_id)`, cascading from the session and the item: which session was given which item |
| `tombstone.key_type` | also `text` |
| `scope.forget_gen` | set from `meta.next_seq` by every forget and purge of the project |
| `handoff`, `handoff_item` | `goal_expires_ms` and `lapsed`; `expires_ms` |

- Partial unique indexes: one active row with `aside=0` and one with `aside=1` per chain, one active `aside=0` row per topic of a project. Two partial indexes over active items, on the title and on the first 64 characters of the body, serve item 7's equality. An index whose condition changes changes together with every `INDEXED BY` that names it.
- Migrated decisions keep id, text, revision, writer, times, expiry and standing mark. `thread` is the smallest id of the topic's rows. Standing ones and those of `trust='user'` are `confirmed`, the others `unverified`; none has words or anchors. Checkpoints change in nothing.
- A migrated goal or entry expires at `min(its document's expiry, max(its own last edit + retention.checkpoint, :now + retention.grace))`, so nothing visible before the upgrade disappears within the grace. The document's own expiry follows by item 7.

## 2. Writing

`decision_upsert` keeps its name, so hosts' stored permissions hold, and takes four more arguments: `kind`, `id` (the item this one replaces), `words` and `anchors` (`path`, `line`, `lines`). `topic_key` becomes optional.

- A write with neither `id` nor `topic_key` starts a new item. With `id`, the new row keeps the topic of the item it replaces; a `topic_key` given beside it must be that topic, or, when the item has none, one that no retained row of the project holds. An omitted `kind` is that of the active item, else `decision`.
- `words` is one line of at most 160 characters, sanitized, redacted and checked for language with title and body. Limits reject, never cut.
- Preferences and `standing: true` need a topic and follow the [standing rules](../../specs/storage.md#standing-decisions) unchanged. A `preference` that would not be standing (no strong quote, a limit, `standing: false`) is refused with the same fixed codes, never stored as an ordinary item. A standing topic takes only those two kinds. Promotion by repetition stays for decisions.
- The CLI writes `decision`, `fact`, `lesson` and `reference`: `membaton add <kind> <title> <body|-> [--topic <topic>] [--replace <id>] [--words <words>]`; `decision add` stays. It refuses `preference`.

**The active item of a chain** is its live row, the `aside=0` one first. Each transaction that writes on, retires or forgets rows of a chain settles it first: expired active rows become superseded, and when no live `aside=0` row is left, the live row aside takes its place (`aside=0`, no `conflict_id`). Prune does the same for every chain it deletes from. A topic finds its chain through any retained row, so a write after expiry, retirement or supersession continues the topic's `thread`.

**Order of a write**, in one transaction after git, the quote check and the anchor reads:

1. Retransmission, tombstones, CLI and standing protection as today. An agent's write whose title and body have a live `text` tombstone is refused as forgotten.
2. A wrong `id`, `expected_revision` or `expected_state`: refused with the current id, revision and state. While a chain is in conflict, the id and revision of either side are current.
3. The chain is in conflict (both rows live): a write that is not `confirmed` is refused, naming both ids; a `confirmed` one replaces both.
4. The write equals the active item in kind, title, body and evidence and earns no verification: nothing is stored, the answer is the active item with `unchanged: true`. Given words that differ replace the item's words and index in place, since words are no evidence.
5. The active item is `confirmed` and the write is not: one that says the same (kind, title, body) stores nothing, as in step 4; any other is stored with `aside=1` and `conflict_id` the active item, which stays as it is.
6. The write is not `confirmed`, names neither `id` nor `expected_revision`, and its session is another than the item's writer, began before the item was recorded and has no `item_shown` row for it: stored aside, each row naming the other.
7. Otherwise the new row supersedes the active one.

Every new row takes the chain's next revision, and its chain start while the chain has a live row. The contract's rule on older sources has no writer before T2.

## 3. Verification and lifetime

- A write is `confirmed` by a verified user quote or by the CLI, else `anchored` when it has anchors and all were read, else `unverified`.
- `verified_ms` moves to now only for `confirmed` and `anchored`. A changed `HEAD` no longer does. Expiry is `min(verified_ms + retention.decision, chain start + 365 days)`. An `unverified` row in a chain with a live row, superseding it or stored aside, takes that row's `verified_ms` and at most its expiry.
- The verification values `conflicted` and `drifted` are worked out at each read and never stored; the stored conflict, drift and age flags of standing items are apart from them and stay. An item is conflicted while the row in `conflict_id` is active and unexpired, so expiry, retirement or a forget of that row ends it. Only an `anchored` item drifts.
- Retiring by topic ends every active row of the chain, by id that row.

## 4. Anchors

- On a write the daemon reads each cited run of lines from the bound worktree, outside the database connection: at most 5 anchors of 1 to 200 lines, a relative path without `..` that git tracks, through no reparse point, a UTF-8 text file of at most 1 MiB. Any other case refuses the write and names the anchor by number. A path that redaction would change is refused.
- `sha` is the SHA-256 of the concatenated SHA-256 digests of the lines, each without its line end, so CRLF and LF are equal; `first_sha` is the first line's digest. No text of the file is stored. The anchor holds when any run of that many lines has the digest; only runs that begin with the first line's digest are hashed.
- A read checks the anchors of the `anchored` items it may show, against the reading session's worktree: it reads the candidates, releases the connection, reads the files, then composes the answer in its serving transaction and uses a result only for a row it still serves. All checks of one answer share 200 ms, looked at before each file and every 1,000 runs within one; what is not finished counts as not checked, and is shown as `anchored`. An unreadable path is no evidence. An absent file or run is drift. Nothing is written.

## 5. Reading

- `memory_recall` takes up to three further wordings (`also`) beside `query`. Each is searched alone as today; the first ten results of each are joined by the sum of `1 / (60 + rank)`, ties by best rank, then the newer. `more` is true when the joined list exceeds `limit` or a wording has an eleventh result. A `query` that is a single identifier keeps the exact recall and ignores `also`. `kinds` takes every kind.
- Search text is title, body and words. The answer never holds the words. Each item's entry adds `verification` (`confirmed`, `anchored`, `unverified`, `drifted`, `conflicted`) and, when conflicted, `conflicts_with`. The rank of a corrected decision stays and is not extended to the other kinds.
- `memory_get` adds, for every item, verification, `conflicts_with`, its origin (host, session, time) and each anchor's path, line count and whether it holds here. `membaton show` prints the same, `membaton list` marks conflicted items.
- **Start block and prompt delta.** They carry `decision` items as today, and `preference` items with the standing decisions. An ordinary decision that is conflicted, or drifted in this worktree, is left out; it still counts in "N more decisions", and a delta's cursor passes it. Facts, lessons and references are never carried. The expiry notices stay on decisions.
- Every start block, delta, recall, detail and handoff document given to a session records its items, and the items its entries record, in `item_shown` before the answer leaves. When that fails, a tool call fails; a hook answers without the block, as for any database error.

## 6. Forgetting

- The set is every row of the chain and, as today, what descends from it; the plan and confirmation stay. Each distinct title and body among its rows without a topic leaves a `text` tombstone: their digest after NFC, lowercasing and joining runs of whitespace. A restore removes them. A topic is protected by its topic tombstone. A restore is refused, as today, when an active row holds the place of one it would bring back.
- In the same transaction: the handoff entries that record a row of the set go (item 7), `forget_gen` changes, and the closed turns waiting in every session that wrote a row of the set or has an `item_shown` row for one are consumed without a summary, as `handoff clear` consumes a worktree's. Open turns go on, as there. The answer adds `entries_removed` and `turns_consumed`; the CLI prints both. Purge keeps its wider reach.
- A summary run reads `forget_gen` with its snapshot; a different value when it applies its result drops the result as a lost snapshot does, with the call counted. Turns that were not consumed are summarized again.
- The copy warning stays while the project has a document with a goal or an entry that records no item.

## 7. The handoff document

- **Renewal.** The goal and each entry expire `retention.checkpoint` after their own last edit. Adding text a live entry already holds, or setting the goal it has while that is live, is no edit; text equal to an expired entry takes that entry's place. A deletion renews nothing. `handoff.expires_ms` is the latest expiry of what the document holds, or, when it holds nothing, its last edit plus `retention.checkpoint`; every edit and every cut (forget, correction, exclusion) works it out again. The document is live, restarted and deleted by it as today.
- **Hidden.** An expired goal or entry is in no answer, injection or summarizer input and counts toward no limit; `remove` still takes its id. Prune deletes it `retention.grace` after its expiry, without a revision. `retention apply` works each out again, never earlier than `:now`, then the document's, and counts each.
- **No open or next items.** The line appears only when `open` and `next` hold no row at all and `lapsed` is 0. Prune sets `lapsed` when it deletes an expired row of the two; only a clear and a restart set it to 0.
- **Copies.** An entry records an item in `source_memory_id` when an agent's added text begins with `mem:<id> ` (the mark is not stored; an id that is no live item of the project refuses the edit), or when its stored text equals the title or the body of a live item. The equality is looked for when either of the two is written. The goal records none.
- A new row with another title or body, a retirement or a forget deletes the entries that record the item in that transaction, one revision per document. A new row with the same title and body takes them over; settling a chain deletes none. A restore brings no entry back.
- An entry whose item is conflicted, or drifted in the document's worktree, is left out of injected documents; `handoff_edit` and `handoff show` show it with ` (conflicted)` or ` (drifted)` after its id. It still counts as an open or next entry and toward the limits.

## 8. Tool texts and cost

The server instruction asks for lasting decisions, costly facts and lessons. All prose is at 298 of its 300 estimated tokens, so bounds and enums that the schema can carry (`maxLength`, `pattern`, `enum`) move there from the parameter texts, and each new argument gets a few words at most. The code keeps checking every bound with its fixed message, and `memory_recall` and `handoff_edit` read their arguments as the other two writers do, so no refusal echoes what the caller sent. The prose limits of [mcp-tools](../../specs/mcp-tools.md) stay; the size of the serialized list before and after goes to the evidence, and the shape digest is pinned again.

## 9. Doctor and settings

Doctor counts live items by kind, the share without words, and conflicted items. `limits.warn_decisions_per_project` counts live agent items of every kind; `limits.decisions_per_project` counts decisions and preferences. No new setting.

## 10. Evaluation

- The search fixture is committed under `eval/` unchanged from the T0 set: 480 records with their words, words for the 105 records already there, 200 questions, their rewrites. A test computes E1 to E3 and fails below a mark. It also reports, without a mark, the question alone and the share of questions without an answer that still get entries.
- The 4,000 further records of E3, and those up to 10,000 for its latency, are made from the fixture by a fixed seed. Latency is measured in a release build on an otherwise idle machine, each call once with all its wordings; the shared test helpers do not compile in release today and are fixed for it.
- E4, E5, E6 (isolation), E8, E13 and E14 are tests over the public tools and a moved clock. A missed mark is reported and stops the change; the mark is not moved.

## 11. Tests

- **Migration:** from every older schema; ids, the id sequence, child rows, FTS integrity; the expiry of migrated goals and entries; a failure rolls back; an older exe refuses.
- **Writes:** each refusal and each step of item 2 in sessions of both hosts; in particular a chain whose `aside=0` row expired, was retired by id or was pruned, then written by a session that knows the other row and by one that does not. An item written on one host is recalled on the other through the daemon.
- **Anchors:** an absolute, drive-relative or `..` path, an untracked or non-UTF-8 file, one over 1 MiB, a reparse point, a sixth anchor, 201 lines, a path redaction would change; a file whose check runs out of time.
- **Reading:** `more` with several wordings, an identifier with `also`, words in no answer, no echo in a refusal of `memory_recall` or `handoff_edit`, a failed `item_shown` write.
- **Forget and handoff:** the text tombstone of every row of a chain and its removal by a restore; a run in flight; a `mem:` id that is no live item; equality in both orders; `lapsed` after a removal; text equal to an expired entry; a cut that renews nothing; `retention apply` at a shorter retention. After `memory off`, no tool, injection or document serves the session or what it wrote into a document.
- **Load:** the existing set, with conflicts now possible on contended topics, a recall with four wordings and a handoff edit at 10,000 items.
- Existing assertions change only where this spec changes the rule: a new `HEAD` renewing a decision, an unaware session overwriting one, whole-document renewal, the tools' schema digest and the counts of `retention apply`.

## 12. Contracts

[storage](../../specs/storage.md), [mcp-tools](../../specs/mcp-tools.md), [search](../../specs/search.md), [injection](../../specs/injection.md), [scope-session](../../specs/scope-session.md) (items outside Git), [delivery](../../specs/delivery.md), [summarizer-runs](../../specs/summarizer-runs.md), [cli](../../specs/cli.md), [distribution](../../specs/distribution.md), [settings](../../specs/settings.md), the README and the affected lines of [decisions](../../specs/decisions.md) follow with the step that builds each part, and the head of [knowledge](../../specs/knowledge.md) then says that T1 is built.
