# Process

The contract for how MemBaton is changed, checked, reviewed and released, and where its evidence goes. Every session loads only [AGENTS.md](../../AGENTS.md); this file holds the rest of the working rules. User decisions behind them are in [decisions](decisions.md).

## Contracts by task

| Task | Read first |
| --- | --- |
| Daemon start, stop, replacement, environment | [daemon](daemon.md), [settings](settings.md) |
| Hooks, MCP relay, what the hosts do | [hosts](hosts.md), [network-auth](network-auth.md), [mcp-tools](mcp-tools.md) |
| Project and worktree scope, git calls, sessions | [scope-session](scope-session.md) |
| Schema, lifetime, forget and purge | [storage](storage.md) |
| What is injected; delivery and sending again | [injection](injection.md), [delivery](delivery.md) |
| Summarizer | [summarizer-runs](summarizer-runs.md), [summarizer-backends](summarizer-backends.md) |
| Search, CLI | [search](search.md), [cli](cli.md) |
| Release, install, setup, update, uninstall, doctor | [distribution](distribution.md) |
| Long-term knowledge: items, verification, lifetimes, scope, stages | [knowledge](knowledge.md), [evaluation](evaluation.md) |
| Goals, constraints, scope limits | [overview](overview.md) |

## Changes

- A change is one shippable outcome in `docs/changes/<NNNN-slug>/`: `intent.md`, `spec.md` and `plan.md`, each under about 5,000 tokens, and a `status.md` of at most 15 lines, overwritten rather than appended. The spec links the contracts it relies on ([U36](decisions.md#u36)).
- The user opens changes, one at a time; a paused one does not count. With none open, propose the newest closed `status.md`'s next action and start it only when the user agrees (a scope decision), unless the request already names it.
- When behavior, schema, dependencies or stages change, update the change's documents before the code.
- At the close, proven contracts move into `docs/specs/` and new user decisions into [decisions](decisions.md); `status.md` names the next action. Closed change folders are records.
- A recorded decision is one short line under its topic in [decisions](decisions.md), with its anchor (`<a id="u97"></a>U97`), its current effect and its contract location; an amendment changes the line it amends and names the new id; the reasons stay in Git and private evidence. [Decision history](decisions-history.md) holds the full rows up to change 0032 and is not extended. Contracts cite decision ids through anchors, as `[U41](decisions.md#u41)` ([U7](decisions.md#u7), [U96](decisions.md#u96)).

## Gates

- An independent reviewer audits the spec until PASS ([U15](decisions.md#u15); one audit for a small change); no product code before `status.md` records that PASS. Each plan step and then the whole change are reviewed independently until ACCEPT. The prompt of an audit or a review begins with `memory off` on a line of its own ([U336](decisions.md#u336)): its result stands in its report.
- Ask the user only about P0 rulings, scope changes, a release and paid evaluation runs ([U95](decisions.md#u95)). Everything else inside the open change goes ahead: commits that passed their checks and review are pushed to main ([U94](decisions.md#u94); never force-push main), audits and reviews, fixes inside an audited spec, routine checks, and read-only measurement queries on the user's database (opened read-only, printing ids, states and counts, never memory text).

## Checks

Both must pass with no warnings once per change, after the steps are integrated and before the push. Before a step review and in a fix round, also one after that run, Clippy and the tests that the change affects pass, chosen by filter; a failed test is run again alone after its correction. Reviewers read those logs and rerun only what they need ([U276](decisions.md#u276), [U227](decisions.md#u227)). On a developer's computer, where other work goes on, builds and tests run one at a time under a cap of a quarter of the processor for all they start, with `CARGO_BUILD_JOBS=4` and `RUST_TEST_THREADS=4` ([U374](decisions.md#u374)):

```text
cargo test
cargo clippy --all-targets
```

Debug and test builds carry line tables only (`[profile.dev] debug = "line-tables-only"` in `Cargo.toml`, [U228](decisions.md#u228)): panics and backtraces keep file and line, and a debugger shows no local variables; set `CARGO_PROFILE_DEV_DEBUG=full` for a session that needs them. Release builds are unchanged.

Healthy output: every `test result: ok.` line shows `0 failed` (the `#[ignore]`d load and breakaway tests are listed as ignored); clippy ends with `Finished` and prints no warning or error lines.

Tests and spikes use `MEMBATON_TEST_HOME` (debug builds only, [settings](settings.md)) and give their daemon its own free `daemon.port`, because the real daemon holds its configured port. Test and spike `codex exec` runs pass `-c features.hooks=false`; checks that need hooks set `CODEX_HOME` to a test-only home outside the repository ([U13](decisions.md#u13)).

The release workflow runs the tests on an English system, so before a version commit is pushed `cargo test` also passes once with `MEMBATON_TEST_LOCALE=en-US` (debug builds only) and with the stable toolchain that the workflow installs; a test that needs another language sets it in its own setup.

Widen the checks when the change touches:

- What one of the [four rules](evaluation.md#rules-shown-by-random-orders) speaks of (capture and close of turns, summaries, forget and purge, project filters, expiry and the clock): `cargo test --test invariants` once more with 250 seeds of 80 events that no earlier run used. When its model or a check changes, the faults of `scripts/invariant_faults.py` that the change touches; the whole list once at the end only when the change is of the test itself.
- The daemon's database access, write paths or tick (`src/core.rs`, `src/db.rs`, `src/policy.rs`, `src/mcp.rs`, `src/scope.rs`, `src/git.rs`, `src/daemon.rs`, or any module that opens the database): `cargo test --test concurrency -- --ignored`, as a long job with a 3,600 s limit, once after integration, without the cap and while nothing else works on the computer, since these tests measure times. One that misses its time is run again alone and, if it misses again, against the build before. The load test program turns off Windows' slowing of background programs for its own process, since a slowed process can miss a bound of a second on any code.
- How the daemon or a helper process is started (`src/ensure.rs`, `src/hookcli.rs`, `src/relay.rs`, `src/setup.rs`, `src/upgrade.rs`): `python -I scripts/run_breakaway_tests.py` and host-check set c8 for both hosts, once after integration, from a terminal or job that allows `CREATE_BREAKAWAY_FROM_JOB` (the test job of an older Cargo refuses it, so those tests are `#[ignore]`d, [U24](decisions.md#u24)). Claude's part runs `spikes/host-check/claude-check.ps1` in a terminal where Claude Code is logged in; an agent shell without that login cannot.

## Real-host checks and evaluation

- `spikes/host-check/` holds the host-contract checks; they are rerun after a host update, and one-off probes are deleted once recorded ([U9](decisions.md#u9)). `codex_tools.py` among them shows, without a login or a paid call, that the installed Codex gives the summarizer's model no tool. A real-host check's result goes to the change's private evidence and its summary to `status.md`. The user starts the hosts only from Windows Terminal and herdr panes, so launch checks cover those two ([U20](decisions.md#u20)).
- The handoff evaluation between the hosts follows [U86](decisions.md#u86) and [U87](decisions.md#u87) with the harness `spikes/eval/`; criteria are declared before measuring, and a run is a paid evaluation run (Gates).

## Evidence and records

- Briefs, audit and review reports, logs and raw measurements stay private in git-ignored `artifacts/`; tracked files carry only publishable summaries.
- The repository is public: host, tool and crate version numbers (read with `--version`, recorded once per group of observations) and machine-specific measurements belong only in private evidence; MCP protocol revision dates in the contracts are contract values.
- Repository content is English, except Korean test, search and redaction data.
- `docs/shared-chat/` is a local, git-ignored verbatim archive checked byte for byte by `python scripts/verify_archive.py`; do not edit or reformat it.

## Release

Only on the user's word: [distribution](distribution.md) (Release), with `python -I scripts/release.py --check` before the version commit.
