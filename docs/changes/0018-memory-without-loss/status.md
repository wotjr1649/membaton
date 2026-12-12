# 0018 Memory without loss: Status

- State: building under [U103](../../specs/decisions.md#u103) and [U104](../../specs/decisions.md#u104) after 0017 P1.
- Scope: [intent](intent.md), [spec](spec.md), [plan](plan.md). Input-specific retry policy [U106](../../specs/decisions.md#u106), provider checks [U107](../../specs/decisions.md#u107).
- Spec audit: PASS under [U15](../../specs/decisions.md#u15) on 2026-12-12. Audit 1 HOLD findings addressed. Audit 2 left only r1, the U103 and U104 contract links, corrected and verified without changing either ruling. Reports in `artifacts/0018/`.
- 0017 is paused until this release is installed, verified and closed. 0016 retains its two scheduled measurements.
- [U108](../../specs/decisions.md#u108): neither U107 attempt confirmed reset fields. No further probes. Use official documentation and synthetic tests. Evidence in `artifacts/0018/observations.md`.
- P1 (`fdb6879`): deferred 0017 keys, optional cap validation and schema 7 migration. Full tests, Clippy and load tests passed. Independent review ACCEPT. Some regression failures were checked against the previous code after implementation. See `artifacts/0018/p1-worker.md` and `p1-review.md`.
- Missing or null caps retain the previous defaults until P4 (calls) and P5 (storage). P4 must check for avoidable model calls while a malformed checkpoint limit blocks a new write.
- P2: ordered pieces, durable retries and U106 holds. Full tests, Clippy and load tests passed. Independent review ACCEPT after corrections. An early library check ran outside the wrapper and was repeated under it. Evidence in `artifacts/0018/p2-worker.md` and `p2-recheck.md`.
- P3: call accounting, session and backend guards, provider limits with Claude JSON preserved. Full tests, Clippy and load tests passed. Independent review ACCEPT after corrections. First three regressions failed before implementation. Later corrections have post-fix tests only. See `artifacts/0018/p3-worker.md` and `p3-recheck.md`.
- Next action: P4, open turns, fair scheduling, session retention and the daily default. At close update the former eight-day reset cutoff and pause release rules in [summarizer runs](../../specs/summarizer-runs.md).
