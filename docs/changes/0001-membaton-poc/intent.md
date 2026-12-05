# 0001 MemBaton PoC: Intent

- Status: decisions current for revision 14 (PASS, audit cycle 15). Audit state: [review.md](review.md).
- Basis: shared chat analysis (`docs/shared-chat/analysis.md`, local-only), [host and library evidence](evidence.md), [spec](spec.md), [plan](plan.md)
- M0-M6 in this document are MemBaton implementation stage numbers. They are unrelated to devflow's execution modes M0-M3.

## Goals

1. Claude Code and Codex share the valid working memory of the same project in both directions.
2. No legacy memory piles up. Every memory follows rules for expiry, supersession and deletion.
3. Earlier work is kept for a set period as checkpoints (work summaries).
4. Search works on mixed Korean, English and code identifiers.
5. It runs on native Windows 11 as a single Rust executable.

## Success criteria

The number of stored memories is not a success criterion.

| Metric | Criterion |
| --- | --- |
| Handoff accuracy | Share of sessions handed to the other host that correctly pick up the goal, unfinished work and next action |
| Stale decision reappearance | Number of times an expired or superseded memory appears in the recall or injection path: 0 |
| Cross-project leakage | Number of times another project's memory was injected: 0 |
| Resident cost | One resident process. Does not grow with the number of sessions |
| Token cost | Measure the fixed per-session cost (tool descriptions) and the injected amount with metrics, and compare with claude-mem |

## Constraints

- Do not use ChromaDB.
- Do not use OpenRouter (user-specified).
- Checkpoints are written by a separate summarizer model from the session transcript, not by the working model (U27). Without a configured backend MemBaton writes none by itself.
- Do not keep full conversations permanently.
- MemBaton does not edit the global configuration files of Claude Code or Codex directly (`setup --print`).

## User decisions

