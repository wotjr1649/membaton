# 0004 Delivery guarantee: Plan

- Status: closed; E1 to E8 done ([status.md](status.md)). Spec revision 3 has audit PASS.

| Step | Work | Check |
| --- | --- | --- |
| E1 | Schema 3 and the ledger (spec 2): `src/db.rs`, a new `src/delivery.rs` | `tests/delivery.rs`: migration from 2 with backup and `start_served = 1`; rows for served answers; `due_ms`; deletion under the prune holds |
| E2 | The record readers (spec 1) on fixed lines of both hosts' shapes and look-alikes (a tool result, the model's text, a developer message without hook provenance, an opening tag without its closing tag) | Unit tests in `tests/delivery.rs` |
| E3 | Check (after Stop, stand-in Stop, scheduler), send again rendered from live memory, the late start injection, the notice and its ack (spec 3), in `src/core.rs`, `src/inject.rs`, `src/hookcli.rs`, `src/summarizer/mod.rs`; the debug-only `test-drop` file | `tests/delivery.rs` with written transcripts: delivered, missed then resent then delivered, missed twice then lost and shown only after the ack, forgotten items withdrawn, unverifiable and missing file, unchecked after 24 h, the limit keeping a resend or the delta back |
| E4 | Doctor's delivery lines (spec 3); Codex's shared app-server and the long-idle stand-in Stop (spec 5) in `src/hookcli.rs`, `src/proc.rs`, `src/summarizer/mod.rs` | `tests/doctor.rs`; a unit test of the path rule and of clearing a stored daemon pid; a summarizer test of the 12× idle stand-in |
| E5 | Full `cargo test`, clippy, M3 load tests (`jobrun --timeout 3600 -- cargo test --test concurrency -- --ignored`) | All pass |
| E6 | User reruns from a normal terminal: the breakaway script, c8 on both hosts | Pass, in private evidence |
| E7 | The repetition gate (spec 6) | 240 sessions and 14 forced-loss sessions, no failure |
| E8 | Closing: contracts into `docs/specs/` (injection.md, hosts.md, scope-session.md, summarizer-runs.md, storage.md), decisions | Links checked |

## Risks

- Host record shapes are not stable interfaces: a host update can turn every check into `lost` notices until the readers follow (spec 1); the gate reruns after host updates.
- The 2 s wait after Stop is a reading that both hosts have written the turn's input records by then; a late write shows as `missed` and a duplicate, not a loss.
- A compact or resume session-start hook that never reaches the daemon leaves no row and no late start (the session already has `start_served`); the start-failure notice of 0001 is its only trace.
- Driving the TUIs through herdr may need adjustment per host version; the gate's oracle stays the host record.
