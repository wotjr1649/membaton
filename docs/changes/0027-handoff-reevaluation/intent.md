# 0027 Handoff re-evaluation: Intent

## Problem

- The 0025 evaluation of 0.16.0 met none of its declared criteria in either direction ([0025 status](../0025-release-evaluation/status.md)). Change 0026 diagnosed the missed injections, added outcome codes, a freshness mark, recent turns at a switch and the finished handoff on continue ([0026 status](../0026-handoff-diagnostics/status.md)), checked so far by synthetic tests only.
- 0026's harness changes (the functional scrub check with its probe and preflight, the Codex home returned to its baseline at each boundary, the per-turn model record) have not run against the real hosts.

## Outcome

- One evaluation of the current main with the same settings as 0025, against criteria declared before the run, so that each criterion compares with 0025; its results, the 0026 diagnostics it shows and its limits are reported to the owner.
- The harness's real-host steps (preflight, probe, home reset, model record) are shown to work, or the run stops with a fixed reason.

## Out of scope

Product behavior changes, whatever the evaluation shows (a later change takes them up); the living handoff document redesign, moved to change 0028 ([U233](../../specs/decisions.md#u233)); the comparison with claude-mem ([U12](../../specs/decisions.md#u12)); a release.
