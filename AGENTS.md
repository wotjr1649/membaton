# MemBaton

Rust tool that lets Claude Code and Codex share project work memory through one per-user daemon: native Windows 11, one executable, no WSL-only or Unix-only dependencies. Goals, constraints and rationale: [overview](docs/specs/overview.md).

## Design records

- Lasting contracts live in `docs/specs/<topic>.md`, one fact in one place; user decisions in `docs/specs/decisions.md`. Link a contract instead of copying it.
- A change is one shippable outcome in `docs/changes/<NNNN-slug>/`: `intent.md`, `spec.md` and `plan.md`, each under about 5,000 tokens, and a `status.md` of at most 15 lines, overwritten rather than appended. Its spec links the contracts it relies on.
- The user opens changes one at a time. The open change is the directory whose `status.md` State is neither closed nor paused. With none open, take the next step from the newest closed `status.md` ("Next action") and ask before starting anything.
- When behavior, schema, dependencies or stages change, update the change's documents before the code. Write no product code for a spec until its `status.md` records audit PASS for it ([pass rules](docs/specs/decisions.md), U15). At the closing delivery, move proven contracts into `docs/specs/` and new user decisions into `decisions.md`.
- Audit briefs and diffs, logs, raw evidence and review history stay private, in git-ignored `artifacts/` or Git history; public files carry only publishable summaries.
- Host, tool and crate version numbers belong only in that private evidence, once per group of observations; check installed versions with `--version`. MCP protocol revision dates in the contracts are contract values and stay.

## Constraints

The full list is in [overview](docs/specs/overview.md#constraints); these bind every change.

- No ChromaDB, vector store, embeddings or OpenRouter. LLM calls go only through the [summarizer backends](docs/specs/summarizer-backends.md).
- MemBaton never writes Claude Code or Codex configuration files; it may run the hosts' official commands (such as plugin install) only after the user's consent.
- Never print, log, commit or copy a token, a host login file or an `.env` value. Tests and spikes never open the real `~/.membaton` or another tool's data (for example `~/.claude-mem`).

## Build and test

- Finish code changes with `cargo test` and `cargo clippy --all-targets` passing, no warnings.
- Tests and spikes use `MEMBATON_TEST_HOME` (debug builds only; [settings](docs/specs/settings.md)) and give the test daemon its own free `daemon.port`, because the real daemon holds its configured port.
- Test and spike `codex exec` runs pass `-c features.hooks=false`, so the user's own hooks do not run ([why](docs/specs/hosts.md#what-must-be-preserved)). Checks that need hooks set `CODEX_HOME` to a test-only home outside the repository; never add test hooks to the user's real Codex home.
- A check that needs a real Claude Code session runs `spikes/host-check/claude-check.ps1` in a terminal where Claude Code is logged in (an agent shell without that login cannot), or the user runs it. Record the result in the change's private evidence and its summary in `status.md`.
- After changes to how the daemon or a helper process is started (`src/ensure.rs`, `src/hookcli.rs`, `src/relay.rs`, `src/setup.rs`, `src/upgrade.rs`), run `python -I scripts/run_breakaway_tests.py` and host-check set c8 from a plain terminal whose job allows breakaway, not under a job-limiting runner such as `jobrun`: Cargo's test job refuses `CREATE_BREAKAWAY_FROM_JOB`, so those tests are `#[ignore]`d (U24).
- After changes to the daemon's database access, write paths or tick (`src/core.rs`, `src/db.rs`, `src/policy.rs`, `src/mcp.rs`, `src/scope.rs`, `src/git.rs`, `src/daemon.rs`, or any module that opens the database), run the `#[ignore]`d load tests: `cargo test --test concurrency -- --ignored`, as a long job with a 3,600 s limit.

## Repository

- Write all repository content in English, except Korean test, search and redaction data.
- `docs/shared-chat/` is a local-only, git-ignored verbatim ChatGPT conversation archive checked byte for byte by `python scripts/verify_archive.py`; do not edit or reformat it.
