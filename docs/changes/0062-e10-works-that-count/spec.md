# 0062 E10 on the works that count: Spec

1. **The run.** [E10](../../specs/evaluation.md#scenarios) in eight chains, one for each order of the hosts, with the course, stops and readers of [0052 spec](../0052-works-evaluation/spec.md) 3 and its marks as [0061 spec](../0061-finished-works/spec.md) 5 changed them: a start with B's document and A's line under it is not mixed, one without that line is. The build is the committed state of this change, whose product code is that of 0061 as it was reviewed. The summarizer is Codex at the default effort, and the sessions have the models and efforts of the last run ([0055 spec](../0055-summarizer-effort/spec.md) 7.4), so that the works that count are what differs from it most.
2. **Caps**, this change's own: 16 chains begun, those made again included, and 100 summarizer calls. Runs of earlier changes do not count.
3. **Reported beside the marks:** how many of the third sessions opened A before their first change of a file (fewer than 7 of 8 goes to the owner, as before); which document each of their starts held; and, of those that had B's, what they did first. No comparison with the build before is drawn from eight chains.
4. **Met:** [evaluation](../../specs/evaluation.md) says so. **Missed or undecided:** nothing is changed or run again; the owner gets the chains and decides. The rule of [U307](../../specs/decisions.md#u307) stands until then.
5. **The harness**, before the run: the cap names this change; a block that could be a start and that the ledger does not explain leaves the starts unknown, so every block of a start's form is judged and the reader is told; what a start gave of A is read from the first start alone; a read without `work` that gives another work than A opens none, an edit of that work does; and what the third session did first is kept for the reader.

## Tests

The harness's self-checks, with one for each part of 5 seen failing first. No product code changes, so no `cargo test` is due; the build is made once and its hash is in the declaration.
