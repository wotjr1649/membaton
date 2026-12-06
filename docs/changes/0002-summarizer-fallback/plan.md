# 0002 Summarizer fallback: Plan

- Status: draft revised after audit cycle 1, pass 1 (REVISE); not approved. Builds [spec.md](spec.md) on current `main`; local commits only, nothing is pushed.

## Steps

| Step | Work | Done when |
| --- | --- | --- |
| F0 | S1e-1b, run by the user from a normal pwsh: `spikes/summarizer/claude_link.py run` on the kept `%LOCALAPPDATA%\membaton-test\link-1` folder (links made on 2026-12-05), at least 8 hours after the last Claude Code login and while no other session uses the stored login (sessions run with `CLAUDE_CODE_OAUTH_TOKEN` do not count). Independent of F1-F4 | Its report, with those two conditions as the user states them, is in `artifacts/0002/evidence.md` and summarized in [status.md](status.md); a replaced link reopens U34 option C before F5 |
| F1 | Settings (spec section 1): `src/settings.rs` keys, defaults and the list validation; the per-backend model and effort read by `src/summarizer/codex.rs`, `claude.rs` and `api.rs` | `tests/settings.rs` covers each list-error reason (an unparsable file and a non-object top level included), a missing file as `[]`, the vendor rule with and without consent, the removed keys warning, and the per-backend defaults; the existing tests that set `summarizer.backend`, `summarizer.model` or `summarizer.effort` (`tests/backends.rs`, `tests/codex.rs`, `tests/hookcli.rs`, `tests/summarizer.rs`) use the new keys |
| F2 | Runs and state (spec sections 2 to 4): `src/summarizer/mod.rs` (the list loop, availability, per-backend stops and pauses, the start-up deletion of the 0001 keys, the notices), the debug-build fake backend `State::set_test_backend` becomes one fake per backend name | `tests/summarizer.rs` covers: order; fallback on a setup error, a pre-call check, a failed sample and a usage limit; no fallback on a transient failure; the cap checked between calls; no backend left; the return to the list head after a pause ends; stops and pauses kept over a daemon restart and lifted by a settings or `.env` change and by a test of that backend; the list error with Stop still setting pending; `[]` behaving as `none`; stops and pauses of an unlisted backend ignored and not shown; the start-up deletion of the 0001 keys; a settings change during a run ending it before its next call; the per-backend model in `summary_log` rows and `summary_catalog_src`; four backends whose samples all fail giving exactly eight rows, then no backend available; every notice text, its `meta` key and how often it shows, including the vendor episode (test calls and samples ignored, ended only by a `written`, `skip` or `rejected` call of the first vendor, shown once after it ended, cleared when the list names one vendor) |
| F3 | CLI (spec sections 5 and 6): `src/main.rs`, `src/summarizer/setup.rs`, a new `src/summarizer/detect.rs` | Tests cover `summarizer test` over the list and with `--backend` (listed and unlisted), its exit codes, and the empty or invalid list without a daemon call. A detect test runs with fake user homes whose `auth.json` and `.credentials.json` deny `FILE_READ_DATA` to the test user (as the codex link test does) fake `codex.exe` and `claude.exe` that create a marker file when run, both on `PATH` and as `summarizer.codex_path` and `summarizer.claude_path`, and `MEMBATON_TEST_SUMMARIZER_URL` pointing at a local listener: detect succeeds, reports both login files as present, no marker exists, nothing connects to the listener, and the set of files and their modification times are unchanged in the test home and both fake user homes; the elevated test makes only links and exits as spec section 5 says |
| F4 | Comments that cite 0001's `evidence.md` (`src/summarizer/transcript.rs`, `codex.rs`, `api.rs`, `tests/summarizer.rs`, `scripts/run_breakaway_tests.py`, `spikes/host-check/claude-check.ps1`) name "0001 evidence" with the observation instead of a file that is no longer in the tree | `rg -n "evidence\.md" src tests scripts spikes` finds none |
| F5 | Real runs, by the user from a normal pwsh, with a script `spikes/summarizer/fallback_run.ps1` in the style of `link_runs.ps1`: this session (elevated) makes the codex link in a new test home; the script sets `summarizer.backends` `["claude", "codex"]`, `cross_vendor` true, `idle_minutes` 1, `summarizer.claude_path` and a made-up `CLAUDE_CODE_OAUTH_TOKEN`, runs `membaton summarizer test --backend codex` from the normal pwsh (one counted call; it records the codex link and fills `summarizer.codex_path`), then sends session-start, prompt and Stop hooks for a session whose transcript is a copy of a test fixture, waits up to 5 minutes, prints the `summary_log` rows and the next session-start answer, and runs the secret check of `link_runs.ps1`. Then `membaton summarizer detect` on the user's real homes (debug build, test home) | Rows `claude` `setup_error` with a `latency_ms` (the token was rejected, not a missing executable) then `codex` `written` from one run; the answer holds the stopped-backend and vendor notices; detect output recorded; no `.env` value found |
| F6 | Closing: the spec's sections move into `docs/specs/summarizer-backends.md`, `summarizer-runs.md`, `settings.md`, `storage.md` (the `meta` comment) and `cli.md`; U37 into `decisions.md`; status.md says closed | The redaction test over `docs/` passes; the change's documents and the specs agree |

## Checks

- After F1 to F4: `cargo test` and `cargo clippy --all-targets` with no warnings, run alone under `jobrun`.
- If `src/core.rs` or `src/db.rs` changes: `jobrun --timeout 3600 -- cargo test --test concurrency -- --ignored`.
- The hook CLI, `ensure` and the header helpers do not change, so the breakaway script and host-check c8 are not rerun; if they do change, they are.
- Real `summarizer test` and F5 runs are made by the user from a normal terminal; this session is elevated and only makes links.

## Risks

- Each fallback call costs one call of the cap (and money for an API backend); the cap and the row per call keep it visible.
- The vendor notice depends on the user reading session-start messages; detect and the list error make the consent explicit before any call.
- F0 may show the link replaced on refresh, which would change how `claude` logs in without a token (U34 option C).
- A real usage limit or spend limit still cannot be caused on purpose; those paths stay covered by fakes, as in 0001.

## Private proof

`artifacts/0002/`: `evidence.md` (F0, F5), the audit briefs and reviewer reports; [status.md](status.md) carries the verdicts and summaries.
