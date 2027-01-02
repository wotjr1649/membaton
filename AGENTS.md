# MemBaton

- Contracts live in `docs/specs/`, one fact in one place: link a contract instead of copying it. Change work happens in the `docs/changes/<NNNN-slug>/` folder the request names, else the one whose `status.md` State is neither closed nor paused. Before change work, read [process](docs/specs/process.md) (how changes, audits, reviews, checks and releases run) and the contracts the task touches.
- Ask the user only about P0 rulings, scope changes, a release and paid evaluation runs ([U95](docs/specs/decisions.md#u95)). Everything else inside the open change goes ahead, including pushing checked and reviewed commits to main ([U94](docs/specs/decisions.md#u94)).
- No product code before the change's `status.md` records its spec audit PASS ([U15](docs/specs/decisions.md#u15)).

## Checks

- Step reviews and fix rounds run the affected tests and `cargo clippy --all-targets`; the whole `cargo test` passes once per change, after integration and before the push, and a failed test is then run again alone after its fix ([U276](docs/specs/decisions.md#u276)). After integration, database, write-path or tick changes add the load tests once; start-path changes add the breakaway tests and host-check c8 once, run from a job that allows breakaway ([process](docs/specs/process.md#checks)). Builds and tests run one at a time under a cap of 25 % CPU (not the load tests, which measure times and wait for a free computer), and only those the change needs ([U374](docs/specs/decisions.md#u374)).
- Tests and spikes use `MEMBATON_TEST_HOME` (debug builds only) and their own free `daemon.port`, and never open the real `~/.membaton` or another tool's data; test and spike `codex exec` runs pass `-c features.hooks=false`; checks that need hooks use a test-only `CODEX_HOME` outside the repository. Never copy or commit host login files. Queries on the user's database are read-only and print ids, states and counts only.
- The repository is public: observed host, tool and crate versions, machine-specific measurements, briefs, reports and logs stay in git-ignored `artifacts/`.
- Reports to the user are Korean.
