# 0001 MemBaton PoC: Plan

- Status: candidate, revision 8, matching [spec.md](spec.md) revision 8. Audit state: [review.md](review.md). M0-M6 are MemBaton build stages, unrelated to devflow's execution modes.
- Basis: [intent](intent.md), [spec](spec.md), [evidence](evidence.md)

## Order

| Stage | Content | Completion criterion |
| --- | --- | --- |
| M0 | Host contract spike | Codex side done. The Claude side, Q8 and Q9, is finished with the result of the user running `spikes/m0/claude-check.ps1` |
| M0b | Remaining host contracts | Evidence-backed answers to B1-B6 in the table below. If they differ from the assumptions, fix spec sections 2, 3 and 4, then start M2 |
| M1 | Core library: schema, scope identification, lifetime rules, settings, sanitization and redaction, bigram search, injection assembly | All of "M1 tests" below pass |
| M2 | Daemon: rmcp stateless HTTP MCP, authentication, Origin and Host checks, `SO_EXCLUSIVEADDRUSE`, single instance, `/health` HMAC proof, `/hook/*`, session binding | HTTP JSON-RPC integration tests. Contract tests for two protocol eras (`server/discover` 2026-07-28; `initialize` 2025-11-25 and 2025-06-18). rmcp settings (`with_legacy_session_mode(false)`, `with_json_response(true)`, `stateless_protocol_metadata_required=false`) confirmed. Wrong token, Origin and Host rejected. A second daemon rejected. Unregistered Codex `_meta.sessionId`, Claude request without the header, and another project's id or `source_ids` rejected. No scope argument in the tool schemas. The session scope stays the same even when the hook `cwd` moves to another repository. Hooks, helpers and the CLI send no token to a fake listener that does not know the token. `/mcp` accepts only derived credentials; `/hook` and `/admin` accept only the master token. An expired derived credential gets 401. Rejected when the Claude process key does not match or that process has ended; nearest ancestor wins, and the session with the highest `hook_seq` is selected. Claude derived credential lifetime 1 hour; an `exp_ms` beyond the maximum lifetime is rejected. When `MEMBATON_TEST_HOME` is set, `ensure` passes `--home`, and start is rejected if the test settings have no `daemon.port`. While the daemon is running, `ensure` does not create a new token. A call on the same connection succeeds after a daemon restart. Hook process latency p50 and p95 recorded |
| M3 | Concurrency and failures | In a `MEMBATON_TEST_HOME` test folder and on a free port, after raising the limits (`limits.*`) in the test settings: 20 concurrent clients each writing 200 times, `event_id` retransmission, same-topic contention; row counts, revisions and conflicts are exact. After `taskkill /F` during writes, `integrity_check` passes |
| M4 | Host integration: Claude local plugin (`setup claude`), Codex hooks and MCP (`setup codex --print`), `mcp-headers`, `ensure` (breakaway), `autostart`, start-failure notice, `uninstall --print`, `doctor`. When the install path contains a space, `$`, `'`, any of U+2018 to U+201B, or any character on the spec section 3 cmd refusal list, a per-shell format or a rejection message | A recorded two-way handoff on the two real hosts. An open Codex session receives Claude's changes on its next prompt. A daemon started by a Codex hook stays alive after that Codex exits. Gate: a person does 3 manual handoffs and decides whether to continue |
| M5 | Lifetime, forget, purge, redaction, Korean evaluation | All of "M5 tests" below pass |
| M6 | Real-use measurement | 3-7 days of use on a validation project. Record the "M6 metrics" below |

## M0 host contract spike

Status: Codex side done, Claude side waiting for the user's run. Results are in [evidence.md](evidence.md).

Purpose: confirm the host behavior the design relies on, on the installed Claude Code and Codex on Windows 11 (observed versions are recorded in evidence.md). No product code is written.

