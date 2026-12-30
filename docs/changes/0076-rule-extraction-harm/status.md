# 0076 Whether the rule extraction does harm: Status

- State: **closed** on 2026-12-30: **harm**; final review ACCEPT. Opened on 2026-12-30 on the owner's word ([U343](../../specs/decisions.md#u343)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- What stays: the summarizer as it is, and with Luna the known limit that a rule inside a finished request is lost now and then ([U320](../../specs/decisions.md#u320)). The extraction is not built. No product code was written; script and answers lie in ignored `artifacts/0076/`.
- P0: audit of spec and script PASS at `4701e66` after one HOLD (a fault that X alone had outside the agreed entries was thrown away).
- P1: 48 calls, none failed, every answer in its form; two blind readers of different vendors, 39 points looked at again, of which 4 were settled by it.

  | 48 pairs, agreed entries | Serious | Harmed | Mended | Worse by a light fault |
  | --- | --- | --- | --- | --- |
  | T, today | 1 | | | |
  | X, extraction | 7 | 6 | 0 | 2 |
- By [spec 4](spec.md) this is **harm**: 7 of X are serious where one is allowed.
- Read from the answers: in three of four runs of `n6` a trial that the agent had made and taken back stands as a rule to follow, since the extraction called the request still open; in three of `t1` "not today" stands as a rule without its day (in one of them T is serious too). The sixth harmed run, `n5`, is a difference of the reading alone: the text that was called wrong stands in both states. Without it the result is the same.
- With [0075](../0075-rule-extraction-trial/status.md): a call that looks for rules finds those that were lost, and makes rules of passing words and of what was given up. The twelve cases were right with today's way, so stage 1 could not show this.
- Next: the owner is told. The new design of limits and switching ([U341](../../specs/decisions.md#u341)) is the next change.
