# 0034 Knowledge items: Status

- State: open since 2026-12-22, on the owner's word: stage T1 of [0032](../0032-general-memory/plan.md#stages-after-this-change); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0 done: the independent [U15](../../specs/decisions.md#u15) audit gave PASS in its second round (no major defect, eight minor ones, all corrected before this line). The owner ruled on three points, recorded as [U246](../../specs/decisions.md#u246).
- P1 done: the store, writes, verification, anchors and forgetting; step review ACCEPT (two minor findings, corrected). Not pushed: steps are pushed from P4 on.
- P2 built: several wordings, result labels and the search fixture; step review ACCEPT (four minor findings, settled). E1 and E2 pass, also among 4,000 further records.
- P3 built: what a session is given, forgetting's reach and the expiry and links of each handoff entry; step review ACCEPT (six minor findings, corrected). E4, E5, E6, E8 and E13 pass.
- Open before P4 closes: the latency mark of E3, which the P2 code missed narrowly; the page cache of the daemon's connection was raised for it and it is measured again on an idle machine. Also open: one full test run without load from other work.
- Next: P4, doctor, settings, load tests, README and the review of the whole change.
