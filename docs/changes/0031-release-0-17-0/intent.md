# 0031 Release 0.17.0: Intent

## Problem

- main holds the changes after v0.16.0 (0024 to 0029: debug builds, the release evaluation and diagnostics, the living handoff document with schema 13, no seed) and none is released. The 0030 evaluation of the living handoff document met its declared criteria in both directions, and the owner chose to prepare a release next ([U237](../../specs/decisions.md#u237)).
- Three direct dependencies are behind crates.io (`rmcp`, `rusqlite`, `tokio`), against [distribution](../../specs/distribution.md#release) (Dependencies, [U82](../../specs/decisions.md#u82)).
- Host-check p8 of 0029 (the schema-13 upgrade on a real host) was parse-checked only.

## Outcome

- Dependencies are current and pass their gates; the daemon API level is right for the changes since v0.16.0; host-check p8 has run on Codex if the owner approves it; commit A sets 0.17.0 on main after the checks and a review.
- The release itself (the workflow, `release.py`, commit B, publishing the tag and the catalogs, then the local upgrade) runs only on the owner's word, as [distribution](../../specs/distribution.md#release) describes.

## Out of scope

- The staleness change ([U237](../../specs/decisions.md#u237)) and any product behavior change beyond what a dependency update forces.
