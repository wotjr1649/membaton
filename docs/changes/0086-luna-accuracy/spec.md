# 0086 Summaries with Luna at the level of Haiku: Spec

No contract changes before the result of the screen (section 4). Texts, cases, scripts, answers and readings lie in git-ignored `artifacts/0086/`.

## 1. What is known before a call

1. [0065](../0065-host-text-in-summaries/status.md): of 100 runs Luna at `medium` had 5 serious ones, Haiku at `low` 1, or 2 by the higher grade. That difference is not proven (one-sided Fisher, p 0.11). Luna's five stand in three of the twenty cases, so runs of one case are alike (correlation about 0.17).
2. Read from the test logs of 0065, free of cost: in no run that lost a rule did the program report a rule that the answer listed as holding and that it left out. So the answer did not list the lost rule as one that holds, and a gentler check in the program would not have saved it. Whether the answer left it out or gave it another state is not known, since no product run kept its answer. This change keeps them all.

## 2. The screen: which candidate goes to the proof

1. **Arms.** Each differs from today's way in one thing.

   | Arm | What | Runs |
   | --- | --- | --- |
   | M, today | Luna at `medium`, the build of 0.32.0 | 18 cases x 4 = 72 |
   | H | effort `high` | 18 x 2 = 36 |
   | E | the first of the three examples of the instruction reworded: a request is done, the condition inside it still holds, and an order for a step is over. Same length, within the 4,000 tokens of the [contract](../../specs/summarizer-runs.md#limits-of-the-input) | 36 |
   | T | `gpt-6.1-terra` at `medium`, a point of reference: the model alone changes. Its API price is ten times Luna's | 36 |
   | U | the rules that hold of two answers of M joined: runs 1 and 2, 3 and 4 of a case. No call of its own | 36, made from M's |

2. **Cases**: eighteen new ones, in seven kinds of earlier cases with other subjects, half in Korean: three each of `l1` and `w3`, where 0065 lost rules inside a request that was done; three each of `t5` and `n6`, two each of `t1`, `t3` and `b1`, where earlier designs kept what was over, withdrawn or only remarked. Their author has seen neither the instruction nor the example of E, whose text was fixed by its hash before the cases were written. A second reader who has not seen the author's points works out the right result alone, and a case on which the two disagree is mended or replaced before the freeze.
3. **How a run is made.** Each run has a fresh test home, a debug build of 0.32.0 with a port of its own, and is told through the hooks, as in 0065. In the place of Codex's executable stands a relay that starts the real one, passes every message on and keeps the answers with their tokens. It keeps nothing of the account. For E it exchanges the one example in the instruction on its way. For U the product runs once more on answers from the files: that of the first run, with the rules that hold of the second added to its `_rules`; no model is started. So what the readers see is in every arm what the product itself stores by its own rules (Covered, Added, the check call), with no product code written.
4. **Calls.** 180 paid runs. A run on another listed work asks twice and a correction of an item once more, so about 215 calls are expected. The cap is **240** starts of Codex, each counted by the relay in a ledger before it starts and never given back. The runs go in two halves, every arm in each half equally often, in a drawn order.
   1. A run that ends without an answer (time limit, failed turn) is made once more after the others. One without an answer after that, or with an answer that the product cannot use, counts as serious.
   2. An account limit or error, another model than the named one, a refused setting, a changed frozen file, three starts in a row without an answer, or the cap stop the run. The owner is told and it goes on only with a new go. The test settings hold at 80 percent of the plan's quota, so that the measurement leaves the rest to the owner's own work.
   3. Nobody reads a result before all runs are made and sealed by hash.
5. **Plans used**: Codex, through the approved test login with hooks off, for the calls and for one of the two readers; Claude for the other reader. Haiku has no arm here and the owner starts nothing.

## 3. Reading

1. Two readers of different vendors judge each end state alone, by points fixed with the cases, in the form and with the grades of [0075 spec 5](../0075-rule-extraction-trial/spec.md) (*serious* and *light* as in [0065 spec 7.4](../0065-host-text-in-summaries/spec.md)). The states of all arms are shuffled case by case under neutral names. Where the two differ both look once more; then the higher grade counts. A run has the grade of its worst fault.
2. **The readers are measured too.** Among the states stand, unmarked, one right state and one with a planted serious fault for each case, written by its author. A reader that misses more than 3 of the 18 planted faults, or calls more than 3 of the 18 right states serious, is replaced once by a fresh one of the same vendor; if that one fails too, the reading does not count and the owner is told. The share found is reported with the result.
3. U changes the agreed entries alone. A fault of the rest that its first run has too is told apart and does not count for U ([U343](../../specs/decisions.md#u343)); in the other arms every fault counts.
4. The kept answers explain and do not judge: a script says for each rule of the points whether `_rules` names it, in which state, and whether it was stored. Judged is the stored state alone. The numbers are not compared with those of 0065: other cases, other readers.

## 4. What the screen decides, fixed before the first call

1. An arm **comes through** when at most 2 of its 36 runs are serious (M: at most 4 of 72), no case has two serious runs in it, and at most 6 runs (M: 12) have light faults alone.
2. The one that goes on is the arm with the fewest serious runs among M, H, E and U, M counted by half. An arm within one run of the best counts as equal to it, and among equals the first of this order goes on, the least change first: M, H, E, U.
3. T goes on only when none of the four comes through and T does, and only after the owner has chosen it for Codex summaries at its price.
4. **None**: no arm comes through. The owner is told what each arm lost or kept wrongly and decides; nothing else is tried without asking.
5. By simulation with the correlation of 1.1: an arm that loses the rule in 5, 10, 20 or 40 of 100 runs of `l1` and `w3` and has 2 of 100 serious elsewhere comes through 85, 71, 42 and 7 times in 100; one that keeps a wrong rule in 20 of 100 elsewhere, 9 times. So the screen sorts out what is clearly bad and proves nothing: the proof does that.
6. **Then the code.** The spec gets the winner's change of the product and is audited again before any code. Each winner but M changes a decision, which is asked for first: H the default effort ([U298](../../specs/decisions.md#u298)); E the instruction that every backend shares ([U314](../../specs/decisions.md#u314)), so Haiku, the first summarizer of the owner's PC, changes with it; U a second call for every summary ([U298](../../specs/decisions.md#u298), [U320](../../specs/decisions.md#u320)).

## 5. The proof

Runs on the build with the winner's change, after its review and an approval of its own.

1. **The sealed set**: 160 new cases, 140 in the twenty kinds of 0065 (seven each) and 20 of plain everyday sessions, which were never measured. Half in Korean. They are written by several authors, half of them models of the other vendor, none of whom has seen the instruction, a result of the screen or the screen's cases; checked as in 2.2; and closed by hash before anybody who works on the candidate opens them. A sealed case is never used to tune a text: once read for that, it leaves the set. Later changes may use the set beside a build before.
2. **Runs**: each case twice with Luna and twice with Haiku at `low`, 640 runs, about 720 calls, at most 800; with U Luna's calls double, about 1,100 in all, at most 1,250. Haiku runs in the owner's terminal, which alone has its login, by one command line. The same instruction goes to both. The answers are kept for both.
3. **Marks** ([U358](../../specs/decisions.md#u358)), all of them:
   1. The one-sided 95 percent upper bound of Luna's share of serious runs minus Haiku's is at most 3 points. The bound is the mean of the differences of the 160 cases plus 1.645 of its standard errors.
   2. Luna has at most 9 serious runs of 320.
   3. Luna has at most 32 runs of 320 with light faults alone.
   4. If the winner is E, Haiku meets 2 and 3 as well.
4. Readers, planted faults (40) and grades are those of section 3. The twenty everyday cases are also reported apart, without a mark.
5. **Met**: the owner is told and asked about a release. If the instruction changed, whether these runs stand in for the comparison that [evaluation](../../specs/evaluation.md) asks for after such a change is asked then. **Missed**: the owner is told by how much, no second run follows without a new approval, and the default and the known limit ([contract](../../specs/summarizer-runs.md#step-of-a-limit)) stay as they are.
6. The calls and the plans that they use are told again before that approval, with one warning: a long run of Haiku can bring the owner's Claude plan to its hold at 95 percent, and this PC's own summaries then go to Codex.

## 6. What it cannot show

1. That Luna has no defects, or the rate in real sessions: the cases are short, synthetic, and mostly of kinds that are known to be hard.
2. Which part of a difference is the relay's or the day's: M runs beside the candidates for that reason.
3. A model can change without notice. The result holds for the day, the build and the versions noted in private evidence.
4. The proof passes a Luna that is somewhat worse than Haiku about as often as U358 says, and fails an equal one about two times in ten.
