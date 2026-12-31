# 0087 Release 0.33.0: Plan

Follow [process](../../specs/process.md); branch `0087-release`. One Cargo command at a time under `tether`; evidence in ignored `artifacts/0087/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | This spec, the notes, the script of the update check | Independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product file changes |
| P1 | Spec 1 to 5: the dependencies, commit A and its checks | All pass; review of spec 6 ACCEPT; pushed |
| P2 | Spec 7: the release | Audit workflow, hash, installer and attestation verified; the published files, the tag and both catalogs checked again; review of these results ACCEPT, before the PC is touched |
| P3 | Spec 8 and 9: the PC, then close | Review of the result on the PC and of the final state ACCEPT; status pushed |
