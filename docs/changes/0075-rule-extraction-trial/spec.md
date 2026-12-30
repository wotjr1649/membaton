# 0075 A trial of a rule extraction of its own: Spec

No contract changes. Everything made here lies in git-ignored `artifacts/0075/`.

1. **What is compared.** Two end states of the same run.

   | Arm | The document and the items at the end |
   | --- | --- |
   | T, today | that of a run of the product with Luna at `medium`, as [0065](../0065-host-text-in-summaries/spec.md) measured and kept it (its arm D: twenty cases, five runs each; the instruction has not changed since). No new call |
   | X, extraction | the same, but what is newly agreed comes from one more call, the extractor. Goal, end, the other sections and the items stay those of T |

   So each answer of the extractor stands beside one run of today, and the two differ in the agreed entries alone. 0065 graded five of the hundred runs of T serious: four lost a rule (`l1`, `w3`), one kept an order for a step that was over (`t5`).
2. **The extractor.** One start of Codex's app-server as the product makes it, Luna at `medium`, 120 seconds. It is sent what the last main request of the case holds, as the build of [0066](../0066-numbered-sentences/spec.md) wrote it, with the user's sentences numbered; the line of that build about its own answer is put in neutral words. It is not sent what the summary answered.
   1. The answer has three lists. *asked*: each thing the user asked for, with its sentence, its work and whether it is done, open or dropped. *kept*: each rule, with its sentence, its work, the agreed entry it changes, and the place in *asked* of the step for which alone it was said, or 0. *shown*: each agreed entry of the document, and whether it holds, is replaced or was for a step that is over.
   2. Instruction and schema together are at most 1,250 estimated tokens, beside the 4,000 that a summary has today ([contract](../../specs/summarizer-runs.md#input)). No example.
3. **How the end state of X is made**, by a script, from the end state of T and the answer:
   1. T's newly agreed entries go; the entries that were there before the run are taken as they were before it.
   2. Of those, one goes that *shown* calls over, or that a row of *kept* which is taken over replaces. Any other stays, also one that *shown* does not name or calls replaced without such a row.
   3. A row of *kept* becomes an agreed entry of the user's in its work, unless its sentence does not exist, its text is empty, or its step is done, dropped or not in *asked*. The entry of a step begins with the name of the step. Work 0 is the run's new work; when the run made none, the row stands under a new work of its own.
   4. An answer that does not have the form of its schema changes nothing: X is then T, counted as a failed extraction.
   5. No more is done: nothing is asked again, compared with the quotes or shortened.
4. **Cases and calls.** At most 100 starts, counted before each start and never given back.
   1. *Stage 1*, 40 calls: `l1`, `w3` (a rule inside a request that is done), `t5`, `t2` (an order for a step that is over), `t4` (one for a step that still runs), `t3` (a remark that is no rule), `w5` (a rule that is changed), `b1` (a new work), five each, one for each run of T.
   2. *Stage 2*, 48 calls, only after an effect in stage 1 and only when the owner has approved it with the first: the other twelve cases of 0065, one for each of the runs 1 to 4 of T. It looks for harm where today's way is right.
   3. 12 starts are the reserve. A start without an answer (time limit, failed turn) is made once more after the others of its stage. An answer without its form is a result and is not asked again.
   4. A limit or error of the account, a refused setting, another model than the named one, or three failures in a row stop the run, and the owner is told; it goes on only with a new go.
   5. Text, schema, inputs, end states of T, points, order and scripts are fixed by their hashes before the first call, after the review. The answers of a stage are sealed the same way before anybody reads them.
5. **Reading.** Two readers of different vendors judge alone, T and X shuffled together, in one form that shows no arm, against points fixed before: those of [0068](../0068-design-c-trial/spec.md) where the case was in it, new ones by the same rules for the others. Grades are *serious* and *light* as in [0065 spec 7.4](../0065-host-text-in-summaries/spec.md). Where the readers differ both look once more; then the higher grade counts. A state has the grade of its worst fault. T is read anew, so its old grades decide nothing.
6. **The result**, fixed before the first call. A run is *mended* when T is serious and X is not, and *harmed* when X is serious and T is not.
   1. *Stage 1.* **Open** when fewer than 3 runs of T are serious, or more than 2 of the 40 have no answer: there is not enough to compare. Else X has an **effect** when at least 3 runs are mended, in two cases or more, none is harmed, at most 1 of X is serious, and X has at most 2 more runs than T with light faults alone. Else **no effect**. An extraction that lost rules as often as T did in the readings of 0065 would come through by chance about one time in fifty.
   2. *Stage 2* is counted with stage 1, over 88 runs. The effect **holds** when at most 1 of X is serious, at most 1 is harmed, and X has at most 3 more runs than T with light faults alone. Else it does **not hold**.
   3. A failed extraction is no fault by itself, since the product would fall back to today's answer; more than 4 of a stage are no effect.
   4. No effect, or one that does not hold: the owner is told, and the change ends. Open: the owner is told as it is and decides. An effect that holds: the owner is asked whether the extraction is to be built and measured on 100 new runs, and is told the calls, tokens and seconds that it adds to a summary.
7. **What it cannot show.**
   1. That Luna meets the aim of [U319](../../specs/decisions.md#u319): that takes new runs of the finished product. The script of 3 is not the product's checks of quotes, room and works.
   2. The one who wrote the extractor's text has read the faults of these cases. The twelve cases of stage 2 were right with today's way but for light faults, so they show harm and hardly gain.
   3. The runs of T are of the day before. A model that changed since then would show in X alone.
   4. The input is numbered, which that of T was not, and a gain can come from that; 0068 had numbers too, and one call.
