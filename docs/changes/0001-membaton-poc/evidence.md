# 0001 MemBaton PoC: host and library evidence

- Status: the Codex side (Q1-Q7, Q9) is finished. On the Claude side (Q8, Q9), the items that need a model response are waiting for a user run.
- Question list: Q1-Q10 in [plan.md](plan.md#m0-host-contract-spike).
- This document is the evidence for the decisions in [intent.md](intent.md); the contract is set by [spec.md](spec.md). Facts were collected by subagents and direct checks, and external facts give their source.

## Tools

Observed with: files in this repository.

| File | Role |
| --- | --- |
| `spikes/m0/server.py` | Streamable HTTP MCP server using only the standard library. Logs requests as JSONL. Does not log Authorization values, only the kind (ok, missing, empty, placeholder, other). Has a `crash` tool, a `MBSPIKE_STATEFUL=1` session mode, and `/hook/prompt` and `/hook/stop` http hook paths |
| `spikes/m0/한글 경로/probe.py` | Run as a hook; records the parent process, argv and stdin, and prints a Hangul codeword in UTF-8 |
| `spikes/m0/spawn_probe.py`, `heartbeat.py` | Record the hook process's job-object membership and limit flags, and launch the heartbeat process detached with breakaway |
| `spikes/m0/loop.py` | Restarts the server at 3-second intervals to imitate a daemon restart |
| `spikes/m0/claude-check.ps1` | Claude-side check. The user runs it in an ordinary terminal |

Common form of a Codex run:

```
codex exec --ignore-user-config --dangerously-bypass-hook-trust --skip-git-repo-check --ephemeral --json \
  -s read-only -C <temp folder> -c model_reasoning_effort="low" \
  -c mcp_servers.mbspike.url="http://127.0.0.1:47899/mcp" \
  -c mcp_servers.mbspike.bearer_token_env_var="MBSPIKE_TOKEN" \
  -c mcp_servers.mbspike.default_tools_approval_mode="approve" \
  -c 'hooks.SessionStart=[{hooks=[...]}]' ...  "<prompt>"
```

In the first run (A), asking the model for the `MBM0-...` marker as is made the model treat the developer context as private and not answer. After that, the prompt used the form "테스트 기록(비밀 아님)의 코드워드" (codeword of a test record, not a secret).

## Codex results

Observed with: Codex CLI 0.173.0, Windows 11 Pro 26200, 2026-12-04.

| Q | Answer | Basis |
| --- | --- | --- |
| Q1 | A server that comes up 6 seconds late is still reached by retries during startup. If the server dies and comes back, a stateless server just continues; if a server that uses session IDs returns 404, Codex sends `initialize` again and makes the same call succeed. With no server, it starts without MCP tools (17 seconds). In that case, if there is an `mcp_tool` hook, the session grows to 136 seconds | Runs E, F1, F2, D2, D |
| Q2 | Yes. `hookSpecificOutput.additionalContext` returned by an `mcp_tool` hook enters the model in both SessionStart and UserPromptSubmit. Plain text on a command hook's stdout also enters | Run B: the model answered the codewords of all three paths |
| Q3 | `commandWindows` runs with `pwsh.exe` (PowerShell 7), not cmd.exe. It works with or without a leading `&`, and path arguments with spaces and Hangul work too | Parent process of probes H1, H2, H3 |
| Q4 | Hangul is not garbled. Command stdout (UTF-8 bytes), `mcp_tool` JSON and MCP tool results all arrived as they were | Run B |
| Q5 | In a `tools/call` made by the model, `_meta` has `sessionId`, `threadId` and `x-codex-turn-metadata` (session_id, turn_id, model, sandbox_mode, etc.). In a call made by a hook, `_meta` has only `threadId`. The HTTP headers carry no session ID (User-Agent `codex-mcp-client/0.173.0`, `mcp-protocol-version: 2025-06-18`). `clientInfo` in `initialize` is `codex-mcp-client` | Run B request log |
| Q6 | No. A tool put in `disabled_tools` disappears from the model's list, but an `mcp_tool` hook that calls the same tool does not reach the server either (skipped without an error). A hook-only tool can be used only if it is also visible to the model | Run C: 0 `tools/call` |
| Q7 | Yes. When a Stop `mcp_tool` returns `{"decision":"block","reason":...}`, the reason sentence goes in as new input and the session proceeds one more turn. `stop_hook_active` on the second Stop call is the JSON boolean `true` | Runs A, B |
| Q9 | The hook process is inside a job object created by Codex. The limit flags 0x2800 are BREAKAWAY_OK and KILL_ON_JOB_CLOSE. Detaching with `CREATE_BREAKAWAY_FROM_JOB` succeeded, and the heartbeat kept updating after Codex ended. If started without breakaway, it dies together when that Codex ends | Run H (run outside jobrun) |
| Q10 | 47821 is free and outside the excluded range (50000-50059) | Earlier check |

Hook input (stdin) fields:

- SessionStart: `session_id, transcript_path, cwd, hook_event_name, model, permission_mode, source`
- UserPromptSubmit: the fields above plus `turn_id, prompt`, without `source`
- The `input` template values `${session_id}`, `${cwd}`, `${turn_id}`, `${stop_hook_active}` of an `mcp_tool` hook were all replaced with real values

## Claude Code results (partial)

Observed with: Claude Code 2.1.336, Windows 11 Pro 26200, 2026-12-04.

A `pwsh -Command` call meant to check the syntax of `claude-check.ps1` joined the file path as a command, so the script actually ran in the Bash of this work session (2026-12-04 11:41 KST). Claude ended without calling the model, with "Failed to authenticate: OAuth session expired and could not be refreshed" (API time 0, tokens 0, `--no-session-persistence`). The hooks and the MCP connection happen before the model call and were recorded. No process remained, and thanks to `--setting-sources project` and `--strict-mcp-config`, user settings and plugins were not loaded, so no claude-mem record was made.

- MCP: it first sends `server/discover` (protocol 2026-07-28, clientInfo in `_meta`), and when the spike server returned -32601 it fell back to `initialize` (2025-11-25). The two hosts connect in different protocol eras.
- A string command hook runs with Git Bash (`bash.exe`). The exec form (`command` + `args`) is run directly by `claude.exe` without a shell, and paths with spaces and Hangul work.
- Hook input: SessionStart `session_id, transcript_path, cwd, hook_event_name, source`. UserPromptSubmit adds `prompt_id, permission_mode, prompt`.
- An http hook sent the token in the header expanded through `allowedEnvVars` (User-Agent `axios/1.15.2`).
- When the token environment variable is missing: MCP sent `${MBSPIKE_TOKEN}` literally (401, only a "Missing environment variables" warning in the debug log), and the http hook sent an empty Bearer (401, failed silently).
- Q9 (partial): the hook process was inside a job with limit 0x1800 (BREAKAWAY_OK, SILENT_BREAKAWAY_OK, no KILL_ON_JOB_CLOSE), and detaching with breakaway and survival after exit were confirmed. This claude was started from the Bash of this session, which is in the same 0x1800 job, so a result from an ordinary terminal is needed.

### Pending user run

In an ordinary pwsh 7 terminal, run `pwsh -File spikes/m0/claude-check.ps1` and report the result folder path printed at the end. It makes three short calls with sonnet. It does not change Claude's configuration files.

To check: whether the injections (command stdout, http `additionalContext`, Hangul) are visible to the model; whether a block from a Stop http hook makes it proceed once more; whether a `tools/call` made by the model carries a session ID (in `_meta` or a header); whether it reconnects after a server restart; Q9 in an ordinary terminal; and the error the model receives when the token is missing.

## Related facts

Observed with: Codex CLI 0.173.0, Windows 11 Pro 26200, 2026-12-04.

1. By default Codex requires approval for MCP tool calls. With `approval_policy="never"` it failed with "MCP tool call requires approval, but approval policy is never" (run A). A per-server `default_tools_approval_mode="approve"` fixed it. `mcp_tool` hook calls needed no approval.
2. `--ignore-user-config` does not turn off user hooks. Nine Codex test runs left 9 `sdk_sessions` rows and 7 `session_summaries` rows, with the temp folder as cwd, in the user's claude-mem DB. Adding `-c features.hooks=false` turned off both inline hooks and user hooks (claude-mem records did not increase; the probe did not run).
3. With no server, three `mcp_tool` hooks extended the session from 17 seconds to 136 seconds (runs D and D2). This is estimated at about 40 seconds per hook; it was not measured per hook.
4. Even one simple prompt had Codex input_tokens of 35 to 40 thousand (cache included) (runs C, D). The value includes user hook and skill injection.

## Cleanup

- The spike server was started and stopped through jobrun for every run. The heartbeat ends by itself after 60 seconds, and no process remained at the time of checking.
- The temp folders (`mbm0out.*`, `mbm0work.*`, `mbm0claude.*`, own test folders) were deleted after their evidence was moved into this document.
- The test records in the claude-mem DB (related fact 2) are in another tool's DB, so they were not deleted. To delete them, use claude-mem's own feature.

## Host contract facts from the documentation

Observed with: documentation pages read on 2026-12-04 (Claude Code: code.claude.com/docs/en/hooks, /mcp and /memory; Codex: learn.chatgpt.com/docs/hooks and /docs/extend/mcp). The Codex documentation moved: `developers.openai.com/codex/*` answers 308 and redirects to `learn.chatgpt.com/docs/*`.

### Claude Code

- Claude Code reads `AGENTS.md` directly as project instructions from v2.1.277 when no `CLAUDE.md` or `CLAUDE.local.md` exists in the working directory or above it. In some sessions it cannot, and a `CLAUDE.md` that imports `AGENTS.md` is the fallback.

- Hook handler kinds: `command`, `http`, `mcp_tool`, `prompt`, `agent`
- SessionStart supports only `command` and `mcp_tool`. MCP is not ready at execution time, so an `mcp_tool` may be skipped.
- `additionalContext` has a limit of 10,000 characters per string.
- The exec form (`command` + `args`) runs without a shell and is safe for paths with spaces and Hangul.
- Remote HTTP MCP connection
  - If the first connection fails with a transient error, it retries.
  - If the connection drops midway, it reconnects 5 times with exponential backoff, and after that keeps retrying for up to about a day.
  - With the discovery cache turned on (`MCP_DISCOVERY_CACHE=1`), it connects at the first tool call.
- The result text of an `mcp_tool` hook is interpreted by the same rules as the stdout of a command hook.

### Codex

- Hooks are enabled by default, and the handlers are `command` and `mcp_tool`.
- User-managed hooks need trust approval in `/hooks`. When the definition changes, it must be approved again.
- The default limit of `additionalContext` for SessionStart and UserPromptSubmit is 2,500 tokens (adjustable with `additionalContextLimit`).
- An `mcp_tool` hook calls a tool of an already connected MCP server with `${field}` template arguments.
- HTTP MCP supports `url`, `bearer_token_env_var`, `required` and `startup_readiness`. A stdio server can start at first use if the tool list is cached.
- `notify` is legacy. Codex has its own Memories feature (`features.memories`). It is off on this PC.
- Windows hook shell: a subagent reported `%COMSPEC% /C`. But the claude-mem hook definition on this PC uses the PowerShell call operator `&` in `commandWindows`. M0 Q3 confirmed pwsh (see Codex results).

## Library facts

Observed with: crates.io, GitHub and sqlite.org pages read on 2026-12-04; the FTS5 behavior was checked in a local experiment with SQLite 3.50.4.

| Subject | Finding | Source |
| --- | --- | --- |
| rmcp | 3.12.1 (2026-12-02). Supports stdio and Streamable HTTP servers. 10 releases between 3.5 and 3.12 | crates.io, github.com/modelcontextprotocol/rust-sdk |
| rusqlite | 0.43.0. `bundled` is SQLite 3.54.1 and includes FTS5 | crates.io, libsqlite3-sys build.rs |
| SQLite WAL | The bug of concurrent-write and checkpoint corruption in 3.7.0 to 3.51.2 was fixed in 3.51.3 | sqlite.org/wal.html |
| Lindera | 7.3.0. Embedding ko-dic increases the binary by about 80MB (measured in debug on Linux), the dictionary is downloaded at build time, Rust 1.89 or later | crates.io, lindera-tantivy issue #116 |
| MCP specification 2026-07-28 | Streamable HTTP requires `Origin` validation; binding 127.0.0.1 and authentication are recommended | modelcontextprotocol.io/specification/latest |

### Storage and Korean search

- FTS5 `unicode61` treats a Hangul eojeol (space-delimited Korean word) as one token. A search for `인증` does not find `인증에서`.
- `trigram` returns 0 results for queries shorter than 3 characters, so it cannot find two-syllable words (`오류`, `인증`).
- rusqlite has no FTS5 custom tokenizer API. So tokens decomposed in Rust beforehand are stored in an ordinary FTS5 column.
- Draft of 25 evaluation queries: particle and inflected forms, mixed Korean-English, identifiers, paths, NFC/NFD, 1-2 syllables, and queries that must return no result. It is built in M5 as `eval/korean-queries.json`.

## Other memory tools and claude-mem on this PC

Observed with: source code on GitHub of claude-mem 17.2.1, Engram 3.7.2, AgentMemory 0.9.34 and MCP Memory Service 13.2.1, 2026-12-04. Their structures and what they imply are in intent.md (Rationale).

### claude-mem measurement basis

Observed with: the claude-mem installed on this PC, read-only, 2026-12-04. Its hooks run `%LOCALAPPDATA%/claude-mem/bin/claude-mem.exe`; the plugin cache holds 15.18.4 and 16.1.5 bundles, and which version runs was not checked. Inputs: Claude transcripts of the last 14 days (511), Codex transcripts (121) and `~/.claude-mem/claude-mem.db`.

Lengths of the 7,686 claude-mem summaries of the last 30 days, in characters; the body is 56% Hangul:

| Field | p50 / p90 |
| --- | --- |
| Whole summary | 720 / 1,471 |
| request | 59 / 114 |
| learned | 166 / 356 |
| completed | 165 / 361 |
| next_steps | 120 / 259 |

The other measurements and what they support are in intent.md (Rationale).

### How claude-mem uses an LLM

Observed with: the installed claude-mem bundle code and official docs, 2026-12-04. The findings are in intent.md (Rationale).
