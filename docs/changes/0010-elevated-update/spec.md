# 0010 Elevated terminals and a question-free update: Spec

- Status: closed (2026-12-09); sections 1 to 9 audit PASS (U15) on 2026-12-09 after audits 1 and 2, released as 0.5.0; sections 10 to 12 (user decisions of 2026-12-09, after the real-PC checks) and their edits to sections 1, 3, 7, 8 and 9 audit PASS (U15) on 2026-12-09 after audit 3 and two pass audits ([status.md](status.md)). Section 9 lists the defaults taken without a user decision.
- Relies on: [distribution.md](../../specs/distribution.md), [summarizer-backends.md](../../specs/summarizer-backends.md), [hosts.md](../../specs/hosts.md), [cli.md](../../specs/cli.md), [network-auth.md](../../specs/network-auth.md), [settings.md](../../specs/settings.md) (`MEMBATON_TEST_HOME`), [decisions.md](../../specs/decisions.md) (U49, U51, U52, U55, U56).

## 1. What 0010 builds

Why and what is out of scope: [intent.md](intent.md); procedure: [plan.md](plan.md). No schema change, no new setting, no new crate; `api` stays. `windows-sys` gains the feature `Win32_System_RemoteDesktop` (for `WTSQuerySessionInformationW`). Version 0.5.0; sections 10 to 12 ship as 0.5.1.

## 2. The account check

Replaces every elevation refusal (section 3). One function in the exe, `other_account()`, compares security identifiers; names serve only the message.

- The process's SID: the process token's `TokenUser`.
- The desktop session's account: `WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, …)` for `WTSUserName` and `WTSDomainName`, resolved to a SID by `LookupAccountNameW` on `DOMAIN\user`.
- The check fails when both SIDs are known and `EqualSid` is false. It passes when a read fails, the session user name is empty, or the name does not resolve, since nothing then shows a different account (section 9) — with one exception: a process whose `TokenUser` is a service account (`S-1-5-18`, `S-1-5-19`, `S-1-5-20`) always fails, with "refused: this process runs as a service account; run it from your own terminal", because such a process would install into that account's profile and its daemon would hold the user's port.
- A failed check refuses with "refused: this terminal runs as <process account>, but <session account> is signed in; run it from <session account>'s own terminal" (exit 1), before any lock, host command, file or registry write. The two names are printed as the two APIs return them (`LookupAccountSidW` for the process).
- Under Admin Approval Mode the elevated token has the user's own SID, so the check passes; with another administrator's credentials (`runas`, over-the-shoulder elevation) or Windows Administrator Protection's system-managed account, the SID differs and it fails.
- Tests inject the result through the command context, as they inject elevation today.

## 3. Elevation is no longer refused

Each place below loses its elevation refusal; the CLI commands gain the account check of section 2.

| Place | Before | After |
| --- | --- | --- |
| `membaton setup` | refused elevated | account check |
| `membaton update` | refused elevated | account check |
| `membaton uninstall` | refused elevated | account check |
| `membaton autostart enable\|disable` | refused elevated or with a test home | account check; still refused with a test home |
| `membaton summarizer test` | elevated: only the codex link, no daemon call, the three elevated messages | account check; elevated runs exactly as unelevated (link, then the daemon call per backend); the three messages are deleted |
| `install.ps1` (release asset) | refuses elevated; test parameter `-Elevated`; header "normal (not elevated) console" | no elevation check, no `-Elevated`; the setup or `update` it runs applies the account check; header without "normal (not elevated)" |
| plugins' `scripts/install.ps1` (both hosts) | no setup window from an elevated host; `-Elevated`; "in a normal PowerShell" in the `systemMessage` and in the window's last line | the window opens as for any host, within the 3-window limit; no `-Elevated`; both texts say "in PowerShell"; the setup in the window applies the account check |

