# Host integration

The contract for how Claude Code and Codex call MemBaton: the hook process, the plugin's MCP relay, and what MemBaton leaves alone.

Both hosts run MemBaton's plugin hooks, a fixed line in the host's hook shell that runs `%LOCALAPPDATA%\membaton\bin\membaton.exe hook <host> <event>` when the exe exists ([distribution.md](distribution.md), Hook launch and bootstrap). MCP goes through the plugin's stdio relay ([network-auth.md](network-auth.md), MCP relay). There is no hook-only MCP tool.

## Common to hook processes

1. Read `session_id`, `cwd`, `source` and `transcript_path` from the standard input JSON (at most 1 MB). The host fills these in, but Claude's `cwd` follows the model if it runs `cd` in Bash (docs). So scope is fixed at session registration, as in [scope-session.md](scope-session.md).
2. `ensure` ([daemon.md](daemon.md)).
3. POST to the daemon's `/hook/<event>` and write the result to standard output. If prompt or stop does not finish within 1.5 seconds in total, it ends with no output. After it finishes writing standard output, the hook reports through `/hook/ack` what the output showed: for prompt the last `seq` shown (cursor, [injection.md](injection.md)); for prompt and session-start the `lost` rows whose notice it wrote (`shown`, [delivery.md](delivery.md)). An ack carries `seq`, `shown` or both, and none is sent when there is nothing to report. A hook whose output was not written reports no `shown`, so the notice is shown again.
4. A failure does not block the host. It ends with exit code 0 and logs to `~/.membaton/logs/hook.log`. The only output exceptions are the start-failure notice (item 5), the install and setup notices ("MemBaton … was installed …", "could not be installed", "setup opened…", "setup is not finished…", the window-limit message and the elevated-daemon warning of [daemon.md](daemon.md)) and the update and old-plugin notices of [distribution.md](distribution.md), and the summarizer notices of [summarizer-runs.md](summarizer-runs.md).
5. Start-failure notice: if session-start cannot confirm the daemon within 3 seconds, it shows "MemBaton could not start its daemon. Run `membaton doctor`." as a JSON `systemMessage` (Codex shows a SessionStart `systemMessage` as a UI warning; Claude as `SessionStart:<source> says: …`). Before that, it names the cause when it can. Only while the `daemon.lock` test shows no daemon and nothing answers HTTP on the port, it test-binds `127.0.0.1:<port>` with `SO_EXCLUSIVEADDRUSE` (never `SO_REUSEADDR`) and closes it at once; the daemon retries a failed bind for up to 1 second, so a daemon starting at that moment does not lose its port to the test. If the port lies in an excluded range ([network-auth.md](network-auth.md)), the text is "MemBaton could not start its daemon: port <port> is reserved by Windows."; on WSAEADDRINUSE (10048), after one retry 200 milliseconds later (two session-starts may test at once), "… port <port> is in use by another program."; on WSAEACCES (10013) "… port <port> is held or denied by another program (error 10013)."; on any other bind error "… port <port> cannot be used (error <code>).". Each adds "Run `membaton setup` to choose another port." A successful test bind keeps the general text. A start storm ([daemon.md](daemon.md), Ensure) gives "MemBaton could not start its daemon: it was started 5 times in 10 minutes. Run `membaton doctor`." It is shown once per session, remembered by its marker ([daemon.md](daemon.md), Notice markers); when another notice applies too, the texts go in one `systemMessage`, separated by a space.

## Claude Code

- Claude starts the plugin's MCP relay for each session; the relay sends the (pid, creation time) pairs of its ancestors as `X-MemBaton-Host-Process` ([network-auth.md](network-auth.md)), and the daemon binds the call to the session whose Claude process is among them ([scope-session.md](scope-session.md)). The model cannot change the relay's process tree.
- Claude's string hooks run in Git Bash, so a hook's parent is a shell. The hook's host process is its nearest ancestor whose image name is none of `bash.exe`, `sh.exe`, `cmd.exe`, `powershell.exe`, `pwsh.exe`, within 8 ancestors; with none, it is logged and not recorded. The hook records that process's (pid, creation time) in the session.
- Injection is plain text on standard output, and the model sees it. MemBaton's Stop hook prints nothing ([summarizer-runs.md](summarizer-runs.md)).

