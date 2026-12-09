# 0009 Handoff buffer: Status

- State: closed (2026-12-09) with the restatement criterion unmet (U68).
- Audit: spec audit PASS (U15) on 2026-12-09 after audits 1 to 4; implementation review 1 fixed (private reports).
- Released in 0.4.0: the handoff-buffer instruction, git facts and the path check in the summarizer's input, the rule skip in shadow mode (off), `membaton show`, per-tool MCP counts, the one-line delta, the "Tried:" label, supersession of a session's automatic checkpoints, the resume skip on both hosts.
- B10: both hosts restore the earlier start block on resume; the resume skip saves about 2,900 tokens per resume (Claude 2,877, Codex 2,764); Claude SessionStart p90 256 ms.
- B11, B12: full tests, clippy, load tests, the breakaway script and host-check c8 passed; two intermittent CI failures passed on rerun.
- Real PC: 0.4.0 installed by `membaton update`; doctor, `show`, scoping and a Claude resume skip checked; a delta line and Codex were checked later under 0010.
- B13 (numbers only, split at this PC's switch to 0.4.0): restated lines 72% of 1,227 before, 73% of 429 after, criterion at most 30%: not met. The rule skip gave 0 skip verdicts in 37 runs and stays off.
- Closing: contracts moved into `docs/specs/` (spec section 13); decisions U63 to U69.
- Next action: change 0011 memory hygiene (U69), opened after asking the user; the two real-PC checks of 0010 that U68 put first passed (0010 status).
