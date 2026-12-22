# 0034 Knowledge items: Status

- State: open since 2026-12-22, on the owner's word: stage T1 of [0032](../0032-general-memory/plan.md#stages-after-this-change); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0 done: the independent [U15](../../specs/decisions.md#u15) audit gave PASS in its second round (no major defect, eight minor ones, all corrected before this line). The owner ruled on three points, recorded as [U246](../../specs/decisions.md#u246).
- P1 done: the store, writes, verification, anchors and forgetting; step review ACCEPT (two minor findings, corrected). Not pushed: steps are pushed from P4 on.
- P2 built: several wordings, result labels and the search fixture; step review ACCEPT (four minor findings, settled). E1 and E2 pass, also among 4,000 further records.
- P3 built: what a session is given, forgetting's reach and the expiry and links of each handoff entry; step review ACCEPT (six minor findings, corrected). E4, E5, E6, E8 and E13 pass.
- P4 built: doctor, the settings' meaning, the load tests, README and the contracts; review of the whole change ACCEPT in its second round (the first found one major defect, a restore beside a row stored aside, corrected with ten minor ones). All load tests pass on the final tree.
- P5 in part: host-check c8 passes for both hosts on the final tree.
- Open: the latency mark of E3, which the P2 code missed narrowly; the page cache of the daemon's connection was raised for it, and it is measured again when the machine is idle. The push and the close wait for it.
- Next: the E3 verdict, then push and close.