| ID | Decision |
| --- | --- |
| D1 | Default retention: events 24 hours, checkpoints 30 days, decisions 90 days. Adjustable per kind in settings |
| D2 | Settings are a sparse `~/.membaton/settings.json`. Only changed keys are stored; `$schema`, BOM allowed, atomic write, `MEMBATON_*` environment variables take precedence |
| D3 | Settings are user-global only. There is no per-project override |
| D4 | Permanent rules are promoted to AGENTS.md and CLAUDE.md. Memory holds no permanent items |
| D5 | Execution structure: one daemon per user, both hosts connect directly over Streamable HTTP. Zero processes per session |
| D6 | Daemon start: logon autostart (HKCU Run) and `ensure` in the SessionStart hook |
| D7 | Korean search: implement both bigram and Lindera and compare them on the same evaluation set |
| D8 | Session-start injection: the latest checkpoint and a list of decision titles. Default total budget 1,200 tokens |
| D9 | Checkpoint: per-field limits, 1,170 characters in total |
| D10 | Delta from other sessions on every prompt: default 3 items. Adjustable in settings; 0 turns it off |
| D11 | The Stop hook nudges for a checkpoint once. Replaced by U28: there is no Stop nudge |
| D12 | claude-mem is turned off only in the verification project |
| D13 | Worktree: only decisions are shared across the project; checkpoints are limited to the worktree |
| D14 | `setup` only prints configuration snippets. After U6, it creates the Claude plugin files in MemBaton's own folder and only prints the install command |
| D15 | Recovery grace period for superseded and forgotten items: default 7 days, adjustable in settings |
| D16 | Additional features: re-injection after compaction, injected-token logging, display of old decisions |
| D17 | Features left out: semantic-search injection per prompt, related memory on file read, skill bundle, keyword triggers |
| D18 | OpenRouter is not used. LLM use follows U27 and U28 ([Summarizer](#summarizer-u27-u28)) |

## Later decisions

The user chose these in multiple-choice questions. U1, U2 and U5 replace the corresponding parts of D7, D8, D9 and D1 above.

| ID | Decision |
| --- | --- |
| U1 | Keep both the injection total budget of 1,200 tokens and the checkpoint limit of 1,170 characters, and set the order of cutting. When over budget, the decision list is cut first. Decision title 40 characters, no metadata prefix, 15 lines is the limit |
| U2 | Build the bigram and `instr` baseline first. Add Lindera only if bigram falls short of a criterion set in advance (60 or more queries, a difference of 10 points or more) |
| U3 | A decision written by an agent is shared with the project immediately, guarded by sanitization, limits and blocking of endless extension |
| U4 | Both hosts use command hooks (`membaton.exe hook ...`) |
| U5 | The 24-hour `event` kind is dropped from the PoC. The memory kinds are only decisions and checkpoints |
| U6 | The Claude integration is a local plugin. The scope is not set from the model-supplied `cwd`. The `${CLAUDE_PROJECT_DIR}` substitution is not used because command injection was shown to be possible; the header helper finds the session through its ancestor process. The plugin approach and the principle that "the model cannot change the scope" stand |
| U7 | All repository documents are in English; `docs/shared-chat/` stays a verbatim ChatGPT archive, kept local-only and untracked from the first publication on. The living records are intent, spec, plan and evidence, and the contract carries no audit IDs, decision IDs or revision history |
| U8 | Host, tool and crate version numbers appear only in evidence.md, once per group of observations. The spec and plan state required capabilities; installed versions are checked with `--version`, and Cargo.lock pins crates |
| U9 | After M0b, only the probes that check host contracts the design relies on stay, merged into one re-runnable host check that is rerun after Claude Code or Codex updates. One-off probes are deleted once their results are recorded |
| U10 | `briefs/` keeps only the current audit cycle's briefs and diffs. After PASS they are deleted and review.md is reduced to the verdict, open risks and unverified items. The Korean records up to revision 6 stay in git history |
| U11 | Product output (injection labels and text, notices, error and status values) is in English. Korean stays only as search and redaction data |
| U12 | claude-mem stays in use alongside MemBaton until MemBaton is verified; it is off only in the verification project (D12). MemBaton replaces it per project only after the M6 metrics meet their criteria (stale decision reappearance 0, cross-project leakage 0, handoff accuracy at its criterion) and two weeks of real use pass without incidents |
| U13 | Codex test runs that need hooks use a separate test-only `CODEX_HOME` outside the repository that holds only test hooks and config; the user logs in there once. The user's real Codex home and its claude-mem hooks are not touched |
| U14 | M0b runs before the next audit cycle, and that cycle audits the open review findings together with the spec changes M0b requires |
| U15 | An audit pass 2 that finds no blocker or major, and only minor defects each with a stated smallest correction, ends in PASS once those corrections are applied and their diff is checked. A blocker or major still means HOLD |
| U16 | Port: setup uses the per-user port when it is usable; otherwise it picks the next port in 41000-48999 that is outside the reserved ranges and the machine's actual dynamic port range and has no listener, stores it as `daemon.port` and writes it into the host snippets. The port never changes on its own afterwards. A bind failure names its cause (reserved or denied, or in use) in the start-failure notice and doctor, with setup as the fix |
| U17 | Codex cold start: measure the Codex header helper time limit, then rerun the cold start with a Codex helper wait of about 8 seconds (inside Codex's 10-second header helper limit). Adopt the longer wait if MemBaton tools are available in the first turn; otherwise ask the user again. No Task Scheduler registration without a new decision |
| U18 | Proxy: when a proxy variable applies to `http://127.0.0.1` and `NO_PROXY` has no entry confirmed to bypass it, the header helper emits `Bearer invalid` instead of a credential, and session-start shows how to set `NO_PROXY`. MemBaton tools stay unavailable until it is fixed |
| U19 | Order: M1 starts on revision 9, whose M1 scope is unchanged. The M0c host checks run alongside it, and revision 10 (U16-U18, the port corrections and the M0c results) must PASS its audit cycle before M2 starts |
| U20 | Terminal: the user starts Claude Code and Codex only from Windows Terminal (and herdr panes); VS Code terminals are out of scope, so checks of how the hosts are launched cover these two only |
| U21 | Order after revision 10: the work so far is committed locally (no push). M2a (transport, authentication, single instance, port) is built on revision 10 now; the Codex re-check and the revision 11 audit run alongside it; M2b and M2c start after revision 11 PASS |
| U22 | Codex header helper: the user upgrades Codex to the release that added `http_headers_helper_env_vars` (version in evidence.md), and the host check reruns on it. If it confirms the setting, the Codex helper runs as an absolute `.exe` path with the proxy variables forwarded and checks them itself, as Claude's helper does; the per-session proxy flag (hook reports, injection stop, call refusal) is removed, and that Codex release or a later one is required (setup and doctor say so) |
| U23 | Revision 11 scope: U22; the M1 readings that change behaviour, stated in the spec; stage assignments for M1 items no stage names (Stop nudge, merge-base cache, process liveness and registry git path to M2b, `retention apply` to M4, pausing read connections during purge to M5). The survey of similar tools is not recorded |
| U24 | Before M3 (2026-12-04): the five real-breakaway tests run through `scripts/run_breakaway_tests.py` outside Cargo after changes to `ensure`, the hook CLI or the helpers, and lose `#[ignore]` once the toolchain's Cargo allows breakaway (evidence.md). The Codex real-host check runs now as host-check set c8; the user runs the Claude set c8 once in a logged-in terminal |
| U25 | After C8-C10 (2026-12-05): hooks run git without the connection held and only as often as needed (a new session-start reuses the branch and HEAD it read for its start values; Stop reads HEAD without the branch); the Stop nudge stays (replaced by U28); the Codex copy also waits for the token file within its 8 seconds; the copy's timing tests take Codex's 10-second helper limit as their upper bound |
| U26 | After the over-engineering review of git in hooks (2026-12-05): remove the merge-base ancestor check behind `[reverify]`, which becomes time-based only (60 days); keep scope and worktree identification and branch-based checkpoint selection |
| U27 | Summarizer (2026-12-05): a separate summarizer model writes checkpoints instead of the working model. Four backends: Codex plan login and Claude plan login, following claude-mem's approach with improvements where found, and the Anthropic and OpenAI APIs with keys read from a `.env` file as claude-mem does. The user chooses the model (light ones such as the latest Haiku and Luna) and a reasoning effort of none or low. Neither plan CLI offers a level below low, so `none` applies only to the API backends |
| U28 | Summarizer behaviour (2026-12-05): summarize after 5 minutes idle and at once on a handoff, never again for an idle session without new content; send the compressed transcript delta with the previous checkpoint; remove the Stop nudge; with no backend set, write no automatic checkpoints and show a notice |
| U29 | Summarizer details, after an adversarial review (2026-12-05): no compaction trigger; an early run when the pending content reaches 24,000 characters, measured only after the transcript grew; no minimum delta size (the model answers skip); one run at a time; 200 calls a day counting only calls that reached a backend, with a notice when reached; retries after 5, 15 and 60 minutes, then hourly, eight failures in all (past a 5-hour usage limit); the no-backend notice once per host, the setup-error notice once per stop and then daily; a turn that ends without a Stop is handled as one after the idle time; the handoff trigger counts only sessions of the same worktree |
| U30 | Codex summarizer home (2026-12-05): the codex backend runs in MemBaton's own Codex home, whose `auth.json` is a symbolic link to the user's (never read or copied), so the user's `AGENTS.md`, configuration and extensions stay out; without the link it falls back to the user's home. A one-entry model catalog removes Codex's patch tool. A second login was rejected as hard to manage |
| U31 | S1a and S1c findings (2026-12-05), applied under the user's instruction to resolve unverified items and risks while building: Codex's `Interrupt` hook is handled as Stop; a turn without Stop is closed after the idle time only when the transcript's last turn record marks a turn end or its host process has ended, so a long tool call or subagent of a live host never closes it; the idle trigger waits for a closed turn; the symbolic link needs Developer Mode or an elevated terminal once |
| U32 | Summarizer backends and fallback (2026-12-05, chosen from options after a web review; evidence.md S1b, S1d, Summarizer answers and cost): the claude backend uses the user's own Claude Code login when `claude auth status` reports one, running in the user's Claude home (Claude saves `.claude.json` under its own lock file, as concurrent interactive sessions do), and otherwise `CLAUDE_CODE_OAUTH_TOKEN` from `.env`, run with `CLAUDE_CONFIG_DIR` set to MemBaton's own folder so the user's Claude home is not written; `summarizer.backends` is an ordered list, and credit exhaustion, a plan usage limit or a setup error moves to the next backend while a transient error does not; exhaustion errors (Anthropic 400 "credit balance is too low", OpenAI 429 `insufficient_quota` or `credit_balance_exhausted`) switch at once, an optional per-API budget (the remaining credit in USD) switches when the local spend estimate (tokens times list price) reaches 90%, and the codex backend reads the plan's usage before a call and skips it above a threshold, since no balance API exists for standard keys; an interactive `membaton summarizer setup` detects `claude.exe` and `codex.exe`, their logins and the `.env` key names, asks for the backends and their order, writes the settings and tests each chosen backend; one, both or no API keys may be set |
| U33 | Revision of U32 after an adversarial review (2026-12-05, two reviewers; the user chose from options): the claude backend uses `CLAUDE_CODE_OAUTH_TOKEN` from `.env` first, run with `CLAUDE_CONFIG_DIR` set to MemBaton's own folder (the token never refreshes and the user's Claude home is not written), and without a token the user's own login in the user's Claude home, accepting that each run rewrites `~/.claude.json` and may refresh the login while the user's sessions run (public reports of `.claude.json` corruption and refresh-race logouts on concurrent sessions); MemBaton creates no login of its own (a second login to manage was rejected, as in U30). Staged: S1e checks, then revision 17 completes single backends (claude, anthropic, openai, exhaustion errors classified before the HTTP 400 input-fault rule, answer validation), M3s-c2 and M3s-c3, then revision 18 adds the ordered `summarizer.backends` list (per-backend stop state and re-use time, per-backend model and effort, an invalid list a setup error rather than `none`), then M3s-d. Fallback to another vendor's backend needs the user's consent in settings and shows a session-start notice when it first happens. Dropped from U32: the local budget, the Codex pre-call usage read and the interactive setup wizard; kept: `membaton summarizer detect`, which reports the executables, their logins, the `.env` key names and suggested settings |
| U34 | Follow-up to U33 (2026-12-05, the user chose from options after the remaining risks were analysed): without a `.env` token, the claude backend should run in MemBaton's own `CLAUDE_CONFIG_DIR` whose `.credentials.json` is a symbolic link to the user's (option B), so the user's single login serves both and the user's `~/.claude.json` is never written; this holds only if plan check S1e-1 shows Claude Code keeps the link when it writes, and MemBaton must check the link after each run and stop the claude backend with a notice when it has become a file. If S1e-1 shows the link replaced, the fallback is running in the user's Claude home with the risk accepted (option C). Rejected: claude-mem's approach of reading the user's stored access token and passing it as `CLAUDE_CODE_OAUTH_TOKEN` (MemBaton reads no credential). Token expiry and terms: `doctor` warns when `.env` is older than 330 days, an authentication failure tells the user to run `claude setup-token` again, and the user accepts the terms risk of a subscription token on the user's own PC with unmodified Claude Code. Process: S1e-1 (user run), S1e-2 and S1e-3 all recorded before revision 17 is final; each of revisions 17 and 18 is reviewed to PASS and then shown to the user for approval before its code |
| U35 | The user approved revision 17 and deferred plan check S1e-1b (2026-12-05: waiting a day for a token refresh would stall the build): M3s-c2 and M3s-c3 are built now; S1e-1b runs when convenient. Until it runs, a token refresh through the `.credentials.json` link stays unobserved; the after-run link check stops the claude backend with a notice if a refresh replaces the link, and such a result reopens revision 17 for U34 option C |

## Out of scope

- Embeddings, vector DB, knowledge graph, web UI, multi-PC sync
- Collecting and re-summarizing all tool output
- Windows service registration
- Retroactively removing deleted memories from the context of an already-open host session

## Open judgments

- Target numbers for performance and handoff metrics are set after the M6 baseline measurement.
- Lindera is built and compared in M5 only if bigram falls short of the criterion set in advance (U2).
## Rationale

Facts behind the decisions above. Host and library behavior observed with specific versions is in [evidence.md](evidence.md).

### Limits of the preserved original chat (D1)

- All 94 tool outputs in `docs/shared-chat` are in the `redacted` state. External-fact claims in the original chat cannot be audited from the archive, so they were checked again.
- The original chat asked about the retention period at M139 but got no answer. The user decided it as D1.

### One daemon per user, no per-session processes (D5, D6, resident-cost criterion)

Connection structure of other memory tools, from their source code ([evidence.md](evidence.md#other-memory-tools-and-claude-mem-on-this-pc) gives the versions):

| Tool | Structure |
| --- | --- |
| claude-mem | A per-session `node mcp-server.cjs` stdio relay plus one Bun worker per user (Express HTTP, port `37700+uid%100`). Each hook runs `claude-mem.exe hook ...` |
| Engram (Go) | A per-session `engram mcp` plus a daemon that a hook starts with `engram run -d`. `LockFileEx` start lock, pidfile token verification, and a retry when the launch is refused after `CREATE_BREAKAWAY_FROM_JOB` (`cmd/engram/run_detach_windows.go`) |
| AgentMemory | A per-session `node plugin-bridge.mjs` plus an iii engine daemon (ELv2) |
| MCP Memory Service | A per-session `uvx memory server` plus a SessionStart hook that launches an HTTP server detached (`ensure-server.js`) |

- All four tools start a relay process for every session. Both hosts support direct HTTP MCP connections and `mcp_tool` and `http` hooks, so MemBaton is designed with zero processes per session.
- No existing tool was found that meets all six conditions (shared by both hosts, real expiry, period summaries, Korean, no ChromaDB, single Windows executable). The closest, Engram, has no expiry (`review_after` is only a review marker) and uses trigram, so it cannot find two-syllable Korean.
- Measured on claude-mem on this PC: its resident cost grows with the number of sessions (one stdio relay per session plus several per-user workers), and its stored data is large (several GB).

### Injection budget, checkpoint size, per-prompt delta and excluded features (D8, D9, D10, D17)

Measured read-only on this PC from recent Claude and Codex transcripts and the claude-mem database ([basis](evidence.md#claude-mem-measurement-basis)). Tokens are estimated as 1 token per Hangul character and 1 token per 3.5 other characters.

- claude-mem's session-start injection is about 340 tokens at the median for Claude and about 350-375 for Codex. Hook latency is 0.81 s at the median and 3.1 s at the 90th percentile.
- claude-mem's PreToolUse file-context hook ran on every tool use, produced almost no output, and cost about 213 ms per run at the median. This supports leaving out related memory on file read (D17).
- MCP search was used in a small fraction of sessions; a result is about 900 tokens at the median.
- Skill descriptions add a fixed cost to every Codex session: 31 skills, about 2,775 tokens.
- claude-mem summary lengths ([evidence.md](evidence.md#claude-mem-measurement-basis)) are the reference for the checkpoint limits (D9).
- The user's claude-mem settings keep injection small: `CONTEXT_OBSERVATIONS=10` (default 50), `SESSION_COUNT=3` (default 10), `SHOW_LAST_SUMMARY=false`, `SEMANTIC_INJECT=false`, `PROVIDER=codex`.
- Measurement method: from Claude transcripts, `attachment.hookEvent`, `stdout` and `durationMs`; from Codex transcripts, the developer messages; from the database, `observations` and `session_summaries`. M6 compares MemBaton with the same method.

### Korean search (D7, U2)

Library behavior behind the bigram and Lindera comparison, including the draft evaluation query set, is in [evidence.md](evidence.md).

### Host connection (D14, U4, U6)

- Recommended hooks: Claude uses the exec form (`command` + `args`) `membaton.exe hook claude <event>`; Codex uses `membaton.exe hook codex <event>`.
- Tool approval: Claude needs `mcp__membaton__*` in `permissions.allow`. Codex needs `default_tools_approval_mode="approve"` when `approval_policy="never"`, or tools do not work.
- Token: when the environment variable is missing, Claude sends the literal `${VAR}` text, so a header helper or a hook that reads a file is safe. Codex uses `bearer_token_env_var` or a header helper.
- How each host connects and runs hooks and how each identifies sessions was observed in M0 and M0b (Claude through the header helper's ancestor processes, B1). See [evidence.md](evidence.md).

### No merge-base check (U26)

- MemBaton's goal is shared, current work memory; git in hooks serves only to identify the project and worktree, which all four reference tools also do ([evidence.md](evidence.md#git-in-the-reference-tools-hooks-u26)). None of them judges a memory's validity by git ancestry.
- The ancestor check behind `[reverify]` cost a merge-base call per decision at session start, a cache, and the lock work of M3 and U25, for a label the 60-day time rule already gives. It is removed; scope and worktree identification and branch-based checkpoint selection stay.

### Summarizer (U27, U28)

From the claude-mem source, the Codex source and the vendors' documentation ([evidence.md](evidence.md#summarizer-research-u27-u28)).

- Why a separate model: asking the working model (D11's Stop nudge) spends the most expensive model on a summary. A light model (Haiku, Luna) at no or low reasoning writes it instead, from the session transcript both hosts name in every hook (`transcript_path`).
- How claude-mem does it: it records every tool call into an observer conversation and asks for a summary at every Stop, so it calls the model once per tool batch and once per turn, which drives its cost. Codex's own memories wait until a chat has been idle for 6 hours, which is too late for a handoff between hosts.
- Timing (U28): a Stop only marks the session as having new transcript content. The summary runs once the session has been idle for 5 minutes (no hook and no transcript growth), and at once when another session of the same worktree (U29) becomes active while this session's turn is closed (a handoff). A summary moves the session's transcript offset, so an idle session that stays open is not summarized again until a Stop adds content.
- Details (U29): the review found that a compaction trigger loses nothing if dropped (the hosts keep the earlier lines; this PC's transcripts show compaction records followed by later lines) and helps no one (the compacted session's injection goes out before a run ends); that a minimum delta size drops exactly the short last turn before a usage-limit switch, to save about $0.0003 a call; that 5-15-60 retries end inside a 5-hour usage limit of the backend's vendor; that a daily notice nags a user who wants no summarizer; and that a turn the user interrupts fires no Stop on Claude.
- Input (U28): user prompts and assistant text, one line per tool call, the first 300 characters of failed tool results, the modified files and the worktree's previous checkpoint; at most 24,000 characters per call, sanitized and redacted first. Thinking, images, hook output (including MemBaton's own injection) and successful tool output are left out, in line with "Out of scope: collecting and re-summarizing all tool output".
- Backends (U27): Codex through `codex app-server` as claude-mem uses it, rather than `codex exec`, which loads Codex's base instructions on every call (35,000-40,000 input tokens per call in M0) where the app-server takes empty ones; OpenAI's app-server page points automation to the Codex SDK, which is not available for Rust. The app-server path follows claude-mem (an ephemeral read-only thread, empty base instructions, an output schema, Codex's tools, hooks, memories and MCP servers turned off and checked, and the loaded instruction files checked), with MemBaton's own Codex home (U30). Codex has no setting that leaves the user's `AGENTS.md` out (only `CODEX_HOME` does; upstream requests are open or closed as not planned), and a copy of `auth.json` is unsafe because refresh tokens rotate: whichever copy refreshes second is logged out. A symbolic link shares one file and its commit lock, which Codex's storage code handles, and needs no second login. A one-entry `model_catalog_json`, a documented setting, removes the patch tool Codex otherwise registers for the model. Claude through the unmodified `claude` binary in print mode with no setting sources, tools or MCP servers (the Agent SDK does the same; there is none for Rust; `--bare` cannot use a plan login). Anthropic and OpenAI through their HTTP APIs with keys from `~/.membaton/.env`. The user picks the model; Haiku and Luna are the expected choices.
- No backend means no automatic checkpoints, and session-start says so once per host (U29); the agent can still write one with `work_checkpoint`.
- Cost: a call carries at most about 24,000 characters plus the previous checkpoint. At Haiku 5.5 prices a typical call costs well under one cent; a 200-call day stays under about $1.
- Terms and remaining risks:
  - Anthropic permits a user to sign in to the unmodified Claude Code binary with their own plan, and signed-in `claude -p` draws from the plan's limits. Its rule that developers may not "collect, store, or intermediate Claude.ai credentials or session tokens" makes a token the user places in MemBaton's `.env` (created with `claude setup-token`) a grey area; MemBaton never reads Claude's own credential files. Legal judgment not confirmed.
  - OpenAI recommends API keys for automation; a ChatGPT login works with the app-server and draws from the plan's limits. Whether its terms' "no programmatic extraction" applies to local automation is not confirmed.
  - Plan-login backends share the usage limit with the user's own sessions; the daily cap bounds it.
  - A transcript sent to the other vendor's model (for example a Claude session summarized by an OpenAI model) is a disclosure the same-vendor backends do not make; the user chooses the backend.
- Not included: OpenRouter, an LLM call in a hook's or MCP request's path, per-tool-call observations.
