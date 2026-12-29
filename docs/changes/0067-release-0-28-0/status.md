# 0067 Release 0.28.0: Status

- State: **open** since 2026-12-30 on the owner's word ([U330](../../specs/decisions.md#u330)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: `rmcp` has moved by a patch; neither host has. The spec, the README's paragraph, the notes and the script of the update check are written.
- Audit 1 ([U15](../../specs/decisions.md#u15)): HOLD, 1 P1, 9 P2 and 3 P3. The question of the release had not named what evaluation asks for after a change of the instruction; the owner was asked for that apart and lets the runs of 0065 stand in for it, for this release alone. The rest, most of it limits that the notes left out and checks of the scripts, is corrected.
- Audits 2 and 3: HOLD, 4 P2 and 2 P3, then 1 P2, all but two in private scripts; corrected. Audit 4: **PASS** at 55b07b7 ([U15](../../specs/decisions.md#u15)).
- P1: at a3c63ca, which sets the version, all passed: Clippy without warnings, the whole `cargo test` with the workflow's toolchain and an English locale, the load tests, `codex_tools.py`, `release.py --check`, and the update from 0.27.0 with the way back. The review held it for the README of 0064, which said too much of pastes, of the answer after a read and of projects with one name; corrected in commits on it, the last of which is A.
- Next: the second look of that review, then P2.
