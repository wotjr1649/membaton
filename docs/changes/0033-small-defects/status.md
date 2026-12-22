# 0033 Small defects: Status

- State: closed on 2026-12-22; opened the same day on the owner's word ([U245](../../specs/decisions.md#u245)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0 done: independent [U15](../../specs/decisions.md#u15) spec audit PASS on the second round, its 3 minor corrections applied. The first round (1 major, 6 minor) corrected what prune does with a released session, put the release before any hook is served, named one more changed assertion and settled the update text.
- P1 done: the tests (seen to fail on the old code where they show a defect), the code and the contracts in one step; step review ACCEPT on the first round, its 2 minor findings applied. One fixture outside the spec's list changed with its assertions kept: a hook test whose events named no turn had passed only through the old marking.
- P2 done on the final tree: `cargo test` and `cargo clippy --all-targets` without warnings, the harness self-check, 16 of 16 load tests, the breakaway tests, and host-check c8 for both hosts. The unelevated start of an elevated caller was skipped, as no elevated terminal was used.
- P3 done: pushed to main. Not released: installed copies keep the three defects until the next release, and a session already stuck is released when the new daemon first starts.
- Next: stage T1 of [0032's plan](../0032-general-memory/plan.md), or a release first, when the owner opens it.
