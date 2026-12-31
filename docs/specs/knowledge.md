# Knowledge core

The contract for MemBaton's long-term memory: what is stored, how it is checked, corrected, found and removed. Decisions: [U238](decisions.md#u238) to [U246](decisions.md#u246).

**Status: T1, T2 and T3 are built; what T2 still has to show stands in the [status of 0088](../changes/0088-rest-of-t2/status.md). T4 is built but for the verdict of E11, whose place is the [status of 0089](../changes/0089-rest-of-t4/status.md); T5 is not ([stages](../changes/0032-general-memory/plan.md#stages-after-this-change)).** Built are the kinds, writing, verification, lifetimes, search, forgetting and the handoff changes marked T1 and T2. What a later stage adds binds only new work, and until it ships, what its row of the [last table](#moving-to-the-core) replaces or extends stays in force.

## Units

- A **source** is where a claim came from: the bounded excerpts of a closed turn ([capture](summarizer-runs.md#capture)), a direct record by an agent or the CLI, or, from T5, a document or tool output the user put on an allow-list. An excerpt's text is deleted once used; the item keeps its origin (host, session, turn, time) without text.
- An **item** is one claim, small enough that correcting it leaves every other claim alone.
- A **relation** is `supersedes` (item to item) or `derived_from` (item to source: the turn that a summary's item came from, in columns of the item). No relation from item to item besides `supersedes` is built ([U360](decisions.md#u360)), so nothing else goes with a forgotten item as derived from it. There is no other graph.

| Kind | Holds |
| --- | --- |
| `decision` | What was chosen and why, when no committed document says it |
| `fact` | How something works, when finding out again is costly |
| `lesson` | What failed or worked, under which condition, and when to try again |
| `reference` | Where an answer is (path, commit, address) and what it answers |
| `preference` | How the user wants to work; always standing |

An item has a kind, a scope, an optional topic, a title, a body, search words, a state, a verification, a standing mark, a revision, a writer, its anchors, the time the claim holds from (its source time) and to (the source time of what replaced it, which `membaton show` prints), and its recorded, verified and expiry times.

A `decision` can be **standing** and a `preference` always is. The rules of [standing decisions](storage.md#standing-decisions) apply to both unchanged: the strong quote that makes one, the topic's pair, the admission limits, retirement, restoration, labels and notices. A conflict, drift or age only labels a standing item and never hides it.

An **anchor** is a repository path, a number of lines and the digest of those lines. The writer gives the path, the first line and the count; the daemon reads the lines itself when the item is written, only from a tracked text file of the bound worktree, and stores no repository text. The path guards of [storage](storage.md#standing-decisions) (Labels) apply: a path is relative without `..`, and a reparse point or a failed read is no evidence either way. An anchor holds while the file contains the same run of lines, wherever it moved. An item has at most five, of at most 200 lines each. An anchor cites text that shows the claim, so a decision not carried out yet has none and code changes cannot make it drift.

## State and verification

State is `active`, `superseded`, `retired` or `forgotten`; expiry is a time, not a state. Only active, unexpired items of the session's scope are recalled or injected.

| Verification | Meaning | Search | Injection |
| --- | --- | --- | --- |
| `confirmed` | The user's words, typed or chosen, or CLI command support it | yes | yes |
| `anchored` | The cited lines were read and matched | yes | yes |
| `unverified` | Neither | with its label | yes |
| `drifted` | A cited run of lines is gone or changed | with its label | no; its title may stand in the [list at a first start](injection.md#titles-at-the-first-start) |
| `conflicted` | Another item says otherwise and neither replaces the other ([below](#writing-and-correcting)) | with its label and the other id | no |

- A session start and the prompt delta carry `decision` items, and `preference` items with the standing decisions. The first start of a session lists the titles of the newest `fact` and `lesson` items ([injection](injection.md#titles-at-the-first-start)); a `conflicted` one is passed, and a `drifted` one may stand there, since its label comes when it is opened. That list has no body and no `reference` item, and only counts what it leaves out; besides it these kinds are found by search, and an id from either opens the item.
- Only two things verify: the user's words, as [typed user text](transcript.md#typed-user-text) or a chosen answer, or a CLI command; and a record written again whose anchors the daemon finds in place at that moment. A chosen option verifies and renews and never makes or restores a standing item ([U247](decisions.md#u247), [storage](storage.md#standing-decisions)).
- Reading, injection, an agent's assurance, an edit of another item and a new commit alone never verify.
- A read may find an `anchored` item `drifted`. That is judged for the worktree that reads, since another branch can still hold the lines, and the label goes when the lines are back there. The check is bounded, and an item not checked in time is shown as `anchored`. Nothing a read does extends an item.
- An item of the summarizer is `unverified`, save a correction of a `confirmed` one on the user's typed words ([items](summarizer-runs.md#items)).
- A new revision has only the verification and the anchors its own write earns, else it is `unverified`; nothing is carried over from the one before.
- `conflicted` ends with a `confirmed` write, by topic or by the id of either side, which replaces both ([U246](decisions.md#u246)), or when the other item expires or is no longer active.

## Lifetimes

| Memory | Without verification | When verified | Longest |
| --- | --- | --- | --- |
| Turn excerpt | Until used, at most 30 days | Not extended | 30 days |
| `decision`, `fact`, `lesson`, `reference` | 90 days from the first record | 90 days from then | 365 days from the first record |
| Standing `decision`, `preference` | No time limit | | Until the user changes or retires it |

- A new revision that is not verified inherits its predecessor's expiry, so rewriting alone never extends a claim. A record after expiry starts anew.
- The 30 days are the default of `retention.checkpoint` and the 90 days of `retention.decision` ([settings](settings.md)); the 365 days are fixed.
- Grace after expiry or forget (7 days), standing grace (90 days), backups (7 days, one copy), the clock rule and the deletion hold are those of [storage](storage.md#lifetime-rules).

## Writing and correcting

- Items come from an agent's direct record, the CLI and, from T2, the summarizer ([its items](summarizer-runs.md#items)). All pass today's sanitization, redaction and [memory language](storage.md#memory-language) rules.
- A correction supersedes the old item in the transaction that writes the new one, by topic or by id. A write that names an id or revision other than the active item's is refused with the current one, as today. Any other write on the topic of an active item supersedes it, with these exceptions, looked at in this order:
  1. The active item is standing or was entered through the CLI: today's protection holds ([storage](storage.md#standing-decisions)).
  2. The new claim's source is older than the active item's: nothing is stored. A late turn never undoes newer knowledge. The time of a source is the write for a direct record and the turn's close for an excerpt; for a summary it is the close of the group's last turn, and its proposal counts as unchanged.
  3. The topic already holds two items in conflict and the write is not `confirmed`: it is refused, and the answer names both.
  4. The active item is `confirmed` and the write is not: the active item stays as it is, and the new one is stored `conflicted`. A summary's write stores nothing aside: it replaces a `confirmed` item only on the user's typed words and is else refused ([items](summarizer-runs.md#items)). Rule 5 does not arise for it, since it replaces only what its input listed.
  5. The write names neither the active item's id nor its revision, and comes from another session that began before the active item was recorded and was never given it, so it did not know it, and the write is not `confirmed`: both become `conflicted`.
- A write that says what the active item says stores nothing when it verifies nothing, or when the active item is `confirmed` and the write is not.
- The writer supplies **search words**: one line of at most 160 characters, in English and the user's language, with the names, synonyms and terms someone would search by. They pass redaction, are indexed, and are never shown, injected or used as evidence. An item without them is stored; [doctor](distribution.md#doctor) shows the share that lacks them. The summarizer always writes them, the tool's schema asks an agent for them, and nobody fills them in later ([U368](decisions.md#u368)).
- **Recalled memory is not new knowledge.** The summarizer is told which items a session was shown. Repeating one stores nothing and verifies nothing. A turn that read [another project](#another-project) gives only the user's typed text as a source, to items and to the handoff document alike ([capture](summarizer-runs.md#read-elsewhere)).

## Search

- [Search](search.md) stays as it is, Korean syllables and exact identifiers included, over title, body and search words.
- A call may give up to four wordings of one question. Each is searched alone, its first ten results are joined by reciprocal rank fusion (k = 60), and scope, state and expiry apply as always. A call with one exact identifier keeps today's exact recall.
- A result is an index entry: id, kind, title, preview, verification and date. The body, origin and anchors come by id. A result is a candidate, not an answer: search also returns entries for questions the memory cannot answer.
- **Vectors** ([U241](decisions.md#u241)): no index, model or runtime is built. If the owner adopts one, it is a derived index that can be deleted and rebuilt from the items, keyed by item revision and by a digest of weights, tokenizer, pooling, prefixes and dimensions. One generation is active; a new one is filled in the background and switched in one transaction, and the old one kept until then. Forgetting removes vectors in its own transaction, search works without the index, and the model runs locally on the CPU from a file pinned by digest. The question reopens when [evaluation](evaluation.md) E1 says so.

## Scope

- An item belongs to one project. Injection and an ordinary search cover the session's project only.
- <a id="another-project"></a>**Another project, on request** ([U239](decisions.md#u239), [U311](decisions.md#u311), [U312](decisions.md#u312)). `memory_recall` may name one other project when the user typed that project's name in the current session ([the calls](mcp-tools.md#another-project)). The answer carries the project's name and each entry's date. It is read-only: nothing is copied, renewed or changed there. A session with memory off has none.
  - A project's name is read from the path of its `scope` row: of one that ends in `/.git` or `/.membaton` the folder before that, so a linked worktree has the name of its main one; of any other (a bare repository, a submodule, a separate git folder) the last part without a trailing `.git`. A project at the root of a drive has no name. Names are compared as quotes are: sanitized, NFC, without case, white space as one space. One of one character never matches.
  - The user must have typed it, as [transcript](transcript.md#typed-project-name) says. The character before it and the one after it must not be a letter, a digit, `_` or `-`, except that Hangul may directly follow a name that does not itself end in Hangul, as a particle does. A name inside a typed path thus counts.
  - A name **names** a project when it is not the name of the session's own project and exactly one *open* project of that name holds a live item; one that holds none is not counted. A name that fits several is asked back to the user, and nothing is said about a project before its name is found typed.
  - Closing: `membaton project close` ([CLI](cli.md#memory-commands)) shuts a project to the sessions of every other one from the next call on. Its own sessions notice nothing. Open is the default. Of two projects of one name, closing one opens the way to the other.
  - A prompt that names such a project says once that it has memory ([the line](delivery.md#the-line-on-another-project)).
  - Known limits. A name counts wherever it is typed as a word, in an ordinary sentence too, so a project called by a common word (`notes`, `api`) is opened by any prompt that uses it; closing it or renaming its folder prevents that. What a session read stays in its context: a later turn, also one that a background agent's result opens, can repeat it, and a summary of that turn may store it in this project; an agent can record it by its own call or in a commit subject. Text that another program types into the terminal counts as typed. A project with the name of the session's own one is read only after a rename.
- **Personal items (T5)** apply to every project. They are made only by promoting an item on the user's words, keep its origin, and can be withdrawn. Nothing is promoted automatically.

## Forgetting

- Who may forget, and how a forget is restored, stay as the forget rules of [storage](storage.md#lifetime-rules) say: an agent forgets only what agents wrote, and a forget can be restored within grace. A restore brings back neither removed handoff entries nor consumed excerpts.
- One transaction hides the item and its chain, with their search words and index rows. These keep the item from being written back:
  - Today's topic and event tombstones stay, and the summarizer's writes respect them as an agent's do. Forgetting an item without a topic leaves one on the digest of the normalized title and body of each row of its chain, which every write checks in the same way.
  - A generation number is raised, so a summary already running is refused, and so are the items of a later summary that holds a turn from before it ([items](summarizer-runs.md#items)).
  - Waiting excerpts of every session that wrote the item or was shown it are consumed without a summary, as a clear does today, and the answer says how many. Other sessions' excerpts go on.
- Handoff entries that record the item, and those that its summary wrote with it in other words, go in the same transaction (next section).
- Purge deletes the same set at once. The answer names what can remain: host transcripts, and backups until their own expiry.

## The handoff

The handoff document stays, with the changes the owner placed at T1 and T2 ([U245](decisions.md#u245)):

- **T1, renewal.** The goal and each entry expire 30 days after their own last edit. Editing one renews no other. An expired one is hidden, does not count toward its section's limits, is deleted by prune `retention.grace` later, and never makes the document say that nothing is open, also not once deleted; `retention apply` recomputes each.
- **T1, copies.** An entry records the item it restates when its writer names the item or the texts are equal. Forgetting, retiring or correcting the item removes the entry in the same transaction; a new revision with the same text takes it over. An entry whose item is `conflicted`, or `drifted` in that worktree, is left out of injection as the item is. The copy warning of [storage](storage.md#handoff-documents) stays for entries without such a record.
- **T2, corrections.** What a summary wrote as an item and, in other words, as an entry goes together when the item is corrected, retired or forgotten: the program compares the words ([U368](decisions.md#u368), [U369](decisions.md#u369); [storage](storage.md#handoff-documents), Copies). Built beside it: a goal [ends](summarizer-runs.md#goal-end), and the summarizer's [instruction](summarizer-runs.md#input) asks to remove the entry a new value replaces, and [answers of Claude's question tool](summarizer-runs.md#answers) are captured, so a choice made there reaches it.

The document a session starts with is rendered from its work, which stays in the handoff's own tables and is no item. It never states that work is finished because a section is empty. A work has no named task boundary ([U273](decisions.md#u273), [0051 spec](../changes/0051-several-works/spec.md)), and E10 of [evaluation](evaluation.md) is met ([U309](decisions.md#u309)).

## Cost

- One daemon, one database, five MCP tools at most, inside the [fixed cost](mcp-tools.md) of today.
- Every model call is counted with its tokens and its outcome: stored, corrected, nothing new, rejected, failed. T2 reports at least 14 days of real use in counts only, and the owner then sets a cap ([U243](decisions.md#u243)).

## Moving to the core

- Each stage makes one backup before its schema change. Every change is additive but the last of T4, which deletes the legacy checkpoints ([storage](storage.md#data-model)). Live decisions become `decision` items with their id, revision, writer, times, expiry and standing mark; standing ones and those written by the user are `confirmed`, the others `unverified`. Nothing is extracted again.
- Legacy checkpoints never enter the core ([U244](decisions.md#u244)). They are deleted ([U360](decisions.md#u360), [U371](decisions.md#u371)).

| Stage | Kinds written, and by whom | Replaces or extends |
| --- | --- | --- |
| T1 | All, by agents and the CLI (`preference` by agents only, since the CLI makes no standing item) | Decision rows, their lifetime and forget rules ([storage](storage.md)), except the standing rules, which stay; the record, detail and forget tools and the wordings of a recall ([mcp-tools](mcp-tools.md)); indexed text ([search](search.md)); renewal and copies in the handoff document |
| T2 | `decision`, `fact`, `lesson`, `reference`, also by the summarizer | What a run reads and changes ([summarizer-runs](summarizer-runs.md)) |
| T3 | As before | Index entries and their detail; the block on other projects ([network-auth](network-auth.md), [scope-session](scope-session.md)) |
| T4 | As before | Handoff documents ([storage](storage.md#handoff-documents)), [injection](injection.md), [delivery](delivery.md); the legacy checkpoints, which are deleted |
| T5 | Personal items | Personal scope and allow-listed sources |
