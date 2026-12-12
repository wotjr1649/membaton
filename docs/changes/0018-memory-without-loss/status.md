# 0018 Memory without loss: Status

- State: building under [U103](../../specs/decisions.md#u103) and [U104](../../specs/decisions.md#u104) after 0017 P1.
- Scope: [intent](intent.md), [spec](spec.md), [plan](plan.md). Input-specific retry policy [U106](../../specs/decisions.md#u106), provider checks [U107](../../specs/decisions.md#u107).
- Spec audit: PASS under [U15](../../specs/decisions.md#u15) on 2026-12-12. Audit 1 HOLD findings addressed. Audit 2 left only r1, the U103 and U104 contract links, corrected and verified without changing either ruling. Reports in `artifacts/0018/`.
- 0017 is paused until this release is installed, verified and closed. 0016 retains its two scheduled measurements.
- U107 observations: neither attempt confirmed reset fields. Evidence in `artifacts/0018/observations.md`.
- Next action: P1, the 0017 release boundary, settings and schema 7 migration.
