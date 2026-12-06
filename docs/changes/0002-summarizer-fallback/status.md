# 0002 Summarizer fallback: Status

- State: revision 2 (U38), audit cycle 2 PASS: pass 1 REVISE (3 major, 9 minor), one revision; pass 2 (two fresh reviewers) PASS with 8 minor findings, each corrected as stated. Revision 1 was approved at 2a80a08 (audit cycle 1 PASS) and F1 to F4 were built at 10ad632 (318 tests, clippy clean).
- F0 (S1e-1b), 2026-12-06: the refresh replaced the `.credentials.json` link and left the user's file unchanged; U38 makes the claude backend token-only. The `auth.lock` link first proposed for codex was withdrawn after the Codex source showed the commit lock already shared (`auth.json.lock` next to the link target).
- F5 attempt 1 failed in the script (a UTF-8 BOM in the hook input); fixed, to rerun after F7.
- Departures to fold into the specs at closing: the no-backend notice mark `0002 <ms>`; an elevated test of API backends only exits 0; the test's usage-limit text.
- Approved by the user on 2026-12-06: revision 2 at commit cfa5a22.
- F7 built at 7905f1b: `cargo test` passes (the two hookcli timing tests failed in the full run under load and passed alone), clippy clean. Nit: an elevated `summarizer test` of claude alone prints the "only created the login links" line though it makes none.
- F5 attempt 2: the codex test, the link, the secret check and detect are as specified; the hooks were not registered (the script lacked `CLAUDE_PROJECT_DIR`), so no fallback run yet; script fixed.
- F5 attempt 3 PASS (2026-12-06): one run fell back from claude (setup_error, made-up token) to codex (written); the next session start showed the claude stop and OpenAI vendor notices; the codex link stayed a link; no secret found.
- Next action: F6 closing.
