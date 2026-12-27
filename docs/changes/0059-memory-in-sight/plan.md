# 0059 Memory in sight: Plan

| Step | What | Done when |
| --- | --- | --- |
| P0 | Audit of the spec | PASS in `status.md` |
| P1 | Spec 1 to 5 with their tests and the contracts they change: [injection](../../specs/injection.md), [mcp-tools](../../specs/mcp-tools.md), [storage](../../specs/storage.md), [summarizer-runs](../../specs/summarizer-runs.md), [knowledge](../../specs/knowledge.md), [distribution](../../specs/distribution.md#doctor), [settings](../../specs/settings.md), README where it says what a start carries | The affected tests and Clippy pass; review ACCEPT |
| P2 | The whole `cargo test` and the load tests once ([process](../../specs/process.md#checks)); review of the whole change; push | All passed, final review ACCEPT |
| P3 | The change closes with the observation of spec 6 as its next action, which needs a release and an update of the owner's PC, each on the owner's word | Pushed, the owner asked |
