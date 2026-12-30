# MemBaton

MemBaton is a Rust tool for native Windows 11 that lets Claude Code and Codex share what they learn while working on a project and retires memory that is stale or no longer valid. The memory holds what the repository and git do not: decisions, costly facts and lessons, references, your preferences, and for each work in a worktree a handoff of uncommitted changes, failed attempts, running work and the next step. It grew out of a ChatGPT conversation and is a proof of concept.

Built: the core library (storage, scope, lifetime rules, redaction, Korean bigram search, injection), the per-user daemon with its MCP tools, the Claude Code and Codex plugins (hooks and a stdio MCP relay), the installer with `setup`, `update`, `uninstall`, `autostart` and `doctor`, and the summarizer that edits the handoff document, with the `codex`, `claude`, `anthropic` and `openai` backends. The memory commands `decision add`, `add`, `list`, `show`, `forget`, `restore`, `forget --purge`, `handoff list`, `handoff show`, `handoff end`, `handoff restore`, `handoff clear`, `prune` and `retention apply`. Real-use measurement is pending.

Install in PowerShell; it checks the download, and setup asks before it changes something. Where MemBaton is set up already, it runs `membaton update`, which asks nothing:

```powershell
irm https://github.com/wotjr1649/membaton/releases/latest/download/install.ps1 | iex
```

- [Contracts](docs/specs/): [overview](docs/specs/overview.md), [decisions](docs/specs/decisions.md) and one file per topic
- [Change records](docs/changes/): one directory per change ID; each `status.md` says where it stands

## Session memory in the development build

To recall a specific name, ask for `getUser` or the full path `src/search/mod.rs`. If [exact recall](docs/specs/search.md) returns nothing, try separate terms such as `get user` to include related names.

To start without MemBaton, run `membaton memory codex exclude` in the worktree before opening a new Codex session. Use `claude` for Claude Code. Check the current default with `membaton memory codex status`. Run `membaton memory codex normal` to restore the default for new sessions. Existing sessions keep their own choice.

To stop using MemBaton in the current session, put `memory off` or `이번에는 기억 없이` alone on the first line of a prompt. Wait for confirmation. Pending summaries for this session are cancelled. Use a new session to resume memory. Previously saved memories and the host's own records remain. MemBaton cannot recall context or requests already sent. See [exclusion and recovery](docs/specs/scope-session.md#session-exclusion) for the limits on late hooks and copies.

### The hosts' own memory

Claude Code and Codex can keep a memory of their own. MemBaton reads and changes none of it, so a correction or a forget in MemBaton does not change what a host remembers. The hosts' documents say how to view it and turn it off: [Claude Code auto memory](https://code.claude.com/docs/en/memory#auto-memory) (`/memory`) and [Codex memories](https://learn.chatgpt.com/docs/customization/memories) (off by default; `/memories` controls the current chat).

### Picking up work

Each work in a worktree has one handoff document that Claude Code and Codex both edit, and a session is on one work at a time. The summarizer updates it from your closed turns, says which work they are about and can begin a new one when you turn to something else; an agent edits it with `handoff_edit`. When several sessions are on one work, the oldest turns that can be summarized go first, a summary takes nothing from what was written later, and the summary of a session that joined while another was at work there only adds and removes what is its own. You list the works with `membaton handoff list` and read one with `membaton handoff show --work <id>`. `membaton handoff clear --yes --work <id>` clears one; without `--work` it clears every work of the worktree. A document holds the goal and short items in five sections: what changed, what you decided (`agreed`: orders, formats, names, limits), what was tried, what is still open and the next steps. An item stays until an edit removes it, its section's limit drops the oldest (in `agreed`, first those that a memory item also says; `membaton doctor` counts what left), the memory item it restates is corrected, retired or forgotten, or it expires, 30 days after it was last written by default (`retention.checkpoint`). A document with nothing open or next says `No open or next items.` under its first line, unless something open only expired.

