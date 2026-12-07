# 0004 Delivery guarantee: Plan

- Status: revision 1, for audit cycle 1; under U49 its code follows audit PASS.

| Step | Work | Check |
| --- | --- | --- |
| E1 | Schema 3 and the ledger (spec 2): `src/db.rs`, a new `src/delivery.rs` | `tests/delivery.rs`: migration from 2 with backup; rows for served answers, the empty start row, 7-day delete |
| E2 | The record readers (spec 1) on fixed lines of both hosts' shapes and look-alikes (a tool result, the model's text, a developer message without hook provenance) | Unit tests in `tests/delivery.rs` |
| E3 | Check after Stop, send again, the late start injection, the notice (spec 3), in `src/core.rs`, `src/inject.rs`, `src/hookcli.rs` | `tests/delivery.rs` with written transcripts: delivered, missed then resent then delivered, missed twice then lost and shown once, unverifiable, the limit keeping the delta back |
| E4 | Doctor's delivery line (spec 3); Codex's shared app-server (spec 5) in `src/hookcli.rs` and `src/proc.rs` | `tests/doctor.rs`; a unit test of the path rule |
| E5 | Full `cargo test`, clippy, M3 load tests (`jobrun --timeout 3600 -- cargo test --test concurrency -- --ignored`) | All pass |
| E6 | User reruns from a normal terminal: the breakaway script, c8 on both hosts | Pass, in private evidence |
| E7 | The repetition gate (spec 6) | 240 sessions, no failure |
| E8 | Closing: contracts into `docs/specs/` (injection.md, hosts.md, scope-session.md, summarizer-runs.md, storage.md), decisions | Links checked |

## Risks

- Host record shapes are not stable interfaces: a host update can turn every check into `lost` notices until the readers follow (spec 1); the gate reruns after host updates.
- The 2 s wait after Stop is a reading that both hosts have written the turn's input records by then; a late write shows as `missed` and a duplicate, not a loss.
- Driving the TUIs through herdr may need adjustment per host version; the gate's oracle stays the host record.
