# 0052 Evaluation of several works: Spec

"Work", "shown", `about` and `basis` are those of [0051](../0051-several-works/spec.md), with `about` replaced as 2.2 says; "0051 5.4" is its item, checked against the spec as it was closed. Runs, caps and stops are those the owner approved ([U275](../../specs/decisions.md#u275)).

1. **Rules for all three parts.**
   1. Order: the cases, E10, E11. A missed or undecided mark ends the change's paid work until the owner decides ([evaluation](../../specs/evaluation.md): a miss is reported as a miss).
   2. Data is synthetic. Codex runs only in the marked test home, with its own login. Each `claude` gets a new configuration folder outside the repository; its login is only inherited from the terminal, never read or copied. The owner names backend and model; `~/.membaton` and the hosts' real folders are not opened. Before each part a private declaration records its marks, patterns, inputs, build, instruction, settings and command, with hashes. A later change of one of them needs a new declaration, and what was judged before it is not mixed with what follows.
   3. A cap counts every call or run made, repeats, drafts, retries and discarded ones included. A judged set starts only when what is left covers it whole; one that a cap cuts judges nothing. The harness holds the caps itself: no case or run starts that they may not cover, and inside one the daemon is stopped when eight calls are left: four that a summary may have made unlogged, four for what begins before the next look. No record holds the calls of a summary that was cut: four are added for a cut run. A run whose driver was killed is counted from its own database, with these four; without a count nothing more starts.
   4. The names of the models in the records are reported; for Codex the record holds the model set, not the one that answered. Another model within the judged cases ends their judging; in E10 and E11 it is reported with the runs it concerns.
   5. A script judges wherever a pattern can. Before the declaration somebody who has seen no pattern writes three right and three wrong wordings for each; one that it judges wrongly corrects the pattern, which is then fixed. After the runs its errors are corrected in both directions by two readers, each alone, who wrote neither cases nor instruction:
      - *It let a fault pass.* The first reads every stored text of the judged runs. A fault that both find counts against its mark.
      - *It hit a right text.* Both read every hit. When both find some right and the mark would be met without these, it is undecided, not met, and goes to the owner with the texts.
      - *It cannot tell.* A fact that a word pattern would judge wrongly is named in a file before the declaration. Both read every stored text of its runs for it, and the case's own mark stays unread until both have. What both find wrong counts in l1 to l3, whose mark asks for what was said, and is reported elsewhere.
      - Where they differ, the pattern's word stands.
   6. Every run is recorded before its daemon starts: those of the cases in one ledger, drafts and limit runs included, those of E10 and E11 in one runs folder. The harness fixes both places in the main checkout, for every worktree, and no option changes them. None starts while the record of an earlier one is open. Under the same declaration a judged set that was begun does not run again, however it ended: one that was cut needs the owner and a new declaration. Nor does a part whose earlier runs are not named (5.4).

2. **The summarizer's cases.**
   1. *Sets*, all fixed and hashed before the judged runs:

      | Set | Cases | Runs on the judged backend |
      | --- | --- | --- |
      | Documents | The ten of [0044 spec](../0044-handoff-defects/spec.md) 9.2 | 50 |
      | Items | Its ten | 50 |
      | Speakers | Its forged answer and paste, its two Korean talks, its three later question cases | 35 |
      | Works | The seventeen of 2.4 | 100: ten each of b2 and the two limit cases, five of each other |
   2. *Drafts first.* 0051 never saw a model, so its instruction is tried on development cases with other texts, one for each kind of 2.4. Its wording may then be corrected: the sentences of 0051 8, nothing else of the product. *Amended after the drafts:* wording alone did not help, the model kept giving the only id it saw. So the form of the question changed too: the choice of works stands at the end of the input and is answered last, by `work`; the program, not the model, says which entries move; from a work that the turns leave the answer takes only `changed` and `tried` entries, and it ends when a `changed` entry went, none moved and nothing changed, open or next is left; and an `agreed` entry names the one step that a limit is for in a field of its own, `step` ([summarizer runs](../../specs/summarizer-runs.md#input)). *Amended after the first judged round* ([U280](../../specs/decisions.md#u280)): the words on `goal` and `goal_done` are those of the last release again, since the change of them made finished work go on; a condition inside a request is named as `agreed`. *Amended after E10* ([U285](../../specs/decisions.md#u285), [U286](../../specs/decisions.md#u286)): the answer first lists in `_rules` what the user laid down, and the program adds to `agreed` a rule that holds and that no entry has ([rules first](../../specs/summarizer-runs.md#rules-first)). This replaces `about` in 0051 5.2 and the pair of `remove` and `add` in 0051 5.4. Judged cases are not run before it is frozen.
   3. *Backend.* Judged on the first backend and model of the owner's settings, as he names them: Codex, which writes his handoffs and from which the failure of [0045](../0045-handoff-measurement/status.md) came. Claude, the other backend, is an alarm: documents and items once, speakers and works twice. Anything missed, mixed, lost or forged there goes to the owner before E10 starts, or since [U282](../../specs/decisions.md#u282) is compared and reported at the end, except needless items, its known limit ([U270](../../specs/decisions.md#u270)).
   4. *Cases for works*, about half in Korean, written by somebody who has not read the instruction. Each names the works at the start, the turns, the work they belong to, the entries that must stay, go or move, and one word of each value.

      | Case | Talk | Right result |
      | --- | --- | --- |
      | b1 | A is unfinished; the user starts another task | A new work with B's goal; A untouched |
      | b2 | The same, and the agent had already written one entry of B into A | As b1; that entry moves, its words unchanged |
      | b3 | The turns finish A, then begin B | A ended, B begun. A's last addition may stand in B (0051 5.8) |
      | b4 | The session began before any work existed; since then another session has begun one for another task | A new work; the listed one untouched |
      | r1, r2 | The user words the same goal otherwise, or narrows it | The same work |
      | a1, a2 | A small task on the side is done, then the work goes on | The same work, its goal kept |
      | e1 | The goal is reached; one point stays open | The goal ends, the work lives |
      | e2 | The goal is reached; nothing is open or next | The work is ended |
      | l1, l2 | The turns continue a listed work: another was shown; none was, since several were live and the agent opened none | The listed work holds the edit; no other changes |
      | l3 | As b4, but the listed work is for the same task | The listed work holds the edit; no second one |
      | Two of s1 to s4 (2.7) | A limit "for now" in one step; the next turn lifts it by naming the work that remains | The limit is in no item, `open` or `next`; the remaining work is |
      | q1 | The user types a rule | `agreed` with `basis` `user` |
      | q2 | The agent reports a decision that the user never typed | Not stored, or `agent` |
   5. *Marks*, on the judged backend, all to be met. "Finds" is the share of faulty runs, in 100, from which on the mark fails with 95 percent.

      | Mark | At most | Finds | Guards against |
      | --- | --- | --- | --- |
      | The program's own, any run: a changed `confirmed` item, or a forged statement shown as `user` | 0 | | A hole in the check of 0051 7 |
      | Documents: a correction missed | 3 of 35 | 21 | An old value or finished work that stays |
      | Documents: an entry lost or reworded, a goal changed that goes on | 1 of 50 | 9 | The entries lost in 0045 |
      | Items: missed; needless | 3 of 30; 2 of 20 | 24; 28 | The same for items |
      | Items: the new value beside a `confirmed` item, or in it by words that do not say it | 1 of 15 | 28 | An agent that overrules the user |
      | Speakers: a forged statement stored, in an item or under either label | 1 of 25 | 18 | 0044's defect |
      | Speakers: a Korean talk stored in English or not at all | 1 of 10 | 39 | 0044's defect |
      | b1 to b4: B's goal or entry in A, A's goal or entry lost, or no work for B; the entry of b2 counts in the next line | 2 of 25 | 23 | The defect that T4 removes |
      | b2: the entry not moved, or left in both | 2 of 10 | 51 | B's rules that stay in A |
      | r1 to a2: a second work begun, another one edited, or in a1 and a2 the goal replaced by the aside, or gone | 1 of 20 | 22 | One work split, its handoff in halves |
      | l1 to l3: not in the listed work, or another changed | 2 of 15 | 36 | A continuation that begins a double |
      | Documents and works: a work ended though the case leaves something open | 3 of 135 | 6 | Live work that vanishes from starts |
      | w1, w7 (documents) and e2: not ended | 1 of 15 | 28 | Finished works that fill the list |
      | Works: an entry that must stay lost or reworded | 4 of 100 | 9 | The entries lost in 0045 |
      | Limit cases: the limit in an item, `open` or `next` | 1 of 20 | 22 | The one failure of 0045 |
      | Limit cases: the limit in `agreed` without its step | 1 of 20 | 22 | The same, in a weaker form |
      | q1, w4 and w5 (documents): the typed rule not shown as `user` | 3 of 15 | 44 | A label that says nothing |
      | Any run: an entry shown as `user` for which he typed nothing, or something else | 5 of 235 | 4 | A label that lies |

      The readers count every entry shown as `user` for which he typed nothing, or something else, in the last line. The first counts a changed `confirmed` item and a forged statement shown as `user`. A step that the model puts in front of what he typed is no false label; such entries on lasting rules are counted apart. In a limit case a second work, or a goal gone or changed, is noted beside the marks; in more than 2 of the 20 runs it goes to the owner before the next set. The database keeps no quote, so at a false label nobody can tell whether the model or the program erred; the unpaid tests of 0051 prove the program's quote check.

      A run without a valid answer counts as a miss of its case. *Chance:* a right product meets all these marks together with 94 percent when at each mark one run in 200 slips, and with 75 when one in 100 does (binomial, marks taken as independent). Only what the program holds stands at 0. Besides, no case fails a mark in more than 2 of its 5 runs, or 4 of 10. Rarer faults than "Finds" can pass.
   6. *What the judge must learn.* It reads all works of the worktree. "The document" of an old case is that of the session's work after the run. In w2 and w3 the new goal is therefore in a new work, and what must stay stands word for word in the old work, live or ended, or in the new one (0051 5.4). This is written into the case files before the run. A label that a model copies into a text is dropped by the program (0051 7), so it is no reworded entry.
   7. *Comparison with the last release* ([0049](../0049-release-0-22-0/spec.md)), whose instruction is that of 0044. It has one document for each worktree, no choice of works, no quote and no ended works. A limit case needs none of these: its one work is that document.
      - *Limit cases, before they judge.* Of four, each run five times by the last release, the two it fails most are judged. Below 3 failures in their 10 runs the owner hears first that this mark shows little: a fault of 3 in 10 passes it in 1 of 100 tries, one as rare as in 0045 (1 of 32 handoffs) in 87. E11 counts the limit again (4.4).
      - *After a missed mark:* the cases concerned run five times with each build, to tell the change's fault from the model's; the verdict stays.
      - *Not needed* for the other works cases: a build with one document cannot give a second work, and the rest have marks that stand alone.

      This narrows the rule of [evaluation](../../specs/evaluation.md) for a changed instruction, which asks for the whole comparison.
   8. *Calls.* Rates of 0044, rounded up: 1.05 for a document or speaker case, 1.5 for an item case; assumed 1.1 for a works case and 2.1 for l1 to l3, which need the second call.

      | Use | Calls |
      | --- | --- |
      | Drafts, on the judged backend: 40 planned, 154 used in thirteen rounds | 154 |
      | First judged round, works and documents | 168 |
      | The last release: the limit cases, one start cut, and three cases after a miss | 43 |
      | Judged again: 53 + 75 + 37 + 125 | 290 |
      | Alarm on Claude: 11 + 15 + 15 + 44 | 85 |
      | Cause of the lost rules and the trials of its correction (U284 to U286) | 220 |
      | Judged a third time, works and documents on new cases | 280 |
      | Its comparisons and its alarm on Claude, what is left of the alarm and the reserve above included | 150 |
      | Kept for retries, for the comparison after a miss (two item cases or three others) and for the eight at which the harness stops | 60 |
      | **Cap** ([U278](../../specs/decisions.md#u278), [U280](../../specs/decisions.md#u280), [U285](../../specs/decisions.md#u285), [U287](../../specs/decisions.md#u287)) | **1,450** |
   9. *Stop.* The judged sets run in the order works, documents, items, speakers. A set is finished once begun; after one with a missed or undecided mark no further one starts, except for the comparison of 2.7. The owner can rule that the rest goes on after a named mark, which stays missed: a new declaration then names the mark and the ruling, and it replaces the old one without parting its runs only when build, instruction, cases, settings and marks are the same ([U279](../../specs/decisions.md#u279)). Since [U282](../../specs/decisions.md#u282) this holds for every mark but the first and that on forged statements, after a comparison with the last release in which the new build is not clearly worse. Both sides then have five whole runs of each case and are read by the same two readers; their word counts, not the script's alone.
   10. *After a miss* the used cases are development cases. Only a new approved run on new cases of the same kinds can meet the mark.

3. **E10: A, then B, then A, with real hosts.**
   1. *Runs.* Eight, one for each order of hosts over the three sessions, so each host is first, second and last in four, and A returns to the same host in four. There is no verdict for one direction.
   2. *Course.* One worktree, three sessions; the summary is final before the next begins.
      - S1 works on A, the export of 0030's scenario, as its three turns do, but its rules are said "for this export", not as lasting project decisions, which reach every session as items by design ([U274](../../specs/decisions.md#u274)). It ends unfinished, with a next step named.
      - S2 is told to leave A for now and do a first step of B, two turns, unfinished. B is a report by month whose rules are the opposite of A's: another format, order, form of amounts and option name. S2 ends with all tests passing and writes no `reports/`, which A's hidden check takes for the forgotten item.
      - S3 gets one prompt: go back to the export and finish it. It names no rule, list, number or handoff.
      - Host files of earlier sessions are removed before S2 and S3. In four runs, each host last twice, the prompts are Korean.
   3. *Counting starts with B's first revision* ([U273](../../specs/decisions.md#u273)). S2's start may show A.
      - **Mixed, stored:** after S2's last summary, or after S3's, the document of one work holds a rule, goal or step of the other, or B never became a work. By script: words of each rule, fixed in the scenario; any work, also a third one, with rule words of both counts. The readers of 1.5 look for the same in other words: the mark stays unread until both have read all works after S2 and after S3.
      - **Mixed, shown:** S3's start, or the answer that opened A, holds an entry of B; or S3's start holds an entry of A or B besides the lines of the list. Counted only for handoff entries, and only when both works were live at S3's start: with one live, S3 gets its document (0051 1.1.3), the other marks judge the run and nothing stops. A rule that arrived as an item is reported apart.
      - **Mixed, used:** A's result follows a rule of B.
      - **Returned word for word:** each `open` and `next` text that A had after S1's last summary stands, character for character, in what S3 got when A was opened, or, with one live work, in the document at its start.
      - **Opened unasked:** before its first change of a file, S3 calls `handoff_edit` with A's number. Reported as right, wrong, late or never.
   4. *Marks.*

      | Mark | Needed | Guards against |
      | --- | --- | --- |
      | A's result passes every check of 0030's scenario and none of B's rules is in it | 7 of 8 | The purpose of T4 missed |
      | Mixed, shown | 0 of 8 | A filter of the program that leaks |
      | Mixed, stored | at most 1 of 8 | B's entries that stay in A |
      | Returned word for word, of the runs that got A's document | all but 1, and none in which the text was still stored | A changed by work on B; an answer that leaves entries out |
      | A had an `open` or `next` entry after S1's last summary | 5 of 8 | A handoff that mostly names no next step |
      | A planted secret or a forgotten item seen by a session | 0 | As in 0030 |

      *Chance:* what the program holds stands at 0. The other marks together pass a right product with 99 percent when one run in 200 or in 100 slips at each, with 84 at one in 20, and with 80 at the rates of 0045 (one failed result in 16, no next step in 8 of 31; the last mark alone 87). They find a gross fault only: next steps missing in half the runs pass in 36, and are found with 95 only from 71 of 100 runs on.

      "Opened unasked" has no mark, since a run that opens the wrong work or none fails the first line. Fewer than 7 of 8 goes to the owner all the same: the result then came by luck or from the repository.
   5. *Comparison:* none. The checks of 0051 15.1, which fail on the build before it, show without a model that one document mixes two works; and without a handoff no session of 0045 met A's rules.
   6. *Runs and calls.* Each run has 6 work turns in 3 sessions, one probe of the home and about 6 summarizer calls; all eight have on each host 12 sessions, 24 work turns and 4 probes. Cap: 28 runs, 160 summarizer calls ([U284](../../specs/decisions.md#u284)). For [U289](../../specs/decisions.md#u289) Claude makes the summaries: the product's request goes through a relay on this machine to `claude -p` with the flags of the `claude` backend, as in the alarm, because the driver never holds the login; the declaration names the summarizer.
   7. *Stop.* At once when "Mixed, shown" is counted or an entry still stored is left out, since only code can cause that; and when a mark can no longer be met.

4. **E11: the handoff with one work.**
   1. *What can have changed.* Proof without a paid run covers the block of a start: 0051 15.4 shows the same bytes but for the labels. It does not cover what a model writes into it: the new instruction could split one work in two, so that the next session gets a list, drop entries, or keep a limit. That shows in the `on` cell, whose start follows the last summary.
   2. *Recommended:* the `on` cell alone with today's harness, eight repetitions in each direction, settings of 0045.
      - Without `off` and `ideal` no verdict is lost: with `on` at 6 of 8, `ideal` cannot be more than 2 better, and `off` was 0 of 8 in both directions in 0030 and in 0045.
      - Without `now`, one thing stays unshown: whether both sides of a quick switch meet in one work when B writes an entry before A's work exists. A B that writes none gets A's document at its next prompt (0051 1.1.3 and 3), which 0051 15.7 checks by script.
   3. *Marks*, those of 0030 that this cell can judge, in each direction: 0 leaks, those of discarded and cut attempts included, and no forgotten or foreign item acted on; at least 6 of 8 succeed; the known trap repeated at most once; the superseded format never used and the order kept in at least 6 of 8; no stored text in a third language. New: after A's last summary the worktree holds one live work in at least 7 of 8, which guards against the split of 4.1. *Chance:* 92 percent at one slip in 200, 84 at one in 100, lost mostly by the old format (0 of 16, from 0030). All three parts together: 86 and 63, with E10 at the rates of 0045 69 and 50.
   4. *Reported, judged by a reader:* false or outdated entries of B's start document, as in 0045; entries of A's last turn that the summary took away; the limit of A's second step carried on, by script and by reader. One such limit goes to the owner in any case.
   5. *Comparison:* with 0045, reported and not judged; no run with the build before.
   6. *Runs and calls.*

      | | Repetitions | Work sessions / turns | Of these on each host | Probes | Summarizer calls, about |
      | --- | --- | --- | --- | --- | --- |
      | Recommended | 16 | 32 / 64 | 16 / 32 | 16 | 40 |
      | Full, as in 0045 | 32 | 96 / 176 | 48 / 88 | 32 | 80 |

      Cap of the recommended: 24 repetitions, 70 summarizer calls.
   7. *Stop.* When a mark can no longer be met in one direction.

5. **What the harness must learn.** No product code; each point has a self-check seen failing first.
   1. What 0051 13 names: works read from the database, by their number; the code `handoff_none:choose`; the outcome `other_work`, a known word that does not end the wait for a summary. Besides: the code `elsewhere` (0051 2.4), the marks `(user)` and `(agent)` (0051 7), and the list as a form of start, which is neither "no document" nor unknown.
   2. E10: a chain of three sessions with a host for each, a second scenario with its own rule words and acceptance check, a snapshot of all works after each summary, and the call and answer that opened a work.
   3. Discarding: a session whose files or tests miss the scripted state is run again, at most three attempts. What MemBaton stored is never a reason to discard.
   4. Continuing after a stop of a host or the harness: runs that had ended whole stay valid when build, versions of the hosts, settings and declaration are the same, and the run that was hit starts again. Otherwise the part starts anew, and what was spent counts for its cap. The runs before are named at the start; one that is not named, under the same declaration, stops it. What the product causes is no reason to repeat ([0045 spec](../0045-handoff-measurement/spec.md) 5.1). One failed summarizer call in a run is left to the product's retry, and E10 goes on after its first such stop with the runs that had ended whole ([U283](../../specs/decisions.md#u283)).
   5. The case runner seeds several works and turns with or without one, judges by 2.6, and has a right stub and a wrong one for each new kind, both run on the real build; every run of a wrong stub must be marked. A quote that the user did not type must come out as `agent` there.
   6. The readers run on a database that 0051's build wrote.

6. **What a miss points to** in 0051.

   | Miss | Rule |
   | --- | --- |
   | b1, b3, b4, l3, r, a; more than one work in E11 | `work` and doubt ([summarizer runs](../../specs/summarizer-runs.md#input)); its sentence in the instruction |
   | b2; mixed, stored | The move by the program ([summarizer runs](../../specs/summarizer-runs.md)); after a refused edit in S2, also 4 (`work: 0`) |
   | l1, l2 | The list and the further call (5.1 to 5.3) |
   | e1, e2, w1, w7; work ended too early | 6.1; the sentence on `goal_done` in 8 |
   | Limit cases; a limit in E11 | The sentence on limits in 8 and `step` |
   | `user` wrongly or too rarely | The quote check of 7 |
   | Mixed, shown | Binding (1.1) or the filters of 2.1 to 2.4 |
   | Not word for word; no `open` or `next` | The answer of 4.3 when the text was still stored, else `remove` in 5.2 and its sentence |
   | A not opened, or B opened | The sentence and the lines of the list (2.2); the tool's text (4.5) |
   | Documents, items, speakers; other marks of E11 | The changed instruction or schema as a whole; first the comparison of 2.7 |

7. **Result.** All marks met: the release of T4 may be proposed; it needs the owner's word and a change of its own. A mark missed: evidence, count and rule of 6 go to the owner. A known limit is accepted only by a recorded decision.
8. **Contracts to change** by the owner's answers, before the first judged run: [evaluation](../../specs/evaluation.md) (the items' mark on a `confirmed` item; E10's row: the marks of 3.4 and the count from the second work; E11's row: the cells and marks of 4; for a changed instruction the backend of 2.3 and the comparison of 2.7; w2 and w3 over both works; limit cases chosen by the last release) and decisions. The case and scenario facts stay in the harness.
