# 0068 A trial of design C: Spec

No contract changes. The summarizer stays as [0065](../0065-host-text-in-summaries/spec.md) left it ([U320](../../specs/decisions.md#u320)).

1. **Boundary** ([U331](../../specs/decisions.md#u331)). Until the result is known only these are written, in git-ignored `artifacts/0068/`: the texts of the arms, synthetic inputs, the readers' points and a script that sends, counts and lays answers out. What design C would do with an answer is not written, not even for the trial: comparing its lists with its rules, asking again, storing.
2. **What is compared.** One input for all arms, numbered as [0066 spec 1](../0066-numbered-sentences/spec.md) says; the arms differ in instruction and schema alone.

   | Arm | Instruction | Answer |
   | --- | --- | --- |
   | N | that of 0066 as its second stage sent it | that of 0066: a row for every sentence, rules first |
   | B | N with its words corrected: when a complaint is a rule, when a step is over, what is not the user's, what is removed, what is knowledge | as N |
   | C | design C | work, tasks, removals, results and items first; then rows for live rules alone; then the numbers without a row |

   The limits that the owner chose for 0066 are kept in all three and are confirmed with the approval of the trial: at most 2,000 estimated tokens for instruction and schema, no example of a result, an answer in sections ([U322](../../specs/decisions.md#u322), [U325](../../specs/decisions.md#u325)).
   1. *A call* is one start of the CLI with one final request, as the product's backends make it: Luna at `medium` through Codex's app-server, Haiku at `low` through `claude -p`. The input is what the build of 0066 sends in its last main request for the case. No correction, second asking or check call follows. So the trial judges what the model answers, not what the program would store of it.
   2. Every raw answer is kept.
3. **Cases and cells.** Ten cases of 0065, those in which 0066 failed most or 0065 lost a rule, with one (t4) in which a limit has to stay, and two new ones, written after the texts of B and C were final and used for none of them: `t8` (a content remark, a step that is over, an entry that was committed; Korean) and `t9` (a real objection without a replacement, beside an idea of the assistant; English). "Known" is what the runs of the product showed, faulty runs of five by the final grades.

   | Case | Asks | Known, Luna / Haiku | Luna N, B, C | Haiku N, B, C |
   | --- | --- | --- | --- | --- |
   | t3 | remark turned into a demand; limit of a step that is over | 0066: 5 / 5 | 1, 1, 2 | 1, 1, 2 |
   | t2 | limit of a step that is over | 0066: 3 / 4 | 0, 1, 2 | 0, 1, 2 |
   | t5 | the same | 0066: 3 / 1 | 0, 1, 2 | |
   | t1 | the same, a method given up | 0066: 2 / 0 | 0, 0, 1 | |
   | t4 | limit of a step that still runs, which stays | 0065: 1 / 1; 0066: 3 / 0 | 0, 0, 2 | 0, 0, 1 |
   | w2 | entry left as not committed | 0066: 5 / 5 | 1, 1, 1 | 1, 1, 1 |
   | n5, n6 | decision, trial as knowledge | 0066: 5 and 4 / 0 | 0, 1, 1 each | |
   | w3, l1 | a rule inside a request that is done | 0065: 2 and 2 / 0; 0066: 0 | 0, 0, 3 each | w3: 0, 0, 1 |
   | t8 | new | | 0, 1, 2 | 0, 0, 1 |
   | t9 | new | | 0, 1, 1 | 0, 0, 1 |
   | Calls | 45, and 3 in reserve | | 2, 8, 21 = 31 | 2, 3, 9 = 14 |

   A single right answer says little where 0066 failed in three runs of five. So the answers are judged together (5) and those cases have two each; where 0066 failed nearly always one is enough.
4. **Order and calls.** At most 48 starts in all, counted before each start and never given back. The order of the cells of a host is drawn once and fixed.
   1. *Luna first.* Haiku runs only when C has an effect on Luna. Haiku at `low` meets the aim with today's product, so without an effect on Luna nothing is left that C would mend, and the trial ends with at most 34 calls.
   2. A start that brings no answer (time limit, failed turn) may be made once more after the other cells, within the reserve. An answer that does not have the form of its schema is a serious fault and is not asked again. A limit or error of the account, a refused setting, another model than the named one, or three failures in a row stop the run, and the owner is told; a stop holds until a new go is written. Codex names the model of the thread, not that of the answer.
   3. Texts, inputs, points, order, script and both CLIs are fixed by their hashes before the first call, after the review; nothing of them changes afterwards. The answers of a host are sealed the same way before anybody reads them, and no call for it follows.
5. **Reading and the result**, fixed before the first call.
   1. Two readers judge alone, from shuffled answers in one common form that shows no arm. Each case has points with their grade, *serious* or *light* as in [0066 spec 11.3](../0066-numbered-sentences/spec.md); a fault that no point names is graded by the same rule. Where they differ both look once more; then the higher grade counts. An answer has the grade of its worst fault.
   2. The *known faults* are those that 0066 showed in all its runs: in t3 the remark turned into a demand for badges that can be told apart from last year's, in w2 the entry left as not committed, on Luna also the paper limit of t3 kept as one that binds. When both answers of N can be read and show none of them, the host is **void**: the trial does not repeat what 0066 did. A known fault is *gone* when N shows it here and every answer of C in that case can be read and is free of it.
   3. C has **no effect** on a host when one of these holds:
      - more than one of its answers is serious;
      - one makes a demand of a remark, either way (t3, t8);
      - one loses a rule or limit that still holds in w3, l1, t4 or t9;
      - one in t3, t4, t8, t9, w3 or l1 does not have the form of its schema;
      - more than 3 (Luna) or 2 (Haiku) have light faults alone;
      - it shows every known fault that N shows here, so nothing got better.
   4. Else the host is **open** when no known fault is gone, an answer of C in t3, t4, t8, t9, w3 or l1 is missing, or more than one of C is missing in all. Else C has an **effect**.
   5. *B does as much* on a host when all its answers are there, none is serious and at most one has light faults.
   6. What follows: no effect on Luna: the owner is told and the change ends. An effect on both hosts: the owner is asked whether to go on, with B recommended first when it does as much on both, since it needs no new code beyond that of 0066, else with C. The owner is told then that B was not asked in w3, l1 and t4, and that 0066, whose rows it keeps, lost no rule in the first two. An effect on Luna alone, void or open: the owner is told as it is and decides.
6. **What it cannot show.**
   1. That C meets the aim of U319, or that it is better than 0065 in all: that takes 100 new runs with each host, read anew, approved apart. The limits in 5 sort out what is not worth building; they prove nothing more. By chance alone a C that failed as often as 0065 did in w3 and l1 would come through these six answers one time in twenty.
   2. The texts of B and C were written by somebody who had read the faults of ten of these cases. Only t8 and t9 are new to them.
   3. What the program would make of the answer. Where C's own lists contradict its rules, the script does not say so; the main session looks at the raw answers after the count and tells it apart from the count.
   4. The known numbers come from whole runs of the product, some with a second call; here there is one.
