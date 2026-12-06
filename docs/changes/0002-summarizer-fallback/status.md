# 0002 Summarizer fallback: Status

- State: revision 2 (U38) drafted for audit cycle 2. Revision 1 was approved at 2a80a08 (audit cycle 1 PASS) and F1 to F4 were built at 10ad632 (318 tests, clippy clean).
- F0 (S1e-1b), 2026-12-06: the refresh replaced the `.credentials.json` link and left the user's file unchanged; U38 makes the claude backend token-only and adds the codex `auth.lock` link (Codex 0.174.0 source: the `auth.json` link survives a refresh, the commit lock is `auth.lock` in `CODEX_HOME`).
- F5 attempt 1 failed in the script (a UTF-8 BOM in the hook input); fixed, to rerun after F7.
- Departures to fold into the specs at closing: the no-backend notice mark `0002 <ms>`; an elevated test of API backends only exits 0; the test's usage-limit text.
- Next action: audit cycle 2 of revision 2, then the user approves it; F7, F5, F6.
