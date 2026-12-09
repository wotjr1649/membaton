# 0010 Elevated terminals and a question-free update: Intent

- Status: closed (2026-12-09); outcomes 1 to 6 audit PASS on 2026-12-09 and released as 0.5.0; outcomes 7 to 9 (added after the real-PC checks) audit PASS after audit 3 and two pass audits ([status.md](status.md)).

## Problem

- On this PC every terminal runs elevated (UAC on, Admin Approval Mode, elevation without a prompt, the same account). Setup, `update`, uninstall, `autostart`, `install.ps1` and the plugins' setup window refuse an elevated process, and `summarizer test` only makes the codex link there, so the user cannot run them from any of their terminals, and an agent cannot run the real-PC checks.
- No decision records why elevation was refused. The one stated reason is that no daemon or summarizer child runs elevated ([summarizer-backends.md](../../specs/summarizer-backends.md)); yet a daemon started by an elevated host's hook already runs elevated, so the CLI refusal does not deliver it. The real hazard is a different account: with another administrator's credentials or Windows Administrator Protection, the elevated process has its own profile and registry hive, so an install would land in that account. The `LOCALAPPDATA` check does not catch it, because both its values then belong to that account.
- `membaton update` changes only an installation that already exists, yet it waits for Enter after its plan (and changes nothing without a console). The extra step adds nothing that its printed plan does not already give.
- Found on the real PC after 0.5.0: an elevated `update` restarted the daemon elevated, which keeps the accepted threat of an elevated daemon alive on every PC until the next restart (refusing it only on PCs with a UAC prompt would treat the same user differently by PC setting); and `update` re-ran every plugin update and reported "updated" when nothing was newer.
- Left open by 0009: on the real PC, a delta line and Codex (resume, hook approval) were not seen; two tests failed once each in CI or a full run with no known cause.

## Outcome

1. No command refuses an elevated process for being elevated. Each refuses when the process's user is not the user of the desktop session, naming both accounts, and always refuses a service account (SYSTEM, LocalService, NetworkService).
2. `summarizer test` runs in full from an elevated terminal (the link and the daemon call); a daemon started elevated runs the summarizer unchanged.
3. `membaton update` prints its plan and proceeds without a question, with or without a console; `--yes` is accepted and has no effect. Setup and uninstall keep their question (except outcome 8).
4. Files an elevated process creates in `~/.membaton` pass doctor's checks, or doctor and the writers are fixed so they do.
5. The intermittent test failures are explained and fixed, or each is recorded with its evidence.
6. Release 0.5.0, then the real-PC checks run from this PC's elevated terminal: update without a question, a delta line, Codex resume and hook approval.
7. A MemBaton process started detached by an elevated process runs with the user's unelevated token; when that start fails it runs elevated and session-start and doctor warn.
8. `update` compares the newest catalog version with what is installed, runs only what differs, and says "up to date" when nothing does. Setup and uninstall ask nothing when they have nothing to do.
9. Release 0.5.1 with outcomes 7 and 8.

## Not in scope

- Running the daemon or the summarizer at an integrity below the user's normal one, or with a restricted token (outcome 7 uses the user's ordinary unelevated token).
- Options to skip single update steps.
- Any change to the user's Codex or Claude Code configuration.
