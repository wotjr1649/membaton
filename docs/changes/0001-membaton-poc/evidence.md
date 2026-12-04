# 0001 MemBaton PoC: host and library evidence

- Status: M0 (Q1-Q10), M0b (B0-B5) and M0c (C1-C7; C4 for the values listed there) are finished; B6 moved to the M2 tests. The re-runnable host check is `spikes/host-check/`.
- Question list: Q1-Q10 in [plan.md](plan.md#m0-host-contract-spike).
- This document is the evidence for the decisions in [intent.md](intent.md); the contract is set by [spec.md](spec.md). Facts were collected by subagents and direct checks, and external facts give their source.

## Tools

Observed with: files in this repository. The M0 runs used the same files under `spikes/m0/` (commit `57dfa85`), since merged into `spikes/host-check/`.

| File | Role |
| --- | --- |
| `spikes/host-check/server.py` | Streamable HTTP MCP server using only the standard library. Logs requests as JSONL. Does not log Authorization values, only the kind (ok, missing, empty, placeholder, other). Has a `crash` tool, a `MBSPIKE_STATEFUL=1` session mode, `MBSPIKE_ROTATE=1` (after the first `tools/call` only a rotated token is accepted), and `/hook/prompt` and `/hook/stop` http hook paths |
| `spikes/host-check/probe.py` | Run as a hook or as an MCP header helper; records input, working directory, `CLAUDE_PROJECT_DIR`, and parent and ancestor processes with creation times; returns Hangul codewords, a `systemMessage`, a one-time Stop block, or a header value that is wrong on the first run (`bad`) or rotated after it (`rotate`); with `spawn` the helper starts the heartbeat probe on its first run. The run scripts copy it into a folder whose name has a space and Hangul |
| `spikes/host-check/spawn_probe.py`, `heartbeat.py` | Record the hook process's job-object membership and limit flags, and launch the heartbeat process detached with breakaway |
| `spikes/host-check/loop.py`, `proxy.py` | Restart the server at 3-second intervals to imitate a daemon restart; a logging HTTP proxy that records only method and target |
| `spikes/host-check/claude-check.ps1`, `codex-check.ps1` | Claude and Codex run scripts (M0 and M0b; `-Set m0c` for M0c). Claude: a terminal where it is logged in. Codex: the test-only `CODEX_HOME` |
| `spikes/host-check/job_check.py` | Prints whether the process is in a job object and the job's limit flags (M0c C6) |

Common form of an M0 Codex run (the host-check scripts use `-s workspace-write` with `windows.sandbox="unelevated"` and the test-only `CODEX_HOME` instead of `--ignore-user-config`):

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

## Claude Code results

Observed with: Claude Code 2.1.336, Python 3.14, Windows 11 Pro 26200, 2026-12-04.

The first observations came from an accidental run in this work session's Bash, where Claude could not authenticate, so they cover only what happens before the model call:

- MCP: it first sends `server/discover` (protocol 2026-07-28, clientInfo in `_meta`), and when the spike server returned -32601 it fell back to `initialize` (2025-11-25). The two hosts connect in different protocol eras.
- A string command hook runs with Git Bash (`bash.exe`). The exec form (`command` + `args`) is run directly by `claude.exe` without a shell, and paths with spaces and Hangul work.
- Hook input: SessionStart `session_id, transcript_path, cwd, hook_event_name, source`. UserPromptSubmit adds `prompt_id, permission_mode, prompt`.
- An http hook sent the token in the header expanded through `allowedEnvVars` (User-Agent `axios/1.15.2`).
- When the token environment variable is missing: MCP sent `${MBSPIKE_TOKEN}` literally (401, only a "Missing environment variables" warning in the debug log), and the http hook sent an empty Bearer (401, failed silently).

The rest comes from `spikes/host-check/claude-check.ps1` and an interactive session, run in a herdr pane where Claude is logged in, with `--setting-sources project` and `--strict-mcp-config` (user settings, plugins and claude-mem not loaded; the script measures the claude-mem `sdk_sessions` and `session_summaries` row counts before and after, and they did not change). The results below are from the script's latest full run, except the interactive rows. Manual parts: the interactive session after `claude-check.ps1 -Prepare` (B1 (3) from its saved hook log; B1 (6) read on screen, not saved) and the plugin install (B1 (5)).

| ID | Result | Basis |
| --- | --- | --- |
| Q8 | The model saw every injection, with Hangul intact: exec-form and string command hooks (SessionStart `additionalContext`), the http UserPromptSubmit hook, and plain text from the detached-process hook. A Stop http hook block made it go one more round. After the spike server crashed and restarted, the next `tools/call` succeeded on the same connection (stateless server). With the token variable unset, the model saw `AUTH_HEADER_REJECTED ... HTTP 401`, and the http hook sent an empty Bearer | Run 1 and run 3 message streams, spike server log |
| Q9 | Inside the herdr pane the hook process was in a job with limit 0x3c00 (BREAKAWAY_OK, SILENT_BREAKAWAY_OK, KILL_ON_JOB_CLOSE). Detaching with `CREATE_BREAKAWAY_FROM_JOB` succeeded and the heartbeat kept updating after Claude ended | `spawn.json`, heartbeat file |
| B1 (1) | `headersHelper` runs through `cmd.exe` (parent `cmd.exe`, grandparent `claude.exe`), not Git Bash, although string command hooks run in Git Bash. Of the three spec section 3 forms only the cmd form `"C:\Program Files\...\python.exe" -I "...\space and 한글\probe.py" ...` worked; the Git Bash and pwsh forms failed, and Claude then tried OAuth discovery and Dynamic Client Registration against the server | Helper log, spike server log |
| B1 (2) | The helper's ancestor list contained the `claude.exe` process (same pid and creation time) that was the parent of the exec-form hooks of the same session | Helper and hook logs |
| B1 (3) | `CLAUDE_PROJECT_DIR` was set in exec-form hooks (backslashes) and string Git Bash hooks (forward slashes, `C:/…`) and stayed the start root after the model ran `cd spikes` and after `/clear`. The hook `cwd` followed the model's `cd` and went back to the start root after `/clear`. `/clear` started a new `session_id` (SessionStart `source = clear`) in the same `claude.exe` process. The helper environment has no `CLAUDE_PROJECT_DIR` | Hook log of the interactive session; run 1 hook log (string hook S1, forward slashes); run 1 helper log (helper environment) |
| B1 (4) | The helper runs once when the connection opens. After a 401 caused by its first value, Claude ran it again 0.6 seconds later and the retry with the new value succeeded. A server restart on a stateless server did not run it again | Helper log, spike server log |
| B1 (5) | With `CLAUDE_CONFIG_DIR` set to an empty test folder, `claude plugin marketplace add <folder>` and `claude plugin install membaton@<marketplace>` installed the plugin without authentication, copying it into the plugin cache. Loaded with `--plugin-dir`, plugin hooks in exec form (`command` + `args`) ran with `claude.exe` as their parent, and the plugin MCP server with a cmd-form `headersHelper` connected. `--strict-mcp-config` also drops plugin MCP servers | Isolated config folder listing, hook and helper logs |
| B1 (6) | The SessionStart `systemMessage` is shown to the user as `SessionStart:startup says: <message>` (and `SessionStart:clear says:` after `/clear`) | Pane screen |
| B4 (Claude) | An exec-form command Stop hook printing `{"decision":"block",...}` made Claude go one more round; the second Stop had `stop_hook_active: true` | Run 2 hook log and messages |
| B5 (Claude) | With `HTTP_PROXY` and `HTTPS_PROXY` set and no `NO_PROXY`, the MCP requests to 127.0.0.1 went through the proxy (`POST 127.0.0.1:<port>/mcp`), as did the API traffic; the http hook did not | Proxy log |
| Q5 (Claude) | A model-initiated `tools/call` carries only `claudecode/toolUseId` and `progressToken` in `_meta`, and no session header | Spike server log |
| B1 (4, mid-session) | When the server stopped accepting the cached value after the first `tools/call`, Claude ran the helper again, reconnected (`server/discover`, `initialize`) and retried the call, which succeeded (run 5) | Helper log, spike server log |
| B1 (job) | The Claude helper process is in a job with limit 0x1800 (BREAKAWAY_OK, SILENT_BREAKAWAY_OK). A heartbeat started from the helper with `CREATE_BREAKAWAY_FROM_JOB` kept updating after Claude ended (run 5) | `helper-spawn/spawn.json`, heartbeat file |
| B5 (Claude, NO_PROXY) | With `NO_PROXY=127.0.0.1` added, the MCP requests went directly to the server; only API traffic used the proxy (run 4n) | Proxy log |

Claude hook input keys seen: SessionStart `cwd, hook_event_name, session_id, source, transcript_path` (interactive sessions add `model, scratchpad_dir`); UserPromptSubmit adds `permission_mode, prompt, prompt_id`; Stop adds `background_tasks, effort, last_assistant_message, permission_mode, prompt_id, session_crons, stop_hook_active`.

## Related facts

Observed with: Codex CLI 0.173.0, Windows 11 Pro 26200, 2026-12-04.

1. By default Codex requires approval for MCP tool calls. With `approval_policy="never"` it failed with "MCP tool call requires approval, but approval policy is never" (run A). A per-server `default_tools_approval_mode="approve"` fixed it. `mcp_tool` hook calls needed no approval.
2. `--ignore-user-config` does not turn off user hooks. Nine Codex test runs left 9 `sdk_sessions` rows and 7 `session_summaries` rows, with the temp folder as cwd, in the user's claude-mem DB. Adding `-c features.hooks=false` turned off both inline hooks and user hooks (claude-mem records did not increase; the probe did not run).
3. With no server, three `mcp_tool` hooks extended the session from 17 seconds to 136 seconds (runs D and D2). This is estimated at about 40 seconds per hook; it was not measured per hook.
4. Even one simple prompt had Codex input_tokens of 35 to 40 thousand (cache included) (runs C, D). The value includes user hook and skill injection.

## Cleanup

- M0: the spike server was started and stopped through jobrun for every run; the temp folders (`mbm0out.*`, `mbm0work.*`, `mbm0claude.*`, own test folders) were deleted after their evidence was moved into this document.
- Host check: the run scripts stop the processes they start in a `finally` block (the heartbeat ends by itself after 60 seconds). Their result folders stay under `%LOCALAPPDATA%/membaton-test` until the evidence is recorded and audited, and are then deleted; the test-only Codex home stays there for reruns.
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
| M2a crates | Pinned in `Cargo.toml` (2026-12-04): rmcp 3.12.1 (server, transport-streamable-http-server, macros; the stateless settings compiled under the spec's names), axum 0.8.9, tokio 1.54.1, clap 4.6.10, hmac 0.13.0, windows-sys 0.61.2. Random bytes come from `BCryptGenRandom` | `Cargo.toml`, `cargo test` (143 passed) |
| M2c hook and start | `membaton hook codex prompt`, 30 runs, debug build, against a running test daemon with a registered session: p50 24-36 ms, p95 25-112 ms over four runs (112 ms on a busy machine). cargo 1.100.0 runs test processes in a job with limit 0x2000, which refuses `CREATE_BREAKAWAY_FROM_JOB`, so the real breakaway start and the check that the daemon keeps no hook pipe run in five ignored tests started outside Cargo (all passed, 2026-12-04). `scripts/run_breakaway_tests.py` runs them; its first run right after a build failed the 4.5-second session-start limit three times while Microsoft Defender used a full CPU core and hook p50 was 158 ms, and the next runs passed. Cargo allows breakaway from commit e0064d2d6 (2026-09-28, `JOB_OBJECT_LIMIT_BREAKAWAY_OK` in `src/util/job.rs`), which the `rust-1.101.0` branch of cargo contains; Rust 1.101 is due 2026-12-24 | `tests/hookcli.rs` `hook_latency_of_codex_prompt`, `tests/ensure.rs`, `tests/helpers.rs` |
| M3 concurrency and failures | `tests/concurrency.rs`, debug build, 20 clients with their own Codex sessions on one daemon, both limits at 100000. With git run under the connection mutex (as built in M2b) every count held, but one call waited up to 138 s and the file took 1,263-1,426 s; with git moved outside it, 20 concurrent git runs passed the 2-second git limit and 9 of 4,000 rows stored no HEAD. With one git read per worktree outside the mutex, two runs: 20x200 writes 83-148 s (4,000 rows with distinct ids and `seq`, all at the repository HEAD); `event_id` retransmission 17-21 s (12 ids, one row and one first write each); same-topic contention 79-122 s (200 successes at revisions 1-200, 2,227 and 2,380 conflicts); `taskkill /F` in three rounds 23-33 s (300-304 writes acknowledged at each kill with 20 in flight; `integrity_check` and the FTS5 integrity check passed, every acknowledged write was present, restarts took 0.51-0.52 s); slowest call 0.8-6.9 s; whole file 216-310 s. Two timing-sensitive `tests/helpers.rs` tests failed once when run right after a load run and passed alone (2026-12-05) | `cargo test --test concurrency -- --ignored --nocapture` |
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

## M0b results

Observed with: Codex CLI 0.173.0, Python 3.14, Windows 11 Pro 26200, 2026-12-04. Rows marked "first run" come from ad hoc runs whose raw data was not kept; the other rows come from `spikes/host-check/codex-check.ps1` (runs cx1-cx4), whose helper and hook commands use a Python path with a space and a probe in a folder named with a space and Hangul, written in the cmd form (helper) and the pwsh form `& '…'` (`commandWindows`) of spec section 3.

| ID | Result | Basis |
| --- | --- | --- |
| B0 | With `CODEX_HOME` set to a test-only home, Codex read only that home's config: `codex mcp list` showed only a probe server (first run). In the logged-in test home, inline test hooks ran, and the claude-mem `sdk_sessions` and `session_summaries` row counts did not change (measured in the first run and in the last script run). Codex does not create its helper binaries under a temporary folder, so the test home must not live under `%TEMP%` (first run, raw data not kept). codex-check.ps1 runs only in a home marked with a `.membaton-test-home` file | `codex mcp list` in both homes; claude-mem row counts before and after |
| B2 | Codex runs `http_headers_helper` through `cmd.exe` (parent `cmd.exe`, grandparent `codex.exe`); the cmd form with quoted paths containing a space and Hangul worked. Working directory: the session folder. Environment: 21 variables, including `COMSPEC`, `PATH` and `SHELL`, without `CODEX_HOME`. It runs once per connection. After a 401 on `initialize` (first value wrong), Codex ran it again 0.3 seconds later and the retry with the new value succeeded. Mid-session, when the server stopped accepting the cached value after the first `tools/call`, Codex ran the helper again and retried the same call, which succeeded without a new `initialize`. This matches the documentation (https://learn.chatgpt.com/docs/extend/mcp): headers are cached per connection and refreshed once after a 401 or 403, with a retry only when the value changed. The helper timeout was not tested | Helper log, spike server logs (cx1, cx4) |
| B2 (job) | The helper process is in a job with limit 0x2000 (KILL_ON_JOB_CLOSE only): starting a child with `CREATE_BREAKAWAY_FROM_JOB` failed with access denied, and a heartbeat child started without breakaway wrote no heartbeat at all (no `heartbeat.txt`). So a daemon cannot be started from the Codex helper; Codex hooks (job 0x2800, BREAKAWAY_OK) can (M0 Q9) | `helper-spawn/spawn.json` (cx4) |
| B2 (cold start) | Ad hoc runs with the daemon stopped, emulating spec section 1: the SessionStart hook started the server detached with breakaway, and the helper waited up to 3 seconds for `/health`, then emitted the real token or `Bearer invalid`. Codex started the helper about 2.3-4.2 seconds before the hook (2.3 and 4.2 in these runs, 3.1 in cx1). Run 1 (gap 2.3 seconds, server up 0.5 seconds after the hook): the helper saw it within its wait and the model called the tool. Run 2 (gap 4.2 seconds, so the helper's wait had most likely ended before the hook ran; the test server was deliberately delayed 4 seconds): the helper's value was `invalid`, Codex's startup retry got a 401, ran the helper again and connected (`tools/list` answered), but no `tools/call` arrived; the agent messages were "I'll look for the mbspike ping tool." and "The mbspike ping tool is unavailable in this session. No call was made." M0 Q1 showed a server 6 seconds late reached by startup retries; whether the model then saw the tool was not recorded there | Ad hoc run logs (`requests.jsonl`, `helper.jsonl`, `starter.jsonl`) and the agent messages (`codex-items.txt`); the run folders were deleted after the audit |
| B3 | A model-initiated `tools/call` carries `_meta.sessionId`, equal to the hook input `session_id` of the same run (`_meta` keys: callId, x-codex-turn-metadata, threadId, sessionId, windowId, itemId, progressToken). With `windows.sandbox = "unelevated"` the model ran `Set-Location sub; Get-Location` as its own `pwsh.exe -Command` process (output: the `sub` folder); every hook, including the following PostToolUse and Stop, had the session folder as `cwd`. In the first run, without the sandbox setting, the model's shell commands were blocked | Spike server log, hook log, command output (cx1) |
| B4 (Codex) | A command Stop hook printing `{"decision":"block","reason":...}` made Codex continue the same turn; the next Stop arrived with `stop_hook_active: true`. With `model_auto_compact_token_limit=20000`, automatic compaction ran PreCompact and PostCompact (`trigger: auto`) and then SessionStart with `source: compact` and the same `session_id` | Hook logs (cx1, cx2) |
| B5 (Codex) | With `HTTP_PROXY` and `HTTPS_PROXY` set and no `NO_PROXY`, Codex sent its MCP requests to 127.0.0.1 through the proxy (`POST 127.0.0.1:<port>/mcp`), as well as its API traffic. With `NO_PROXY=127.0.0.1` added, the MCP requests went directly to the server | Proxy log (cx3, cx3n) |
| B6 | Not a host contract: what hooks, the header helper and the CLI send to a fake listener depends on MemBaton's own code, so it is tested in M2 | - |

Codex hook input keys seen: SessionStart `cwd, hook_event_name, model, permission_mode, session_id, source, transcript_path`; UserPromptSubmit adds `prompt, turn_id`; Stop adds `last_assistant_message, stop_hook_active, turn_id`; PreCompact and PostCompact `cwd, hook_event_name, model, session_id, transcript_path, trigger, turn_id`.

## M0c results

Observed with: Codex CLI 0.173.0, Claude Code 2.1.336, Python 3.14, Windows 11 Pro 26200, 2026-12-04. Runs: `spikes/host-check/codex-check.ps1 -Set m0c` (c1s8, c1s12, c2r1-c2r3, c4s) and `-Set c4x` and `-Set c4n`, and `claude-check.ps1 -Set m0c` (c4s), `-Set c4x` and `-Set c4n` in a herdr pane, plus the `-Prepare` interactive session. C7 ran `codex-check.ps1 -Set c7` on Codex CLI 0.174.0 (the first release with `http_headers_helper_env_vars`, 2026-12-04; source tag `rust-v0.174.0`). Codex source facts are from the `rust-v0.173.0` tag of github.com/openai/codex.

| ID | Result | Basis |
| --- | --- | --- |
| C1 (Codex) | Codex runs the header helper as `"%COMSPEC%" /Q /D /C ""<command>""` (no `/S`). A helper that slept 8 seconds was used; one that slept 12 seconds was cut off with "MCP HTTP headers helper timed out after 10 seconds". Source: `HELPER_TIMEOUT` of 10 seconds, stdout at most 64 KiB, stderr discarded, a non-zero exit is an error, and the helper runs in a job created without breakaway that is terminated when the helper ends (`codex-rs/http-headers-helper/src/lib.rs`), which explains B2 (job). In c1s8 the turn started before the slow helper answered; the server got `initialize` but the model saw no tool | Helper log (parent command line), c1s12.err, source |
| C1 (Claude) | Claude Code runs the header helper as `cmd.exe /d /s /c ""<command>""`. Both forms strip the outer quote pair, so the spec section 3 cmd form works on both hosts | Helper log (parent command line) |
| C2 | Cold start with a Codex helper wait of 8 seconds (polling `/health` every 0.1 seconds) and a SessionStart hook that starts the server with breakaway and waits for it (server start delay 1 second): in 3 of 3 runs the model called the tool in the first turn. Codex started the helper 3.9, 5.2 and 4.0 seconds before the hook; the server answered 1.2-2.0 seconds after the hook started; the helper answered 5.5-6.9 seconds after it started, and `tools/list` followed within 0.1 seconds. Source: Codex waits at most `mcp_optional_startup_grace_ms` (default 1000) for pending optional servers when it builds a turn's tool list (`codex-rs/config/src/config_toml.rs`). That Codex builds the tool list after the SessionStart hook finishes is inferred from these outcomes; hook end times were not logged. The TUI second-turn check was not run, because the first turn already had the tool | Helper, hook, starter and per-port server logs; agent messages (c2r1-c2r3) |
| C3 | Claude Code, interactive: a manual `/compact` showed "Compacted" and ran SessionStart with `source = compact`, the same `session_id` and the same `CLAUDE_PROJECT_DIR`; the systemMessage appeared as `SessionStart:compact says: …`. Automatic compaction was not run | Hook log, screen |
| C4 | With `HTTP_PROXY` and `HTTPS_PROXY` set and `NO_PROXY=example.com, 127.0.0.1` (a space after the comma), both hosts sent MCP traffic to 127.0.0.1 directly; only API traffic went through the proxy. Windows environment variable names are case-insensitive, so a lowercase `no_proxy` is the same variable | Proxy logs (both c4s) |
| C4 (variables) | With only `ALL_PROXY` set, both hosts sent their MCP requests to `http://127.0.0.1` through the proxy (`POST 127.0.0.1:<port>/mcp`). With only `HTTPS_PROXY` set, Claude did too, while Codex sent them directly (its proxy log has only CONNECT lines to remote hosts; source: `codex-rs/http-client/src/outbound_proxy.rs` uses `HTTP_PROXY`, then `ALL_PROXY`, for `http://`). `HTTP_PROXY` alone was not run. With `NO_PROXY=127.0.0.1` added, both hosts sent their MCP requests directly with `HTTPS_PROXY` alone and with `ALL_PROXY` alone, while their API traffic still went through the proxy (`-Set c4n`) | Proxy logs (`claude-check.ps1` and `codex-check.ps1` with `-Set c4x` and `-Set c4n`) |
| C5 | The Codex helper environment had no proxy variable while they were set (the same 21 variables as B2). Source: the helper gets `env_clear()` plus the fixed Windows list `WINDOWS_CORE_ENV_VARS` (PATH, PATHEXT, SHELL, COMSPEC, SYSTEMROOT, WINDIR, SYSTEMDRIVE, user, profile, program, app data and temp folders, POWERSHELL hints) (`codex-rs/rmcp-client/src/http_headers.rs`, `utils.rs`, `codex-rs/protocol/src/shell_environment.rs`). The Codex SessionStart hook saw `HTTP_PROXY`, `HTTPS_PROXY` and `NO_PROXY` (89 variables). The Claude helper (68 variables) and hook both saw them. No run set `ALL_PROXY` while hooks were logged; hooks inherit the host environment, and M2 tests that the check reads it | Helper and hook logs (both c4s), source |
| C6 | This session's shell and a new herdr pane's shell are both in a job with limit 0x1800 (`job_check.py`), the same value as B1 (job): that job comes from herdr, and Claude Code added no job of its own around the helper. The Codex hook job (0x2800) and helper job (0x2000) differ from it and are created by Codex. In Windows Terminal, run by the user, the shell was also in a job with limit 0x1800 (`JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK`), so breakaway is allowed there as under herdr | job_check.py output |
| C7 | Codex rejected `http_headers_helper_env_vars` given through `-c` ("requires user or administrator config in session-flags"). From the test home's `config.toml` it ran the helper `.exe` directly (its parent process was `codex.exe`, not `cmd.exe`, and its command line was only the quoted exe path), for a plain path and for one with a space and Hangul, in the session folder. With the list of four proxy variables the helper got the fixed variables plus `HTTP_PROXY`, `HTTPS_PROXY` and `NO_PROXY`, the ones that were set (23 variables); with an empty list it got none of them (20). The tool call worked in all three runs, and MCP went directly because `NO_PROXY` listed 127.0.0.1. Source: the helper's 10-second limit and the job without breakaway are unchanged (`codex-rs/http-headers-helper/src/lib.rs`) | `codex-check.ps1 -Set c7` helper, request and proxy logs; source |
| C8 | The real debug build on Codex (`spikes/host-check/codex-check.ps1 -Set c8`): test `CODEX_HOME`, a `MEMBATON_TEST_HOME` in the result folder, the copy in its `bin` with `MEMBATON_TEST_HOME` added to `http_headers_helper_env_vars`, hooks given through `-c`. c8-write, the first session ever: the copy ran before the session-start hook created the token and logged a missing token (`Bearer invalid`), and Codex logged the server as still starting, yet `decision_upsert` succeeded later in the same turn and the row carries that session's id. c8-read: the decision title with a Hangul codeword reached the model through the session-start injection (one item, 391 characters). c8-proxy (`HTTP_PROXY` set, no `NO_PROXY`): the combined session-start JSON (`systemMessage` with `hookSpecificOutput.additionalContext`) still delivered the codeword to the model; the copy exited non-zero, the tool was unavailable, and the proxy saw no request for the MCP port (only Codex's own `CONNECT chatgpt.com:443`). `codex exec --json` showed no item for the `systemMessage`. claude-mem row counts did not change (2026-12-04) | `%LOCALAPPDATA%\membaton-test\codex-20261204-224321` |
| C8 (Claude) | The same set on Claude Code 2.1.337 (`spikes/host-check/claude-check.ps1 -Set c8`, run by the user in Windows Terminal; exec-form hooks, `headersHelper` with `--port`). c8-write, the first session: the session-start hook started the daemon and ended after 5.2 seconds; the helper, started with it, waited for the daemon and returned two headers after 2.3 seconds; the server connected and `decision_upsert` succeeded, and the session row carries the Claude process id and creation time. c8-read: the codeword reached the model through the session-start injection. Later hooks (debug build, daemon running): session-start 2.6 and 3.1 seconds, prompt 0.15-0.28 seconds, Stop 1.2-1.9 seconds. c8-proxy (`HTTP_PROXY` set, no `NO_PROXY`): Claude parsed and validated the combined JSON and the codeword reached the model; the helper returned only `Authorization: Bearer invalid`, the daemon answered 401 through the proxy, and Claude reported `HEADERS_HELPER_AUTH_REJECTED` after three retries (four helper runs, eight `POST 127.0.0.1:<port>/mcp` at the proxy); the tool was unavailable. The stream-json output has no separate item for the `systemMessage`. claude-mem row counts did not change (2026-12-05) | `%LOCALAPPDATA%\membaton-test\claude-20261205-065820` |
| C9 | Codex TUI (Codex CLI 0.174.0) with the real debug build and the C8 setup, driven in a herdr pane by a task-local script (`%LOCALAPPDATA%\membaton-test\codex-tui-20261205-071132\tui.ps1`); the pane's pwsh ran as administrator, so Codex disabled its shared background server. tui-a, daemon stopped: the copy ran before the token existed and returned `Bearer invalid`; Codex's first two `initialize` attempts found no listener and the third connected 6.6 seconds after the thread started; the first turn's tool catalog omitted the pending server, yet the model called `memory_recall` in that turn. tui-b (`HTTP_PROXY` set, no `NO_PROXY`): the transcript showed the session-start `systemMessage` as `↳ Hook · MemBaton tools are off for this session: …`, and the warnings panel (F2) listed the MemBaton MCP start failure (`MCP HTTP headers helper exited with status exit code: 1`, three attempts, in the Codex log). The proxy saw no request for MemBaton's port; it saw POST, GET and DELETE for another loopback port, Codex's own in-process MCP server (its log created a server session at the same moment). claude-mem row counts did not change (2026-12-05) | Pane screen; the test `CODEX_HOME` `logs_2.sqlite`; proxy and hook logs |
| C10 | Hook cost (2026-12-05, a test home, `GIT_TRACE2_PERF` in the daemon's environment, hooks timed from pwsh while other agents ran on this PC): a new session's session-start runs six git commands (scope lookup; HEAD, branch and status hash at registration; HEAD and branch again for the injection), Stop runs three (HEAD, branch, status) until the nudge has fired, prompt none (the scope lookup is cached). Each git ran 20-65 ms by its own trace, but 0.07-0.6 seconds passed between one git's exit and the next one's start in an optimized build (`--release` with debug assertions, so the test home works) and 0.3-1.6 seconds in the debug build. Hook times, optimized: session-start 0.3-2.1 s, Stop 0.45-1.06 s, prompt 23-124 ms; debug: session-start 4.2-5.3 s (two ended with the hook client's timeout, os error 10060), Stop 1.2-1.4 s. Starting `git rev-parse HEAD` from Python took a median of 84 ms through `cmd\git.exe` and 158 ms through `mingw64\bin\git.exe` (43-436 ms per run), so the launcher is not the cost; process creation on this PC is | `%LOCALAPPDATA%\membaton-test\prof-20261205-071132` (traces, `prof.ps1`, `spawn.py`) |
| C11 | After U25 (2026-12-05): `codex-check.ps1 -Set c8` again with the copy that waits for the token file. c8-write logged no missing token, `decision_upsert` succeeded in the first turn, c8-read stated the codeword, and c8-proxy logged only the uncovered proxy, had no tool, and the proxy saw no MCP request; claude-mem row counts did not change. The test `hooks_run_git_without_the_connection_and_no_more_than_needed` (a git that takes a second longer per call) found the connection free within 0.5 seconds throughout, four git commands for a new session-start and two for a Stop; it also found that Stop had repeated the scope lookup, because the scope cache was keyed only by the path string a host gave, so found scopes are now cached under their worktree path too | `%LOCALAPPDATA%\membaton-test\codex-20261205-073520`; `tests/m2b_lib.rs` |

Port facts (2026-12-04, this PC): the TCP dynamic port range is 1024-15000 (`netsh int ipv4 show dynamicport tcp`), not the Windows default 49152-65535, and the only excluded range is 50000-50059 (administered). The spec section 2 formula gives 48674 when the SID string is hashed as UTF-8 and 41012 as UTF-16LE; neither has a listener. claude-mem (installed bundle) chooses `37700 + uid % 100` on Unix and, on Windows, `37700 + (SHA-256 of the data folder path) % 100` or the legacy 37777; before starting its worker it test-binds the port and tells "occupied" from "unbindable" (EACCES or EADDRNOTAVAIL, the error for an excluded port) and then does not start and prints a fix. Its hosts reach the worker through a per-session stdio relay that reads the port at run time, so its port can change with only a worker restart.
