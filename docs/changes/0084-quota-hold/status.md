# 0084 Both plans hold before their limit: Status

- State: **closed** on 2026-12-30, final review ACCEPT; opened on the same day on the owner's word ([U355](../../specs/decisions.md#u355)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the spec audit is PASS at `c7e197c` after one HOLD (contract and spec disagreed on a reached limit, an outcome that cannot be stored was not specified, and two bullets had run together).
- P1: one setting, `summarizer.quota_hold_percent`, 95 unless set, holds both plans; Claude's use is read from its stream output, at no further call. The new tests failed first. That run also showed an old test failing, since the first plumbing read the backend list again and missed the stop of a leftover `daily_calls`; corrected before the behavior was built.
- Changed after the audit and accepted by the review: a hold that cannot be stored twice is read again and not kept in memory, since that wait stops every backend (spec 3.6), and a run without an outcome of its own keeps none (3.5).
- Checks at `2f7d909`: the whole `cargo test` (2,425 passed, 0 failed), Clippy without warnings, the load tests (20 passed). After it only one clause of the contract was added.
- Not seen: a real hold of either plan at the new share, the product itself calling Claude in stream mode, and a five-hour window of Claude, which the calls of [U352](../../specs/decisions.md#u352) did not name (spec 8). In no release yet; the release is asked for apart.
