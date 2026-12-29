# 0068 A trial of design C: Intent

A summary still loses a rule that the user laid down now and then: with Luna at `medium` today's instruction ([0065](../0065-host-text-in-summaries/spec.md)) misses the aim of [U319](../../specs/decisions.md#u319), with Haiku at `low` it meets it. Numbered sentences ([0066](../0066-numbered-sentences/status.md)) kept the rules that 0065 lost and brought faults of their own: limits of a step that was over stood as rules, and a remark was turned into a demand.

An independent look at those runs proposed another form of the answer, *design C*: the model first settles the work, its tasks and what is done, then writes only the rules that still hold, each with the number of its sentence, and lists the numbers it did not use. It would need new code in the summarizer.

The owner wants to know whether it is better before any of that code is written ([U329](../../specs/decisions.md#u329), [U331](../../specs/decisions.md#u331)). This change is that trial and nothing else: texts, synthetic inputs and a script that sends, counts and lays out, all in private evidence, and at most 48 paid calls, approved before the first.

- Without an effect the owner is told and the change ends.
- With one the owner is asked whether to go on, and with what.

Not in this change: code of design C, not even for the trial; a change of the product, a contract, a default model or effort; a release; a deletion.
