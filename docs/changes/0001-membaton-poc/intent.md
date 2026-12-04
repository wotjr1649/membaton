# 0001 MemBaton PoC: Intent

- Status: decisions current for revision 11. Audit state: [review.md](review.md).
- Basis: [shared chat analysis](../../shared-chat/analysis.md), [host and library evidence](evidence.md), [spec](spec.md), [plan](plan.md)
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
- No separate observer AI by default. The host AI doing the work writes the summaries.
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
| D11 | The Stop hook nudges for a checkpoint once |
| D12 | claude-mem is turned off only in the verification project |
| D13 | Worktree: only decisions are shared across the project; checkpoints are limited to the worktree |
| D14 | `setup` only prints configuration snippets. After U6, it creates the Claude plugin files in MemBaton's own folder and only prints the install command |
| D15 | Recovery grace period for superseded and forgotten items: default 7 days, adjustable in settings |
| D16 | Additional features: re-injection after compaction, injected-token logging, display of old decisions |
| D17 | Features left out: semantic-search injection per prompt, related memory on file read, skill bundle, keyword triggers |
| D18 | OpenRouter is not used. How to use Claude and Codex as an LLM is decided separately, following the [LLM-use proposal](#llm-use-proposal) below |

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
| U7 | All repository documents are in English; `docs/shared-chat/` stays a verbatim ChatGPT archive. The living records are intent, spec, plan and evidence, and the contract carries no audit IDs, decision IDs or revision history |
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
| U25 | After C8-C10 (2026-12-05): hooks run git without the connection held and only as often as needed (a new session-start reuses the branch and HEAD it read for its start values; Stop reads HEAD without the branch); the Stop nudge stays; the Codex copy also waits for the token file within its 8 seconds; the copy's timing tests take Codex's 10-second helper limit as their upper bound |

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

### How other tools use an LLM (D18)

From the installed claude-mem bundle code and official docs ([evidence.md](evidence.md#how-claude-mem-uses-an-llm)).

- claude-mem with Codex: it does not use `codex exec`. It talks JSON-RPC to `codex app-server --listen stdio://`. It links `auth.json` into a temporary `codex-home` (copies it on Windows) and gives `thread/start` `ephemeral:true`, `sandbox:"read-only"` and empty base instructions. It turns off about 30 features and inherited MCP servers and verifies the lock from the response. Output uses `outputSchema`. Two concurrent calls, batches of 8, 32,000 characters, reasoning low. It accepts only ChatGPT login.
- claude-mem with Claude: it starts the Claude Code binary through Agent SDK `query()` with `tools:[]`, `settingSources:[]`, `strictMcpConfig`, empty MCP, model haiku.
- Cost driver: it creates and summarizes an observation for every tool call. On this PC the observations and summaries all ran on the Codex backend, at tens to thousands per day.
### LLM-use proposal

Proposal for the separate decision named in D18.

1. The default is no LLM calls (`llm.backend = "none"`). A checkpoint is written by the working host through the Stop nudge (D11), and a period summary is made deterministically by grouping checkpoints in time order. An LLM is not used to judge secrets either; sending text to a model is itself a leak.
2. Every use that is worth having is manual and optional.

| Use | Backend | Run | Limit | On failure |
| --- | --- | --- | --- | --- |
| Cleanup suggestions for decisions near expiry (`membaton consolidate`) | Codex | By the user directly | 8,000 characters of input per call, 3 times a day | Change nothing. Write only after user confirmation |
| Search-evaluation judging (M5, M6) | Codex, reasoning low | Development script | Fewer than 100 calls | Skip that metric |
| Korean-English alias draft | Codex | Once during development | A few calls | Not put into the product path |

3. Codex is the first backend. It uses the stored login as is and has `--ephemeral`, a read-only sandbox and `--output-schema`. Claude failed in this environment because a shell child process does not receive the OAuth token (M0), and storing a long-lived token (`claude setup-token`) is the user's decision, so Claude is left out of the default candidates.
4. Codex call form:

```
codex exec --ephemeral --ignore-user-config -c features.hooks=false -s read-only \
  --skip-git-repo-check --output-schema <schema file> --json -C <empty temp folder>   (prompt on stdin)
```

   - `--ignore-user-config` alone still ran the user's hooks, and claude-mem recorded the call. Adding `-c features.hooks=false` turned them off (M0). Whether plugin and skill injection remain was not checked.
   - Limit of 120-180 seconds, one at a time through a file lock, input is memory text only (no conversation text or tool output), secrets are redacted before sending, and the result is treated as `trust=agent` data.
   - Even one simple prompt had 35-40 thousand input_tokens (M0). This is why a daily limit is set.
5. Not included: LLM calls inside the hook or daemon request path, `codex app-server` (experimental), OpenRouter, API-key defaults.

### Terms of use and remaining risks

- Anthropic: the Pro and Max usage limits assume an individual's ordinary use of Claude Code and the Agent SDK. Using an unmodified binary with one's own account is not prohibited but is not explicitly permitted either (legal judgment not confirmed).
- OpenAI: the official documentation points to `codex exec` as a path supported by the plan. Whether the terms' "no programmatic extraction" applies to local automation is not confirmed.
- The usage limit is shared with the user's own sessions. It is bounded by default off, manual runs and a daily limit.
- Sources: https://code.claude.com/docs/en/headless , https://code.claude.com/docs/en/legal-and-compliance , https://learn.chatgpt.com/docs/non-interactive-mode , https://learn.chatgpt.com/docs/auth , https://openai.com/policies/row-terms-of-use/
