# 0002 Summarizer fallback: Status

- State: closed on 2026-12-06 (F6). Revision 2 (U38) was approved at cfa5a22 after audit cycle 2 PASS; F1 to F4 were built at 10ad632, F7 at 7905f1b (`cargo test` passes, clippy clean).
- Delivered: the ordered `summarizer.backends` list with per-backend model, effort, stops and pauses; fallback within a run on a setup error or usage limit, none on a transient failure; vendor consent (`summarizer.cross_vendor`) and the vendor notice; the list error; `summarizer test` over the list or `--backend`; `summarizer detect`; the token-only claude backend with `.credentials.json` removed from MemBaton's Claude folder (U38).
- F0 (S1e-1b): a refresh replaced the `.credentials.json` link and left the user's file unchanged, which led to U38. The codex `auth.json` link stays.
- F5 attempt 3 PASS (2026-12-06, the user, normal pwsh): one run fell back from claude (setup_error, made-up token) to codex (written); the next session start showed the claude stop and OpenAI vendor notices; the codex link stayed a link; no secret found; `summarizer detect` output as specified.
- F6: the contracts moved into summarizer-backends.md, summarizer-runs.md, settings.md, storage.md and cli.md; U37 and U38 are in decisions.md, with U34 option B and U35 marked replaced by U38. Departures folded in as built: the no-backend notice mark `0002 <ms>`; an elevated `summarizer test` of API backends only exits 0; the test's usage-limit text; settings.md no longer names a `config set` command (none exists; only `summarizer test` writes the settings file).
- Remaining nit: an elevated `summarizer test` of claude alone prints the "only created the login links" line though it makes none.
- Unobserved, not blocking: a Codex token refresh through the `auth.json` link; recorded when one is seen.
- New outcomes for the user to open: none. 0003 to 0005, handed on by [0001](../0001-membaton-poc/status.md), remain.
- Next action: none for 0002.
