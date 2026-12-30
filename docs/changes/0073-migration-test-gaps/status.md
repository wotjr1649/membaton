# 0073 Migration test gaps: Status

- State: **closed** on 2026-12-30, final review ACCEPT; opened on the same day on the owner's word ([U339](../../specs/decisions.md#u339)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: spec audit PASS at `3373709` (audit 1 held `89cf017`: a step that starts right below the failing one has no earlier step to take back).
- P1: two tests are new and one says more; no product file changed, and the tests found no defect of the product. Each planted defect of spec 4 is caught by the test meant for it, the commit after a step planted after each of 17, 18 and 19. The first run of the proof had planted four defects in the making of a new database instead of the upgrade; the script was corrected, not the tests.
- Checks at `f65c115`: the whole `cargo test`, the doc tests and Clippy passed. The review is ACCEPT; its two small findings (the error is now tied to the object that stops the step, and the two further commits planted) are taken, after which the three tests, the proof and Clippy passed again.
- Next: the seven summarizer defects of [U339](../../specs/decisions.md#u339).
