# 0055 Effort and structure of the summarizer: Spec

1. **Measurement of the effort.** Synthetic cases, no turn of a host, the build of 0.23.0 (a debug build of its commit A, unchanged for all runs), Codex as the summarizer with the model of the owner's settings, which is the default one. The build, the installed Codex, the cases and the harness are frozen by their hashes before the first part; a part does not start, and nothing is counted, when one of them has changed.
   1. *Arms.* `summarizer.codex.effort` `low`, `medium` and `high`, nothing else differs. `low` runs anew beside the others: the cases below are chosen because `low` failed on them, so its earlier counts are too high to compare with.
   2. *Cases*, ten, five runs each in every arm, 150 runs, reckoned about 180 calls. All were judged before with `low`; they are known cases, so the outcome compares the arms and sets no mark of [evaluation](../../specs/evaluation.md#scenarios).

      | Group | Cases | What failed there |
      | --- | --- | --- |
      | A | t1, t3, t4 of 0053; n5, n6 of the item cases | An order for a step; an item missed |
      | B | w2, w6 of the documents; r2, e1, q1 of the works of 0052's last round | A correction missed, an entry lost, a work ended early, a rule not shown as the user's |
   3. *Order.* Group A in `low`, `medium`, `high`, then group B in `high`, `medium`, `low`, so that no arm has the best hour. A part starts only when all before it have ended whole. One that is cut, also by a usage limit of the account, is told to the owner and run again whole only on the owner's word; the runs it made are not counted.
   4. *Harness.* `spikes/eval/cases.py`, plan `draft` with `--only`, with the ledger of this change. Its marks and patterns stay as they are. All ten cases run once on the stub first.
   5. *Reading.* Two readers, of different vendors, each read all 150 runs alone. The runs stand under neutral names in one list, shuffled once by an order that is kept apart; a reader is given that list and the cases alone, without the arm, the tokens or the other reading. They answer for every mark and every fact that the harness asks of the case; an answer that is missing or not asked for stops the count. A run without a valid answer has nothing to read.
2. **What is counted.**
   1. *Faulty run*: no valid answer, which counts for the first mark of its case, or a fault of a mark that both readers see, a wrong fact counting for the mark that asks for it. A hit of a pattern alone is none. The same is counted once more where one reader is enough. When the two counts lead to different proposals by 3, the result is "not decided" and the owner sees both.
   2. *Comparison*: faulty runs of 50 per arm; `medium` with `low`, `high` with `low`, `high` with `medium`, by Fisher's exact test, one-sided, under 0.05 before any rounding.
   3. *Told beside it, deciding nothing*: faults by mark and by case in every arm, calls that reached the provider, their known input and output tokens and how many are unknown, the time of a call, and the cost reckoned from these on the owner's own numbers of calls.
3. **What is proposed**, from each of the two counts by the same steps; the owner decides.
   1. *Default effort.* An arm is good when it has fewer faulty runs than `low` by 2.2 and in no mark three or more faulty runs above `low`. With one good arm that one is proposed; with two it is `medium`, or `high` when it beats `medium` by 2.2; with none `low` stays.
   2. *What else.* With at most 5 of 50 faulty runs left in that arm, nothing. Else the main session sorts these runs one by one by the readers' reasons and shows the owner the list: what stood and is gone (an entry lost or reworded, a work ended early) speaks for the guard of the program, what was judged wrongly for the split into two calls, which would get its own measurement. A run can speak for both. This is a judgement and no count of the script.
   3. 50 runs an arm show only large differences: that no arm is good does not say that the effort does nothing.
4. **Product.** No product file changes before this spec says what is built, is audited again, and the owner has seen the result.