- `summarizer detect` keeps reading elevation, only to say whether this terminal can create symbolic links; an unreadable token now counts as not elevated there (it claimed link ability before).
- 0.5.0: a daemon started from an elevated host or terminal runs elevated until it restarts, for every session, and runs the summarizer unchanged. From 0.5.1 a daemon is started unelevated (section 10); only that section's fallback still runs one elevated, and it is warned. The summarizer's model has no shell or file tool (claude `--tools ""`; codex with `shell_tool` and `unified_exec` off, `sandbox: read-only`, every approval declined; in the fallback home these thread settings override the user's `sandbox_mode` and `approval_policy`, private evidence 2026-12-09).
- Accepted threat (user decision, 2026-12-09; from 0.5.1 only in the fallback of section 10): an elevated daemon runs the executables named in `~/.membaton/settings.json` (`summarizer.codex_path`, `summarizer.claude_path`), runs Codex in the home recorded in `meta`, and deletes and renames files in `~/.membaton` and the install folder. Unelevated processes of the same user can change all of these, so such a process can get code run elevated through the daemon without a UAC prompt. This is accepted because Admin Approval Mode is not a security boundary, and [network-auth.md](../../specs/network-auth.md) already does not separate processes of the same user. Lowered integrity stays out of scope ([intent.md](intent.md)).

## 4. `membaton update` asks no question

Replaces in distribution.md (Update) the question and its rules for `update` only; setup and uninstall keep theirs (U52, U55, U56), except section 12.

- After the account check, `upgrade.lock` and the read-only state checks, `update` prints its plan, headed "Plan:", one numbered line per step without "optional:", and runs it: no question, no `c` choice, no "not accepted" skip, with or without a console. Steps, order, summary, exit codes and `[skip]` causes are otherwise unchanged; section 11 decides which plugin steps run.
- Unasked, it therefore performs the `MEMBATON_PORT` deletion (U56), the exe swap with its daemon restart, and `codex plugin marketplace upgrade`, which deletes the old version folder and can make Codex ask for `/hooks` approval again (U43). The user accepted this (2026-12-09).
- `--yes` stays accepted with no effect; `update` does not read `MEMBATON_YES`; neither prints a line. The installer's handover is unchanged and so asks nothing either.

## 5. Files an elevated process creates

- `create_private` (token, `.env`) sets a protected DACL with one entry for the process's `TokenUser` SID, the user's own under Admin Approval Mode; doctor's `user_only` reads the DACL only, never the owner (an elevated process's files may be owned by Administrators). No change; the existing `user_only` assertions in `tests/ensure.rs` and `tests/setup.rs` pass in this PC's elevated shell (private evidence).

## 6. Intermittent test failures

Tests only; product code unchanged, so these need no load tests.

- `tests/summarizer.rs` `one_call_after_the_idle_time_written_with_the_stop_values` (CI: 0 inputs where 1 was expected): idleness reads the transcript's real modification time, which this test never set, so a runner slower than 1 s between the clock reading and the append saw no idle turn. Fix: set it to `t` after the append; with `t + 2 s` it fails as CI did.
- `tests/memcli.rs` `a_404_names_the_daemon_without_memory_commands`: likely a reset from unread request data when the fake server closes, reaching the client before the 404 (not reproduced). Fix: shut down the sending side after the answer and read to the end; recorded as preventive when not reproduced.

## 7. Release and real-PC checks

