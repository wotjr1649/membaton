# Overview

The goals, success criteria, constraints, scope limits and rationale of MemBaton, a Rust tool that lets Claude Code and Codex share project work memory.

## What the memory is

MemBaton's memory is a small handoff buffer ([U63](decisions.md#u63)). It carries only the work state that the repository and git do not hold: uncommitted changes, failed attempts, running work, the next step and the user's corrections. Committed documents and git history are pointed to by path or commit, never restated.

## Goals

1. Claude Code and Codex share the valid working memory of the same project in both directions.
2. No legacy memory piles up. Every memory follows rules for expiry, supersession and deletion.
3. Earlier work is kept for a set period as checkpoints, a handoff buffer: only the work state that the repository and git do not hold, as defined above.
4. Search works on mixed Korean, English and code identifiers.
5. It runs on native Windows 11 as a single Rust executable.

## Success criteria

The number of stored memories is not a success criterion.

| Metric | Criterion |
| --- | --- |
| Handoff accuracy | Share of sessions handed to the other host that correctly pick up the goal, unfinished work and next action |
| Stale decision reappearance | Number of times an expired or superseded memory appears in the recall or injection path: 0 |
| Cross-project leakage | Number of times another project's memory was injected: 0 |
| Resident cost | One resident process, the daemon; each open session adds only its small MCP relay, which ends with the session ([U53](decisions.md#u53)) |
| Token cost | Measure the fixed per-session cost (tool descriptions) and the injected amount with metrics, and compare with claude-mem |

## Constraints

- Do not use ChromaDB.
- Do not use OpenRouter (user-specified).
- LLM calls go only through the [summarizer backends](summarizer-backends.md).
- Checkpoints are written by a separate summarizer model from the session transcript, not by the working model ([U27](decisions.md#u27)). Without a configured backend MemBaton writes none by itself.
- Do not keep full conversations permanently.
- MemBaton never writes the configuration files of Claude Code or Codex; it may run their official commands after the user's consent ([U42](decisions.md#u42)).
- MemBaton installs, runs, tests and releases without any other product and reads no other product's files, database, ports or tools. `tests/independence.rs` fails when the product source (`src/`, `plugin/`, `examples/`, `Cargo.toml`) names another product, or a spike or script opens another product's folder; hosts and API vendors are not other products, and documents and test data may name them.
- The contracts rest on host behavior confirmed by the host checks under `spikes/host-check/`. If a host update changes such behavior, fix the contract before implementing.

## Out of scope

- Embeddings, vector DB, knowledge graph, multi-PC sync, and a web UI other than the read-only loopback dashboard of [U58](decisions.md#u58)
- Collecting and re-summarizing all tool output
- Skills and procedural-knowledge bundles ([D17](decisions.md#d17), [U65](decisions.md#u65))
- Windows service registration
- Retroactively removing deleted memories from the context of an already-open host session

## Rationale

Facts behind the decisions in [decisions.md](decisions.md).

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
- No existing tool was found that meets all six conditions (shared by both hosts, real expiry, period summaries, Korean, no ChromaDB, single Windows executable). The closest, Engram, has no expiry (`review_after` is only a review marker) and uses trigram, so it cannot find two-syllable Korean.
- Measured on claude-mem on this PC: its resident cost grows with the number of sessions (one stdio relay per session plus several per-user workers), and its stored data is large (several GB).

### Injection budget, checkpoint size, per-prompt delta and excluded features (D8, D9, D10, D17)

Measured read-only on this PC from recent Claude and Codex transcripts and the claude-mem database. Tokens are estimated as 1 token per Hangul character and 1 token per 3.5 other characters.

- claude-mem's session-start injection is about 340 tokens at the median for Claude and about 350-375 for Codex. Hook latency is 0.81 s at the median and 3.1 s at the 90th percentile.
- claude-mem's PreToolUse file-context hook ran on every tool use, produced almost no output, and cost about 213 ms per run at the median. This supports leaving out related memory on file read ([D17](decisions.md#d17)).
- MCP search was used in a small fraction of sessions; a result is about 900 tokens at the median.
- Skill descriptions add a fixed cost to every Codex session: 31 skills, about 2,775 tokens.
- claude-mem summary lengths are the reference for the checkpoint limits ([D9](decisions.md#d9)).
- The user's claude-mem settings keep injection small: `CONTEXT_OBSERVATIONS=10` (default 50), `SESSION_COUNT=3` (default 10), `SHOW_LAST_SUMMARY=false`, `SEMANTIC_INJECT=false`, `PROVIDER=codex`.
- Measurement method: from Claude transcripts, `attachment.hookEvent`, `stdout` and `durationMs`; from Codex transcripts, the developer messages; from the database, `observations` and `session_summaries`. M6 compares MemBaton with the same method.

### Host connection (D14, U4, U6)

- Hooks: each published plugin runs a fixed line in the host's hook shell (Git Bash for Claude's string hooks, PowerShell for Codex's `commandWindows`) that runs the installed exe ([distribution.md](distribution.md)); the plugins are published, not generated ([U42](decisions.md#u42)).
- Tool approval: Claude needs `mcp__plugin_membaton_membaton__*` in `permissions.allow`. Codex asks for each call of a plugin's MCP tools unless the entry declares an approval mode, so the Codex plugin declares `"approve"` ([U57](decisions.md#u57)).
- Token: no host configuration holds a secret; the MCP relay reads the token file and sends a derived credential with each request ([network-auth.md](network-auth.md)).
- How each host connects and runs hooks and how each identifies sessions was observed on both hosts (Claude through the relay's ancestor processes, Codex through the request's `_meta.sessionId`).

### No merge-base check (U26)

- MemBaton's goal is shared, current work memory; git in hooks serves only to identify the project and worktree, which all four reference tools also do. None of them judges a memory's validity by git ancestry.
- The ancestor check behind `[reverify]` cost a merge-base call per decision at session start, a cache, and the lock work of M3 and [U25](decisions.md#u25), for a label the 60-day time rule already gives. It is removed; scope and worktree identification and branch-based checkpoint selection stay.

### Summarizer (U27, U28)

From the claude-mem source, the Codex source and the vendors' documentation.

- Why a separate model: asking the working model ([D11](decisions.md#d11)'s Stop nudge) spends the most expensive model on a summary. A light model (Haiku, Luna) at no or low reasoning writes it instead, from the session transcript both hosts name in every hook (`transcript_path`).
- How claude-mem does it: it records every tool call into an observer conversation and asks for a summary at every Stop, so it calls the model once per tool batch and once per turn, which drives its cost. Codex's own memories wait until a chat has been idle for 6 hours, which is too late for a handoff between hosts.
- Timing ([U28](decisions.md#u28)): a Stop only marks the session as having new transcript content. The summary runs once the session has been idle for 5 minutes (no hook and no transcript growth), and at once when another session of the same worktree ([U29](decisions.md#u29)) becomes active while this session's turn is closed (a handoff). A summary moves the session's transcript offset, so an idle session that stays open is not summarized again until a Stop adds content.
- Details ([U29](decisions.md#u29)): the review found that a compaction trigger loses nothing if dropped (the hosts keep the earlier lines; this PC's transcripts show compaction records followed by later lines) and helps no one (the compacted session's injection goes out before a run ends); that a minimum delta size drops exactly the short last turn before a usage-limit switch, to save about $0.0003 a call; that 5-15-60 retries end inside a 5-hour usage limit of the backend's vendor; that a daily notice nags a user who wants no summarizer; and that a turn the user interrupts fires no Stop on Claude.
- Input ([U28](decisions.md#u28)): user prompts and assistant text, one line per tool call, the first 300 characters of failed tool results, the modified files, the git facts (uncommitted paths, the window's commits, whether they are pushed) and the session's previous checkpoint ([rules](summarizer-runs.md#previous-checkpoint)); at most 24,000 characters per call, sanitized and redacted first. Thinking, images, hook output (including MemBaton's own injection) and successful tool output are left out, in line with "Out of scope: collecting and re-summarizing all tool output".
- Backends ([U27](decisions.md#u27)): Codex through `codex app-server` as claude-mem uses it, rather than `codex exec`, which loads Codex's base instructions on every call (35,000-40,000 input tokens per call in a measurement) where the app-server takes empty ones; OpenAI's app-server page points automation to the Codex SDK, which is not available for Rust. The app-server path follows claude-mem (an ephemeral read-only thread, empty base instructions, an output schema, Codex's tools, hooks, memories and MCP servers turned off and checked, and the loaded instruction files checked), with MemBaton's own Codex home ([U30](decisions.md#u30)). Codex has no setting that leaves the user's `AGENTS.md` out (only `CODEX_HOME` does; upstream requests are open or closed as not planned), and a copy of `auth.json` is unsafe because refresh tokens rotate: whichever copy refreshes second is logged out. A symbolic link shares one file and its commit lock, which Codex's storage code handles, and needs no second login. A one-entry `model_catalog_json`, a documented setting, removes the patch tool Codex otherwise registers for the model. Claude through the unmodified `claude` binary in print mode with no setting sources, tools or MCP servers (the Agent SDK does the same; there is none for Rust; `--bare` cannot use a plan login). Anthropic and OpenAI through their HTTP APIs with keys from `~/.membaton/.env`. The user picks the model; Haiku and Luna are the expected choices.
- No backend means no automatic checkpoints, and session-start says so once per host ([U29](decisions.md#u29)); the agent can still write one with `work_checkpoint`.
- Cost: a call carries at most about 24,000 characters plus the previous checkpoint. At the list price of a light model such as Haiku a typical call costs well under one cent; a 200-call day stays under about $1.
- Terms and remaining risks:
  - Anthropic permits a user to sign in to the unmodified Claude Code binary with their own plan, and signed-in `claude -p` draws from the plan's limits. Its rule that developers may not "collect, store, or intermediate Claude.ai credentials or session tokens" makes a token the user places in MemBaton's `.env` (created with `claude setup-token`) a grey area; MemBaton never reads Claude's own credential files. Legal judgment not confirmed.
  - OpenAI recommends API keys for automation; a ChatGPT login works with the app-server and draws from the plan's limits. Whether its terms' "no programmatic extraction" applies to local automation is not confirmed.
  - Plan-login backends share the usage limit with the user's own sessions; the daily cap bounds it.
  - A transcript sent to the other vendor's model (for example a Claude session summarized by an OpenAI model) is a disclosure the same-vendor backends do not make; the user chooses the backend.
- Not included: OpenRouter, an LLM call in a hook's or MCP request's path, per-tool-call observations.
