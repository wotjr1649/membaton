# 0041 Knowledge items by the summarizer: Status

- State: open; opened on 2026-12-24 as the second change of stage T2, on the owner's word ([U256](../../specs/decisions.md#u256)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the owner ruled on the backups ([U256](../../specs/decisions.md#u256)), on confirmed decisions ([U257](../../specs/decisions.md#u257)) and on memory off ([U258](../../specs/decisions.md#u258)).
- P0 done: the independent [U15](../../specs/decisions.md#u15) spec audit is PASS in its third round; the first two were HOLD (3 major and 9 minor, then 1 major and 6 minor), and the last had 3 minor, all taken into the spec.
- P1 done: the backup rule and schema 15 (spec 1 and 2), tests seen failing first. Tests and Clippy pass; the step review is ACCEPT (3 minor, fixed).
- P2 done: the summarizer's items (spec 3 to 7), tests seen failing first. The step review is ACCEPT (5 minor, fixed), and again for what came after it (4 minor: 3 fixed, 1 settled by a probe of the host). It also corrects a defect of the released version: text inside Claude Code's paste wrapper no longer counts as the user's typed words.
- P3 done on the integrated tree: tests, Clippy and all load tests pass, the two new ones included. No start-path file changed.
- P4: the review of the whole change was REJECT (1 major, 8 minor: memory off could make an agent's value live in place of a confirmed one) and, after the corrections, ACCEPT (2 minor, taken). Tests and Clippy pass; the two load tests of this change passed again on a quiet machine, after a first run beside another build was too slow.
- Next: the owner's word on the paid run and a release.
