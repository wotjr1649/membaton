# Host integration

The contract for how Claude Code and Codex call MemBaton: the hook process, the Claude header helper, and what MemBaton leaves alone.

Both hosts use a command hook (`membaton.exe hook <host> <event>`). There is no hook-only MCP tool.

## Common to hook processes

1. Read `session_id`, `cwd`, `source` and `transcript_path` from the standard input JSON (at most 1 MB). The host fills these in, but Claude's `cwd` follows the model if it runs `cd` in Bash (docs). So scope is fixed at session registration, as in [scope-session.md](scope-session.md).
2. `ensure` ([daemon.md](daemon.md)).
3. POST to the daemon's `/hook/<event>` and write the result to standard output. If prompt or stop does not finish within 1.5 seconds in total, it ends with no output. After it finishes writing standard output, prompt reports the last `seq` shown through `/hook/ack` (cursor, [injection.md](injection.md)).
4. A failure does not block the host. It ends with exit code 0 and logs to `~/.membaton/logs/hook.log`. The only output exceptions are the proxy notice of [network-auth.md](network-auth.md) and the summarizer notices of [summarizer-runs.md](summarizer-runs.md).

## Claude Code

- The header helper `mcp-headers --host claude --port <port>` is run by Claude for the MCP connection.
  - Claude runs the header helper through `cmd.exe` (with default host settings; as `cmd.exe /d /s /c "<command>"`, which strips the outer quote pair; Claude string command hooks use Git Bash, but the helper does not). Codex runs its helper copy directly ([network-auth.md](network-auth.md)), so the cmd form applies to Claude's helper only. The host check is rerun after host updates.
  - Helper output: `{"Authorization": "Bearer mcp1…", "X-MemBaton-Host-Process": "<pid>.<creation time>;…"}`. The second value is a list of (pid, creation time) pairs of up to 8 of the helper's ancestor processes. The daemon looks, starting from the nearest ancestor, for the one that matches the Claude process the hook registered, and binds to that session ([scope-session.md](scope-session.md)). The list continues only while a child's creation time is later than its parent's, and stops at a process that cannot be opened (access denied). The model cannot change the helper's process tree.
  - Claude runs the helper again at every connection (session start, reconnect, retry after 401) (docs).
- The parent of the hook process is the Claude process (Claude runs the exec form directly). The hook records the parent's (pid, creation time) in the session.
- Injection is plain text on standard output, and the model sees it. MemBaton's Stop hook prints nothing ([summarizer-runs.md](summarizer-runs.md)).

## Codex

- Injection is plain text on standard output.
- If the Codex hooks are not approved in `/hooks`, the session is not registered and every MCP call fails with `session_not_registered`; the error message points to hook approval.

## After compaction

- After compaction Codex runs SessionStart with `source = compact` and the same `session_id`, so Codex is re-injected after compaction. Claude runs SessionStart with `source = compact`, the same `session_id` and the same `CLAUDE_PROJECT_DIR` after a manual `/compact` (automatic compaction was not run).

## What must be preserved

- MemBaton does not modify the user's global Claude Code and Codex settings or the claude-mem data.
- Turning off claude-mem in the verification project is done by the user directly with `CLAUDE_MEM_EXCLUDED_PROJECTS`. In Codex tests, `--ignore-user-config` alone did not turn off the claude-mem hooks. Codex test runs that need no hooks use `-c features.hooks=false`; runs that need hooks use a separate test-only `CODEX_HOME`.
- Summarizer runs leave the user's host data as it was: Codex runs with hooks off and an ephemeral thread (no rollout file), Claude with no setting sources and no session persistence, and neither may make claude-mem record the run (confirmed by real runs of both backends).
