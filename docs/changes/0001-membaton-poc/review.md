# 0001 MemBaton PoC: Review

- Verdict: revision 11 PASS (cycle 9, 2026-12-04). M1, M2 (M2a-M2c) and M3 are built; M4 is next.
- History: cycles 1-3 (revisions 1-6, Korean) are in commit `04625f3b2891`; cycle 4 (revision 8, HOLD) is in commit `57dfa85`; `git show <commit>:docs/changes/0001-membaton-poc/review.md` gives those cycles' findings. Cycles 5-9 are summarized below only; their briefs and per-finding tables were deleted under U10 before any commit.

## How revisions 9 to 11 got here

- Cycle 4 ended with HOLD on revision 8 (three minor findings). The user decided U12-U15, and M0b ran before the next cycle (U14).
- Cycle 5 (revision 9 draft): pass 1 REVISE (one major, 14 minor); pass 2 HOLD (one major: a Codex session started with the daemon stopped can lack MemBaton tools). Cycle 6: pass 1 REVISE (four minor); pass 2 two minor, applied and checked, PASS under U15.
- The user decided U16-U19 (port, Codex cold start, proxy, order), and M0c ran (evidence.md).
- Cycle 7 (revision 10 draft): pass 1 REVISE (one major: a global Codex proxy block could be cleared by a restart or another session); pass 2 HOLD (one major: a session registered by the prompt hook escaped the per-session proxy flag; one wrong evidence row).
- Cycle 8: pass 1 REVISE (two major: a flagged session still received injected memory; `NO_PROXY` with `HTTPS_PROXY` or `ALL_PROXY` alone was unrun, then run on both hosts); pass 2 ten minor, each with a stated smallest correction, applied and their diff checked, so PASS under U15. The section 10 nested-key storage is a clarification found while building M1, not a new decision.
- M2a was built on revision 10 (U21). The user upgraded Codex and decided U21-U23; M0c C7 checked the Codex helper as an `.exe` with forwarded variables.
- Cycle 9 (revision 11: U22 Codex helper copy, section 15 readings, M2 slices): pass 1 REVISE (three major: the copy could run through `cmd.exe` without the variables; a stale copy could stop the new daemon; section 13 and the plan's test assignment lagged); pass 2 thirteen minor, applied and their diff checked, so PASS under U15. The 50-id `source_ids` limit is a revision 11 design choice, not a user decision.
- M2b was built on revision 11: its build brief passed in a second audit cycle (the first ended HOLD on a contradiction about an ignored `cwd`), and a code review accepted the build with minor findings, four of them fixed.
- Before M3 the user decided U24: a runner for the ignored breakaway tests, host-check set c8 on Codex now (evidence.md C8), and the Claude set c8 run by the user.
- M3 was built on revision 11: its build brief passed in one audit cycle (pass 1 REVISE: no restart bound, a conflict check that could not fail, a leftover check that could stop the user's daemon, no plan for long runs; pass 2 five minor, applied and their diff checked, so PASS under U15). The tests found the connection mutex held across git (a 138-second wait); the MCP write paths now read git outside it, one read per worktree, after a first move let concurrent git runs store no HEAD (evidence.md). Two code reviews found no major; their minor findings were fixed. The four load tests are `#[ignore]`d for their length and run per AGENTS.md.
- M2c was built on revision 11: its build brief passed in one audit cycle (pass 1 REVISE on an untested ancestor walk, an inherited hook pipe and leaked test daemons); a code review asked for one fix (the client trusted response sizes from an unproven peer), made together with three minor ones.

## Open risks

- Codex cold start: with the 8-second helper wait (U17), a first Codex session lacks MemBaton tools if the daemon starts in more than about 4 seconds or the helper's wait runs out (spec section 1). M4 measures the real start time; over 3 seconds reopens U17. In C8 the copy ran before the session-start hook created the token and returned `Bearer invalid` at once (it waits for the daemon, not the token); Codex still offered the tools later in that turn. A copy that also waits for the token within its 8 seconds is a candidate for the next revision.
- Proxy (U18, U22 in revision 11): both helpers fail closed; Claude's first MCP request still reaches the proxy with `Bearer invalid`. A Codex configuration layer above the user's that clears the variable list hides the proxy from the Codex copy. A Windows system proxy is only warned about by doctor.
- Host updates can change a confirmed host contract (helper shell, ancestor-process binding, `CLAUDE_PROJECT_DIR`, hook order, proxy handling). Rerun `spikes/host-check/` after Claude Code or Codex updates.
- Clock rule: in the first hour after a real long gap, some agent writes are rejected until `membaton prune`; a machine off for more than a day before every session defers physical deletion (spec section 6).
- M2b, M2c and M3 readings, marked `reading:` in the code, await the next spec revision. M3's: MCP writes read git outside the connection mutex, one read per worktree, but hooks still run git under it, so a slow hook git call (up to 2 seconds each) holds every MCP call. M2c's include the session-start JSON that carries the proxy notice with an injection, and `Bearer invalid` from the Codex copy when no daemon answers after its wait. Among them: section 9 lists a `scope` argument for `memory_recall` but says no tool accepts a scope (built as a filter inside the bound project); the 500-token budget counts server instructions and tool descriptions, not parameter descriptions (about 350 estimated tokens more); a Stop after a move to another worktree compares that worktree with the session's start values.
- Redaction: random tokens shorter than 40-44 characters are only partly masked (spec section 12).

## Unverified

- Codex cold start: 3 of 3 `codex exec` runs with a 1-second server delay; the TUI second turn and the real daemon's start time are unmeasured (M4).
- A non-zero exit of the copy left the tools unavailable with no MCP request at the proxy (C8). From Codex source only, not run: an entry without `http_headers_helper_env_vars` runs the helper through `%COMSPEC%` (an entry with `[]` runs it directly without proxy variables, which only doctor's check of the four variables catches).
- The real breakaway start and the daemon keeping no hook pipe run only in five `#[ignore]` tests that `scripts/run_breakaway_tests.py` starts outside Cargo (AGENTS.md); they lose `#[ignore]` when the toolchain's Cargo allows breakaway (U24). Codex delivered the combined session-start JSON's context (C8), but whether the TUI shows its `systemMessage` warning is unchecked (`codex exec --json` shows no item for it; M4). The Claude set c8 awaits the user's run.
- M3's numbers come from a debug build on this PC; a release build is unmeasured, and the load tests run only when started (AGENTS.md).
- C7 ran with a test shim; C8 ran the real copy with only `HTTP_PROXY` uncovered. `ALL_PROXY` and lowercase names are unrun with the copy (M4).
- `NO_PROXY` forms other than `127.0.0.1` (counted as uncovered), `HTTP_PROXY` alone, and whether Codex's MCP client applies a Windows system proxy to `127.0.0.1`; the helper shell under non-default host settings.
