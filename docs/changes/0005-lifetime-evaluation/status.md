# 0005 Lifetime and evaluation: Status

- State: open; intent, spec and plan revision 5 have audit PASS; implementation started at the user's request after an adversarial review.
- Scope: [spec.md](spec.md) section 1 lists what 0005 builds, drops and defers, with reasons. Core: the memory CLI (`decision add`, `list`, `forget [--purge]`, `restore`, `prune`, `retention apply`) through new admin routes, the daemon's hourly prune and sweep tick, the preface and Codex `/hooks` wording fixes, and the evaluations with criteria declared before measurement.
- Audit cycle 1: pass 1 REVISE from both reviewers (facts: 4 major, 7 minor; scope and security: 6 major, 8 minor; no blocker), applied in revision 2; pass 2 PASS with 9 minor corrections, applied in revision 3.
- Adversarial review before implementation: REVISE (3 major: settings changed without a restart, topic secrets in tombstones, the Korean verdict's confounds; 7 minor), applied in revision 4; its check PASS with 8 minor corrections, applied in revision 5.
- Open questions for the user: none. Lindera goes to the user only if recall@5, counting lexical misses as hits, is below 0.85 (spec 7).
- Built: L1 to L4 (commits 4dbb5a7 to b6c69bc; full `cargo test` and clippy pass per the implementer, rerun at L7). L5: the Korean fixtures (105 topics from `git log` and decisions.md, since `git log` alone gave 64 distinct ones; 105 records; 80 queries) committed before any measurement.
- Next action: L6 evaluations, then L7.
