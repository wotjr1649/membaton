# 0029 No seed: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec and this plan; owner approval; independent audit; adversarial review | Owner approval and audit PASS recorded in [status](status.md) before product code |
| P1 | Spec 1 to 6 in code, tests, contracts, README, host-check p8 and decisions; the pre-review checks of spec 7 | Step review ACCEPT, which also covers the whole change (one step) |
| P2 | The integration checks of spec 7 on the final state | Checks pass, then a normal push and the close |

No release. At the close, `status.md` names the next action: the paid re-evaluation change ([U235](../../specs/decisions.md#u235), reordered by U236 once P1 records it).
