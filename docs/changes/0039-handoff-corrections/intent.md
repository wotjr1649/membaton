# 0039 Corrections in the handoff document: Intent

## Problem

A session starts with a handoff document that still names work finished long ago. In the owner's use a goal outlived three closed changes, and an entry said that a choice was open after the owner had made it. Four causes are confirmed in the code and by counts:

1. **A goal neither ends nor gives way.** An empty goal in the summarizer's answer means "keep", so a finished goal stays until another replaces it or 30 days pass. The instruction asks for a new goal only "when the work changed" and to keep the wording for the same work, so the next change of a project reads as the same work and the old goal stays there too.
2. **A turn that only finishes work is skipped.** The instruction asks for `skip` when there is nothing to carry. "Pushed, closed" adds nothing, and a skip drops the removals and the end of the goal with it.
3. **Most of the owner's choices never reach the summarizer.** It reads typed prompts and final answers. What the user answers in Claude Code's question tool is neither, and the owner decides mostly there: the registered transcripts hold more such answers than typed prompts.
4. **A new value is added beside the old one.** The instruction lets the summarizer remove an entry that is done, committed, wrong or abandoned. It does not name one that a new value replaces or that the user has decided.

## Outcome

- A goal ends when its work ends, gives way when other work starts, and is not shown again.
- The question and the user's answer reach the summarizer like a typed message ([U253](../../specs/decisions.md#u253)).
- When a value changes, the document holds the new one only, and what did not change stays word for word.

This is the first change of stage T2 ([knowledge](../../specs/knowledge.md#the-handoff), [U251](../../specs/decisions.md#u251)). It changes no schema, so the backup policy of [U145](../../specs/decisions.md#u145) is not due yet.

## Out of scope

- Items written by the summarizer, the record of which item an entry restates, and search words: the next change of T2.
- An agent that ends a goal without naming a new one. Callers fill optional fields with empty text, so an empty `goal` in `handoff_edit` stays without effect.
- One document shared by the work of several sessions: stage T4.
- Codex's question tool. Its answers stay unseen, as today.
