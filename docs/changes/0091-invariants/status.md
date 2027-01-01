# 0091 Four rules, shown: Status

- State: **open**, 2027-01-01, the next in the owner's order ([U357](../../specs/decisions.md#u357)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: a design advice found two defects in the handling of turns by reading, both in spec 5, and a sentence of storage that its own table contradicts. The spec audit is **PASS** at fba81aa in its third round; its last two wordings are in.
- P1: the clock is an argument of every entry point that a rule touches, and the two defects are corrected with what their reviews added (a unit whose work moves during a call; the last eight Stops without a row). Review ACCEPT at 8295010 in its second round.
- P2, a defect that the test missed until its review, corrected here (spec 5.3): a next prompt and a start after `/clear` closed the turn before them no earlier than its capture, against [summarizer-runs](../../specs/summarizer-runs.md#paths-and-closure), which stamps such a close with `:now`. After the clock had gone back, that turn stayed among the recent turns and was kept by retention longer than the contract says.
- P3, faults put in on purpose: fault 14 (an id of another project) and fault 35 (the expiry of a document) change nothing that a rule speaks of, each behind a second guard. With 14 the chain of an id is read within the project by the view and by a forget; with 35 the session's line changes from expired to absent, no content.
- Next: P2, the test.
