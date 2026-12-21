# 0031 Release 0.17.0: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`; tests use `MEMBATON_TEST_HOME` and their own port; evidence in ignored `artifacts/0031/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | This spec; the owner's approval (version, host-check p8) | Approval and independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product file changes |
| P1 | Spec 1 and 2: dependencies, API level | Checks of spec 1; step review ACCEPT; pushed |
| P2 | Spec 3: host-check p8, if approved | `p8.json` with its three passes true, reviewed; otherwise the release holds |
| P3 | Spec 4: commit A | `release.py --check`, `cargo test`, clippy; step review ACCEPT; pushed |
| P4 | Spec 5: release and local upgrade | Only on the owner's word; hash, installer and attestation verified; doctor |
| P5 | Spec 6: close | Status pushed |
