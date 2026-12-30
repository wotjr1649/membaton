# 0086 Summaries with Luna at the level of Haiku: Intent

The owner wants to be able to say, with evidence, what MemBaton does and how often it fails. That it has no defects cannot be shown; a claim with its bounds and its measurement can. The order of the work is [U357](../../specs/decisions.md#u357), and this is its first change.

A summary that Codex makes with `gpt-6-luna` still loses a rule of the user now and then, above all one that stands inside a request which is done ([0065](../0065-host-text-in-summaries/status.md)). In the owner's words it must be as accurate as one that Haiku makes. The same cases gave Luna 5 serious runs of 100 and Haiku 1 or 2: a difference that so few runs do not prove, and that three designs did not mend ([0066](../0066-numbered-sentences/status.md), [0068](../0068-design-c-trial/status.md), [0075](../0075-rule-extraction-trial/status.md) with [0076](../0076-rule-extraction-harm/status.md)).

The change has two results:

1. Luna's summaries meet the mark that the owner sets beside Haiku, or the owner is told that they do not and by how much, and decides what Codex summaries use.
2. A set of cases, sealed and written by somebody who has not seen the instruction, with points fixed before, by which this change and later ones are judged.

It goes in this order: a screen of four candidates beside today's way (about 200 paid runs, no product code), then the spec and the code of the one that wins, then the proof on the sealed cases beside Haiku (about 640 paid runs). Each paid part is approved apart, before it starts.

Not in this change: a design that failed before (numbered sentences, design C, a call that only draws out rules), a release, the update of the owner's PC, a deletion, the rest of T2 and T4, and the comparison with other products.
