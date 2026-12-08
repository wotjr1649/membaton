# 0010 Elevated terminals and a question-free update: Spec

- Status: audit PASS (U15) on 2026-12-09 after audits 1 and 2 ([status.md](status.md)). Section 9 lists the defaults taken without a user decision.
- Relies on: [distribution.md](../../specs/distribution.md), [summarizer-backends.md](../../specs/summarizer-backends.md), [hosts.md](../../specs/hosts.md), [cli.md](../../specs/cli.md), [network-auth.md](../../specs/network-auth.md), [settings.md](../../specs/settings.md) (`MEMBATON_TEST_HOME`), [decisions.md](../../specs/decisions.md) (U49, U51, U52, U55, U56).

## 1. What 0010 builds

Why and what is out of scope: [intent.md](intent.md); procedure: [plan.md](plan.md). No schema change, no new setting, no new crate; `api` stays. `windows-sys` gains the feature `Win32_System_RemoteDesktop` (for `WTSQuerySessionInformationW`). Version 0.5.0.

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
- A daemon started from an elevated host or terminal runs elevated until it restarts, for every session, and runs the summarizer unchanged. The summarizer's model has no shell or file tool (claude `--tools ""`; codex with `shell_tool` and `unified_exec` off, `sandbox: read-only`, every approval declined; in the fallback home these thread settings override the user's `sandbox_mode` and `approval_policy`, private evidence 2026-12-09).
- Accepted threat (user decision, 2026-12-09): an elevated daemon runs the executables named in `~/.membaton/settings.json` (`summarizer.codex_path`, `summarizer.claude_path`), runs Codex in the home recorded in `meta`, and deletes and renames files in `~/.membaton` and the install folder. Unelevated processes of the same user can change all of these, so such a process can get code run elevated through the daemon without a UAC prompt. This is accepted because Admin Approval Mode is not a security boundary, and [network-auth.md](../../specs/network-auth.md) already does not separate processes of the same user. Lowered integrity stays out of scope ([intent.md](intent.md)).

## 4. `membaton update` asks no question

Replaces in distribution.md (Update) the question and its rules for `update` only; setup and uninstall keep theirs (U52, U55, U56).

- After the account check, `upgrade.lock` and the read-only state checks, `update` prints its plan, headed "Plan:", one numbered line per step without the "optional:" prefix, and then runs every step; there is no question, no `c` choice and no "not accepted" skip. A console is not needed: without one it runs the same way.
- Run without a console (an agent's shell, the installer), it therefore performs every step unasked, including the `MEMBATON_PORT` deletion (retired by U56, owned by MemBaton), the exe swap with its daemon restart, and `codex plugin marketplace upgrade`, which deletes the old version folder and can make Codex ask for `/hooks` approval again (U43). The user accepted this (decision of 2026-12-09).
- `--yes` stays accepted and has no effect; `MEMBATON_YES` is not read by `update`. Neither prints a line.
- The installer's handover to `update` is unchanged and therefore no longer asks either.
- Steps, order, summary and exit codes are otherwise unchanged; a step that cannot run (a host not found, a plugin not installed, no marketplace) is `[skip]` with its cause, as today.

## 5. Files an elevated process creates

- `create_private` (token, `.env`) sets a protected DACL with one entry for the process's `TokenUser` SID, which is the user's own under Admin Approval Mode; doctor's `user_only` reads the DACL only, never the owner (an elevated process's files may be owned by Administrators). No change.
- Evidence, not a new test: the existing assertions in `tests/ensure.rs` and `tests/setup.rs` that `user_only` holds for a `create_private` file pass in this PC's elevated shell; the run is cited in private evidence.

## 6. Intermittent test failures

- `tests/summarizer.rs` `one_call_after_the_idle_time_written_with_the_stop_values` (CI: 0 inputs where 1 was expected after `check(t + 5 min + 1 s)`). Cause: idleness reads the transcript's real modification time, and this test, unlike its siblings, never sets it; when more than 1 s passes between the lab's clock reading and the append (a slow runner), the turn is not yet idle. Fix: the test sets the transcript's time to `t` after the append. Demonstration: the test with the time set to `t + 2 s` instead fails as CI did.
- `tests/memcli.rs` `a_404_names_the_daemon_without_memory_commands`. Likely cause (from reading, not reproduced so far): the fake server reads once, answers and closes; unread request data at close makes Windows send a reset, which can reach the client before the 404. Fix: the fake server shuts down its sending side after the answer and reads to the end before closing.
- If the memcli failure does not reproduce in C5, its fix is recorded as preventive.
- Both fixes are in tests only; product code is not changed, so the load tests are not required by them.

## 7. Release and real-PC checks

- Release 0.5.0 as 0003 does (version, notes, marketplace). Notes: elevated terminals work; another account or a service account is refused; `update` asks nothing.
- Real PC, from this PC's elevated shell by the agent, except what needs a logged-in host or the user's hands: `membaton update` from 0.4.0 runs without a question; doctor; a delta line in a Claude session (the agent in a logged-in herdr pane per U49, or `spikes/host-check/claude-check.ps1` run by the user); a Codex session's resume and whether Codex asks to approve the hooks again (the user, in Codex's TUI).
- Two mixed-integrity observations, recorded and not fixed in 0010: `update` from an unelevated terminal while an elevated daemon runs; an elevated host session closing under an unelevated daemon (whether its turn is closed, since an unelevated process may not open an elevated pid). Results go to private evidence and a summary to `status.md`.

## 8. Contract sentences to change at close

- distribution.md: Installer bullets ("(not elevated)"; "refuses elevated"; "`-Elevated yes|no` replacing the elevation check"); the window bullet ("or from an elevated host (the hook checks its own elevation; setup refuses elevated)" and "in a normal PowerShell"); Setup ("is refused elevated" becomes the account check; "`update` and uninstall show their plans with this question" becomes uninstall only); Autostart ("Refused with a test home or elevated."); Uninstall ("refused elevated"); Update (`membaton update`: "refused elevated", "prints its plan with setup's question", the `c` sentence, "without a console and without `--yes` nothing changes … (exit 1)").
- summarizer-backends.md: the codex Login bullet's last two sentences ("When the CLI runs elevated … no daemon or summarizer child runs elevated"); the elevated `summarizer test` bullet (deleted). Its "elevated or not" (Claude folder) and the detect line stay.
- hosts.md item 4: "the elevated or window-limit message" becomes "the window-limit message".
- cli.md: `--yes` and `MEMBATON_YES=1` consent except for `update`, which asks nothing and ignores them.
- network-auth.md: the accepted threat of section 3.
- decisions.md: a new row that amends U51 ("in a normal PowerShell", "none from an elevated host") and U55 (`update`'s question); U52 and U56 unchanged. README's install line.

## 9. Defaults taken without a user decision

1. A failed or empty read, or an unresolvable session name, passes the account check (section 2): refusing then would block legitimate use, and nothing shows a different account. Service accounts are the exception.
2. Both `install.ps1` scripts drop their own check and rely on the exe's (section 3): a different account then gets at most the exe downloaded into its own profile before setup refuses.
3. `update --yes` stays a no-op rather than an error, so existing scripts and the installer keep working.
