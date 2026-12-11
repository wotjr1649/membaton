# MemBaton — one native Windows 11 Rust executable and two host plugins that let Claude Code and Codex share project work memory through one per-user daemon. It is not a vector store, a sync service or a general memory product.

## Read what your task touches

Lasting contracts live in `docs/specs/`, one fact in one place: link a contract instead of copying it. User decisions in effect, each with its contract location, are in [decisions](docs/specs/decisions.md); cite one by its anchor, as `[U41](decisions.md#u41)`. Goals, constraints and rationale are in [overview](docs/specs/overview.md).

| Task | Read first |
| --- | --- |
| Any change | The `docs/changes/<NNNN-slug>/` folder the request names, else the one whose `status.md` State is neither closed nor paused |
| Daemon start, stop, replacement, environment | [daemon](docs/specs/daemon.md), [settings](docs/specs/settings.md) |
| Hooks, MCP relay, what the hosts do | [hosts](docs/specs/hosts.md), [network-auth](docs/specs/network-auth.md), [mcp-tools](docs/specs/mcp-tools.md) |
| Project and worktree scope, git calls, sessions | [scope-session](docs/specs/scope-session.md) |
| Schema, lifetime, forget and purge | [storage](docs/specs/storage.md) |
| What is injected; delivery and sending again | [injection](docs/specs/injection.md), [delivery](docs/specs/delivery.md) |
| Summarizer | [summarizer-runs](docs/specs/summarizer-runs.md), [summarizer-backends](docs/specs/summarizer-backends.md) |
| Search, CLI | [search](docs/specs/search.md), [cli](docs/specs/cli.md) |
| Release, install, setup, update, uninstall, doctor | [distribution](docs/specs/distribution.md) |
| Real-host checks | `spikes/host-check/` and the contract each check proves; rerun after a host update ([U9](docs/specs/decisions.md#u9)) |
| Handoff evaluation between the hosts | [U86](docs/specs/decisions.md#u86), [U87](docs/specs/decisions.md#u87) and the harness `spikes/eval/` |

## Commands

After code changes both must pass with no warnings:

```text
cargo test
cargo clippy --all-targets
```

Healthy output: every `test result: ok.` line shows `0 failed` (the `#[ignore]`d load and breakaway tests are listed as ignored); clippy ends with `Finished` and prints no warning or error lines.

Tests and spikes use `MEMBATON_TEST_HOME` (debug builds only, [settings](docs/specs/settings.md)) and give their daemon its own free `daemon.port`, because the real daemon holds its configured port. Test and spike `codex exec` runs pass `-c features.hooks=false`; checks that need hooks set `CODEX_HOME` to a test-only home outside the repository.

Widen the checks when the change touches:

- The daemon's database access, write paths or tick (`src/core.rs`, `src/db.rs`, `src/policy.rs`, `src/mcp.rs`, `src/scope.rs`, `src/git.rs`, `src/daemon.rs`, or any module that opens the database): `cargo test --test concurrency -- --ignored`, as a long job with a 3,600 s limit.
- How the daemon or a helper process is started (`src/ensure.rs`, `src/hookcli.rs`, `src/relay.rs`, `src/setup.rs`, `src/upgrade.rs`): `python -I scripts/run_breakaway_tests.py` and host-check set c8 for both hosts, from a plain terminal whose job allows breakaway, never under a job-limiting runner such as `jobrun` (Cargo's test job refuses `CREATE_BREAKAWAY_FROM_JOB`, so those tests are `#[ignore]`d, [U24](docs/specs/decisions.md#u24)). Claude's part runs `spikes/host-check/claude-check.ps1` in a terminal where Claude Code is logged in; an agent shell without that login cannot. A real-host check's result goes to the change's private evidence and its summary to `status.md`.
- A release: [distribution](docs/specs/distribution.md) (Release), with `python -I scripts/release.py --check` before the version commit.

## Process

- A change is one shippable outcome in `docs/changes/<NNNN-slug>/`: `intent.md`, `spec.md` and `plan.md`, each under about 5,000 tokens, and a `status.md` of at most 15 lines, overwritten rather than appended. The spec links the contracts it relies on.
- The user opens changes, one at a time; a paused one does not count. With none open, propose the newest closed `status.md`'s next action and start it only when the user agrees (a scope decision), unless the request already names it.
- When behavior, schema, dependencies or stages change, update the change's documents before the code. An independent reviewer audits the spec until PASS ([U15](docs/specs/decisions.md#u15); one audit for a small change); write no product code before `status.md` records that PASS. Each plan step and then the whole change are reviewed independently until ACCEPT.
- Ask the user only about P0 rulings, scope changes, a release and paid evaluation runs ([U95](docs/specs/decisions.md#u95)). Everything else inside the open change goes ahead: commits that passed their checks and review are pushed to main ([U94](docs/specs/decisions.md#u94); never force-push main), audits and reviews, fixes inside an audited spec, routine checks, and read-only measurement queries on the user's database (opened read-only, printing ids, states and counts, never memory text).
- At the close, proven contracts move into `docs/specs/` and new user decisions into [decisions](docs/specs/decisions.md); `status.md` names the next action.
- Briefs, audit and review reports, logs and raw measurements stay private in git-ignored `artifacts/`; tracked files carry only publishable summaries.

## Boundaries

- Never print, log, commit or copy a token, a host login file or an `.env` value. Tests and spikes never open the real `~/.membaton` or another tool's data (for example `~/.claude-mem`).
- MemBaton never writes Claude Code or Codex configuration files; it may run the hosts' official commands (such as plugin install) only after the user's consent.
- No ChromaDB, vector store, embeddings or OpenRouter; LLM calls go only through the [summarizer backends](docs/specs/summarizer-backends.md). The product uses no other product's files, database, ports or tools ([overview](docs/specs/overview.md#constraints)).
- The repository is public: host, tool and crate version numbers (read with `--version`, recorded once per group of observations) and machine-specific measurements belong only in private evidence; MCP protocol revision dates in the contracts are contract values.
- Read-only: `docs/shared-chat/`, a local, git-ignored verbatim archive checked byte for byte by `python scripts/verify_archive.py`; closed change folders are records.

## Language

- Repository content is English, except Korean test, search and redaction data. Reports to the user are Korean.
