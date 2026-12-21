# 0029 No seed: Intent

## Problem

- Schema 13 ([U234](../../specs/decisions.md#u234), unreleased) seeds each worktree's handoff document from its newest live checkpoint and adds the `open` and `next` items of the worktree's other open task heads ([storage](../../specs/storage.md#handoff-documents), Seed). A protected task head stays live while its task is open, with no age limit, and v0.16.0 opens a task for every agent checkpoint, so a database that has kept old open tasks can turn months-old work into a new document that every session start then injects.
- Each item keeps its original work time, but neither the injection nor `membaton handoff show` displays it, and the document's head line shows the migration's edit time, so the old content looks current.
- Before 0028 a start never carried a checkpoint body; the seed is the only path by which legacy checkpoint text reaches a start.

## Outcome

- The migration to schema 13 creates no handoff document. A worktree's document begins with its first edit after the upgrade: a summary of closed turns (including turns closed but not yet summarized at the upgrade) or an agent's `handoff_edit`.
- Everything else schema 13 does stays: its objects, the release of the protected checkpoint expiries, the drops of the task objects, the withdrawals and the single backup. Legacy checkpoints stay readable, forgettable and purgeable, never injected, until their own expiry.
- The contracts, README and decision rows no longer describe a seed; the owner's ruling is recorded.

## Out of scope

- The paid re-evaluation ([U235](../../specs/decisions.md#u235)), which follows this change, and a release: each needs the owner's word ([U95](../../specs/decisions.md#u95)).
- Staleness of document items written after the upgrade (item ages, reconciliation with the source records): an observation of the re-evaluation, then its own change.
- Changing the schema-13 tables, or the forget and purge of document content by source checkpoint.
