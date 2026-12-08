# 0009 Handoff buffer: Status

- State: implementing (2026-12-09); audit PASS (U15) on 2026-12-09 after audits 1 to 4 (spec.md Status); no blocker is open.
- Audit history (private reports): audit 1 HOLD (3 major, 13 minor), audit 2 HOLD (1 major, 7 minor), audit 3 HOLD (1 major, 4 minor), audit 4 PASS (3 minor); every finding applied and its diff checked.
- Drafted: [intent.md](intent.md), [spec.md](spec.md), [plan.md](plan.md). Three defaults remain in spec section 12.
- User decisions (2026-12-09): skip condition 8 (a commit was made); the resume check compares total input tokens of the first request after resume under the plan login, nothing intercepted; the AGENTS.md check uses a unique marker sentence; the baseline is the pre-release rows measured in B13 (no database copy); a failed marker session is rerun once, then reported; real-host checks use Haiku and Luna at low effort.
- Plan order: `membaton show` (B1) precedes the baseline script (B2); the release (B12) precedes the post-release measurement (B13).
- Implementation: B1, B3 to B9 done and committed locally. B6's later change (only path tokens with a `/` are checked, ea81900, spec section 3) is checked by the review below and its tests.
- Implementation review 1 (private report): 0 blocker, 2 major, 10 minor, all fixed in "0009: fix implementation review 1" with spec sections 3, 4, 6 and 12 updated first (path compare reads `\` as `/` and tests only worktree-relative paths; the shadow row is written when the offset moves; a summary is superseded only after a `sum-` previous input). B9's hook proof now counts `hook_started` events (Claude) or looks for hooks in config layers (Codex).
- B11 checks so far: full `cargo test` and clippy pass, `delivery-gate.py --self-test` and `claude_print.py --self-test` pass; the `#[ignore]`d concurrency and breakaway tests are not run yet.
- Next action: B10 (real-host resume check), B11's ignored tests and host-check runs, then B12 to B14.
