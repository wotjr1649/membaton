# 0067 Release 0.28.0: Plan

Follow [process](../../specs/process.md); branch `0067-release`. One Cargo command at a time under `tether`; evidence in ignored `artifacts/0067/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | This spec, the README, the notes, the script of the update check | Independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product file changes |
| P1 | Spec 1 to 6: the dependency commit, commit A and their checks | All pass; review of spec 7 ACCEPT; pushed |
| P2 | Spec 8: the release | Audit workflow, hash, installer and attestation verified; the published files, the tag and both catalogs checked again; review of these results ACCEPT, before the PC is touched |
| P3 | Spec 9 and 10: the PC, then close | Review of the result on the PC and of the final state ACCEPT; status pushed |
