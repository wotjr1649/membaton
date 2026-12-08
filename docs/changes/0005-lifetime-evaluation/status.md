# 0005 Lifetime and evaluation: Status

- State: open; revision 4 applies an adversarial review (3 major, 7 minor, no blocker) of the passed revision 3; its check is pending. No product code yet.
- Scope: [spec.md](spec.md) section 1 lists what 0005 builds, drops and defers, with reasons. Core: the memory CLI (`decision add`, `list`, `forget [--purge]`, `restore`, `prune`, `retention apply`) through new admin routes, the daemon's hourly prune and sweep tick, the preface and Codex `/hooks` wording fixes, and the evaluations with criteria declared before measurement.
- Audit cycle 1: pass 1 REVISE from both reviewers (facts: 4 major, 7 minor; scope and security: 6 major, 8 minor; no blocker), applied in revision 2; pass 2 PASS with 9 minor corrections, applied in revision 3 and their diff checked.
- Open questions for the user: none. If the Korean search evaluation falls short of recall@5 0.85, Lindera goes to the user (spec 7).
- Next action: check revision 4; if no blocker or major remains, implementation starts at plan L1 (the user asked for this order).
