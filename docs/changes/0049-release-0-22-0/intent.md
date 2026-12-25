# 0049 Release 0.22.0: Intent

## Problem

- main holds [0048](../0048-background-costs/status.md) and no release has it. In installed copies the daemon reads whole transcripts again whenever they grow, a new session often misses the latest turns of another one for that reason, and the hourly cleanup makes hooks wait while it rewrites the search index.

## Outcome

- v0.22.0 is published with both catalogs pinned to it, and the owner's installed copy is updated ([U274](../../specs/decisions.md#u274)).
- What 0048 changes on the owner's PC is measured before T4 mixes in ([0048 spec](../0048-background-costs/spec.md), 5.8).

## Out of scope

- Any change of product behavior, and T4.
