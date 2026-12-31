# Overview

The goals, success criteria, constraints, scope limits and rationale of MemBaton, a local long-term knowledge tool that Claude Code and Codex share.

## What the memory is

MemBaton keeps what a user and their agents learn while working, so that a later session, on either host, can find it, correct it and delete it ([U238](decisions.md#u238)). Handing unfinished work from one session to the next is one use of it.

| | What | Why |
| --- | --- | --- |
| Stored | Decisions and corrections with their reason; facts and lessons that are costly to work out again; references; the user's preferences; unfinished work | Nothing else holds them |
| Looked up when needed | Code structure, committed documents, git history, whether tests pass now | The repository is the truth; memory points to it by path or commit and never restates it |
| Never stored | Secrets, whole conversations, unselected tool output, a model's guess that the user approved something | Cost, privacy, and no authority from memory |

The [knowledge core](knowledge.md) is the contract for this. It is built in stages, and its status line says which are built. So far the product holds each project's decisions, facts, lessons, references and preferences and the handoff document of each worktree, as [storage](storage.md) describes, and a session can read [another project](knowledge.md#another-project) whose name the user typed.

Claude Code and Codex can also keep a memory of their own ([Claude Code](https://code.claude.com/docs/en/memory#auto-memory), [Codex](https://learn.chatgpt.com/docs/customization/memories): how to view it and turn it off). MemBaton reads and changes none of it, so a correction or a forget in MemBaton does not change what a host remembers.

## Goals

1. Claude Code and Codex share the valid knowledge of the same project in both directions.
2. Knowledge outlives the next handoff, and every item has an origin, a verification, a lifetime and a way to be corrected and deleted. No legacy memory piles up.
3. A session that takes over unfinished work starts from its current state ([U234](decisions.md#u234)).
4. Search works on mixed Korean, English and code identifiers, also when the question and the memory are in different languages.
5. It runs on native Windows 11 as a single Rust executable.

## Success criteria

The number of stored memories is not a success criterion. The scenarios and marks are in [evaluation](evaluation.md).

| Metric | Criterion |
| --- | --- |
| Recall | Natural questions in Korean and English and exact identifiers find their item (E1 to E3) |
| Stale reappearance | A corrected, expired or forgotten item in a recall or injection: 0 (E4, E5, E8) |
| Cross-project leakage | Another project's memory shown without the user typing its name: 0 (E6) |
| Handoff accuracy | Sessions that take over pick up the goal, unfinished work and next action, no worse than the last evaluation (E11) |
| No harm | Unrelated memory does not make a solvable task fail (E9) |
| Resident cost | One resident process, the daemon; each open session adds only its small MCP relay, which ends with the session ([U53](decisions.md#u53)) |
| Token cost | Fixed cost inside its limit; injected amount and summarizer tokens measured, then capped by the owner (E12, [U243](decisions.md#u243)) |

## Constraints

- Do not use ChromaDB.
- Do not use OpenRouter (user-specified).
- LLM calls go only through the [summarizer backends](summarizer-backends.md).
- A separate summarizer model edits the handoff document and stores [knowledge items](summarizer-runs.md#items) from [turn digests](summarizer-runs.md#capture) and git facts ([U27](decisions.md#u27), [U226](decisions.md#u226)). Without a configured backend MemBaton edits nothing by itself.
- Do not keep full conversations permanently.
- MemBaton never writes the configuration files of Claude Code or Codex; it may run their official commands after the user's consent ([U42](decisions.md#u42)).
- MemBaton installs, runs, tests and releases without any other product and reads no other product's files, database, ports or tools. `tests/suite/independence.rs` fails when the product source (`src/`, `plugin/`, `examples/`, `Cargo.toml`) names another product, or a spike or script opens another product's folder; hosts and API vendors are not other products, and documents and test data may name them.
- The contracts rest on host behavior confirmed by the host checks under `spikes/host-check/`. If a host update changes such behavior, fix the contract before implementing.

## Out of scope

- A vector index and an embedding model, unless the owner reopens the question on its declared condition ([U241](decisions.md#u241)); a vector or graph database in any case
- Multi-PC sync, and a web UI other than the read-only loopback dashboard of [U58](decisions.md#u58)
- Collecting and re-summarizing all tool output; selected tool output and documents enter only by allow-list ([U240](decisions.md#u240))
- Skills and procedural-knowledge bundles ([D17](decisions.md#d17), [U65](decisions.md#u65))
- Windows service registration
- Retroactively removing deleted memories from the context of an already-open host session

## Rationale

Facts behind the decisions in [decisions.md](decisions.md).

### A general knowledge tool with narrow defaults (U238, U239, U242)

- Broad memory harms easily. [MemDev-Bench](https://arxiv.org/abs/2610.27524) reports failures on tasks an agent would otherwise solve, more often with unrelated history, and traces them to reuse without checking that the memory applies. In a [study of replaced facts](https://arxiv.org/html/2610.36308), one obsolete version of a fact did far more damage than an unrelated one. So defaults are the current project, small injection, labels for what is unchecked, and correction that removes the old value.
- No study was found that measures transfer between projects cleanly, so another project's memory is read only on the user's request.
- Expiry counts from verification and not from use, because a memory that is read often is not therefore true.

### Search words instead of an embedding model (U241)

- Published comparisons disagree: word search beats small embedding models on some conversation benchmarks, and embedding models are far better when a question and its answer are in different languages.
- On synthetic Korean and English records, search words written with each item closed that gap: recall@5 on natural questions rose from 0.858 to 0.988 with rewritten queries, and the local models tested then added at most 0.025. With half the items lacking search words, they still added 0.044 to 0.065. The records, questions and words came from one vendor's models, so the question has a reopening condition ([evaluation](evaluation.md)).
- Every combination of model and runtime tested broke at least one limit on size, dependencies, memory or time that was set beforehand.

### Limits of the preserved original chat (D1)

- All 94 tool outputs in `docs/shared-chat` are in the `redacted` state. External-fact claims in the original chat cannot be audited from the archive, so they were checked again.
- The original chat asked about the retention period at M139 but got no answer. The user decided it as [D1](decisions.md#d1).

### One daemon per user, a small relay per session (D5, D6, U53, resident-cost criterion)

Connection structure of other memory tools, from their source code:

| Tool | Structure |
| --- | --- |
| claude-mem | A per-session `node mcp-server.cjs` stdio relay plus one Bun worker per user (Express HTTP, port `37700+uid%100`). Each hook runs `claude-mem.exe hook ...` |
| Engram (Go) | A per-session `engram mcp` plus a daemon that a hook starts with `engram run -d`. `LockFileEx` start lock, pidfile token verification, and a retry when the launch is refused after `CREATE_BREAKAWAY_FROM_JOB` (`cmd/engram/run_detach_windows.go`) |
| AgentMemory | A per-session `node plugin-bridge.mjs` plus an iii engine daemon (ELv2) |
| MCP Memory Service | A per-session `uvx memory server` plus a SessionStart hook that launches an HTTP server detached (`ensure-server.js`) |

- All four tools start a relay process for every session. Both hosts support direct HTTP MCP connections, so MemBaton first had no process per session; its first real install showed what that cost (a port in every MCP URL, a header helper on each host, a Codex `config.toml` block and a proxy rule). MCP's transport specification says clients should support stdio, plugins bundle MCP servers through `.mcp.json`, and local HTTP MCP servers drew DNS-rebinding advisories, so both plugins now start a stdio relay per session that holds no data and forwards to the one daemon over loopback ([U53](decisions.md#u53)); a relay measured about 1.5 MiB private memory. The daemon stays the single shared process.
- No existing tool was found that meets all six conditions (shared by both hosts, real expiry, period summaries, Korean, no ChromaDB, single Windows executable). The closest, Engram, sets no expiry (its `expires_at` stays empty and `review_after` only asks for a review) and searches with trigram, which finds a two-syllable Korean word only by an unranked substring fallback.
- Measured on claude-mem on this PC: its resident cost grows with the number of sessions (one stdio relay per session plus several per-user workers), and its stored data is large (several GB).

### Injection budget, document size, per-prompt delta and excluded features (D8, D10, D17)

Measured read-only on this PC from recent Claude and Codex transcripts and the claude-mem database. Tokens are estimated as 1 token per Hangul character and 1 token per 3.5 other characters.

- claude-mem's session-start injection is about 340 tokens at the median for Claude and about 350-375 for Codex. Hook latency is 0.81 s at the median and 3.1 s at the 90th percentile.
- claude-mem's PreToolUse file-context hook ran on every tool use, produced almost no output, and cost about 213 ms per run at the median. This supports leaving out related memory on file read ([D17](decisions.md#d17)).
- MCP search was used in a small fraction of sessions; a result is about 900 tokens at the median.
- Skill descriptions add a fixed cost to every Codex session: 31 skills, about 2,775 tokens.
- claude-mem summary lengths were the reference for the size limits of the handoff document ([storage.md](storage.md#handoff-documents), [U234](decisions.md#u234)).
- The user's claude-mem settings keep injection small: `CONTEXT_OBSERVATIONS=10` (default 50), `SESSION_COUNT=3` (default 10), `SHOW_LAST_SUMMARY=false`, `SEMANTIC_INJECT=false`, `PROVIDER=codex`.
- Measurement method: from Claude transcripts, `attachment.hookEvent`, `stdout` and `durationMs`; from Codex transcripts, the developer messages; from the database, `observations` and `session_summaries`. T5 compares MemBaton and claude-mem with the same method ([U249](decisions.md#u249)).

### Host connection (D14, U4, U6)

- Hooks: each published plugin runs a fixed line in the host's hook shell (Git Bash for Claude's string hooks, PowerShell for Codex's `commandWindows`) that runs the installed exe ([distribution.md](distribution.md)); the plugins are published, not generated ([U42](decisions.md#u42)).
- Tool approval: Claude needs `mcp__plugin_membaton_membaton__*` in `permissions.allow`. Codex asks for each call of a plugin's MCP tools unless the entry declares an approval mode, so the Codex plugin declares `"approve"` ([U57](decisions.md#u57)).
- Token: no host configuration holds a secret; the MCP relay reads the token file and sends a derived credential with each request ([network-auth.md](network-auth.md)).
- How each host connects and runs hooks and how each identifies sessions was observed on both hosts (Claude through the relay's host process, Codex through the request's `_meta.sessionId`).

### No merge-base check (U26)

- MemBaton's goal is shared, current work memory; git in hooks serves to identify the project and worktree, which all four reference tools also do, and to say at a take-over [where the document's last writer stopped](injection.md#the-mark-of-a-document). None of them judges a memory's validity by git ancestry, and neither does MemBaton.
- The ancestor check behind `[reverify]` cost a merge-base call per decision at session start, a cache, and the lock work of M3 and [U25](decisions.md#u25), for a label the 60-day time rule already gives. It is removed; scope and worktree identification stay.

### Summarizer (U27, U28)

From the claude-mem source, the Codex source and the vendors' documentation.

- Why a separate model: asking the working model ([D11](decisions.md#d11)'s Stop nudge) spends the most expensive model on a summary. A light model (Haiku, Luna) writes it from the [bounded inputs](summarizer-runs.md#input) collected by the daemon.
- How claude-mem does it: it records every tool call into an observer conversation and asks for a summary at every Stop, so it calls the model once per tool batch and once per turn, which drives its cost. Codex's own memories wait until a chat has been idle for 6 hours, which is too late for a handoff between hosts.
- [Scheduling](summarizer-runs.md#when-a-run-starts) covers closed turns after idle time or a same-worktree handoff. Compaction alone triggers no run. A run takes one contiguous group of one session with the same worktree and makes one normal call for it; a [question about an answer](summarizer-runs.md#checks-of-an-answer), a [language correction](summarizer-runs.md#output), a fallback or retry and a [check of proposed items](summarizer-runs.md#check-call) are further calls.
- [Input limits](summarizer-runs.md#input) bound the stored prompt and final answer and the turns sent together. The document, standing decisions and git facts have separate bounds. A missing transcript leaves the digest usable. The model may omit details.
- Backends ([U27](decisions.md#u27)): Codex through `codex app-server` as claude-mem uses it, rather than `codex exec`, which loads Codex's base instructions on every call (35,000-40,000 input tokens per call in a measurement) where the app-server takes empty ones; OpenAI's app-server page points automation to the Codex SDK, which is not available for Rust. The app-server path follows claude-mem (an ephemeral read-only thread, empty base instructions, an output schema, Codex's tools, hooks, memories and MCP servers turned off and checked, and the loaded instruction files checked), with MemBaton's own Codex home ([U30](decisions.md#u30)). Codex has no setting that leaves the user's `AGENTS.md` out (only `CODEX_HOME` does; upstream requests are open or closed as not planned), and a copy of `auth.json` is unsafe because refresh tokens rotate: whichever copy refreshes second is logged out. A symbolic link shares one file and its commit lock, which Codex's storage code handles, and needs no second login. A one-entry `model_catalog_json`, a documented setting, removes the patch tool Codex otherwise registers for the model. Claude through the unmodified `claude` binary in print mode with no setting sources, tools or MCP servers (the Agent SDK does the same; there is none for Rust; `--bare` cannot use a plan login). Anthropic and OpenAI through their HTTP APIs with keys from `~/.membaton/.env`. The user picks the model; Haiku and Luna are the expected choices.
- No backend means no automatic document edits, and session-start says so once per host ([U29](decisions.md#u29)); the agent can still edit the document with `handoff_edit`.
- Automatic summaries can use subscription or API capacity throughout the day. There is no daily or per-session call limit; to pause them, empty `summarizer.backends` (nothing new is stored and held work waits). See [limits](summarizer-runs.md#limits-setup-errors-and-notices).
- Terms and remaining risks:
  - Anthropic permits a user to sign in to the unmodified Claude Code binary with their own plan, and signed-in `claude -p` draws from the plan's limits. Its rule that developers may not "collect, store, or intermediate Claude.ai credentials or session tokens" makes a token the user places in MemBaton's `.env` (created with `claude setup-token`) a grey area; MemBaton never reads Claude's own credential files. Legal judgment not confirmed.
  - OpenAI recommends API keys for automation; a ChatGPT login works with the app-server and draws from the plan's limits. Whether its terms' "no programmatic extraction" applies to local automation is not confirmed.
  - Plan logins share usage limits with the user's own sessions. A call cap cannot guarantee a particular bill or token total.
  - Using a backend of another vendor can disclose the [summary input](network-auth.md) to that vendor. The user chooses the backend.
- Not included: OpenRouter, an LLM call in a hook's or MCP request's path, per-tool-call observations.
