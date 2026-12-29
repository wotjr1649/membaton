# 0069 Tests of old versions: Status

- State: **closed** on 2026-12-30, final review ACCEPT. Opened on 2026-12-30 on the owner's word ([U326](../../specs/decisions.md#u326), [U331](../../specs/decisions.md#u331)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: spec audit **PASS** by [U15](../../specs/decisions.md#u15): the second round had two small corrections of wording, applied and checked.
- P1: the owner approved the list and keeps the support of every schema ([U333](../../specs/decisions.md#u333)).
- P2: four tests gone, two of them moved into others, and two made smaller, as [spec 5](spec.md) names them. Seventeen planted defects, each caught by the test that went or changed and by the one that stays. Review **ACCEPT** at `cc4c55f`.
- P3: the whole `cargo test` passed once, Clippy without a warning. No shorter run was seen: the second one was longer than the first, with other work on the computer, and the saving expected was a second or two.
- Told to the owner, not mended: the gaps of [spec 3.5](spec.md).
- Found on the way: the tests of old versions are not what makes the run long. Eight tests at once in one process hold each other up when they make a database, which eight processes do not; the large suite took about a fifth less time in eight processes, in one run each. A change of its own, if the owner wants it.
- Next: the owner chooses what comes next. The usage count of 0059 is not due yet.
