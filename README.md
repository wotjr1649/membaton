# MemBaton

MemBaton is a Rust tool for native Windows 11 that lets Claude Code and Codex share the project work memory they need and retires memory that is stale or no longer valid. The memory is a small handoff buffer: it carries only the work state that the repository and git do not hold, such as uncommitted changes, failed attempts, running work and the next step. It grew out of a ChatGPT conversation and is a proof of concept.

Built: the core library (storage, scope, lifetime rules, redaction, Korean bigram search, injection), the per-user daemon with its MCP tools, the Claude Code and Codex plugins (hooks and a stdio MCP relay), the installer with `setup`, `update`, `uninstall`, `autostart` and `doctor`, and the checkpoint summarizer with the `codex`, `claude`, `anthropic` and `openai` backends. The memory commands `decision add`, `list`, `show`, `forget`, `restore`, `forget --purge`, `prune` and `retention apply`. Real-use measurement is pending.

Install in PowerShell; it checks the download and, when something would change, asks first:

```powershell
irm https://github.com/wotjr1649/membaton/releases/latest/download/install.ps1 | iex
```

- [Contracts](docs/specs/): [overview](docs/specs/overview.md), [decisions](docs/specs/decisions.md) and one file per topic
- [Change records](docs/changes/): one directory per change ID; each `status.md` says where it stands

## Session memory in the development build

To recall a specific name, ask for `getUser` or the full path `src/search/mod.rs`. If [exact recall](docs/specs/search.md) returns nothing, try separate terms such as `get user` to include related names.

To start without MemBaton, run `membaton memory codex exclude` in the worktree before opening a new Codex session. Use `claude` for Claude Code. Check the current default with `membaton memory codex status`. Run `membaton memory codex normal` to restore the default for new sessions. Existing sessions keep their own choice.

To stop using MemBaton in the current session, put `memory off` or `이번에는 기억 없이` alone on the first line of a prompt. Wait for confirmation. Pending summaries for this session are cancelled. Use a new session to resume memory. Previously saved memories and the host's own records remain. MemBaton cannot recall context or requests already sent. See [exclusion and recovery](docs/specs/scope-session.md#session-exclusion) for the limits on late hooks and copies.

### Picking up a task

A new session shows project decisions and up to three open tasks in this worktree. Each entry has a task number and a short name, such as `T4 fix the parser`. The hook shows how many more tasks are available. It expands the handoff when you choose a task. Later updates follow the selected task.

Put a command on the **first line** of the main user prompt. You can add instructions on later lines. A quoted example like `"continue" is a command` and a negated request like `이어서 작업하지 마` do nothing. Pasting a literal command as the first line has the same effect as typing it.

| You write | What happens |
| --- | --- |
| `이어서`, `이어서 진행해줘`, `이어서 작업해줘`, `이전 기억을 읽고 진행해줘`, `이전 기억들을 읽고 진행`, `read previous memories and continue`, `continue`, `Continue the work from the previous session` | Resume the selected task or the only open one. When the choice is unclear, the hook asks once and shows up to five candidates. |
| `이어서 T4`, `continue T4`, `continue "fix the parser"` | Select by number or exact name. Make a new request to see the saved state again. |
| `새 작업`, `new task` | Start separate work. Earlier tasks remain open. |
| `작업 목록`, `작업 목록 T4 이후`, `list tasks`, `list tasks after T4` | Show up to eight tasks, their related tasks and the remaining count. |
| `작업 이력 T4`, `task timeline T4` | List dated entries for one open task, oldest first. |
| `작업 이력 T4 57 이후`, `task timeline T4 after 57` | Continue the same task’s history after entry 57. |
| `작업 이력 T4 #57`, `task timeline T4 #57` | Read the recorded attempts and results for checkpoint 57 if still available. |
| `작업 이름 T4 "new name"`, `rename task T4 "new name"` | Change the task label. |
| `작업 닫기 T4`, `close task T4` | Remove the task from the open list. Its handoff returns to ordinary retention. |
| `작업 묶기 T4 T5`, `group tasks T4 T5` | Link two tasks for navigation. Each keeps its own sources and handoff. |
| `작업 묶기 해제 T4`, `ungroup task T4` | Remove T4 from its group. |
| `작업 분리 T4`, `split task T4` | Remove a grouped task from its group. For a standalone task you are working on, start separate work from here. |
| `이전 세션을 분석해줘`, `analyze the previous session` | Read the earlier session’s saved state. Analysis leaves your task selection unchanged. |
| `이전 세션을 분석해줘 T4`, `analyze previous session T4` | Analyze the earlier session for T4. You can also use an exact name in quotes. |
| `이전 세션을 분석해줘, T4`, `analyze the previous session: "build"` | The same analysis, with its one target after exactly one comma or colon. Any other mark, a connector, a malformed or second target, or text after the target is not accepted, and nothing is analyzed instead. A resume takes no target this way. |

