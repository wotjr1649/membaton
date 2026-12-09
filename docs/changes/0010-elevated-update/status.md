# 0010 Elevated terminals and a question-free update: Status

- State: implementing (2026-12-09); audit PASS (U15) after audits 1 and 2. 0009 is paused meanwhile; its B13 resumes when 0010 closes.
- User decisions (2026-12-09):
  - Elevation: no command refuses a terminal for being elevated (setup, update, uninstall, autostart, `summarizer test`, `install.ps1`, the plugins' setup window). They refuse only a process whose account differs from the desktop session's (spec section 2).
  - A daemon started elevated runs the summarizer as it is. Its accepted threat (audit 1, M2): unelevated processes of the same user can change what it runs, so they can get code run elevated through it; Admin Approval Mode is not a security boundary.
  - `membaton update` asks no question, with or without a console; `--yes` is a no-op. Setup and uninstall keep their question.
  - Also in scope: the two real-PC checks 0009 left open, the intermittent test failures, the doctor ACL question. Process: from audit PASS to release without per-step approval (as U49). Release 0.5.0.
- Checked before drafting (private evidence): the running daemon is not elevated, but relays and host sessions are mixed; in the Codex fallback home the summarizer's thread settings override a user `danger-full-access` config.
- Audits (private reports): 1 HOLD (2 major: name compare instead of SIDs; incomplete safety statement for an elevated daemon; 9 minor); 2 PASS with 2 minor (intent names the service-account refusal; the memcli cause marked likely); all applied and their diff checked.
- C1 to C6 done: account check, elevation removed, update without a question, tests rewritten; C4 shown by existing tests run elevated; C5: the summarizer test failure reproduced (transcript time 2 s late) and fixed, the memcli one not reproduced (preventive fix), 50 runs each pass. Full `cargo test`, clippy, the breakaway script and c8 on both hosts pass.
- C7 (private evidence): 0.5.0 released 2026-12-09 (CI passed on its first run), marketplace updated. Real PC from the elevated agent shell: the 0.5.0 installer handed over to `update`, which asked nothing and installed 0.5.0 (an installed 0.4.0 still refuses elevation, so 0.4.0 users in elevated terminals go through the installer once); a second `update` asked nothing; doctor ok. Open, needing the user: a delta line, Codex resume and /hooks approval, the two mixed-integrity observations (no unelevated shell here).
- Next action: the user's checks above, then C8 (close).
