# 0074 Seven more defects of the summarizer: Status

- State: open, P1. Opened on 2026-12-30 on the owner's word ([U339](../../specs/decisions.md#u339)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: spec audit PASS at `496fad7` (audit 1 held `a884147`: a stop after a call that the shutdown ended, and two contract lines that the spec did not name).
- P1: the tests of spec 8 were seen to fail on the code of before for the reasons given there, but for the guards; the seven corrections and the contracts are written. Review 1 rejected `563dd7d`: a refusal that was saved again counted as a run of the check. That and its three minor findings are corrected, the two in the code with tests that failed first; affected tests and Clippy pass.
- Next: review 2, then P2.
