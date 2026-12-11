# 0016 Process and resource ownership: Plan

- Status: drafting; P0 decided (U97); no product code before the spec audit PASS is recorded in [status.md](status.md) (U15).
- Each step changes the spec first when a contract moves, then the code (a failing test first), then its checks, then a Codex review of the step's diff until ACCEPT; pushed to main when checks and review pass ([U94](../../specs/decisions.md#u94)). Private evidence goes to git-ignored `artifacts/0016/`; host, tool and crate versions only there. Proven contracts move into [docs/specs/](../../specs/) at P9 as spec section 13 lists.
- "Full checks": `jobrun --timeout 3600 -- cargo test` and `cargo clippy --all-targets` without warnings; never two `cargo test` at once. "Start checks": `python -I scripts/run_breakaway_tests.py` and host-check set c8 for both hosts, from a plain terminal that allows breakaway, not under `jobrun` (U24); Claude's c8 runs `spikes/host-check/claude-check.ps1` where Claude Code is logged in. "Load tests": `jobrun --timeout 3600 -- cargo test --test concurrency -- --ignored`.
- Tests use `MEMBATON_TEST_HOME` and a free `daemon.port`; child-process tests use synthetic commands (a `cmd.exe` or PowerShell script that starts a sleeping grandchild) and a test-only git alias in a temporary repository and global config; no host or paid call.

| Step | Work | Check |
| --- | --- | --- |
| P0 | Rulings recorded as U97 (spec 12); Codex audit of [spec.md](spec.md) and this plan to PASS | `status.md` records PASS |
| P1 | The breakaway script (row 11) first, since every later start check relies on it; then the runner (spec 3) in `src/proc.rs` with both job kinds; git, `netsh`, the exe version check and the three update-path curl calls moved onto it; git's output cap and whole-record parsing (row 4) | Script timeout test with a synthetic hanging binary; runner tests of spec 11; full checks, start checks (`upgrade.rs`, `setup.rs`) |
| P2 | Backends on the runner; the daemon-wide job; spawn errors and proxy variables (spec 5); setup's and `update`'s host and `gh` commands on the runner | Backend kill tests for `claude`, `curl` and the app-server with synthetic executables; job ends a child when the daemon is killed; proxy reaches backends only; full checks, start checks |
| P3 | Shutdown order and deadline (spec 4), the summarizer stop flag, handoff, rollback and uninstall waiting on the process handle; rows 5, 6, 8 (same loop) | Shutdown tests of spec 11; full checks, load tests, start checks |
| P4 | Start path (spec 6): one budget, probe windows, the start reservation; rows 1 and 2 | The `#[ignore]`d start tests of spec 11; full checks, start checks |
| P5 | Handoff and the old image (spec 7); row 3 | Silent old daemon (both image cases), `wait_started` pid, own image gone after exit, doctor's classes; full checks, start checks |
| P6 | Relay (spec 8) | Busy answer, idle cap, cancellation and EOF tests; full checks, start checks |
| P7 | P0 rows no step above holds (7, 9, 10) | Their tests; full checks, load tests |
| P8 | Whole-change Codex review to ACCEPT; then the release when the user says so ([distribution.md](../../specs/distribution.md), Release); the user's `membaton update` and doctor read (leftovers line after the update) | Review report; CI release build; doctor |
| P9 | Carried measurements (spec 10) when due; contracts moved (spec 13), rulings in `decisions.md`, State closed with the next action (freshness, 0017; ask before starting it) | `status.md` |
