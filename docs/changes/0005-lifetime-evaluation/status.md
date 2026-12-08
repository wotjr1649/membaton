# 0005 Lifetime and evaluation: Status

- State: open; intent, spec and plan revision 5 have audit PASS (cycle 1) and an adversarial review applied; L1 to L7 built and checked. Not released.
- Scope: [spec.md](spec.md) section 1. Built: the memory CLI (`decision add`, `list`, `forget [--purge]`, `restore`, `prune`, `retention apply`) through `/admin/memory/<op>`, the daemon's start and hourly prune and sweep tick, the preface and Codex `/hooks` wording, doctor's lines.
- Audit: cycle 1 pass 1 REVISE (10 major), pass 2 PASS (9 minor applied); adversarial review REVISE (3 major), its check PASS (8 minor applied).
- Checks: full `cargo test` (478 passed), clippy, the M3 load tests with the new in-process tick run, the breakaway script (Korean measurement now excluded from it, like the load tests): all pass.
- Evaluations (spec 7): lifetime, expiry canary, purge with redaction off and on, Korean records without redaction: pass. Korean search: bigram recall@5 0.90 (criterion 0.85), so Lindera is not built. The fixtures' topics come from `git log` and decisions.md (`git log` alone gave 64 distinct ones).
- Found: (1) search latency at 10,000 rows p95 about 7.3 s against the 50 ms target (recorded, as spec 7 says; the search code predates 0005). (2) Under the load run's extreme tick (rows due every 20 ms) the slowest hook was 3.9 to 5.1 s, against about 0.7 s without the tick; an hourly tick on a real database deletes far fewer rows.
- Open questions for the user: whether to fix (1) and (2) before the release; the release itself (L8).
- Next action: the user decides on the findings and the release; then L8 (release, real-PC check) and L9 (closing).
