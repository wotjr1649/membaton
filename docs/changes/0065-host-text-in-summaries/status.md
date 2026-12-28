# 0065 Host text in summaries: Status

- State: **open** since 2026-12-28, on the owner's word ([U313](../../specs/decisions.md#u313)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the free investigation is done; its counts and notes are private evidence. The owner chose the structure of instruction and input, the limits in tokens, the open effort and the API backends without a real call ([U314](../../specs/decisions.md#u314)), and the paid measurement, Luna at `low` first ([U315](../../specs/decisions.md#u315), [U316](../../specs/decisions.md#u316)).
- Audits 1 to 4 by one auditor; the owner then gave audits and reviews to another reviewer, whose word alone counts here.
- Audit 5, by that reviewer, of the whole spec: HOLD, 2 P2 and 12 P3; corrected, one of them by the owner's word ([U317](../../specs/decisions.md#u317)).
- Audit 6: HOLD, 2 P2 and 3 P3; corrected, with one output limit for every backend on the owner's word ([U318](../../specs/decisions.md#u318)).
- Audit 7: **PASS** at bb3c598 ([U15](../../specs/decisions.md#u15)); its one P3, a wording, is corrected.
- P1: review ACCEPT at b00e87e; its three P3 are corrected and are reviewed with P2.
- P2: review ACCEPT at 65ee480, after a HOLD at aa517a9 with 1 P2 and 2 P3. Arm A is that build.
- P3: the constants of the estimate are fitted (audit 8 PASS at e19c26c); review of the build ACCEPT at 5b97bce, after a HOLD at 66ad4c0 with 2 P2 and 5 P3; its last P3, two wordings of the examples, are corrected.
- P4: the harness and the private measurement scripts ACCEPT at 5b97bce, after a HOLD with 1 P2 and 5 P3. Stage 1 is run and read: Luna and Haiku at `low` out by the first mark (9 and 3 of 40, today's instruction with Luna at `medium` 4). The owner then set grades of faults ([U319](../../specs/decisions.md#u319)). Stage 2 is run and read, 376 calls in all. Faulty runs of 100 by both readers, whatever the fault: today's instruction with Luna at `medium` 13, the new one with it 11, with Haiku at `low` 6. By grades, serious and light: 7 and 8; 5 and 7, **missed**, not clearly worse than today's; Haiku 1 and 6 (by the higher grade 2 and 5), **met**. Luna at `low` had 7 serious of 40. The owner ends 0065 with this structure and without the split ([U320](../../specs/decisions.md#u320)).
- P5: next the whole `cargo test`, the load, breakaway and c8 checks once each, then the final review.
