# MemBaton

Rust tool that lets Claude Code and Codex share project work memory through one per-user daemon on native Windows 11.

## Design records

- Lasting contracts live in `docs/specs/<topic>.md`, one fact in one place; user decisions in `docs/specs/decisions.md`, goals and rationale in `docs/specs/overview.md`.
- Each change ID gets `docs/changes/<NNNN-slug>/` with `intent.md`, `spec.md` and `plan.md` for one shippable outcome, each under about 5,000 tokens, and a `status.md` of at most 15 lines, overwritten rather than appended. Its spec links the `docs/specs/` contracts it relies on instead of copying them. When behavior, schema, dependencies or stages change, update the change's documents before the code; at its closing delivery, move its proven contracts into `docs/specs/` and its new user decisions into `decisions.md`.
- Changes 0001 and 0002 are closed; [U45](docs/specs/decisions.md) lists the next IDs (0003 to 0008), which the user opens one at a time, and the open one is the `docs/changes/` directory whose `status.md` is neither closed nor paused (U48 pauses 0003 at its release step while 0004 is open). Where a devflow operator assignment exists, the trusted `devflow-state change-check <stage> <id>` names the current ID.
- Write no product code for a change's spec until its `status.md` records audit PASS for that spec. A pass 2 that finds no blocker or major, only minor defects each with a stated smallest correction, ends in PASS once those corrections are applied and their diff is checked.
- Audit briefs and diffs, logs, raw evidence and review history stay private, in git-ignored `artifacts/` or Git history; public files carry only publishable summaries.
- Host, tool and crate version numbers belong only in that private evidence, once per group of observations; check installed versions with `--version` when it matters. MCP protocol revision dates in the contracts are contract values and stay.

## Fixed constraints

- No ChromaDB, vector store or embeddings, and no OpenRouter. LLM calls go only through the [summarizer backends](docs/specs/summarizer-backends.md) (U27), which stay off until the user picks one.
- Native Windows 11, one Rust executable; no WSL-only or Unix-only dependencies.
- MemBaton never writes Claude Code or Codex configuration files; it may run the hosts' official commands (such as plugin install) only after the user's consent ([U42](docs/specs/decisions.md)).

## Running hosts and tests

- Test and spike `codex exec` runs pass `-c features.hooks=false`, because `--ignore-user-config` alone still runs the user's hooks, which write into the user's claude-mem database. The flag also disables test hooks, so Codex checks that need hooks run with `CODEX_HOME` set to the test-only home outside the repository; never add test hooks to the user's real Codex home.
- Checks that need a real Claude Code session run `spikes/host-check/claude-check.ps1` in a terminal where Claude Code is logged in (this environment's Bash is not), such as a herdr pane, or the user runs it; record the results in the change's private evidence and summarize them in its `status.md`.
- After changes to the daemon start (`src/ensure.rs`), the hook CLI or the header helpers, run `python -I scripts/run_breakaway_tests.py` and host-check set c8 from a terminal whose job allows breakaway, not under jobrun: Cargo's test job refuses `CREATE_BREAKAWAY_FROM_JOB`, so the tests that start a real daemon are `#[ignore]`d (U24).
- After changes to the daemon's database access or write paths (`src/core.rs`, `src/db.rs`, `src/policy.rs`, `src/mcp.rs`, `src/scope.rs`, `src/git.rs`), run the M3 load tests, which are `#[ignore]`d for their length: `jobrun --timeout 3600 -- cargo test --test concurrency -- --ignored`.
- Tests and spikes never touch the real `~/.membaton`: set `MEMBATON_TEST_HOME` (debug builds only; [settings](docs/specs/settings.md)) and give the test daemon a free `daemon.port`, because the default port is per user and the real daemon holds it.

## Repository

- Write all repository content in English, except Korean test, search and redaction data. `docs/shared-chat/` is a local-only, git-ignored verbatim ChatGPT conversation archive checked byte for byte by `python scripts/verify_archive.py`; do not edit or reformat it.
