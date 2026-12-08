# 0005 Lifetime and evaluation: Status

- State: open; intent, spec and plan revision 3 have audit PASS. No product code yet: it waits for the user (U59).
- Scope: [spec.md](spec.md) section 1 lists what 0005 builds, drops and defers, with reasons. Core: the memory CLI (`decision add`, `list`, `forget [--purge]`, `restore`, `prune`, `retention apply`) through new admin routes, the daemon's hourly prune and sweep tick, the preface and Codex `/hooks` wording fixes, and the evaluations with criteria declared before measurement.
- Audit cycle 1: pass 1 REVISE from both reviewers (facts: 4 major, 7 minor; scope and security: 6 major, 8 minor; no blocker), applied in revision 2; pass 2 PASS with 9 minor corrections, applied in revision 3 and their diff checked.
- Open questions for the user: none. If the Korean search evaluation falls short of recall@5 0.85, Lindera goes to the user (spec 7).
- Next action: the user decides when implementation starts (plan L1).
