# 0045 Handoff evaluation after 0044: Status

- State: open; opened on 2026-12-25 under [U264](../../specs/decisions.md#u264), after 0044 was closed ([U270](../../specs/decisions.md#u270)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0 done: the independent [U15](../../specs/decisions.md#u15) spec audit is PASS in its third round; the findings of the first two are taken into the spec.
- P1 done: the harness step of spec 2; its self-checks and the launcher's self-test pass, and its review is ACCEPT.
- P2 done: every check of spec 7 passes on the measured build; one check of the launcher's self-test failed in two of seven runs, for a cause in the self-test itself (the child took longer to start than that check's own bound), which is written into the declaration. The declaration is reviewed: ACCEPT, and its hash is recorded.
- P3, first attempt: stopped in its first repetition by a new warning of Codex on stderr, a host's cause by spec 5.1; nothing of it is scored. The harness now gives the effort by Codex's own option; the fix is reviewed: ACCEPT. The run's own build had changed the measured exe's hash, from the same source, so the owner was asked, as declared, and chose the rerun of the whole run. The checks pass again; the declaration has an amendment, reviewed: ACCEPT, with a new hash.
- P3, the rerun: stopped at 08:03 KST in claude-codex's last repetition, after its scored cells, by an unknown line of Codex on stderr in a turn that had ended properly; codex-claude did not run, so no direction has a verdict and no score was opened. The owner approved a further run of all 32 repetitions ([U271](../../specs/decisions.md#u271)). Spec 2.9 and 5.5 are added (audit PASS in their second round) and built in the harness (review ACCEPT in its second round).
- The checks pass on the new harness; the second amendment of the declaration is reviewed: ACCEPT, with a new hash.
- Next: the further run, then P4.
