# 0034 Knowledge items: Plan

Follow [process](../../specs/process.md). Private evidence in ignored `artifacts/0034/`. Work on main. Every step ends with `cargo test` and `cargo clippy --all-targets` without warnings and an independent review ACCEPT; the table names what each adds.

| Step | Deliverable | Gate besides |
| --- | --- | --- |
| P0 | This intent, spec and plan, and [U246](../../specs/decisions.md#u246) in the knowledge contract | An independent [U15](../../specs/decisions.md#u15) audit PASS, recorded in [status](status.md); no cargo run |
| P1 | Spec 1 to 4 and the forget set, tombstones and restore of 6: schema 14, item writes, verification, lifetimes, anchors, `memory_get`, the CLI, tool texts (8) | E8 for items and E14 pass |
| P2 | Search words, several wordings, labels (5) and the fixture (10) | E1, E2 and E3 pass |
| P3 | `item_shown`, the start block and delta (5), consumption and `forget_gen` (6), the handoff document (7) | E4, E5, E6, E8 for entries and E13 pass |
| P4 | Doctor and settings (9), README, decisions; review of the whole change | The load tests |
| P5 | Host-check c8 for both hosts, since the tool schemas change; close: status, push | c8 passes; clean tree |

- P1 comes first because the others read its columns. The schema is complete in P1, and steps are pushed only from P4 on, so no pushed build has half of the rules.
- Before P3, step 6 of a write finds no `item_shown` row and keeps every unaware write aside; P3 fills the table and judges E13.
- E1 to E3 were tried on the T0 fixture with today's search functions before this plan was settled and lie inside their marks, so search needs no new structure.
- No paid run, no release and no upgrade of the owner's installation belong to this change.
