# 0073 Migration test gaps: Status

- State: open, P1. Opened on 2026-12-30 on the owner's word ([U339](../../specs/decisions.md#u339)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: spec audit PASS at `3373709` (audit 1 held `89cf017`: a step that starts right below the failing one has no earlier step to take back).
- P1: the tests are written and each planted defect of spec 4 is caught by the test meant for it. The first run of the proof had planted four of them in the making of a new database instead of the upgrade; the script was corrected, not the tests.
- Next: the whole `cargo test`, Clippy and the review.