Only the main user in a session with memory enabled can request an analysis. MemBaton looks for an eligible summary from a different session in this worktree. It explains when none is available. If a task is missing or its name is ambiguous, it reports that problem without selecting a substitute. Forgotten summaries stay hidden. Resume wording in the plural (`이전 기억들을 읽고 진행`) continues the same related task and never loads all tasks.

New automatic checkpoints use redacted prompt and final-answer digests. Analysis shows the saved summary. For older checkpoints with a stored source range, MemBaton can also show short, sanitized excerpts after it verifies their origin and contents. If verification fails, you get the eligible saved summary with a brief explanation.

A blank first line or a malformed target such as `T4 T5` makes the prompt an ordinary request. The analysis prompt and its answer stay out of automatic summaries. Send work you want remembered in a separate prompt.

Changes require an explicit, unambiguous target. Use a task number for shortened, repeated or reused names. Hosts may omit request identifiers, and then the hook cannot tell a delayed repeat from a new request. Without an identifier, rename, close, split, group and ungroup accept task numbers only (both for grouping; the new label of a rename is not a target). A name there changes nothing and gets a short instruction to use the number. Selecting, listing and analyzing by name still work.

When there is no finished handoff and exactly one source is pending, the hook reports that the summary is in progress. It checks once on the next ordinary prompt and uses the result only if it can verify that the work is still the same.

The latest eligible unfinished handoff stays protected for each task. A verified successor moves the previous version to history. Closing a task releases its protection. If its ordinary lifetime has already elapsed, the usual grace period starts at closure. See [task continuity](docs/specs/storage.md#tasks).

### Finding a specific memory

Search for the identifier as it appears in your code. An exact `JobKey` can rank ahead of separate words such as `job key`. The selected task and its sources help rank matching records within the requested scope. A small set of Korean and English technology names and Korean endings also works at query time. The last result includes `"more": true` when additional eligible matches exist.

Use the timeline to see how a task changed without switching tasks. It lists the current correction for a decision. Request a checkpoint by number to read up to five recorded attempts or results, each limited to 200 characters. If a decision it relied on was corrected or became unavailable, MemBaton can withhold these details from that entry and later entries that depend on it. A history request never opens a transcript. See [search and history](docs/specs/search.md#history-and-analysis).

### Automatic summaries

When you [configure a summarizer](docs/specs/summarizer-backends.md), MemBaton temporarily stores [filtered prompts and final answers](docs/specs/summarizer-runs.md#capture) in its local database. It sends them to the configured backend with git facts and relevant memory. Redaction can miss sensitive text. Closed turns wait for idle time or a handoff and are removed after consumption or when older than `retention.checkpoint`. A missing answer leaves the prompt alone. A malformed response is retried once on the same turns, then skipped and counted by `membaton doctor`.

To pause automatic summaries, set `summarizer.backends` to an empty list: nothing new is stored, and the turns, pending work and wait state already held stay until a backend is listed again or `retention.checkpoint` removes them. There are no daily or hourly call limits. A backend that fails three times in a row with a temporary error is not called for 15 minutes, or until the provider's reset time if that is later, and is then tried once. If `settings.json` still holds the removed `summarizer.daily_calls` set to 0 or to an invalid value, automatic calls stay stopped: the start notice and `membaton doctor` say so, and deleting that key resumes them (or empty `summarizer.backends` to pause on purpose). Any other value of that key only draws the unknown-key warning. See [limits](docs/specs/summarizer-runs.md#limits-setup-errors-and-notices).

### Local time

The CLI, `membaton doctor` and user notices use the Windows time zone. Times in Korea show `+09:00 KST`. If the zone is unavailable, the display says UTC. Stored times, logs and API timestamps stay in UTC.

Once-a-day notices, such as the summarizer's stop notice, show at most once per local day. Turning the clock back or changing zones does not repeat one earlier. See [local time](docs/specs/cli.md#local-time).

### Updating stored memories

Before upgrading to schema 12, let pending summaries drain as far as possible and check the pending count with `membaton doctor`. Work pending from the earlier format is consumed without a summary on its first examination. Schema 12 only removes summarizer state columns and an index that no longer have a use. An older executable cannot open schema 12. The way back is to restore, by hand, the backup made before the upgrade; that loses the changes made since the backup.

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