| ID | Question | Method | Pass condition |
| --- | --- | --- | --- |
| Q1 | Does Codex connect to an HTTP MCP server, and what happens when the server starts late or goes down? | Start the server late or cut it midway, and run `codex exec` | Connection and retry behavior recorded |
| Q2 | Does the result of a Codex `mcp_tool` hook enter the context at UserPromptSubmit and SessionStart? | A tool that returns a marker string | The model answers with the marker |
| Q3 | Which shell runs Codex `commandWindows`? Do paths with spaces and Korean characters work? | Put a shell-detection script in a path with spaces and Korean characters | Shell type and success recorded |
| Q4 | Is Korean text in hook output left intact? | command and `mcp_tool` hooks return a Korean marker | The model answers with the Korean marker unchanged |
| Q5 | Does Codex send `_meta` (threadId, sessionId) with `tools/call`? What are the headers? | Server request log | Presence of the fields recorded |
| Q6 | Can an `mcp_tool` hook call a tool hidden with `disabled_tools`? | Hide a hook-only tool | Call success recorded |
| Q7 | Does a `decision: block` returned by `mcp_tool` in a Codex Stop hook make it go one more round? | Stop hook | Whether an extra turn occurs |
| Q8 | The behavior in Claude Code that corresponds to Q1, Q2, Q4 and Q7 (including the http hook) | The user runs a script in a separate terminal | Same criteria |
| Q9 | Does a process started by a Claude SessionStart hook survive after the session ends? | A heartbeat process run detached | Still updating after the end |
| Q10 | Does port 47821 overlap a reserved range or a port in use? (An earlier fixed-port check; the design now uses a per-user port, spec section 2) | `netsh int ipv4 show excludedportrange`, `netstat` | No overlap |

- Spike files go in `spikes/m0/`. They are written in Python using only the standard library and look at host behavior only. The Windows builds of rmcp and axum are checked in M1 and M2.
- Claude Code is not authenticated in this environment's Bash (user's global instructions), so the user runs Q8 and Q9 in a regular terminal.
- Results are recorded in [evidence.md](evidence.md).

## M0b remaining host contracts

