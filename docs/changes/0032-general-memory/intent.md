# 0032 General long-term knowledge: Intent

## Problem

- MemBaton's stated purpose is a small handoff buffer ([U63](../../specs/decisions.md#u63), [overview](../../specs/overview.md)). The owner ruled on 2026-12-22 that the product becomes a general long-term knowledge tool: what a user and their agents learn in a project stays findable, correctable and deletable beyond the next handoff.
- The current data model does not carry that. The same fact lives as copies in a decision, a document item and a goal; correcting or forgetting one leaves the others, one edit renews the lifetime of a whole document, and nothing records whether a stored claim was ever checked.
- The contracts have grown past what a session can read: the decision table alone holds every amendment as a full row.

## Outcome

- One set of approved contracts for the new memory core: purpose and limits, the core's data and rules, an evaluation declared before anything is built, and the stages that replace today's memory step by step inside the same executable, daemon and SQLite database (the owner's choice over extending the old model or rewriting the product).
- An independent audit PASS on them. This change writes no product code.

## Owner rulings this change carries out (2026-12-22)

1. Another project's memory is never injected and never in a default search. It is read, read-only, only when the user has typed that project's name; knowledge for every project is promoted explicitly.
2. Capture starts with today's bounded prompt and final-answer excerpts and direct records; tool output and documents come later, by allow-list.
3. No embedding model for now: items carry Korean and English search words written with them, and a search takes several wordings. The question reopens on a declared condition (spec 9). If a model is ever used, it runs locally on the CPU.
4. Each kind of memory has a lifetime. Reading never extends it, only verification does; a standing decision has no time limit.
5. Automatic processing is measured first; the owner then sets a cap.
6. Legacy checkpoints expire on their own and are never re-extracted; only live decisions move to the new core.
7. Defects: the "Finished" label, pending sessions with no turns and the `update` message when breakaway is refused are fixed in a small change between this one and the first stage. Accumulating corrections, document-wide renewal and copies left after a forget are requirements of the core, met at T1 and T2, in the handoff document too.

## Out of scope

- Product code, tests and dependencies.
- A graph database, multi-PC sync, storing whole conversations or all tool output.
- Whether work state needs a named task boundary: decided at stage T4, with the switch scenario of the evaluation as evidence.
