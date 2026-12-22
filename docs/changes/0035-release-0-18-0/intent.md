# 0035 Release 0.18.0: Intent

## Problem

- main holds the changes after v0.17.0 and none is released: the general long-term knowledge contracts ([0032](../0032-general-memory/status.md)), three small defects corrected ([0033](../0033-small-defects/status.md)) and knowledge items beside the old memory with schema 14 ([0034](../0034-knowledge-items/status.md)). Installed copies keep the three defects until a release. The owner asked for the release before stage T2.
- One direct dependency (`rmcp`) is behind crates.io, against [distribution](../../specs/distribution.md#release) (Dependencies, [U82](../../specs/decisions.md#u82)).
- Host-check p8, the upgrade of an old home on a real host, still names schema 13 and has not run against schema 14.

## Outcome

- Dependencies are current and pass their gates; the daemon API level is right for the changes since v0.17.0; host-check p8 passes on Codex; commit A sets 0.18.0 on main after the checks and a review.
- v0.18.0 is published with both catalogs pinned to it, and the owner's installed copy is updated after a verified backup.

## Out of scope

- Stage T2, and any product behavior change beyond what a dependency update forces or a failed check of this change shows to be needed.
