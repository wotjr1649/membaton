# 0055 Effort and structure of the summarizer: Intent

The summaries still leave out or misplace what the user said, most of all with Codex as the summarizer: a rule left out, the order of a running step not in `agreed`, a decision not stored, a work ended too early. The owner asked whether the model is too weak, whether more reasoning would do, what that costs, and for a remedy that does not depend on the vendor ([U296](../../specs/decisions.md#u296)).

What is known: at the same setting `low` the Codex model writes far fewer tokens than the Claude one, so it hardly reasons; on the older structure effort `medium` helped, and listing the rules first helped more ([0052](../0052-works-evaluation/status.md)). The two together were never measured.

So this change measures first and builds second ([U297](../../specs/decisions.md#u297)). The owner sees the result before any product code, and then only what is needed is built, of: another default effort, a guard of the program on removing the user's entries and on ending a work, and a split of the judgement from the edit into two calls.

Not in this change: another model, a change of what claude-mem does, the instruction's wording as such, T3.
