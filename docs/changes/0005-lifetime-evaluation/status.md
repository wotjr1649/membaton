# 0005 Lifetime and evaluation: Status

- State: open; intent, spec and plan revision 5 have audit PASS (cycle 1) and an adversarial review applied; L1 to L7b built and checked; release 0.3.0 published (L8, A 4f4be32, B c022844, marketplace updated; private evidence).
- Scope: [spec.md](spec.md) section 1. Built: the memory CLI (`decision add`, `list`, `forget [--purge]`, `restore`, `prune`, `retention apply`) through `/admin/memory/<op>`, the daemon's start and hourly prune and sweep tick, the preface and Codex `/hooks` wording, doctor's lines, and the search join fix found by the evaluation.
- Audit: cycle 1 pass 1 REVISE (10 major), pass 2 PASS (9 minor applied); adversarial review REVISE (3 major), its check PASS (8 minor applied).
- Checks: full `cargo test` (479 passed), clippy, the M3 load tests with the in-process tick runs (a tick loop and one realistic tick), the breakaway script (before L7b; L7b changed no start, hook CLI or relay code): all pass.
- Evaluations (spec 7): lifetime, expiry canary, purge with redaction off and on, Korean records without redaction: pass. Korean search: bigram recall@5 0.90 (criterion 0.85), so Lindera is not built; p95 at 10,000 rows 16 ms after the fix (target 50 ms; 7.3 s before). The fixtures' topics come from `git log` and decisions.md (`git log` alone gave 64 distinct ones).
- Hook latency beside a tick: one realistic tick (500 due rows), slowest prompt hook 54 to 208 ms in release; the earlier 4 to 5 s came from the slow searches.
- Release review: PASS with one minor (a failed file cleanup after a committed delete now reads as incomplete), applied before the release.
- Next action: the user's real-PC check (L8): `membaton update`, then `membaton list --all` (the seven forgotten rows become deletable about 6.5 days after their forget), `decision add`, `forget`, `restore` on a test topic, `membaton prune`, doctor; then L9 (closing).
