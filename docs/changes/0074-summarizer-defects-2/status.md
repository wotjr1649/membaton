# 0074 Seven more defects of the summarizer: Status

- State: **closed** on 2026-12-30, on main with the final review ACCEPT; not released. Opened on 2026-12-30 on the owner's word ([U339](../../specs/decisions.md#u339)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: spec audit PASS at `496fad7` (audit 1 held `a884147`: a stop after a call that the shutdown ended, and two contract lines that the spec did not name).
- P1: the tests of spec 8 were seen to fail on the code of before for the reasons given there, but for the guards; the seven corrections and the contracts are written. Review 1 rejected `563dd7d` (a refusal that was saved again counted as a run of the check); review 2 ACCEPT at `e413f79`.
- P2: the whole `cargo test`, the doc tests, `cargo clippy --all-targets` and the load tests passed once on `e413f79`.
- Next: a release is asked for apart. The trial of a rule extraction of its own ([U340](../../specs/decisions.md#u340)) is the next change.
