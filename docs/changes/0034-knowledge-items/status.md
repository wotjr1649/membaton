# 0034 Knowledge items: Status

- State: closed on 2026-12-23; opened on 2026-12-22 on the owner's word: stage T1 of [0032](../0032-general-memory/plan.md#stages-after-this-change); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0 done: the independent [U15](../../specs/decisions.md#u15) audit gave PASS in its second round (no major defect, eight minor ones, all corrected before this line). The owner ruled on three points, recorded as [U246](../../specs/decisions.md#u246).
- P1 done: the store, writes, verification, anchors and forgetting; step review ACCEPT (two minor findings, corrected).
- P2 done: several wordings, result labels and the search fixture; step review ACCEPT (four minor findings, settled). E1 and E2 pass, also among 4,000 further records. The first latency run of E3 missed its mark narrowly, so the page cache of the daemon's connection was raised in P3.
- P3 done: what a session is given, forgetting's reach and the expiry and links of each handoff entry; step review ACCEPT (six minor findings, corrected). E4, E5, E6, E8 and E13 pass.
- P4 done: doctor, the settings' meaning, the load tests, README and the contracts; review of the whole change ACCEPT in its second round (the first found one major defect, a restore beside a row stored aside, corrected with ten minor ones).
- P5 done on the final tree: `cargo test` and `cargo clippy --all-targets` without warnings, 17 of 17 load tests, host-check c8 for both hosts, and the latency mark of E3 on an otherwise idle machine, well inside it. Pushed to main.
- Not released: installed copies keep schema 13 and the old memory until the next release.
- Next: a release or stage T2 of [0032's plan](../0032-general-memory/plan.md#stages-after-this-change), when the owner opens it.
