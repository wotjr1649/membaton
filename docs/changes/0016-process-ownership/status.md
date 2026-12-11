# 0016 Process and resource ownership: Status

- State: building (opened 2026-12-11 by U93's handoff to this session).
- Scope: [intent.md](intent.md), [spec.md](spec.md), [plan.md](plan.md).
- Re-check on 0.9.0 (private `artifacts/0016/`): of 51 audit ids, 12 fixed by 0013 or 0014, 15 in the draft (all still present), 17 in the P0 list, 7 with other owners or not defects.
- P0 ([U97](../../specs/decisions.md#u97)): every drafted default holds: D1 U93's items plus P0 rows 1 to 11; D2 an unanswering old daemon with the installed image is ended; D3 proxy variables from the starting process, to summarizer children only; D4 no handoff evaluation.
- Spec audits (Codex, private `artifacts/0016/audit-N.md`): 1 HOLD 9 major, 3 minor; 2 HOLD 4 major, 3 minor; 3 HOLD 3 major, 2 minor; 4 HOLD 2 major, 2 minor; 5 no major, 2 minor; 6 (the two minors checked) PASS. Each folded in within U97. Main design outcomes: suspended start into a job before the child runs, two job kinds, one 5-s shutdown deadline and process-handle waits, the daemon taking its lock first and recording its own start, the relay's busy answer, writer thread and transport end instead of back-pressure, `wait_ms` for `summarizer test`, the breakaway script's own folders and recorded identities.
- Carried: the first scheduled `audit.yml` run (2026-12-14); 0014 spec 11 items 2 and 3 (2026-12-17 or later); 0012's P10 and close beside this change (2026-12-24 or 20 checkpoints).
- Spec audit: PASS (audit 6, 2026-12-11); product code may start.
- Built P1 (breakaway script with recorded identities; the runner with suspended start into a job; git, netsh, update-path curl and host commands on it; git output cap and incomplete facts): Codex review CHANGES (2 major, 1 minor), then CHANGES (1 major, a pid-reuse race), then ACCEPT; tests 697 pass, clippy clean, breakaway 39 of 39, Codex c8 pass, load tests 10 pass. Open: a one-off summarizer test failure under a loaded full run (6 tests once, then clean in 7 runs), cause unknown.
- Next action: P2 (backends on the runner, the daemon's job, spawn errors, proxy).