A work ends when the summarizer finds it done with nothing open or next and no session has a running or not yet summarized turn on it, or when you run `membaton handoff end <id>`. Until then the lists say `(said to be done)`, and no new session starts on it by itself. An ended work can be brought back with `membaton handoff restore <id>` until the last day that the list shows, by default 7 days after it ended or expired, whichever came first (`retention.grace`), as long as it holds something that has not expired; one that the summarizer ended also comes back with the next prompt of a session that was on it, when the agent opens it, or when an edit or a summary goes on in it. See [the contract](docs/specs/storage.md#handoff-documents).

With one live work that is not said to be done, a new session in the worktree with memory on starts with its document; after `/clear` in Claude Code the new session goes on with the work of the one before it while that is live. When several are live, a work stands back that a session left for another one, or that nobody touched while two hours were worked on others, and a new session starts with the document of the one that remains. A work stays while a session has a turn running on it, time away does not count, nothing is ended or deleted, and a work counts again as soon as it is opened, restored or worked on. When none or several remain, a session that is on none of them yet gets a list, and the agent is told to open the one you go on with, or to ask. A session that is on one starts with its document and, under it, the number and title of up to five others where there is room, else, and after a compaction, how many there are. A document comes with its head line (when it was last edited, by which host, how many turns of other sessions are not in it yet and, when git has moved since, where its last writer stopped) and, when there are any, the recent turns of other sessions, and a prompt carries it again when another session changed it. Nothing has to be typed to receive a handoff. The first start of a session also lists the titles of the project's newest facts and lessons, up to 20 of them as space allows, and says how many more facts, lessons and references a search can find. Old checkpoints from before the document stay readable with `membaton list` and `membaton show` until they expire; they are never injected.

### Finding a specific memory

Search for the identifier as it appears in your code. An exact `JobKey` can rank ahead of separate words such as `job key`. A small set of Korean and English technology names and Korean endings also works at query time, and an English word of four or more letters is also searched in its other number. The last result includes `"more": true` when additional eligible matches exist.

A period of past work is read with the `since` and `kinds` filters of `memory_recall`. The handoff document keeps no history of removed items, and a search never opens a transcript. See [past work](docs/specs/search.md#past-work).

### Automatic summaries

When you [configure a summarizer](docs/specs/summarizer-backends.md), MemBaton temporarily stores [filtered prompts and final answers](docs/specs/summarizer-runs.md#capture) in its local database, and [what you answer in Claude Code's question tool](docs/specs/summarizer-runs.md#answers) (the question, your answer and the chosen option's description). It sends them to the configured backend with git facts and relevant memory. The two API backends (`anthropic`, `openai`) have so far been tested against a local server only. Redaction can miss sensitive text. Closed turns wait for idle time or a handoff and are removed after consumption or when older than `retention.checkpoint`. A missing answer leaves the prompt alone. A malformed response is retried once on the same turns, then skipped and counted by `membaton doctor`.

To pause automatic summaries, set `summarizer.backends` to an empty list: nothing new is stored, and the turns, pending work and wait state already held stay until a backend is listed again or `retention.checkpoint` removes them. There are no daily or hourly call limits. A backend that fails three times in a row with a temporary error is not called for 15 minutes, or until the provider's reset time if that is later, and is then tried once. Meanwhile the next backend in the list takes the summaries, as it does at a usage limit; without one they wait. `membaton summarizer status` shows which backend takes the next summary, what holds the others back and until when. If `settings.json` still holds the removed `summarizer.daily_calls` set to 0 or to an invalid value, automatic calls stay stopped: the start notice and `membaton doctor` say so, and deleting that key resumes them (or empty `summarizer.backends` to pause on purpose). Any other value of that key only draws the unknown-key warning. See [limits](docs/specs/summarizer-runs.md#limits-setup-errors-and-notices).

The API backends cost money for each summary. MemBaton counts no money and cannot see a balance or whether a limit is set, so before you list one, set a monthly limit with the vendor (a listed API is also used while the backends before it rest after failures; `membaton summarizer status` shows it, and no start notice tells of the rest; a call that timed out can have been billed although the next backend is asked too): [Anthropic](https://platform.claude.com/docs/en/api/rate-limits#setting-your-own-spend-limit), [OpenAI](https://developers.openai.com/api/docs/guides/spend-limits). At that limit MemBaton stops the backend, goes to the next one in the list, and tries it again when the calendar month turns or after a successful `membaton summarizer test`. A plan can spend beyond its quota too: Claude's usage credits only when you switched them on, up to the monthly limit in Claude's settings; Codex goes on with credits you already bought, and nothing in it switches that off. Summaries with either plan hold once 95 percent of its quota is used, so the rest is left to your own work and most summaries stay clear of such credits; they go to the next backend in the list or wait until the quota resets. `summarizer.quota_hold_percent` (10 to 100) sets another share for both. Codex tells its use before a summary is sent, Claude only with a summary, so one more goes to Claude at the share and after each reset; a quota window that Claude does not name holds nothing.

### Local time

The CLI, `membaton doctor` and user notices use the Windows time zone. Times in Korea show `+09:00 KST`. If the zone is unavailable, the display says UTC. Stored times, logs and API timestamps stay in UTC.

Once-a-day notices, such as the summarizer's stop notice, show at most once per local day. Turning the clock back or changing zones does not repeat one earlier. See [local time](docs/specs/cli.md#local-time).

### Project knowledge

The store keeps one claim per item: a decision, a fact, a lesson, a reference (where an answer is) or a preference. An agent records one with `decision_upsert`, you with `membaton add <decision|fact|lesson|reference> <title> <body>`; only an agent makes a preference, from your words. To correct an item, write the new claim on its topic or with `--replace <id>`. `membaton forget <id>` removes it and the handoff entries that record it, and `membaton restore <id>` brings the item back within the grace period; a standing rule changes only through an agent with your words.

Your words, your CLI command or cited lines that match verify an item. Nothing extends an unverified one, not rewriting, reading or a new commit, so it lives shorter in practice. `conflicted` means two items disagree and neither replaced the other, until your words or the CLI settle it; `drifted` means the cited lines changed or are gone in this worktree. A session start and a prompt leave out an ordinary decision in either state, and search still finds it with that label. `membaton show <id>` says how an item was verified, who recorded it and whether its cited lines still hold. See [knowledge](docs/specs/knowledge.md) for the model and [storage](docs/specs/storage.md) for how it is stored.

### Looking into another project

A session reads the memory of its own project only. To have an agent look into another one, type that project's folder name in the session, for example "how did we solve this in my-other-repo?". The agent can then search that project with `memory_recall`, and only read it. A name in a paste that the host marks, in a tool result, in an option you picked or in what your editor has open or selected does not count, and neither does a run without you at the prompt (`claude -p`, `codex exec`). A paste without such a mark, which is every paste in Codex, cannot be told from typing and does count. When you first name a project with memory in a session, MemBaton adds one line that tells the agent so, for one project a prompt and where there is room. What the agent answers in a turn in which it was given an item of another project is not summarized into the project you are in. A later turn that repeats it can be, and the agent can still write it down itself.

The name counts wherever you type it as a word, also in an ordinary sentence. A project whose folder has a common name, such as `notes` or `api`, is therefore opened by any prompt that uses the word; close it if you do not want that.

If several other open projects with memory have that folder name, the agent is told to ask you; when only one of them is open, the name opens that one. A project with the same folder name as the one you are in cannot be read. `membaton project close` in a project's folder shuts it to the sessions of all others, `open` lets them in again and `status` shows which it is. See [knowledge](docs/specs/knowledge.md#another-project) for the rules and limits.

### Updating stored memories

Schema 20 adds room for the parts of the tokens of a summary call: reasoning, read from a cache and written to one. No text is added and no stored row changes. An older executable cannot open it.

Schema 19 adds room for when a work was left for another one or opened, for which edits wrote something and for when a session came to a worktree and got its work, and two indexes. No text is added and no stored row changes: a work that was left before the update stands back only once two hours were worked on others. An older executable cannot open it.

Schema 18 adds a mark for the memory items of which a session was given only the title, and an index for the list of titles at a start; no stored row changes. An older executable cannot open it.

Schema 17 adds room for when an entry, a goal or the end of a work happened and for which session was on a work when, without any text. It is filled from then on: what stood there before stays as it was and counts by its stored time. An older executable cannot open it.

Schema 16 keeps the handoff by work: each worktree's document becomes one work with its goal and entries as they were, and an older executable cannot open it.

Schema 15 only adds columns: an older executable cannot open it, and MemBaton now keeps just the newest upgrade backup, deleting it once it is older than `retention.backup` (7 days by default).

Schema 14 adds knowledge items: every stored decision, checkpoint and handoff document is kept, and decisions you entered or stated as lasting count as confirmed. An older executable cannot open schema 14.

Schema 13 creates no handoff document and removes the objects of the former task numbers: a worktree's document begins with its first edit after the upgrade, and the old checkpoints stay readable until they expire (they are never injected). Closed turns that are still waiting for a summary at the upgrade are kept; afterwards the usual rules handle them, so a run whose summary has nothing to add, or a turn with no usable text, consumes them without an edit, and the first edit that writes content creates the worktree's document. `membaton doctor` shows the pending count. An older executable cannot open a newer schema. The way back is to restore, by hand, the backup made before the upgrade; that loses the changes made since the backup.

A storage upgrade makes one backup before migrating the existing database. Reopening the current format does not create another migration backup. A backup can contain memories you later delete. Use `membaton doctor` to check backup counts, age and disk use.

## Repository layout

| Path | Contents |
| --- | --- |
| `docs/specs/` | Lasting contracts, one fact in one place |
| `docs/changes/` | Intent, spec, plan and status per change ID |
| `plugin/` | The Claude Code and Codex plugins (published through the marketplace) |
| `spikes/` | Host behaviour probes and re-runnable host checks, outside the product crate |
| `scripts/` | The installer template, the release script, the archive verifier and the runner for the breakaway tests |
| `.github/workflows/` | The release workflow, started by hand |
| `Cargo.toml`, `src/`, `tests/`, `examples/` | The single Rust crate |

Build and test with `cargo build` and `cargo test`; [AGENTS.md](AGENTS.md) lists the ignored tests and when to run them.

Agent instructions live in [AGENTS.md](AGENTS.md). Codex reads it; `CLAUDE.md` only imports it (`@AGENTS.md`), so Claude Code loads it also in sessions that cannot read `AGENTS.md` directly.

The verbatim conversation archive lives only in local checkouts under `docs/shared-chat/`, which Git ignores. It keeps the conversation as it was, including product details (stars, versions, licenses) as of that conversation; they are not current values. Where it exists, verify it without extra packages:

```powershell
python scripts/verify_archive.py
```
