# 0035 Release 0.18.0: Status

- State: open since 2026-12-23, on the owner's word (a release before stage T2 of [0032's plan](../0032-general-memory/plan.md)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the owner approved the plan on 2026-12-23: version 0.18.0, the dependency update first, host-check p8 on Codex, publication without another question once every check passes, and the update of the installed copy after a backup.- P0 done: the independent [U15](../../specs/decisions.md#u15) spec audit gave PASS on the second round (no major defect; ten minor ones in the first round and three in the second, all corrected before this line).
- P1 done: the read-only look at the owner's database found nothing; the one direct dependency behind is current with a full lock update, no code forced; no changed package reaches the start paths; the API level stays (nothing an older side sends or reads is misread); the 13 to 14 tests compare every column and tombstone and cover several openers at once; tests, clippy and load tests pass. Step review ACCEPT on the second round (the first asked for the whole-row comparison).
- Next: P2, host-check p8.
