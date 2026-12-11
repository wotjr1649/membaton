# 0016 Process and resource ownership: Status

- State: drafting (opened 2026-12-11 by U93's handoff to this session).
- Scope: [intent.md](intent.md), [spec.md](spec.md), [plan.md](plan.md).
- Re-check on 0.9.0 (private `artifacts/0016/`): of 51 audit ids, 12 fixed by 0013 or 0014, 15 in the draft (all still present), 17 in the P0 list, 7 with other owners or not defects.
- P0 ([U97](../../specs/decisions.md#u97)): every drafted default holds: D1 U93's items plus P0 rows 1 to 11; D2 an unanswering old daemon with the installed image is ended; D3 proxy variables from the starting process, to summarizer children only; D4 no handoff evaluation.
- Spec audit 1 (Codex): HOLD, 9 major and 3 minor (private `artifacts/0016/audit-1.md`), all folded in within U97: jobs joined before the child runs (suspended start), two job kinds, one shutdown deadline with process-handle waits, a start reservation within one hook budget, the relay's busy answer instead of back-pressure, the test's lock budget, scope cache pruning, the update-path curl calls, the breakaway script's cleanup, output completeness, contract list and doctor wording.
- Carried: the first scheduled `audit.yml` run (2026-12-14); 0014 spec 11 items 2 and 3 (2026-12-17 or later); 0012's P10 and close beside this change (2026-12-24 or 20 checkpoints).
- Spec audit 2 (Codex): HOLD, 4 major and 3 minor (private `artifacts/0016/audit-2.md`), folded in: the breakaway script's own target folder, job and run folder as the only cleanup evidence; the daemon takes its lock first and `ensure` replaces only a stuck reservation; a stdout writer thread and an in-flight map apart from it; the test request carries the CLI's wait; `ChildExt`'s thread handle; only host and `gh` commands keep helpers.
- Spec audit 3 (Codex): HOLD, 3 major and 2 minor (private `artifacts/0016/audit-3.md`), folded in: no start reservation; the daemon records its own start once it holds the lock; a writer blocked 60 s ends the relay instead of dropping answers; `wait_ms` with a version check both ways; breakaway helpers collected by parent; early-failure tests.
- Next action: spec audit 4.
