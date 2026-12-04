# 0001 MemBaton PoC: Review

- Verdict: revision 10 PASS (cycle 8, 2026-12-04). M2 may start (plan.md); M1 is built (M1a and M1b).
- History: cycles 1-3 (revisions 1-6, Korean) are in commit `04625f3b2891`; cycle 4 (revision 8, HOLD) is in commit `57dfa85`; `git show <commit>:docs/changes/0001-membaton-poc/review.md` gives those cycles' findings. Cycles 5-8 are summarized below only; their briefs and per-finding tables were deleted under U10 before any commit.

## How revisions 9 and 10 got here

- Cycle 4 ended with HOLD on revision 8 (three minor findings). The user decided U12-U15, and M0b ran before the next cycle (U14).
- Cycle 5 (revision 9 draft): pass 1 REVISE (one major, 14 minor); pass 2 HOLD (one major: a Codex session started with the daemon stopped can lack MemBaton tools). Cycle 6: pass 1 REVISE (four minor); pass 2 two minor, applied and checked, PASS under U15.
- The user decided U16-U19 (port, Codex cold start, proxy, order), and M0c ran (evidence.md).
- Cycle 7 (revision 10 draft): pass 1 REVISE (one major: a global Codex proxy block could be cleared by a restart or another session); pass 2 HOLD (one major: a session registered by the prompt hook escaped the per-session proxy flag; one wrong evidence row).
- Cycle 8: pass 1 REVISE (two major: a flagged session still received injected memory; `NO_PROXY` with `HTTPS_PROXY` or `ALL_PROXY` alone was unrun, then run on both hosts); pass 2 ten minor, each with a stated smallest correction, applied and their diff checked, so PASS under U15. The section 10 nested-key storage is a clarification found while building M1, not a new decision.

## Open risks

- Codex cold start: with the 8-second helper wait (U17), a first Codex session lacks MemBaton tools if the daemon starts in more than about 4 seconds or the helper's wait runs out (spec section 1). M4 measures the real start time; over 3 seconds reopens U17.
- Proxy (U18): Claude fails closed in its helper. A flagged Codex session still sends the derived credential and tool-call arguments to the proxy (no injected or stored memory); a resumed Codex session whose new hook reports are all lost keeps a stale flag. A Windows system proxy is only warned about by doctor.
- Host updates can change a confirmed host contract (helper shell, ancestor-process binding, `CLAUDE_PROJECT_DIR`, hook order, proxy handling). Rerun `spikes/host-check/` after Claude Code or Codex updates.
- Clock rule: in the first hour after a real long gap, some agent writes are rejected until `membaton prune`; a machine off for more than a day before every session defers physical deletion (spec section 6).
- Redaction: random tokens shorter than 40-44 characters are only partly masked (spec section 12).
- M1 readings: M1a and M1b took readings where the spec was silent (marked by code comments); fold those that change behaviour into the spec at its next revision.

## Unverified

- Codex cold start: 3 of 3 `codex exec` runs with a 1-second server delay; the TUI second turn and the real daemon's start time are unmeasured (M4).
- `NO_PROXY` forms other than `127.0.0.1` (counted as uncovered), `HTTP_PROXY` alone, and whether Codex's MCP client applies a Windows system proxy to `127.0.0.1`; the helper shell under non-default host settings.
