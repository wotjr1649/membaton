# 0079 The vendors' own spend limits: Status

- State: **closed** on 2026-12-30, final review ACCEPT, on main, not released; opened on the same day on the owner's word ([U347](../../specs/decisions.md#u347)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the spec audit is PASS at `890f77f` after two HOLDs (when a stop is tried again was ambiguous, then a record ahead of the clock was never tried; what Codex spends beyond its quota was told wrongly).
- P1: the four tests of the new behaviour failed before the code; then the affected tests (2,303 passed) and Clippy without warnings. Review ACCEPT at `98d4e81`; its one remark on the contract, a sentence in the wrong place, is mended.
- P2: the whole `cargo test` once (2,403 passed, 0 failed), the documentation tests, Clippy and the 20 load tests, all at the first run.
- Not seen: a real answer of either vendor at a limit. The words come from their pages, and the tests play them.
- Known limits, in the contracts: an exhausted Anthropic balance that answers HTTP 400 in other words stays an input fault; OpenAI does not name the day of its reset, so the calendar month is assumed.
- Next: Codex summaries hold at 85 percent of its quota ([U344](../../specs/decisions.md#u344)), then the owner is asked for a release of both. The age of a waiting session whose turn still runs ([0078](../0078-release-0-29-0/status.md)) is looked at there.
