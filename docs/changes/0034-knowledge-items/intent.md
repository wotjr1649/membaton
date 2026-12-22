# 0034 Knowledge items: Intent

## Problem

Stage T1 of [change 0032](../0032-general-memory/plan.md#stages-after-this-change), opened on the owner's word on 2026-12-22. The [knowledge contract](../../specs/knowledge.md) is approved and nothing of it is built:

- Memory holds decisions only. A fact that took an hour to find, a lesson from a failed attempt or where an answer is has no place to go, so the next session works it out again.
- Nothing records whether a stored claim was ever checked, and the last writer always wins: a session that never saw a decision can overwrite it unnoticed. A new commit extends a decision nobody looked at.
- A question in Korean about a record in English, or in other words than its writer used, finds little: only title and body are indexed, and a search takes one wording.
- Two of the three core defects of [U245](../../specs/decisions.md#u245): one edit renews the whole handoff document, and a forgotten or corrected claim lives on as a copy in it.

## Outcome

- Agents and the user record decisions, facts, lessons, references and preferences as items of one claim each, with how each was verified. Both hosts find them again, in either language, and a correction, a conflict or a changed source is visible instead of silent.
- Each goal and entry of the handoff document ages on its own, and goes when the item it repeats is corrected or forgotten.
- Live decisions carry over with their ids and answer as before. The summarizer, the start block and the five tools keep their roles.
- The T1 scenarios of [evaluation](../../specs/evaluation.md) are judged against the marks declared before anything was built.

## Out of scope

- Items and search words written by the summarizer, its corrections in the handoff document, `derived_from` links and the time a claim holds (T2); another project's memory (T3); `work` items and facts, lessons or references in the start block (T4); personal items (T5).
- An embedding model or vector index ([U241](../../specs/decisions.md#u241)).
- Any paid evaluation run, a release and the local upgrade: the owner's word, later.
