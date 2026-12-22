# 0035 Release 0.18.0: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`; tests use `MEMBATON_TEST_HOME` and their own port; evidence in ignored `artifacts/0035/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | This spec; the owner's approval (version, host-check p8, publication, local upgrade) | Approval and independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product file changes |
| P1 | Spec 4's read-only look at the owner's database, first; spec 1, 2 and 4: dependencies, API level, the 13 to 14 tests; the p8 script of spec 3 | The look finds nothing; checks of spec 1; step review ACCEPT; pushed; `audit.yml` passes |
| P2 | Spec 3: host-check p8 | `p8.json` with its three passes true, reviewed with any fix it needed; otherwise the release holds |
| P3 | Spec 5 and 6: commit A and the release notes | `release.py --check`, `cargo test`, clippy; review of the step and of the whole change ACCEPT; pushed |
| P4 | Spec 7 and 8: release and local upgrade | Hash, installer and attestation verified; doctor |
| P5 | Spec 9: close | Status pushed |
