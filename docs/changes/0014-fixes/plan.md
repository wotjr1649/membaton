# 0014 Fixes: Plan

- Status: not started; P0 (spec audit) is next. Built on `main`; local commits only until the user asks for a release.
- Each step changes the spec first when a contract moves, then the code (a test that reproduces the defect before the fix), then its checks, then a Codex code review of the step's diff until ACCEPT (as in 0012). Private evidence goes to git-ignored `artifacts/0014/`; host, tool and crate versions are written only there. Proven contracts move into [docs/specs/](../../specs/) at P10 as spec section 11 lists.
- Long runs go through `jobrun` (the load tests with `--timeout 3600`), except the breakaway script, host-check c8 and the spikes, which need a plain terminal whose job allows breakaway (U24).

| Step | Work | Check |
| --- | --- | --- |
| P0 | Codex audit of [spec.md](spec.md) and this plan to PASS (U15, U66); the user confirms or changes the defaults of spec 10 and places the items [intent.md](intent.md) leaves open. No product code before PASS | `status.md` records audit PASS and the defaults' outcome |
| P1 | Scope (spec 2): three outcomes of `Git::locate`, no fallback or cache without an answer (`src/scope.rs`), the registration log line | `tests/scope.rs` as spec 2; `jobrun --timeout 3600 -- cargo test`, `cargo clippy --all-targets` without warnings; the load tests |
| P2 | `event_id` (spec 3): the redaction check in the shared check, digest tombstone keys, the one-time fix-up with its `meta` key and WAL checkpoint (`src/policy.rs`, `src/core.rs` or `src/db.rs`) | Spec 3's tests, the `.db` and `-wal` byte search printing only hit counts; full tests, clippy; the load tests |
| P3 | Summarizer (spec 4, 5): the shared path form and its start-time update; the unfinished-line rule (`src/delivery.rs`, `src/summarizer/`) | `tests/summarizer.rs` as spec 4 and 5; full tests, clippy; the load tests |
| P4 | Delivery (spec 6.1, 6.2): the legacy Codex shape; `abandoned` in the scheduler; doctor's line and warning (`src/delivery.rs`, `src/doctor.rs`) | `tests/delivery.rs`, `tests/doctor.rs` as spec 6; full tests, clippy; the load tests |
| P5 | Subagent hooks (spec 6.3) in `src/hookcli.rs` | `tests/hookcli.rs` as spec 6.3; full tests, clippy; `python -I scripts/run_breakaway_tests.py` and host-check set c8 for both hosts outside `jobrun`; `compact_spike.py` S1 to S4 and S6 in a terminal where Claude Code is logged in (the user or a herdr pane), test homes only, removed afterwards |
| P6 | Memory language (spec 7): the locale read and `MEMBATON_TEST_LOCALE`, the script check, the MCP rejections and descriptions, the instruction item and the corrective call; the `Win32_Globalization` feature (`Cargo.toml`, `src/mcp.rs`, `src/policy.rs`, `src/summarizer/`) | Spec 7's tests; full tests, clippy; the load tests |
| P7 | Whole-change review and checks: a Codex code review of P1 to P6 together; full tests, clippy, the load tests, the breakaway tests and c8 for both hosts once more on the final tree | All pass; Codex ACCEPT; times and outcomes in private evidence, a summary in `status.md` |
| P8 | Release only after the user says so (version, notes, the process of 0010 C7); the user runs `membaton update`; the real PC read only: `update`'s summary, `membaton doctor` | Doctor shows the new version and the `delivery` line with `abandoned`; summary in `status.md` |
| P9 | Handoff evaluation rerun (spec 9 item 4): `spikes/eval` with U87's settings on the released build, both directions, criteria declared in private evidence before the run | Leakage, acted-on, secret and memory-language counts at 0, `on` success within spec 9's bound; results private, summary in `status.md` |
| P10 | Measurement and close: spec 9 items 1 to 3 at 7 days after the update, item 5 when the run exists; contracts moved (spec 11); P0's decisions into `decisions.md`; the summary-quality change (U89) as the next action | `status.md` with the measured outcome and the next action |

- No memory body is read for acceptance or measurement; queries print ids, states and counts.
- A release that fails a P9 criterion goes back to the user before P10, with the failing counts.