| ID | Question | Pass condition |
| --- | --- | --- |
| B1 | Claude: (1) In which shell does `headersHelper` run, and do the per-shell exe invocation formats (spec section 3) work as written? (2) Does the helper's ancestor process list contain the parent process (pid, creation time) of an exec-form hook of the same session? (3) Is `CLAUDE_PROJECT_DIR` in the exec-form hook environment, and does it still point to the session start root after the model runs `cd` and after `/clear`? Does the model's `cd` remain in the hook `cwd` after `/clear`? (4) When is the helper run again (connect, reconnect, 401)? (5) Is `~/.membaton/claude-plugin` installed from a local marketplace, and do plugin hooks accept the exec form? (6) Is the SessionStart `systemMessage` visible to the user? | The argv, parent and ancestor processes, environment variables and run times recorded by the helper and hooks, the headers the server received, and a screen check |
| B2 | The working directory, shell, environment and timeout of Codex `http_headers_helper` (existence confirmed by documentation), and when it is run again (per connection, after a 401) | The values and run times recorded by the helper. The result decides the Codex derived credential expiry |
| B3 | Is Codex `_meta.sessionId` the same value as the hook input `session_id`? Is the hook `cwd` the session folder even after the model runs `cd` in a shell command? | Values compared within the same run |
| B4 | Does a command hook's Stop `{"decision":"block"}` output make both hosts go one more round? Does Codex have a SessionStart right after compaction? | Extra turn occurrence, compaction event recorded |
| B5 | When proxy environment variables are set, do the 127.0.0.1 MCP requests of both hosts go through the proxy? | Logging proxy record |
| B6 | The credentials sent by hooks, the header helper, the CLI and host MCP requests when another process has taken the port first (including a listener that imitates the daemon's `/health` response) | Zero master tokens, derived credentials only (host MCP path), in the Authorization received by the fake listener. A different-account test only when an account can be created |

- B1 and B4 on the Claude side need a user run (Claude is not authenticated in this environment's Bash). Build the run scripts the same way as for M0.
- Codex test runs that need no hooks pass `-c features.hooks=false`; `--ignore-user-config` alone still ran the claude-mem hooks (M0). The flag also turns off test hooks, so runs that need hooks (such as B3, B4 and the M4 host tests) go into user-run scripts under `spikes/`. How those runs keep the user's own hooks out is decided by the user before M0b (intent.md, Open judgments).

- After M0b, merge the probes that check host contracts the design relies on into one re-runnable host check under `spikes/` with English messages, and delete one-off probes once their results are in evidence.md. Rerun the host check after Claude Code or Codex updates.

## M1 tests

| Area | Tests |
| --- | --- |
| Scope | Scope identification table (case, drive letter, Korean and space paths, worktree, non-Git folder, home and root rejected). The session `project_id` does not change from the value first registered, and only a worktree move within the same project is reflected. Claude does not register without `CLAUDE_PROJECT_DIR`. A Claude MCP request is bound to the exact session by the process key, and writes from two Claude sessions of the same project do not mix. git 2-second limit; `(unknown)` on failure |
| Lifetime | Supersede gives revision +1 and a new seq. A rewrite without reverification leaves expiry unchanged. 365-day absolute limit. Checkpoint expiry is independent of its sources. A source that is not live, or is from another project, is rejected. Forget cascade and restore recovery. Supersede does not cascade. A tombstone blocks `event_id` retransmission and agent topic writes. No id or seq reuse after deletion. An agent cannot supersede or forget a user decision |
| Lifetime 2 | The transitive closure of a checkpoint's sources is stored in `memory_source`, so the forget and purge cascade goes all the way even after an intermediate checkpoint is physically deleted. Overlapping sources (`[D, C1]` where C1 is sourced from D) are accepted. A write after an expired head starts a new chain (no unique index violation). The first write of a chain has `verified_ms = occurred_ms`, a rewrite at the same HEAD leaves expiry unchanged, and `branch` and `head_sha` are the git values at write time (a `git switch -c` and commit within the turn are reflected). The `memory_source` copied title remains even if the source row is pruned. restore reverts according to `forgotten_from` and is rejected if a new active exists during the grace period. A tombstone blocks a rewrite even after purge. purge also removes dependent checkpoints that are already forgotten or evicted, together with their copied titles. The forget cascade also passes through evicted intermediate rows to the end. A second forget finishes without a tombstone conflict. The `event_id` retransmission check comes before `expected_revision`, and retransmission of a forgotten `event_id` returns `forgotten`. The same id with different content is a conflict |
| Clock | Every write is stamped with `:now`. After being left off for 35 days: items that actually expired in the meantime are hidden at once, and a checkpoint written right after turning on has a 30-day lifetime. A 10-minute +30-day glitch: when it returns, the jump is cleared; rows written in between have future timestamps, so their lifetimes only get longer and they are not deleted. A second jump while one is pending (more than 1 day ahead of, or more than 1 hour behind, the last reading) restarts the accept window; continuous use with irregular call intervals accepts after 1 hour. While a forward jump is pending, an agent write to a topic whose `trust='user'` head only looks expired because of the jump is rejected. Eviction at the limit is in `seq` order. After being left off for 5 days: accepted after 1 hour of use; if turned off again after 45 minutes and left off for 2 days, the window restarts and acceptance comes after 1 hour of the next use (only physical deletion waits meanwhile). A -2-day jump: accepted after 1 hour, and the wrong expiry is lifted (items that actually expired in that interval become visible again; documented). A wrong clock lasting 90 minutes: after it is accepted, physical deletion is held for 24 hours, so loss is 0. Repeated small backward steps: 0 resurrections. "Latest" is in `seq` order |
| Sanitization | A title cannot create a fake line with a line break (LF, U+2028, U+2029). Cf, bidi, Tag, Co, variation selectors and control characters removed; multi-line fields keep only LF. Limits: 80 characters, 2,000 characters, evidence 1,000 characters, branch 100 characters, checkpoint fields. nonce delimiter |
| Redaction | A sample per pattern, including `evidence`. Random base64 tokens of 40 and 44 characters and random base64url and base62 tokens of 43 characters are redacted in at least 99% of a fixed random sample; the miss rates for shorter random tokens are measured and recorded. UUIDs (including prefixed UUIDs), paths, URLs, branch names and kebab keys are not redacted (0 false positives of such strings across this repository's document set; remaining false positives are recorded as a list and reviewed). A `head_sha` that is NULL on one side only does not count as reverification. A plain note containing a full-width colon (`토큰：24시간 만료`) is stored. A secret using a full-width bypass is redacted by the NFKC copy and stored |
| Injection | Truncation order (block 4 → agent decisions → CLI decisions → why, verified, changed; the last step with a lowered budget), host limits (Claude 9,000 characters, Codex estimated 2,200 tokens), median and maximum checkpoint arithmetic, the full text of the worktree's latest checkpoint right after `git switch -c`, the notice line for a newer checkpoint on another branch is not truncated, detached HEAD |
| Cursor | Advances only on `/hook/ack`; ack cannot exceed the maximum seq served, and the cursor does not decrease; on a hook timeout the items appear again at the next prompt; "N more at the next prompt" appears at the next prompt |
| Search | `인증을` finds `인증에서`; `인증서버` does not falsely match `서버 인증서`; `결과`, `경로`, `추가`, `속도`, `회의` and `평가` each find their own document; `Redis를 캐시` finds `Redis 캐시 설정`; `인증에서는` finds `인증`; `Redis에서는 캐시` finds `Redis 캐시 설정`; `가나다` does not match `가나 나다`; a single-syllable query uses instr; if AND gives 0 results, use OR |
| Settings | Sparse storage, BOM, atomic writes, duration syntax, prune stops on a corrupt file, the environment variable name rule, and ignoring environment variables for keys marked "No" |

## M5 tests

- Lifetime: recheck prune, forget cascade, tombstone and restore on a real daemon.
- Start the test daemon directly with `membaton daemon run` from a debug build, with `MEMBATON_TEST_HOME` and the test variables set (the minimal environment of `ensure` does not pass the test variables).
- Expiry canary: shift the clock with `MEMBATON_TEST_CLOCK_OFFSET_MS`, accept the jump with `membaton prune`, then advance the offset in steps of at most 12 hours (restarting the test daemon each time, so every step stays within the normal 1-day band) until the 24-hour deletion hold has passed, and confirm the 30-day and 90-day expiry and the physical deletion after the grace period. This is because no expiry arrives within the 3-7 days of M6.
- purge: in a debug build, turn off redaction with `MEMBATON_TEST_NO_REDACT=1` and store 20 different random fake secrets. Before the purge, first confirm that each secret's unique 8-byte fragment is found in the `.db` and `-wal` (positive control). After `forget --purge` the same fragments must have 0 hits. Because FTS5 prefix-compresses terms, do not judge by a search for the whole original text alone. Separately check that purge reports a failure when a program outside the daemon has the DB open. Tests with redaction on are done separately.
- Korean evaluation
  - Evaluation set: a record set made from the M4 real-use checkpoints and decisions and from this repository's documents (fixed before measurement; M6 records are not used because they come after M5), and at least 60 queries written by looking only at the work topic without seeing the body text, with the correct ids (`eval/korean-queries.json`). The queries are written by a person or by an agent that did not receive the body text. They are fixed before measurement.
  - Comparison targets: bigram and the `instr` baseline. Metrics are recall@5, false-match rate and p95 latency. The verdict is by recall@5 only; the false-match rate and p95 (with the evaluation set synthetically grown to 10,000 records, target 50 ms or less) are recorded.
  - Criterion (declared before measurement): if bigram recall@5 is 0.85 or higher, Lindera is not built.
  - If it falls short, build Lindera (cargo feature `lindera`) and measure on the same set. Adopt it only if recall@5 is at least 10 points higher than bigram, and record the binary size and start time together.

## M6 metrics

| Metric | Measurement |
| --- | --- |
| Handoff accuracy | 10 handoff scenarios going back and forth between the two hosts. A person grades the 3 items goal, remaining work and next action as right or wrong. 8/10 or more |
| Stale memory reappearance | Plant supersede and forget canaries; the number of times they appear in injection or recall is 0 (expiry canaries are in M5) |
| Cross-project leakage | Plant a canary in another project; the number of times it appears is 0 |
| Injection tokens | The metrics estimate, and the difference in actual `input_tokens` with and without injection for the same prompt |
| Sessions without handoff | Share of sessions that ended without a checkpoint, and the checkpoint limit rejection rate |
| Resident cost | Daemon memory, growth of DB and WAL size |
| claude-mem comparison | A narrative comparison of claude-mem observation and summary counts and cost over the same period. The populations differ, so no numeric comparison is made |

## Files (planned for M1-M5)

`Cargo.toml`, `src/main.rs`, `src/lib.rs`, `src/{db,scope,policy,settings,inject,sanitize,redact,daemon,mcp,hooks,cli}.rs`, `src/search/{mod,bigram}.rs`, `tests/`, `eval/korean-queries.json`. If Lindera is built, add `src/search/lindera.rs`.

## Dependencies (exact versions pinned in Cargo.toml and Cargo.lock when added)

rusqlite (`bundled`; the bundled SQLite must include the WAL fix noted in evidence.md), rmcp (server, transport-streamable-http-server, macros), axum, tokio, serde, serde_json, schemars, clap, unicode-normalization, dunce, sha2, hmac, windows-sys (Known Folder, `setsockopt`, job objects and process creation, registry). Hook HTTP requests are sent over standard library TCP, so no HTTP client crate is added. lindera (`embed-ko-dic`) only if M5's criterion is missed.

## Risks

| Risk | Response |
| --- | --- |
| The Claude helper's ancestor processes do not contain the hook's parent process (B1), or `CLAUDE_PROJECT_DIR` is not in the hook | If Claude MCP binding fails, MCP fails with `session_not_registered` and only hook injection works (fail closed). Fix spec sections 3 and 4 and audit again. Do not return to deciding scope by a model argument or a substituted path |
| Rapid changes in rmcp, and the stateless settings API not confirmed by compiling | Pin the exact version. As the first M2 task, compile and test the stateless and JSON-response settings |
| Another account taking the port first | Per-user port, token sent only after the `/health` HMAC proof, doctor detection (M0b B6). While the port is taken, MemBaton does not work |
| Proxy environment | Hooks ignore the proxy. On the host side, M0b B5 and a doctor warning |
| Cross-agent contamination through stored memory | Data blocks and nonce, sanitization, limits, blocking expiry extension, user decision protection |
| Missed secret redaction | Document that it is best effort, reject NFKC bypass, `forget --purge` |
| An unsigned exe, HKCU Run and detached launch are caught by EDR or Smart App Control | doctor checks the HKCU Run registration and the daemon run. SAC is off on this PC. Signing for distribution is out of scope |
| Reserved port change (Hyper-V and others) | setup and doctor check the reserved ranges, and change it with `daemon.port` |
| Hook process cost on every prompt | Measure p95 in M2; if it is large, decide an alternative then |

## Commands

- M0 and M0b: `python -I spikes/m0/server.py`, `codex exec ... -c features.hooks=false ...` for runs without hooks (the commands are recorded in evidence.md)
- M1 onward: `cargo build`, `cargo test`
