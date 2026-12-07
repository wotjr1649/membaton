# 0004 Delivery guarantee: Status

- State: closed. Its contracts moved into [delivery.md](../../specs/delivery.md) (new), injection.md, hosts.md, scope-session.md, summarizer-runs.md, storage.md, settings.md and daemon.md; no new user decision (U48 and U49 cover it).
- Revision 3 (spec 1: Claude's `hook_success` record of plain-text hook output, counted only when it is not a JSON object) has audit PASS (cycle 2: pass 1 REVISE, one major, applied; pass 2 PASS); revision 2 has audit PASS (cycle 1: pass 1 REVISE from both reviewers, applied; pass 2 PASS with 9 minor corrections applied). The spec's delta rule states the code review's correction (a delta alone shrinks to what fits).
- E1 to E4 done: `src/delivery.rs`, schema 3, the prompt answer order within the host limit, the notice and its ack, the debug-only `test-drop`, doctor's delivery lines, Codex's shared app-server rule and the 12x idle stand-in, daemon API 2. An independent code review found no major and 4 minor defects, all fixed. Full `cargo test`, clippy and the M3 load tests pass.
- E6 done (private evidence): the breakaway script passed; c8 passed on Codex and Claude, Claude's helper observed sending `Bearer invalid` with an uncovered proxy.
- E7 done (private evidence): the repetition gate passed with 240 sessions (startup, resume, clear and compact, 30 each per host) and 14 forced-loss sessions, judged from host records only: Claude 127 of 127, Codex 127 of 127. A first Codex run had 2 gate failures (the notice scrolled off a small pane; the ledger was right); the gate was fixed and the full Codex run repeated.
- Gate findings now in the contracts: Codex runs SessionStart at a session's first prompt; Codex's `/clear` source is `clear`.
- Open questions for the user: none.
- Next action: none in 0004. 0003 resumes at its release steps (D8) under U49.
