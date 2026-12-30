# 0075 A trial of a rule extraction of its own: Status

- State: **closed** on 2026-12-30, **no effect** by the rule fixed before; final review ACCEPT. Opened on 2026-12-30 on the owner's word ([U340](../../specs/decisions.md#u340)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- What stays: the summarizer as it is. No product code was written; texts, scripts and answers lie in ignored `artifacts/0075/`.
- P0, P1: spec audit PASS at `4ea9af0` after two rounds on HOLD; script review ACCEPT after one REJECT. P2: at most 100 paid calls approved, stage 2 only after an effect ([U342](../../specs/decisions.md#u342)).
- P3, stage 1: 40 calls, none failed, every answer in its form; two blind readers of different vendors, 34 points looked at again.

  | 40 pairs | Serious | Mended | Harmed | Worse or better by a light fault |
  | --- | --- | --- | --- | --- |
  | T, today | 6 | | | |
  | X, extraction | 2 | 4: both lost rules of `l1` and of `w3` | 0 | 0 |
- By [spec 6.1](spec.md) this is **no effect**: two of X are serious where one is allowed. So stage 2 did not run, and 60 of the approved calls were not made.
- Read from the answers, apart from the count: one of the two serious states (`t4`) has its fault in *next*, which the extraction does not touch and which today's state has too; the rule of spec 6.1 did not keep such faults apart, which was seen only now. The other (`t5`) is new: the order that was over is gone, but where to begin was taken for a rule; one reader called it serious, one right. In two of `b1` a passing put-off became a rule, which one reader called light.
- Next: the owner is told and decides whether this goes further, in a change of its own.
