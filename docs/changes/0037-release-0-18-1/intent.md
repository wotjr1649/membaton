# 0037 Release 0.18.1: Intent

## Problem

- main holds [0036](../0036-user-words/status.md) and no release has it. Installed copies refuse three kinds of the user's own words as evidence (an answer to the host's question tool, a message typed while the agent works, words before the last 8 MiB of a transcript), so decisions the user made stay unverified and end on their own. They also do not follow an excluded session's lineage record in a shape unknown to them.
- The owner asked for a patch release before stage T2 of [0032's plan](../0032-general-memory/plan.md#stages-after-this-change).

## Outcome

- v0.18.1 is published with both catalogs pinned to it, and the owner's installed copy is updated after a verified backup.

## Out of scope

- Any change of product behavior, and stage T2, which the owner chose to open after this change ([U251](../../specs/decisions.md#u251)).