## Codex

- Injection is plain text on standard output.
- Codex runs SessionStart at a session's first prompt, not when the session opens (reading, from the delivery gate's runs; private evidence). A start injection is therefore served, and can be delivered, only once the session has had a prompt.
- Codex's TUI runs every session's hooks in one shared app-server daemon process (its image lies under `\packages\app-server-daemon\`), so the hook's nearest `codex` ancestor is that daemon and not the session's own process ([scope-session.md](scope-session.md)). Reading, not checked by the delivery gate: those hooks run with the daemon's start-time environment, so an upgrader a hook starts gets the proxy variables that daemon started with ([distribution.md](distribution.md), Update).
- If the Codex hooks are not approved in `/hooks`, the session is not registered and every MCP call fails with `session_not_registered`; the error message points to hook approval.

## What each host records of hook output

The delivery check of [delivery.md](delivery.md) finds an injection in the session's transcript file, read as JSON lines. Only these records count, and the string searched is the one named:

- Claude: `type` `attachment`, `attachment.type` `hook_additional_context` (a hook's JSON `additionalContext`, as plugin hooks were seen recording it) or `hook_success` (a hook's plain-text output, the same text also seen in the request to the model; only when its `content` does not parse as a JSON object, so a JSON answer counts only through `hook_additional_context`), and `attachment.hookEvent` `SessionStart` or `UserPromptSubmit`. The string is `attachment.content`, or one of its strings when it is a list. A shown notice is an `attachment` of type `hook_system_message`.
- Codex: `type` `response_item`, `payload.type` `message`, `payload.role` `developer`. The string is the `text` of a `payload.content` item whose entry at the same index of `payload.internal_chat_message_metadata_passthrough.content_item_metadata` has `provenance.hook` true.
- These shapes are readings of records seen on this PC (private evidence); neither host calls them a stable interface. `spikes/host-check/delivery-gate.py` checks them against real sessions, judging only by the host's record and never by the model's answer, and is rerun after host updates; a changed shape shows as lost deliveries and their notice, never as silent success.

## Resume

- A resumed session sends session-start with `source = resume`. Both hosts restore the earlier start block into the resumed conversation, so a new block is a second copy: the daemon sends none when the earlier one was delivered for the same transcript ([injection.md](injection.md), A resumed session). Confirmed for both hosts by comparing the input tokens of the first request after a resume with the skip off (the old block restored and a new one added), with it on (the old block restored, none added) and with the start lost (a new block sent); the host's own records were read and nothing was intercepted (private evidence).
- Codex names the resumed session's rollout with a Windows verbatim prefix (`\\?\C:\...`) where its first start named it `C:\...`, so the paths are compared without that prefix ([delivery.md](delivery.md)).
- `compact` and `clear` starts are never skipped. A host that gives a resumed conversation a new session id is not affected: it is a new session to MemBaton and gets a block.

## After compaction

- After compaction Codex runs SessionStart with `source = compact` and the same `session_id`, so Codex is re-injected after compaction. Claude runs SessionStart with `source = compact`, the same `session_id` and the same `CLAUDE_PROJECT_DIR` after a manual `/compact` (automatic compaction was not run).

## What must be preserved

- MemBaton never writes Claude Code or Codex configuration files or the claude-mem data; it runs the hosts' official plugin commands (setup, `update`, uninstall) only after the user's consent ([U42](decisions.md)).
- Turning off claude-mem in the verification project is done by the user directly with `CLAUDE_MEM_EXCLUDED_PROJECTS`. In Codex tests, `--ignore-user-config` alone did not turn off the claude-mem hooks. Codex test runs that need no hooks use `-c features.hooks=false`; runs that need hooks use a separate test-only `CODEX_HOME`.
- Summarizer runs leave the user's host data as it was: Codex runs with hooks off and an ephemeral thread (no rollout file), Claude with no setting sources and no session persistence, and neither may make claude-mem record the run (confirmed by real runs of both backends).
