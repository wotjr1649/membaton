# 0078 Release 0.29.0: Spec

The release rules are [distribution](../../specs/distribution.md#release) and [process](../../specs/process.md#release); this spec names only what this release does. It follows [0072](../0072-release-0-28-1/spec.md) but for what stands here.

1. **Dependencies**: as 0072 spec 1. None has moved, neither has a host. The second comparison is logged right before commit A, with the stable toolchain that the workflow would install; one that moved stops A.
2. **API level and database**: level 3 and schema 20 stay. No route, tool, setting, instruction or format changed since 0.28.1, so no recovery copy is made, 0.28.1 can open the database again, and [evaluation](../../specs/evaluation.md) asks for no paid comparison. New is one command that only reads, which is why the second number moves. The README names it already.
3. **Commit A**: as 0072 spec 3, with version 0.29.0. Not run again: `cargo test` with the local toolchain and locale, and the load tests; both passed at the end of 0077 on the same sources, and A changes only the version. Not run, for the reasons there: the breakaway tests, c8 and `codex_tools.py`. `src/main.rs` changed by the new command alone.
4. **Update and way back**, in a fresh test home with debug builds, from 0.28.1: as 0072 spec 4, without its item on the SQLite option, which both exes have. The old exe is the debug build that 0072 checked at its commit A. Added: after the update `membaton summarizer status` shows the stop that the old version stored and the session that waits.
5. **Release notes** (written before the publication, English, private until then): the command and the notices; the corrections of 0074 in the user's words; that nothing has to be set; the limits that stay; the way back; the commit A link. No claim that no check supports.
6. **Review** of commit A, the notes, the scripts of the publication and the results of 3 and 4: ACCEPT before A is pushed.
7. **Release** (approved by the owner, [U345](../../specs/decisions.md#u345); it runs without another question once items 1 to 6 pass): as 0072 spec 7, with 0.29.0.
8. **The owner's PC** (approved with it): as 0072 spec 8; `membaton summarizer status` is run there once too, and of its output only whether it is right is recorded: its states agree with doctor's summarizer lines of the same moment, and the sessions that wait with the pending ones of the count of the database. The count of *after* of [0059 spec](../0059-memory-in-sight/spec.md) 6.2 goes on over the update with its time noted.
9. **Close** after the review of the final state.
