# 0077 One set of states for the summarizer's backends: Status

- State: **closed** on 2026-12-30; final review ACCEPT. Not released: the owner is asked, together with [0074](../0074-summarizer-defects-2/status.md). Opened on 2026-12-30 on the owner's word ([U344](../../specs/decisions.md#u344)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- Contracts: [States of a backend](../../specs/summarizer-backends.md#states-of-a-backend) and `membaton summarizer status` in summarizer-backends.md, the start notices in summarizer-runs.md, the command in cli.md, one sentence in the README.
- P0: spec audit PASS at `1156397` after one HOLD (a hold whose time has passed was not defined; what the command cannot see).
- P1: step review ACCEPT at `65551ac`; its two corrections (the route written twice, a sentence that contradicted itself) are in `21d949c`. The tests of the notice and the command were seen to fail before.
- P2, at `21d949c`: the whole `cargo test` 2,402 passed and 0 failed, Clippy `--all-targets` without a warning, the 20 load tests passed.
- Which backend is called when is as before. A notice no longer says that summaries continue with a backend that is itself held back by repeated failures.
- Known limit, in the contract: the command cannot see the wait that the daemon keeps in memory after it could not store a call's outcome.
- Next, each a change of its own: the monthly cap of an API with what the plans can spend beyond their quota, then the hold of Codex at 85 percent.
