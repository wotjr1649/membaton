# 0089 The rest of T4: Status

- State: **open**, 2027-01-01, on the owner's order ([U357](../../specs/decisions.md#u357)), after 0088 was closed and told. See the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the owner chose that the checkpoints are deleted at the update ([U371](../../specs/decisions.md#u371)), and that 0088 is released together with this change.
- Spec audit: HOLD at 3852776 with one major finding (the tests of the older schema steps would have lost their assertions) and eleven minor; all taken.
- The spec audit is **PASS** at f13bd35 in its second round; its two minor findings were taken after it.
- P1 (schema 21, the load tests' speed): step review **ACCEPT** at 86d4533 with five minor points and a nit, all on tests; they are taken in P2.
- P2 (tools, command line, the code that goes) is built. The tools' catalog falls from 1,335 to 1,268 estimated tokens. Two tests of the summarizer's input fail on the first day of each month, on any code: they gave a session the start `@1`, which git reads as that day; the tests are mended.
- P2: step review **ACCEPT** at 3b327f0 with one minor point and six nits, taken in P3 but for the list's cost of a kind that is gone, which is that of any kind without rows.
- P3: the contracts and the README are at schema 21, the points of P2's review taken.
- Checks: final review **ACCEPT** at 61d36f8, its six points taken after it. The whole `cargo test` passed. Load tests: 16 of 17 passed; memory off of 1,000 items was over its bound of 1 s once. It was not run again to pass (spec 6), and the owner is told the time. Measured apart in 48 runs it was always inside the bound, no slower than the code before 0088, also beside a busy processor: it is not this change, and the cause of the one slow run is not found.
- P4: the harness of E11 is brought up to today's build, review **ACCEPT** at c4a08ba; its two minor points are taken (the cap is 200 calls for both runs, so that a missed state can be repeated; the start scripts want a clean tree). Its self-checks pass, and both summarizers ran through with a stand-in.
- Next: the owner's approval of the two paid runs of E11, then their verdict. Nothing is released.
