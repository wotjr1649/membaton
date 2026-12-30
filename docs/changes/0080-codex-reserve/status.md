# 0080 Codex summaries hold at 85 percent: Status

- State: **closed** on 2026-12-30, final review ACCEPT, on main, not released; opened on the same day under [U344](../../specs/decisions.md#u344); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the spec audit is PASS at `afbde96` after one HOLD (whether a hold counts as a reached call was contradictory, and a held check call broke its contract).
- P1: the tests of the new behaviour failed before the code; one of them then failed once more by its own mistake, a turn it left open. The affected tests (2,308 passed) and Clippy without warnings. Review ACCEPT at `e861400`; its remarks on two sentences and one assertion are taken up.
- P2: the whole `cargo test` once at `e861400` (2,408 passed, 0 failed), the documentation tests, Clippy and the 20 load tests, all at the first run. After it only the contract's sentences and one test changed; that test and Clippy were run again.
- Not seen: a real reading of an account. The shape of the answer comes from the schema that the installed Codex writes. A reading that fails is recorded nowhere, so the first real hold is the proof; a PC whose list has no `codex` never makes one.
- The age of a waiting session ([0078](../0078-release-0-29-0/status.md)) stays as counted; `summarizer status` now says how many of the waiting have an open turn.
- Next: the owner is asked for a release of [0079](../0079-vendor-limits/status.md) and this change.