- 0.5.0, done (status.md): released as 0003 does; real PC checked: `update` from 0.4.0 without a question, doctor, a delta line in Claude, Codex resume and hook approval, `update` from an unelevated terminal beside an elevated daemon. Results in private evidence.
- 0.5.1 (sections 10 to 12) is released the same way; its notes say that on an elevated PC the first 0.5.1 daemon can still run elevated, because 0.5.0 code starts it, until `membaton daemon stop` (the next hook starts it unelevated). Real PC, through the 0.5.1 installer (0.5.1 code then runs the handoff and section 11's path): the restarted daemon is not elevated and has no window; both hosts' re-read lists are recorded; a second `update` prints the up-to-date line and runs no host command; doctor shows no elevated-daemon warning.
- An elevated host session under an unelevated daemon: settled by the section 10 spike; an unelevated process opened an elevated pid with `PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE` and waited on it, the access the daemon's session checks use (`src/proc.rs`).

## 8. Contract sentences to change at close

- distribution.md: Installer bullets ("(not elevated)"; "refuses elevated"; "`-Elevated yes|no` replacing the elevation check"); the window bullet ("or from an elevated host (the hook checks its own elevation; setup refuses elevated)" and "in a normal PowerShell"); Setup ("is refused elevated" becomes the account check; "`update` and uninstall show their plans with this question" becomes uninstall only); Autostart ("Refused with a test home or elevated."); Uninstall ("refused elevated"); Update (`membaton update`: "refused elevated", "prints its plan with setup's question", the `c` sentence, "without a console and without `--yes` nothing changes … (exit 1)").
- summarizer-backends.md: the codex Login bullet's last two sentences ("When the CLI runs elevated … no daemon or summarizer child runs elevated"); the elevated `summarizer test` bullet (deleted). Its "elevated or not" (Claude folder) and the detect line stay.
- hosts.md item 4: "the elevated or window-limit message" becomes "the window-limit message".
- cli.md: `--yes` and `MEMBATON_YES=1` consent except for `update`, which asks nothing and ignores them.
- network-auth.md: the accepted threat of section 3.
- settings.md: the test-home file `test-elevated` (section 10). daemon.md: Ensure and Version name the unelevated start, its job rule and `/health`'s `elevated` (section 10); distribution.md Update: the comparison (section 11); Setup and Uninstall: nothing to do (section 12); network-auth.md: the threat holds only for the fallback.
- decisions.md: a new row that amends U51 ("in a normal PowerShell", "none from an elevated host") and U55 (`update`'s question); a second row for the decisions after the real-PC checks (the unelevated start with its fallback; `update` compares; no question when nothing would change), which amends U52 ("asks once") and U55 (the plan screen); U56 unchanged. README's install line.

## 9. Defaults taken without a user decision

1. A failed or empty read, or an unresolvable session name, passes the account check (section 2): refusing then would block legitimate use, and nothing shows a different account. Service accounts are the exception.
2. Both `install.ps1` scripts drop their own check and rely on the exe's (section 3): a different account then gets at most the exe downloaded into its own profile before setup refuses.
3. `update --yes` stays a no-op rather than an error, so existing scripts and the installer keep working.
4. The unelevated start is tied to `breakaway` (section 10), so tests in Cargo's job keep today's start; the breakaway tests exercise it.
5. An unreadable catalog or installed version means "cannot compare", which updates as 0.5.0 did (section 11): a network failure must not stop an update the user asked for.
6. The catalog comes from `wotjr1649/marketplace` at `HEAD`, the file each host reads; no host command runs to learn it.

## 10. The daemon starts unelevated

User decision, 2026-12-09: MemBaton never needs administrator rights, so an elevated process that starts a MemBaton process detached starts it with the user's unelevated token; this removes section 3's threat on every PC, whatever its UAC prompt setting. Fallback when that fails: start it elevated, with a warning.

- Where: `ensure::spawn_child` when `breakaway` is true, which every production start passes: `ensure` (hooks, the Run value, the CLI), the upgrader's start, and the handoff of the upgrader, setup and `update`. Tests in Cargo's job pass false and keep the current start.
- When: the caller's `TokenElevationType` is `TokenElevationTypeFull` (an elevated split token, so an unelevated one exists). Otherwise (unelevated, or UAC off and `TokenElevationTypeDefault`) nothing changes.
- How: the desktop shell's token: `GetShellWindow`, `GetWindowThreadProcessId`, `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`, `OpenProcessToken(TOKEN_DUPLICATE | TOKEN_QUERY)`. It is used only when its `TokenUser` SID equals the caller's and it is not elevated. `DuplicateTokenEx` (`TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID`, `SecurityImpersonation`, primary), then `CreateProcessWithTokenW` (logon flags 0; `CREATE_UNICODE_ENVIRONMENT | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`; the same environment block and Windows-folder working directory). It inherits no handle, so it has no standard handles. The Secondary Logon service creates it, so it is in none of the caller's jobs and outlives the caller like a breakaway start; it is in a job of its own with no limits (spike: `LimitFlags` 0), which matters only for breakaway, and the daemon starts its children without it. The process handle is kept as today (the handoff reads its exit code).
- Jobs: in `spawn_child`'s ordinary path, when the caller is in a job whose extended limits neither allow breakaway (`JOB_OBJECT_LIMIT_BREAKAWAY_OK`, `JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK`) nor kill on close (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), `CREATE_BREAKAWAY_FROM_JOB` is left out: such a job cannot end the child, and the flag would be refused. This is the job of a process the unelevated start created, such as the upgrader starting its daemon (spike: with the flag error 5, without it ok). A job that kills on close keeps today's behavior. Only the immediate job is read (`QueryInformationJobObject` with no handle): nested in a job that kills on close, the child can end with that job, where the flag would have been refused at once.
- Fallback: any failed step (no shell window, as when Explorer is not running; a shell of another account or an elevated shell; a command line over the API's 1,024 characters; the Secondary Logon service disabled; any API error) logs "unelevated start failed: <step>: <error>; starting elevated" to `hook.log` and starts the process as today.
- Warning: the daemon reads its own token at start. `/health` gains `"elevated": true` only when its `TokenElevationType` is `TokenElevationTypeFull`; otherwise the field is absent. `api` stays: readers parse `version` and `api` by key and ignore the field. Session-start then adds "The MemBaton daemon runs as administrator. Run `membaton daemon stop`; the next hook starts it unelevated (hook.log names a cause if that fails)." to its `systemMessage`, and doctor shows `[warn] daemon: runs as administrator` with the same next step. It names no cause, since 0.5.0 code or `membaton daemon run` in an elevated terminal also leave one elevated, and it repeats at each session start while that lasts. With UAC off nothing is warned.
- Test seam: with a test home, the daemon does not read its token for this; it reports `"elevated": true` only while the home holds a file `test-elevated` (as the other test files of [settings.md](../../specs/settings.md)), so tests run the same from an elevated shell. The token mapping (Full: true; Limited, Default: absent) is a pure function with a unit test.
- Files an elevated caller created, such as the token by `create_private`, are read by the unelevated daemon: their DACL names the user's SID (section 5).
- Spike (private evidence, 2026-12-09, this PC's elevated shell): same user, not an administrator, no console window, alive after its parent ended, in a job with no limits; over 1,024 characters and `DETACHED_PROCESS` refused.
- A daemon already running elevated is not restarted for this; the next start applies it.

## 11. `update` compares first

User decision, 2026-12-09: `update` reads what is newest, compares it with what is installed, and changes only what differs; when everything is current it says so and changes nothing. Replaces section 4's "runs every step" for the plugin steps.

- Newest: per host, its catalog, fetched read-only after the state checks: `.claude-plugin/marketplace.json` for Claude Code and `.agents/plugins/marketplace.json` for Codex, from `https://raw.githubusercontent.com/wotjr1649/marketplace/HEAD/`, by System32 `curl.exe -fsSL --proto =https --proto-redir =https --max-filesize 1M --max-time 30` (proxies as for downloads). The version is the `membaton` entry's `source.ref` without its leading `v`.
- Installed: from the host's `plugin list --json`, already read: the entry (an object in the top-level array or in `installed[]`) whose `id`, `pluginId` or `name` is `membaton` or starts with `membaton@`, and its `version`. A missing entry or a `version` that does not parse as a version means "cannot compare".
- Plan line per host: installed at or above the newest: "up to date (<version>)", and no host command runs; older: "<installed> to <newest>: run ..." with today's commands; either unknown: today's line with "(cannot compare: <cause>)". After a host's commands, its `plugin list --json` is read again: "[ok] … plugin: updated <old> to <new>" when it lists the newest; otherwise "[ok] … plugin: ran the update; it lists <version>" (Claude Code may list the new version only after its next start). Success and failure stay those of the commands, as in 0.5.0.
- The exe step is unchanged; it already compares (`[skip]` when nothing is newer). Home files are written only when their content differs; the line then says "up to date".
- Nothing to do: each found host with the plugin is up to date (a host not found or without the plugin counts as nothing to do and is left out of the line; an unreadable list or a missing marketplace does not, and stays `[fail]` with exit 1), the exe step a skip, no `MEMBATON_PORT`, home files current. Then `update` prints "MemBaton is up to date: Claude Code plugin <v>, Codex plugin <v>, exe <v>." (absent parts left out), no plan or summary, exit 0. The guard reset and the sweep still run.
- The "Restart Claude Code" and "/hooks" next steps appear only for a host whose plugin changed.

## 12. Setup and uninstall with nothing to do

The same rule for the other two commands: a question only when something will change.

- Setup: nothing would change when the token exists, the port is not to be stored (`port.store` false) and `MEMBATON_PORT` is absent; the exe step is Runs or Keep; `Path` is done or `--no-path`; each found host has the plugin (a host not found counts as done; an unreadable host does not); autostart is on or `--no-autostart`. Then setup prints its plan and "MemBaton is already set up; nothing to change." instead of the question, the `--yes` line and the no-console line, and runs as if accepted: each step is then a no-op except the guard reset, the sweep, `.env` when absent, home files that differ (section 11) and the setup record, so a missing record is still written (the setup window's case). Exit as today.
- Uninstall: when its plan has no effect (no exe and no other file uninstall deletes in the install folder, no daemon holding `daemon.lock`, no Run value, `Path` entry, `MEMBATON_PORT`, record or markers, every found host's list read and without MemBaton's plugin, and no `--purge` home), it prints "MemBaton is not installed; nothing to remove." and asks nothing. Exit 0.
- Otherwise both keep their question (U52, U55).
