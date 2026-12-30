# 0085 Release 0.32.0: Spec

The release rules are [distribution](../../specs/distribution.md#release) and [process](../../specs/process.md#release); this spec names only what this release does. It follows [0083](../0083-release-0-31-0/spec.md) but for what stands here.

1. **Dependencies**: as 0083 spec 1.
2. **API level and database**: level 3 and schema 20 stay. No daemon route, tool, instruction or format changed since 0.31.0, and no `meta` key is new. New is one setting, `summarizer.quota_hold_percent`, an unknown key to 0.31.0, which warns of it and goes on; and the mark of a hold names its share, where 0.31.0 reads only that it is there. So no recovery copy is made, 0.31.0 can open the database again, and [evaluation](../../specs/evaluation.md) asks for no paid comparison. The second number moves for the hold of Claude and the new share of Codex.
3. **Commit A**: as 0083 spec 3, with version 0.32.0. Not run again: `cargo test` with the local toolchain and locale, and the load tests; both passed in 0084 on the same product sources. Not run: the breakaway tests, c8 and `codex_tools.py`; no start path, plugin file or host changed, and the call to Codex changed in the share alone.
4. **Update and way back**, in a fresh test home with debug builds, from 0.31.0: as 0083 spec 4. The old exe is the debug build that 0083 checked at its commit A. That the update ends a hold of Codex at 85 percent is left to the suite.
5. **Release notes** (written before the publication, English, private until then): the hold of Claude, the new share of Codex as a change of a default, the setting; what Claude tells and when; what was not seen; the way back; the commit A link. No claim that no check supports.
6. **Review** of commit A, the notes, the scripts of the publication and the results of 3 and 4: ACCEPT before A is pushed.
7. **Release** (approved by the owner, [U356](../../specs/decisions.md#u356); it runs without another question once items 1 to 6 pass): as 0083 spec 7, with 0.32.0.
8. **The owner's PC** (approved with it): as 0083 spec 8. This is also the first time that the product calls Claude in stream mode: the outcome of the next summaries is read from the ledger, and the owner is asked to run `membaton summarizer test --backend claude`. When Claude's summaries fail there, the owner is told at once; with `codex` next in the list they go on meanwhile.
9. **Close** after the review of the final state.
