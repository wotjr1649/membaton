# 0083 Release 0.31.0: Spec

The release rules are [distribution](../../specs/distribution.md#release) and [process](../../specs/process.md#release); this spec names only what this release does. It follows [0081](../0081-release-0-30-0/spec.md) but for what stands here.

1. **Dependencies**: as 0081 spec 1.
2. **API level and database**: level 3 and schema 20 stay. No daemon route, tool, setting, instruction or format changed since 0.30.0, and no `meta` key is new, so no recovery copy is made, 0.30.0 can open the database again, and [evaluation](../../specs/evaluation.md) asks for no paid comparison. The second number moves for the order in an outage.
3. **Commit A**: as 0081 spec 3, with version 0.31.0. Not run again: `cargo test` with the local toolchain and locale, and the load tests; both passed in 0082, after which only the text of detect changed. Not run: the breakaway tests, c8 and `codex_tools.py`; no start path, plugin file, host or call to Codex changed.
4. **Update and way back**, in a fresh test home with debug builds, from 0.30.0: as 0081 spec 4. The old exe is the debug build that 0081 checked at its commit A.
5. **Release notes** (written before the publication, English, private until then): the order in an outage, detect's order, what a user with more than one backend should check, the keys for both plans; the limits; the way back; the commit A link. No claim that no check supports.
6. **Review** of commit A, the notes, the scripts of the publication and the results of 3 and 4: ACCEPT before A is pushed.
7. **Release** (approved by the owner, [U354](../../specs/decisions.md#u354); it runs without another question once items 1 to 6 pass): as 0081 spec 7, with 0.31.0.
8. **The owner's PC** (approved with it): as 0081 spec 8. Its list is `claude`, then `codex` ([U353](../../specs/decisions.md#u353)); `summarizer status` names both. An outage cannot be seen there on demand.
9. **Close** after the review of the final state.
