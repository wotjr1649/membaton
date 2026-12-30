# 0081 Release 0.30.0: Spec

The release rules are [distribution](../../specs/distribution.md#release) and [process](../../specs/process.md#release); this spec names only what this release does. It follows [0078](../0078-release-0-29-0/spec.md) but for what stands here.

1. **Dependencies**: as 0078 spec 1.
2. **API level and database**: level 3 and schema 20 stay. No route, tool, setting, instruction or format changed since 0.29.0, so no recovery copy is made, 0.29.0 can open the database again, and [evaluation](../../specs/evaluation.md) asks for no paid comparison. New is one `meta` key, `summary_limit_reserve_<backend>`, which 0.29.0 neither reads nor deletes: after a way back and a later update it can name a usage limit as the hold until the next pause or reached call, in words only. The second number moves for the hold of Codex.
3. **Commit A**: as 0078 spec 3, with version 0.30.0. Not run again: `cargo test` with the local toolchain and locale, and the load tests; both passed at the end of 0080 on the same product sources. Not run, for the reasons there: the breakaway tests and c8. Not run either: `codex_tools.py`. The call to Codex did change, by one read before the thread; the script replays the thread's parameters and checks which tools it has, and neither those nor Codex itself have changed, so it would show nothing new.
4. **Update and way back**, in a fresh test home with debug builds, from 0.29.0: as 0078 spec 4. The old exe is the debug build that 0078 checked at its commit A. A stop for a spend limit and the new key across the update are left to the suite.
5. **Release notes** (written before the publication, English, private until then): the hold of Codex, the monthly limits, what detect and status add, the correction for Anthropic; the limits that stay; the way back; the commit A link. No claim that no check supports.
6. **Review** of commit A, the notes, the scripts of the publication and the results of 3 and 4: ACCEPT before A is pushed.
7. **Release** (approved by the owner, [U348](../../specs/decisions.md#u348); it runs without another question once items 1 to 6 pass): as 0078 spec 7, with 0.30.0.
8. **The owner's PC** (approved with it): as 0078 spec 8. Its list holds `claude` alone, so nothing of the hold or of an API's limit can be seen there.
9. **Close** after the review of the final state.
